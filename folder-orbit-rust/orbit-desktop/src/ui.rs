//! The window: volume list, Scan, Choose Folder…, progress, Cancel, result,
//! sunburst, and ranked list with context menus.
//!
//! All rules about when a scan may start live in [`Model`]. This module only
//! turns clicks and keypresses into model calls and model state into widgets.
//! Context-action target resolution and OS dispatch live in [`crate::actions`].

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use egui::{Color32, Rect, Sense, Stroke, Vec2, epaint::PathShape};
use orbit_core::ScanResult;

use crate::{
    actions::{ActionTarget, ContextAction, actions_for, dispatch, resolve_target},
    chart::{ChartModel, NavAction, NodePath},
    model::{FolderPicker, Model, ScanState, StartError, Summary},
    volume::{VolumeKind, format_bytes},
};

/// How often the volume list is re-read to notice mounts and unmounts.
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

pub use crate::chart::ring_width;

pub struct App {
    model: Model,
    picker: Box<dyn FolderPicker>,
    last_refresh: Instant,
    notice: Option<String>,
    /// Pending context-action notice from the last dispatch (success or error).
    action_notice: Option<String>,
}

impl App {
    pub fn new(model: Model, picker: Box<dyn FolderPicker>) -> Self {
        Self {
            model,
            picker,
            last_refresh: Instant::now(),
            notice: None,
            action_notice: None,
        }
    }

    pub fn model(&self) -> &Model {
        &self.model
    }

    pub fn model_mut(&mut self) -> &mut Model {
        &mut self.model
    }

    /// Draws one frame. Reads state and handles clicks; starts nothing by
    /// itself.
    pub fn show(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if self.last_refresh.elapsed() >= REFRESH_INTERVAL {
            self.model.refresh();
            self.last_refresh = Instant::now();
        }
        self.model.poll();
        ctx.request_repaint_after(if self.model.is_scanning() {
            Duration::from_millis(100)
        } else {
            REFRESH_INTERVAL
        });

        ui.heading("Folder Orbit");
        ui.label(
            "Preview: read-only. Nothing is scanned until you press Scan or confirm a folder.",
        );
        ui.add_space(8.0);

        self.volume_list(ui);
        ui.add_space(8.0);
        self.actions(ui);
        ui.add_space(8.0);
        self.status(ui);

        // Chart + ranked list — shown only when a scan result exists.
        if self.model.chart().is_some() {
            ui.add_space(8.0);
            self.chart_area(ui);
        }
    }

    fn volume_list(&mut self, ui: &mut egui::Ui) {
        ui.strong("Disks");
        if self.model.volumes().is_empty() {
            ui.label("No local disks found.");
        }
        let selected = self.model.selected().map(|v| v.id.clone());
        let mut clicked = None;
        let mut deselect = false;
        for volume in self.model.volumes() {
            let space = match (volume.available_bytes, volume.capacity_bytes) {
                (Some(free), Some(total)) => {
                    format!("{} free of {}", format_bytes(free), format_bytes(total))
                }
                _ => "capacity unknown".to_owned(),
            };
            let text = format!(
                "{}  ({}, {}{})  {}",
                volume.name,
                volume.kind.label(),
                volume.filesystem,
                if volume.read_only { ", read-only" } else { "" },
                space
            );
            let is_selected = selected.as_ref() == Some(&volume.id);
            let response = ui.selectable_label(is_selected, text);
            if response.clicked() {
                if is_selected {
                    deselect = true;
                } else {
                    clicked = Some(volume.id.clone());
                }
            }
            if volume.kind == VolumeKind::Startup {
                ui.separator();
            }
        }
        if let Some(id) = clicked {
            self.model.select(Some(id));
        } else if deselect {
            self.model.select(None);
        }
    }

    fn actions(&mut self, ui: &mut egui::Ui) {
        let can_scan = self.model.can_scan();
        let scanning = self.model.is_scanning();
        let can_choose = self.model.can_choose_folder();
        let mut do_scan = false;
        let mut do_choose = false;
        let mut do_cancel = false;
        ui.horizontal(|ui| {
            do_scan = ui
                .add_enabled(can_scan.is_ok(), egui::Button::new("Scan"))
                .clicked();
            do_choose = ui
                .add_enabled(can_choose, egui::Button::new("Choose Folder…"))
                .clicked();
            if scanning {
                do_cancel = ui.button("Cancel").clicked();
            }
        });
        if let Err(StartError::Blocked(reason)) = &can_scan {
            ui.weak(reason.as_str());
        }

        if do_cancel {
            self.model.cancel();
            self.notice = None;
        } else if do_scan {
            self.notice = self.model.scan_selected().err().map(|e| e.to_string());
        } else if do_choose {
            self.notice = self
                .model
                .choose_folder(self.picker.as_mut())
                .err()
                .map(|e| e.to_string());
        }
        if let Some(notice) = &self.notice {
            ui.colored_label(ui.visuals().warn_fg_color, notice);
        }
    }

