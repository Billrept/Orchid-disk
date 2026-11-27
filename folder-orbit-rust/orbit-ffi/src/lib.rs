//! C ABI over the Folder Orbit engine, for the SwiftUI/AppKit front end.
//!
//! This crate adds no scanning, accounting, navigation or action rules. It
//! forwards to `orbit_core` (traversal and accounting) and to the portable
//! `orbit_desktop` modules (`Model`, `ChartModel`, action resolution), so
//! explicit-start behaviour, scan invalidation and item identity are the ones
//! the Rust tests already cover.
//!
//! # Contract
//!
//! * One [`OrbitApp`] handle, created with [`orbit_app_new`] and released
//!   with [`orbit_app_free`]. All calls must come from one thread (the Swift
//!   main thread). The engine's own scan worker threads are internal.
//! * Items are addressed by index paths (`u64` arrays from the scan root),
//!   never by display name. Paths with non-UTF-8 names stay exact because
//!   file paths cross the boundary as raw bytes.
//! * Anything that acts on an item takes the `result_id` the caller saw when
//!   it built the menu or row. If the current result is a different scan, or
//!   the same scan presented in another size metric (which re-sorts it), the
//!   call fails with [`ORBIT_ERR_STALE_RESULT`] and does nothing.
//! * The size metric is [`ORBIT_METRIC_DISK_USAGE`] (allocated bytes, the
//!   default) or [`ORBIT_METRIC_LOGICAL_SIZE`]. Every size the engine returns
//!   (rows, segments, drill size, `presented_bytes`) is in the current metric.
//! * Strings returned as `*mut c_char` are owned by the caller and must be
//!   released with [`orbit_string_free`]. Byte and index-path outputs use a
//!   caller buffer and return the length needed, like `snprintf`.
//! * Nothing starts a scan except [`orbit_scan_selected`] and
//!   [`orbit_scan_folder`]. Construction, volume refresh, selection and
//!   polling never do.
//!
//! The crate is macOS-only because its volume provider is; the portable
//! engine it wraps is not.
#![cfg(target_os = "macos")]
#![allow(clippy::missing_safety_doc)]

use std::{
    ffi::{CString, OsStr, c_char},
    os::unix::ffi::OsStrExt,
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::Arc,
};

use orbit_core::{FileSystemReader, SizeMetric};
use orbit_desktop::{
    actions::{ContextAction, actions_for, resolve_target},
    chart::{NavAction, NodePath, ring_width},
    geometry::{Viewport, VisibleLayout, hit_screen, visible_layout},
    issues::{IssueEntry, IssueKind, IssueReport},
    macos::MacVolumes,
    model::{CrumbRole, FolderPicker, Model, ScanState, StartError},
    nav::Screen,
    volume::{VolumeKind, VolumeProvider},
};

pub const ORBIT_OK: i32 = 0;
/// A scan is already running.
pub const ORBIT_ERR_BUSY: i32 = 1;
pub const ORBIT_ERR_NOTHING_SELECTED: i32 = 2;
/// The selected volume disappeared; its selection was cleared.
pub const ORBIT_ERR_VOLUME_GONE: i32 = 3;
/// The selected volume has a documented reason it cannot be scanned.
pub const ORBIT_ERR_BLOCKED: i32 = 4;
pub const ORBIT_ERR_BAD_ARGUMENT: i32 = 5;
/// The menu or row was built for a different scan result than the current one.
pub const ORBIT_ERR_STALE_RESULT: i32 = -1;
/// The index path no longer resolves in the current result.
pub const ORBIT_ERR_STALE_PATH: i32 = -2;
/// The action does not apply to this item, or is disabled in this release.
pub const ORBIT_ERR_NOT_APPLICABLE: i32 = -3;
/// The item's path no longer exists on disk.
pub const ORBIT_ERR_MISSING_PATH: i32 = -4;

pub const ORBIT_STATUS_IDLE: u32 = 0;
pub const ORBIT_STATUS_SCANNING: u32 = 1;
pub const ORBIT_STATUS_FINISHED: u32 = 2;
pub const ORBIT_STATUS_FAILED: u32 = 3;
pub const ORBIT_STATUS_CANCELLED: u32 = 4;
pub const ORBIT_STATUS_INVALIDATED: u32 = 5;

/// Action codes, in the order of [`ContextAction`].
pub const ORBIT_ACTION_EXPAND: u32 = 0;
pub const ORBIT_ACTION_PREVIEW: u32 = 1;
pub const ORBIT_ACTION_SHOW_IN_FINDER: u32 = 2;
pub const ORBIT_ACTION_OPEN_IN_TERMINAL: u32 = 3;
pub const ORBIT_ACTION_MOVE_TO_COLLECTOR: u32 = 4;

/// Size metric codes, matching [`SizeMetric::code`].
pub const ORBIT_METRIC_DISK_USAGE: u32 = 0;
pub const ORBIT_METRIC_LOGICAL_SIZE: u32 = 1;

pub const ORBIT_NAV_UP: u32 = 0;
pub const ORBIT_NAV_DOWN: u32 = 1;
pub const ORBIT_NAV_DRILL_IN: u32 = 2;
pub const ORBIT_NAV_DRILL_OUT: u32 = 3;

/// Branch value for the centre segment, which belongs to no top-level child.
pub const ORBIT_NO_BRANCH: u32 = u32::MAX;

