//! Scanner behavior through the directory-reader seam (deterministic fakes)
//! and against the real filesystem (temporary synthetic trees only).

use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
};

use orbit_core::{
    CancelToken, DirectoryReader, EntryKind, FailureKind, FileId, MAX_SKIP_SAMPLES, Node, RawEntry,
    ReadFailure, ScanControl, ScanError, SizeMetric, SkipReason, scan, scan_with,
};

const DEV: u64 = 1;

fn file(name: &str, size: u64) -> RawEntry {
    RawEntry::new(
        name,
        EntryKind::File,
        size,
        FileId {
            device: DEV,
            inode: 0,
        },
    )
}

fn dir(name: &str, inode: u64) -> RawEntry {
    RawEntry::new(name, EntryKind::Directory, 0, FileId { device: DEV, inode })
}

fn dir_on(name: &str, device: u64) -> RawEntry {
    RawEntry::new(name, EntryKind::Directory, 0, FileId { device, inode: 1 })
}

fn symlink(name: &str) -> RawEntry {
    RawEntry::new(
        name,
        EntryKind::Symlink,
        0,
        FileId {
            device: DEV,
            inode: 0,
        },
    )
}

/// In-memory filesystem. Listing a path may trigger a scripted side effect,
/// which lets a test swap an object between enumeration and descent.
#[derive(Default)]
struct FakeReader {
    root: FileId,
    listings: HashMap<PathBuf, Result<Vec<RawEntry>, ReadFailure>>,
    /// Identity the path currently has on "disk", checked against `expect`.
    actual_ids: RefCell<HashMap<PathBuf, FileId>>,
    /// When `key` is listed, `value` paths take the paired identity.
    swap_after_listing: HashMap<PathBuf, Vec<(PathBuf, FileId)>>,
    listed: RefCell<Vec<PathBuf>>,
}

impl FakeReader {
    fn new() -> Self {
        Self {
            root: FileId {
                device: DEV,
                inode: 100,
            },
            ..Self::default()
        }
    }

    fn with(mut self, path: &str, entries: Vec<RawEntry>) -> Self {
        for entry in &entries {
            if entry.kind == EntryKind::Directory {
                self.actual_ids
                    .borrow_mut()
                    .insert(Path::new(path).join(&entry.name), entry.id);
            }
        }
        self.listings.insert(PathBuf::from(path), Ok(entries));
        self
    }

    fn failing(mut self, path: &str, failure: ReadFailure) -> Self {
        self.listings.insert(PathBuf::from(path), Err(failure));
        self
    }
}

impl DirectoryReader for FakeReader {
    fn root_info(&self, _path: &Path) -> Result<RawEntry, ReadFailure> {
        Ok(RawEntry::new("root", EntryKind::Directory, 0, self.root))
    }

    fn entries(
        &self,
        path: &Path,
        expect: Option<FileId>,
        _cancel: &CancelToken,
    ) -> Result<Vec<RawEntry>, ReadFailure> {
        self.listed.borrow_mut().push(path.to_path_buf());
        if let Some(expected) = expect
            && self.actual_ids.borrow().get(path) != Some(&expected)
        {
            return Err(ReadFailure::changed());
        }
        if let Some(swaps) = self.swap_after_listing.get(path) {
            for (target, id) in swaps {
                self.actual_ids.borrow_mut().insert(target.clone(), *id);
            }
        }
        self.listings
            .get(path)
            .cloned()
            .unwrap_or_else(|| Ok(Vec::new()))
    }
}

fn names(node: &Node) -> Vec<String> {
    node.children()
        .iter()
        .map(|c| c.display_name().into_owned())
        .collect()
}

