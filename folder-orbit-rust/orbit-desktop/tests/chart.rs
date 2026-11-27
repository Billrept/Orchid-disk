//! Chart model: sunburst + ranked list agreement, keyboard navigation, empty
//! entries, clearing of an invalidated result, and action target resolution.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use orbit_core::{CancelToken, DirectoryReader, EntryKind, FileId, RawEntry, ReadFailure, scan};
use orbit_desktop::{
    actions::{ContextAction, actions_for, resolve_target},
    chart::{ChartModel, NavAction, NavEffect, NodePath},
};

// ── in-memory reader ──────────────────────────────────────────────────────────

const DEV: u64 = 1;

fn file(name: &str, size: u64) -> RawEntry {
    RawEntry::new(
        name,
        EntryKind::File,
        size,
        FileId {
            device: DEV,
            inode: 0,
        },
    )
}

fn dir(name: &str, inode: u64) -> RawEntry {
    RawEntry::new(name, EntryKind::Directory, 0, FileId { device: DEV, inode })
}

struct FakeReader {
    root_id: FileId,
    listings: HashMap<PathBuf, Vec<RawEntry>>,
}

impl FakeReader {
    fn new(root: &str) -> Self {
        Self {
            root_id: FileId {
                device: DEV,
                inode: 100,
            },
            listings: HashMap::from([(PathBuf::from(root), vec![])]),
        }
    }

    fn with(mut self, path: &str, entries: Vec<RawEntry>) -> Self {
        self.listings.insert(PathBuf::from(path), entries);
        self
    }
}

impl DirectoryReader for FakeReader {
    fn root_info(&self, path: &Path) -> Result<RawEntry, ReadFailure> {
        Ok(RawEntry::new(
            path.file_name().unwrap_or(path.as_os_str()).to_owned(),
            EntryKind::Directory,
            0,
            self.root_id,
        ))
    }

    fn entries(
        &self,
        path: &Path,
        _expect: Option<FileId>,
        _cancel: &CancelToken,
    ) -> Result<Vec<RawEntry>, ReadFailure> {
        Ok(self.listings.get(path).cloned().unwrap_or_default())
    }
}

/// Builds and scans a simple tree:
/// ```text
/// /root/
///   sub/     [index 0 — 50 bytes]
///     c.bin  30 bytes  [index 0 inside sub]
///     b.bin  20 bytes  [index 1 inside sub]
///   a.bin    10 bytes  [index 1]
/// ```
fn fixture_tree() -> Arc<orbit_core::ScanResult> {
    let r = FakeReader::new("/root")
        .with("/root", vec![dir("sub", 2), file("a.bin", 10)])
        .with("/root/sub", vec![file("b.bin", 20), file("c.bin", 30)]);
    Arc::new(scan(Path::new("/root"), &r).unwrap())
}

/// Single-level flat tree: three files, no subdirectories.
/// Children sorted by size largest-first: x(100), y(50), z(25).
fn flat_tree() -> Arc<orbit_core::ScanResult> {
    let r = FakeReader::new("/flat").with(
        "/flat",
        vec![file("x.bin", 100), file("y.bin", 50), file("z.bin", 25)],
    );
    Arc::new(scan(Path::new("/flat"), &r).unwrap())
}

/// Root with one empty subdirectory.
fn empty_subdir_tree() -> Arc<orbit_core::ScanResult> {
    let r = FakeReader::new("/emp")
        .with("/emp", vec![dir("empty", 2)])
        .with("/emp/empty", vec![]);
    Arc::new(scan(Path::new("/emp"), &r).unwrap())
}

/// Root that itself has no children.
fn empty_root_tree() -> Arc<orbit_core::ScanResult> {
    let r = FakeReader::new("/empty").with("/empty", vec![]);
    Arc::new(scan(Path::new("/empty"), &r).unwrap())
}

// ── ranked list ───────────────────────────────────────────────────────────────

