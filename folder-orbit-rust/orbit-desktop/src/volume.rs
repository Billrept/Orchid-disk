//! Volume descriptions and the seam that supplies them.
//!
//! Nothing here touches the OS: a platform adapter (see `macos`) implements
//! [`VolumeProvider`], and tests use fakes.

use std::{
    cmp::Ordering,
    path::{Path, PathBuf},
};

/// Identity of one mounted volume instance: the device it came from and
/// where it is mounted. A volume that is ejected and attached again gets a
/// new device node, so it is a different volume.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VolumeId {
    pub device: String,
    pub mount_point: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumeKind {
    /// The volume macOS booted from, mounted at `/`.
    Startup,
    Internal,
    /// Removable or external physical media.
    External,
    DiskImage,
    Other,
}

impl VolumeKind {
    pub fn label(self) -> &'static str {
        match self {
            VolumeKind::Startup => "Startup disk",
            VolumeKind::Internal => "Internal",
            VolumeKind::External => "External",
            VolumeKind::DiskImage => "Disk image",
            VolumeKind::Other => "Local volume",
        }
    }
}

/// Where the Scan button for a volume actually walks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScanPlan {
    /// The volume's own mount point.
    Mount,
    /// The startup volume: only its verified writable APFS Data volume, never
    /// the sealed System root. The path is the Data mount point.
    DataVolume(PathBuf),
    /// No safe target. The text is a short, user-facing reason.
    Blocked(String),
}

/// A mounted local volume as the OS describes it. Capacity and free space
/// come from the OS and are independent of any scan result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    pub id: VolumeId,
    pub name: String,
    pub kind: VolumeKind,
    pub filesystem: String,
    pub capacity_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
    pub read_only: bool,
    pub scan_plan: ScanPlan,
}

impl Volume {
    pub fn mount_point(&self) -> &Path {
        &self.id.mount_point
    }

    /// Why Scan is unavailable for this volume, if it is.
    pub fn scan_block_reason(&self) -> Option<&str> {
        match &self.scan_plan {
            ScanPlan::Blocked(reason) => Some(reason),
            _ => None,
        }
    }

    /// The folder Scan walks, or `None` when Scan is blocked. For the startup
    /// volume this is the verified Data mount, never `/` or the home folder.
    pub fn scan_root(&self) -> Option<&Path> {
        match &self.scan_plan {
            ScanPlan::Mount => Some(self.mount_point()),
            ScanPlan::DataVolume(path) => Some(path),
            ScanPlan::Blocked(_) => None,
        }
    }

    /// Name shown for a Scan of this volume, e.g. `Macintosh HD — Data`.
    pub fn scan_label(&self) -> String {
        match self.scan_plan {
            ScanPlan::DataVolume(_) => format!("{} — Data", self.name),
            _ => self.name.clone(),
        }
    }

    /// Path components of `path` below this volume, as the user would see
    /// them in Finder, or `None` when `path` is not on this volume. For a
    /// verified startup volume the backing Data mount prefix is hidden.
    pub fn relative_components(&self, path: &Path) -> Option<Vec<String>> {
        let base = match &self.scan_plan {
            ScanPlan::DataVolume(data) if path.starts_with(data) => data.as_path(),
            _ if path.starts_with(self.mount_point()) => self.mount_point(),
            _ => return None,
        };
        let rest = path.strip_prefix(base).ok()?;
        Some(
            rest.components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect(),
        )
    }
}

/// Mount facts the startup-volume check needs. A platform adapter fills this
/// from public OS calls; tests supply fixtures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountFacts {
    pub mount_point: PathBuf,
    pub filesystem: String,
    pub local: bool,
    pub read_only: bool,
    pub removable: bool,
    /// The APFS container (physical store) this volume lives in, e.g. `disk3`.
    pub container: Option<String>,
}

/// Everything known about the startup volume group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartupFacts {
    /// The mount at `/`.
    pub startup: MountFacts,
    /// The mount at [`DATA_VOLUME_MOUNT`], if one exists.
    pub data: Option<MountFacts>,
    /// A firmlink probe (for example `/Users` and `<data>/Users` are the same
    /// directory) passed.
    pub firmlinks_match: bool,
}

/// Where macOS mounts the writable Data half of the startup volume group.
pub const DATA_VOLUME_MOUNT: &str = "/System/Volumes/Data";

/// Decides what Scan does for the startup volume. It only ever returns the
/// verified Data mount, or a reason it is blocked. It never falls back to
/// `/` or a home folder.
pub fn plan_startup_scan(facts: &StartupFacts) -> ScanPlan {
    fn blocked(why: &str) -> ScanPlan {
        ScanPlan::Blocked(format!(
            "Scanning the startup disk is not available: {why}. Use Choose Folder…"
        ))
    }
    let Some(data) = &facts.data else {
        return blocked("its Data volume was not found");
    };
    if data.mount_point != Path::new(DATA_VOLUME_MOUNT) {
        return blocked("its Data volume is not at the expected location");
    }
    if facts.startup.filesystem != "apfs" || data.filesystem != "apfs" {
        return blocked("it is not an APFS volume group");
    }
    if !data.local || data.read_only || data.removable {
        return blocked("its Data volume is not a writable local volume");
    }
    match (&facts.startup.container, &data.container) {
        (Some(a), Some(b)) if a == b => {}
        _ => return blocked("its Data volume could not be matched to the startup volume"),
    }
    if !facts.firmlinks_match {
        return blocked("its Data volume is not linked to the startup volume");
    }
    ScanPlan::DataVolume(data.mount_point.clone())
}