#[test]
fn totals_counts_and_sizes_roll_up() {
    let reader = FakeReader::new()
        .with(
            "/r",
            vec![file("a", 10), dir("sub", 1), dir("empty", 2), file("z", 0)],
        )
        .with("/r/sub", vec![file("b", 5), file("c", 7)]);
    let result = scan(Path::new("/r"), &reader).expect("scan");
    assert_eq!(result.root().size(), 22);
    assert_eq!(result.file_count(), 4);
    assert_eq!(result.directory_count(), 3); // root + sub + empty
    assert!(result.is_complete());
    assert_eq!(result.skipped().policy_skips(), 0);
    // Zero-byte file and empty folder stay in the tree.
    assert_eq!(names(result.root()), ["sub", "a", "empty", "z"]);
    assert_eq!(result.root().children()[0].size(), 12);
    assert!(result.root().children()[2].is_directory());
}

#[test]
fn ties_break_case_insensitively_then_exactly_regardless_of_input_order() {
    let forward = vec![
        file("b", 1),
        file("B", 1),
        file("a", 1),
        file("A", 1),
        file("c", 9),
    ];
    let mut backward = forward.clone();
    backward.reverse();
    let mut expected = None;
    for entries in [forward, backward] {
        let reader = FakeReader::new().with("/r", entries);
        let result = scan(Path::new("/r"), &reader).expect("scan");
        let got = names(result.root());
        assert_eq!(got, ["c", "A", "a", "B", "b"]);
        assert!(expected.as_ref().is_none_or(|e| *e == got));
        expected = Some(got);
    }
}

#[test]
fn repeated_hard_links_count_each_entry() {
    let linked = FileId {
        device: DEV,
        inode: 55,
    };
    let a = RawEntry::new("one", EntryKind::File, 4096, linked);
    let b = RawEntry::new("two", EntryKind::File, 4096, linked);
    let reader = FakeReader::new().with("/r", vec![a, b]);
    let result = scan(Path::new("/r"), &reader).expect("scan");
    assert_eq!(result.root().size(), 8192);
    assert_eq!(result.file_count(), 2);
}

#[test]
fn symlinks_special_files_and_other_filesystems_are_policy_skips() {
    let reader = FakeReader::new().with(
        "/r",
        vec![
            file("keep", 3),
            symlink("link"),
            RawEntry::new("fifo", EntryKind::Other, 0, FileId::default()),
            dir_on("mnt", 2),
        ],
    );
    let result = scan(Path::new("/r"), &reader).expect("scan");
    let skipped = result.skipped();
    assert_eq!(
        (
            skipped.symlinks,
            skipped.special_files,
            skipped.other_filesystems
        ),
        (1, 1, 1)
    );
    assert_eq!(skipped.policy_skips(), 3);
    assert_eq!(skipped.unreadable, 0);
    assert!(result.is_complete());
    assert_eq!(result.directory_count(), 1);
    assert_eq!(result.root().size(), 3);
    // The mount point is never listed.
    assert!(!reader.listed.borrow().iter().any(|p| p.ends_with("mnt")));
    assert!(
        skipped
            .samples
            .iter()
            .any(|s| s.reason == SkipReason::OtherFilesystem && s.path == Path::new("/r/mnt"))
    );
}

#[test]
fn unreadable_directory_is_a_failure_and_marks_only_its_ancestors() {
    let denied = ReadFailure::new(FailureKind::PermissionDenied, "Permission denied");
    let reader = FakeReader::new()
        .with("/r", vec![dir("a", 1), dir("b", 2), file("f", 1)])
        .with("/r/a", vec![dir("locked", 3)])
        .with("/r/b", vec![file("g", 2)])
        .failing("/r/a/locked", denied.clone());
    let result = scan(Path::new("/r"), &reader).expect("scan");
    assert!(!result.is_complete());
    assert_eq!(result.skipped().unreadable, 1);
    assert_eq!(result.skipped().policy_skips(), 0);
    assert_eq!(result.file_count(), 2);
    assert_eq!(result.directory_count(), 4); // root, a, b, locked
    let root = result.root();
    assert!(root.is_incomplete());
    let a = root
        .children()
        .iter()
        .find(|n| n.display_name() == "a")
        .expect("a");
    let b = root
        .children()
        .iter()
        .find(|n| n.display_name() == "b")
        .expect("b");
    assert!(a.is_incomplete());
    assert!(!b.is_incomplete());
    let locked = &a.children()[0];
    assert!(locked.is_incomplete() && locked.size() == 0 && locked.children().is_empty());
    assert_eq!(
        result.skipped().samples[0].reason,
        SkipReason::Unreadable(denied)
    );
}

