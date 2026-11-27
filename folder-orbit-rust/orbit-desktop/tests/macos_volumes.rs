//! The macOS adapter against the real mount table. Read-only; scans nothing.

#![cfg(target_os = "macos")]

use orbit_desktop::{
    macos::MacVolumes,
    volume::{VolumeKind, VolumeProvider},
};

#[test]
fn lists_the_startup_volume_first_with_os_capacity() {
    let mut volumes = MacVolumes.list();
    volumes.sort_by(orbit_desktop::volume::display_order);
    let startup = volumes.first().expect("at least the startup volume");
    assert_eq!(startup.kind, VolumeKind::Startup);
    assert_eq!(startup.mount_point(), std::path::Path::new("/"));
    assert!(startup.capacity_bytes.unwrap() > 0);
    assert!(startup.available_bytes.unwrap() <= startup.capacity_bytes.unwrap());
    // Verified against the real mount table (metadata only, nothing is
    // scanned): either the writable Data volume, or blocked with a reason.
    // Never the merged root.
    match startup.scan_root() {
        Some(root) => {
            assert_eq!(root, std::path::Path::new("/System/Volumes/Data"));
            assert!(startup.scan_label().ends_with(" — Data"));
            assert!(startup.scan_block_reason().is_none());
        }
        None => assert!(
            startup
                .scan_block_reason()
                .unwrap()
                .contains("startup disk is not available")
        ),
    }
    assert!(
        volumes
            .iter()
            .filter(|v| v.kind == VolumeKind::Startup)
            .count()
            == 1
    );
}

#[test]
fn hides_system_support_volumes_and_non_local_mounts() {
    let volumes = MacVolumes.list();
    for v in &volumes {
        let mount = v.mount_point().to_string_lossy();
        assert!(
            !mount.starts_with("/System/Volumes/"),
            "hidden volume listed: {mount}"
        );
        assert!(!mount.starts_with("/dev"), "devfs listed");
        assert_ne!(v.filesystem, "autofs");
        assert_ne!(v.filesystem, "devfs");
    }
}

/// When the disposable fixture image is attached (see the README), it must
/// appear as a disk image with its volume name.
#[test]
fn attached_fixture_image_is_listed_as_a_disk_image() {
    let volumes = MacVolumes.list();
    if let Some(v) = volumes.iter().find(|v| v.name == "Folder Orbit Fixture") {
        assert_eq!(v.kind, VolumeKind::DiskImage);
        assert!(v.read_only);
        assert_eq!(v.filesystem, "apfs");
    }
}