/// Opaque engine handle.
pub struct OrbitApp {
    model: Model,
    /// The arcs that are shown for the current drill root and fit radius.
    layout: Option<VisibleLayout>,
    viewport: Viewport,
    /// Rows of the Scan Issues list last built, in display order: the
    /// unreadable group first, then the intentional skips.
    issues: Vec<IssueEntry>,
    issue_counts: IssueReport,
    /// Breadcrumbs last built, so a click maps back to its target.
    crumbs: Vec<orbit_desktop::model::Crumb>,
    /// The report the layout and viewport were made for.
    seen_report: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct OrbitVolume {
    pub capacity: u64,
    pub available: u64,
    pub has_capacity: u8,
    pub has_available: u8,
    pub read_only: u8,
    /// 0 startup, 1 internal, 2 external, 3 disk image, 4 other.
    pub kind: u8,
    pub selected: u8,
    /// 1 when Scan is allowed for this volume.
    pub can_scan: u8,
    /// 1 when Scan walks the verified Data volume rather than the mount.
    pub scans_data_volume: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct OrbitState {
    pub status: u32,
    pub scan_id: u64,
    /// Nonzero while the session holds a report, even during a newer scan or
    /// after one was cancelled. Pass it back with any action so a stale menu
    /// is rejected.
    pub result_id: u64,
    /// Size metric code of the report's sizes below and of every row.
    pub metric: u32,
    pub has_progress: u8,
    pub complete: u8,
    pub entries_visited: u64,
    pub bytes_counted: u64,
    /// File lengths, every hard link counted.
    pub logical_bytes: u64,
    /// `st_blocks × 512`, each hard-linked file once. Not reclaimable space.
    pub allocated_bytes: u64,
    /// The total in the report's metric: what the chart and list add up to.
    pub presented_bytes: u64,
    pub regular_files: u64,
    pub directories: u64,
    pub policy_skips: u64,
    pub unreadable: u64,
    /// 1 while the session holds a report, whatever the latest scan did.
    pub has_report: u8,
    /// 0 Disks & Folders, 1 report.
    pub screen: u8,
    pub can_back: u8,
    pub can_forward: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct OrbitChart {
    pub available: u8,
    pub drill_len: u64,
    pub ranked_len: u64,
    /// Keyboard cursor row, or -1.
    pub cursor: i64,
    pub drill_size: u64,
    pub has_selection: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct OrbitRow {
    pub size: u64,
    pub fraction: f64,
    pub child_index: u64,
    pub is_dir: u8,
    pub incomplete: u8,
    pub selected: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct OrbitSegment {
    pub start: f64,
    pub end: f64,
    pub depth: u32,
    pub branch: u32,
    pub size: u64,
    pub is_dir: u8,
    pub incomplete: u8,
    pub selected: u8,
}

struct Confirmed(Option<PathBuf>);

impl FolderPicker for Confirmed {
    fn pick_folder(&mut self) -> Option<PathBuf> {
        self.0.take()
    }
}

/// Runs `f`, turning a panic into `fallback` so none crosses the C boundary.
fn guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

fn app<'a>(handle: *mut OrbitApp) -> Option<&'a mut OrbitApp> {
    // SAFETY: the caller promises `handle` is null or a live handle used from
    // one thread, with no other reference outstanding.
    unsafe { handle.as_mut() }
}

fn c_string(text: &str) -> *mut c_char {
    let clean: String = text.chars().filter(|&c| c != '\0').collect();
    CString::new(clean).map_or(std::ptr::null_mut(), CString::into_raw)
}

fn copy_bytes(src: &[u8], out: *mut u8, cap: usize) -> i64 {
    if !out.is_null() && cap > 0 {
        let n = src.len().min(cap);
        // SAFETY: `out` is valid for `cap` bytes per the caller; `n <= cap`.
        unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), out, n) };
    }
    src.len() as i64
}

fn copy_indices(src: &[usize], out: *mut u64, cap: usize) -> i64 {
    if !out.is_null() {
        for (i, &v) in src.iter().take(cap).enumerate() {
            // SAFETY: `out` is valid for `cap` entries per the caller; `i < cap`.
            unsafe { out.add(i).write(v as u64) };
        }
    }
    src.len() as i64
}

fn read_path(path: *const u64, len: usize) -> Option<NodePath> {
    if len == 0 {
        return Some(Vec::new());
    }
    if path.is_null() {
        return None;
    }
    // SAFETY: the caller promises `path` points to `len` readable entries.
    let slice = unsafe { std::slice::from_raw_parts(path, len) };
    slice.iter().map(|&v| usize::try_from(v).ok()).collect()
}

fn start_code(error: &StartError) -> i32 {
    match error {
        StartError::Busy => ORBIT_ERR_BUSY,
        StartError::NothingSelected => ORBIT_ERR_NOTHING_SELECTED,
        StartError::VolumeGone => ORBIT_ERR_VOLUME_GONE,
        StartError::Blocked(_) => ORBIT_ERR_BLOCKED,
    }
}

fn kind_code(kind: VolumeKind) -> u8 {
    match kind {
        VolumeKind::Startup => 0,
        VolumeKind::Internal => 1,
        VolumeKind::External => 2,
        VolumeKind::DiskImage => 3,
        VolumeKind::Other => 4,
    }
}

impl OrbitApp {
    fn with_provider(provider: Box<dyn VolumeProvider>) -> Self {
        Self {
            model: Model::new(provider, Arc::new(FileSystemReader::new())),
            layout: None,
            viewport: Viewport::default(),
            issues: Vec::new(),
            issue_counts: IssueReport::default(),
            crumbs: Vec::new(),
            seen_report: 0,
        }
    }

    /// The scan root path and result, only while a finished result is shown.
    fn current_result(&self, result_id: u64) -> Result<Arc<orbit_core::ScanResult>, i32> {
        match self.model.report() {
            Some(report) if report.token == result_id => Ok(Arc::clone(&report.result)),
            _ => Err(ORBIT_ERR_STALE_RESULT),
        }
    }

    /// The folder shown changed (drill, crumb, back/forward) or a different
    /// report arrived: the old layout and zoom no longer describe the view.
    fn view_changed(&mut self) {
        self.layout = None;
        self.viewport.reset();
    }

    fn report_label(&self) -> String {
        self.model
            .report()
            .map_or_else(String::new, |r| r.target.label.clone())
    }

    fn target_label(&self) -> String {
        match self.model.state() {
            ScanState::Scanning { target, .. }
            | ScanState::Finished { target, .. }
            | ScanState::Failed { target, .. }
            | ScanState::Cancelled { target }
            | ScanState::Invalidated { target } => target.label.clone(),
            ScanState::Idle => String::new(),
        }
    }
}

// ── lifecycle ────────────────────────────────────────────────────────────────

/// Creates the engine. Lists volumes once and starts nothing.
#[unsafe(no_mangle)]
pub extern "C" fn orbit_app_new() -> *mut OrbitApp {
    guard(std::ptr::null_mut(), || {
        Box::into_raw(Box::new(OrbitApp::with_provider(Box::new(MacVolumes))))
    })
}

/// Cancels any scan and releases the handle. Null is a no-op.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_app_free(handle: *mut OrbitApp) {
    if !handle.is_null() {
        // SAFETY: the caller gives up its only handle.
        guard((), || drop(unsafe { Box::from_raw(handle) }));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_string_free(text: *mut c_char) {
    if !text.is_null() {
        // SAFETY: only strings from `c_string` are handed out.
        drop(unsafe { CString::from_raw(text) });
    }
}

/// Engine version, e.g. `0.1.0`. Release with [`orbit_string_free`].
#[unsafe(no_mangle)]
pub extern "C" fn orbit_version() -> *mut c_char {
    c_string(orbit_core::VERSION)
}

/// Disk Usage when `code` is unknown, as it is the default.
fn metric_of(code: u32) -> SizeMetric {
    SizeMetric::from_code(code).unwrap_or(SizeMetric::DiskUsage)
}

/// What the metric `code` measures. Release with [`orbit_string_free`].
#[unsafe(no_mangle)]
pub extern "C" fn orbit_size_explanation(code: u32) -> *mut c_char {
    c_string(metric_of(code).explanation())
}

/// Display name of the metric `code`. Release with [`orbit_string_free`].
#[unsafe(no_mangle)]
pub extern "C" fn orbit_size_metric_name(code: u32) -> *mut c_char {
    c_string(metric_of(code).name())
}

/// The size metric in use: shown for the report and used by the next scan.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_size_metric(handle: *mut OrbitApp) -> u32 {
    guard(ORBIT_METRIC_DISK_USAGE, || {
        app(handle).map_or(ORBIT_METRIC_DISK_USAGE, |a| a.model.metric().code())
    })
}

/// Chooses the size metric. Never scans: a retained report is shown again in
/// the new metric, its drill, selection and zoom reset, and its `result_id`
/// changes so menus built before the switch are rejected as stale.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_set_size_metric(handle: *mut OrbitApp, code: u32) -> i32 {
    guard(ORBIT_ERR_BAD_ARGUMENT, || {
        let (Some(app), Some(metric)) = (app(handle), SizeMetric::from_code(code)) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        app.model.set_metric(metric);
        app.view_changed();
        ORBIT_OK
    })
}

/// Decimal size text shared with the Rust preview. Release with
/// [`orbit_string_free`].
#[unsafe(no_mangle)]
pub extern "C" fn orbit_format_bytes(bytes: u64) -> *mut c_char {
    c_string(&orbit_desktop::volume::format_bytes(bytes))
}

#[unsafe(no_mangle)]
pub extern "C" fn orbit_ring_width(max_r: f32, max_depth: u32) -> f32 {
    ring_width(max_r, max_depth)
}

// ── volumes and selection ────────────────────────────────────────────────────

/// Re-reads the volume list. Never starts a scan; it may clear the selection
/// and invalidate a result bound to a vanished volume.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_refresh(handle: *mut OrbitApp) {
    guard((), || {
        if let Some(app) = app(handle) {
            app.model.refresh();
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_volume_count(handle: *mut OrbitApp) -> u64 {
    guard(0, || {
        app(handle).map_or(0, |a| a.model.volumes().len() as u64)
    })
}

/// Fills `out` for volume `index`. Returns 0, or `ORBIT_ERR_BAD_ARGUMENT`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_volume_info(
    handle: *mut OrbitApp,
    index: u64,
    out: *mut OrbitVolume,
) -> i32 {
    guard(ORBIT_ERR_BAD_ARGUMENT, || {
        let Some(app) = app(handle) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        let Some(volume) = app.model.volumes().get(index as usize) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        let selected = app.model.selected().is_some_and(|s| s.id == volume.id);
        let info = OrbitVolume {
            capacity: volume.capacity_bytes.unwrap_or(0),
            available: volume.available_bytes.unwrap_or(0),
            has_capacity: u8::from(volume.capacity_bytes.is_some()),
            has_available: u8::from(volume.available_bytes.is_some()),
            read_only: u8::from(volume.read_only),
            kind: kind_code(volume.kind),
            selected: u8::from(selected),
            can_scan: u8::from(volume.scan_block_reason().is_none()),
            scans_data_volume: u8::from(matches!(
                volume.scan_plan,
                orbit_desktop::volume::ScanPlan::DataVolume(_)
            )),
        };
        if out.is_null() {
            return ORBIT_ERR_BAD_ARGUMENT;
        }
        // SAFETY: `out` is non-null and points to one `OrbitVolume`.
        unsafe { out.write(info) };
        ORBIT_OK
    })
}

/// Volume display name. Release with [`orbit_string_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_volume_name(handle: *mut OrbitApp, index: u64) -> *mut c_char {
    guard(std::ptr::null_mut(), || {
        app(handle)
            .and_then(|a| {
                a.model
                    .volumes()
                    .get(index as usize)
                    .map(|v| c_string(&v.name))
            })
            .unwrap_or(std::ptr::null_mut())
    })
}

/// Kind label and filesystem, e.g. `Disk image · apfs`. Release with
/// [`orbit_string_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_volume_detail(handle: *mut OrbitApp, index: u64) -> *mut c_char {
    guard(std::ptr::null_mut(), || {
        app(handle)
            .and_then(|a| {
                a.model
                    .volumes()
                    .get(index as usize)
                    .map(|v| c_string(&format!("{} · {}", v.kind.label(), v.filesystem)))
            })
            .unwrap_or(std::ptr::null_mut())
    })
}

/// Why Scan is unavailable for the volume, or null when it is available.
/// Release with [`orbit_string_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_volume_block_reason(
    handle: *mut OrbitApp,
    index: u64,
) -> *mut c_char {
    guard(std::ptr::null_mut(), || {
        app(handle)
            .and_then(|a| a.model.volumes().get(index as usize))
            .and_then(|v| v.scan_block_reason())
            .map_or(std::ptr::null_mut(), c_string)
    })
}

