//! macOS volume adapter: `getfsstat` for the mount table, DiskArbitration for
//! the volume name and device class. Read-only; no private APIs, no shelling
//! out. This is the only module in the crate with `unsafe`.

use std::{
    ffi::{OsStr, c_char, c_int, c_void},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr,
};

use core_foundation::{
    base::{CFType, TCFType},
    boolean::CFBoolean,
    dictionary::CFDictionary,
    string::CFString,
};

use crate::volume::{
    DATA_VOLUME_MOUNT, MountFacts, ScanPlan, StartupFacts, Volume, VolumeId, VolumeKind,
    VolumeProvider, plan_startup_scan,
};

type DaSessionRef = *const c_void;
type DaDiskRef = *const c_void;

#[link(name = "DiskArbitration", kind = "framework")]
unsafe extern "C" {
    fn DASessionCreate(allocator: *const c_void) -> DaSessionRef;
    fn DADiskCreateFromBSDName(
        allocator: *const c_void,
        session: DaSessionRef,
        name: *const c_char,
    ) -> DaDiskRef;
    fn DADiskCopyDescription(disk: DaDiskRef) -> *const c_void;
}

/// What DiskArbitration says about one device.
#[derive(Default)]
struct DiskInfo {
    name: Option<String>,
    model: Option<String>,
    internal: Option<bool>,
    ejectable: bool,
    removable: bool,
}

pub struct MacVolumes;

impl VolumeProvider for MacVolumes {
    fn list(&mut self) -> Vec<Volume> {
        let session = unsafe { DASessionCreate(ptr::null()) };
        // Owned: released when `_session` drops.
        let _session = (!session.is_null())
            .then(|| unsafe { CFType::wrap_under_create_rule(session as *const _) });
        let info_for = |device: &str| {
            if session.is_null() {
                DiskInfo::default()
            } else {
                disk_info(session, device)
            }
        };
        let all = mounts();
        // The hidden Data mount is not listed, but the startup check needs it.
        let startup_plan = startup_scan_plan(&all, &info_for);
        all.into_iter()
            .filter(|m| m.local && !m.hidden)
            .map(|m| {
                let info = info_for(&m.device);
                let is_startup = m.mount_point == Path::new("/");
                let mut volume = m.into_volume(info);
                if is_startup {
                    volume.scan_plan = startup_plan.clone();
                }
                volume
            })
            .collect()
    }
}

/// Collects public mount and DiskArbitration facts about the startup volume
/// group and lets [`plan_startup_scan`] decide. Read-only: only `getfsstat`,
/// DiskArbitration and two `stat` calls.
fn startup_scan_plan(all: &[Mount], info_for: &dyn Fn(&str) -> DiskInfo) -> ScanPlan {
    let facts_of = |m: &Mount| {
        let info = info_for(&m.device);
        MountFacts {
            mount_point: m.mount_point.clone(),
            filesystem: m.filesystem.clone(),
            local: m.local,
            read_only: m.read_only,
            removable: info.removable || info.ejectable,
            container: apfs_container(&m.device),
        }
    };
    let Some(startup) = all.iter().find(|m| m.mount_point == Path::new("/")) else {
        return ScanPlan::Blocked(
            "Scanning the startup disk is not available: the startup volume was not found. \
             Use Choose Folder…"
                .to_owned(),
        );
    };
    let data = all
        .iter()
        .find(|m| m.mount_point == Path::new(DATA_VOLUME_MOUNT));
    plan_startup_scan(&StartupFacts {
        startup: facts_of(startup),
        data: data.map(facts_of),
        firmlinks_match: firmlinks_match(Path::new(DATA_VOLUME_MOUNT)),
    })
}

/// `/dev/disk3s5` and `/dev/disk3s1s1` both live in container `disk3`.
fn apfs_container(device: &str) -> Option<String> {
    let bsd = device.strip_prefix("/dev/")?;
    let digits = bsd.strip_prefix("disk")?;
    let end = digits.find(|c: char| !c.is_ascii_digit())?;
    (end > 0).then(|| format!("disk{}", &digits[..end]))
}

/// True when `/Users` and `<data>/Users` are the same directory (same device
/// and inode), which is what a firmlink from the System root to Data means.
fn firmlinks_match(data_mount: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let same = |name: &str| {
        let (Ok(a), Ok(b)) = (
            std::fs::metadata(Path::new("/").join(name)),
            std::fs::metadata(data_mount.join(name)),
        ) else {
            return false;
        };
        a.dev() == b.dev() && a.ino() == b.ino()
    };
    same("Users") && same("Applications")
}

struct Mount {
    device: String,
    mount_point: PathBuf,
    filesystem: String,
    local: bool,
    hidden: bool,
    read_only: bool,
    capacity: u64,
    available: u64,
}