#[test]
fn unreadable_entry_metadata_is_a_failure_not_a_policy_skip() {
    let bad = RawEntry::new(
        "bad",
        EntryKind::Unreadable(ReadFailure::new(FailureKind::Other, "I/O error")),
        0,
        FileId::default(),
    );
    let reader = FakeReader::new().with("/r", vec![bad, file("ok", 2)]);
    let result = scan(Path::new("/r"), &reader).expect("scan");
    assert!(!result.is_complete());
    assert!(result.root().is_incomplete());
    assert_eq!(result.skipped().unreadable, 1);
    assert_eq!(result.root().size(), 2);
}

#[test]
fn directory_swapped_for_another_object_is_reported_changed_not_followed() {
    // Listing /r succeeds, then "sub" is swapped (e.g. for a symlink to an
    // outside tree) before the scanner descends. The reader contract turns
    // that into Changed and the outside content is never listed.
    let outside = FileId {
        device: DEV,
        inode: 999,
    };
    let mut reader = FakeReader::new()
        .with("/r", vec![dir("sub", 1), file("f", 1)])
        .with("/r/sub", vec![file("secret", 1_000_000)]);
    reader.swap_after_listing.insert(
        PathBuf::from("/r"),
        vec![(PathBuf::from("/r/sub"), outside)],
    );
    let result = scan(Path::new("/r"), &reader).expect("scan");
    assert_eq!(result.root().size(), 1);
    assert!(!result.is_complete());
    assert_eq!(result.skipped().unreadable, 1);
    assert_eq!(
        result.skipped().samples[0].reason,
        SkipReason::Unreadable(ReadFailure::changed())
    );
    assert!(
        result
            .root()
            .children()
            .iter()
            .any(|n| n.is_directory() && n.is_incomplete())
    );
}

#[test]
fn directory_removed_between_listing_and_descent_is_incomplete() {
    let gone = ReadFailure::new(FailureKind::NotFound, "No longer exists");
    let reader = FakeReader::new()
        .with("/r", vec![dir("vanishing", 1), file("f", 4)])
        .failing("/r/vanishing", gone);
    let result = scan(Path::new("/r"), &reader).expect("scan");
    assert!(!result.is_complete());
    assert_eq!(result.root().size(), 4);
}

#[test]
fn size_overflow_is_an_error() {
    let reader = FakeReader::new().with("/r", vec![file("a", u64::MAX), file("b", 1)]);
    assert_eq!(
        scan(Path::new("/r"), &reader).unwrap_err(),
        ScanError::SizeOverflow
    );
    let exact = FakeReader::new().with("/r", vec![file("a", u64::MAX - 1), file("b", 1)]);
    assert_eq!(
        scan(Path::new("/r"), &exact).expect("fits").root().size(),
        u64::MAX
    );
}

#[test]
fn skip_samples_are_bounded_but_counts_are_exact() {
    let many = MAX_SKIP_SAMPLES + 50;
    let entries = (0..many).map(|i| symlink(&format!("l{i}"))).collect();
    let reader = FakeReader::new().with("/r", entries);
    let result = scan(Path::new("/r"), &reader).expect("scan");
    assert_eq!(result.skipped().symlinks, many as u64);
    assert_eq!(result.skipped().samples.len(), MAX_SKIP_SAMPLES);
    assert!(result.skipped().samples_truncated());
}

#[test]
fn very_deep_tree_does_not_overflow_the_stack() {
    const DEPTH: u64 = 10_000;
    let mut reader = FakeReader::new();
    let mut path = String::from("/r");
    for level in 0..DEPTH {
        let mut entries = vec![dir("d", level + 1)];
        if level == DEPTH - 1 {
            entries = vec![file("leaf", 42)];
        }
        reader = reader.with(&path, entries);
        path.push_str("/d");
    }
    let result = scan(Path::new("/r"), &reader).expect("scan");
    assert_eq!(result.root().size(), 42);
    assert_eq!(result.directory_count(), DEPTH);
}

