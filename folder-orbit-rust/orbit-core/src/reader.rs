//! The directory-reader seam and the platform's default implementation.

use std::{ffi::OsString, fs, path::Path};

use crate::{
    control::CancelToken,
    model::{EntryKind, FileId, RawEntry, ReadFailure},
};

/// Entries listed between cancellation polls inside one directory.
pub const LISTING_POLL_INTERVAL: usize = 256;

/// Seam between the scanner and the filesystem, so tests can inject failures.
pub trait DirectoryReader {
    /// Real readers can opt in to speculative listings on other threads.
    fn concurrent_reader(&self) -> Option<&(dyn DirectoryReader + Sync)> {
        None
    }

    /// Metadata of the user-selected folder. May follow a symlink at the
    /// final component.
    fn root_info(&self, path: &Path) -> Result<RawEntry, ReadFailure>;

    /// Immediate children, described without following symlinks.
    ///
    /// `expect` is the identity the parent's listing reported for this
    /// directory. When present, an implementation must fail with
    /// `FailureKind::Changed` if the object at `path` is no longer that
    /// directory (replaced, renamed, or swapped for a symlink). It is `None`
    /// for the root, which the user chose and may be a symlink.
    ///
    /// `cancel` is cooperative: a reader should poll it at least every
    /// `LISTING_POLL_INTERVAL` entries and return `ReadFailure::cancelled()`
    /// when set, so a very wide directory does not delay cancellation. It
    /// cannot interrupt one blocking OS call.
    fn entries(
        &self,
        path: &Path,
        expect: Option<FileId>,
        cancel: &CancelToken,
    ) -> Result<Vec<RawEntry>, ReadFailure>;
}

/// Metadata-only reader. Uses batched directory metadata on macOS, with a
/// portable `std::fs` fallback.
///
/// Race limits: `std` offers no no-follow directory handle, so `read_dir`
/// resolves the path itself. This reader checks, with `lstat`, that the path
/// still names the expected directory object both before and after the
/// listing and reports `Changed` otherwise. That detects a swap that
/// persists across the listing; a swap that is undone inside the window
/// cannot be ruled out. It therefore does not claim to be immune to
/// symlink races. The Darwin fast path opens the directory with no-follow
/// on its final component and checks the opened descriptor's identity.
#[derive(Clone, Copy, Debug, Default)]
pub struct FileSystemReader;

impl FileSystemReader {
    pub fn new() -> Self {
        Self
    }
}

impl DirectoryReader for FileSystemReader {
    #[cfg(target_os = "macos")]
    fn concurrent_reader(&self) -> Option<&(dyn DirectoryReader + Sync)> {
        Some(self)
    }

    fn root_info(&self, path: &Path) -> Result<RawEntry, ReadFailure> {
        let metadata = fs::metadata(path)?;
        let name = path.file_name().map(OsString::from).unwrap_or_default();
        Ok(describe(name, &metadata))
    }

    fn entries(
        &self,
        path: &Path,
        expect: Option<FileId>,
        cancel: &CancelToken,
    ) -> Result<Vec<RawEntry>, ReadFailure> {
        #[cfg(target_os = "macos")]
        {
            if let Some(result) = crate::darwin::entries(path, expect, cancel)? {
                return Ok(result);
            }
            cancel.record_fallback();
        }
        portable_entries(path, expect, cancel)
    }
}

/// The `std::fs` fallback on its own, never using the macOS batched reader.
/// It exists so tests and tools can check that both readers agree.
#[derive(Clone, Copy, Debug, Default)]
pub struct PortableReader;

impl DirectoryReader for PortableReader {
    fn root_info(&self, path: &Path) -> Result<RawEntry, ReadFailure> {
        FileSystemReader.root_info(path)
    }

    fn entries(
        &self,
        path: &Path,
        expect: Option<FileId>,
        cancel: &CancelToken,
    ) -> Result<Vec<RawEntry>, ReadFailure> {
        portable_entries(path, expect, cancel)
    }
}

pub(crate) fn portable_entries(
    path: &Path,
    expect: Option<FileId>,
    cancel: &CancelToken,
) -> Result<Vec<RawEntry>, ReadFailure> {
    if let Some(id) = expect {
        verify_directory(path, id)?;
    }
    let mut out = Vec::new();
    for (index, item) in fs::read_dir(path)?.enumerate() {
        if index % LISTING_POLL_INTERVAL == 0 && cancel.is_cancelled() {
            return Err(ReadFailure::cancelled());
        }
        let item = item?;
        let name = item.file_name();
        // On Unix this is a no-follow stat relative to the open directory.
        out.push(match item.metadata() {
            Ok(metadata) => describe(name, &metadata),
            Err(error) => RawEntry::new(
                name,
                EntryKind::Unreadable(error.into()),
                0,
                FileId::default(),
            ),
        });
    }
    if let Some(id) = expect {
        verify_directory(path, id)?;
    }
    Ok(out)
}

fn verify_directory(path: &Path, expected: FileId) -> Result<(), ReadFailure> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_dir() && file_id(&metadata) == expected {
        Ok(())
    } else {
        Err(ReadFailure::changed())
    }
}

fn describe(name: OsString, metadata: &fs::Metadata) -> RawEntry {
    let file_type = metadata.file_type();
    let (kind, size) = if file_type.is_file() {
        (EntryKind::File, metadata.len())
    } else if file_type.is_dir() {
        (EntryKind::Directory, 0)
    } else if file_type.is_symlink() {
        (EntryKind::Symlink, 0)
    } else {
        (EntryKind::Other, 0)
    };
    let entry = RawEntry::new(name, kind, size, file_id(metadata));
    if entry.kind == EntryKind::File {
        let (allocated, links) = allocation(metadata);
        entry.with_allocation(allocated, links)
    } else {
        entry
    }
}

/// Allocated bytes (`st_blocks × 512`) and link count of a regular file.
#[cfg(unix)]
fn allocation(metadata: &fs::Metadata) -> (u64, u32) {
    use std::os::unix::fs::MetadataExt;
    let links = u32::try_from(metadata.nlink()).unwrap_or(u32::MAX);
    (metadata.blocks().saturating_mul(512), links)
}

// Placeholder until the Windows adapter supplies real allocation and links.
#[cfg(not(unix))]
fn allocation(metadata: &fs::Metadata) -> (u64, u32) {
    (metadata.len(), 1)
}

#[cfg(unix)]
fn file_id(metadata: &fs::Metadata) -> FileId {
    use std::os::unix::fs::MetadataExt;
    FileId {
        device: metadata.dev(),
        inode: metadata.ino(),
    }
}

// Placeholder until the Windows adapter supplies volume serial and file index.
#[cfg(not(unix))]
fn file_id(_metadata: &fs::Metadata) -> FileId {
    FileId::default()
}
