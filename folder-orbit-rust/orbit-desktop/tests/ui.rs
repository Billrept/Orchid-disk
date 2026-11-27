//! The real widgets, driven through egui's accessibility tree: clicking the
//! actual buttons is the only way a scan starts. Labels are queried by text,
//! the same way a screen reader finds them.

mod common;

use std::{
    fs,
    sync::{Arc, atomic::Ordering},
};

use common::{CountingReader, FakePicker, FakeVolumes, synthetic_tree, volume};
use egui_kittest::{
    Harness,
    kittest::{NodeT, Queryable},
};
use orbit_desktop::{
    model::{Model, ScanState},
    ui::App,
    volume::VolumeKind,
};

struct Ui {
    harness: Harness<'static, App>,
    volumes: FakeVolumes,
    reader: Arc<CountingReader>,
    picker_opened: Arc<std::sync::atomic::AtomicUsize>,
    picker_answer: Arc<std::sync::Mutex<Option<std::path::PathBuf>>>,
}

fn ui(initial: Vec<orbit_desktop::volume::Volume>) -> Ui {
    let volumes = FakeVolumes::default();
    volumes.set(initial);
    let reader = CountingReader::new();
    let model = Model::new(Box::new(volumes.clone()), reader.clone());
    let picker = FakePicker {
        answer: Arc::new(std::sync::Mutex::new(None)),
        opened: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    };
    let (picker_opened, picker_answer) = (picker.opened.clone(), picker.answer.clone());
    let app = App::new(model, Box::new(picker));
    let harness = Harness::builder()
        .with_size(egui::vec2(720.0, 480.0))
        .build_ui_state(|ui, app: &mut App| app.show(ui), app);
    Ui {
        harness,
        volumes,
        reader,
        picker_opened,
        picker_answer,
    }
}

fn is_enabled(h: &Harness<'_, App>, label: &str) -> bool {
    !h.get_by_label(label).accesskit_node().is_disabled()
}

fn wait_finished(u: &mut Ui) {
    for _ in 0..400 {
        u.harness.run();
        if !u.harness.state().model().is_scanning() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("scan did not finish");
}

#[test]
fn window_opens_with_disks_and_no_scan() {
    let tree = synthetic_tree("ui-open");
    let mut u = ui(vec![volume("Fixture", &tree, VolumeKind::DiskImage)]);
    u.harness.run();
    assert!(u.harness.query_by_label_contains("Fixture").is_some());
    assert!(u.harness.query_by_label("Scan").is_some());
    assert!(u.harness.query_by_label("Choose Folder…").is_some());
    assert!(u.harness.query_by_label("Cancel").is_none());
    // Scan is disabled until a disk is selected, and nothing ran.
    assert!(!is_enabled(&u.harness, "Scan"));
    assert!(is_enabled(&u.harness, "Choose Folder…"));
    assert_eq!(u.reader.touched(), 0);
    assert_eq!(*u.harness.state().model().state(), ScanState::Idle);
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn selecting_a_row_does_not_scan_but_scan_button_does() {
    let tree = synthetic_tree("ui-scan");
    let mut u = ui(vec![volume("Fixture", &tree, VolumeKind::DiskImage)]);
    u.harness
        .state_mut()
        .model_mut()
        .set_metric(orbit_core::SizeMetric::LogicalSize);
    u.harness.run();
    u.harness.get_by_label_contains("Fixture").click();
    u.harness.run();
    assert!(u.harness.state().model().selected().is_some());
    assert_eq!(u.reader.touched(), 0, "row click alone must not scan");
    assert!(is_enabled(&u.harness, "Scan"));

    u.harness.get_by_label("Scan").click();
    u.harness.run();
    wait_finished(&mut u);
    assert!(
        u.harness
            .query_by_label_contains("Logical Size 60 bytes")
            .is_some()
    );
    assert!(u.harness.query_by_label("60 bytes exactly").is_some());
    assert!(u.reader.touched() > 0);
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn cancelled_picker_does_nothing_and_confirmed_folder_scans() {
    let tree = synthetic_tree("ui-pick");
    let mut u = ui(vec![]);
    u.harness.run();

    *u.picker_answer.lock().unwrap() = None;
    u.harness.get_by_label("Choose Folder…").click();
    u.harness.run();
    assert_eq!(u.picker_opened.load(Ordering::SeqCst), 1);
    assert_eq!(u.reader.touched(), 0);
    assert_eq!(*u.harness.state().model().state(), ScanState::Idle);

    *u.picker_answer.lock().unwrap() = Some(tree.clone());
    u.harness.get_by_label("Choose Folder…").click();
    u.harness.run();
    wait_finished(&mut u);
    assert!(matches!(
        u.harness.state().model().state(),
        ScanState::Finished { .. }
    ));
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn cancel_button_appears_only_while_scanning_and_discards_the_result() {
    let tree = synthetic_tree("ui-cancel");
    let fixture = volume("Fixture", &tree, VolumeKind::DiskImage);
    let mut u = ui(vec![fixture]);
    u.reader.hold.store(true, Ordering::SeqCst);
    u.harness.run();
    u.harness.get_by_label_contains("Fixture").click();
    u.harness.run();
    u.harness.get_by_label("Scan").click();
    // The spinner repaints forever while scanning, so step instead of run.
    u.harness.step();
    u.harness.step();
    assert!(u.harness.query_by_label("Cancel").is_some());
    assert!(!is_enabled(&u.harness, "Scan"));
    assert!(!is_enabled(&u.harness, "Choose Folder…"));

    u.harness.get_by_label("Cancel").click();
    u.harness.step();
    u.harness.step();
    u.reader.hold.store(false, Ordering::SeqCst);
    std::thread::sleep(std::time::Duration::from_millis(60));
    u.harness.run();
    assert!(u.harness.query_by_label("Cancel").is_none());
    assert!(u.harness.query_by_label_contains("cancelled").is_some());
    assert!(u.harness.query_by_label_contains("Logical size").is_none());
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn unmounting_the_selected_disk_removes_its_row_and_disables_scan() {
    let tree = synthetic_tree("ui-gone");
    let fixture = volume("Fixture", &tree, VolumeKind::DiskImage);
    let other = volume(
        "Other",
        std::path::Path::new("/Volumes/Other"),
        VolumeKind::External,
    );
    let mut u = ui(vec![fixture.clone(), other]);
    u.harness.run();
    u.harness.get_by_label_contains("Fixture").click();
    u.harness.run();
    assert!(is_enabled(&u.harness, "Scan"));

    u.volumes.set(vec![volume(
        "Other",
        std::path::Path::new("/Volumes/Other"),
        VolumeKind::External,
    )]);
    u.harness.state_mut().model_mut().refresh();
    u.harness.run();
    assert!(u.harness.query_by_label_contains("Fixture").is_none());
    assert!(!is_enabled(&u.harness, "Scan"), "no fallback selection");
    assert!(u.harness.state().model().selected().is_none());
    assert_eq!(u.reader.touched(), 0);
    fs::remove_dir_all(tree).unwrap();
}

#[test]
fn startup_disk_shows_the_limit_and_keeps_scan_disabled() {
    let mut u = ui(vec![volume(
        "Macintosh HD",
        std::path::Path::new("/"),
        VolumeKind::Startup,
    )]);
    u.harness.run();
    u.harness.get_by_label_contains("Macintosh HD").click();
    u.harness.run();
    assert!(!is_enabled(&u.harness, "Scan"));
    assert!(
        u.harness
            .query_by_label_contains("startup disk is not available")
            .is_some()
    );
    assert_eq!(u.reader.touched(), 0);
}