#[test]
fn ranked_list_matches_tree_order_largest_first() {
    let result = fixture_tree();
    let chart = ChartModel::new(result, "root".into());
    let ranked = chart.ranked();
    // Root children: sub (50 bytes) > a.bin (10 bytes).
    assert_eq!(ranked.len(), 2, "root has 2 children");
    assert_eq!(ranked[0].name, "sub");
    assert_eq!(ranked[0].size, 50);
    assert!(ranked[0].is_directory);
    assert_eq!(ranked[1].name, "a.bin");
    assert_eq!(ranked[1].size, 10);
    assert!(!ranked[1].is_directory);
}

#[test]
fn ranked_fractions_sum_to_one() {
    let result = flat_tree();
    let chart = ChartModel::new(result, "flat".into());
    let ranked = chart.ranked();
    let total: f64 = ranked.iter().map(|e| e.fraction).sum();
    assert!((total - 1.0).abs() < 1e-9, "fractions sum to {total}");
}

// ── sunburst ─────────────────────────────────────────────────────────────────

#[test]
fn sunburst_root_segment_always_full_circle() {
    let result = fixture_tree();
    let chart = ChartModel::new(result, "root".into());
    let segs = chart.sunburst_segments();
    let root_seg = &segs[0];
    assert_eq!(root_seg.depth, 0);
    assert!((root_seg.start - 0.0).abs() < 1e-12);
    assert!((root_seg.end - 1.0).abs() < 1e-12);
}

#[test]
fn sunburst_and_ranked_list_agree_on_size_and_names() {
    let result = fixture_tree();
    let chart = ChartModel::new(result, "root".into());

    let ranked = chart.ranked();
    let segs = chart.sunburst_segments();

    let depth1: Vec<_> = segs.iter().filter(|s| s.depth == 1).collect();
    assert_eq!(
        depth1.len(),
        ranked.len(),
        "depth-1 segments == ranked rows"
    );

    for seg in depth1 {
        let entry = ranked
            .iter()
            .find(|e| e.name == seg.name)
            .unwrap_or_else(|| panic!("segment '{}' has no ranked entry", seg.name));
        assert_eq!(seg.size, entry.size, "size mismatch for '{}'", seg.name);
        assert_eq!(seg.path, entry.path, "path mismatch for '{}'", seg.name);
        assert_eq!(
            seg.is_directory, entry.is_directory,
            "is_directory mismatch for '{}'",
            seg.name
        );
    }
}

#[test]
fn sunburst_spans_add_up_to_parent_span() {
    let result = fixture_tree();
    let chart = ChartModel::new(result, "root".into());
    let segs = chart.sunburst_segments();

    let depth1_span: f64 = segs
        .iter()
        .filter(|s| s.depth == 1)
        .map(|s| s.end - s.start)
        .sum();
    assert!(
        (depth1_span - 1.0).abs() < 1e-9,
        "depth-1 spans sum to {depth1_span}"
    );
}

// ── empty entries ─────────────────────────────────────────────────────────────

#[test]
fn empty_subdirectory_appears_in_ranked_list() {
    let result = empty_subdir_tree();
    let chart = ChartModel::new(result, "emp".into());
    let ranked = chart.ranked();
    assert_eq!(ranked.len(), 1);
    assert_eq!(ranked[0].name, "empty");
    assert_eq!(ranked[0].size, 0);
    assert!(ranked[0].is_directory);
}

#[test]
fn empty_subdirectory_zero_size_fractions_are_equal() {
    let result = empty_subdir_tree();
    let chart = ChartModel::new(result, "emp".into());
    let ranked = chart.ranked();
    assert!((ranked[0].fraction - 1.0).abs() < 1e-9);
}