/// Selects volume `index`, or clears the selection when `index` is out of
/// range (pass `u64::MAX`). Never scans.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_select_volume(handle: *mut OrbitApp, index: u64) {
    guard((), || {
        if let Some(app) = app(handle) {
            let id = app
                .model
                .volumes()
                .get(index as usize)
                .map(|v| v.id.clone());
            app.model.select(id);
        }
    });
}

// ── scanning ─────────────────────────────────────────────────────────────────

/// The Scan button for the selected volume. Writes the scan ID to
/// `scan_id_out` on success.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_scan_selected(handle: *mut OrbitApp, scan_id_out: *mut u64) -> i32 {
    guard(ORBIT_ERR_BAD_ARGUMENT, || {
        let Some(app) = app(handle) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        match app.model.scan_selected() {
            Ok(id) => {
                if !scan_id_out.is_null() {
                    // SAFETY: non-null and points to one u64.
                    unsafe { scan_id_out.write(id.0) };
                }
                ORBIT_OK
            }
            Err(error) => start_code(&error),
        }
    })
}

/// Scans a folder the user already confirmed (the native open panel runs in
/// Swift). `path` is raw OS bytes, not NUL-terminated text.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_scan_folder(
    handle: *mut OrbitApp,
    path: *const u8,
    len: usize,
    scan_id_out: *mut u64,
) -> i32 {
    guard(ORBIT_ERR_BAD_ARGUMENT, || {
        let Some(app) = app(handle) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        if path.is_null() || len == 0 {
            return ORBIT_ERR_BAD_ARGUMENT;
        }
        // SAFETY: the caller promises `path` points to `len` readable bytes.
        let bytes = unsafe { std::slice::from_raw_parts(path, len) };
        let root = PathBuf::from(OsStr::from_bytes(bytes));
        match app.model.choose_folder(&mut Confirmed(Some(root))) {
            Ok(Some(id)) => {
                if !scan_id_out.is_null() {
                    // SAFETY: non-null and points to one u64.
                    unsafe { scan_id_out.write(id.0) };
                }
                ORBIT_OK
            }
            Ok(None) => ORBIT_ERR_BAD_ARGUMENT,
            Err(error) => start_code(&error),
        }
    })
}

