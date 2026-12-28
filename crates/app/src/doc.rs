//! The open document: undo history plus gesture handling for the editors.

use cc_score::{Command, Composition, History};

pub struct Doc {
    history: History,
    /// Snapshot a drag started from. Each stage of the drag is computed from it.
    gesture: Option<Gesture>,
    /// Counts every change of the current snapshot.
    pub revision: u64,
    pub dirty: bool,
    pub error: Option<String>,
}

struct Gesture {
    base: Composition,
    pushed: bool,
}

impl Doc {
    pub fn new(comp: Composition) -> Doc {
        Doc { history: History::new(comp), gesture: None, revision: 0, dirty: false, error: None }
    }

    pub fn comp(&self) -> &Composition {
        self.history.current()
    }

    pub fn history(&self) -> &History {
        &self.history
    }

    fn touch(&mut self) {
        self.revision += 1;
        self.dirty = true;
    }

    /// Apply a command as one undo step. Failures land in `error`.
    pub fn apply(&mut self, cmd: Command) -> bool {
        self.end_gesture();
        match self.history.apply(&cmd) {
            Ok(()) => {
                self.touch();
                true
            }
            Err(e) => {
                self.error = Some(e.to_string());
                false
            }
        }
    }

    /// Start a drag. Until `end_gesture`, each `gesture` call replaces the previous
    /// one, and the whole drag is one undo step.
    pub fn begin_gesture(&mut self) {
        self.end_gesture();
        self.gesture = Some(Gesture { base: self.comp().clone(), pushed: false });
    }

    /// The snapshot the current drag started from.
    pub fn base(&self) -> &Composition {
        self.gesture.as_ref().map_or(self.comp(), |g| &g.base)
    }

    pub fn gesture(&mut self, cmd: &Command) -> bool {
        let Some(g) = &mut self.gesture else { return false };
        match cmd.apply(&g.base) {
            Ok(next) => {
                if g.pushed {
                    self.history.amend(next);
                } else {
                    self.history.push(next, cmd.label());
                    g.pushed = true;
                }
                self.touch();
                true
            }
            Err(e) => {
                self.error = Some(e.to_string());
                false
            }
        }
    }

    /// Put the document back to where the drag started, keeping the drag open.
    pub fn gesture_revert(&mut self) {
        if let Some(g) = &mut self.gesture {
            if g.pushed {
                self.history.abandon();
                g.pushed = false;
                self.revision += 1;
            }
        }
    }

    pub fn end_gesture(&mut self) {
        self.gesture = None;
    }

    pub fn cancel_gesture(&mut self) {
        self.gesture_revert();
        self.gesture = None;
    }

    pub fn undo(&mut self) {
        self.end_gesture();
        if self.history.undo() {
            self.touch();
        }
    }

    pub fn redo(&mut self) {
        self.end_gesture();
        if self.history.redo() {
            self.touch();
        }
    }
}
