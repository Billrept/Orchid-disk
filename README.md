# OrchidDisk

See what takes up space on your Mac. Scan a disk or folder, explore the results in an interactive sunburst, and reveal files in Finder. OrchidDisk runs locally and scans only when you ask it to.

## Download

The `v0.1.0` preview is built for **Apple Silicon Macs** running macOS 14 or later, and has been tested on macOS 27.3. The preview ZIP is ad-hoc signed and is not notarized. macOS may block it on first open. Intel Macs and Windows are not included.

## Explore your disk

1. Open OrchidDisk. In **Disks & Folders**, select **Scan** beside a volume or use **Choose Folder…**.
2. Follow the sunburst or ranked list into a folder. Pinch to zoom the chart, and use breadcrumbs to return to a parent folder.
3. Right-click a chart slice or list row to preview an item, reveal it in Finder, or open its folder in Terminal. **Scan Issues** shows unreadable and skipped items.

On the startup disk, OrchidDisk scans the verified APFS Data volume. **Disk Usage** shows allocated space by default; select **Logical Size** to see file lengths without rescanning. Neither measure estimates how much space deletion would recover. OrchidDisk does not move or delete files.

## For Developers

Explore how **IBM Bob** helped turn evidence from **Reverse Engineer Anything (REA)** into an independent Rust scanner and native macOS app. [Read the development guide →](Development.md)
