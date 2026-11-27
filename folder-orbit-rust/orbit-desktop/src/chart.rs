//! Pure-logic chart model: sunburst + ranked list, selection, drill-down, and
//! keyboard navigation. No egui types; usable from SwiftUI later.
//!
//! # Node identity — stable index paths
//!
//! Every node is addressed by a **`NodePath`** (`Vec<usize>`): a sequence of
//! child indices from the scan root. An empty path is the scan root itself.
//! Index paths survive name changes (renamed files between scans), are
//! unambiguous even when siblings share a lossy display name, and go stale
//! predictably — [`ChartModel::resolve`] returns `None` for an out-of-range
//! index rather than silently reaching the wrong node.
//!
//! # Coordinate system for the sunburst
//!
//! Each [`SunburstSegment`] carries an angle span `[start, end)` in
//! **normalised turns** (0.0 = 12 o'clock, increasing clockwise; 1.0 = full
//! rotation).  Callers convert turns to radians however they prefer.
//!
//! # Ranked list
//!
//! [`ChartModel::ranked`] returns the direct children of the current
//! drill-down root, sorted largest-first in the displayed metric. Empty
//! folders and zero-byte files are included.
//!
//! # Selection
//!
//! Both chart clicks and list interactions feed a [`NodePath`] to
//! [`ChartModel::select`].  The model remembers at most one selected path and
//! toggles on a repeated call.
//!
//! # Keyboard navigation
//!
//! Arrow keys move the highlight cursor inside the ranked list.  Return or
//! Right drills into the highlighted directory.  Left or Escape exits to the
//! parent.  Space is passed through — callers can map it to Preview.
//!
//! The model holds the full result tree in an `Arc<ScanResult>` so there is
//! no tree copy; the ranked list borrows node references at display time only.

use std::{cell::OnceCell, sync::Arc};

use orbit_core::{Node, NodeKind, ScanResult, SizeMetric};

/// A stable path to a node: a sequence of child indices from the scan root.
/// An empty `NodePath` refers to the scan root itself.
pub type NodePath = Vec<usize>;

/// One segment in the sunburst ring, expressed in normalised turns.
/// 0.0 = 12 o'clock; clockwise; 1.0 = full rotation.
#[derive(Clone, Debug, PartialEq)]
pub struct SunburstSegment {
    /// Start angle (inclusive), normalised turns.
    pub start: f64,
    /// End angle (exclusive), normalised turns.
    pub end: f64,
    /// Ring depth: 0 = innermost (the drill-down root), increasing outward.
    pub depth: u32,
    /// Stable index path from the scan root.
    pub path: NodePath,
    /// Lossy display name for labels only. Do not use for identity.
    pub name: String,
    /// Bytes of this node in the result's presented size metric.
    pub size: u64,
    /// True when this node or any descendant is incomplete.
    pub incomplete: bool,
    /// True when this node is a directory.
    pub is_directory: bool,
}

/// One row in the ranked list.
#[derive(Clone, Debug)]
pub struct RankedEntry {
    /// Stable index path from the scan root.
    pub path: NodePath,
    /// Lossy display name for labels only. Do not use for identity.
    pub name: String,
    pub size: u64,
    pub is_directory: bool,
    pub incomplete: bool,
    /// Fraction of the drill-down root's total size in `[0.0, 1.0]`.
    /// When all children are zero-byte each gets an equal share.
    pub fraction: f64,
}

/// Input actions the caller feeds to [`ChartModel::handle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavAction {
    /// Move the ranked-list cursor up.
    Up,
    /// Move the ranked-list cursor down.
    Down,
    /// Drill into the highlighted entry (if it is a non-empty directory).
    DrillIn,
    /// Go up to the parent of the current drill-down root.
    DrillOut,
    /// Move the selection to the highlighted entry (toggle if already selected).
    Select,
}

/// Result of [`ChartModel::handle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavEffect {
    /// The state changed in a way that requires a repaint.
    Repaint,
    /// Nothing changed (e.g. Up on the first row, DrillIn on a file).
    Unchanged,
}

/// Ring-width formula shared by drawing and hit-testing, in any front end.
/// `max_r` is the half-width of the chart square; `max_depth` is the deepest
/// ring index present in the current segment list.
pub fn ring_width(max_r: f32, max_depth: u32) -> f32 {
    max_r / (max_depth as f32 + 2.0)
}

