//! Context actions: target resolution and OS dispatch.
//!
//! All rules about which actions apply and what path is used live here.
//! No egui types; usable from SwiftUI later.
//!
//! # Target resolution
//!
//! [`resolve_target`] converts a [`NodePath`] in the current scan result into
//! an absolute filesystem path and node kind.  It returns `None` for stale or
//! out-of-range paths so callers can silently ignore them (spec: "No OS file
//! actions on virtual groups or missing paths").
//!
//! # Action set
//!
//! [`actions_for`] returns the ordered list of [`ContextAction`]s for a
//! target. The order matches the spec: Expand (dirs), Preview, Show in Finder,
//! Open in Terminal, Move to Collector (always disabled).
//!
//! # OS dispatch
//!
//! [`dispatch`] executes one action. On macOS it uses `NSWorkspace` via the
//! `open` crate or libc `open()`. On other platforms it is a compile-time
//! stub that returns an error — Windows support will be added in Slice 7.
//! Paths are passed as `PathBuf` to system APIs; they are **never**
//! interpolated into shell strings.

use std::path::PathBuf;
use std::sync::Arc;

use orbit_core::ScanResult;

use crate::chart::NodePath;

/// A fully-resolved action target from the current scan result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionTarget {
    /// Absolute path as returned by the scan result + root path.
    pub path: PathBuf,
    /// True when this target is a directory.
    pub is_directory: bool,
}

impl ActionTarget {
    /// The path to open in Terminal (folder opens itself; file opens parent).
    pub fn terminal_path(&self) -> &std::path::Path {
        if self.is_directory {
            &self.path
        } else {
            self.path.parent().unwrap_or(&self.path)
        }
    }
}

/// One available context action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextAction {
    /// Expand/drill into a directory. Directories only.
    Expand,
    /// Quick Look preview (Space key). All items.
    Preview,
    /// Reveal in Finder.
    ShowInFinder,
    /// Open in Terminal. Folder opens itself; file opens its parent.
    OpenInTerminal,
    /// Move to Collector (always disabled in this release).
    MoveToCollector,
}

impl ContextAction {
    /// User-visible label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Expand => "Expand",
            Self::Preview => "Preview",
            Self::ShowInFinder => "Show in Finder",
            Self::OpenInTerminal => "Open in Terminal",
            Self::MoveToCollector => "Move to Collector",
        }
    }

    /// Whether this action is interactive (false → shown grayed-out).
    pub fn is_enabled(self) -> bool {
        !matches!(self, Self::MoveToCollector)
    }
}

/// Resolves a [`NodePath`] to an [`ActionTarget`].
///
/// Returns `None` when:
/// - `path` is out of range in the current result (stale), or
/// - the scan result root path is not set (should never happen in practice).
pub fn resolve_target(result: &Arc<ScanResult>, path: &NodePath) -> Option<ActionTarget> {
    let root_node = result.root();
    let root_fs = result.root_path();

    // Walk the scan tree to find the node and accumulate path components.
    let mut cur = root_node;
    let mut fs_path = root_fs.to_path_buf();

    for &idx in path.iter() {
        let child = cur.children().get(idx)?;
        fs_path.push(child.name()); // native OsStr component — no lossy conversion
        cur = child;
    }

    Some(ActionTarget {
        path: fs_path,
        is_directory: cur.is_directory(),
    })
}

/// Returns the ordered list of actions for `target`.
pub fn actions_for(target: &ActionTarget) -> Vec<ContextAction> {
    let mut actions = Vec::with_capacity(5);
    if target.is_directory {
        actions.push(ContextAction::Expand);
    }
    actions.push(ContextAction::Preview);
    actions.push(ContextAction::ShowInFinder);
    actions.push(ContextAction::OpenInTerminal);
    actions.push(ContextAction::MoveToCollector);
    actions
}

/// Dispatches one action on `target`.  Returns an error string on failure.
/// On non-macOS platforms all file actions are unimplemented stubs.
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
pub fn dispatch(action: ContextAction, target: &ActionTarget) -> Result<(), String> {
    match action {
        ContextAction::MoveToCollector => Err("Move to Collector is not yet implemented".into()),
        ContextAction::Expand => {
            // Expand is handled by the view (drill-down); nothing to dispatch.
            Ok(())
        }
        #[cfg(target_os = "macos")]
        ContextAction::Preview => macos::quick_look(&target.path),
        #[cfg(target_os = "macos")]
        ContextAction::ShowInFinder => macos::reveal_in_finder(&target.path),
        #[cfg(target_os = "macos")]
        ContextAction::OpenInTerminal => macos::open_in_terminal(target.terminal_path()),
        #[cfg(not(target_os = "macos"))]
        ContextAction::Preview | ContextAction::ShowInFinder | ContextAction::OpenInTerminal => {
            Err("File actions are not implemented on this platform".into())
        }
    }
}

// ── macOS implementations ─────────────────────────────────────────────────────

#[cfg(target_os = "macos")]
mod macos {
    use std::path::Path;

    /// Opens the item in Quick Look via `qlmanage -p`.  Uses structured
    /// arguments — no shell interpolation.
    pub fn quick_look(path: &Path) -> Result<(), String> {
        let status = std::process::Command::new("qlmanage")
            .arg("-p")
            .arg(path)
            .spawn()
            .map_err(|e| format!("qlmanage: {e}"))?;
        drop(status); // detach; don't wait
        Ok(())
    }

    /// Reveals `path` in Finder.  Uses `NSWorkspace.shared.activateFileViewerSelecting`.
    /// We call it via AppleScript when the Swift bridge is not yet wired, with
    /// a structured path argument (no interpolation).
    pub fn reveal_in_finder(path: &Path) -> Result<(), String> {
        // `open -R` reveals the item in Finder; structured argument, not interpolated.
        let status = std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()
            .map_err(|e| format!("open -R: {e}"))?;
        drop(status);
        Ok(())
    }

    /// Opens `dir` in a new Terminal window.  Uses structured arguments.
    pub fn open_in_terminal(dir: &Path) -> Result<(), String> {
        // `open -a Terminal <path>` opens a new Terminal window at the directory.
        let status = std::process::Command::new("open")
            .args(["-a", "Terminal"])
            .arg(dir)
            .spawn()
            .map_err(|e| format!("open Terminal: {e}"))?;
        drop(status);
        Ok(())
    }
}
