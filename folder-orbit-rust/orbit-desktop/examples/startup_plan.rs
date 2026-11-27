//! Prints the startup volume's scan plan from the real mount table.
//! Read-only metadata; scans nothing.
use orbit_desktop::{macos::MacVolumes, volume::VolumeProvider};

fn main() {
    for v in MacVolumes.list() {
        println!(
            "{} | {:?} | root={:?} | label={} | block={:?}",
            v.name,
            v.kind,
            v.scan_root(),
            v.scan_label(),
            v.scan_block_reason()
        );
    }
}