/// Maximum number of sunburst rings drawn outward from the drill-down root.
/// Segments beyond this depth are not generated.
pub const MAX_SUNBURST_DEPTH: u32 = 6;

/// Chart model: owns the scan result and all navigation state.
pub struct ChartModel {
    result: Arc<ScanResult>,
    metric: SizeMetric,
    row_order: OnceCell<Vec<usize>>,
    target_label: String,
    /// Index path from the scan root to the current drill-down root.
    /// Empty = showing the scan root.
    drill_path: NodePath,
    /// Index path of the selected entry. `None` = no selection.
    selected_path: Option<NodePath>,
    /// Cursor index within the ranked list (independent of selection).
    cursor: Option<usize>,
}

impl ChartModel {
    /// Builds a chart model from a finished scan result.
    pub fn new(result: Arc<ScanResult>, target_label: String) -> Self {
        let metric = result.metric();
        Self::present(result, target_label, metric)
    }

    pub(crate) fn present(
        result: Arc<ScanResult>,
        target_label: String,
        metric: SizeMetric,
    ) -> Self {
        Self {
            result,
            metric,
            row_order: OnceCell::new(),
            target_label,
            drill_path: Vec::new(),
            selected_path: None,
            cursor: None,
        }
    }

    // ── accessors ────────────────────────────────────────────────────────────

    /// Resolves `path` against the scan result. Returns `None` if any index is
    /// out of range (stale path after a rescan, or a bug in the caller).
    pub fn resolve(&self, path: &NodePath) -> Option<&Node> {
        node_at_strict(self.result.root(), path)
    }

    /// The current drill-down root node. Never fails because `drill_path` is
    /// always validated on write.
    pub fn drill_root(&self) -> &Node {
        node_at_strict(self.result.root(), &self.drill_path).unwrap_or_else(|| self.result.root())
    }

    pub fn drill_size(&self) -> u64 {
        self.drill_root().size_in(self.metric)
    }

    /// Index path of the current drill-down root (empty = scan root).
    pub fn drill_path(&self) -> &NodePath {
        &self.drill_path
    }

    /// Display-name breadcrumb for the drill path, one element per level.
    pub fn drill_display_path(&self) -> Vec<String> {
        let mut cur = self.result.root();
        let mut names = Vec::with_capacity(self.drill_path.len());
        for &idx in &self.drill_path {
            match cur.children().get(idx) {
                Some(next) => {
                    names.push(next.display_name().into_owned());
                    cur = next;
                }
                None => break,
            }
        }
        names
    }

    /// Selected index path, if any.
    pub fn selected_path(&self) -> Option<&NodePath> {
        self.selected_path.as_ref()
    }

    /// Cursor index in the current ranked list (0-based).
    pub fn cursor(&self) -> Option<usize> {
        self.cursor
    }

    // ── ranked list ──────────────────────────────────────────────────────────

    /// Children of the drill-down root, in the existing largest-first order.
    /// Empty folders and zero-byte files are included.
    pub fn ranked(&self) -> Vec<RankedEntry> {
        (0..self.ranked_len())
            .filter_map(|i| self.ranked_entry(i))
            .collect()
    }

    /// Number of rows in the ranked list.
    pub fn ranked_len(&self) -> usize {
        self.drill_root().children().len()
    }

    fn row_order(&self) -> Option<&[usize]> {
        (self.metric != self.result.metric()).then(|| {
            self.row_order
                .get_or_init(|| sorted_indices(self.drill_root().children(), self.metric))
                .as_slice()
        })
    }

    pub fn row_child_index(&self, row: usize) -> Option<usize> {
        match self.row_order() {
            Some(order) => order.get(row).copied(),
            None => (row < self.ranked_len()).then_some(row),
        }
    }

    pub fn row_for_child(&self, index: usize) -> Option<usize> {
        let children = self.drill_root().children();
        let child = children.get(index)?;
        match self.row_order() {
            Some(order) => order
                .binary_search_by(|&i| Node::ordered_in(&children[i], child, self.metric))
                .ok(),
            None => Some(index),
        }
    }

