use crate::command::{Command, EditError};
use crate::model::Composition;

/// Undo history: a list of snapshots that share structure.
#[derive(Clone, Debug)]
pub struct History {
    past: Vec<(Composition, String)>,
    present: Composition,
    future: Vec<(Composition, String)>,
    limit: usize,
}

impl History {
    pub fn new(initial: Composition) -> History {
        History { past: Vec::new(), present: initial, future: Vec::new(), limit: 1000 }
    }

    pub fn current(&self) -> &Composition {
        &self.present
    }

    /// Apply a command as one undo step.
    pub fn apply(&mut self, command: &Command) -> Result<(), EditError> {
        let next = command.apply(&self.present)?;
        self.push(next, command.label());
        Ok(())
    }

    /// Record an already computed snapshot as one undo step.
    pub fn push(&mut self, next: Composition, label: impl Into<String>) {
        let prev = std::mem::replace(&mut self.present, next);
        self.past.push((prev, label.into()));
        if self.past.len() > self.limit {
            self.past.remove(0);
        }
        self.future.clear();
    }

    /// Replace the present snapshot without creating an undo step (for the later
    /// stages of a drag whose first stage was pushed).
    pub fn amend(&mut self, next: Composition) {
        self.present = next;
    }

    /// Drop the latest undo step and return to the snapshot before it, without
    /// offering a redo (for a gesture that ended where it began).
    pub fn abandon(&mut self) -> bool {
        let Some((prev, _)) = self.past.pop() else { return false };
        self.present = prev;
        true
    }

    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.past.last().map(|p| p.1.as_str())
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.future.last().map(|p| p.1.as_str())
    }

    pub fn undo(&mut self) -> bool {
        let Some((prev, label)) = self.past.pop() else { return false };
        let undone = std::mem::replace(&mut self.present, prev);
        self.future.push((undone, label));
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some((next, label)) = self.future.pop() else { return false };
        let prev = std::mem::replace(&mut self.present, next);
        self.past.push((prev, label));
        true
    }
}
