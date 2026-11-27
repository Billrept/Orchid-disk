// Session, history, breadcrumbs, Data-volume scan target and Scan Issues.
// Every scan here is of a temp directory; nothing touches a real disk.

mod common;

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
};

use common::{rig, settle, synthetic_tree, volume, wait_until};
use orbit_desktop::{
    chart::NavAction,
    issues::IssueKind,
    model::{CrumbRole, ScanState},
    nav::Screen,
    volume::{ScanPlan, Volume, VolumeKind},
};

/// A startup-like volume whose verified Data mount is `data`.
fn startup_with_data(data: &Path) -> Volume {
    let mut v = volume("Macintosh HD", Path::new("/"), VolumeKind::Startup);
    v.read_only = true;
    v.scan_plan = ScanPlan::DataVolume(data.to_path_buf());
    v
}

fn finish(r: &mut common::Rig) {
    wait_until(&mut r.model, |m| !m.is_scanning());
}

// ---- startup Data scan -------------------------------------------------------

#[test]
fn startup_scan_walks_only_the_data_root_and_is_labelled_data() {
    let data = synthetic_tree("data-root");
    let startup = startup_with_data(&data);
    let mut r = rig(vec![startup.clone()]);
    r.model.select(Some(startup.id.clone()));
    r.model.scan_selected().expect("verified Data scan starts");
    finish(&mut r);
    let ScanState::Finished {
        target, summary, ..
    } = r.model.state()
    else {
        panic!("unexpected {:?}", r.model.state());
    };
    assert_eq!(target.label, "Macintosh HD — Data");
    assert_eq!(target.root, data, "walked the Data mount, not '/'");
    assert_eq!(summary.logical_bytes, 60);
    let crumbs = r.model.breadcrumbs();
    assert_eq!(crumbs.len(), 1);
    assert_eq!(crumbs[0].label, "Macintosh HD");
    assert_eq!(crumbs[0].role, CrumbRole::ScanRoot);
    fs::remove_dir_all(data).unwrap();
}

#[test]
fn blocked_startup_never_falls_back_to_root_or_home() {
    let mut blocked = volume("Macintosh HD", Path::new("/"), VolumeKind::Startup);
    blocked.scan_plan = ScanPlan::Blocked("Scanning the startup disk is not available: x".into());
    let mut r = rig(vec![blocked.clone()]);
    r.model.select(Some(blocked.id));
    assert!(r.model.scan_selected().is_err());
    assert!(r.model.can_scan().is_err());
    settle();
    assert_eq!(r.reader.touched(), 0);
    assert!(r.model.report().is_none());
}

// ---- session -----------------------------------------------------------------

#[test]
fn report_survives_picker_and_cancel_and_failure_and_is_replaced_only_by_a_completed_scan() {
    let first = synthetic_tree("sess-a");
    let second = synthetic_tree("sess-b");
    fs::write(second.join("extra.bin"), [0u8; 5]).unwrap();
    let mut r = rig(vec![]);

    *r.picker.answer.lock().unwrap() = Some(first.clone());
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    finish(&mut r);
    let first_id = r.model.result_id().expect("report kept");
    assert_eq!(r.model.report().unwrap().summary.logical_bytes, 60);
    assert_eq!(r.model.screen(), &Screen::Report(vec![]));

    // Returning to the picker keeps the report and touches nothing.
    let touched = r.reader.touched();
    r.model.show_picker();
    settle();
    assert_eq!(r.model.screen(), &Screen::Picker);
    assert_eq!(r.model.result_id(), Some(first_id));
    assert_eq!(r.reader.touched(), touched);
    assert!(r.model.show_report());
    assert_eq!(r.model.result_id(), Some(first_id));

    // A cancelled scan creates no result and keeps the old report.
    r.reader.hold.store(true, Ordering::SeqCst);
    *r.picker.answer.lock().unwrap() = Some(second.clone());
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    assert_eq!(
        r.model.result_id(),
        Some(first_id),
        "old report stays while the new scan runs"
    );
    r.model.cancel();
    r.reader.hold.store(false, Ordering::SeqCst);
    settle();
    r.model.poll();
    assert!(matches!(r.model.state(), ScanState::Cancelled { .. }));
    assert_eq!(r.model.result_id(), Some(first_id));

    // A failed scan creates no result and keeps the old report.
    let missing = std::env::temp_dir().join(format!("orbit-missing-{}", std::process::id()));
    *r.picker.answer.lock().unwrap() = Some(missing);
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    finish(&mut r);
    assert!(matches!(r.model.state(), ScanState::Failed { .. }));
    assert_eq!(r.model.result_id(), Some(first_id));
    assert_eq!(r.model.report().unwrap().summary.logical_bytes, 60);

    // A completed new scan replaces it.
    *r.picker.answer.lock().unwrap() = Some(second.clone());
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    finish(&mut r);
    assert_ne!(r.model.result_id(), Some(first_id));
    assert_eq!(r.model.report().unwrap().summary.logical_bytes, 65);
    assert_eq!(r.model.screen(), &Screen::Report(vec![]));

    fs::remove_dir_all(first).unwrap();
    fs::remove_dir_all(second).unwrap();
}