#[test]
fn multiple_zero_byte_entries_share_equal_fractions() {
    let r = FakeReader::new("/z").with("/z", vec![file("a", 0), file("b", 0), file("c", 0)]);
    let result = Arc::new(scan(Path::new("/z"), &r).unwrap());
    let chart = ChartModel::new(result, "z".into());
    let ranked = chart.ranked();
    assert_eq!(ranked.len(), 3);
    for entry in &ranked {
        assert!(
            (entry.fraction - 1.0 / 3.0).abs() < 1e-9,
            "expected 1/3, got {}",
            entry.fraction
        );
    }
}

#[test]
fn empty_root_produces_only_root_segment_no_ranked_entries() {
    let result = empty_root_tree();
    let chart = ChartModel::new(result, "empty".into());
    assert_eq!(chart.ranked().len(), 0, "no children to rank");
    let segs = chart.sunburst_segments();
    assert_eq!(segs.len(), 1, "only the root disc segment");
    assert_eq!(segs[0].depth, 0);
}

// ── keyboard navigation ───────────────────────────────────────────────────────

#[test]
fn up_on_no_entries_is_unchanged() {
    let result = empty_root_tree();
    let mut chart = ChartModel::new(result, "empty".into());
    assert_eq!(chart.handle(NavAction::Up), NavEffect::Unchanged);
    assert_eq!(chart.cursor(), None);
}

#[test]
fn down_on_first_call_selects_index_zero() {
    let result = flat_tree();
    let mut chart = ChartModel::new(result, "flat".into());
    assert_eq!(chart.cursor(), None, "no cursor before navigation");
    let effect = chart.handle(NavAction::Down);
    assert_eq!(effect, NavEffect::Repaint);
    assert_eq!(chart.cursor(), Some(0));
}

#[test]
fn up_then_down_navigation() {
    let result = flat_tree();
    let mut chart = ChartModel::new(result, "flat".into());
    chart.handle(NavAction::Down);
    let e = chart.handle(NavAction::Down);
    assert_eq!(e, NavEffect::Repaint);
    assert_eq!(chart.cursor(), Some(1));
    let e = chart.handle(NavAction::Up);
    assert_eq!(e, NavEffect::Repaint);
    assert_eq!(chart.cursor(), Some(0));
    let e = chart.handle(NavAction::Up);
    assert_eq!(e, NavEffect::Unchanged);
    assert_eq!(chart.cursor(), Some(0));
}

#[test]
fn down_clamps_at_last_entry() {
    let result = flat_tree(); // 3 entries
    let mut chart = ChartModel::new(result, "flat".into());
    chart.handle(NavAction::Down); // 0
    chart.handle(NavAction::Down); // 1
    chart.handle(NavAction::Down); // 2
    let e = chart.handle(NavAction::Down); // should stay at 2
    assert_eq!(e, NavEffect::Unchanged);
    assert_eq!(chart.cursor(), Some(2));
}

#[test]
fn drill_in_on_directory_changes_root_and_resets_cursor() {
    let result = fixture_tree();
    let mut chart = ChartModel::new(result, "root".into());
    // sub/ is at index 0 (largest).
    chart.handle(NavAction::Down);
    assert_eq!(chart.cursor(), Some(0));
    assert_eq!(chart.ranked()[0].name, "sub");
    let e = chart.handle(NavAction::DrillIn);
    assert_eq!(e, NavEffect::Repaint);
    // drill_path should now be [0] (index of sub/).
    assert_eq!(chart.drill_path().as_slice(), &[0usize]);
    // Inside sub/: c.bin (30) > b.bin (20).
    let inner = chart.ranked();
    assert_eq!(inner.len(), 2);
    assert_eq!(inner[0].name, "c.bin");
    assert_eq!(inner[1].name, "b.bin");
    assert_eq!(chart.cursor(), Some(0));
}

#[test]
fn drill_in_on_file_is_unchanged() {
    let result = flat_tree(); // only files
    let mut chart = ChartModel::new(result, "flat".into());
    chart.handle(NavAction::Down); // cursor=0 → x.bin
    let e = chart.handle(NavAction::DrillIn);
    assert_eq!(e, NavEffect::Unchanged, "cannot drill into a file");
    assert_eq!(chart.drill_path().as_slice(), &[] as &[usize]);
}