/// True while Choose Folder… may be used.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_can_choose_folder(handle: *mut OrbitApp) -> u8 {
    guard(0, || {
        app(handle).map_or(0, |a| u8::from(a.model.can_choose_folder()))
    })
}

/// 0 when Scan may act, otherwise the reason code.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_can_scan(handle: *mut OrbitApp) -> i32 {
    guard(ORBIT_ERR_BAD_ARGUMENT, || {
        app(handle).map_or(ORBIT_ERR_BAD_ARGUMENT, |a| match a.model.can_scan() {
            Ok(()) => ORBIT_OK,
            Err(error) => start_code(&error),
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_cancel(handle: *mut OrbitApp) {
    guard((), || {
        if let Some(app) = app(handle) {
            app.model.cancel();
        }
    });
}

/// Applies pending scan events and fills `out`. Never starts a scan.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_poll(handle: *mut OrbitApp, out: *mut OrbitState) -> i32 {
    guard(ORBIT_ERR_BAD_ARGUMENT, || {
        let Some(app) = app(handle) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        app.model.poll();
        let mut state = OrbitState::default();
        match app.model.state() {
            ScanState::Idle => state.status = ORBIT_STATUS_IDLE,
            ScanState::Scanning { id, progress, .. } => {
                state.status = ORBIT_STATUS_SCANNING;
                state.scan_id = id.0;
                if let Some(p) = progress {
                    state.has_progress = 1;
                    state.entries_visited = p.entries_visited;
                    state.bytes_counted = p.bytes_counted;
                }
            }
            ScanState::Finished { .. } => {
                state.status = ORBIT_STATUS_FINISHED;
                state.scan_id = app.model.result_id().map_or(0, |id| id.0);
            }
            ScanState::Failed { .. } => state.status = ORBIT_STATUS_FAILED,
            ScanState::Cancelled { .. } => state.status = ORBIT_STATUS_CANCELLED,
            ScanState::Invalidated { .. } => state.status = ORBIT_STATUS_INVALIDATED,
        }
        let current = app.model.result_token().unwrap_or(0);
        if current != app.seen_report {
            app.seen_report = current;
            app.view_changed();
        }
        if let Some(report) = app.model.report() {
            state.has_report = 1;
            state.result_id = report.token;
            state.metric = report.summary.metric.code();
            state.complete = u8::from(report.summary.complete);
            state.logical_bytes = report.summary.logical_bytes;
            state.allocated_bytes = report.summary.allocated_bytes;
            state.presented_bytes = report.summary.presented_bytes();
            state.regular_files = report.summary.regular_files;
            state.directories = report.summary.directories;
            state.policy_skips = report.summary.policy_skips;
            state.unreadable = report.summary.unreadable;
        }
        state.screen = u8::from(matches!(app.model.screen(), Screen::Report(_)));
        state.can_back = u8::from(app.model.can_go_back());
        state.can_forward = u8::from(app.model.can_go_forward());
        if out.is_null() {
            return ORBIT_ERR_BAD_ARGUMENT;
        }
        // SAFETY: `out` is non-null and points to one `OrbitState`.
        unsafe { out.write(state) };
        ORBIT_OK
    })
}

/// Label of the current target (volume name or folder name). Release with
/// [`orbit_string_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_target_label(handle: *mut OrbitApp) -> *mut c_char {
    guard(std::ptr::null_mut(), || {
        app(handle).map_or(std::ptr::null_mut(), |a| c_string(&a.target_label()))
    })
}

/// Failure text when the state is Failed, else null. Release with
/// [`orbit_string_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_failure_message(handle: *mut OrbitApp) -> *mut c_char {
    guard(std::ptr::null_mut(), || {
        app(handle).map_or(std::ptr::null_mut(), |a| match a.model.state() {
            ScanState::Failed { message, .. } => c_string(message),
            _ => std::ptr::null_mut(),
        })
    })
}

// ── chart and list ───────────────────────────────────────────────────────────

/// Chart summary for the current result. `available` is 0 without a result.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_chart_info(handle: *mut OrbitApp, out: *mut OrbitChart) -> i32 {
    guard(ORBIT_ERR_BAD_ARGUMENT, || {
        let (Some(app), false) = (app(handle), out.is_null()) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        let info = app
            .model
            .chart()
            .map_or_else(OrbitChart::default, |chart| OrbitChart {
                available: 1,
                drill_len: chart.drill_path().len() as u64,
                ranked_len: chart.ranked_len() as u64,
                cursor: chart.cursor().map_or(-1, |c| c as i64),
                drill_size: chart.drill_size(),
                has_selection: u8::from(chart.selected_path().is_some()),
            });
        // SAFETY: `out` is non-null and points to one `OrbitChart`.
        unsafe { out.write(info) };
        ORBIT_OK
    })
}

