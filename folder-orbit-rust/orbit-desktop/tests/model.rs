//! Explicit-scan rules and volume-disappearance handling, through fakes.

mod common;

use std::{fs, path::Path, sync::atomic::Ordering};

use common::{rig, settle, synthetic_tree, volume, wait_until};
use orbit_desktop::{
    model::{ScanState, StartError},
    volume::VolumeKind,
};

// ---- nothing starts on its own ---------------------------------------------

#[test]
fn launch_lists_volumes_but_starts_nothing() {
    let tree = synthetic_tree("launch");
    let mut r = rig(vec![volume("Fixture", &tree, VolumeKind::DiskImage)]);
    assert_eq!(r.model.volumes().len(), 1);
    assert_eq!(*r.model.state(), ScanState::Idle);
    r.model.poll();
    settle();
    assert_eq!(r.reader.touched(), 0);
    assert_eq!(r.model.state(), &ScanState::Idle);
    assert!(r.model.selected().is_none(), "no default target");
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn selection_and_refresh_and_mount_changes_never_scan() {
    let tree = synthetic_tree("mounts");
    let fixture = volume("Fixture", &tree, VolumeKind::DiskImage);
    let mut r = rig(vec![]);
    // Attach.
    r.volumes.set(vec![fixture.clone()]);
    r.model.refresh();
    assert_eq!(r.model.volumes().len(), 1);
    // Select, reselect, clear.
    r.model.select(Some(fixture.id.clone()));
    assert!(r.model.selected().is_some());
    r.model.select(None);
    // Another volume appears, then everything detaches.
    r.volumes.set(vec![
        fixture.clone(),
        volume("Other", Path::new("/Volumes/Other"), VolumeKind::External),
    ]);
    r.model.refresh();
    r.volumes.set(vec![]);
    r.model.refresh();
    r.model.poll();
    settle();
    assert_eq!(r.reader.touched(), 0);
    assert_eq!(r.model.state(), &ScanState::Idle);
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn selecting_an_unlisted_volume_selects_nothing() {
    let mut r = rig(vec![volume(
        "A",
        Path::new("/Volumes/A"),
        VolumeKind::External,
    )]);
    let ghost = volume("Ghost", Path::new("/Volumes/Ghost"), VolumeKind::External).id;
    r.model.select(Some(ghost));
    assert!(r.model.selected().is_none());
}

#[test]
fn cancelled_picker_starts_nothing_and_leaves_state_alone() {
    let mut r = rig(vec![]);
    *r.picker.answer.lock().unwrap() = None;
    let outcome = r.model.choose_folder(&mut r.picker);
    assert_eq!(outcome, Ok(None));
    assert_eq!(r.picker.opened.load(Ordering::SeqCst), 1);
    settle();
    assert_eq!(r.reader.touched(), 0);
    assert_eq!(r.model.state(), &ScanState::Idle);
}

#[test]
fn scan_without_selection_is_refused_and_touches_nothing() {
    let mut r = rig(vec![volume(
        "A",
        Path::new("/Volumes/A"),
        VolumeKind::External,
    )]);
    assert_eq!(r.model.scan_selected(), Err(StartError::NothingSelected));
    assert_eq!(r.model.can_scan(), Err(StartError::NothingSelected));
    settle();
    assert_eq!(r.reader.touched(), 0);
}

// ---- explicit starts ---------------------------------------------------------

#[test]
fn explicit_scan_of_a_selected_volume_reports_a_logical_size() {
    let tree = synthetic_tree("scan");
    let fixture = volume("Fixture", &tree, VolumeKind::DiskImage);
    let mut r = rig(vec![fixture.clone()]);
    r.model.select(Some(fixture.id.clone()));
    let id = r.model.scan_selected().expect("scan starts");
    assert!(matches!(r.model.state(), ScanState::Scanning { id: got, .. } if *got == id));
    wait_until(&mut r.model, |m| !m.is_scanning());
    let ScanState::Finished {
        summary, target, ..
    } = r.model.state()
    else {
        panic!("unexpected state {:?}", r.model.state());
    };
    assert_eq!(target.label, "Fixture");
    assert!(target.is_volume_root);
    assert_eq!(summary.logical_bytes, 60);
    assert_eq!((summary.regular_files, summary.directories), (3, 2));
    assert!(summary.complete);
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn confirmed_folder_starts_one_scan_and_needs_no_listed_volume() {
    let tree = synthetic_tree("folder");
    let mut r = rig(vec![]);
    *r.picker.answer.lock().unwrap() = Some(tree.clone());
    let id = r.model.choose_folder(&mut r.picker).unwrap().expect("scan");
    assert!(matches!(r.model.state(), ScanState::Scanning { id: got, .. } if *got == id));
    wait_until(&mut r.model, |m| !m.is_scanning());
    let ScanState::Finished {
        summary, target, ..
    } = r.model.state()
    else {
        panic!("unexpected state {:?}", r.model.state());
    };
    assert!(!target.is_volume_root);
    assert_eq!(summary.logical_bytes, 60);
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn startup_volume_scan_is_refused_with_a_reason() {
    let mut r = rig(vec![volume(
        "Macintosh HD",
        Path::new("/"),
        VolumeKind::Startup,
    )]);
    let id = r.model.volumes()[0].id.clone();
    r.model.select(Some(id));
    assert!(matches!(r.model.can_scan(), Err(StartError::Blocked(_))));
    assert!(matches!(
        r.model.scan_selected(),
        Err(StartError::Blocked(_))
    ));
    settle();
    assert_eq!(r.reader.touched(), 0);
}

#[test]
fn second_start_while_scanning_is_refused() {
    let tree = synthetic_tree("busy");
    let fixture = volume("Fixture", &tree, VolumeKind::DiskImage);
    let mut r = rig(vec![fixture.clone()]);
    r.reader.hold.store(true, Ordering::SeqCst);
    r.model.select(Some(fixture.id.clone()));
    r.model.scan_selected().unwrap();
    assert_eq!(r.model.scan_selected(), Err(StartError::Busy));
    *r.picker.answer.lock().unwrap() = Some(tree.clone());
    assert_eq!(r.model.choose_folder(&mut r.picker), Err(StartError::Busy));
    assert_eq!(
        r.picker.opened.load(Ordering::SeqCst),
        0,
        "picker not even opened"
    );
    assert!(!r.model.can_choose_folder());
    r.model.cancel();
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn cancel_keeps_no_result_and_nothing_publishes_later() {
    let tree = synthetic_tree("cancel");
    let fixture = volume("Fixture", &tree, VolumeKind::DiskImage);
    let mut r = rig(vec![fixture.clone()]);
    r.reader.hold.store(true, Ordering::SeqCst);
    r.model.select(Some(fixture.id.clone()));
    r.model.scan_selected().unwrap();
    r.model.cancel();
    assert!(matches!(r.model.state(), ScanState::Cancelled { .. }));
    r.reader.hold.store(false, Ordering::SeqCst);
    settle();
    r.model.poll();
    assert!(matches!(r.model.state(), ScanState::Cancelled { .. }));
    // A new explicit scan after cancel works.
    r.model.scan_selected().unwrap();
    wait_until(&mut r.model, |m| !m.is_scanning());
    assert!(matches!(r.model.state(), ScanState::Finished { .. }));
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn unreadable_root_is_reported_as_failure_not_a_zero_size() {
    let missing =
        std::env::temp_dir().join(format!("orbit-desktop-missing-{}", std::process::id()));
    let mut r = rig(vec![]);
    *r.picker.answer.lock().unwrap() = Some(missing);
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    wait_until(&mut r.model, |m| !m.is_scanning());
    assert!(matches!(r.model.state(), ScanState::Failed { .. }));
}

// ---- volume disappearance --------------------------------------------------

#[test]
fn selected_volume_disappearing_clears_selection_without_fallback() {
    let tree = synthetic_tree("gone-select");
    let fixture = volume("Fixture", &tree, VolumeKind::DiskImage);
    let startup = volume("Macintosh HD", Path::new("/"), VolumeKind::Startup);
    let other = volume("Other", Path::new("/Volumes/Other"), VolumeKind::External);
    let mut r = rig(vec![startup.clone(), other, fixture.clone()]);
    r.model.select(Some(fixture.id.clone()));

    // Detach between selection and the Scan press; the list was not refreshed
    // by the UI yet, so the press itself must notice.
    r.volumes.set(vec![
        startup,
        volume("Other", Path::new("/Volumes/Other"), VolumeKind::External),
    ]);
    assert_eq!(r.model.scan_selected(), Err(StartError::VolumeGone));
    assert!(r.model.selected().is_none());
    assert_eq!(r.model.state(), &ScanState::Idle);
    // The next press has no selection and still starts nothing.
    assert_eq!(r.model.scan_selected(), Err(StartError::NothingSelected));
    settle();
    assert_eq!(
        r.reader.touched(),
        0,
        "no scan of the fixture, startup or any other volume"
    );
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn volume_disappearing_mid_scan_cancels_and_invalidates() {
    let tree = synthetic_tree("gone-mid");
    let fixture = volume("Fixture", &tree, VolumeKind::DiskImage);
    let mut r = rig(vec![fixture.clone()]);
    r.reader.hold.store(true, Ordering::SeqCst);
    r.model.select(Some(fixture.id.clone()));
    r.model.scan_selected().unwrap();

    r.volumes.set(vec![]);
    r.model.refresh();
    assert!(matches!(
        r.model.state(),
        ScanState::Invalidated { target } if target.label == "Fixture"
    ));
    assert!(r.model.selected().is_none());

    // The old worker is released and finishes, or is cancelled; either way no
    // result may appear.
    r.reader.hold.store(false, Ordering::SeqCst);
    settle();
    r.model.poll();
    assert!(matches!(r.model.state(), ScanState::Invalidated { .. }));
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn finished_result_is_invalidated_when_its_volume_goes_away() {
    let tree = synthetic_tree("gone-after");
    let fixture = volume("Fixture", &tree, VolumeKind::DiskImage);
    let mut r = rig(vec![fixture.clone()]);
    r.model.select(Some(fixture.id.clone()));
    r.model.scan_selected().unwrap();
    wait_until(&mut r.model, |m| !m.is_scanning());
    assert!(matches!(r.model.state(), ScanState::Finished { .. }));
    r.volumes.set(vec![]);
    r.model.refresh();
    assert!(matches!(r.model.state(), ScanState::Invalidated { .. }));
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn folder_scan_on_a_listed_volume_is_invalidated_but_other_folders_are_not() {
    let tree = synthetic_tree("gone-folder");
    // The tree lives under the temp dir; pretend the mount point is its parent.
    let mount = tree.parent().unwrap().to_path_buf();
    let volume_a = volume("Mounted", &mount, VolumeKind::DiskImage);
    let mut r = rig(vec![volume_a]);
    *r.picker.answer.lock().unwrap() = Some(tree.clone());
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    wait_until(&mut r.model, |m| !m.is_scanning());
    r.volumes.set(vec![]);
    r.model.refresh();
    assert!(matches!(r.model.state(), ScanState::Invalidated { .. }));

    // A folder on no listed volume is not tied to any volume's lifetime.
    r.volumes.set(vec![]);
    r.model.choose_folder(&mut r.picker).unwrap().unwrap();
    wait_until(&mut r.model, |m| !m.is_scanning());
    r.model.refresh();
    assert!(matches!(r.model.state(), ScanState::Finished { .. }));
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn startup_volume_is_listed_first() {
    let r = rig(vec![
        volume("Zed", Path::new("/Volumes/Zed"), VolumeKind::External),
        volume("Macintosh HD", Path::new("/"), VolumeKind::Startup),
        volume("alpha", Path::new("/Volumes/alpha"), VolumeKind::DiskImage),
    ]);
    let names: Vec<_> = r.model.volumes().iter().map(|v| v.name.as_str()).collect();
    assert_eq!(names, ["Macintosh HD", "alpha", "Zed"]);
}
