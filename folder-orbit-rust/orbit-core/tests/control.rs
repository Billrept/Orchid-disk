//! Cancellation, progress throttling, scan IDs and stale-result rejection.

use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

use orbit_core::{
    CancelToken, DirectoryReader, EntryKind, FileId, FileSystemReader, LISTING_POLL_INTERVAL,
    ProgressThrottle, RawEntry, ReadFailure, ScanControl, ScanCoordinator, ScanError, ScanEvent,
    ScanProgress, ScanResult, scan, scan_with,
};

const DEV: u64 = 1;

type EntryHook = Box<dyn Fn(&Path, u64) + Send + Sync>;
type ListedHook = Box<dyn Fn(&Path) + Send + Sync>;

fn file(name: String, size: u64) -> RawEntry {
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

/// Thread-safe fake. `entries_hook` runs once per entry the fake "lists" and
/// may cancel mid-listing; the fake then honours the reader contract by
/// polling the token every `LISTING_POLL_INTERVAL` entries.
struct Fake {
    root: FileId,
    dirs: Vec<(PathBuf, Vec<RawEntry>)>,
    listed: Mutex<Vec<PathBuf>>,
    entries_produced: AtomicU64,
    on_entry: Option<EntryHook>,
    on_listed: Option<ListedHook>,
}

impl Fake {
    fn new(dirs: Vec<(&str, Vec<RawEntry>)>) -> Self {
        Self {
            root: FileId {
                device: DEV,
                inode: 100,
            },
            dirs: dirs
                .into_iter()
                .map(|(p, e)| (PathBuf::from(p), e))
                .collect(),
            listed: Mutex::new(Vec::new()),
            entries_produced: AtomicU64::new(0),
            on_entry: None,
            on_listed: None,
        }
    }

    fn listed(&self) -> Vec<PathBuf> {
        self.listed.lock().unwrap().clone()
    }
}

impl DirectoryReader for Fake {
    fn root_info(&self, _path: &Path) -> Result<RawEntry, ReadFailure> {
        Ok(RawEntry::new("root", EntryKind::Directory, 0, self.root))
    }

    fn entries(
        &self,
        path: &Path,
        _expect: Option<FileId>,
        cancel: &CancelToken,
    ) -> Result<Vec<RawEntry>, ReadFailure> {
        self.listed.lock().unwrap().push(path.to_path_buf());
        let source = self
            .dirs
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, e)| e.as_slice())
            .unwrap_or(&[]);
        let mut out = Vec::new();
        for (index, entry) in source.iter().enumerate() {
            if index % LISTING_POLL_INTERVAL == 0 && cancel.is_cancelled() {
                return Err(ReadFailure::cancelled());
            }
            let n = self.entries_produced.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some(hook) = &self.on_entry {
                hook(path, n);
            }
            out.push(entry.clone());
        }
        if let Some(hook) = &self.on_listed {
            hook(path);
        }
        Ok(out)
    }
}

fn wide(count: usize) -> Vec<RawEntry> {
    (0..count).map(|i| file(format!("f{i:06}"), 1)).collect()
}

// ---- cancellation ----------------------------------------------------------

#[test]
fn pre_cancelled_scan_does_no_filesystem_work() {
    let reader = Fake::new(vec![("/r", wide(10))]);
    let token = CancelToken::new();
    token.cancel();
    let outcome = scan_with(Path::new("/r"), &reader, ScanControl::new(token));
    assert_eq!(outcome.unwrap_err(), ScanError::Cancelled);
    assert!(reader.listed().is_empty());
}

#[test]
fn cancel_during_a_wide_listing_stops_within_one_poll_interval() {
    const CANCEL_AT: u64 = 1_000;
    let token = CancelToken::new();
    let mut reader = Fake::new(vec![("/r", wide(50_000))]);
    let hook_token = token.clone();
    reader.on_entry = Some(Box::new(move |_, n| {
        if n == CANCEL_AT {
            hook_token.cancel();
        }
    }));
    let outcome = scan_with(Path::new("/r"), &reader, ScanControl::new(token));
    assert_eq!(outcome.unwrap_err(), ScanError::Cancelled);
    let produced = reader.entries_produced.load(Ordering::SeqCst);
    assert!(produced >= CANCEL_AT);
    assert!(
        produced < CANCEL_AT + LISTING_POLL_INTERVAL as u64,
        "listing kept going: {produced} entries"
    );
}

#[test]
fn cancel_between_directories_prevents_the_next_listing() {
    let token = CancelToken::new();
    let mut reader = Fake::new(vec![
        ("/r", vec![dir("a", 1), dir("b", 2), dir("c", 3)]),
        ("/r/a", wide(3)),
        ("/r/b", wide(3)),
        ("/r/c", wide(3)),
    ]);
    let hook_token = token.clone();
    // Cancel as soon as /r/a has finished listing.
    reader.on_listed = Some(Box::new(move |path| {
        if path.ends_with("a") {
            hook_token.cancel();
        }
    }));
    let outcome = scan_with(Path::new("/r"), &reader, ScanControl::new(token));
    assert_eq!(outcome.unwrap_err(), ScanError::Cancelled);
    let listed = reader.listed();
    assert_eq!(listed, [PathBuf::from("/r"), PathBuf::from("/r/a")]);
}