/// Writes the drill-root index path; returns its length.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_drill_path(handle: *mut OrbitApp, out: *mut u64, cap: usize) -> i64 {
    guard(-1, || {
        app(handle)
            .and_then(|a| {
                a.model
                    .chart()
                    .map(|c| copy_indices(c.drill_path(), out, cap))
            })
            .unwrap_or(-1)
    })
}

/// Rebuilds the breadcrumbs for the current view and returns their count.
/// Read each with [`orbit_crumb_info`] and [`orbit_crumb_label`]; the list is
/// valid until the next call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_crumbs_build(handle: *mut OrbitApp) -> u64 {
    guard(0, || {
        let Some(app) = app(handle) else { return 0 };
        app.crumbs = app.model.breadcrumbs();
        app.crumbs.len() as u64
    })
}

/// Role of crumb `index`: 0 context above the scan root (not navigable),
/// 1 the scan root, 2 a folder inside the scanned tree. Returns -1 when out
/// of range.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_crumb_info(handle: *mut OrbitApp, index: u64) -> i32 {
    guard(-1, || {
        app(handle)
            .and_then(|a| a.crumbs.get(index as usize))
            .map_or(-1, |c| match c.role {
                CrumbRole::Context => 0,
                CrumbRole::ScanRoot => 1,
                CrumbRole::Folder => 2,
            })
    })
}

/// Label of crumb `index`. Release with [`orbit_string_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_crumb_label(handle: *mut OrbitApp, index: u64) -> *mut c_char {
    guard(std::ptr::null_mut(), || {
        app(handle)
            .and_then(|a| a.crumbs.get(index as usize))
            .map_or(std::ptr::null_mut(), |c| c_string(&c.label))
    })
}

/// Navigates the cached result to crumb `index`. Context crumbs do nothing
/// (`ORBIT_ERR_NOT_APPLICABLE`). Never starts a scan.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_crumb_go(handle: *mut OrbitApp, index: u64) -> i32 {
    guard(ORBIT_ERR_BAD_ARGUMENT, || {
        let Some(app) = app(handle) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        let Some(target) = app.crumbs.get(index as usize).map(|c| c.drill_to.clone()) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        match target {
            Some(path) => {
                app.model.drill_to(path);
                app.view_changed();
                ORBIT_OK
            }
            None => ORBIT_ERR_NOT_APPLICABLE,
        }
    })
}

// ── screens and history ──────────────────────────────────────────────────────

/// Back one step. Re-shows cached state; never scans.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_go_back(handle: *mut OrbitApp) {
    guard((), || {
        if let Some(app) = app(handle) {
            app.model.go_back();
            app.view_changed();
        }
    });
}

/// Forward one step. Re-shows cached state; never scans.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_go_forward(handle: *mut OrbitApp) {
    guard((), || {
        if let Some(app) = app(handle) {
            app.model.go_forward();
            app.view_changed();
        }
    });
}

/// Shows Disks & Folders. Keeps the report; starts nothing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_show_picker(handle: *mut OrbitApp) {
    guard((), || {
        if let Some(app) = app(handle) {
            app.model.show_picker();
        }
    });
}

/// Shows the retained report. Returns 0, or `ORBIT_ERR_STALE_RESULT` when the
/// session holds none.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_show_report(handle: *mut OrbitApp) -> i32 {
    guard(ORBIT_ERR_BAD_ARGUMENT, || {
        let Some(app) = app(handle) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        if app.model.show_report() {
            app.view_changed();
            ORBIT_OK
        } else {
            ORBIT_ERR_STALE_RESULT
        }
    })
}

/// A path of the current report as the user should read it, with the backing
/// Data mount prefix hidden for a verified startup volume. Release with
/// [`orbit_string_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_display_path(
    handle: *mut OrbitApp,
    path: *const u8,
    len: usize,
) -> *mut c_char {
    guard(std::ptr::null_mut(), || {
        let Some(app) = app(handle) else {
            return std::ptr::null_mut();
        };
        if path.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: the caller promises `path` points to `len` readable bytes.
        let bytes = unsafe { std::slice::from_raw_parts(path, len) };
        let shown = app
            .model
            .display_path(std::path::Path::new(OsStr::from_bytes(bytes)));
        c_string(&shown)
    })
}

/// Label of the retained report's scan (for the report heading). Release with
/// [`orbit_string_free`]; null without a report.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_report_label(handle: *mut OrbitApp) -> *mut c_char {
    guard(std::ptr::null_mut(), || {
        app(handle).map_or(std::ptr::null_mut(), |a| {
            if a.model.report().is_some() {
                c_string(&a.report_label())
            } else {
                std::ptr::null_mut()
            }
        })
    })
}

/// Row `index` of the ranked list for the current drill root.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_row_info(
    handle: *mut OrbitApp,
    index: u64,
    out: *mut OrbitRow,
) -> i32 {
    guard(ORBIT_ERR_BAD_ARGUMENT, || {
        let (Some(app), false) = (app(handle), out.is_null()) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        let Some(chart) = app.model.chart() else {
            return ORBIT_ERR_STALE_RESULT;
        };
        let Some(entry) = chart.ranked_entry(index as usize) else {
            return ORBIT_ERR_STALE_PATH;
        };
        let row = OrbitRow {
            size: entry.size,
            fraction: entry.fraction,
            child_index: *entry.path.last().expect("ranked entry is a child") as u64,
            is_dir: u8::from(entry.is_directory),
            incomplete: u8::from(entry.incomplete),
            selected: u8::from(chart.is_selected(&entry.path)),
        };
        // SAFETY: `out` is non-null and points to one `OrbitRow`.
        unsafe { out.write(row) };
        ORBIT_OK
    })
}