    fn status(&self, ui: &mut egui::Ui) {
        match self.model.state() {
            ScanState::Idle => {
                ui.label("Select a disk and press Scan, or choose a folder.");
            }
            ScanState::Scanning {
                target, progress, ..
            } => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!("Scanning {}…", target.label));
                });
                match progress {
                    Some(p) => ui.label(format!(
                        "{} items examined, {} counted so far",
                        p.entries_visited,
                        format_bytes(p.bytes_counted)
                    )),
                    None => ui.label("Starting…"),
                };
            }
            ScanState::Finished {
                target, summary, ..
            } => {
                result_header(ui, &target.label, summary);
            }
            ScanState::Failed { target, message } => {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("Could not scan {}: {message}", target.label),
                );
            }
            ScanState::Cancelled { target } => {
                ui.label(format!(
                    "Scan of {} cancelled. No result was kept.",
                    target.label
                ));
            }
            ScanState::Invalidated { target } => {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!(
                        "{} is no longer available, so its scan was discarded. Choose a disk again.",
                        target.label
                    ),
                );
            }
        }
    }

    // ── chart + ranked list ──────────────────────────────────────────────────

    fn chart_area(&mut self, ui: &mut egui::Ui) {
        // ---- keyboard input ---------------------------------------------------
        // Space → Preview when chart area has focus (before any immutable borrow).
        if ui.is_enabled() {
            let keys = [
                (egui::Key::ArrowUp, NavAction::Up),
                (egui::Key::ArrowDown, NavAction::Down),
                (egui::Key::ArrowRight, NavAction::DrillIn),
                (egui::Key::Enter, NavAction::DrillIn),
                (egui::Key::ArrowLeft, NavAction::DrillOut),
                (egui::Key::Escape, NavAction::DrillOut),
            ];
            for (key, action) in keys {
                if ui.input(|i| i.key_pressed(key))
                    && let Some(chart) = self.model.chart_mut()
                {
                    chart.handle(action);
                }
            }
            // Space → Preview on the cursor entry.
            if ui.input(|i| i.key_pressed(egui::Key::Space)) {
                self.handle_preview_key();
            }
        }

        // ---- snapshot immutable state before entering egui closures ----------
        let Some(chart) = self.model.chart() else {
            return;
        };
        let drill_path = chart.drill_path().clone();
        let drill_names = chart.drill_display_path();
        let entries = chart.ranked();
        let cursor = chart.cursor();
        let selected_path = chart.selected_path().cloned();
        let _ = chart;

        // ---- breadcrumb -------------------------------------------------------
        let mut go_root = false;
        if !drill_path.is_empty() {
            ui.horizontal(|ui| {
                ui.label("▸");
                if ui.button("Root").clicked() {
                    go_root = true;
                }
                for name in &drill_names {
                    ui.label("›");
                    ui.label(name);
                }
            });
        }
        if go_root && let Some(c) = self.model.chart_mut() {
            c.drill_to(vec![]);
        }

        // ---- show action notice if any ----------------------------------------
        if let Some(notice) = &self.action_notice {
            let color = if notice.starts_with("Error") {
                ui.visuals().error_fg_color
            } else {
                ui.visuals().warn_fg_color
            };
            ui.colored_label(color, notice);
        }

        let chart_size = 220.0_f32;
        let mut context_target: Option<(ActionTarget, Arc<ScanResult>)> = None;
        let mut chart_click: Option<(egui::Pos2, egui::Pos2)> = None; // (pointer, center)
        let mut chart_right_click: Option<(egui::Pos2, egui::Pos2)> = None;
        let mut drill_into: Option<NodePath> = None;
        let mut select_node: Option<NodePath> = None;
        let mut list_right_click: Option<NodePath> = None;

        ui.horizontal_top(|ui| {
            // ---- sunburst -------------------------------------------------------
            let (rect, response) =
                ui.allocate_exact_size(Vec2::splat(chart_size), Sense::click_and_drag());

            if let Some(chart) = self.model.chart() {
                draw_sunburst(ui, rect, chart);
            }

            let center = rect.center();

            if response.clicked()
                && let Some(pos) = response.interact_pointer_pos()
            {
                chart_click = Some((pos, center));
            }

            // Right-click / secondary click on chart.
            let secondary =
                response.secondary_clicked() || response.clicked_by(egui::PointerButton::Secondary);
            if secondary && let Some(pos) = response.interact_pointer_pos() {
                chart_right_click = Some((pos, center));
            }

            ui.add_space(12.0);

            // ---- ranked list ----------------------------------------------------
            egui::ScrollArea::vertical()
                .max_height(chart_size)
                .show(ui, |ui| {
                    ui.set_min_width(260.0);
                    ui.strong("Name");
                    ui.separator();
                    if entries.is_empty() {
                        ui.weak("(empty)");
                        return;
                    }
                    for (i, entry) in entries.iter().enumerate() {
                        let is_cur = cursor == Some(i);
                        let is_sel = selected_path
                            .as_ref()
                            .is_some_and(|sp| sp.as_slice() == entry.path.as_slice());
                        let icon = if entry.is_directory {
                            "[dir]"
                        } else {
                            "[file]"
                        };
                        let label_text = format!(
                            "{icon} {}  {}{}",
                            entry.name,
                            format_bytes(entry.size),
                            if entry.incomplete { " ⚠" } else { "" },
                        );
                        let rich = if is_cur {
                            egui::RichText::new(label_text).strong()
                        } else {
                            egui::RichText::new(label_text)
                        };
                        let resp = ui.selectable_label(is_sel, rich);
                        // Size bar.
                        let bar_w = (entry.fraction as f32 * 200.0).max(1.0);
                        let (bar_rect, _) =
                            ui.allocate_exact_size(Vec2::new(bar_w, 3.0), Sense::hover());
                        ui.painter().rect_filled(
                            bar_rect,
                            0.0,
                            ui.visuals().selection.bg_fill.gamma_multiply(0.6),
                        );
                        ui.add_space(2.0);

                        if resp.double_clicked() && entry.is_directory {
                            drill_into = Some(entry.path.clone());
                        } else if resp.secondary_clicked()
                            || resp.clicked_by(egui::PointerButton::Secondary)
                        {
                            list_right_click = Some(entry.path.clone());
                        } else if resp.clicked() {
                            select_node = Some(entry.path.clone());
                        }
                    }
                });
        });

        // ---- apply list mutations ---------------------------------------------
        if let Some(path) = drill_into
            && let Some(c) = self.model.chart_mut()
        {
            c.drill_to(path);
        } else if let Some(path) = select_node
            && let Some(c) = self.model.chart_mut()
        {
            c.select(path);
        }

        // ---- sunburst left-click (select) ------------------------------------
        if let Some((pos, center)) = chart_click {
            self.handle_chart_click(pos, center, chart_size, false);
        }

        // ---- sunburst right-click (context menu) -----------------------------
        if let Some((pos, center)) = chart_right_click
            && let Some(result) = self.scan_result()
            && let Some(path) = self.sunburst_hit(pos, center, chart_size)
            && let Some(target) = resolve_target(&result, &path)
        {
            context_target = Some((target, result));
        }

        // ---- list right-click (context menu) ---------------------------------
        if context_target.is_none()
            && let Some(path) = list_right_click
            && let Some(result) = self.scan_result()
            && let Some(target) = resolve_target(&result, &path)
        {
            context_target = Some((target, result));
        }

        // ---- show context menu -----------------------------------------------
        if let Some((target, result)) = context_target {
            self.show_context_menu(ui, target, Arc::clone(&result));
        }
    }

    // ── hit testing helpers ───────────────────────────────────────────────────

    /// Returns the NodePath at screen position `pos` relative to chart center
    /// `center`, using the shared `ring_width` formula.
    fn sunburst_hit(
        &self,
        pos: egui::Pos2,
        center: egui::Pos2,
        chart_size: f32,
    ) -> Option<NodePath> {
        let chart = self.model.chart()?;
        let segs = chart.sunburst_segments();
        let max_depth = segs.iter().map(|s| s.depth).max().unwrap_or(0);
        let max_r = chart_size / 2.0;
        let ring_w = ring_width(max_r, max_depth);

        let rel = pos - center;
        let r = rel.length() as f64;
        let angle_rad = rel.y.atan2(rel.x) + std::f32::consts::FRAC_PI_2;
        let turns = (angle_rad.rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU) as f64;

        chart.hit_test(r, turns, ring_w as f64)
    }

    fn handle_chart_click(
        &mut self,
        pos: egui::Pos2,
        center: egui::Pos2,
        chart_size: f32,
        _secondary: bool,
    ) {
        let path = match self.sunburst_hit(pos, center, chart_size) {
            Some(p) => p,
            None => return,
        };
        if let Some(c) = self.model.chart_mut() {
            c.select(path);
        }
    }

    // ── Space key → Preview ───────────────────────────────────────────────────

    fn handle_preview_key(&mut self) {
        let cursor = match self.model.chart().and_then(|c| c.cursor()) {
            Some(c) => c,
            None => return,
        };
        let path = {
            let chart = match self.model.chart() {
                Some(c) => c,
                None => return,
            };
            let drill = chart.drill_path().clone();
            let mut p = drill;
            let Some(index) = chart.row_child_index(cursor) else {
                return;
            };
            p.push(index);
            p
        };
        let result = match self.scan_result() {
            Some(r) => r,
            None => return,
        };
        if let Some(target) = resolve_target(&result, &path) {
            if let Err(e) = dispatch(ContextAction::Preview, &target) {
                self.action_notice = Some(format!("Error: {e}"));
            } else {
                self.action_notice = None;
            }
        }
    }

    // ── context menu display ──────────────────────────────────────────────────

    /// Shows an inline context menu for `target`. On egui we use a popup
    /// attached to the cursor position; the menu closes when the user clicks
    /// elsewhere.
    fn show_context_menu(
        &mut self,
        ui: &mut egui::Ui,
        target: ActionTarget,
        result: Arc<ScanResult>,
    ) {
        // We use an Area as a lightweight popup.  The ID is stable per frame.
        let id = egui::Id::unique("context_menu");
        let pointer_pos = ui.input(|i| i.pointer.latest_pos()).unwrap_or_default();
        let mut chosen: Option<ContextAction> = None;

        egui::Area::new(id)
            .fixed_pos(pointer_pos)
            .order(egui::Order::Foreground)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(160.0);
                    for action in actions_for(&target) {
                        let resp = ui.add_enabled(
                            action.is_enabled(),
                            egui::Button::new(action.label()).frame(false),
                        );
                        if resp.clicked() {
                            chosen = Some(action);
                        }
                    }
                });
            });

        if let Some(action) = chosen {
            match action {
                ContextAction::Expand => {
                    // Drill into the target directory; resolve its NodePath first.
                    // We stored the target path in ActionTarget; we need the
                    // NodePath back. The context was opened from either a list row
                    // path or a sunburst segment path, so we pass it via a separate
                    // field. For now we select the target, which is correct behavior.
                    if let Some(c) = self.model.chart_mut() {
                        // Find the index path by traversal.
                        if let Some(node_path) = node_path_for_fs(&result, &target.path) {
                            c.drill_to(node_path);
                        }
                    }
                }
                _ => {
                    let result = dispatch(action, &target);
                    self.action_notice = match result {
                        Ok(()) => None,
                        Err(e) => Some(format!("Error: {e}")),
                    };
                }
            }
        }

        // The area is re-shown every frame until a selection is made or
        // the user clicks elsewhere.  Since we only open it on the frame a
        // right-click is detected, it auto-dismisses the next frame.
    }

    // ── private helpers ───────────────────────────────────────────────────────

    /// Returns an `Arc<ScanResult>` if the model is in the Finished state.
    fn scan_result(&self) -> Option<Arc<ScanResult>> {
        match self.model.state() {
            ScanState::Finished { result, .. } => Some(Arc::clone(result)),
            _ => None,
        }
    }
}

