//! Resolves user transactions that are still open when the app quits. Quitting would roll them
//! back silently, so the user chooses first.

use std::sync::Arc;

use gpui::{AsyncApp, Entity, PromptLevel, WindowHandle};
use pgblade_core::driver::DatabaseSession;
use pgblade_core::error::QueryError;
use workspace::MultiWorkspace;

use crate::connection_panel::ConnectionPanel;

/// The part of an open transaction that the quit prompt shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TransactionState {
    pub(crate) connection_name: String,
    pub(crate) aborted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QuitPrompt {
    pub(crate) title: String,
    pub(crate) detail: String,
    pub(crate) labels: Vec<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuitChoice {
    CommitAll,
    RollbackAll,
    Cancel,
}

/// `None` when no transaction is open, so the app quits without a prompt.
///
/// An aborted transaction cannot commit, so once any transaction is aborted the prompt drops
/// "Commit all" for every connection.
pub(crate) fn quit_prompt(transactions: &[TransactionState]) -> Option<QuitPrompt> {
    if transactions.is_empty() {
        return None;
    }
    let any_aborted = transactions.iter().any(|transaction| transaction.aborted);
    let names = join_names(
        transactions
            .iter()
            .map(|transaction| &transaction.connection_name),
    );

    let title = match transactions.len() {
        1 => "1 connection has an open transaction".to_string(),
        count => format!("{count} connections have open transactions"),
    };
    let mut detail = format!("Open transactions on: {names}.");
    if any_aborted {
        let aborted = join_names(
            transactions
                .iter()
                .filter(|transaction| transaction.aborted)
                .map(|transaction| &transaction.connection_name),
        );
        detail.push_str(&format!(
            " Failed transactions can only be rolled back: {aborted}."
        ));
    }
    let labels = if any_aborted {
        vec!["Rollback all", "Cancel"]
    } else {
        vec!["Commit all", "Rollback all", "Cancel"]
    };

    Some(QuitPrompt {
        title,
        detail,
        labels,
    })
}

/// Maps the index of the button the user chose. Out-of-range answers cancel the quit.
pub(crate) fn quit_choice(any_aborted: bool, answer: usize) -> QuitChoice {
    match (any_aborted, answer) {
        (false, 0) => QuitChoice::CommitAll,
        (false, 1) | (true, 0) => QuitChoice::RollbackAll,
        _ => QuitChoice::Cancel,
    }
}

fn join_names<'a>(names: impl Iterator<Item = &'a String>) -> String {
    names.map(String::as_str).collect::<Vec<_>>().join(", ")
}

struct OpenTransaction {
    connection_name: String,
    aborted: bool,
    session: Arc<dyn DatabaseSession>,
    panel: Entity<ConnectionPanel>,
}

/// Asks what to do with every open user transaction before the windows are closed. Returns
/// `false` when the quit must not proceed: the user cancelled, or a commit or rollback failed.
///
/// `workspace_windows` must list the active window first, because the prompt goes there.
pub async fn resolve_open_transactions_before_quit(
    workspace_windows: &[WindowHandle<MultiWorkspace>],
    cx: &mut AsyncApp,
) -> bool {
    let open = cx.update(|cx| open_transactions(workspace_windows, cx));
    let states: Vec<TransactionState> = open
        .iter()
        .map(|transaction| TransactionState {
            connection_name: transaction.connection_name.clone(),
            aborted: transaction.aborted,
        })
        .collect();
    let Some(prompt) = quit_prompt(&states) else {
        return true;
    };
    let any_aborted = states.iter().any(|transaction| transaction.aborted);

    let Some(window) = workspace_windows.first() else {
        return false;
    };
    let answer = window
        .update(cx, |_, window, cx| {
            window.prompt(
                PromptLevel::Warning,
                &prompt.title,
                Some(&prompt.detail),
                prompt.labels.as_slice(),
                cx,
            )
        })
        .ok();
    let answer = match answer {
        Some(answer) => answer.await.ok(),
        None => None,
    };
    let choice = match answer {
        Some(index) => quit_choice(any_aborted, index),
        None => QuitChoice::Cancel,
    };
    if choice == QuitChoice::Cancel {
        return false;
    }

    let commit = choice == QuitChoice::CommitAll;
    let sessions: Vec<(String, Arc<dyn DatabaseSession>)> = open
        .iter()
        .map(|transaction| {
            (
                transaction.connection_name.clone(),
                transaction.session.clone(),
            )
        })
        .collect();
    let outcome = cx
        .background_executor()
        .spawn(async move {
            for (index, (name, session)) in sessions.into_iter().enumerate() {
                let result = if commit {
                    session.commit().await
                } else {
                    session.rollback().await
                };
                if let Err(error) = result {
                    return Err((index, name, error));
                }
            }
            Ok(())
        })
        .await;

    match outcome {
        Ok(()) => {
            for transaction in &open {
                transaction.panel.update(cx, |_, cx| cx.notify());
            }
            true
        }
        Err((index, name, error)) => {
            report_failure(&open, index, &name, &error, cx);
            false
        }
    }
}

