//! Portable application state: the explicit-scan rules live here, not in the UI.
//!
//! A scan can start from exactly two entry points, both user actions:
//! [`Model::scan_selected`] (the Scan button) and [`Model::choose_folder`]
//! (a folder the user confirmed in the picker). Construction, volume
//! refreshes, selection changes, picker cancellation and polling never start
//! one. The model keeps no persisted state, so there is nothing to restore.
//!
//! When a volume disappears the selection is cleared and any scan or result
//! bound to it is cancelled or invalidated. Nothing falls back to another
//! target.
//!
//! # Session
//!
//! [`ScanState`] describes the most recent scan attempt. The [`Report`] is
//! separate: at most one is kept in memory, it stays available while the
//! user returns to the picker or starts another scan, and only a *completed*
//! new scan replaces it. Cancelling or failing a scan creates no result and
//! leaves the current report alone. A removed volume drops its report. The
//! model is never persisted, so quitting clears the session.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use orbit_core::{
    DirectoryReader, ScanCoordinator, ScanEvent, ScanId, ScanProgress, ScanResult, SizeMetric,
};

use crate::{
    chart::{ChartModel, NavAction, NavEffect, NodePath},
    issues::{IssueReport, issue_report},
    nav::{History, Screen},
    volume::{ScanPlan, Volume, VolumeId, VolumeProvider, display_order},
};

/// Asks the user for a folder. `None` means the picker was cancelled.
pub trait FolderPicker {
    fn pick_folder(&mut self) -> Option<PathBuf>;
}

/// What a scan was started on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// Display label only. The root path is not shown in the status line.
    pub label: String,
    pub root: PathBuf,
    /// The listed volume this target lives on, if any. When that volume
    /// disappears the scan or result is invalidated.
    pub volume: Option<VolumeId>,
    pub is_volume_root: bool,
    /// Names above the scan root, outermost first, starting with the volume
    /// label when the root is on a listed volume. Context only: these folders
    /// were not scanned.
    pub context: Vec<String>,
    /// Name of the scan root as the breadcrumb shows it.
    pub root_crumb: String,
    /// A path prefix to hide when showing paths of this scan: the backing
    /// Data mount of a verified startup volume. Display only.
    pub hidden_prefix: Option<PathBuf>,
}

/// What a breadcrumb stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrumbRole {
    /// Above the scan root: shown for orientation, never navigable.
    Context,
    /// The scanned folder itself.
    ScanRoot,
    /// A folder inside the scanned tree on the current drill path.
    Folder,
}

/// One breadcrumb. `drill_to` is where clicking it goes in the cached
/// result; it is `None` for context crumbs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Crumb {
    pub label: String,
    pub role: CrumbRole,
    pub drill_to: Option<NodePath>,
}

/// The one retained scan result of the session.
pub struct Report {
    pub target: Target,
    pub summary: Summary,
    pub result: Arc<ScanResult>,
    /// The scan that produced this report. A menu built for one report must
    /// not act on another, so front ends compare this before dispatching.
    pub id: ScanId,
    /// Identifies what is on screen: it changes with every new report and
    /// every metric switch. Menus and rows carry it to detect staleness.
    pub token: u64,
    chart: ChartModel,
}

/// The simple result of a finished scan, with both sizes and the one shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    /// The size metric the sunburst, ranked list and totals are showing.
    pub metric: SizeMetric,
    /// File lengths, every hard link counted.
    pub logical_bytes: u64,
    /// `st_blocks × 512`, each hard-linked file counted once. Space the
    /// scanned files occupy, not space that deleting them would free.
    pub allocated_bytes: u64,
    pub regular_files: u64,
    pub directories: u64,
    pub policy_skips: u64,
    pub unreadable: u64,
    pub complete: bool,
}

impl Summary {
    fn of(result: &ScanResult, metric: SizeMetric) -> Self {
        Self {
            metric,
            logical_bytes: result.logical_bytes(),
            allocated_bytes: result.allocated_bytes(),
            regular_files: result.file_count(),
            directories: result.directory_count(),
            policy_skips: result.skipped().policy_skips(),
            unreadable: result.skipped().unreadable,
            complete: result.is_complete(),
        }
    }