/// Display name of row `index`. Release with [`orbit_string_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_row_name(handle: *mut OrbitApp, index: u64) -> *mut c_char {
    guard(std::ptr::null_mut(), || {
        app(handle)
            .and_then(|a| a.model.chart())
            .and_then(|c| c.ranked_entry(index as usize))
            .map_or(std::ptr::null_mut(), |e| c_string(&e.name))
    })
}

/// Lays out the sunburst for the current drill root fitted to `fit_radius`
/// (points) and returns the number of shown arcs (0 without a report).
///
/// Arcs whose length at the default fit scale is under the documented
/// screen-space threshold (`MIN_ARC_PX`, see [`orbit_min_arc_px`]) are
/// omitted and have no hit target, but stay in the list, the totals and the
/// angle arithmetic. The result does not depend on the viewport, so pinching
/// never changes which arcs exist. Read arc `i` with [`orbit_segment_info`];
/// the layout stays valid until the next call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_layout_build(handle: *mut OrbitApp, fit_radius: f64) -> u64 {
    guard(0, || {
        let Some(app) = app(handle) else { return 0 };
        app.layout = app
            .model
            .chart()
            .map(|c| visible_layout(c.sunburst_segments(), fit_radius));
        app.layout.as_ref().map_or(0, |l| l.segments.len() as u64)
    })
}

/// The shortest arc length, in points at the default fit scale, that is
/// still drawn and hit-testable.
#[unsafe(no_mangle)]
pub extern "C" fn orbit_min_arc_px() -> f64 {
    orbit_desktop::geometry::MIN_ARC_PX
}

/// Ring width in chart space of the current layout, or 0 without one.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_layout_ring_width(handle: *mut OrbitApp) -> f64 {
    guard(0.0, || {
        app(handle)
            .and_then(|a| a.layout.as_ref())
            .map_or(0.0, |l| l.ring_w)
    })
}

/// Deepest shown ring of the current layout.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_layout_max_depth(handle: *mut OrbitApp) -> u32 {
    guard(0, || {
        app(handle)
            .and_then(|a| a.layout.as_ref())
            .map_or(0, |l| l.max_depth)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_segment_info(
    handle: *mut OrbitApp,
    index: u64,
    out: *mut OrbitSegment,
) -> i32 {
    guard(ORBIT_ERR_BAD_ARGUMENT, || {
        let (Some(app), false) = (app(handle), out.is_null()) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        let Some(seg) = app
            .layout
            .as_ref()
            .and_then(|l| l.segments.get(index as usize))
        else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        let drill_len = app.model.chart().map_or(0, |c| c.drill_path().len());
        let info = OrbitSegment {
            start: seg.start,
            end: seg.end,
            depth: seg.depth,
            // Display rank, shared with the list's color markers.
            branch: seg
                .path
                .get(drill_len)
                .and_then(|&i| app.model.chart()?.row_for_child(i))
                .map_or(ORBIT_NO_BRANCH, |row| row as u32),
            size: seg.size,
            is_dir: u8::from(seg.is_directory),
            incomplete: u8::from(seg.incomplete),
            selected: u8::from(app.model.chart().is_some_and(|c| c.is_selected(&seg.path))),
        };
        // SAFETY: `out` is non-null and points to one `OrbitSegment`.
        unsafe { out.write(info) };
        ORBIT_OK
    })
}

/// Hit test of a screen point `(x, y)` relative to the view centre, through
/// the current zoom/pan and the current layout. This is the only hit test:
/// drawing uses the same layout and the same viewport transform. Writes the
/// item's index path; returns its length, or -1 for a miss (outside the
/// rings, or on an omitted tiny arc). The centre disc is the drill root.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_hit_test(
    handle: *mut OrbitApp,
    x: f64,
    y: f64,
    out: *mut u64,
    cap: usize,
) -> i64 {
    guard(-1, || {
        let Some(app) = app(handle) else { return -1 };
        let Some(layout) = &app.layout else { return -1 };
        hit_screen(layout, &app.viewport, x, y).map_or(-1, |path| copy_indices(&path, out, cap))
    })
}

// ── zoom and pan ─────────────────────────────────────────────────────────────

/// Current zoom and pan: `[scale, tx, ty]` written to `out` (3 doubles).
/// `screen = chart * scale + (tx, ty)`, relative to the view centre.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_viewport(handle: *mut OrbitApp, out: *mut f64) -> i32 {
    guard(ORBIT_ERR_BAD_ARGUMENT, || {
        let (Some(app), false) = (app(handle), out.is_null()) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        let (tx, ty) = app.viewport.offset();
        // SAFETY: `out` is non-null and points to three doubles.
        unsafe {
            out.write(app.viewport.scale());
            out.add(1).write(tx);
            out.add(2).write(ty);
        }
        ORBIT_OK
    })
}

/// Multiplies the zoom by `factor` about the screen point `(x, y)` (relative
/// to the view centre). Changes no folder, selection or layout.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_zoom_about(handle: *mut OrbitApp, x: f64, y: f64, factor: f64) {
    guard((), || {
        if let Some(app) = app(handle) {
            let fit = app.layout.as_ref().map_or(0.0, |l| l.fit_radius);
            app.viewport.zoom_about(x, y, factor, fit);
        }
    });
}

/// Pans by a screen-space delta (limited to the zoomed chart).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_pan(handle: *mut OrbitApp, dx: f64, dy: f64) {
    guard((), || {
        if let Some(app) = app(handle) {
            let fit = app.layout.as_ref().map_or(0.0, |l| l.fit_radius);
            app.viewport.pan(dx, dy, fit);
        }
    });
}

/// Reset Zoom: back to the fitted chart.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_reset_zoom(handle: *mut OrbitApp) {
    guard((), || {
        if let Some(app) = app(handle) {
            app.viewport.reset();
        }
    });
}

