//! Immutable scan results and the types shared with the directory-reader seam.
//!
//! Note: `Node` derives `Debug`/`PartialEq`, which recurse with tree depth.
//! Traversal and `Drop` are iterative; avoid comparing or printing trees
//! deeper than a few thousand levels.

use std::{
    borrow::Cow,
    cmp::Ordering,
    ffi::{OsStr, OsString},
    fmt, io,
    path::PathBuf,
};

/// Which size a scan result presents as "the size": in the sunburst, the
/// ranked list, sort order and every total.
///
/// A scan always measures both. Logical size is the file length the OS
/// reports and counts every hard link. Disk usage is the space the file
/// occupies (`st_blocks × 512`) and counts each hard-linked file once per scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SizeMetric {
    /// Allocated bytes: `st_blocks × 512`, hard links counted once per scan.
    DiskUsage,
    /// Regular-file lengths, hard links counted every time.
    LogicalSize,
}

impl SizeMetric {
    pub const ALL: [SizeMetric; 2] = [SizeMetric::DiskUsage, SizeMetric::LogicalSize];

    /// Label shown wherever the metric is named.
    pub fn name(self) -> &'static str {
        match self {
            SizeMetric::DiskUsage => "Disk Usage",
            SizeMetric::LogicalSize => "Logical Size",
        }
    }

    /// Explains the accounting policy in user-facing text. Neither metric is
    /// ever described as reclaimable space.
    pub fn explanation(self) -> &'static str {
        match self {
            SizeMetric::DiskUsage => {
                "Disk Usage is the space regular files occupy on disk (allocated blocks, st_blocks × 512). Sparse files count only what is allocated, and each hard-linked file is counted once per scan. It is not a reclaimable-space estimate: deleting an item may free less, for example with clones, snapshots or links outside the scan."
            }
            SizeMetric::LogicalSize => {
                "Logical Size is the sum of regular-file lengths. It is not actual disk usage or a reclaimable-space estimate, and hard links may be counted more than once."
            }
        }
    }

    /// Stable code for the C ABI: 0 Disk Usage, 1 Logical Size.
    pub fn code(self) -> u32 {
        match self {
            SizeMetric::DiskUsage => 0,
            SizeMetric::LogicalSize => 1,
        }
    }

    pub fn from_code(code: u32) -> Option<Self> {
        match code {
            0 => Some(SizeMetric::DiskUsage),
            1 => Some(SizeMetric::LogicalSize),
            _ => None,
        }
    }
}

/// Identity of a filesystem object. Portable: a Windows reader can fill it
/// with the volume serial number and file index.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FileId {
    pub device: u64,
    pub inode: u64,
}

/// Why a read failed, reduced to what the scanner and UI act on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    PermissionDenied,
    /// The entry vanished between enumeration and the follow-up call.
    NotFound,
    /// The object at the path is not the one that was enumerated (renamed,
    /// replaced, or swapped for a symlink).
    Changed,
    /// The scan was cancelled while the reader was listing. Never a failure
    /// of the directory itself; the scanner turns it into `ScanError::Cancelled`.
    Cancelled,
    Other,
}

/// A failed read, with text that never contains the path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadFailure {
    pub kind: FailureKind,
    pub message: String,
}

impl ReadFailure {
    pub fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn changed() -> Self {
        Self::new(FailureKind::Changed, "Changed while scanning")
    }

    pub fn cancelled() -> Self {
        Self::new(FailureKind::Cancelled, "Cancelled")
    }
}

impl From<io::Error> for ReadFailure {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::PermissionDenied => {
                Self::new(FailureKind::PermissionDenied, "Permission denied")
            }
            io::ErrorKind::NotFound => Self::new(FailureKind::NotFound, "No longer exists"),
            _ => Self::new(FailureKind::Other, error.to_string()),
        }
    }
}

impl fmt::Display for ReadFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// What a directory entry is, without following symlinks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Directory,
    Symlink,
    /// Sockets, devices, FIFOs.
    Other,
    /// Metadata could not be read.
    Unreadable(ReadFailure),
}

/// Metadata for one directory entry. Never contains file contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawEntry {
    pub name: OsString,
    pub kind: EntryKind,
    /// Logical bytes; zero unless `kind` is `File`.
    pub size: u64,
    /// Allocated bytes (`st_blocks × 512`); zero unless `kind` is `File`.
    pub allocated: u64,
    /// Hard-link count of a regular file; 1 for everything else.
    pub links: u32,
    pub id: FileId,
}

impl RawEntry {
    /// An entry whose allocation equals its size and that has one link.
    pub fn new(name: impl Into<OsString>, kind: EntryKind, size: u64, id: FileId) -> Self {
        Self {
            name: name.into(),
            kind,
            size,
            allocated: size,
            links: 1,
            id,
        }
    }

    /// Sets the allocated bytes and hard-link count of a regular file.
    pub fn with_allocation(mut self, allocated: u64, links: u32) -> Self {
        self.allocated = allocated;
        self.links = links;
        self
    }
}

