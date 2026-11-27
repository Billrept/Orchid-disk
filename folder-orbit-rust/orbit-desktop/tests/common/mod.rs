// Shared fakes. `CountingReader` wraps the real reader and counts directory
// listings, so "nothing was started" is asserted as "the filesystem was
// never touched".
#![allow(dead_code)]

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use orbit_core::{CancelToken, DirectoryReader, FileId, FileSystemReader, RawEntry, ReadFailure};
use orbit_desktop::{
    model::{FolderPicker, Model},
    volume::{ScanPlan, Volume, VolumeId, VolumeKind, VolumeProvider},
};

pub struct CountingReader {
    inner: FileSystemReader,
    pub root_calls: AtomicUsize,
    pub list_calls: AtomicUsize,
    /// While set, listings wait (honouring cancellation), so a test can hold
    /// a scan open.
    pub hold: AtomicBool,
}

impl CountingReader {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: FileSystemReader::new(),
            root_calls: AtomicUsize::new(0),
            list_calls: AtomicUsize::new(0),
            hold: AtomicBool::new(false),
        })
    }

    pub fn touched(&self) -> usize {
        self.root_calls.load(Ordering::SeqCst) + self.list_calls.load(Ordering::SeqCst)
    }
}

impl DirectoryReader for CountingReader {
    fn root_info(&self, path: &Path) -> Result<RawEntry, ReadFailure> {
        self.root_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.root_info(path)
    }

    fn entries(
        &self,
        path: &Path,
        expect: Option<FileId>,
        cancel: &CancelToken,
    ) -> Result<Vec<RawEntry>, ReadFailure> {
        self.list_calls.fetch_add(1, Ordering::SeqCst);
        while self.hold.load(Ordering::SeqCst) {
            if cancel.is_cancelled() {
                return Err(ReadFailure::cancelled());
            }
            thread::sleep(Duration::from_millis(1));
        }
        self.inner.entries(path, expect, cancel)
    }
}

#[derive(Clone, Default)]
pub struct FakeVolumes(pub Arc<Mutex<Vec<Volume>>>);

impl FakeVolumes {
    pub fn set(&self, volumes: Vec<Volume>) {
        *self.0.lock().unwrap() = volumes;
    }
}

impl VolumeProvider for FakeVolumes {
    fn list(&mut self) -> Vec<Volume> {
        self.0.lock().unwrap().clone()
    }
}

pub struct FakePicker {
    pub answer: Arc<Mutex<Option<PathBuf>>>,
    pub opened: Arc<AtomicUsize>,
}

impl FolderPicker for FakePicker {
    fn pick_folder(&mut self) -> Option<PathBuf> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        self.answer.lock().unwrap().clone()
    }
}

pub fn volume(name: &str, mount: &Path, kind: VolumeKind) -> Volume {
    let scan_plan = if kind == VolumeKind::Startup {
        ScanPlan::Blocked(
            "Scanning the startup disk is not available: fixture. Use Choose Folder…".to_owned(),
        )
    } else {
        ScanPlan::Mount
    };
    Volume {
        id: VolumeId {
            device: format!("/dev/fake-{name}"),
            mount_point: mount.to_path_buf(),
        },
        name: name.to_owned(),
        kind,
        filesystem: "apfs".to_owned(),
        capacity_bytes: Some(1_000_000),
        available_bytes: Some(400_000),
        read_only: false,
        scan_plan,
    }
}

/// A synthetic tree: 3 files totalling 60 bytes in 2 directories.
pub fn synthetic_tree(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("orbit-desktop-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("a.bin"), [0u8; 10]).unwrap();
    fs::write(root.join("sub/b.bin"), [0u8; 20]).unwrap();
    fs::write(root.join("sub/c.bin"), [0u8; 30]).unwrap();
    root
}

pub fn wait_until(model: &mut Model, mut done: impl FnMut(&Model) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        model.poll();
        if done(model) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out; state: {:?}",
            model.state()
        );
        thread::sleep(Duration::from_millis(2));
    }
}

pub struct Rig {
    pub model: Model,
    pub volumes: FakeVolumes,
    pub reader: Arc<CountingReader>,
    pub picker: FakePicker,
}

pub fn rig(initial: Vec<Volume>) -> Rig {
    let volumes = FakeVolumes::default();
    volumes.set(initial);
    let reader = CountingReader::new();
    let model = Model::new(Box::new(volumes.clone()), reader.clone());
    Rig {
        model,
        volumes,
        reader,
        picker: FakePicker {
            answer: Arc::new(Mutex::new(None)),
            opened: Arc::new(AtomicUsize::new(0)),
        },
    }
}

pub fn settle() {
    // Give any wrongly started worker thread time to touch the filesystem.
    thread::sleep(Duration::from_millis(60));
}