    /// The total in the metric being shown.
    pub fn presented_bytes(&self) -> u64 {
        match self.metric {
            SizeMetric::DiskUsage => self.allocated_bytes,
            SizeMetric::LogicalSize => self.logical_bytes,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScanState {
    Idle,
    Scanning {
        target: Target,
        id: ScanId,
        progress: Option<ScanProgress>,
    },
    Finished {
        target: Target,
        summary: Summary,
        /// The full scan tree, shared with the chart model.
        result: Arc<ScanResult>,
    },
    Failed {
        target: Target,
        message: String,
    },
    Cancelled {
        target: Target,
    },
    /// The volume the scan or result belonged to is gone.
    Invalidated {
        target: Target,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartError {
    Busy,
    NothingSelected,
    /// The selected volume is no longer mounted. Its selection was cleared.
    VolumeGone,
    Blocked(String),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StartError::Busy => f.write_str("A scan is already running."),
            StartError::NothingSelected => f.write_str("Select a disk first."),
            StartError::VolumeGone => f.write_str("The selected disk is no longer available."),
            StartError::Blocked(reason) => f.write_str(reason),
        }
    }
}

type SharedReader = Arc<dyn DirectoryReader + Send + Sync>;

pub struct Model {
    provider: Box<dyn VolumeProvider>,
    reader: SharedReader,
    coordinator: ScanCoordinator,
    volumes: Vec<Volume>,
    selected: Option<VolumeId>,
    state: ScanState,
    /// The session's one report. See the module docs.
    report: Option<Report>,
    history: History,
    /// The size shown, and used by the next scan. Disk Usage by default.
    metric: SizeMetric,
    /// Source of [`Report::token`].
    presentations: u64,
    trace: bool,
}

impl Model {
    /// Lists volumes once. Starts nothing.
    pub fn new(provider: Box<dyn VolumeProvider>, reader: SharedReader) -> Self {
        let mut model = Self {
            provider,
            reader,
            coordinator: ScanCoordinator::new(),
            volumes: Vec::new(),
            selected: None,
            state: ScanState::Idle,
            report: None,
            history: History::default(),
            metric: SizeMetric::DiskUsage,
            presentations: 0,
            trace: false,
        };
        model.refresh();
        model
    }

    /// Writes one path-free line per state change to stderr.
    pub fn set_trace(&mut self, on: bool) {
        self.trace = on;
    }

    fn trace(&self, line: &str) {
        if self.trace {
            eprintln!("orbit-desktop: {line}");
        }
    }

    pub fn volumes(&self) -> &[Volume] {
        &self.volumes
    }

    pub fn selected(&self) -> Option<&Volume> {
        let id = self.selected.as_ref()?;
        self.volumes.iter().find(|v| &v.id == id)
    }

    pub fn state(&self) -> &ScanState {
        &self.state
    }

    /// The session's report, if one is retained.
    pub fn report(&self) -> Option<&Report> {
        self.report.as_ref()
    }

    /// The chart model of the retained report, if any.
    pub fn chart(&self) -> Option<&ChartModel> {
        self.report.as_ref().map(|r| &r.chart)
    }

    /// ID of the scan behind [`Model::chart`]; `None` when there is no report.
    pub fn result_id(&self) -> Option<ScanId> {
        self.report.as_ref().map(|r| r.id)
    }

    /// Token of what the report currently shows; see [`Report::token`].
    pub fn result_token(&self) -> Option<u64> {
        self.report.as_ref().map(|r| r.token)
    }

    /// The size metric shown and used by the next scan.
    pub fn metric(&self) -> SizeMetric {
        self.metric
    }

    /// Chooses the size metric. Never scans: a retained report is presented
    /// again in the new metric from the data it already holds. Drill,
    /// selection and zoom reset and the report's token changes, since the
    /// the report is presented in a new order.
    /// A scan already running finishes in whichever metric is current then.
    pub fn set_metric(&mut self, metric: SizeMetric) {
        if metric == self.metric {
            return;
        }
        self.metric = metric;
        let on_report = matches!(self.history.current(), Screen::Report(_));
        let Some(report) = self.report.take() else {
            return;
        };
        self.presentations += 1;
        let summary = Summary::of(&report.result, metric);
        self.report = Some(Report {
            summary: summary.clone(),
            token: self.presentations,
            chart: ChartModel::present(
                Arc::clone(&report.result),
                report.target.label.clone(),
                metric,
            ),
            ..report
        });
        if on_report {
            self.history.restart_at_report();
        } else {
            self.history.drop_reports();
        }
        if let ScanState::Finished { summary: shown, .. } = &mut self.state {
            *shown = summary;
        }
        self.trace("event=metric_changed");
    }

    /// Mutable access to the chart model, e.g. for navigation actions.
    pub fn chart_mut(&mut self) -> Option<&mut ChartModel> {
        self.report.as_mut().map(|r| &mut r.chart)
    }

    /// The Scan Issues record of the retained report.
    pub fn issues(&self) -> Option<IssueReport> {
        self.report.as_ref().map(|r| issue_report(&r.result))
    }

    // ── screens and history ──────────────────────────────────────────────────

    pub fn screen(&self) -> &Screen {
        self.history.current()
    }

    pub fn can_go_back(&self) -> bool {
        self.history.can_go_back()
    }

    pub fn can_go_forward(&self) -> bool {
        self.history.can_go_forward()
    }

    /// Shows Disks & Folders. Keeps the report and starts nothing.
    pub fn show_picker(&mut self) {
        self.history.push(Screen::Picker);
    }

    /// Shows the retained report again. Returns false when there is none.
    pub fn show_report(&mut self) -> bool {
        let Some(report) = &self.report else {
            return false;
        };
        let at = report.chart.drill_path().clone();
        self.history.push(Screen::Report(at));
        true
    }

    /// Back one step. Re-shows cached state only; never scans.
    pub fn go_back(&mut self) {
        let step = self.history.back().cloned();
        self.apply_step(step);
    }

    /// Forward one step. Re-shows cached state only; never scans.
    pub fn go_forward(&mut self) {
        let step = self.history.forward().cloned();
        self.apply_step(step);
    }

    fn apply_step(&mut self, step: Option<Screen>) {
        if let (Some(Screen::Report(path)), Some(report)) = (step, self.report.as_mut()) {
            report.chart.drill_to(path);
        }
    }

    /// Records a drill inside the report as a history step. Call after any
    /// change to the chart's drill path.
    pub fn record_drill(&mut self) {
        if matches!(self.history.current(), Screen::Report(_))
            && let Some(report) = &self.report
        {
            self.history
                .push(Screen::Report(report.chart.drill_path().clone()));
        }
    }

    /// Drills the report to `path` and records the step. No scan.
    pub fn drill_to(&mut self, path: NodePath) {
        if let Some(chart) = self.chart_mut() {
            chart.drill_to(path);
        }
        self.record_drill();
    }

    /// Keyboard navigation, recording any drill as a history step.
    pub fn navigate(&mut self, action: NavAction) -> NavEffect {
        let effect = self
            .chart_mut()
            .map_or(NavEffect::Unchanged, |c| c.handle(action));
        self.record_drill();
        effect
    }

    /// A path of the retained report as the user should read it: the backing
    /// Data mount prefix of a verified startup volume is hidden.
    pub fn display_path(&self, path: &Path) -> String {
        let shown = self
            .report
            .as_ref()
            .and_then(|r| r.target.hidden_prefix.as_deref())
            .and_then(|prefix| path.strip_prefix(prefix).ok())
            .map_or(path, |rest| rest);
        let text = shown.to_string_lossy();
        if shown.is_absolute() || text.is_empty() {
            text.into_owned()
        } else {
            format!("/{text}")
        }
    }

    /// Breadcrumbs for the report: context above the scan root, the scan
    /// root, then each drilled folder. Empty without a report.
    pub fn breadcrumbs(&self) -> Vec<Crumb> {
        let Some(report) = &self.report else {
            return Vec::new();
        };
        let target = &report.target;
        let mut crumbs: Vec<Crumb> = target
            .context
            .iter()
            .map(|label| Crumb {
                label: label.clone(),
                role: CrumbRole::Context,
                drill_to: None,
            })
            .collect();
        crumbs.push(Crumb {
            label: target.root_crumb.clone(),
            role: CrumbRole::ScanRoot,
            drill_to: Some(Vec::new()),
        });
        let drill = report.chart.drill_path();
        for (i, name) in report.chart.drill_display_path().into_iter().enumerate() {
            crumbs.push(Crumb {
                label: name,
                role: CrumbRole::Folder,
                drill_to: Some(drill[..=i].to_vec()),
            });
        }
        crumbs
    }

    pub fn is_scanning(&self) -> bool {
        matches!(self.state, ScanState::Scanning { .. })
    }

    /// Re-reads the volume list (mount and unmount changes). Never starts a
    /// scan; it can only clear a selection and cancel or invalidate work.
    pub fn refresh(&mut self) {
        let mut next = self.provider.list();
        next.sort_by(display_order);
        if next != self.volumes {
            self.trace(&format!("event=volumes count={}", next.len()));
        }
        self.volumes = next;

        if let Some(id) = &self.selected
            && !self.volumes.iter().any(|v| &v.id == id)
        {
            self.selected = None;
            self.trace("event=selection_cleared");
        }

        let volume_gone = |target: &Target| {
            target
                .volume
                .as_ref()
                .is_some_and(|id| !self.volumes.iter().any(|v| &v.id == id))
        };
        let state_gone = match &self.state {
            ScanState::Scanning { target, .. } | ScanState::Finished { target, .. }
                if volume_gone(target) =>
            {
                Some(target.clone())
            }
            _ => None,
        };
        let report_gone = self.report.as_ref().is_some_and(|r| volume_gone(&r.target));
        if let Some(target) = state_gone {
            self.coordinator.cancel();
            self.state = ScanState::Invalidated { target };
            self.trace("event=invalidated");
        }
        if report_gone {
            self.report = None;
            self.history.drop_reports();
            self.trace("event=report_dropped");
        }
    }

    /// Selects a listed volume, or clears the selection. Never scans.
    pub fn select(&mut self, id: Option<VolumeId>) {
        self.selected = id.filter(|id| self.volumes.iter().any(|v| &v.id == id));
    }

    /// Whether the Scan button may act, and why not otherwise.
    pub fn can_scan(&self) -> Result<(), StartError> {
        if self.is_scanning() {
            return Err(StartError::Busy);
        }
        let volume = self.selected().ok_or(StartError::NothingSelected)?;
        match volume.scan_block_reason() {
            Some(reason) => Err(StartError::Blocked(reason.to_owned())),
            None => Ok(()),
        }
    }

    pub fn can_choose_folder(&self) -> bool {
        !self.is_scanning()
    }

    /// The Scan button. Re-checks the volume list first: a volume that has
    /// just disappeared clears the selection and is never replaced by
    /// another target.
    pub fn scan_selected(&mut self) -> Result<ScanId, StartError> {
        if self.is_scanning() {
            return Err(StartError::Busy);
        }
        let had_selection = self.selected.is_some();
        self.refresh();
        if had_selection && self.selected.is_none() {
            return Err(StartError::VolumeGone);
        }
        self.can_scan()?;
        let volume = self.selected().ok_or(StartError::NothingSelected)?;
        let root = volume
            .scan_root()
            .ok_or(StartError::NothingSelected)?
            .to_path_buf();
        let target = Target {
            label: volume.scan_label(),
            root,
            volume: Some(volume.id.clone()),
            is_volume_root: true,
            context: Vec::new(),
            root_crumb: volume.name.clone(),
            hidden_prefix: match &volume.scan_plan {
                ScanPlan::DataVolume(data) => Some(data.clone()),
                _ => None,
            },
        };
        Ok(self.start(target))
    }

    /// The Choose Folder… button. A scan starts only if the picker returns a
    /// folder the user confirmed; cancelling returns `Ok(None)`.
    pub fn choose_folder(
        &mut self,
        picker: &mut dyn FolderPicker,
    ) -> Result<Option<ScanId>, StartError> {
        if self.is_scanning() {
            return Err(StartError::Busy);
        }
        let Some(root) = picker.pick_folder() else {
            self.trace("event=picker_cancelled");
            return Ok(None);
        };
        self.refresh();
        let label = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| root.to_string_lossy().into_owned());
        let volume = self.volume_containing(&root);
        let (context, root_crumb) = self.ancestry(volume.as_ref(), &root);
        let hidden_prefix = volume
            .as_ref()
            .and_then(|id| self.volumes.iter().find(|v| &v.id == id))
            .and_then(|v| match &v.scan_plan {
                ScanPlan::DataVolume(data) => Some(data.clone()),
                _ => None,
            });
        Ok(Some(self.start(Target {
            label,
            root,
            volume,
            is_volume_root: false,
            context,
            root_crumb,
            hidden_prefix,
        })))
    }

    /// Cancels the running scan, if any. No partial result is kept.
    pub fn cancel(&mut self) {
        if let ScanState::Scanning { target, .. } = &self.state {
            let target = target.clone();
            self.coordinator.cancel();
            self.state = ScanState::Cancelled { target };
            self.trace("event=scan_cancelled");
        }
    }

    /// Applies coordinator events for the current scan. Never starts one.
    pub fn poll(&mut self) {
        while let Some(event) = self.coordinator.try_next_event() {
            let ScanState::Scanning { target, id, .. } = &self.state else {
                continue;
            };
            match event {
                ScanEvent::Progress { id: got, progress } if got == *id => {
                    let (target, id) = (target.clone(), *id);
                    self.state = ScanState::Scanning {
                        target,
                        id,
                        progress: Some(progress),
                    };
                }
                ScanEvent::Finished { id: got, outcome } if got == *id => {
                    let target = target.clone();
                    match outcome {
                        Ok(result) => {
                            let result = Arc::new(result);
                            let summary = Summary::of(&result, self.metric);
                            self.presentations += 1;
                            self.report = Some(Report {
                                target: target.clone(),
                                summary: summary.clone(),
                                result: Arc::clone(&result),
                                id: got,
                                token: self.presentations,
                                chart: ChartModel::present(
                                    Arc::clone(&result),
                                    target.label.clone(),
                                    self.metric,
                                ),
                            });
                            self.history.restart_at_report();
                            self.state = ScanState::Finished {
                                target,
                                summary,
                                result,
                            };
                        }
                        Err(error) => {
                            self.state = ScanState::Failed {
                                target,
                                message: error.to_string(),
                            };
                        }
                    }
                    self.trace("event=scan_finished");
                }
                _ => {}
            }
        }
    }

    fn start(&mut self, target: Target) -> ScanId {
        let id =
            self.coordinator
                .start_as(target.root.clone(), Arc::clone(&self.reader), self.metric);
        self.trace(&format!(
            "event=scan_started id={} kind={}",
            id.0,
            if target.is_volume_root {
                "volume"
            } else {
                "folder"
            }
        ));
        self.state = ScanState::Scanning {
            target,
            id,
            progress: None,
        };
        id
    }

    /// Breadcrumb context for a scan root: the real ancestry below the
    /// volume (the backing Data prefix hidden), and the root's own name.
    fn ancestry(&self, volume: Option<&VolumeId>, root: &Path) -> (Vec<String>, String) {
        let listed = volume.and_then(|id| self.volumes.iter().find(|v| &v.id == id));
        let (head, parts): (Option<String>, Vec<String>) = match listed {
            Some(v) => (
                Some(v.name.clone()),
                v.relative_components(root).unwrap_or_default(),
            ),
            None => (
                Some("/".to_owned()),
                root.components()
                    .filter_map(|c| match c {
                        std::path::Component::Normal(n) => Some(n.to_string_lossy().into_owned()),
                        _ => None,
                    })
                    .collect(),
            ),
        };
        let mut names: Vec<String> = head.into_iter().chain(parts).collect();
        let root_crumb = names.pop().unwrap_or_default();
        (names, root_crumb)
    }

    /// The listed volume with the longest mount point containing `path`.
    fn volume_containing(&self, path: &Path) -> Option<VolumeId> {
        self.volumes
            .iter()
            .filter(|v| path.starts_with(v.mount_point()))
            .max_by_key(|v| v.mount_point().components().count())
            .map(|v| v.id.clone())
    }
}
