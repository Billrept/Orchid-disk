//! Calls the exported C ABI exactly as Swift does.

#![cfg(target_os = "macos")]

use std::{
    ffi::{CStr, OsStr, c_char},
    fs,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use orbit_ffi::*;

struct Handle(*mut OrbitApp);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { orbit_app_free(self.0) };
    }
}

fn text(ptr: *mut c_char) -> String {
    assert!(!ptr.is_null());
    let s = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    unsafe { orbit_string_free(ptr) };
    s
}

fn scratch(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("orbit-ffi-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

/// 60 logical bytes: a.bin 10, "sub dir/it's.bin" 30, "sub dir/c.bin" 20,
/// an empty folder, and a symlink that must be skipped.
fn tree(tag: &str) -> PathBuf {
    let root = scratch(tag);
    fs::create_dir_all(root.join("sub dir")).unwrap();
    fs::create_dir_all(root.join("empty")).unwrap();
    fs::write(root.join("a.bin"), [0u8; 10]).unwrap();
    fs::write(root.join("sub dir/it's.bin"), [0u8; 30]).unwrap();
    fs::write(root.join("sub dir/c.bin"), [0u8; 20]).unwrap();
    std::os::unix::fs::symlink("a.bin", root.join("link")).unwrap();
    root
}

/// Screen point (relative to the view centre) at radius `r` and `turns`.
fn at(r: f64, turns: f64) -> (f64, f64) {
    let a = turns * std::f64::consts::TAU - std::f64::consts::FRAC_PI_2;
    (r * a.cos(), r * a.sin())
}

fn crumb_labels(app: &Handle) -> Vec<String> {
    let n = unsafe { orbit_crumbs_build(app.0) };
    (0..n)
        .map(|i| text(unsafe { orbit_crumb_label(app.0, i) }))
        .collect()
}

fn hit(app: &Handle, x: f64, y: f64) -> Option<Vec<u64>> {
    let mut out = [0u64; 16];
    let n = unsafe { orbit_hit_test(app.0, x, y, out.as_mut_ptr(), 16) };
    (n >= 0).then(|| out[..n as usize].to_vec())
}

fn poll(app: &Handle) -> OrbitState {
    let mut state = OrbitState::default();
    assert_eq!(unsafe { orbit_poll(app.0, &mut state) }, ORBIT_OK);
    state
}

fn scan_folder(app: &Handle, path: &Path) -> i32 {
    let bytes = path.as_os_str().as_bytes();
    let mut id = 0;
    unsafe { orbit_scan_folder(app.0, bytes.as_ptr(), bytes.len(), &mut id) }
}

fn set_metric(app: &Handle, code: u32) {
    assert_eq!(unsafe { orbit_set_size_metric(app.0, code) }, ORBIT_OK);
}

fn rows(app: &Handle) -> Vec<(String, u64)> {
    let mut chart = OrbitChart::default();
    unsafe { orbit_chart_info(app.0, &mut chart) };
    (0..chart.ranked_len)
        .map(|i| {
            let mut row = OrbitRow::default();
            assert_eq!(unsafe { orbit_row_info(app.0, i, &mut row) }, ORBIT_OK);
            (text(unsafe { orbit_row_name(app.0, i) }), row.size)
        })
        .collect()
}

fn wait_for(app: &Handle, want: u32) -> OrbitState {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let state = poll(app);
        if state.status == want {
            return state;
        }
        assert!(
            Instant::now() < deadline,
            "timed out in status {}",
            state.status
        );
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn creation_refresh_and_poll_never_scan() {
    let app = Handle(orbit_app_new());
    assert!(!app.0.is_null());
    unsafe { orbit_refresh(app.0) };
    for _ in 0..20 {
        assert_eq!(poll(&app).status, ORBIT_STATUS_IDLE);
        thread::sleep(Duration::from_millis(5));
    }
    let mut chart = OrbitChart::default();
    assert_eq!(unsafe { orbit_chart_info(app.0, &mut chart) }, ORBIT_OK);
    assert_eq!(chart.available, 0);
    // Scan with nothing selected is refused, not redirected to another disk.
    let mut id = 0;
    let code = unsafe { orbit_scan_selected(app.0, &mut id) };
    assert_eq!(code, ORBIT_ERR_NOTHING_SELECTED);
    assert_eq!(poll(&app).status, ORBIT_STATUS_IDLE);
}

#[test]
fn scan_accounting_matches_the_core_scanner() {
    let root = tree("accounting");
    let expected = orbit_core::scan_path(&root).unwrap();
    let app = Handle(orbit_app_new());
    assert_eq!(scan_folder(&app, &root), ORBIT_OK);
    let state = wait_for(&app, ORBIT_STATUS_FINISHED);
    assert_eq!(state.logical_bytes, expected.root().size());
    assert_eq!(state.logical_bytes, 60);
    assert_eq!(state.regular_files, expected.file_count());
    assert_eq!(state.directories, expected.directory_count());
    assert_eq!(state.policy_skips, expected.skipped().policy_skips());
    assert_eq!(state.policy_skips, 1, "the symlink");
    assert_eq!(state.unreadable, 0);
    assert_eq!(state.complete, 1);
    assert_ne!(state.result_id, 0);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn second_scan_while_running_is_busy_and_cancel_keeps_nothing() {
    let root = tree("cancel");
    let app = Handle(orbit_app_new());
    assert_eq!(scan_folder(&app, &root), ORBIT_OK);
    // Whether or not the tiny scan already finished, cancel must leave no result.
    unsafe { orbit_cancel(app.0) };
    let state = poll(&app);
    if state.status == ORBIT_STATUS_SCANNING {
        assert_eq!(scan_folder(&app, &root), ORBIT_ERR_BUSY);
    }
    assert!(matches!(
        state.status,
        ORBIT_STATUS_CANCELLED | ORBIT_STATUS_FINISHED
    ));
    if state.status == ORBIT_STATUS_CANCELLED {
        let mut chart = OrbitChart::default();
        unsafe { orbit_chart_info(app.0, &mut chart) };
        assert_eq!(chart.available, 0);
    }
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn missing_root_fails_cleanly() {
    let root = scratch("missing");
    fs::remove_dir_all(&root).unwrap();
    let app = Handle(orbit_app_new());
    assert_eq!(scan_folder(&app, &root), ORBIT_OK);
    let state = wait_for(&app, ORBIT_STATUS_FAILED);
    assert_eq!(state.result_id, 0);
    assert!(!text(unsafe { orbit_failure_message(app.0) }).is_empty());
}

fn path_of(app: &Handle, rid: u64, path: &[u64]) -> Vec<u8> {
    let mut buf = vec![0u8; 4096];
    let n = unsafe {
        orbit_item_path(
            app.0,
            rid,
            path.as_ptr(),
            path.len(),
            buf.as_mut_ptr(),
            buf.len(),
        )
    };
    assert!(n > 0, "item path code {n}");
    buf.truncate(n as usize);
    buf
}

#[test]
fn rows_and_item_paths_follow_index_identity_with_awkward_names() {
    let root = tree("rows");
    let app = Handle(orbit_app_new());
    // Row order is by logical size here; Disk Usage would rank 4 KiB blocks.
    set_metric(&app, ORBIT_METRIC_LOGICAL_SIZE);
    assert_eq!(scan_folder(&app, &root), ORBIT_OK);
    let rid = wait_for(&app, ORBIT_STATUS_FINISHED).result_id;

    let mut chart = OrbitChart::default();
    unsafe { orbit_chart_info(app.0, &mut chart) };
    // "sub dir" (50), a.bin (10), empty (0). The symlink is not a row.
    assert_eq!(chart.ranked_len, 3);
    assert_eq!(text(unsafe { orbit_row_name(app.0, 0) }), "sub dir");
    let mut row = OrbitRow::default();
    assert_eq!(unsafe { orbit_row_info(app.0, 2, &mut row) }, ORBIT_OK);
    assert_eq!((row.size, row.is_dir), (0, 1), "empty folder stays listed");

    // sub dir / it's.bin: a folder and a file with a space and an apostrophe.
    let dir = path_of(&app, rid, &[0]);
    assert_eq!(OsStr::from_bytes(&dir), root.join("sub dir").as_os_str());
    let file = path_of(&app, rid, &[0, 0]);
    assert_eq!(
        OsStr::from_bytes(&file),
        root.join("sub dir/it's.bin").as_os_str()
    );

    // Terminal: a folder opens itself; a file opens its parent.
    let mut buf = vec![0u8; 4096];
    let n =
        unsafe { orbit_terminal_path(app.0, rid, [0u64, 0].as_ptr(), 2, buf.as_mut_ptr(), 4096) };
    assert_eq!(
        OsStr::from_bytes(&buf[..n as usize]),
        root.join("sub dir").as_os_str()
    );
    let n = unsafe { orbit_terminal_path(app.0, rid, [0u64].as_ptr(), 1, buf.as_mut_ptr(), 4096) };
    assert_eq!(
        OsStr::from_bytes(&buf[..n as usize]),
        root.join("sub dir").as_os_str()
    );

    // Actions: Expand only for directories; Collector always disabled.
    let mut acts = [0u32; 8];
    let n = unsafe { orbit_actions_for(app.0, rid, [0u64].as_ptr(), 1, acts.as_mut_ptr(), 8) };
    assert_eq!(&acts[..n as usize], &[0, 1, 2, 3, 4]);
    let n = unsafe { orbit_actions_for(app.0, rid, [0u64, 0].as_ptr(), 2, acts.as_mut_ptr(), 8) };
    assert_eq!(&acts[..n as usize], &[1, 2, 3, 4]);
    assert_eq!(orbit_action_enabled(ORBIT_ACTION_MOVE_TO_COLLECTOR), 0);
    assert_eq!(orbit_action_enabled(ORBIT_ACTION_PREVIEW), 1);
    assert_eq!(
        text(orbit_action_label(ORBIT_ACTION_OPEN_IN_TERMINAL)),
        "Open in Terminal"
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn stale_result_and_stale_path_do_nothing() {
    let root = tree("stale");
    let app = Handle(orbit_app_new());
    assert_eq!(scan_folder(&app, &root), ORBIT_OK);
    let first = wait_for(&app, ORBIT_STATUS_FINISHED).result_id;
    assert_eq!(scan_folder(&app, &root), ORBIT_OK);
    let second = wait_for(&app, ORBIT_STATUS_FINISHED).result_id;
    assert_ne!(first, second);

    let mut buf = [0u8; 16];
    let path = [0u64];
    // A menu built for the first result cannot act on the second.
    let code = unsafe { orbit_item_path(app.0, first, path.as_ptr(), 1, buf.as_mut_ptr(), 16) };
    assert_eq!(code, i64::from(ORBIT_ERR_STALE_RESULT));
    assert_eq!(
        unsafe { orbit_item_exists(app.0, first, path.as_ptr(), 1) },
        ORBIT_ERR_STALE_RESULT
    );
    assert_eq!(
        unsafe { orbit_select_path(app.0, first, path.as_ptr(), 1) },
        ORBIT_ERR_STALE_RESULT
    );
    // An out-of-range index never resolves to a neighbour.
    let bad = [9u64];
    assert_eq!(
        unsafe { orbit_item_exists(app.0, second, bad.as_ptr(), 1) },
        ORBIT_ERR_STALE_PATH
    );
    // A removed file is reported missing, not silently acted on.
    fs::remove_file(root.join("a.bin")).unwrap();
    assert_eq!(
        unsafe { orbit_item_exists(app.0, second, [1u64].as_ptr(), 1) },
        ORBIT_ERR_MISSING_PATH
    );
    // Cancel only applies to a running scan; a finished result is kept.
    unsafe { orbit_cancel(app.0) };
    let _ = poll(&app);
    assert_eq!(
        unsafe { orbit_item_exists(app.0, second, [0u64].as_ptr(), 1) },
        ORBIT_OK
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn unicode_names_survive_as_exact_bytes() {
    // APFS rejects non-UTF-8 names (EILSEQ), so the non-UTF-8 identity case is
    // covered by the core reader-seam tests; here the bytes must round-trip.
    let root = scratch("bytes");
    let odd = OsStr::new("caf\u{e9} \u{2603} it's \u{1F4C1}.bin");
    fs::write(root.join(odd), [0u8; 5]).unwrap();
    let app = Handle(orbit_app_new());
    assert_eq!(scan_folder(&app, &root), ORBIT_OK);
    let rid = wait_for(&app, ORBIT_STATUS_FINISHED).result_id;
    let bytes = path_of(&app, rid, &[0]);
    assert_eq!(OsStr::from_bytes(&bytes), root.join(odd).as_os_str());
    assert_eq!(
        unsafe { orbit_item_exists(app.0, rid, [0u64].as_ptr(), 1) },
        ORBIT_OK
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn hit_test_select_drill_and_keys_agree_on_one_item() {
    let root = tree("nav");
    let app = Handle(orbit_app_new());
    assert_eq!(scan_folder(&app, &root), ORBIT_OK);
    let rid = wait_for(&app, ORBIT_STATUS_FINISHED).result_id;

    let count = unsafe { orbit_layout_build(app.0, 100.0) };
    assert!(count >= 4);
    let mut centre = OrbitSegment::default();
    unsafe { orbit_segment_info(app.0, 0, &mut centre) };
    assert_eq!((centre.depth, centre.branch), (0, ORBIT_NO_BRANCH));

    // A point in ring 1 at 0.1 turns lies in "sub dir" (first, 83% of the arc).
    let ring_w = unsafe { orbit_layout_ring_width(app.0) };
    assert!(ring_w > 0.0);
    let mut out = [0u64; 8];
    let (x, y) = at(ring_w * 1.5, 0.1);
    let len = unsafe { orbit_hit_test(app.0, x, y, out.as_mut_ptr(), 8) };
    assert_eq!((len, out[0]), (1, 0));
    assert_eq!(
        unsafe { orbit_select_path(app.0, rid, out.as_ptr(), 1) },
        ORBIT_OK
    );

    let mut chart = OrbitChart::default();
    unsafe { orbit_chart_info(app.0, &mut chart) };
    assert_eq!(
        chart.cursor, 0,
        "clicking the chart focuses the same list row"
    );
    let mut row = OrbitRow::default();
    unsafe { orbit_row_info(app.0, 0, &mut row) };
    assert_eq!(row.selected, 1);

    // Down moves the cursor; Right drills into the cursor row, Left returns.
    assert_eq!(unsafe { orbit_navigate(app.0, ORBIT_NAV_DOWN) }, 1);
    assert_eq!(unsafe { orbit_navigate(app.0, ORBIT_NAV_UP) }, 1);
    assert_eq!(unsafe { orbit_navigate(app.0, ORBIT_NAV_DRILL_IN) }, 1);
    unsafe { orbit_chart_info(app.0, &mut chart) };
    assert_eq!((chart.drill_len, chart.ranked_len), (1, 2));
    assert_eq!(
        crumb_labels(&app).last().map(String::as_str),
        Some("sub dir")
    );
    assert_eq!(unsafe { orbit_navigate(app.0, ORBIT_NAV_DRILL_OUT) }, 1);
    // Drilling into a file is refused.
    assert_eq!(
        unsafe { orbit_drill_to(app.0, rid, [0u64, 0].as_ptr(), 2) },
        ORBIT_ERR_NOT_APPLICABLE
    );
    fs::remove_dir_all(&root).unwrap();
}

// ---- session, history and crumbs ----------------------------------------------

#[test]
fn the_report_outlives_the_picker_and_a_cancelled_scan() {
    let root = tree("session");
    let app = Handle(orbit_app_new());
    assert_eq!(scan_folder(&app, &root), ORBIT_OK);
    let first = wait_for(&app, ORBIT_STATUS_FINISHED);
    assert_eq!((first.has_report, first.screen), (1, 1));
    assert_eq!(
        text(unsafe { orbit_report_label(app.0) }),
        root.file_name().unwrap().to_string_lossy()
    );

    unsafe { orbit_show_picker(app.0) };
    let state = poll(&app);
    assert_eq!((state.screen, state.has_report, state.can_back), (0, 1, 1));
    assert_eq!(state.result_id, first.result_id, "same report kept");
    assert_eq!(unsafe { orbit_show_report(app.0) }, ORBIT_OK);
    assert_eq!(poll(&app).screen, 1);

    // The picker must not have started anything.
    unsafe { orbit_show_picker(app.0) };
    thread::sleep(Duration::from_millis(30));
    assert_eq!(poll(&app).status, ORBIT_STATUS_FINISHED);

    // A new scan keeps the old report until it completes, then replaces it.
    assert_eq!(scan_folder(&app, &root), ORBIT_OK);
    let during = poll(&app);
    if during.status == ORBIT_STATUS_SCANNING {
        assert_eq!(during.result_id, first.result_id);
        unsafe { orbit_cancel(app.0) };
        let after = poll(&app);
        assert_eq!(after.status, ORBIT_STATUS_CANCELLED);
        assert_eq!(after.result_id, first.result_id, "cancel creates no result");
        assert_eq!(scan_folder(&app, &root), ORBIT_OK);
    }
    let second = wait_for(&app, ORBIT_STATUS_FINISHED);
    assert_ne!(second.result_id, first.result_id);
    assert_eq!(second.screen, 1);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn back_forward_and_crumb_clicks_navigate_the_cache_only() {
    let root = tree("crumbs");
    let app = Handle(orbit_app_new());
    assert_eq!(scan_folder(&app, &root), ORBIT_OK);
    let rid = wait_for(&app, ORBIT_STATUS_FINISHED).result_id;

    // Ancestry: the volume label (or "/" when no listed volume holds the
    // folder) is context, then the real parents, then the scan root.
    // Context crumbs never navigate, and no backing Data path is shown.
    let labels = crumb_labels(&app);
    assert!(labels.len() >= 2);
    assert!(!labels.join("/").contains("System/Volumes/Data"));
    let root_index = labels.len() as u64 - 1;
    assert_eq!(unsafe { orbit_crumb_info(app.0, 0) }, 0);
    assert_eq!(unsafe { orbit_crumb_info(app.0, root_index) }, 1);
    assert_eq!(
        unsafe { orbit_crumb_go(app.0, 0) },
        ORBIT_ERR_NOT_APPLICABLE
    );

    assert_eq!(
        unsafe { orbit_drill_to(app.0, rid, [0u64].as_ptr(), 1) },
        ORBIT_OK
    );
    let labels = crumb_labels(&app);
    assert_eq!(labels.last().map(String::as_str), Some("sub dir"));
    assert_eq!(
        unsafe { orbit_crumb_info(app.0, labels.len() as u64 - 1) },
        2
    );

    // Click the scan-root crumb: back up, from the cache.
    assert_eq!(unsafe { orbit_crumb_go(app.0, root_index) }, ORBIT_OK);
    let mut chart = OrbitChart::default();
    unsafe { orbit_chart_info(app.0, &mut chart) };
    assert_eq!(chart.drill_len, 0);

    // Back returns to the drilled folder, back again to the root, then the picker.
    unsafe { orbit_go_back(app.0) };
    unsafe { orbit_chart_info(app.0, &mut chart) };
    assert_eq!(chart.drill_len, 1);
    unsafe { orbit_go_back(app.0) };
    unsafe { orbit_go_back(app.0) };
    let state = poll(&app);
    assert_eq!((state.screen, state.has_report), (0, 1));
    unsafe { orbit_go_forward(app.0) };
    assert_eq!(poll(&app).screen, 1);
    assert_eq!(poll(&app).status, ORBIT_STATUS_FINISHED, "no rescan");
    fs::remove_dir_all(&root).unwrap();
}

// ---- layout, tiny arcs, zoom and pan -------------------------------------------

#[test]
fn descendants_share_the_parent_color_branch_but_keep_distinct_hit_paths() {
    let root = scratch("subbranches");
    let home = root.join("Home").join(".colima");
    fs::create_dir_all(&home).unwrap();
    fs::write(home.join("first"), [0; 6]).unwrap();
    fs::write(home.join("second"), [0; 4]).unwrap();
    let app = Handle(orbit_app_new());
    assert_eq!(scan_folder(&app, &root), ORBIT_OK);
    let result = wait_for(&app, ORBIT_STATUS_FINISHED);
    assert_eq!(
        unsafe { orbit_drill_to(app.0, result.result_id, [0u64].as_ptr(), 1) },
        ORBIT_OK
    );
    assert_eq!(unsafe { orbit_layout_build(app.0, 180.0) }, 4);
    let ring = unsafe { orbit_layout_ring_width(app.0) };
    for (slot, turns) in [(0, 0.3), (1, 0.8)] {
        let mut seg = OrbitSegment::default();
        assert_eq!(
            unsafe { orbit_segment_info(app.0, 2 + slot, &mut seg) },
            ORBIT_OK
        );
        assert_eq!((seg.depth, seg.branch), (2, 0));
        let (x, y) = at(2.5 * ring, turns);
        assert_eq!(hit(&app, x, y), Some(vec![0, 0, slot]));
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn tiny_and_empty_items_are_list_only_and_zoom_never_changes_the_layout() {
    let root = scratch("tiny");
    fs::write(root.join("big.bin"), vec![0u8; 200_000]).unwrap();
    fs::write(root.join("tiny.bin"), [1u8]).unwrap();
    fs::write(root.join("zero.bin"), []).unwrap();
    let app = Handle(orbit_app_new());
    set_metric(&app, ORBIT_METRIC_LOGICAL_SIZE);
    assert_eq!(scan_folder(&app, &root), ORBIT_OK);
    let state = wait_for(&app, ORBIT_STATUS_FINISHED);
    assert_eq!(state.logical_bytes, 200_001);

    let mut chart = OrbitChart::default();
    unsafe { orbit_chart_info(app.0, &mut chart) };
    assert_eq!(chart.ranked_len, 3, "all three stay in the list");

    // Centre + the one visible arc.
    let shown = unsafe { orbit_layout_build(app.0, 180.0) };
    assert_eq!(shown, 2);
    assert!(orbit_min_arc_px() > 0.0);
    let ring_w = unsafe { orbit_layout_ring_width(app.0) };
    let mut seg = OrbitSegment::default();
    unsafe { orbit_segment_info(app.0, 1, &mut seg) };
    assert_eq!((seg.start, seg.end - seg.start > 0.9999), (0.0, true));
    assert!(seg.end < 1.0, "the omitted sliver leaves its true gap");

    // Pointing into the gap hits nothing; the big arc is hit.
    let (x, y) = at(ring_w * 1.5, 0.9999975);
    assert_eq!(hit(&app, x, y), None);
    let (x, y) = at(ring_w * 1.5, 0.5);
    assert_eq!(hit(&app, x, y), Some(vec![0]));

    // Zoom about a point: layout and hits are unchanged in chart terms.
    unsafe { orbit_zoom_about(app.0, 40.0, -25.0, 6.0) };
    let mut vp = [0f64; 3];
    assert_eq!(unsafe { orbit_viewport(app.0, vp.as_mut_ptr()) }, ORBIT_OK);
    assert!((vp[0] - 6.0).abs() < 1e-12);
    assert_eq!(
        unsafe { orbit_layout_build(app.0, 180.0) },
        shown,
        "layout ignores zoom"
    );
    // The chart point that was under (40,-25) is still under it.
    let (cx, cy) = ((40.0 - vp[1]) / vp[0], (-25.0 - vp[2]) / vp[0]);
    assert!((cx - 40.0).abs() < 1e-9 && (cy + 25.0).abs() < 1e-9);
    // Draw position of an arc point maps to a hit through the same transform.
    let (px, py) = at(ring_w * 1.5, 0.5);
    let (sx, sy) = (px * vp[0] + vp[1], py * vp[0] + vp[2]);
    assert_eq!(hit(&app, sx, sy), Some(vec![0]));
    // Zoom changed no folder.
    unsafe { orbit_chart_info(app.0, &mut chart) };
    assert_eq!(chart.drill_len, 0);

    unsafe { orbit_pan(app.0, 10.0, 5.0) };
    unsafe { orbit_viewport(app.0, vp.as_mut_ptr()) };
    unsafe { orbit_reset_zoom(app.0) };
    let mut after = [0f64; 3];
    unsafe { orbit_viewport(app.0, after.as_mut_ptr()) };
    assert_eq!(after, [1.0, 0.0, 0.0]);
    fs::remove_dir_all(&root).unwrap();
}

// ---- scan issues ----------------------------------------------------------------

#[test]
fn issues_expose_exact_counts_reasons_and_no_sizes() {
    let root = tree("issues");
    let locked = root.join("locked");
    fs::create_dir(&locked).unwrap();
    fs::write(locked.join("hidden.bin"), [0u8; 50]).unwrap();
    fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();

    let app = Handle(orbit_app_new());
    let mut none = OrbitIssues::default();
    assert_eq!(unsafe { orbit_issues_build(app.0, &mut none) }, ORBIT_OK);
    assert_eq!(none.available, 0, "no report, no issues");

    assert_eq!(scan_folder(&app, &root), ORBIT_OK);
    let state = wait_for(&app, ORBIT_STATUS_FINISHED);
    assert_eq!((state.unreadable, state.complete), (1, 0));

    let mut issues = OrbitIssues::default();
    assert_eq!(unsafe { orbit_issues_build(app.0, &mut issues) }, ORBIT_OK);
    assert_eq!(issues.available, 1);
    assert_eq!((issues.unreadable, issues.symlinks), (1, 1));
    assert_eq!(issues.other_filesystems + issues.special_files, 0);
    assert_eq!((issues.unreadable_listed, issues.skipped_listed), (1, 1));
    assert_eq!(
        (issues.unreadable_truncated, issues.skipped_truncated),
        (0, 0)
    );
    assert_eq!(issues.incomplete, 1);

    // Entry 0 is the unreadable group, entry 1 the intentional skip.
    assert_eq!(unsafe { orbit_issue_info(app.0, 0) }, 0);
    assert_eq!(unsafe { orbit_issue_info(app.0, 1) }, 1);
    assert_eq!(unsafe { orbit_issue_info(app.0, 2) }, -1);
    let reason = text(unsafe { orbit_issue_reason(app.0, 0) });
    assert!(reason.starts_with("Could not be read"), "{reason}");
    let mut buf = vec![0u8; 4096];
    let n = unsafe { orbit_issue_path(app.0, 0, buf.as_mut_ptr(), buf.len()) };
    assert_eq!(OsStr::from_bytes(&buf[..n as usize]), locked.as_os_str());
    let n = unsafe { orbit_issue_path(app.0, 1, buf.as_mut_ptr(), buf.len()) };
    assert_eq!(
        OsStr::from_bytes(&buf[..n as usize]),
        root.join("link").as_os_str()
    );

    fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    fs::remove_dir_all(&root).unwrap();
}

// ---- size metric -----------------------------------------------------------------

/// Sparse file, hard-linked pair and small files: the two metrics disagree on
/// totals and on which row is largest.
fn metric_tree(tag: &str) -> PathBuf {
    let root = scratch(tag);
    let sparse = fs::File::create(root.join("sparse.bin")).unwrap();
    sparse.set_len(4 * 1024 * 1024).unwrap();
    drop(sparse);
    fs::write(root.join("linked-a.bin"), vec![1u8; 20_000]).unwrap();
    fs::hard_link(root.join("linked-a.bin"), root.join("linked-b.bin")).unwrap();
    fs::write(root.join("small.txt"), b"x").unwrap();
    root
}

#[test]
fn disk_usage_is_the_default_metric_and_its_names_are_not_reclaimable_claims() {
    let app = Handle(orbit_app_new());
    assert_eq!(unsafe { orbit_size_metric(app.0) }, ORBIT_METRIC_DISK_USAGE);
    assert_eq!(
        text(orbit_size_metric_name(ORBIT_METRIC_DISK_USAGE)),
        "Disk Usage"
    );
    assert_eq!(
        text(orbit_size_metric_name(ORBIT_METRIC_LOGICAL_SIZE)),
        "Logical Size"
    );
    for code in [ORBIT_METRIC_DISK_USAGE, ORBIT_METRIC_LOGICAL_SIZE] {
        let words = text(orbit_size_explanation(code)).to_lowercase();
        assert!(
            !words.contains("reclaim") || words.contains("not"),
            "{words}"
        );
    }
    assert_eq!(
        unsafe { orbit_set_size_metric(app.0, 99) },
        ORBIT_ERR_BAD_ARGUMENT
    );
    assert_eq!(unsafe { orbit_size_metric(app.0) }, ORBIT_METRIC_DISK_USAGE);
}

#[test]
fn totals_rows_and_segments_follow_the_selected_metric() {
    use std::os::unix::fs::MetadataExt;
    let root = metric_tree("metric");
    let app = Handle(orbit_app_new());
    assert_eq!(scan_folder(&app, &root), ORBIT_OK);
    let state = wait_for(&app, ORBIT_STATUS_FINISHED);

    let mut seen = std::collections::HashSet::new();
    let (mut logical, mut allocated) = (0, 0);
    for name in ["sparse.bin", "linked-a.bin", "linked-b.bin", "small.txt"] {
        let m = fs::metadata(root.join(name)).unwrap();
        logical += m.len();
        if seen.insert((m.dev(), m.ino())) {
            allocated += m.blocks() * 512;
        }
    }
    // Disk Usage is the default.
    assert_eq!(state.metric, ORBIT_METRIC_DISK_USAGE);
    assert_eq!(state.logical_bytes, logical);
    assert_eq!(state.allocated_bytes, allocated);
    assert_eq!(state.presented_bytes, allocated);
    let disk_rows = rows(&app);
    assert_eq!(disk_rows.iter().map(|r| r.1).sum::<u64>(), allocated);
    assert_ne!(disk_rows[0].0, "sparse.bin", "a hole is not disk usage");
    let mut chart = OrbitChart::default();
    unsafe { orbit_chart_info(app.0, &mut chart) };
    assert_eq!(chart.drill_size, allocated);
    let shown = unsafe { orbit_layout_build(app.0, 180.0) };
    let mut centre = OrbitSegment::default();
    unsafe { orbit_segment_info(app.0, 0, &mut centre) };
    assert_eq!(centre.size, allocated);
    assert!(shown >= 2);
    let linked_zero = disk_rows
        .iter()
        .filter(|r| r.0.starts_with("linked-"))
        .count();
    assert_eq!(linked_zero, 2, "both names stay listed");
    assert_eq!(
        disk_rows
            .iter()
            .filter(|r| r.0.starts_with("linked-") && r.1 == 0)
            .count(),
        1,
        "only one link carries the allocation"
    );

    // Switch: same scan, new presentation.
    let before = state.result_id;
    set_metric(&app, ORBIT_METRIC_LOGICAL_SIZE);
    let state = poll(&app);
    assert_eq!(state.status, ORBIT_STATUS_FINISHED);
    assert_eq!(state.metric, ORBIT_METRIC_LOGICAL_SIZE);
    assert_eq!(state.presented_bytes, logical);
    assert_eq!(
        state.allocated_bytes, allocated,
        "both totals stay available"
    );
    assert_ne!(state.result_id, before, "old menus become stale");
    let logical_rows = rows(&app);
    assert_eq!(logical_rows[0], ("sparse.bin".to_owned(), 4 * 1024 * 1024));
    assert_eq!(logical_rows.iter().map(|r| r.1).sum::<u64>(), logical);
    unsafe { orbit_chart_info(app.0, &mut chart) };
    assert_eq!(chart.drill_size, logical);
    unsafe { orbit_layout_build(app.0, 180.0) };
    unsafe { orbit_segment_info(app.0, 0, &mut centre) };
    assert_eq!(centre.size, logical);

    // A row's displayed rank is not its index in the original scan tree.
    let mut first = OrbitRow::default();
    assert_eq!(unsafe { orbit_row_info(app.0, 0, &mut first) }, ORBIT_OK);
    assert_ne!(first.child_index, 0);
    assert_eq!(
        path_of(&app, state.result_id, &[first.child_index]),
        root.join("sparse.bin").as_os_str().as_encoded_bytes()
    );
    let mut arc = OrbitSegment::default();
    assert_eq!(unsafe { orbit_segment_info(app.0, 1, &mut arc) }, ORBIT_OK);
    assert_eq!((arc.depth, arc.branch, arc.size), (1, 0, first.size));
    let (x, y) = at(
        1.5 * unsafe { orbit_layout_ring_width(app.0) },
        (arc.start + arc.end) / 2.0,
    );
    assert_eq!(hit(&app, x, y), Some(vec![first.child_index]));

    // A menu built before the switch cannot act on the re-sorted list.
    assert_eq!(
        unsafe { orbit_item_exists(app.0, before, [0u64].as_ptr(), 1) },
        ORBIT_ERR_STALE_RESULT
    );
    assert_eq!(
        unsafe { orbit_item_exists(app.0, state.result_id, [0u64].as_ptr(), 1) },
        ORBIT_OK
    );

    // And back again.
    set_metric(&app, ORBIT_METRIC_DISK_USAGE);
    let state = poll(&app);
    assert_eq!(state.presented_bytes, allocated);
    assert_eq!(rows(&app), disk_rows);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_scan_started_in_logical_mode_reports_the_same_numbers() {
    let root = metric_tree("metric-logical");
    let app = Handle(orbit_app_new());
    set_metric(&app, ORBIT_METRIC_LOGICAL_SIZE);
    assert_eq!(scan_folder(&app, &root), ORBIT_OK);
    let logical_state = wait_for(&app, ORBIT_STATUS_FINISHED);
    assert_eq!(logical_state.metric, ORBIT_METRIC_LOGICAL_SIZE);
    assert_eq!(logical_state.presented_bytes, logical_state.logical_bytes);

    set_metric(&app, ORBIT_METRIC_DISK_USAGE);
    let disk_state = poll(&app);
    assert_eq!(disk_state.logical_bytes, logical_state.logical_bytes);
    assert_eq!(disk_state.allocated_bytes, logical_state.allocated_bytes);
    assert_eq!(disk_state.presented_bytes, disk_state.allocated_bytes);

    let cli = orbit_core::scan_path(&root).unwrap();
    assert_eq!(
        cli.logical_bytes(),
        logical_state.logical_bytes,
        "CLI figure"
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn switching_metric_resets_drill_and_never_scans() {
    let root = tree("metric-drill");
    let app = Handle(orbit_app_new());
    assert_eq!(scan_folder(&app, &root), ORBIT_OK);
    let state = wait_for(&app, ORBIT_STATUS_FINISHED);
    let mut chart = OrbitChart::default();
    assert_eq!(
        unsafe { orbit_drill_to(app.0, state.result_id, [0u64].as_ptr(), 1) },
        ORBIT_OK
    );
    unsafe { orbit_chart_info(app.0, &mut chart) };
    assert_eq!(chart.drill_len, 1);
    // Break the tree on disk: a rescan would now fail or differ.
    fs::remove_dir_all(&root).unwrap();
    set_metric(&app, ORBIT_METRIC_LOGICAL_SIZE);
    let after = poll(&app);
    assert_eq!(after.status, ORBIT_STATUS_FINISHED);
    assert_eq!(after.logical_bytes, state.logical_bytes);
    unsafe { orbit_chart_info(app.0, &mut chart) };
    assert_eq!(chart.drill_len, 0);
    assert_eq!(chart.has_selection, 0);
}