    /// One ranked row, without building the whole list. `None` when `index`
    /// is out of range.
    pub fn ranked_entry(&self, index: usize) -> Option<RankedEntry> {
        let root = self.drill_root();
        let total = root.size_in(self.metric);
        let n = root.children().len();
        let index = self.row_child_index(index)?;
        let child = root.children().get(index)?;
        let size = child.size_in(self.metric);
        let mut path = self.drill_path.clone();
        path.push(index);
        Some(RankedEntry {
            path,
            name: child.display_name().into_owned(),
            size,
            is_directory: child.is_directory(),
            incomplete: child.is_incomplete(),
            fraction: if total > 0 {
                size as f64 / total as f64
            } else if n > 0 {
                // All zero-byte entries: give each equal bar width.
                1.0 / n as f64
            } else {
                0.0
            },
        })
    }

    /// True if `index` within the ranked list has the cursor.
    pub fn is_cursor(&self, index: usize) -> bool {
        self.cursor == Some(index)
    }

    /// True if `path` is currently selected.
    pub fn is_selected(&self, path: &NodePath) -> bool {
        self.selected_path.as_deref() == Some(path.as_slice())
    }

    // ── sunburst ─────────────────────────────────────────────────────────────

    /// Builds the full list of sunburst segments for the current drill root.
    /// The inner ring (depth 0) is always a single full-circle segment for the
    /// drill root itself.  Callers scale angles by 2π or 360° as preferred.
    pub fn sunburst_segments(&self) -> Vec<SunburstSegment> {
        let root = self.drill_root();
        let total = root.size_in(self.metric);
        let mut out = Vec::new();
        // Inner segment: the drill root itself.
        out.push(SunburstSegment {
            start: 0.0,
            end: 1.0,
            depth: 0,
            path: self.drill_path.clone(),
            name: if self.drill_path.is_empty() {
                self.target_label.clone()
            } else {
                root.display_name().into_owned()
            },
            size: total,
            incomplete: root.is_incomplete(),
            is_directory: root.is_directory(),
        });
        if total == 0 {
            return out;
        }
        self.push_children(&mut out, root, &mut self.drill_path.clone(), 0.0, 1.0, 1);
        out
    }

    // ── hit testing ──────────────────────────────────────────────────────────

    /// Finds the segment at `(r, turns)` where `r` is pixels from the chart
    /// center and `turns` is a normalised angle (0.0 = 12 o'clock, clockwise).
    /// `ring_w` must be the same value used to draw the chart (pixels per ring).
    /// Returns `None` for clicks outside all rings.
    pub fn hit_test(&self, r: f64, turns: f64, ring_w: f64) -> Option<NodePath> {
        let segs = self.sunburst_segments();
        let max_depth = segs.iter().map(|s| s.depth).max().unwrap_or(0);
        let depth = ((r / ring_w).floor() as u32).min(max_depth);
        segs.iter()
            .filter(|s| s.depth == depth)
            .find(|s| turns >= s.start && turns < s.end)
            .map(|s| s.path.clone())
    }

    // ── navigation ───────────────────────────────────────────────────────────

    /// Handles one navigation action. Returns whether a repaint is needed.
    pub fn handle(&mut self, action: NavAction) -> NavEffect {
        let count = self.drill_root().children().len();
        match action {
            NavAction::Up => {
                if count == 0 {
                    return NavEffect::Unchanged;
                }
                let next = match self.cursor {
                    None | Some(0) => 0,
                    Some(i) => i - 1,
                };
                if self.cursor == Some(next) {
                    return NavEffect::Unchanged;
                }
                self.cursor = Some(next);
                NavEffect::Repaint
            }
            NavAction::Down => {
                if count == 0 {
                    return NavEffect::Unchanged;
                }
                let next = match self.cursor {
                    None => 0,
                    Some(i) => (i + 1).min(count - 1),
                };
                if self.cursor == Some(next) && self.cursor.is_some() {
                    return NavEffect::Unchanged;
                }
                self.cursor = Some(next);
                NavEffect::Repaint
            }
            NavAction::DrillIn => {
                let Some(idx) = self.cursor.and_then(|row| self.row_child_index(row)) else {
                    return NavEffect::Unchanged;
                };
                let children = self.drill_root().children();
                let Some(child) = children.get(idx) else {
                    return NavEffect::Unchanged;
                };
                if child.kind() != NodeKind::Directory || child.children().is_empty() {
                    return NavEffect::Unchanged;
                }
                self.drill_path.push(idx);
                self.row_order.take();
                self.cursor = Some(0);
                NavEffect::Repaint
            }
            NavAction::DrillOut => {
                if self.drill_path.is_empty() {
                    return NavEffect::Unchanged;
                }
                let idx = self.drill_path.pop().unwrap();
                self.row_order.take();
                // Restore cursor to the entry we came from.
                self.cursor = self.row_for_child(idx);
                NavEffect::Repaint
            }
            NavAction::Select => {
                let Some(idx) = self.cursor.and_then(|row| self.row_child_index(row)) else {
                    return NavEffect::Unchanged;
                };
                if idx >= self.drill_root().children().len() {
                    return NavEffect::Unchanged;
                }
                let mut path = self.drill_path.clone();
                path.push(idx);
                self.select(path);
                NavEffect::Repaint
            }
        }
    }