#[test]
fn wide_directory_totals_are_exact() {
    let entries: Vec<RawEntry> = (0..20_000u64)
        .map(|i| file(&format!("f{i}"), i % 7))
        .collect();
    let expected: u64 = (0..20_000u64).map(|i| i % 7).sum();
    let reader = FakeReader::new().with("/r", entries);
    let result = scan(Path::new("/r"), &reader).expect("scan");
    assert_eq!(result.root().size(), expected);
    assert_eq!(result.file_count(), 20_000);
}

#[cfg(unix)]
#[test]
fn arbitrary_non_utf8_names_keep_identity_and_order() {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let a = OsString::from_vec(vec![b'x', 0xFF]);
    let b = OsString::from_vec(vec![b'x', 0xFE]);
    let entries = vec![
        RawEntry::new(a.clone(), EntryKind::File, 1, FileId::default()),
        RawEntry::new(b.clone(), EntryKind::File, 1, FileId::default()),
    ];
    let reader = FakeReader::new().with("/r", entries);
    let result = scan(Path::new("/r"), &reader).expect("scan");
    assert_eq!(result.file_count(), 2);
    // Both lossy to the same text, so exact bytes decide: 0xFE before 0xFF.
    let order: Vec<&OsStr> = result.root().children().iter().map(Node::name).collect();
    assert_eq!(order[0].as_bytes(), b.as_bytes());
    assert_eq!(order[1].as_bytes(), a.as_bytes());
}

// ---- real filesystem, temporary synthetic trees only ----------------------

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("orbit-core-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create scratch");
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn real_tree_matches_swift_compat_policy() {
    let scratch = Scratch::new("real");
    let root = scratch.0.join("scan-root");
    fs::create_dir_all(root.join("Notes with spaces")).unwrap();
    fs::create_dir_all(root.join("Nested/Deep")).unwrap();
    fs::create_dir(root.join("Empty Folder")).unwrap();
    fs::write(
        root.join("Notes with spaces/Sample's note.txt"),
        vec![b'n'; 64],
    )
    .unwrap();
    fs::write(root.join("Nested/Deep/ordinary.bin"), vec![b'o'; 8192]).unwrap();
    fs::write(root.join("Nested/Tie-a.bin"), vec![b'a'; 128]).unwrap();
    fs::write(root.join("Nested/tie-b.bin"), vec![b'b'; 128]).unwrap();
    fs::write(root.join("zero-byte.txt"), b"").unwrap();
    let sparse = fs::File::create(root.join("sparse.bin")).unwrap();
    sparse.set_len(64 * 1024 * 1024).unwrap();
    fs::write(root.join("primary.bin"), vec![b'p'; 4096]).unwrap();
    fs::hard_link(root.join("primary.bin"), root.join("Nested/linked.bin")).unwrap();
    let outside = scratch.0.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("not-in-the-scan.txt"), vec![b'x'; 1024]).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, root.join("outside-link")).unwrap();
        std::os::unix::fs::symlink(".", root.join("loop-link")).unwrap();
    }

    let result = orbit_core::scan_path(&root).expect("scan");
    let expected = 64 + 8192 + 128 + 128 + 64 * 1024 * 1024 + 4096 + 4096;
    assert_eq!(result.root().size(), expected);
    assert_eq!(result.file_count(), 8);
    assert_eq!(result.directory_count(), 5);
    assert!(result.is_complete());
    #[cfg(unix)]
    assert_eq!(result.skipped().symlinks, 2);
    // Largest first: sparse, then ordinary's folder chain.
    assert_eq!(result.root().children()[0].display_name(), "sparse.bin");
    let nested = result
        .root()
        .children()
        .iter()
        .find(|n| n.display_name() == "Nested")
        .unwrap();
    assert_eq!(
        names(nested),
        ["Deep", "linked.bin", "Tie-a.bin", "tie-b.bin"]
    );
}

