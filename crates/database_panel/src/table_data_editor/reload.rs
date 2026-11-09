//! Reloads of the table page (Apply, Refresh, Enter in a filter) while edits are pending. A
//! reload replaces the rows the edits were typed into, so the user is asked first.

use gpui::{Context, PromptLevel, Window};

use pgblade_core::connection::ConnectionId;

use super::TableDataEditor;
use super::pending::new_pending;

const KEEP_CHANGES: &str = "Keep pending changes";
const DISCARD_CHANGES: &str = "Discard";
const CANCEL: &str = "Cancel";
const PENDING_DETAIL: &str = "Reloading replaces the rows the edits were made on. Keep them to see them on their rows again, or discard them.";
const UNCERTAIN_DETAIL: &str = "The save outcome is uncertain \u{2014} refresh to see the current data before saving again. Discard the pending edits to reload.";

/// What runs once a reload is allowed to go ahead.
type ReloadAction = Box<dyn FnOnce(&mut TableDataEditor, &mut Context<TableDataEditor>)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReloadChoice {
    Keep,
    Discard,
    Cancel,
}

/// The answers offered for pending edits, with their labels. After an uncertain save Keep is not
/// offered: the statements may already have run, and keeping them would let Save run them again.
pub(super) fn reload_options(save_uncertain: bool) -> &'static [(&'static str, ReloadChoice)] {
    if save_uncertain {
        &[
            (DISCARD_CHANGES, ReloadChoice::Discard),
            (CANCEL, ReloadChoice::Cancel),
        ]
    } else {
        &[
            (KEEP_CHANGES, ReloadChoice::Keep),
            (DISCARD_CHANGES, ReloadChoice::Discard),
            (CANCEL, ReloadChoice::Cancel),
        ]
    }
}

impl TableDataEditor {
    pub(super) fn request_reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.guard_pending_changes(window, cx, Box::new(|editor, cx| editor.apply_inputs(cx)));
    }

    pub(super) fn request_refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.guard_pending_changes(window, cx, Box::new(|editor, cx| editor.refresh(cx)));
    }

    /// Runs `then` now when nothing is pending. Otherwise asks, and runs it after Keep or
    /// Discard. Cancel, or a prompt dismissed without an answer, runs nothing.
    fn guard_pending_changes(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: ReloadAction,
    ) {
        if self.pending.is_empty() {
            then(self, cx);
            return;
        }
        let options = reload_options(self.save_uncertain);
        let labels: Vec<&str> = options.iter().map(|(label, _)| *label).collect();
        let choices: Vec<ReloadChoice> = options.iter().map(|(_, choice)| *choice).collect();
        let detail = if self.save_uncertain {
            UNCERTAIN_DETAIL
        } else {
            PENDING_DETAIL
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            "This table has pending changes",
            Some(detail),
            &labels,
            cx,
        );
        cx.spawn(async move |this, cx| {
            let Ok(index) = answer.await else {
                return;
            };
            let Some(choice) = choices.get(index).copied() else {
                return;
            };
            let resolved = this.update(cx, |editor, cx| {
                editor.resolve_pending_choice(choice, then, cx);
            });
            if let Err(error) = resolved {
                tracing::warn!(%error, "table editor closed before its reload was decided");
            }
        })
        .detach();
    }

    fn resolve_pending_choice(
        &mut self,
        choice: ReloadChoice,
        then: ReloadAction,
        cx: &mut Context<Self>,
    ) {
        match choice {
            // Defensive: Keep is not offered after an uncertain save, and must not run anyway.
            ReloadChoice::Keep if self.save_uncertain => {}
            ReloadChoice::Keep => then(self, cx),
            ReloadChoice::Discard => {
                self.pending = new_pending(&self.meta);
                self.inline_edit = None;
                self.edit_message = None;
                self.sync_insert_rows();
                then(self, cx);
            }
            ReloadChoice::Cancel => {}
        }
    }
}

impl TableDataEditor {
    /// Whether this editor holds pending changes on `connection_id`.
    pub(crate) fn has_pending_changes_on(&self, connection_id: ConnectionId) -> bool {
        self.target.connection_id == connection_id && !self.pending.is_empty()
    }

    pub(crate) fn discard_pending_changes(&mut self, cx: &mut Context<Self>) {
        self.pending = new_pending(&self.meta);
        self.inline_edit = None;
        self.edit_message = None;
        self.sync_insert_rows();
        cx.notify();
    }
}

/// Counts the saves a disconnect waits for. The disconnect runs once every save has applied. A
/// save that never applies leaves the count above zero, so the disconnect never runs.
pub(crate) struct PendingSaveCountdown {
    remaining: usize,
}

impl PendingSaveCountdown {
    pub(crate) fn new(saves: usize) -> Self {
        Self { remaining: saves }
    }

    /// Records one applied save. Returns true when it was the last one.
    pub(crate) fn finish_one(&mut self) -> bool {
        self.remaining = self.remaining.saturating_sub(1);
        self.remaining == 0
    }
}

#[cfg(test)]
mod tests {
    use super::PendingSaveCountdown;

    #[test]
    fn the_countdown_reports_done_only_after_every_save() {
        let mut countdown = PendingSaveCountdown::new(2);
        assert!(!countdown.finish_one());
        assert!(countdown.finish_one());
    }

    #[test]
    fn a_countdown_with_no_saves_is_done_only_when_asked_once_more() {
        let mut countdown = PendingSaveCountdown::new(0);
        assert!(countdown.finish_one());
    }
}

#[cfg(test)]
mod option_tests {
    use super::{ReloadChoice, reload_options};

    #[test]
    fn an_uncertain_save_offers_discard_and_cancel_but_not_keep() {
        let choices: Vec<ReloadChoice> = reload_options(true)
            .iter()
            .map(|(_, choice)| *choice)
            .collect();
        assert_eq!(choices, vec![ReloadChoice::Discard, ReloadChoice::Cancel]);
    }

    #[test]
    fn a_clean_save_history_offers_keep_discard_and_cancel() {
        let choices: Vec<ReloadChoice> = reload_options(false)
            .iter()
            .map(|(_, choice)| *choice)
            .collect();
        assert_eq!(
            choices,
            vec![
                ReloadChoice::Keep,
                ReloadChoice::Discard,
                ReloadChoice::Cancel
            ]
        );
    }
}