#[test]
fn cancel_between_files_is_seen_per_entry_and_publishes_no_tree() {
    let token = CancelToken::new();
    let seen = Cell::new(0u64);
    let control = ScanControl::new(token.clone())
        .throttle(ProgressThrottle {
            every_entries: 1,
            min_interval: Duration::ZERO,
        })
        .on_progress(|p| {
            seen.set(seen.get() + 1);
            if p.entries_visited == 5 {
                token.cancel();
            }
        });
    let reader = Fake::new(vec![("/r", wide(100))]);
    let outcome = scan_with(Path::new("/r"), &reader, control);
    assert_eq!(outcome.unwrap_err(), ScanError::Cancelled);
    // No progress after the token was set.
    assert_eq!(seen.get(), 5);
}

#[test]
fn real_reader_stops_listing_when_cancelled() {
    let dir = std::env::temp_dir().join(format!("orbit-cancel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    for i in 0..(LISTING_POLL_INTERVAL * 2) {
        std::fs::write(dir.join(format!("f{i}")), b"x").unwrap();
    }
    let token = CancelToken::new();
    let reader = FileSystemReader::new();
    assert_eq!(
        reader
            .entries(&dir, None, &CancelToken::new())
            .unwrap()
            .len(),
        LISTING_POLL_INTERVAL * 2
    );
    token.cancel();
    let err = reader.entries(&dir, None, &token).unwrap_err();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(err, ReadFailure::cancelled());
}

#[test]
fn uncancelled_scan_with_control_matches_plain_scan() {
    let dirs = vec![
        ("/r", vec![dir("a", 1), file("x".into(), 9)]),
        ("/r/a", wide(40)),
    ];
    let plain = scan(Path::new("/r"), &Fake::new(dirs.clone())).unwrap();
    let controlled = scan_with(
        Path::new("/r"),
        &Fake::new(dirs),
        ScanControl::new(CancelToken::new()).on_progress(|_| {}),
    )
    .unwrap();
    assert_eq!(plain, controlled);
}

// ---- progress throttling ---------------------------------------------------

#[test]
fn progress_is_throttled_by_entries_and_by_time() {
    let reader = Fake::new(vec![("/r", wide(1_000))]);
    let reports = RefCell::new(Vec::new());
    let control = ScanControl::new(CancelToken::new())
        .throttle(ProgressThrottle {
            every_entries: 100,
            min_interval: Duration::ZERO,
        })
        .on_progress(|p| reports.borrow_mut().push(p));
    scan_with(Path::new("/r"), &reader, control).unwrap();
    let got = reports.borrow().clone();
    assert_eq!(got.len(), 10);
    assert_eq!(
        got[0],
        ScanProgress {
            entries_visited: 100,
            bytes_counted: 99
        }
    );
    assert!(
        got.windows(2)
            .all(|w| w[1].entries_visited >= w[0].entries_visited + 100)
    );

    // A long minimum interval suppresses everything in a fast scan.
    let quiet = Cell::new(0);
    let control = ScanControl::new(CancelToken::new())
        .throttle(ProgressThrottle {
            every_entries: 1,
            min_interval: Duration::from_secs(3600),
        })
        .on_progress(|_| quiet.set(quiet.get() + 1));
    scan_with(
        Path::new("/r"),
        &Fake::new(vec![("/r", wide(1_000))]),
        control,
    )
    .unwrap();
    assert_eq!(quiet.get(), 0);
}

// ---- scan IDs and stale rejection ------------------------------------------

fn tiny_result(size: u64) -> ScanResult {
    let reader = Fake::new(vec![("/r", vec![file("f".into(), size)])]);
    scan(Path::new("/r"), &reader).unwrap()
}

fn drain(coordinator: &ScanCoordinator) -> Vec<ScanEvent> {
    std::iter::from_fn(|| coordinator.try_next_event()).collect()
}

#[test]
fn coordinator_publishes_progress_then_result_for_the_current_id() {
    let coordinator = ScanCoordinator::new();
    let reader = Arc::new(Fake::new(vec![("/r", wide(10))]));
    let id = coordinator.start(PathBuf::from("/r"), reader);
    coordinator.join_workers();
    let events = drain(&coordinator);
    assert!(!events.is_empty());
    let Some(ScanEvent::Finished { id: got, outcome }) = events.into_iter().last() else {
        panic!("no finished event");
    };
    assert_eq!(got, id);
    assert_eq!(outcome.unwrap().root().size(), 10);
}

#[test]
fn old_run_finishing_after_a_newer_one_started_is_discarded() {
    let coordinator = ScanCoordinator::new();
    let (release_old, old_gate) = mpsc::channel::<()>();
    let (old_started_tx, old_started) = mpsc::channel::<()>();

    let old = coordinator.start_with(move |ctx| {
        old_started_tx.send(()).unwrap();
        old_gate.recv().unwrap(); // blocks until the newer run has finished
        // A misbehaving job: ignores cancellation, still tries to publish.
        assert!(ctx.cancel_token().is_cancelled());
        ctx.report(ScanProgress {
            entries_visited: 999,
            bytes_counted: 999,
        });
        Ok(tiny_result(1))
    });
    old_started.recv().unwrap();

    let newer = coordinator.start_with(|ctx| {
        ctx.report(ScanProgress {
            entries_visited: 1,
            bytes_counted: 2,
        });
        Ok(tiny_result(7))
    });
    assert!(newer > old);

    // Wait for the newer result to be published (not yet consumed), then let
    // the old run finish and try to overwrite it.
    let first = coordinator
        .next_event(Duration::from_secs(5))
        .expect("event");
    let mut events = vec![first];
    while !matches!(events.last(), Some(ScanEvent::Finished { .. })) {
        events.push(
            coordinator
                .next_event(Duration::from_secs(5))
                .expect("event"),
        );
    }
    release_old.send(()).unwrap();
    coordinator.join_workers();

    events.extend(drain(&coordinator));
    for event in &events {
        match event {
            ScanEvent::Progress { id, progress } => {
                assert_eq!(*id, newer);
                assert_eq!(progress.entries_visited, 1);
            }
            ScanEvent::Finished { id, outcome } => {
                assert_eq!(*id, newer);
                assert_eq!(outcome.as_ref().unwrap().root().size(), 7);
            }
        }
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e, ScanEvent::Finished { .. }))
    );
}