#[test]
fn missing_root_and_file_root_are_explicit_errors() {
    let scratch = Scratch::new("roots");
    let missing = scratch.0.join("nope");
    match orbit_core::scan_path(&missing) {
        Err(ScanError::RootUnreadable(f)) => assert_eq!(f.kind, FailureKind::NotFound),
        other => panic!("unexpected: {other:?}"),
    }
    let plain = scratch.0.join("plain.txt");
    fs::write(&plain, b"x").unwrap();
    assert_eq!(
        orbit_core::scan_path(&plain).unwrap_err(),
        ScanError::RootNotDirectory
    );
}

#[cfg(unix)]
#[test]
fn symlink_root_is_followed_only_at_the_final_component() {
    let scratch = Scratch::new("symroot");
    let real = scratch.0.join("real");
    fs::create_dir(&real).unwrap();
    fs::write(real.join("f"), b"abc").unwrap();
    let link = scratch.0.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let result = orbit_core::scan_path(&link).expect("scan");
    assert_eq!(result.root().size(), 3);
}

#[cfg(unix)]
#[test]
fn unreadable_real_directory_is_incomplete() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch::new("denied");
    let root = scratch.0.join("scan-root");
    let locked = root.join("locked");
    fs::create_dir_all(&locked).unwrap();
    fs::write(root.join("ok"), b"12").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let probe = fs::read_dir(&locked).is_err(); // false when running as root
    let result = orbit_core::scan_path(&root).expect("scan");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    if probe {
        assert!(!result.is_complete());
        assert_eq!(result.skipped().unreadable, 1);
        assert_eq!(
            result.skipped().samples[0].reason,
            SkipReason::Unreadable(ReadFailure::new(
                FailureKind::PermissionDenied,
                "Permission denied"
            ))
        );
        assert_eq!(result.root().size(), 2);
    }
}

#[cfg(unix)]
#[test]
fn real_reader_rejects_a_swapped_directory() {
    use orbit_core::FileSystemReader;
    use std::os::unix::fs::MetadataExt;
    let scratch = Scratch::new("swap");
    let target = scratch.0.join("target");
    let outside = scratch.0.join("outside");
    fs::create_dir(&target).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("secret"), b"s").unwrap();
    let meta = fs::metadata(&target).unwrap();
    let id = FileId {
        device: meta.dev(),
        inode: meta.ino(),
    };
    let reader = FileSystemReader::new();
    assert!(
        reader
            .entries(&target, Some(id), &CancelToken::new())
            .unwrap()
            .is_empty()
    );

    // Wrong identity: the path now names a different directory.
    let other = fs::metadata(&outside).unwrap();
    let other_id = FileId {
        device: other.dev(),
        inode: other.ino(),
    };
    assert_eq!(
        reader
            .entries(&target, Some(other_id), &CancelToken::new())
            .unwrap_err(),
        ReadFailure::changed()
    );

    // Swapped for a symlink to the outside tree: refused, not listed.
    fs::remove_dir(&target).unwrap();
    std::os::unix::fs::symlink(&outside, &target).unwrap();
    assert_eq!(
        reader
            .entries(&target, Some(id), &CancelToken::new())
            .unwrap_err(),
        ReadFailure::changed()
    );
}

#[cfg(unix)]
#[test]
fn real_reader_lists_without_following_symlinked_children() {
    use orbit_core::FileSystemReader;
    let scratch = Scratch::new("nofollow");
    let outside = scratch.0.join("outside");
    fs::create_dir(&outside).unwrap();
    let root = scratch.0.join("root");
    fs::create_dir(&root).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("l")).unwrap();
    let entries = FileSystemReader::new()
        .entries(&root, None, &CancelToken::new())
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].kind, EntryKind::Symlink);
}

// ---- Disk Usage (allocated bytes) -----------------------------------------

fn scan_as(path: &str, reader: &FakeReader, metric: SizeMetric) -> orbit_core::ScanResult {
    scan_with(
        Path::new(path),
        reader,
        ScanControl::new(CancelToken::new()).metric(metric),
    )
    .expect("scan")
}