// ── scan issues ──────────────────────────────────────────────────────────────

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct OrbitIssues {
    pub available: u8,
    pub unreadable: u64,
    pub symlinks: u64,
    pub other_filesystems: u64,
    pub special_files: u64,
    /// Retained unreadable entries (a prefix of the traversal).
    pub unreadable_listed: u64,
    /// Retained intentional skips.
    pub skipped_listed: u64,
    pub unreadable_truncated: u8,
    pub skipped_truncated: u8,
    /// 1 when unreadable entries make the result incomplete.
    pub incomplete: u8,
}

/// Exact Scan Issues counts for the retained report, and the numbers of
/// retained paths. Also (re)builds the entry list read by
/// [`orbit_issue_info`]: unreadable entries first, then intentional skips.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_issues_build(handle: *mut OrbitApp, out: *mut OrbitIssues) -> i32 {
    guard(ORBIT_ERR_BAD_ARGUMENT, || {
        let (Some(app), false) = (app(handle), out.is_null()) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        let Some(report) = app.model.issues() else {
            app.issues.clear();
            app.issue_counts = IssueReport::default();
            // SAFETY: `out` is non-null and points to one `OrbitIssues`.
            unsafe { out.write(OrbitIssues::default()) };
            return ORBIT_OK;
        };
        let info = OrbitIssues {
            available: 1,
            unreadable: report.unreadable,
            symlinks: report.symlinks,
            other_filesystems: report.other_filesystems,
            special_files: report.special_files,
            unreadable_listed: report.unreadable_entries.len() as u64,
            skipped_listed: report.skipped_entries.len() as u64,
            unreadable_truncated: u8::from(report.unreadable_truncated()),
            skipped_truncated: u8::from(report.skipped_truncated()),
            incomplete: u8::from(report.is_incomplete()),
        };
        app.issues = report
            .unreadable_entries
            .iter()
            .chain(&report.skipped_entries)
            .cloned()
            .collect();
        app.issue_counts = report;
        // SAFETY: `out` is non-null and points to one `OrbitIssues`.
        unsafe { out.write(info) };
        ORBIT_OK
    })
}

/// Reason code of entry `index`: 0 unreadable, 1 symbolic link, 2 other
/// filesystem, 3 special file. -1 when out of range.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_issue_info(handle: *mut OrbitApp, index: u64) -> i32 {
    guard(-1, || {
        app(handle)
            .and_then(|a| a.issues.get(index as usize))
            .map_or(-1, |e| match e.kind {
                IssueKind::Unreadable => 0,
                IssueKind::Symlink => 1,
                IssueKind::OtherFilesystem => 2,
                IssueKind::SpecialFile => 3,
            })
    })
}

/// Reason text of entry `index` (for example `Could not be read: Permission
/// denied`). Never contains a size. Release with [`orbit_string_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_issue_reason(handle: *mut OrbitApp, index: u64) -> *mut c_char {
    guard(std::ptr::null_mut(), || {
        app(handle)
            .and_then(|a| a.issues.get(index as usize))
            .map_or(std::ptr::null_mut(), |e| {
                if e.detail.is_empty() {
                    c_string(e.kind.label())
                } else {
                    c_string(&format!("{}: {}", e.kind.label(), e.detail))
                }
            })
    })
}

/// Path of entry `index` as raw bytes (see [`orbit_item_path`] for the
/// buffer convention). Returns the length needed, or -1 when out of range.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_issue_path(
    handle: *mut OrbitApp,
    index: u64,
    out: *mut u8,
    cap: usize,
) -> i64 {
    guard(-1, || {
        app(handle)
            .and_then(|a| a.issues.get(index as usize))
            .map_or(-1, |e| copy_bytes(e.path.as_os_str().as_bytes(), out, cap))
    })
}

/// Writes the selected item's index path; returns its length, or -1 when
/// nothing is selected.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_selected_path(
    handle: *mut OrbitApp,
    out: *mut u64,
    cap: usize,
) -> i64 {
    guard(-1, || {
        app(handle)
            .and_then(|a| a.model.chart())
            .and_then(|c| c.selected_path().map(|p| copy_indices(p, out, cap)))
            .unwrap_or(-1)
    })
}

/// Selects the item at `path` (a repeat toggles it off) and moves the
/// keyboard cursor to it when it is a row of the current list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_select_path(
    handle: *mut OrbitApp,
    result_id: u64,
    path: *const u64,
    len: usize,
) -> i32 {
    guard(ORBIT_ERR_BAD_ARGUMENT, || {
        let Some(app) = app(handle) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        if let Err(code) = app.current_result(result_id) {
            return code;
        }
        let Some(path) = read_path(path, len) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        let Some(chart) = app.model.chart_mut() else {
            return ORBIT_ERR_STALE_RESULT;
        };
        if chart.resolve(&path).is_none() {
            return ORBIT_ERR_STALE_PATH;
        }
        chart.focus(&path);
        chart.select(path);
        ORBIT_OK
    })
}

/// Drills into the directory at `path` (empty path = scan root).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_drill_to(
    handle: *mut OrbitApp,
    result_id: u64,
    path: *const u64,
    len: usize,
) -> i32 {
    guard(ORBIT_ERR_BAD_ARGUMENT, || {
        let Some(app) = app(handle) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        if let Err(code) = app.current_result(result_id) {
            return code;
        }
        let Some(path) = read_path(path, len) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        let Some(chart) = app.model.chart_mut() else {
            return ORBIT_ERR_STALE_RESULT;
        };
        match chart.resolve(&path) {
            Some(node) if node.is_directory() => {
                app.model.drill_to(path);
                app.view_changed();
                ORBIT_OK
            }
            Some(_) => ORBIT_ERR_NOT_APPLICABLE,
            None => ORBIT_ERR_STALE_PATH,
        }
    })
}

/// Keyboard navigation. Returns 1 when the view changed, 0 when not.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_navigate(handle: *mut OrbitApp, action: u32) -> i32 {
    guard(ORBIT_ERR_BAD_ARGUMENT, || {
        let action = match action {
            ORBIT_NAV_UP => NavAction::Up,
            ORBIT_NAV_DOWN => NavAction::Down,
            ORBIT_NAV_DRILL_IN => NavAction::DrillIn,
            ORBIT_NAV_DRILL_OUT => NavAction::DrillOut,
            _ => return ORBIT_ERR_BAD_ARGUMENT,
        };
        match app(handle) {
            Some(app) if app.model.chart().is_some() => {
                let before = app.model.chart().map(|c| c.drill_path().clone());
                let moved = app.model.navigate(action) == orbit_desktop::chart::NavEffect::Repaint;
                // Moving the cursor keeps the zoom; changing folder resets it.
                if before.as_ref() != app.model.chart().map(|c| c.drill_path()) {
                    app.view_changed();
                }
                i32::from(moved)
            }
            _ => ORBIT_ERR_STALE_RESULT,
        }
    })
}

