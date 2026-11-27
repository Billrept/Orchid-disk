//! Folder Orbit's portable scanning code.
//!
//! Every scan measures two sizes per regular file and a result presents one
//! of them ([`SizeMetric`]):
//! * **Logical Size** (`logical-compat`, the library default and what
//!   `orbit-cli` prints): file length per directory entry, so repeated hard
//!   links count each time. Matches the owned Swift scanner.
//! * **Disk Usage** (the OrchidDisk default): allocated bytes, `st_blocks × 512`,
//!   with each hard-linked file `(device, inode)` charged once per scan.
//!
//! Policy for both:
//! * directories are counted including the root; zero-byte files and empty
//!   folders are kept;
//! * symlinks are never followed and directories on another filesystem than
//!   the root are never entered (policy skips);
//! * special files are policy skips; unreadable entries are failures that
//!   mark every ancestor incomplete.
//!
//! File contents are never read.

#![deny(unsafe_code)]

mod control;
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod darwin;
mod model;
mod prefetch;
mod reader;
mod scanner;

pub use control::{
    CancelToken, ProgressThrottle, ScanContext, ScanControl, ScanCoordinator, ScanEvent, ScanId,
    ScanProgress,
};
pub use model::{
    EntryKind, FailureKind, FileId, MAX_SKIP_SAMPLES, Node, NodeKind, RawEntry, ReadFailure,
    ScanError, ScanResult, SizeMetric, SkipReason, SkipSummary, SkippedEntry,
};
pub use reader::{DirectoryReader, FileSystemReader, LISTING_POLL_INTERVAL, PortableReader};
pub use scanner::{scan, scan_path, scan_with};

/// Workspace version exposed to the command-line entry point.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