#[test]
fn hard_links_are_charged_once_for_disk_usage_and_every_time_for_logical() {
    let linked = FileId {
        device: DEV,
        inode: 55,
    };
    let a = RawEntry::new("one", EntryKind::File, 100, linked).with_allocation(4096, 2);
    let b = RawEntry::new("two", EntryKind::File, 100, linked).with_allocation(4096, 2);
    let reader = FakeReader::new().with("/r", vec![b, a]);

    let disk = scan_as("/r", &reader, SizeMetric::DiskUsage);
    assert_eq!(disk.metric(), SizeMetric::DiskUsage);
    assert_eq!(disk.root().size(), 4096);
    assert_eq!(disk.allocated_bytes(), 4096);
    assert_eq!(disk.logical_bytes(), 200);
    assert_eq!(disk.file_count(), 2);
    // The first link by name carries the allocation; the other shows zero.
    let sizes: Vec<_> = disk
        .root()
        .children()
        .iter()
        .map(|n| (n.display_name().into_owned(), n.size()))
        .collect();
    assert_eq!(sizes, [("one".to_string(), 4096), ("two".to_string(), 0)]);

    let logical = scan_as("/r", &reader, SizeMetric::LogicalSize);
    assert_eq!(logical.root().size(), 200);
    assert_eq!(logical.allocated_bytes(), 4096);
}

#[test]
fn hard_link_attribution_does_not_depend_on_listing_order() {
    let linked = FileId {
        device: DEV,
        inode: 9,
    };
    let make =
        |name: &str| RawEntry::new(name, EntryKind::File, 10, linked).with_allocation(4096, 2);
    let forward = FakeReader::new().with("/r", vec![make("a"), make("b")]);
    let backward = FakeReader::new().with("/r", vec![make("b"), make("a")]);
    let one = scan_as("/r", &forward, SizeMetric::DiskUsage);
    let two = scan_as("/r", &backward, SizeMetric::DiskUsage);
    assert_eq!(names(one.root()), names(two.root()));
    assert_eq!(
        one.root().children()[0].size(),
        two.root().children()[0].size()
    );
}

#[test]
fn links_across_folders_are_charged_once_per_scan() {
    let linked = FileId {
        device: DEV,
        inode: 77,
    };
    let make =
        |name: &str| RawEntry::new(name, EntryKind::File, 1000, linked).with_allocation(4096, 2);
    let reader = FakeReader::new()
        .with("/r", vec![dir("a", 1), dir("b", 2)])
        .with("/r/a", vec![make("x")])
        .with("/r/b", vec![make("y")]);
    let disk = scan_as("/r", &reader, SizeMetric::DiskUsage);
    assert_eq!(disk.root().size(), 4096);
    assert_eq!(disk.logical_bytes(), 2000);
}

#[test]
fn with_metric_resorts_and_keeps_both_totals() {
    // "tiny" is the largest by logical size but the smallest on disk.
    let reader = FakeReader::new().with(
        "/r",
        vec![
            RawEntry::new(
                "tiny",
                EntryKind::File,
                1_000_000,
                FileId {
                    device: DEV,
                    inode: 1,
                },
            )
            .with_allocation(4096, 1),
            RawEntry::new(
                "dense",
                EntryKind::File,
                10_000,
                FileId {
                    device: DEV,
                    inode: 2,
                },
            )
            .with_allocation(12_288, 1),
        ],
    );
    let logical = scan_as("/r", &reader, SizeMetric::LogicalSize);
    assert_eq!(names(logical.root()), ["tiny", "dense"]);
    let disk = logical.with_metric(SizeMetric::DiskUsage);
    assert_eq!(disk.metric(), SizeMetric::DiskUsage);
    assert_eq!(names(disk.root()), ["dense", "tiny"]);
    assert_eq!(disk.root().size(), 4096 + 12_288);
    assert_eq!(disk.logical_bytes(), 1_010_000);
    assert_eq!(disk.allocated_bytes(), 16_384);
    assert_eq!(disk.file_count(), logical.file_count());
    let back = disk.with_metric(SizeMetric::LogicalSize);
    assert_eq!(names(back.root()), ["tiny", "dense"]);
    assert_eq!(back.root().size(), 1_010_000);
}