// ── actions ──────────────────────────────────────────────────────────────────

fn action_code(action: ContextAction) -> u32 {
    match action {
        ContextAction::Expand => ORBIT_ACTION_EXPAND,
        ContextAction::Preview => ORBIT_ACTION_PREVIEW,
        ContextAction::ShowInFinder => ORBIT_ACTION_SHOW_IN_FINDER,
        ContextAction::OpenInTerminal => ORBIT_ACTION_OPEN_IN_TERMINAL,
        ContextAction::MoveToCollector => ORBIT_ACTION_MOVE_TO_COLLECTOR,
    }
}

/// The ordered actions for the item at `path`, as codes in `out`. Returns the
/// count, or a negative error. Directories get Expand first; Move to
/// Collector is always present and always disabled (see
/// [`orbit_action_enabled`]).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_actions_for(
    handle: *mut OrbitApp,
    result_id: u64,
    path: *const u64,
    len: usize,
    out: *mut u32,
    cap: usize,
) -> i32 {
    guard(ORBIT_ERR_BAD_ARGUMENT, || {
        let Some(app) = app(handle) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        let result = match app.current_result(result_id) {
            Ok(r) => r,
            Err(code) => return code,
        };
        let Some(path) = read_path(path, len) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        let Some(target) = resolve_target(&result, &path) else {
            return ORBIT_ERR_STALE_PATH;
        };
        let actions = actions_for(&target);
        if !out.is_null() {
            for (i, action) in actions.iter().take(cap).enumerate() {
                // SAFETY: `out` is valid for `cap` entries; `i < cap`.
                unsafe { out.add(i).write(action_code(*action)) };
            }
        }
        actions.len() as i32
    })
}

fn action_from(code: u32) -> Option<ContextAction> {
    Some(match code {
        ORBIT_ACTION_EXPAND => ContextAction::Expand,
        ORBIT_ACTION_PREVIEW => ContextAction::Preview,
        ORBIT_ACTION_SHOW_IN_FINDER => ContextAction::ShowInFinder,
        ORBIT_ACTION_OPEN_IN_TERMINAL => ContextAction::OpenInTerminal,
        ORBIT_ACTION_MOVE_TO_COLLECTOR => ContextAction::MoveToCollector,
        _ => return None,
    })
}

/// Label for an action code. Release with [`orbit_string_free`].
#[unsafe(no_mangle)]
pub extern "C" fn orbit_action_label(action: u32) -> *mut c_char {
    action_from(action).map_or(std::ptr::null_mut(), |a| c_string(a.label()))
}

#[unsafe(no_mangle)]
pub extern "C" fn orbit_action_enabled(action: u32) -> u8 {
    action_from(action).map_or(0, |a| u8::from(a.is_enabled()))
}

/// The absolute filesystem path of an item as raw bytes, written into `out`;
/// returns the length needed, or a negative error. The caller turns the bytes
/// into a file URL; nothing here builds a shell string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_item_path(
    handle: *mut OrbitApp,
    result_id: u64,
    path: *const u64,
    len: usize,
    out: *mut u8,
    cap: usize,
) -> i64 {
    guard(i64::from(ORBIT_ERR_BAD_ARGUMENT), || {
        let Some(app) = app(handle) else {
            return i64::from(ORBIT_ERR_BAD_ARGUMENT);
        };
        let result = match app.current_result(result_id) {
            Ok(r) => r,
            Err(code) => return i64::from(code),
        };
        let Some(path) = read_path(path, len) else {
            return i64::from(ORBIT_ERR_BAD_ARGUMENT);
        };
        match resolve_target(&result, &path) {
            Some(target) => copy_bytes(target.path.as_os_str().as_bytes(), out, cap),
            None => i64::from(ORBIT_ERR_STALE_PATH),
        }
    })
}

/// The path an Open in Terminal action uses: a folder itself, a file's
/// parent. Same byte-buffer contract as [`orbit_item_path`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_terminal_path(
    handle: *mut OrbitApp,
    result_id: u64,
    path: *const u64,
    len: usize,
    out: *mut u8,
    cap: usize,
) -> i64 {
    guard(i64::from(ORBIT_ERR_BAD_ARGUMENT), || {
        let Some(app) = app(handle) else {
            return i64::from(ORBIT_ERR_BAD_ARGUMENT);
        };
        let result = match app.current_result(result_id) {
            Ok(r) => r,
            Err(code) => return i64::from(code),
        };
        let Some(path) = read_path(path, len) else {
            return i64::from(ORBIT_ERR_BAD_ARGUMENT);
        };
        match resolve_target(&result, &path) {
            Some(target) => copy_bytes(target.terminal_path().as_os_str().as_bytes(), out, cap),
            None => i64::from(ORBIT_ERR_STALE_PATH),
        }
    })
}

/// Checks that an item still exists on disk, without following the final
/// symlink. Returns 0 or `ORBIT_ERR_MISSING_PATH`; stale result/path codes
/// apply as for the other item calls.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn orbit_item_exists(
    handle: *mut OrbitApp,
    result_id: u64,
    path: *const u64,
    len: usize,
) -> i32 {
    guard(ORBIT_ERR_BAD_ARGUMENT, || {
        let Some(app) = app(handle) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        let result = match app.current_result(result_id) {
            Ok(r) => r,
            Err(code) => return code,
        };
        let Some(path) = read_path(path, len) else {
            return ORBIT_ERR_BAD_ARGUMENT;
        };
        match resolve_target(&result, &path) {
            Some(target) if std::fs::symlink_metadata(&target.path).is_ok() => ORBIT_OK,
            Some(_) => ORBIT_ERR_MISSING_PATH,
            None => ORBIT_ERR_STALE_PATH,
        }
    })
}