    // ── programmatic drill / select ───────────────────────────────────────────

    /// Drills the view to `path`. Silently ignores a stale or non-directory
    /// path (resolve returns None or the node is not a directory).
    pub fn drill_to(&mut self, path: NodePath) {
        // An empty path is always the root (a directory).
        let is_dir = if path.is_empty() {
            true
        } else {
            match node_at_strict(self.result.root(), &path) {
                Some(n) => n.is_directory(),
                None => return,
            }
        };
        if !is_dir {
            return;
        }
        self.drill_path = path;
        self.row_order.take();
        let n_children = self.drill_root().children().len();
        self.cursor = if n_children == 0 { None } else { Some(0) };
    }

    /// Moves the keyboard cursor to the row for `path`, which must be a direct
    /// child of the current drill root. Returns false (and changes nothing)
    /// for a stale path or one elsewhere in the tree, so a click can never
    /// focus a different row than the one it hit.
    pub fn focus(&mut self, path: &NodePath) -> bool {
        let Some((&index, parent)) = path.split_last() else {
            return false;
        };
        if parent != self.drill_path.as_slice() || index >= self.drill_root().children().len() {
            return false;
        }
        self.cursor = self.row_for_child(index);
        true
    }

    /// Selects by stable index path. Accepts file paths too. Passing the same
    /// path again toggles selection off.  A stale path (index out of range) is
    /// silently ignored.
    pub fn select(&mut self, path: NodePath) {
        // Validate — empty path is the root itself, always valid.
        if !path.is_empty() && node_at_strict(self.result.root(), &path).is_none() {
            return;
        }
        if self.selected_path.as_deref() == Some(path.as_slice()) {
            self.selected_path = None;
        } else {
            self.selected_path = Some(path);
        }
    }
    /// Recursively emits arcs in display order, keeping their scan-tree paths.
    fn push_children(
        &self,
        out: &mut Vec<SunburstSegment>,
        parent: &Node,
        path: &mut NodePath,
        span_start: f64,
        span_end: f64,
        depth: u32,
    ) {
        let parent_size = parent.size_in(self.metric);
        if depth > MAX_SUNBURST_DEPTH || parent_size == 0 {
            return;
        }
        let span = span_end - span_start;
        let mut cursor = span_start;
        let children = parent.children();
        let deeper_order;
        let order = if depth == 1 {
            self.row_order()
        } else if self.metric != self.result.metric() {
            deeper_order = sorted_indices(children, self.metric);
            Some(deeper_order.as_slice())
        } else {
            None
        };
        for row in 0..children.len() {
            let i = order.map_or(row, |indices| indices[row]);
            let child = &children[i];
            let size = child.size_in(self.metric);
            let fraction = size as f64 / parent_size as f64;
            let child_end = cursor + span * fraction;
            path.push(i);
            out.push(SunburstSegment {
                start: cursor,
                end: child_end,
                depth,
                path: path.clone(),
                name: child.display_name().into_owned(),
                size,
                incomplete: child.is_incomplete(),
                is_directory: child.is_directory(),
            });
            if child.is_directory() && !child.children().is_empty() && depth < MAX_SUNBURST_DEPTH {
                self.push_children(out, child, path, cursor, child_end, depth + 1);
            }
            path.pop();
            cursor = child_end;
        }
    }
}

fn sorted_indices(children: &[Node], metric: SizeMetric) -> Vec<usize> {
    let mut order: Vec<_> = (0..children.len()).collect();
    order.sort_unstable_by(|&a, &b| Node::ordered_in(&children[a], &children[b], metric));
    order
}

fn node_at_strict<'a>(root: &'a Node, path: &[usize]) -> Option<&'a Node> {
    let mut cur = root;
    for &idx in path {
        cur = cur.children().get(idx)?;
    }
    Some(cur)
}