#[test]
fn progress_counts_the_presented_metric() {
    let entry = |name: &str, inode| {
        RawEntry::new(name, EntryKind::File, 10, FileId { device: DEV, inode })
            .with_allocation(4096, 1)
    };
    let reader = FakeReader::new().with("/r", vec![entry("a", 1), entry("b", 2)]);
    for (metric, expected) in [(SizeMetric::DiskUsage, 4096), (SizeMetric::LogicalSize, 10)] {
        let last = std::cell::Cell::new(0);
        let control = ScanControl::new(CancelToken::new())
            .metric(metric)
            .throttle(orbit_core::ProgressThrottle {
                every_entries: 1,
                min_interval: std::time::Duration::ZERO,
            })
            .on_progress(|p| last.set(p.bytes_counted));
        scan_with(Path::new("/r"), &reader, control).expect("scan");
        // Progress reports bytes counted before the entry being visited.
        assert_eq!(last.get(), expected, "{metric:?}");
    }
}

/// Independent reference: `st_blocks × 512` per file, each inode once, and
/// the file length per directory entry. Skips symlinks like the scanner.
#[cfg(unix)]
fn reference_totals(root: &Path) -> (u64, u64) {
    use std::{collections::HashSet, os::unix::fs::MetadataExt};
    fn walk(dir: &Path, seen: &mut HashSet<(u64, u64)>, totals: &mut (u64, u64)) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let metadata = fs::symlink_metadata(entry.path()).unwrap();
            if metadata.is_dir() {
                walk(&entry.path(), seen, totals);
            } else if metadata.is_file() {
                totals.0 += metadata.len();
                if seen.insert((metadata.dev(), metadata.ino())) {
                    totals.1 += metadata.blocks() * 512;
                }
            }
        }
    }
    let mut totals = (0, 0);
    walk(root, &mut HashSet::new(), &mut totals);
    totals
}

#[cfg(unix)]
fn synthetic_fixture(scratch: &Scratch) -> PathBuf {
    let root = scratch.0.join("scan-root");
    fs::create_dir_all(root.join("small")).unwrap();
    fs::create_dir_all(root.join("links")).unwrap();
    // Small files each occupy at least one filesystem block.
    for index in 0..5 {
        fs::write(root.join(format!("small/f{index}")), [b's'; 1]).unwrap();
    }
    fs::write(root.join("empty.txt"), b"").unwrap();
    fs::write(root.join("medium.bin"), vec![b'm'; 10_000]).unwrap();
    // Sparse: large logical length, almost nothing allocated.
    let sparse = fs::File::create(root.join("sparse.bin")).unwrap();
    sparse.set_len(256 * 1024 * 1024).unwrap();
    drop(sparse);
    // Hard links: one inode, three names.
    fs::write(root.join("links/original.bin"), vec![b'h'; 20_000]).unwrap();
    fs::hard_link(
        root.join("links/original.bin"),
        root.join("links/second.bin"),
    )
    .unwrap();
    fs::hard_link(root.join("links/original.bin"), root.join("third.bin")).unwrap();
    root
}

