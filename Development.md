# Development

OrchidDisk pairs a native SwiftUI and AppKit interface with a Rust scan engine. IBM Bob helped structure the investigation, implement the Rust port in testable slices, and connect it to the macOS interface. This is an independent project; it is not an IBM product or a DaisyDisk distribution.

## How IBM Bob and REA supported development

| Technique | How it helped |
| --- | --- |
| **Scoped investigation through MCP** | IBM Bob connected to a local Reverse Engineer Anything (REA) server. It pinned the reference build by version and executable digest, then used read-only bundle, Mach-O, and Objective-C metadata inspection to inventory resource labels, scan entry points, imports, and chart-related interfaces. |
| **Evidence-backed requirements** | Bob recorded feature status in a matrix and separated documented behavior, static observations, and unknowns. For example, a `getattrlistbulk` import identifies a candidate API; it does not show when the app calls it. Limited hands-on observations remained separate from REA evidence. The implementation used the resulting behavior requirements and public macOS APIs. |
| **Incremental Rust port** | Bob worked through the scanner, cancellation and progress, disk picker, chart and ranked list, context actions, and SwiftUI integration. Each stage had a verification target backed by the project’s own tests. |
| **Native interface, shared engine** | SwiftUI and AppKit own the window, menus, and Quick Look. A small C interface connects them to Rust for traversal, accounting, navigation, and item identity. IBM Carbon guidance informed spacing, typography, and accessibility during design. Bob, REA, and Carbon MCP are development tools; users do not need them installed. |

The public repository contains OrchidDisk source, automated tests, the app icon, and third-party license notices. Third-party binaries, private evidence exports, and local tool settings are excluded.

## Rust techniques

- **Batch metadata reads.** The macOS reader uses `getattrlistbulk` to retrieve metadata for multiple entries per call. The portable `std::fs` reader handles directories where bulk enumeration is unavailable.
- **Read ahead without changing results.** The Mac scanner defaults to four workers: one traversal thread and three that list sibling directories ahead. The queue holds at most 12 listings and limits entries per parent so deeper folders can make progress. Traversal still processes entries in a deterministic order for hard-link attribution and issue reporting.
- **Store both sizes in one tree.** Disk Usage uses allocated bytes and counts hard links once per scan. Logical Size uses file lengths and counts each entry. Changing the metric reuses the same tree and sorts folders as needed. Chart filtering leaves small items in the ranked list and accounting even when their arcs are omitted.
- **Keep scanning off the UI thread.** Progress is throttled, cancellation is cooperative, and scan identifiers prevent stale progress and results from replacing the current report. Issue counts are exact, with a bounded list of sample paths.

## Build and test the Rust code

Use an Apple Silicon Mac with Xcode Command Line Tools and the pinned Rust toolchain in `folder-orbit-rust/rust-toolchain.toml`. Full Xcode is not required. From the repository root:

```sh
cd folder-orbit-rust
cargo test --locked -p orbit-core -p orbit-cli -p orbit-ffi
cargo test --locked -p orbit-desktop --lib --test chart --test session --test model --test macos_volumes
MACOSX_DEPLOYMENT_TARGET=14.0 cargo build --release --locked -p orbit-ffi
```

The desktop app links the static Rust library through `orbit-ffi/include/orbit_ffi.h`. The packaged macOS app is a separate GitHub Releases asset.
