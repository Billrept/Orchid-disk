//! Batched directory metadata via Darwin's public getattrlistbulk API.

use std::{
    ffi::{OsStr, OsString},
    fs::OpenOptions,
    io,
    os::{
        fd::{AsRawFd, RawFd},
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::Path,
};

use crate::{CancelToken, EntryKind, FileId, RawEntry, ReadFailure};

// SDK <sys/attr.h>, <sys/stat.h>, and <sys/vnode.h> constants not in libc.
const ATTR_ERROR: u32 = 0x2000_0000;
const SF_FIRMLINK: u32 = 0x0080_0000;
const VREG: u32 = 1;
const VDIR: u32 = 2;
const VLNK: u32 = 5;
const COMMON: u32 = libc::ATTR_CMN_NAME
    | libc::ATTR_CMN_DEVID
    | libc::ATTR_CMN_OBJTYPE
    | libc::ATTR_CMN_FLAGS
    | libc::ATTR_CMN_FILEID
    | ATTR_ERROR
    | libc::ATTR_CMN_RETURNED_ATTRS;
const DIR: u32 = libc::ATTR_DIR_MOUNTSTATUS;
// Packed in ascending bit order: link count (u32), allocated bytes (off_t),
// data length (off_t). ATTR_FILE_ALLOCSIZE is the whole file's allocation and
// equals `st_blocks × 512` (checked against fstatat over real trees);
// ATTR_FILE_DATAALLOCSIZE would omit resource-fork blocks.
const FILE: u32 =
    libc::ATTR_FILE_LINKCOUNT | libc::ATTR_FILE_ALLOCSIZE | libc::ATTR_FILE_DATALENGTH;

/// `None` means restart this directory with the portable reader. Never mix
/// results or enumeration offsets between the two readers.
pub(crate) fn entries(
    path: &Path,
    expected: Option<FileId>,
    cancel: &CancelToken,
) -> Result<Option<Vec<RawEntry>>, ReadFailure> {
    if cancel.is_cancelled() {
        return Err(ReadFailure::cancelled());
    }
    let options = libc::O_DIRECTORY
        | if expected.is_some() {
            libc::O_NOFOLLOW
        } else {
            0
        };
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(options)
        .open(path)
        .map_err(|e| match (expected, e.raw_os_error()) {
            (Some(_), Some(libc::ELOOP | libc::ENOTDIR)) => ReadFailure::changed(),
            _ => e.into(),
        })?;
    if let Some(id) = expected {
        let metadata = dir.metadata()?;
        if metadata.dev() != id.device || metadata.ino() != id.inode {
            return Err(ReadFailure::changed());
        }
    }
    // SAFETY: attrlist contains only integer fields and zero is valid for all.
    let mut attrs: libc::attrlist = unsafe { std::mem::zeroed() };
    attrs.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    attrs.commonattr = COMMON;
    attrs.dirattr = DIR;
    attrs.fileattr = FILE;
    // A fixed, 8-byte-aligned buffer is reused across batches in this listing.
    let mut buffer = [0u64; 8192];
    let mut out = Vec::new();
    loop {
        if cancel.is_cancelled() {
            return Err(ReadFailure::cancelled());
        }
        // SAFETY: dir is open and owned; attrs and buffer are valid writable storage.
        let count = unsafe {
            libc::getattrlistbulk(
                dir.as_raw_fd(),
                (&mut attrs as *mut libc::attrlist).cast(),
                buffer.as_mut_ptr().cast(),
                size_of_val(&buffer),
                0,
            )
        };
        match count {
            0 => return Ok(Some(out)),
            -1 => match io::Error::last_os_error().raw_os_error() {
                Some(libc::EINTR) => continue,
                _ => return Ok(None),
            },
            _ => {}
        }
        // SAFETY: u64 storage is initialized, and this byte slice borrows it
        // only for parsing before the next mutable syscall.
        let mut bytes = unsafe {
            std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), size_of_val(&buffer))
        };
        for i in 0..count {
            if i % crate::LISTING_POLL_INTERVAL as i32 == 0 && cancel.is_cancelled() {
                return Err(ReadFailure::cancelled());
            }
            let Some(length) = bytes
                .get(..4)
                .map(u32_at)
                .map(|n| n as usize)
                .filter(|&n| n >= 24 && n % 8 == 0)
            else {
                return Ok(None);
            };
            let Some((record, rest)) = bytes.split_at_checked(length) else {
                return Ok(None);
            };
            let Some(entry) = parse(record, dir.as_raw_fd()) else {
                return Ok(None);
            };
            out.push(entry);
            bytes = rest;
        }
    }
}

fn u32_at(bytes: &[u8]) -> u32 {
    u32::from_ne_bytes(bytes.try_into().expect("four bytes"))
}