#[cfg(unix)]
#[test]
fn real_fixture_disk_usage_matches_st_blocks_reference() {
    use orbit_core::PortableReader;
    let scratch = Scratch::new("disk");
    let root = synthetic_fixture(&scratch);
    let (ref_logical, ref_allocated) = reference_totals(&root);

    let portable = orbit_core::scan_with(
        &root,
        &PortableReader,
        ScanControl::new(CancelToken::new()).metric(SizeMetric::DiskUsage),
    )
    .expect("portable scan");
    let fast = orbit_core::scan_with(
        &root,
        &orbit_core::FileSystemReader::new(),
        ScanControl::new(CancelToken::new()).metric(SizeMetric::DiskUsage),
    )
    .expect("default scan");

    for result in [&portable, &fast] {
        assert!(result.is_complete());
        assert_eq!(result.metric(), SizeMetric::DiskUsage);
        assert_eq!(result.logical_bytes(), ref_logical);
        assert_eq!(result.allocated_bytes(), ref_allocated);
        assert_eq!(result.root().size(), ref_allocated);
        assert_eq!(result.file_count(), 11);
    }
    // The two readers must agree on every node under both metrics.
    assert_eq!(flatten(&portable), flatten(&fast));
    let portable_logical = portable.with_metric(SizeMetric::LogicalSize);
    let fast_logical = fast.with_metric(SizeMetric::LogicalSize);
    assert_eq!(flatten(&portable_logical), flatten(&fast_logical));
    assert_eq!(portable_logical.root().size(), ref_logical);

    // Expectations that hold on any POSIX filesystem.
    assert_eq!(ref_logical, 5 + 10_000 + 256 * 1024 * 1024 + 3 * 20_000);
    assert!(ref_allocated < ref_logical, "sparse file must not inflate");
    assert!(ref_allocated >= 20_000 + 10_000 + 5, "small files round up");
    // Three names, one inode: allocation of the link target appears once.
    let links = fast.root().children().iter().map(|n| n.size()).sum::<u64>();
    assert_eq!(links, ref_allocated);
}

#[cfg(unix)]
fn flatten(result: &orbit_core::ScanResult) -> Vec<(String, u64, bool)> {
    fn walk(node: &Node, prefix: &str, out: &mut Vec<(String, u64, bool)>) {
        let path = format!("{prefix}/{}", node.display_name());
        out.push((path.clone(), node.size(), node.is_incomplete()));
        for child in node.children() {
            walk(child, &path, out);
        }
    }
    let mut out = Vec::new();
    walk(result.root(), "", &mut out);
    out
}

#[cfg(unix)]
#[test]
fn sparse_file_allocates_far_less_than_its_length() {
    let scratch = Scratch::new("sparse");
    let root = scratch.0.join("scan-root");
    fs::create_dir_all(&root).unwrap();
    let sparse = fs::File::create(root.join("sparse.bin")).unwrap();
    sparse.set_len(64 * 1024 * 1024).unwrap();
    drop(sparse);
    let disk = orbit_core::scan_with(
        &root,
        &orbit_core::FileSystemReader::new(),
        ScanControl::new(CancelToken::new()).metric(SizeMetric::DiskUsage),
    )
    .expect("scan");
    assert_eq!(disk.logical_bytes(), 64 * 1024 * 1024);
    assert!(disk.allocated_bytes() < 1024 * 1024);
    assert_eq!(disk.root().size(), disk.allocated_bytes());
}

#[cfg(unix)]
#[test]
fn unreadable_folder_is_incomplete_under_both_metrics_and_readers() {
    use orbit_core::PortableReader;
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch::new("disk-denied");
    let root = scratch.0.join("scan-root");
    let locked = root.join("locked");
    fs::create_dir_all(&locked).unwrap();
    fs::write(locked.join("hidden"), vec![b'x'; 5000]).unwrap();
    fs::write(root.join("ok"), b"12").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let denied = fs::read_dir(&locked).is_err(); // false when running as root
    let (_, ref_allocated) = reference_totals(&root);
    let mut outcomes = Vec::new();
    for metric in SizeMetric::ALL {
        let portable = orbit_core::scan_with(
            &root,
            &PortableReader,
            ScanControl::new(CancelToken::new()).metric(metric),
        )
        .expect("portable");
        let fast = orbit_core::scan_with(
            &root,
            &orbit_core::FileSystemReader::new(),
            ScanControl::new(CancelToken::new()).metric(metric),
        )
        .expect("default");
        outcomes.push((portable, fast));
    }
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    if denied {
        for (portable, fast) in &outcomes {
            for result in [portable, fast] {
                assert!(!result.is_complete());
                assert_eq!(result.skipped().unreadable, 1);
                assert_eq!(result.logical_bytes(), 2);
                assert_eq!(result.allocated_bytes(), ref_allocated);
            }
            assert_eq!(flatten(portable), flatten(fast));
        }
    }
}
