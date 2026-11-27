use std::{
    collections::HashSet,
    ffi::OsString,
    path::{Path, PathBuf},
    time::{Duration, Instant},
    vec::IntoIter,
};

use crate::{
    control::{ScanControl, ScanProgress},
    model::{
        EntryKind, FailureKind, FileId, Node, RawEntry, ReadFailure, ScanError, ScanResult,
        SizeMetric, SkipReason, SkipSummary,
    },
    prefetch::Prefetch,
    reader::{DirectoryReader, FileSystemReader},
};

/// Scans `root` with the platform's default metadata reader.
pub fn scan_path(root: &Path) -> Result<ScanResult, ScanError> {
    scan(root, &FileSystemReader::new())
}

/// Scans `root` through `reader` and returns an immutable tree.
///
/// Traversal uses an explicit stack, so directory depth cannot overflow the
/// call stack. A directory whose listing fails stays in the tree as an
/// incomplete, empty node; failures never abort the scan. Only an unreadable
/// root, a non-directory root, or a 64-bit byte overflow return an error.
///
/// Every scan measures logical and allocated bytes. Entries of a directory
/// are visited in name order, so a hard-linked file's allocation is charged to
/// the same link whichever reader enumerated the directory; later links to
/// the same `(device, inode)` in this scan add no allocation. Logical bytes
/// count every link. The result presents `control`'s metric (logical by
/// default).
pub fn scan<R: DirectoryReader + ?Sized>(root: &Path, reader: &R) -> Result<ScanResult, ScanError> {
    scan_with(root, reader, ScanControl::default())
}

/// Like [`scan`], with cooperative cancellation and throttled progress.
///
/// Cancellation is polled before the root is examined, before every
/// directory listing, for every entry, and by the reader while it lists.
/// A cancelled scan returns `ScanError::Cancelled` and no partial tree, and
/// emits no further progress once the token is set.
pub fn scan_with<R: DirectoryReader + ?Sized>(
    root: &Path,
    reader: &R,
    control: ScanControl<'_>,
) -> Result<ScanResult, ScanError> {
    let started = Instant::now();
    let timing = std::env::var_os("ORCHID_SCAN_TIMING").is_some();
    if control.cancel.is_cancelled() {
        return Err(ScanError::Cancelled);
    }
    let info = reader.root_info(root).map_err(ScanError::RootUnreadable)?;
    if info.kind != EntryKind::Directory {
        return Err(ScanError::RootNotDirectory);
    }

    let metric = control.metric;
    let mut run = Run {
        root_device: info.id.device,
        metric,
        skipped: SkipSummary::default(),
        file_count: 0,
        directory_count: 1,
        control,
        visited: 0,
        bytes: 0,
        last_report_visited: 0,
        last_report_at: Instant::now(),
        linked: HashSet::new(),
        listing_time: timing.then_some(Duration::ZERO),
    };
    let root_name = root
        .file_name()
        .map(OsString::from)
        .unwrap_or_else(|| root.as_os_str().to_owned());
    let workers = std::env::var("ORCHID_SCAN_WORKERS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|count| [1, 2, 4, 8].contains(count))
        .unwrap_or(4);
    let concurrent = reader.concurrent_reader();
    let root_node = match (workers, concurrent) {
        (2 | 4 | 8, Some(concurrent)) => {
            let cancel = run.control.cancel.clone();
            Prefetch::run(concurrent, &cancel, workers - 1, |prefetch| {
                run.walk(reader, root, root_name, Some(prefetch))
            })
        }
        _ => run.walk(reader, root, root_name, None),
    }?;
    if run.control.cancel.is_cancelled() {
        return Err(ScanError::Cancelled);
    }
    if let Some(listing_time) = run.listing_time {
        eprintln!(
            "orchiddisk scan_ms={} listing_ms={} workers={} directories={} files={} fallback_listings={}",
            started.elapsed().as_millis(),
            listing_time.as_millis(),
            if concurrent.is_some() { workers } else { 1 },
            run.directory_count,
            run.file_count,
            run.control.cancel.fallback_listings(),
        );
    }
    Ok(ScanResult {
        root_path: root.to_path_buf(),
        root: root_node,
        skipped: run.skipped,
        file_count: run.file_count,
        directory_count: run.directory_count,
        metric,
    })
}

struct Run<'a> {
    root_device: u64,
    metric: SizeMetric,
    skipped: SkipSummary,
    file_count: u64,
    directory_count: u64,
    control: ScanControl<'a>,
    visited: u64,
    /// Bytes counted so far in the presented metric, for progress display.
    bytes: u64,
    last_report_visited: u64,
    last_report_at: Instant,
    /// Multi-link files already charged their allocation in this scan.
    linked: HashSet<FileId>,
    // Wall time on the traversal thread: reads, queueing, and waiting for read-ahead.
    listing_time: Option<Duration>,
}

/// A directory being filled: its unvisited entries and what has been gathered.
struct Frame {
    path: PathBuf,
    name: OsString,
    pending: IntoIter<RawEntry>,
    children: Vec<Node>,
    logical: u64,
    allocated: u64,
    metric: SizeMetric,
    incomplete: bool,
}

impl Frame {
    fn new(path: PathBuf, name: OsString, mut entries: Vec<RawEntry>, metric: SizeMetric) -> Self {
        // Name order makes hard-link attribution independent of the reader.
        entries.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        Self {
            path,
            name,
            children: Vec::with_capacity(entries.len()),
            pending: entries.into_iter(),
            logical: 0,
            allocated: 0,
            metric,
            incomplete: false,
        }
    }