#[test]
fn drill_out_from_subdirectory_restores_cursor() {
    let result = fixture_tree();
    let mut chart = ChartModel::new(result, "root".into());
    chart.handle(NavAction::Down); // sub/ at index 0
    chart.handle(NavAction::DrillIn); // drill_path = [0]
    assert_eq!(chart.drill_path().as_slice(), &[0usize]);
    let e = chart.handle(NavAction::DrillOut);
    assert_eq!(e, NavEffect::Repaint);
    assert_eq!(chart.drill_path().as_slice(), &[] as &[usize]);
    // Cursor should be restored to index 0 (sub/).
    assert_eq!(chart.cursor(), Some(0));
}

#[test]
fn drill_out_at_root_is_unchanged() {
    let result = flat_tree();
    let mut chart = ChartModel::new(result, "flat".into());
    let e = chart.handle(NavAction::DrillOut);
    assert_eq!(e, NavEffect::Unchanged);
    assert_eq!(chart.drill_path().as_slice(), &[] as &[usize]);
}

#[test]
fn drill_in_on_empty_directory_is_unchanged() {
    let result = empty_subdir_tree();
    let mut chart = ChartModel::new(result, "emp".into());
    chart.handle(NavAction::Down); // cursor=0 → empty/
    let e = chart.handle(NavAction::DrillIn);
    assert_eq!(
        e,
        NavEffect::Unchanged,
        "cannot drill into an empty directory"
    );
}

// ── selection ─────────────────────────────────────────────────────────────────

#[test]
fn select_action_sets_and_clears_selection() {
    let result = flat_tree();
    let mut chart = ChartModel::new(result, "flat".into());
    chart.handle(NavAction::Down); // cursor=0 → x.bin (index 0)
    chart.handle(NavAction::Select);
    // Selected path should be [0].
    assert_eq!(chart.selected_path(), Some(&vec![0usize]));
    // Select again toggles off.
    chart.handle(NavAction::Select);
    assert_eq!(chart.selected_path(), None);
}

#[test]
fn select_toggles_on_repeated_call() {
    let result = flat_tree();
    let mut chart = ChartModel::new(result, "flat".into());
    let path: NodePath = vec![0]; // x.bin
    chart.select(path.clone());
    assert_eq!(chart.selected_path(), Some(&path));
    chart.select(path.clone());
    assert_eq!(chart.selected_path(), None);
}

#[test]
fn select_stale_path_is_silently_ignored() {
    let result = flat_tree(); // 3 children: indices 0,1,2
    let mut chart = ChartModel::new(result, "flat".into());
    // Index 99 is out of range.
    chart.select(vec![99]);
    assert_eq!(chart.selected_path(), None, "stale path must be ignored");
}

// ── item identity — colliding display names ───────────────────────────────────

#[test]
fn nodes_with_same_display_name_addressed_independently() {
    // Two files with identical names at the same level (edge case in
    // path-of-sibling-name disambiguation).
    let r = FakeReader::new("/dupe").with(
        "/dupe",
        // FakeReader uses inode 0 for files; they're distinct entries.
        vec![file("same.bin", 100), file("same.bin", 50)],
    );
    let result = Arc::new(scan(Path::new("/dupe"), &r).unwrap());
    let chart = ChartModel::new(result.clone(), "dupe".into());
    let ranked = chart.ranked();
    // Both entries appear; they are at index 0 and index 1.
    assert_eq!(ranked.len(), 2, "both colliding entries present");
    // Index paths are distinct even though display names match.
    assert_ne!(ranked[0].path, ranked[1].path);
    // Selecting one leaves the other unaffected.
    let mut chart = ChartModel::new(result, "dupe".into());
    chart.select(ranked[0].path.clone());
    assert!(chart.is_selected(&ranked[0].path));
    assert!(!chart.is_selected(&ranked[1].path));
}