/// Kind of a node in a finished tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    File,
    Directory,
}

/// One file or directory in a finished scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    name: OsString,
    kind: NodeKind,
    logical: u64,
    allocated: u64,
    /// Which of the two sizes `size()` returns and children are sorted by.
    metric: SizeMetric,
    children: Box<[Node]>,
    incomplete: bool,
}

impl Drop for Node {
    /// Iterative, so dropping a very deep tree cannot overflow the stack.
    fn drop(&mut self) {
        let mut pending = std::mem::take(&mut self.children).into_vec();
        while let Some(mut node) = pending.pop() {
            pending.extend(std::mem::take(&mut node.children).into_vec());
        }
    }
}

impl Node {
    pub(crate) fn file(name: OsString, logical: u64, allocated: u64, metric: SizeMetric) -> Self {
        Self {
            name,
            kind: NodeKind::File,
            logical,
            allocated,
            metric,
            children: Box::default(),
            incomplete: false,
        }
    }

    pub(crate) fn directory(
        name: OsString,
        logical: u64,
        allocated: u64,
        metric: SizeMetric,
        mut children: Vec<Node>,
        incomplete: bool,
    ) -> Self {
        children.sort_unstable_by(Node::ordered);
        Self {
            name,
            kind: NodeKind::Directory,
            logical,
            allocated,
            metric,
            children: children.into_boxed_slice(),
            incomplete,
        }
    }

    /// Exact name as the OS reports it.
    pub fn name(&self) -> &OsStr {
        &self.name
    }

    /// Lossy text for display only; use [`Node::name`] for identity.
    pub fn display_name(&self) -> Cow<'_, str> {
        self.name.to_string_lossy()
    }

    pub fn kind(&self) -> NodeKind {
        self.kind
    }

    pub fn is_directory(&self) -> bool {
        self.kind == NodeKind::Directory
    }

    /// The size in the result's metric (see [`ScanResult::metric`]). For a
    /// directory, the sum of its children.
    pub fn size(&self) -> u64 {
        self.size_in(self.metric)
    }

    /// The size in an explicit metric, whatever the result presents.
    pub fn size_in(&self, metric: SizeMetric) -> u64 {
        match metric {
            SizeMetric::DiskUsage => self.allocated,
            SizeMetric::LogicalSize => self.logical,
        }
    }

    /// Largest first; see [`Node::ordered`] for the tie-break.
    pub fn children(&self) -> &[Node] {
        &self.children
    }

    /// True when this directory, or any descendant, could not be fully read.
    pub fn is_incomplete(&self) -> bool {
        self.incomplete
    }

    /// Largest first. Equal sizes: case-insensitive name, then exact name.
    ///
    /// Sibling names are unique, so this is a total order and the result does
    /// not depend on enumeration order. Case folding uses Unicode lowercase
    /// of the lossy UTF-8 form; the exact-name step compares raw OS bytes, so
    /// non-UTF-8 names stay distinct and ordered. Siblings share one metric.
    pub fn ordered(a: &Node, b: &Node) -> Ordering {
        Self::ordered_in(a, b, a.metric)
    }

    pub fn ordered_in(a: &Node, b: &Node, metric: SizeMetric) -> Ordering {
        b.size_in(metric)
            .cmp(&a.size_in(metric))
            .then_with(|| name_order(&a.name, &b.name))
    }

    /// A copy of the subtree presenting `metric`, children re-sorted by it.
    /// Iterative, like traversal and `Drop`, so depth cannot overflow the stack.
    fn with_metric(&self, metric: SizeMetric) -> Node {
        struct Pending<'a> {
            source: &'a Node,
            next: usize,
            built: Vec<Node>,
        }
        let mut stack = vec![Pending {
            source: self,
            next: 0,
            built: Vec::with_capacity(self.children.len()),
        }];
        loop {
            let top = stack.last_mut().expect("stack holds the root until done");
            if let Some(child) = top.source.children.get(top.next) {
                top.next += 1;
                if child.is_directory() {
                    stack.push(Pending {
                        source: child,
                        next: 0,
                        built: Vec::with_capacity(child.children.len()),
                    });
                } else {
                    top.built.push(Node::file(
                        child.name.clone(),
                        child.logical,
                        child.allocated,
                        metric,
                    ));
                }
                continue;
            }
            let done = stack.pop().expect("just observed");
            let node = Node::directory(
                done.source.name.clone(),
                done.source.logical,
                done.source.allocated,
                metric,
                done.built,
                done.source.incomplete,
            );
            match stack.last_mut() {
                Some(parent) => parent.built.push(node),
                None => return node,
            }
        }
    }
}

fn name_order(a: &OsStr, b: &OsStr) -> Ordering {
    let (la, lb) = (a.to_string_lossy(), b.to_string_lossy());
    let folded = if la.is_ascii() && lb.is_ascii() {
        la.bytes()
            .map(|c| c.to_ascii_lowercase())
            .cmp(lb.bytes().map(|c| c.to_ascii_lowercase()))
    } else {
        la.to_lowercase().cmp(&lb.to_lowercase())
    };
    folded.then_with(|| a.cmp(b))
}

