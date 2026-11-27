//! Scan Issues: what the scanner recorded about entries it did not count.
//!
//! The scanner keeps exact counts and a bounded list of sample paths
//! ([`orbit_core::MAX_SKIP_SAMPLES`]). This module only regroups that record
//! for display:
//!
//! * **Unreadable** entries could not be read. They make the result
//!   incomplete, because their contents are missing from the totals.
//! * **Intentional skips** (symlinks, other filesystems, special files) are
//!   policy. They do not make the result incomplete.
//!
//! No sizes are attached to any entry: skipped and unreadable paths have no
//! measured size, and none is invented. Files that scanned fine but are tiny
//! or empty are not issues and never appear here.

use std::path::PathBuf;

use orbit_core::{ScanResult, SkipReason};

/// Why one recorded entry is listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueKind {
    Unreadable,
    Symlink,
    OtherFilesystem,
    SpecialFile,
}

impl IssueKind {
    /// Short label for the reason, without a path.
    pub fn label(self) -> &'static str {
        match self {
            IssueKind::Unreadable => "Could not be read",
            IssueKind::Symlink => "Symbolic link (not followed)",
            IssueKind::OtherFilesystem => "Other filesystem (not entered)",
            IssueKind::SpecialFile => "Special file (not counted)",
        }
    }

    /// True for entries that make the result incomplete.
    pub fn makes_incomplete(self) -> bool {
        self == IssueKind::Unreadable
    }
}

/// One recorded path and the reason it was set aside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueEntry {
    pub path: PathBuf,
    pub kind: IssueKind,
    /// Extra detail from the failed read (for example "Permission denied").
    /// Empty for intentional skips. Never contains the path.
    pub detail: String,
}

/// Exact counts plus the retained entries, split into the two groups.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IssueReport {
    pub unreadable: u64,
    pub symlinks: u64,
    pub other_filesystems: u64,
    pub special_files: u64,
    /// Retained unreadable entries, in traversal order.
    pub unreadable_entries: Vec<IssueEntry>,
    /// Retained intentional skips, in traversal order.
    pub skipped_entries: Vec<IssueEntry>,
}

impl IssueReport {
    /// Intentional skips, exact.
    pub fn skipped(&self) -> u64 {
        self.symlinks + self.other_filesystems + self.special_files
    }

    /// Everything recorded, exact.
    pub fn total(&self) -> u64 {
        self.unreadable + self.skipped()
    }

    /// True when the list of unreadable paths is shorter than its count.
    pub fn unreadable_truncated(&self) -> bool {
        (self.unreadable_entries.len() as u64) < self.unreadable
    }

    /// True when the list of intentional skips is shorter than its count.
    pub fn skipped_truncated(&self) -> bool {
        (self.skipped_entries.len() as u64) < self.skipped()
    }

    /// True when any retained list is capped.
    pub fn truncated(&self) -> bool {
        self.unreadable_truncated() || self.skipped_truncated()
    }

    /// Unreadable entries make the totals incomplete; skips alone do not.
    pub fn is_incomplete(&self) -> bool {
        self.unreadable > 0
    }
}

/// Regroups a scan's recorded skips. Counts are exact; entries are the ones
/// the scanner retained.
pub fn issue_report(result: &ScanResult) -> IssueReport {
    let skipped = result.skipped();
    let mut report = IssueReport {
        unreadable: skipped.unreadable,
        symlinks: skipped.symlinks,
        other_filesystems: skipped.other_filesystems,
        special_files: skipped.special_files,
        ..IssueReport::default()
    };
    for sample in &skipped.samples {
        let (kind, detail) = match &sample.reason {
            SkipReason::Unreadable(failure) => (IssueKind::Unreadable, failure.message.clone()),
            SkipReason::Symlink => (IssueKind::Symlink, String::new()),
            SkipReason::OtherFilesystem => (IssueKind::OtherFilesystem, String::new()),
            SkipReason::SpecialFile => (IssueKind::SpecialFile, String::new()),
        };
        let entry = IssueEntry {
            path: sample.path.clone(),
            kind,
            detail,
        };
        if kind.makes_incomplete() {
            report.unreadable_entries.push(entry);
        } else {
            report.skipped_entries.push(entry);
        }
    }
    report
}