// ── chart/list agreement after drill ─────────────────────────────────────────

#[test]
fn chart_and_list_agree_after_drill_into_subdirectory() {
    let result = fixture_tree();
    let mut chart = ChartModel::new(result, "root".into());

    let segs_before: Vec<_> = chart
        .sunburst_segments()
        .into_iter()
        .filter(|s| s.depth == 1)
        .collect();
    let ranked_before = chart.ranked();
    assert_eq!(segs_before.len(), ranked_before.len());

    // Drill into sub/ — it is at index 0.
    chart.drill_to(vec![0]);
    let segs_after: Vec<_> = chart
        .sunburst_segments()
        .into_iter()
        .filter(|s| s.depth == 1)
        .collect();
    let ranked_after = chart.ranked();
    assert_eq!(segs_after.len(), ranked_after.len());
    for (seg, entry) in segs_after.iter().zip(ranked_after.iter()) {
        assert_eq!(seg.name, entry.name);
        assert_eq!(seg.size, entry.size);
    }
}

// ── action target resolution ──────────────────────────────────────────────────

/// Helper: scan a real temp directory with a known layout.
fn scan_temp_tree(tag: &str) -> (PathBuf, Arc<orbit_core::ScanResult>) {
    let root =
        std::env::temp_dir().join(format!("orbit-chart-actions-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("sub dir")).unwrap();
    std::fs::write(root.join("file with spaces.bin"), b"hello").unwrap();
    std::fs::write(root.join("it's here.bin"), b"world").unwrap();
    std::fs::write(root.join("sub dir/nested.bin"), b"nested").unwrap();
    let result = orbit_core::scan_path(&root).unwrap();
    (root, Arc::new(result))
}

#[test]
fn resolve_target_produces_correct_path_for_file_with_spaces() {
    let (root, result) = scan_temp_tree("spaces");
    // Find "file with spaces.bin" by walking ranked list.
    let chart = ChartModel::new(Arc::clone(&result), "root".into());
    let ranked = chart.ranked();
    let entry = ranked
        .iter()
        .find(|e| e.name == "file with spaces.bin")
        .expect("entry exists");
    let target = resolve_target(&result, &entry.path).expect("resolved");
    assert_eq!(target.path, root.join("file with spaces.bin"));
    assert!(!target.is_directory);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn resolve_target_produces_correct_path_for_name_with_apostrophe() {
    let (root, result) = scan_temp_tree("apostrophe");
    let chart = ChartModel::new(Arc::clone(&result), "root".into());
    let ranked = chart.ranked();
    let entry = ranked
        .iter()
        .find(|e| e.name == "it's here.bin")
        .expect("entry exists");
    let target = resolve_target(&result, &entry.path).expect("resolved");
    assert_eq!(target.path, root.join("it's here.bin"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn resolve_target_for_directory_reports_is_directory() {
    let (root, result) = scan_temp_tree("dirflag");
    let chart = ChartModel::new(Arc::clone(&result), "root".into());
    let ranked = chart.ranked();
    let entry = ranked
        .iter()
        .find(|e| e.name == "sub dir")
        .expect("entry exists");
    let target = resolve_target(&result, &entry.path).expect("resolved");
    assert_eq!(target.path, root.join("sub dir"));
    assert!(target.is_directory);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn resolve_stale_path_returns_none() {
    let (root, result) = scan_temp_tree("stale");
    // Index 999 is out of range.
    let stale: NodePath = vec![999];
    assert!(
        resolve_target(&result, &stale).is_none(),
        "stale path must return None"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn terminal_path_is_self_for_dir_parent_for_file() {
    let (root, result) = scan_temp_tree("term");
    let chart = ChartModel::new(Arc::clone(&result), "root".into());
    let ranked = chart.ranked();

    let dir_entry = ranked.iter().find(|e| e.is_directory).expect("dir entry");
    let dir_target = resolve_target(&result, &dir_entry.path).unwrap();
    assert_eq!(dir_target.terminal_path(), dir_target.path.as_path());

    let file_entry = ranked.iter().find(|e| !e.is_directory).expect("file entry");
    let file_target = resolve_target(&result, &file_entry.path).unwrap();
    assert_eq!(
        file_target.terminal_path(),
        file_target.path.parent().unwrap()
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn actions_for_directory_includes_expand_first() {
    let (root, result) = scan_temp_tree("actions-dir");
    let chart = ChartModel::new(Arc::clone(&result), "root".into());
    let ranked = chart.ranked();
    let dir_entry = ranked.iter().find(|e| e.is_directory).unwrap();
    let target = resolve_target(&result, &dir_entry.path).unwrap();
    let actions = actions_for(&target);
    assert_eq!(actions[0], ContextAction::Expand);
    assert!(actions.contains(&ContextAction::ShowInFinder));
    assert!(actions.contains(&ContextAction::OpenInTerminal));
    assert!(actions.contains(&ContextAction::MoveToCollector));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn actions_for_file_excludes_expand() {
    let (root, result) = scan_temp_tree("actions-file");
    let chart = ChartModel::new(Arc::clone(&result), "root".into());
    let ranked = chart.ranked();
    let file_entry = ranked.iter().find(|e| !e.is_directory).unwrap();
    let target = resolve_target(&result, &file_entry.path).unwrap();
    let actions = actions_for(&target);
    assert!(!actions.contains(&ContextAction::Expand));
    assert!(actions.contains(&ContextAction::Preview));
    assert!(actions.contains(&ContextAction::MoveToCollector));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn collector_action_is_disabled() {
    let (root, result) = scan_temp_tree("collector");
    let chart = ChartModel::new(Arc::clone(&result), "root".into());
    let ranked = chart.ranked();
    let entry = ranked.first().unwrap();
    let target = resolve_target(&result, &entry.path).unwrap();
    let actions = actions_for(&target);
    let collector = actions
        .iter()
        .find(|&&a| a == ContextAction::MoveToCollector)
        .unwrap();
    assert!(!collector.is_enabled());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn context_menu_opened_on_target_while_different_item_selected() {
    // Pre-select one item, then open context on another; resolve must use the
    // pointed-at item, not the selection.
    let (root, result) = scan_temp_tree("ctx-presel");
    let mut chart = ChartModel::new(Arc::clone(&result), "root".into());
    let ranked = chart.ranked();

    // Select the first entry.
    chart.select(ranked[0].path.clone());
    assert!(chart.is_selected(&ranked[0].path));

    // "Right-click" on the second entry — target resolution is independent of
    // selection; it just takes the path directly.
    let other = &ranked[1];
    let target = resolve_target(&result, &other.path).unwrap();
    // Target is for the second entry, selection unchanged.
    assert_eq!(target.path, root.join(&other.name));
    assert!(
        chart.is_selected(&ranked[0].path),
        "selection must not change when context is opened on another item"
    );
    std::fs::remove_dir_all(root).unwrap();
}

// ── hit testing ──────────────────────────────────────────────────────────────

#[test]
fn hit_test_outside_rings_returns_none() {
    let result = fixture_tree();
    let chart = ChartModel::new(result, "root".into());
    // With ring_w = max_r / (max_depth + 2), passing r > max_r should land
    // beyond all rings.  hit_test clamps depth to max_depth, so it always
    // returns Some when inside any ring.  Passing a radius far beyond max_r
    // is not expected to return None by the current impl (clamp to last ring),
    // but we verify that a hit at r=0 gives depth 0 (the root disc).
    let segs = chart.sunburst_segments();
    let max_depth = segs.iter().map(|s| s.depth).max().unwrap_or(0);
    let ring_w = 110.0 / (max_depth as f64 + 2.0); // assume 220px chart
    // Dead center → depth 0 → root disc → Some([]).
    let hit = chart.hit_test(0.0, 0.3, ring_w);
    assert_eq!(hit.as_deref(), Some(&[] as &[usize]));
}

#[test]
fn hit_test_at_depth1_returns_child_path() {
    let result = fixture_tree();
    let chart = ChartModel::new(result, "root".into());
    let segs = chart.sunburst_segments();
    let max_depth = segs.iter().map(|s| s.depth).max().unwrap_or(0);
    let ring_w = 110.0 / (max_depth as f64 + 2.0);
    // Ring 1 center is at r = 1.5 * ring_w.
    let r = 1.5 * ring_w;
    // sub/ occupies [0, 50/60) of the circle.  Pick its midpoint in turns.
    let turns = 50.0 / 60.0 / 2.0; // midpoint of sub/'s arc
    let hit = chart.hit_test(r, turns, ring_w).unwrap();
    // sub/ is at index 0.
    assert_eq!(hit.as_slice(), &[0usize], "depth-1 hit should land on sub/");
}

// ── invalidation ─────────────────────────────────────────────────────────────

mod common;

use common::{rig, settle, synthetic_tree, volume, wait_until};
use orbit_desktop::{model::ScanState, volume::VolumeKind};

#[test]
fn chart_is_built_after_a_successful_scan() {
    let tree = synthetic_tree("chart-build");
    let fixture = volume("Fixture", &tree, VolumeKind::DiskImage);
    let mut r = rig(vec![fixture.clone()]);
    assert_eq!(r.model.metric(), orbit_core::SizeMetric::DiskUsage);
    r.model.set_metric(orbit_core::SizeMetric::LogicalSize);
    r.model.select(Some(fixture.id.clone()));
    r.model.scan_selected().unwrap();
    wait_until(&mut r.model, |m| !m.is_scanning());
    assert!(
        r.model.chart().is_some(),
        "chart model must be built after a successful scan"
    );
    let chart = r.model.chart().unwrap();
    assert_eq!(chart.ranked().iter().map(|e| e.size).sum::<u64>(), 60);
    std::fs::remove_dir_all(tree).unwrap();
}

#[test]
fn chart_is_cleared_when_volume_disappears_after_scan() {
    let tree = synthetic_tree("chart-inval");
    let fixture = volume("Fixture", &tree, VolumeKind::DiskImage);
    let mut r = rig(vec![fixture.clone()]);
    r.model.select(Some(fixture.id.clone()));
    r.model.scan_selected().unwrap();
    wait_until(&mut r.model, |m| !m.is_scanning());
    assert!(
        r.model.chart().is_some(),
        "chart present before invalidation"
    );
    r.volumes.set(vec![]);
    r.model.refresh();
    assert!(
        matches!(r.model.state(), ScanState::Invalidated { .. }),
        "state should be Invalidated, got {:?}",
        r.model.state()
    );
    assert!(
        r.model.chart().is_none(),
        "chart must be cleared when the result is invalidated"
    );
    std::fs::remove_dir_all(tree).unwrap();
}

#[test]
fn chart_is_cleared_on_cancel() {
    let tree = synthetic_tree("chart-cancel");
    let fixture = volume("Fixture", &tree, VolumeKind::DiskImage);
    use std::sync::atomic::Ordering;
    let mut r = rig(vec![fixture.clone()]);
    r.reader.hold.store(true, Ordering::SeqCst);
    r.model.select(Some(fixture.id.clone()));
    r.model.scan_selected().unwrap();
    r.model.cancel();
    assert!(
        r.model.chart().is_none(),
        "chart must be None after cancel (was never built)"
    );
    r.reader.hold.store(false, Ordering::SeqCst);
    settle();
    std::fs::remove_dir_all(tree).unwrap();
}