fn report_failure(
    open: &[OpenTransaction],
    index: usize,
    name: &str,
    error: &QueryError,
    cx: &mut AsyncApp,
) {
    let message = format!("Could not end the transaction on {name}: {error}. The app stays open.");
    let Some(transaction) = open.get(index) else {
        tracing::error!(%message, "quit blocked by a transaction error");
        return;
    };
    transaction
        .panel
        .update(cx, |panel, cx| panel.report_error(message, cx));
}

fn open_transactions(
    windows: &[WindowHandle<MultiWorkspace>],
    cx: &gpui::App,
) -> Vec<OpenTransaction> {
    let mut open = Vec::new();
    for window in windows {
        let Ok(panels) = window.read_with(cx, |multi_workspace, cx| {
            multi_workspace
                .workspaces()
                .filter_map(|workspace| workspace.read(cx).panel::<ConnectionPanel>(cx))
                .collect::<Vec<_>>()
        }) else {
            continue;
        };
        for panel in panels {
            let panel_state = panel.read(cx);
            for connection_id in panel_state.connected_ids() {
                let Some(session) = panel_state.session(connection_id) else {
                    continue;
                };
                if !session.in_transaction() {
                    continue;
                }
                let connection_name = panel_state
                    .profile(connection_id)
                    .map(|profile| profile.name.clone())
                    .unwrap_or_default();
                open.push(OpenTransaction {
                    connection_name,
                    aborted: session.transaction_aborted(),
                    session,
                    panel: panel.clone(),
                });
            }
        }
    }
    open
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(name: &str, aborted: bool) -> TransactionState {
        TransactionState {
            connection_name: name.to_string(),
            aborted,
        }
    }

    #[test]
    fn quit_proceeds_without_prompt_when_no_transaction_is_open() {
        assert_eq!(quit_prompt(&[]), None);
    }

    #[test]
    fn one_open_transaction_prompts_with_its_name_and_commit_all() {
        let prompt = quit_prompt(&[open("orders-dev", false)]).expect("a prompt");

        assert_eq!(prompt.title, "1 connection has an open transaction");
        assert!(prompt.detail.contains("orders-dev"), "{}", prompt.detail);
        assert_eq!(prompt.labels, vec!["Commit all", "Rollback all", "Cancel"]);
    }

    #[test]
    fn several_open_transactions_are_all_named() {
        let prompt =
            quit_prompt(&[open("orders-dev", false), open("billing", false)]).expect("a prompt");

        assert_eq!(prompt.title, "2 connections have open transactions");
        assert!(
            prompt.detail.contains("orders-dev, billing"),
            "{}",
            prompt.detail
        );
    }

    #[test]
    fn aborted_transaction_offers_rollback_all_without_commit_all() {
        let prompt = quit_prompt(&[open("orders-dev", true)]).expect("a prompt");

        assert_eq!(prompt.labels, vec!["Rollback all", "Cancel"]);
        assert!(
            prompt
                .detail
                .contains("can only be rolled back: orders-dev")
        );
    }

    #[test]
    fn one_aborted_among_healthy_transactions_removes_commit_all_everywhere() {
        let prompt =
            quit_prompt(&[open("orders-dev", false), open("billing", true)]).expect("a prompt");

        assert_eq!(prompt.labels, vec!["Rollback all", "Cancel"]);
        assert!(prompt.detail.contains("can only be rolled back: billing"));
        assert!(!prompt.detail.contains("rolled back: orders-dev"));
    }

    #[test]
    fn answers_map_to_choices_for_each_button_layout() {
        assert_eq!(quit_choice(false, 0), QuitChoice::CommitAll);
        assert_eq!(quit_choice(false, 1), QuitChoice::RollbackAll);
        assert_eq!(quit_choice(false, 2), QuitChoice::Cancel);
        assert_eq!(quit_choice(true, 0), QuitChoice::RollbackAll);
        assert_eq!(quit_choice(true, 1), QuitChoice::Cancel);
    }

    #[test]
    fn out_of_range_answer_cancels_the_quit() {
        assert_eq!(quit_choice(false, 7), QuitChoice::Cancel);
        assert_eq!(quit_choice(true, 2), QuitChoice::Cancel);
    }
}