/// Why an entry did not contribute to the totals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkipReason {
    /// Symlinks are never followed. Policy skip.
    Symlink,
    /// A directory on a different filesystem than the root. Policy skip.
    OtherFilesystem,
    /// Sockets, devices, FIFOs. Policy skip.
    SpecialFile,
    /// Could not be read. Makes totals incomplete.
    Unreadable(ReadFailure),
}

impl SkipReason {
    pub fn is_policy(&self) -> bool {
        !matches!(self, SkipReason::Unreadable(_))
    }
}

/// One saved sample of a skipped entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkippedEntry {
    pub path: PathBuf,
    pub reason: SkipReason,
}

/// Most skipped-entry samples kept per scan. Counts are never truncated.
pub const MAX_SKIP_SAMPLES: usize = 1024;

/// Structured skip/failure summary. Counts are exact; samples are bounded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SkipSummary {
    pub symlinks: u64,
    pub other_filesystems: u64,
    pub special_files: u64,
    pub unreadable: u64,
    /// First `MAX_SKIP_SAMPLES` skipped entries in traversal order.
    pub samples: Vec<SkippedEntry>,
}

impl SkipSummary {
    pub fn policy_skips(&self) -> u64 {
        self.symlinks + self.other_filesystems + self.special_files
    }

    pub fn samples_truncated(&self) -> bool {
        self.symlinks + self.other_filesystems + self.special_files + self.unreadable
            > self.samples.len() as u64
    }

    pub(crate) fn record(&mut self, path: impl FnOnce() -> PathBuf, reason: SkipReason) {
        match &reason {
            SkipReason::Symlink => self.symlinks += 1,
            SkipReason::OtherFilesystem => self.other_filesystems += 1,
            SkipReason::SpecialFile => self.special_files += 1,
            SkipReason::Unreadable(_) => self.unreadable += 1,
        }
        if self.samples.len() < MAX_SKIP_SAMPLES {
            self.samples.push(SkippedEntry {
                path: path(),
                reason,
            });
        }
    }
}

/// A finished scan. Immutable once returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanResult {
    pub(crate) root_path: PathBuf,
    pub(crate) root: Node,
    pub(crate) skipped: SkipSummary,
    pub(crate) file_count: u64,
    pub(crate) directory_count: u64,
    pub(crate) metric: SizeMetric,
}

impl ScanResult {
    pub fn root_path(&self) -> &std::path::Path {
        &self.root_path
    }

    pub fn root(&self) -> &Node {
        &self.root
    }

    /// The metric every `Node::size` in this result presents.
    pub fn metric(&self) -> SizeMetric {
        self.metric
    }

    /// Logical bytes of the whole scan; hard links counted every time.
    pub fn logical_bytes(&self) -> u64 {
        self.root.size_in(SizeMetric::LogicalSize)
    }

    /// Allocated bytes of the whole scan; each hard-linked file counted once.
    pub fn allocated_bytes(&self) -> u64 {
        self.root.size_in(SizeMetric::DiskUsage)
    }

    /// The same measurements presenting another metric: sizes, sort order and
    /// totals follow it. Nothing is rescanned, but index paths change with the
    /// sort order, so callers must not reuse paths from the old result.
    pub fn with_metric(&self, metric: SizeMetric) -> ScanResult {
        ScanResult {
            root_path: self.root_path.clone(),
            root: self.root.with_metric(metric),
            skipped: self.skipped.clone(),
            file_count: self.file_count,
            directory_count: self.directory_count,
            metric,
        }
    }

    pub fn skipped(&self) -> &SkipSummary {
        &self.skipped
    }

    /// Regular-file entries counted, including repeated hard links (in both
    /// metrics: this counts directory entries, not distinct files).
    pub fn file_count(&self) -> u64 {
        self.file_count
    }

    /// Directories counted, including the root.
    pub fn directory_count(&self) -> u64 {
        self.directory_count
    }

    /// False when any entry could not be read; totals are then lower bounds.
    pub fn is_complete(&self) -> bool {
        self.skipped.unreadable == 0
    }
}

/// Reasons a scan produces no result at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScanError {
    /// The selected root could not be examined.
    RootUnreadable(ReadFailure),
    RootNotDirectory,
    /// A byte total exceeded `u64::MAX`.
    SizeOverflow,
    /// The scan was cancelled; no partial result exists.
    Cancelled,
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ScanError::RootUnreadable(failure) => write!(f, "cannot read root: {failure}"),
            ScanError::RootNotDirectory => f.write_str("root is not a directory"),
            ScanError::SizeOverflow => f.write_str("byte total overflowed 64 bits"),
            ScanError::Cancelled => f.write_str("scan cancelled"),
        }
    }
}

impl std::error::Error for ScanError {}