/// Supplies the current list of mounted local volumes.
pub trait VolumeProvider {
    fn list(&mut self) -> Vec<Volume>;
}

/// Startup disk first, then by name (case-insensitive), then mount point.
pub fn display_order(a: &Volume, b: &Volume) -> Ordering {
    let rank = |v: &Volume| u8::from(v.kind != VolumeKind::Startup);
    rank(a)
        .cmp(&rank(b))
        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        .then_with(|| a.id.mount_point.cmp(&b.id.mount_point))
}

/// Decimal (SI) size text, as Finder shows.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["bytes", "kB", "MB", "GB", "TB", "PB"];
    if bytes < 1000 {
        return format!("{bytes} bytes");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> StartupFacts {
        StartupFacts {
            startup: MountFacts {
                mount_point: PathBuf::from("/"),
                filesystem: "apfs".into(),
                local: true,
                read_only: true,
                removable: false,
                container: Some("disk3".into()),
            },
            data: Some(MountFacts {
                mount_point: PathBuf::from(DATA_VOLUME_MOUNT),
                filesystem: "apfs".into(),
                local: true,
                read_only: false,
                removable: false,
                container: Some("disk3".into()),
            }),
            firmlinks_match: true,
        }
    }

    fn blocked(facts: &StartupFacts) -> String {
        match plan_startup_scan(facts) {
            ScanPlan::Blocked(reason) => reason,
            other => panic!("expected blocked, got {other:?}"),
        }
    }

    #[test]
    fn verified_startup_group_scans_only_the_data_volume() {
        assert_eq!(
            plan_startup_scan(&facts()),
            ScanPlan::DataVolume(PathBuf::from(DATA_VOLUME_MOUNT))
        );
    }

    #[test]
    fn every_failed_check_blocks_with_a_short_reason_and_no_fallback() {
        let mut f = facts();
        f.data = None;
        assert!(blocked(&f).contains("startup disk is not available"));

        let mut f = facts();
        f.data.as_mut().unwrap().mount_point = PathBuf::from("/Volumes/Data");
        blocked(&f);

        let mut f = facts();
        f.data.as_mut().unwrap().filesystem = "hfs".into();
        blocked(&f);

        let mut f = facts();
        f.startup.filesystem = "hfs".into();
        blocked(&f);

        for tweak in [
            |m: &mut MountFacts| m.read_only = true,
            |m: &mut MountFacts| m.removable = true,
            |m: &mut MountFacts| m.local = false,
        ] {
            let mut f = facts();
            tweak(f.data.as_mut().unwrap());
            blocked(&f);
        }

        // A Data volume in a different container is not this startup disk's.
        let mut f = facts();
        f.data.as_mut().unwrap().container = Some("disk9".into());
        blocked(&f);
        let mut f = facts();
        f.data.as_mut().unwrap().container = None;
        blocked(&f);

        let mut f = facts();
        f.firmlinks_match = false;
        blocked(&f);
    }

    fn vol(plan: ScanPlan) -> Volume {
        Volume {
            id: VolumeId {
                device: "/dev/disk3s1s1".into(),
                mount_point: PathBuf::from("/"),
            },
            name: "Macintosh HD".into(),
            kind: VolumeKind::Startup,
            filesystem: "apfs".into(),
            capacity_bytes: None,
            available_bytes: None,
            read_only: true,
            scan_plan: plan,
        }
    }

    #[test]
    fn scan_root_and_label_follow_the_plan() {
        let v = vol(ScanPlan::DataVolume(PathBuf::from(DATA_VOLUME_MOUNT)));
        assert_eq!(v.scan_root(), Some(Path::new(DATA_VOLUME_MOUNT)));
        assert_eq!(v.scan_label(), "Macintosh HD — Data");
        assert!(v.scan_block_reason().is_none());

        let v = vol(ScanPlan::Blocked("no".into()));
        assert_eq!(v.scan_root(), None);
        assert_eq!(v.scan_block_reason(), Some("no"));
        assert_eq!(v.scan_label(), "Macintosh HD");
    }

    #[test]
    fn relative_components_hide_the_backing_data_prefix() {
        let v = vol(ScanPlan::DataVolume(PathBuf::from(DATA_VOLUME_MOUNT)));
        let parts = |p: &str| v.relative_components(Path::new(p));
        assert_eq!(
            parts("/Users/me/Downloads").unwrap(),
            ["Users", "me", "Downloads"]
        );
        assert_eq!(
            parts("/System/Volumes/Data/Users/me").unwrap(),
            ["Users", "me"]
        );
        assert_eq!(parts("/System/Volumes/Data").unwrap(), Vec::<String>::new());

        let other = Volume {
            id: VolumeId {
                device: "/dev/disk5s1".into(),
                mount_point: PathBuf::from("/Volumes/Ext"),
            },
            scan_plan: ScanPlan::Mount,
            kind: VolumeKind::External,
            ..vol(ScanPlan::Mount)
        };
        assert_eq!(other.relative_components(Path::new("/Users/me")), None);
        assert_eq!(
            other
                .relative_components(Path::new("/Volumes/Ext/a/b"))
                .unwrap(),
            ["a", "b"]
        );
    }

    #[test]
    fn sizes_use_decimal_units() {
        assert_eq!(format_bytes(0), "0 bytes");
        assert_eq!(format_bytes(999), "999 bytes");
        assert_eq!(format_bytes(1_000), "1.0 kB");
        assert_eq!(format_bytes(67_126_080), "67.1 MB");
        assert_eq!(format_bytes(u64::MAX), "18446.7 PB");
    }
}