impl Mount {
    fn into_volume(self, info: DiskInfo) -> Volume {
        let kind = if self.mount_point == Path::new("/") {
            VolumeKind::Startup
        } else if info.model.as_deref() == Some("Disk Image") {
            VolumeKind::DiskImage
        } else if info.internal == Some(true) && !info.removable {
            VolumeKind::Internal
        } else if info.removable || info.ejectable || info.internal == Some(false) {
            VolumeKind::External
        } else {
            VolumeKind::Other
        };
        let name = info.name.filter(|n| !n.is_empty()).unwrap_or_else(|| {
            self.mount_point
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Volume".to_owned())
        });
        Volume {
            id: VolumeId {
                device: self.device,
                mount_point: self.mount_point,
            },
            name,
            kind,
            filesystem: self.filesystem,
            capacity_bytes: Some(self.capacity),
            available_bytes: Some(self.available),
            read_only: self.read_only,
            scan_plan: ScanPlan::Mount,
        }
    }
}

fn mounts() -> Vec<Mount> {
    // SAFETY: a null buffer asks for the number of mounted filesystems only.
    let count = unsafe { libc::getfsstat(ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if count <= 0 {
        return Vec::new();
    }
    // Room for a few mounts that appear between the two calls.
    let capacity = count as usize + 8;
    // SAFETY: `statfs` is plain data; zeroed is a valid value.
    let mut buffer: Vec<libc::statfs> = vec![unsafe { std::mem::zeroed() }; capacity];
    let bytes = (capacity * std::mem::size_of::<libc::statfs>()) as c_int;
    // SAFETY: `buffer` is valid for `bytes` bytes and `bytes` matches it.
    let filled = unsafe { libc::getfsstat(buffer.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
    buffer.truncate(filled.max(0) as usize);
    buffer.iter().map(from_statfs).collect()
}

fn from_statfs(s: &libc::statfs) -> Mount {
    let block = u64::from(s.f_bsize);
    Mount {
        device: c_text(&s.f_mntfromname),
        mount_point: PathBuf::from(OsStr::from_bytes(c_bytes(&s.f_mntonname))),
        filesystem: c_text(&s.f_fstypename),
        local: s.f_flags & libc::MNT_LOCAL as u32 != 0,
        hidden: s.f_flags & libc::MNT_DONTBROWSE as u32 != 0,
        read_only: s.f_flags & libc::MNT_RDONLY as u32 != 0,
        capacity: s.f_blocks.saturating_mul(block),
        available: s.f_bavail.saturating_mul(block),
    }
}

fn c_bytes(field: &[c_char]) -> &[u8] {
    // SAFETY: the kernel NUL-terminates these fixed-size arrays; `c_char` and
    // `u8` have the same size and alignment.
    let bytes = unsafe { std::slice::from_raw_parts(field.as_ptr().cast::<u8>(), field.len()) };
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    &bytes[..end]
}

fn c_text(field: &[c_char]) -> String {
    String::from_utf8_lossy(c_bytes(field)).into_owned()
}

fn disk_info(session: DaSessionRef, device: &str) -> DiskInfo {
    let Some(bsd) = device.strip_prefix("/dev/") else {
        return DiskInfo::default();
    };
    let Ok(name) = std::ffi::CString::new(bsd) else {
        return DiskInfo::default();
    };
    // SAFETY: `session` is a live DASession and `name` is NUL-terminated.
    let disk = unsafe { DADiskCreateFromBSDName(ptr::null(), session, name.as_ptr()) };
    if disk.is_null() {
        return DiskInfo::default();
    }
    // SAFETY: `disk` came from a Create function, so we own one reference.
    let _disk = unsafe { CFType::wrap_under_create_rule(disk as *const _) };
    // SAFETY: `disk` is live; the result follows the Copy rule (owned).
    let raw = unsafe { DADiskCopyDescription(disk) };
    if raw.is_null() {
        return DiskInfo::default();
    }
    // SAFETY: `raw` is an owned CFDictionary.
    let dict: CFDictionary<CFString, CFType> =
        unsafe { CFDictionary::wrap_under_create_rule(raw as *const _) };

    let flag = |key: &str| -> Option<bool> {
        let value = dict.find(CFString::new(key))?;
        value.downcast::<CFBoolean>().map(bool::from)
    };
    let text = |key: &str| -> Option<String> {
        let value = dict.find(CFString::new(key))?;
        value.downcast::<CFString>().map(|s| s.to_string())
    };
    DiskInfo {
        name: text("DAVolumeName"),
        model: text("DADeviceModel"),
        internal: flag("DADeviceInternal"),
        ejectable: flag("DAMediaEjectable").unwrap_or(false),
        removable: flag("DAMediaRemovable").unwrap_or(false),
    }
}