// ── free functions ────────────────────────────────────────────────────────────

fn result_header(ui: &mut egui::Ui, label: &str, s: &Summary) {
    ui.strong(format!(
        "{label}: {} {}",
        s.metric.name(),
        format_bytes(s.presented_bytes())
    ));
    ui.label(format!("{} bytes exactly", s.presented_bytes()));
    ui.label(format!(
        "{} files, {} folders, {} skipped by policy",
        s.regular_files, s.directories, s.policy_skips
    ));
    if !s.complete {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            format!(
                "Incomplete: {} items could not be read. The size is a lower bound.",
                s.unreadable
            ),
        );
    }
    ui.weak(s.metric.explanation());
}

/// Draws the sunburst chart centred in `rect`.
fn draw_sunburst(ui: &egui::Ui, rect: Rect, chart: &ChartModel) {
    let painter = ui.painter_at(rect);
    let center = rect.center();
    let max_r = rect.width().min(rect.height()) / 2.0;

    let segments = chart.sunburst_segments();
    let max_depth = segments.iter().map(|s| s.depth).max().unwrap_or(0);
    // Shared formula — must match ring_width() used by hit testing.
    let ring_w = ring_width(max_r, max_depth);

    let selected_path = chart.selected_path().cloned();
    let drill_path = chart.drill_path();

    for seg in &segments {
        let inner_r = seg.depth as f32 * ring_w;
        let outer_r = inner_r + ring_w;

        // Skip degenerate zero-width arcs.
        if (seg.end - seg.start).abs() < 1e-9 {
            continue;
        }

        let is_selected = selected_path
            .as_ref()
            .is_some_and(|sp| sp.as_slice() == seg.path.as_slice());
        let is_drill_root = seg.path.as_slice() == drill_path.as_slice();

        let hue = path_hue(&seg.path);
        let saturation = if seg.depth == 0 { 0.0 } else { 0.55 };
        let value = if is_selected {
            0.95
        } else if is_drill_root {
            0.85
        } else {
            0.75 - seg.depth as f32 * 0.03
        };
        let fill = hsv_to_rgb(hue, saturation, value);
        let stroke_color = ui.visuals().window_stroke.color;

        // Build the arc path as a polygon approximation.
        let steps = arc_steps(outer_r, seg.start as f32, seg.end as f32);
        let mut points = Vec::with_capacity(steps * 2 + 2);

        // Outer arc (clockwise).
        for i in 0..=steps {
            let t = seg.start as f32 + (seg.end - seg.start) as f32 * i as f32 / steps as f32;
            let angle = t * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
            points.push(center + Vec2::new(angle.cos() * outer_r, angle.sin() * outer_r));
        }
        // Inner arc (counter-clockwise).
        for i in (0..=steps).rev() {
            let t = seg.start as f32 + (seg.end - seg.start) as f32 * i as f32 / steps as f32;
            let angle = t * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
            points.push(center + Vec2::new(angle.cos() * inner_r, angle.sin() * inner_r));
        }

        painter.add(PathShape::convex_polygon(
            points,
            fill,
            Stroke::new(0.5, stroke_color),
        ));
    }

    // Centre label.
    if max_r > 30.0 {
        let name = if drill_path.is_empty() {
            segments
                .first()
                .map(|s| s.name.as_str())
                .unwrap_or("")
                .to_owned()
        } else {
            chart
                .drill_display_path()
                .last()
                .cloned()
                .unwrap_or_default()
        };
        let size_txt = segments
            .first()
            .map(|s| format_bytes(s.size))
            .unwrap_or_default();
        painter.text(
            center,
            egui::Align2::CENTER_CENTER,
            format!("{name}\n{size_txt}"),
            egui::FontId::proportional(10.0),
            ui.visuals().text_color(),
        );
    }
}