    fn add(&mut self, node: Node) -> Result<(), ScanError> {
        self.logical = self
            .logical
            .checked_add(node.size_in(SizeMetric::LogicalSize))
            .ok_or(ScanError::SizeOverflow)?;
        self.allocated = self
            .allocated
            .checked_add(node.size_in(SizeMetric::DiskUsage))
            .ok_or(ScanError::SizeOverflow)?;
        self.incomplete |= node.is_incomplete();
        self.children.push(node);
        Ok(())
    }

    fn finish(self) -> Node {
        Node::directory(
            self.name,
            self.logical,
            self.allocated,
            self.metric,
            self.children,
            self.incomplete,
        )
    }
}

impl Run<'_> {
    fn walk<R: DirectoryReader + ?Sized>(
        &mut self,
        reader: &R,
        root: &Path,
        root_name: OsString,
        mut prefetch: Option<&mut Prefetch>,
    ) -> Result<Node, ScanError> {
        let mut stack = Vec::new();
        match self.open(reader, root.to_path_buf(), root_name, None, |_| None)? {
            Ok(frame) => stack.push(frame),
            Err(node) => return Ok(node),
        }

        loop {
            let Some(frame) = stack.last_mut() else {
                unreachable!("stack is non-empty until the root frame is popped");
            };
            if self.control.cancel.is_cancelled() {
                return Err(ScanError::Cancelled);
            }
            let Some(entry) = frame.pending.next() else {
                let node = stack.pop().map(Frame::finish);
                match (node, stack.last_mut()) {
                    (Some(node), Some(parent)) => parent.add(node)?,
                    (Some(node), None) => return Ok(node),
                    (None, _) => unreachable!("frame was just observed"),
                }
                continue;
            };

            self.visited += 1;
            self.maybe_report();

            match entry.kind {
                EntryKind::File => {
                    self.file_count += 1;
                    // A file with several links is charged once per scan.
                    let allocated = if entry.links > 1 && !self.linked.insert(entry.id) {
                        0
                    } else {
                        entry.allocated
                    };
                    let presented = match self.metric {
                        SizeMetric::DiskUsage => allocated,
                        SizeMetric::LogicalSize => entry.size,
                    };
                    self.bytes = self.bytes.saturating_add(presented);
                    frame.add(Node::file(entry.name, entry.size, allocated, self.metric))?;
                }
                EntryKind::Directory => {
                    if entry.id.device != self.root_device {
                        self.skipped
                            .record(|| frame.path.join(&entry.name), SkipReason::OtherFilesystem);
                        continue;
                    }
                    let path = frame.path.join(&entry.name);
                    self.directory_count += 1;
                    let device = self.root_device;
                    match self.open(reader, path, entry.name, Some(entry.id), |path| {
                        prefetch.as_deref_mut().and_then(|prefetch| {
                            prefetch.next_listing(
                                path,
                                &frame.path,
                                frame.pending.as_slice().iter(),
                                device,
                            )
                        })
                    })? {
                        Ok(child) => stack.push(child),
                        Err(node) => frame.add(node)?,
                    }
                }
                EntryKind::Symlink => {
                    self.skipped
                        .record(|| frame.path.join(&entry.name), SkipReason::Symlink);
                }
                EntryKind::Other => {
                    self.skipped
                        .record(|| frame.path.join(&entry.name), SkipReason::SpecialFile);
                }
                EntryKind::Unreadable(failure) => {
                    self.skipped.record(
                        || frame.path.join(&entry.name),
                        SkipReason::Unreadable(failure),
                    );
                    frame.incomplete = true;
                }
            }
        }
    }

    /// Reports progress when both throttle limits allow it. Never after cancel.
    fn maybe_report(&mut self) {
        let throttle = self.control.throttle;
        if self.visited - self.last_report_visited < throttle.every_entries {
            return;
        }
        let now = Instant::now();
        if now.duration_since(self.last_report_at) < throttle.min_interval
            || self.control.cancel.is_cancelled()
        {
            return;
        }
        self.last_report_visited = self.visited;
        self.last_report_at = now;
        let progress = ScanProgress {
            entries_visited: self.visited,
            bytes_counted: self.bytes,
        };
        if let Some(callback) = self.control.progress.as_mut() {
            callback(progress);
        }
    }

    /// Lists a directory. The inner `Err` is a directory that failed to
    /// list: it stays in the tree as a finished incomplete node (size zero)
    /// after being recorded. The outer `Err` is cancellation.
    fn open<R: DirectoryReader + ?Sized>(
        &mut self,
        reader: &R,
        path: PathBuf,
        name: OsString,
        expect: Option<FileId>,
        prefetch: impl FnOnce(&Path) -> Option<Result<Vec<RawEntry>, ReadFailure>>,
    ) -> Result<Result<Frame, Node>, ScanError> {
        if self.control.cancel.is_cancelled() {
            return Err(ScanError::Cancelled);
        }
        let started = self.listing_time.map(|_| Instant::now());
        let listing =
            prefetch(&path).unwrap_or_else(|| reader.entries(&path, expect, &self.control.cancel));
        if let (Some(total), Some(started)) = (&mut self.listing_time, started) {
            *total += started.elapsed();
        }
        match listing {
            Ok(entries) => Ok(Ok(Frame::new(path, name, entries, self.metric))),
            Err(failure) if failure.kind == FailureKind::Cancelled => Err(ScanError::Cancelled),
            Err(failure) => Ok(Err(self.unreadable_directory(path, name, failure))),
        }
    }

    fn unreadable_directory(
        &mut self,
        path: PathBuf,
        name: OsString,
        failure: ReadFailure,
    ) -> Node {
        self.skipped
            .record(|| path, SkipReason::Unreadable(failure));
        Node::directory(name, 0, 0, self.metric, Vec::new(), true)
    }
}
