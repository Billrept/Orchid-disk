//! Screen history for the back/forward controls.
//!
//! The app has two screens: the Disks & Folders picker and the report for the
//! one current scan. Moving between them, and drilling inside the report,
//! are history steps. Going back or forward only re-shows cached state; it
//! never starts a scan. When the report goes away (replaced by a newer scan,
//! or its volume was removed) every report step is dropped here.

use crate::chart::NodePath;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Screen {
    /// Disks & Folders.
    Picker,
    /// The current report, drilled to this folder (empty = scan root).
    Report(NodePath),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct History {
    entries: Vec<Screen>,
    index: usize,
}

impl Default for History {
    fn default() -> Self {
        Self {
            entries: vec![Screen::Picker],
            index: 0,
        }
    }
}

impl History {
    pub fn current(&self) -> &Screen {
        &self.entries[self.index]
    }

    pub fn can_go_back(&self) -> bool {
        self.index > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.index + 1 < self.entries.len()
    }

    /// Adds a step after the current one, discarding any forward steps. A
    /// step equal to the current one is not added twice.
    pub fn push(&mut self, screen: Screen) {
        if *self.current() == screen {
            return;
        }
        self.entries.truncate(self.index + 1);
        self.entries.push(screen);
        self.index += 1;
    }

    pub fn back(&mut self) -> Option<&Screen> {
        if !self.can_go_back() {
            return None;
        }
        self.index -= 1;
        Some(self.current())
    }

    pub fn forward(&mut self) -> Option<&Screen> {
        if !self.can_go_forward() {
            return None;
        }
        self.index += 1;
        Some(self.current())
    }

    /// A new completed scan replaced the report: start over at
    /// Picker → Report(root), showing the report.
    pub fn restart_at_report(&mut self) {
        self.entries = vec![Screen::Picker, Screen::Report(Vec::new())];
        self.index = 1;
    }

    /// The report is gone: drop every report step and show the picker.
    pub fn drop_reports(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_back_forward_and_truncation() {
        let mut h = History::default();
        assert!(!h.can_go_back() && !h.can_go_forward());
        h.restart_at_report();
        h.push(Screen::Report(vec![2]));
        h.push(Screen::Report(vec![2]));
        assert_eq!(h.entries.len(), 3, "a repeated step is not added twice");
        assert_eq!(h.back(), Some(&Screen::Report(vec![])));
        assert_eq!(h.back(), Some(&Screen::Picker));
        assert_eq!(h.back(), None);
        assert_eq!(h.forward(), Some(&Screen::Report(vec![])));
        // A new step discards the forward steps.
        h.push(Screen::Picker);
        assert!(!h.can_go_forward());
        assert_eq!(h.current(), &Screen::Picker);
    }

    #[test]
    fn dropping_reports_returns_to_the_picker() {
        let mut h = History::default();
        h.restart_at_report();
        h.push(Screen::Report(vec![1, 0]));
        h.drop_reports();
        assert_eq!(h.current(), &Screen::Picker);
        assert!(!h.can_go_back() && !h.can_go_forward());
    }
}