#[test]
fn old_run_finishing_before_the_newer_result_is_consumed_cannot_replace_it() {
    let coordinator = ScanCoordinator::new();
    let (release_old, old_gate) = mpsc::channel::<()>();
    let (old_started_tx, old_started) = mpsc::channel::<()>();
    coordinator.start_with(move |_| {
        old_started_tx.send(()).unwrap();
        old_gate.recv().unwrap();
        Ok(tiny_result(1))
    });
    old_started.recv().unwrap();
    let newer = coordinator.start_with(|_| Ok(tiny_result(7)));
    // Let the new run finish and the old run finish afterwards, with no read
    // in between.
    std::thread::sleep(Duration::from_millis(20));
    release_old.send(()).unwrap();
    coordinator.join_workers();
    let events = drain(&coordinator);
    assert_eq!(events.len(), 1);
    let ScanEvent::Finished { id, outcome } = &events[0] else {
        panic!("expected result")
    };
    assert_eq!((*id, outcome.as_ref().unwrap().root().size()), (newer, 7));
}

#[test]
fn cancel_drops_pending_events_and_blocks_later_publication() {
    let coordinator = ScanCoordinator::new();
    let (release, gate) = mpsc::channel::<()>();
    let (started_tx, started) = mpsc::channel::<()>();
    coordinator.start_with(move |ctx| {
        ctx.report(ScanProgress {
            entries_visited: 1,
            bytes_counted: 1,
        });
        started_tx.send(()).unwrap();
        gate.recv().unwrap();
        ctx.report(ScanProgress {
            entries_visited: 2,
            bytes_counted: 2,
        });
        Ok(tiny_result(1))
    });
    started.recv().unwrap();
    assert!(coordinator.cancel());
    assert!(!coordinator.cancel());
    release.send(()).unwrap();
    coordinator.join_workers();
    assert!(coordinator.try_next_event().is_none());
    assert_eq!(coordinator.current_id(), None);
}

#[test]
fn real_scan_cancelled_by_a_new_start_never_publishes_a_result() {
    let coordinator = ScanCoordinator::new();
    let (entered_tx, entered) = mpsc::channel::<()>();
    let (go, go_rx) = mpsc::channel::<()>();
    let mut reader = Fake::new(vec![("/slow", wide(5_000))]);
    reader.on_entry = Some(Box::new({
        let entered_tx = Mutex::new(entered_tx);
        let go_rx = Mutex::new(go_rx);
        move |_, n| {
            if n == 1 {
                entered_tx.lock().unwrap().send(()).unwrap();
                go_rx.lock().unwrap().recv().unwrap();
            }
        }
    }));
    let old = coordinator.start(PathBuf::from("/slow"), Arc::new(reader));
    entered.recv().unwrap();
    let newer = coordinator.start(
        PathBuf::from("/r"),
        Arc::new(Fake::new(vec![("/r", wide(3))])),
    );
    go.send(()).unwrap(); // old scan resumes, sees its token, stops
    coordinator.join_workers();
    assert!(newer > old);
    let finished: Vec<_> = drain(&coordinator)
        .into_iter()
        .filter_map(|e| match e {
            ScanEvent::Finished { id, outcome } => Some((id, outcome)),
            ScanEvent::Progress { .. } => None,
        })
        .collect();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].0, newer);
    assert_eq!(finished[0].1.as_ref().unwrap().root().size(), 3);
}