#[test]
fn removed_volume_drops_its_report_and_history() {
    let tree = synthetic_tree("sess-vol");
    let mount = tree.parent().unwrap().to_path_buf();
    let mounted = volume("Mounted", &mount, VolumeKind::External);
    let mut r = rig(vec![mounted]);
    *r.picker.answer.lock().unwrap() = Some(tree.clone());
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    finish(&mut r);
    assert!(r.model.report().is_some());

    r.volumes.set(vec![]);
    r.model.refresh();
    assert!(r.model.report().is_none(), "invalidated result is removed");
    assert!(r.model.chart().is_none() && r.model.result_id().is_none());
    assert_eq!(r.model.screen(), &Screen::Picker);
    assert!(!r.model.can_go_back() && !r.model.can_go_forward());
    assert!(!r.model.show_report());
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn an_unrelated_volume_disappearing_keeps_the_report() {
    let tree = synthetic_tree("sess-keep");
    let other = volume("Other", Path::new("/Volumes/Other"), VolumeKind::External);
    let mut r = rig(vec![other]);
    *r.picker.answer.lock().unwrap() = Some(tree.clone());
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    finish(&mut r);
    r.volumes.set(vec![]);
    r.model.refresh();
    assert!(r.model.report().is_some());
    fs::remove_dir_all(tree).unwrap();
}

// ---- history and breadcrumbs --------------------------------------------------

#[test]
fn back_forward_and_breadcrumb_drills_use_the_cache_and_never_scan() {
    let tree = synthetic_tree("nav");
    let mut r = rig(vec![]);
    *r.picker.answer.lock().unwrap() = Some(tree.clone());
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    finish(&mut r);
    let touched = r.reader.touched();

    // Drill into `sub` (the larger directory, index 0 by size order).
    let sub = r
        .model
        .chart()
        .unwrap()
        .ranked()
        .iter()
        .find(|e| e.is_directory)
        .unwrap()
        .path
        .clone();
    r.model.drill_to(sub.clone());
    assert_eq!(r.model.screen(), &Screen::Report(sub.clone()));
    let crumbs = r.model.breadcrumbs();
    assert_eq!(crumbs.last().unwrap().role, CrumbRole::Folder);
    assert_eq!(crumbs.last().unwrap().drill_to, Some(sub.clone()));

    // Clicking the scan-root crumb goes up in the cached result.
    let root_crumb = crumbs
        .iter()
        .find(|c| c.role == CrumbRole::ScanRoot)
        .unwrap();
    assert_eq!(root_crumb.drill_to, Some(vec![]));
    r.model.drill_to(vec![]);

    // Back returns to the drilled folder, back again to the root, then the picker.
    r.model.go_back();
    assert_eq!(r.model.chart().unwrap().drill_path(), &sub);
    r.model.go_back();
    assert_eq!(r.model.chart().unwrap().drill_path(), &Vec::<usize>::new());
    r.model.go_back();
    assert_eq!(r.model.screen(), &Screen::Picker);
    assert!(r.model.report().is_some());
    r.model.go_forward();
    assert_eq!(r.model.screen(), &Screen::Report(vec![]));

    // Keyboard drill is a history step too.
    r.model.navigate(NavAction::Down);
    r.model.navigate(NavAction::DrillIn);
    assert!(r.model.can_go_back());

    settle();
    assert_eq!(r.reader.touched(), touched, "no scan from any navigation");
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn breadcrumbs_show_real_ancestry_with_context_above_the_scan_root() {
    // A folder under a verified startup volume: the Data prefix is hidden.
    let data = synthetic_tree("crumb-data");
    let startup = startup_with_data(&data);
    let mut r = rig(vec![startup]);
    let folder = data.join("sub");
    *r.picker.answer.lock().unwrap() = Some(folder);
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    finish(&mut r);
    let crumbs = r.model.breadcrumbs();
    let labels: Vec<_> = crumbs.iter().map(|c| c.label.as_str()).collect();
    // The fake mount is "/" and the Data root is a temp dir, so the folder is
    // reported relative to the Data root exactly as a real one would be.
    assert_eq!(labels, ["Macintosh HD", "sub"]);
    assert_eq!(crumbs[0].role, CrumbRole::Context);
    assert_eq!(crumbs[0].drill_to, None, "context never navigates");
    assert_eq!(crumbs[1].role, CrumbRole::ScanRoot);
    assert!(!labels.iter().any(|l| l.contains("System")));
    fs::remove_dir_all(data).unwrap();
}

#[test]
fn breadcrumbs_on_an_ordinary_volume_start_at_its_label() {
    let tree = synthetic_tree("crumb-ext");
    let mount = tree.parent().unwrap().to_path_buf();
    let ext = volume("Backup", &mount, VolumeKind::External);
    let mut r = rig(vec![ext]);
    *r.picker.answer.lock().unwrap() = Some(tree.clone());
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    finish(&mut r);
    let crumbs = r.model.breadcrumbs();
    assert_eq!(crumbs[0].label, "Backup");
    assert_eq!(crumbs[0].role, CrumbRole::Context);
    assert_eq!(crumbs.last().unwrap().role, CrumbRole::ScanRoot);
    assert_eq!(
        crumbs.last().unwrap().label,
        tree.file_name().unwrap().to_string_lossy()
    );
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn a_folder_on_no_listed_volume_still_has_honest_ancestry() {
    let tree = synthetic_tree("crumb-none");
    let mut r = rig(vec![]);
    *r.picker.answer.lock().unwrap() = Some(tree.clone());
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    finish(&mut r);
    let crumbs = r.model.breadcrumbs();
    assert_eq!(crumbs[0].label, "/");
    assert!(crumbs.iter().all(|c| c.role != CrumbRole::Folder));
    assert_eq!(crumbs.last().unwrap().role, CrumbRole::ScanRoot);
    fs::remove_dir_all(tree).unwrap();
}

// ---- Scan Issues ---------------------------------------------------------------

/// Fixture with hidden content, a symlink, a zero-byte and tiny file and one
/// unreadable directory. Returns the root and the unreadable directory.
fn issue_tree(tag: &str) -> (PathBuf, PathBuf) {
    let root = synthetic_tree(tag);
    fs::create_dir_all(root.join(".colima")).unwrap();
    fs::write(root.join(".colima/disk.img"), [0u8; 7]).unwrap();
    fs::write(root.join("zero.bin"), []).unwrap();
    fs::write(root.join("tiny.bin"), [1u8]).unwrap();
    symlink(root.join("a.bin"), root.join("link")).unwrap();
    let locked = root.join("locked");
    fs::create_dir(&locked).unwrap();
    fs::write(locked.join("secret.bin"), [0u8; 99]).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    (root, locked)
}

fn cleanup(root: &Path, locked: &Path) {
    fs::set_permissions(locked, fs::Permissions::from_mode(0o755)).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn issues_have_exact_counts_split_into_unreadable_and_intentional() {
    let (root, locked) = issue_tree("issues");
    let mut r = rig(vec![]);
    *r.picker.answer.lock().unwrap() = Some(root.clone());
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    finish(&mut r);

    let report = r.model.issues().expect("report");
    assert_eq!(report.unreadable, 1);
    assert_eq!(report.symlinks, 1);
    assert_eq!(report.other_filesystems + report.special_files, 0);
    assert_eq!(report.skipped(), 1);
    assert_eq!(report.total(), 2);
    assert!(report.is_incomplete(), "unreadable makes it incomplete");
    assert!(!report.truncated());

    assert_eq!(report.unreadable_entries.len(), 1);
    assert_eq!(report.unreadable_entries[0].path, locked);
    assert_eq!(report.unreadable_entries[0].kind, IssueKind::Unreadable);
    assert!(!report.unreadable_entries[0].detail.is_empty());
    assert_eq!(report.skipped_entries.len(), 1);
    assert_eq!(report.skipped_entries[0].kind, IssueKind::Symlink);
    assert_eq!(report.skipped_entries[0].path, root.join("link"));

    // Tiny, zero-byte and hidden files scanned fine: they are not issues,
    // and the hidden directory is in the totals (60 + 7 + 0 + 1).
    for e in report
        .unreadable_entries
        .iter()
        .chain(&report.skipped_entries)
    {
        assert!(!e.path.ends_with("zero.bin") && !e.path.ends_with("tiny.bin"));
        assert!(!e.path.starts_with(root.join(".colima")));
    }
    assert_eq!(r.model.report().unwrap().summary.logical_bytes, 68);
    cleanup(&root, &locked);
}

#[test]
fn skips_alone_do_not_make_the_result_incomplete() {
    let root = synthetic_tree("issues-policy");
    symlink(root.join("a.bin"), root.join("link")).unwrap();
    let mut r = rig(vec![]);
    *r.picker.answer.lock().unwrap() = Some(root.clone());
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    finish(&mut r);
    let report = r.model.issues().unwrap();
    assert_eq!((report.unreadable, report.symlinks), (0, 1));
    assert!(!report.is_incomplete());
    assert!(report.unreadable_entries.is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_capped_sample_list_is_reported_as_capped_with_exact_counts() {
    let root = synthetic_tree("issues-cap");
    let n = orbit_core::MAX_SKIP_SAMPLES + 30;
    for i in 0..n {
        symlink("a.bin", root.join(format!("l{i:05}"))).unwrap();
    }
    let mut r = rig(vec![]);
    *r.picker.answer.lock().unwrap() = Some(root.clone());
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    finish(&mut r);
    let report = r.model.issues().unwrap();
    assert_eq!(report.symlinks, n as u64, "count is exact");
    assert_eq!(report.skipped_entries.len(), orbit_core::MAX_SKIP_SAMPLES);
    assert!(report.skipped_truncated());
    assert!(!report.unreadable_truncated());
    assert!(report.truncated());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn no_report_means_no_issues() {
    let r = rig(vec![]);
    assert!(r.model.issues().is_none());
}

#[test]
fn display_path_hides_the_backing_data_prefix_only_for_a_data_scan() {
    let data = synthetic_tree("disp");
    let startup = startup_with_data(&data);
    let mut r = rig(vec![startup.clone()]);
    r.model.select(Some(startup.id.clone()));
    r.model.scan_selected().unwrap();
    finish(&mut r);
    assert_eq!(r.model.display_path(&data.join("sub/b.bin")), "/sub/b.bin");
    assert_eq!(
        r.model.display_path(Path::new("/elsewhere/x")),
        "/elsewhere/x"
    );
    fs::remove_dir_all(data).unwrap();

    let tree = synthetic_tree("disp2");
    let mut r = rig(vec![]);
    *r.picker.answer.lock().unwrap() = Some(tree.clone());
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    finish(&mut r);
    let inner = tree.join("sub");
    assert_eq!(r.model.display_path(&inner), inner.to_string_lossy());
    fs::remove_dir_all(tree).unwrap();
}

// ---- tiny files stay in the list and the totals --------------------------------

#[test]
fn tiny_and_zero_byte_files_stay_in_the_list_and_totals_and_leave_no_gap_in_angles() {
    let root = synthetic_tree("tiny");
    fs::write(root.join("zero.bin"), []).unwrap();
    fs::write(root.join("tiny.bin"), [1u8]).unwrap();
    fs::write(root.join("big.bin"), vec![0u8; 100_000]).unwrap();
    let mut r = rig(vec![]);
    r.model.set_metric(orbit_core::SizeMetric::LogicalSize);
    *r.picker.answer.lock().unwrap() = Some(root.clone());
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    finish(&mut r);

    let chart = r.model.chart().unwrap();
    let names: Vec<_> = chart.ranked().into_iter().map(|e| e.name).collect();
    assert!(names.contains(&"zero.bin".to_owned()) && names.contains(&"tiny.bin".to_owned()));
    assert_eq!(r.model.report().unwrap().summary.logical_bytes, 100_061);

    let all = chart.sunburst_segments();
    let layout = orbit_desktop::geometry::visible_layout(all.clone(), 180.0);
    let shown = |name: &str| layout.segments.iter().any(|s| s.name == name);
    assert!(shown("big.bin"));
    assert!(!shown("zero.bin"), "zero-byte arc is list-only");
    assert!(!shown("tiny.bin"), "tiny arc is list-only");
    // The big arc keeps its true share of the whole (all but 1 of 100061).
    let big = layout
        .segments
        .iter()
        .find(|s| s.name == "big.bin")
        .unwrap();
    let all_big = all.iter().find(|s| s.name == "big.bin").unwrap();
    assert_eq!((big.start, big.end), (all_big.start, all_big.end));
    assert!((big.end - big.start - 100_000.0 / 100_061.0).abs() < 1e-9);
    fs::remove_dir_all(root).unwrap();
}

// ---- size metric --------------------------------------------------------------

/// `synthetic_tree` plus a sparse file and a hard-linked pair, so Disk Usage
/// and Logical Size differ and the sort order changes with the metric.
fn metric_tree(tag: &str) -> PathBuf {
    let root = synthetic_tree(tag);
    let sparse = fs::File::create(root.join("sparse.bin")).unwrap();
    sparse.set_len(8 * 1024 * 1024).unwrap();
    drop(sparse);
    fs::write(root.join("linked-a.bin"), vec![1u8; 20_000]).unwrap();
    fs::hard_link(root.join("linked-a.bin"), root.join("linked-b.bin")).unwrap();
    root
}

#[test]
fn disk_usage_is_the_default_and_counts_hard_links_once() {
    use orbit_core::SizeMetric;
    use std::os::unix::fs::MetadataExt;
    let tree = metric_tree("metric-default");
    let mut r = rig(vec![]);
    assert_eq!(r.model.metric(), SizeMetric::DiskUsage);
    *r.picker.answer.lock().unwrap() = Some(tree.clone());
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    finish(&mut r);

    let mut expected = 0;
    let mut seen = std::collections::HashSet::new();
    let mut logical = 0;
    for path in [
        "a.bin",
        "sub/b.bin",
        "sub/c.bin",
        "sparse.bin",
        "linked-a.bin",
        "linked-b.bin",
    ] {
        let m = fs::metadata(tree.join(path)).unwrap();
        logical += m.len();
        if seen.insert((m.dev(), m.ino())) {
            expected += m.blocks() * 512;
        }
    }
    let summary = &r.model.report().unwrap().summary;
    assert_eq!(summary.metric, SizeMetric::DiskUsage);
    assert_eq!(summary.allocated_bytes, expected);
    assert_eq!(summary.logical_bytes, logical);
    assert_eq!(summary.presented_bytes(), expected);
    // The chart and ranked list use the same metric as the total.
    let chart = r.model.chart().unwrap();
    assert_eq!(chart.ranked().iter().map(|e| e.size).sum::<u64>(), expected);
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn switching_metric_re_presents_the_report_without_scanning() {
    use orbit_core::SizeMetric;
    let tree = metric_tree("metric-switch");
    let mut r = rig(vec![]);
    *r.picker.answer.lock().unwrap() = Some(tree.clone());
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    finish(&mut r);

    let disk_total = r.model.report().unwrap().summary.allocated_bytes;
    let logical_total = r.model.report().unwrap().summary.logical_bytes;
    assert!(disk_total < logical_total, "sparse file is mostly a hole");
    let id = r.model.result_id().unwrap();
    let token = r.model.result_token().unwrap();
    let tree_before = Arc::clone(&r.model.report().unwrap().result);
    let ranked_first =
        |m: &orbit_desktop::model::Model| m.chart().unwrap().ranked()[0].name.clone();
    assert_ne!(
        ranked_first(&r.model),
        "sparse.bin",
        "sparse is small on disk"
    );

    // Drill somewhere so the switch has a drill to reset.
    let sub = r
        .model
        .chart()
        .unwrap()
        .ranked()
        .iter()
        .position(|e| e.name == "sub")
        .expect("sub listed");
    r.model.drill_to(vec![sub]);
    assert_eq!(r.model.chart().unwrap().drill_path(), &vec![sub]);

    let touched = r.reader.touched();
    r.model.set_metric(SizeMetric::LogicalSize);
    settle();
    assert_eq!(r.reader.touched(), touched, "a switch must never rescan");
    assert_eq!(r.model.result_id(), Some(id), "same scan");
    assert_ne!(r.model.result_token(), Some(token), "old menus are stale");
    assert_eq!(r.model.screen(), &Screen::Report(vec![]));
    assert!(r.model.chart().unwrap().drill_path().is_empty());
    assert_eq!(ranked_first(&r.model), "sparse.bin");
    let summary = &r.model.report().unwrap().summary;
    assert_eq!(summary.metric, SizeMetric::LogicalSize);
    assert_eq!(summary.presented_bytes(), logical_total);
    assert_eq!(summary.allocated_bytes, disk_total, "both totals are kept");
    assert_eq!(
        r.model
            .chart()
            .unwrap()
            .ranked()
            .iter()
            .map(|e| e.size)
            .sum::<u64>(),
        logical_total
    );
    match r.model.state() {
        ScanState::Finished {
            summary, result, ..
        } => {
            assert_eq!(summary.metric, SizeMetric::LogicalSize);
            assert!(
                Arc::ptr_eq(result, &tree_before),
                "reuse the same scan tree"
            );
        }
        other => panic!("unexpected state {other:?}"),
    }

    // And back, with the same totals as the first presentation.
    r.model.set_metric(SizeMetric::DiskUsage);
    assert_eq!(
        r.model.report().unwrap().summary.presented_bytes(),
        disk_total
    );
    assert_ne!(ranked_first(&r.model), "sparse.bin");
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn next_scan_uses_the_chosen_metric_and_a_switch_before_any_scan_is_kept() {
    use orbit_core::SizeMetric;
    let tree = metric_tree("metric-next");
    let mut r = rig(vec![]);
    r.model.set_metric(SizeMetric::LogicalSize);
    assert!(r.model.report().is_none());
    *r.picker.answer.lock().unwrap() = Some(tree.clone());
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    finish(&mut r);
    let summary = &r.model.report().unwrap().summary;
    assert_eq!(summary.metric, SizeMetric::LogicalSize);
    assert_eq!(summary.presented_bytes(), summary.logical_bytes);
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn a_switch_while_scanning_is_applied_to_the_finished_result() {
    use orbit_core::SizeMetric;
    let tree = metric_tree("metric-mid");
    let mut r = rig(vec![]);
    r.reader.hold.store(true, Ordering::SeqCst);
    *r.picker.answer.lock().unwrap() = Some(tree.clone());
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    r.model.set_metric(SizeMetric::LogicalSize);
    r.reader.hold.store(false, Ordering::SeqCst);
    finish(&mut r);
    let summary = &r.model.report().unwrap().summary;
    assert_eq!(summary.metric, SizeMetric::LogicalSize);
    assert_eq!(r.model.chart().unwrap().ranked()[0].name, "sparse.bin");
    fs::remove_dir_all(tree).unwrap();
}