fn parse(record: &[u8], dir: RawFd) -> Option<RawEntry> {
    // Prefix: length, then the five returned-attribute bitmaps. Remaining
    // attributes are packed in mask order, except for ERROR before NAME.
    let [common, volume, dirs, files, forks] =
        std::array::from_fn(|i| u32_at(&record[4 + i * 4..8 + i * 4]));
    if common & !COMMON != 0 || volume != 0 || dirs & !DIR != 0 || files & !FILE != 0 || forks != 0
    {
        return None;
    }
    let mut fields = record.get(24..)?;
    let mut take_u32 = || Some(u32_at(fields.split_off(..4)?));
    let errno = if common & ATTR_ERROR != 0 {
        take_u32()?
    } else {
        0
    };
    if common & libc::ATTR_CMN_NAME == 0 {
        return None;
    }
    let name_field = if common & ATTR_ERROR != 0 { 28 } else { 24 };
    let offset = take_u32()? as i32;
    let length = take_u32()? as usize;
    let start = usize::try_from(name_field + i64::from(offset)).ok()?;
    if start < name_field as usize + 8 {
        return None;
    }
    let name = record.get(start..start.checked_add(length)?)?;
    let name = std::ffi::CStr::from_bytes_with_nul(name).ok()?;
    let raw = name.to_bytes();
    if raw.is_empty() || raw == b"." || raw == b".." || raw.contains(&b'/') {
        return None;
    }
    let entry = |kind, size, id| RawEntry::new(OsString::from_vec(raw.to_vec()), kind, size, id);
    if errno != 0 {
        return Some(entry(
            EntryKind::Unreadable(io::Error::from_raw_os_error(errno as i32).into()),
            0,
            FileId::default(),
        ));
    }
    let device = if common & libc::ATTR_CMN_DEVID != 0 {
        Some(take_u32()? as i32 as u64)
    } else {
        None
    };
    let kind = if common & libc::ATTR_CMN_OBJTYPE != 0 {
        Some(take_u32()?)
    } else {
        None
    };
    let flags = if common & libc::ATTR_CMN_FLAGS != 0 {
        Some(take_u32()?)
    } else {
        None
    };
    let inode = if common & libc::ATTR_CMN_FILEID != 0 {
        Some(u64::from_ne_bytes(fields.split_off(..8)?.try_into().ok()?))
    } else {
        None
    };
    let mount = if dirs & DIR != 0 {
        Some(u32_at(fields.split_off(..4)?))
    } else {
        None
    };
    let links = if files & libc::ATTR_FILE_LINKCOUNT != 0 {
        Some(u32_at(fields.split_off(..4)?))
    } else {
        None
    };
    // Outer `None`: the record is truncated. Inner `None`: attribute absent
    // (directories and symlinks carry no file attributes) or negative.
    let mut take_bytes = |wanted: u32| -> Option<Option<u64>> {
        if files & wanted == 0 {
            return Some(None);
        }
        let raw = i64::from_ne_bytes(fields.split_off(..8)?.try_into().ok()?);
        Some(u64::try_from(raw).ok())
    };
    let allocated = take_bytes(libc::ATTR_FILE_ALLOCSIZE)?;
    let size = take_bytes(libc::ATTR_FILE_DATALENGTH)?;
    if record.len() - fields.len() > start {
        return None;
    }
    match (kind, device, inode, flags, mount, size, allocated, links) {
        (Some(VREG), Some(device), Some(inode), _, _, Some(size), Some(allocated), Some(links)) => {
            Some(
                entry(EntryKind::File, size, FileId { device, inode })
                    .with_allocation(allocated, links),
            )
        }
        (Some(VDIR), Some(device), Some(inode), Some(flags), Some(mount), ..)
            if flags & SF_FIRMLINK == 0 && mount & libc::DIR_MNTSTATUS_MNTPOINT == 0 =>
        {
            Some(entry(EntryKind::Directory, 0, FileId { device, inode }))
        }
        (Some(VLNK), Some(device), Some(inode), ..) => {
            Some(entry(EntryKind::Symlink, 0, FileId { device, inode }))
        }
        // Resolve mount points, firmlinks, and missing metadata with no-follow stat.
        _ => Some(stat_entry(dir, name)),
    }
}

fn stat_entry(dir: RawFd, name: &std::ffi::CStr) -> RawEntry {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: the directory descriptor is open; name is NUL-terminated and
    // stat points to writable storage of the expected size.
    let status = unsafe {
        libc::fstatat(
            dir,
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    let name = OsStr::from_bytes(name.to_bytes());
    if status != 0 {
        return RawEntry::new(
            name,
            EntryKind::Unreadable(io::Error::last_os_error().into()),
            0,
            FileId::default(),
        );
    }
    // SAFETY: fstatat succeeded and filled the struct.
    let stat = unsafe { stat.assume_init() };
    let (kind, size) = match stat.st_mode & libc::S_IFMT {
        libc::S_IFREG => (EntryKind::File, stat.st_size.max(0) as u64),
        libc::S_IFDIR => (EntryKind::Directory, 0),
        libc::S_IFLNK => (EntryKind::Symlink, 0),
        _ => (EntryKind::Other, 0),
    };
    let is_file = kind == EntryKind::File;
    let entry = RawEntry::new(
        name,
        kind,
        size,
        FileId {
            device: stat.st_dev as u64,
            inode: stat.st_ino,
        },
    );
    if is_file {
        entry.with_allocation(
            (stat.st_blocks.max(0) as u64).saturating_mul(512),
            u32::from(stat.st_nlink),
        )
    } else {
        entry
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn batch_matches_portable_metadata() {
        let root = std::env::temp_dir().join(format!("orbit-bulk-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let file = fs::File::create(root.join("sparse file.txt")).unwrap();
        file.set_len(1_000_000).unwrap();
        fs::hard_link(root.join("sparse file.txt"), root.join("hard link")).unwrap();
        fs::write(root.join("small.txt"), b"x").unwrap();
        fs::write(root.join("block.bin"), vec![7u8; 100_000]).unwrap();
        fs::create_dir(root.join("Étage")).unwrap();
        symlink("Étage", root.join("link")).unwrap();

        let cancel = CancelToken::default();
        let result = entries(&root, None, &cancel).unwrap();
        let mut expected = crate::reader::portable_entries(&root, None, &cancel).unwrap();
        fs::remove_dir_all(&root).unwrap();
        let mut actual = result.expect("the batch reader should not fall back on this tree");
        actual.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        expected.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(actual, expected);
    }
}