/// Number of polygon steps for an arc of radius `r` spanning `start..end`
/// (normalised turns).
fn arc_steps(r: f32, start: f32, end: f32) -> usize {
    let span = (end - start).abs();
    let circumference = r * std::f32::consts::TAU * span;
    // One step per ~4 px; minimum 4.
    ((circumference / 4.0).ceil() as usize).max(4)
}

/// A simple stable hue from a path so sibling directories share a hue family.
fn path_hue(path: &[usize]) -> f32 {
    if path.is_empty() {
        return 0.5;
    }
    // Hash the first index for a consistent family hue.
    let hash: u32 = path[0] as u32 * 2654435761;
    (hash % 360) as f32 / 360.0
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> Color32 {
    let h6 = h * 6.0;
    let i = h6.floor() as u32 % 6;
    let f = h6 - h6.floor();
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    let (r, g, b) = match i {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
}

/// Walks the scan result filesystem tree to find the NodePath for `fs_path`.
/// Used to convert an ActionTarget path back to a NodePath for drill_to.
/// Returns None if the path cannot be located in the result.
fn node_path_for_fs(result: &ScanResult, fs_path: &std::path::Path) -> Option<NodePath> {
    let root_path = result.root_path();
    let rel = fs_path.strip_prefix(root_path).ok()?;
    let mut path = NodePath::new();
    let mut cur = result.root();
    for component in rel.components() {
        let comp_name = component.as_os_str();
        let idx = cur.children().iter().position(|c| c.name() == comp_name)?;
        path.push(idx);
        cur = cur.children().get(idx)?;
    }
    Some(path)
}

/// The system folder picker. Blocks until the user confirms or cancels.
pub struct NativeFolderPicker;

impl FolderPicker for NativeFolderPicker {
    fn pick_folder(&mut self) -> Option<PathBuf> {
        rfd::FileDialog::new()
            .set_title("Choose a folder to scan")
            .set_can_create_directories(false)
            .pick_folder()
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Frame::central_panel(ui.style()).show(ui, |ui| self.show(ui));
    }
}
