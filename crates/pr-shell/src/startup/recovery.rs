//! Port of the thread hop of `ShellStartup.cs` `RecoverJournalAsync` (lines 571-594, baseline `d92d6aae`) and its call site (lines 383-386).
//! The reconcile runs AFTER the instance lock and the window is shown, on a worker (so the first image is not slowed), and BEFORE the message loop takes its first input. The prompt text and decision are `pr_app::startup::recovery`.

use std::rc::Rc;

use pr_app::misc::app_log::AppLog;
use pr_app::startup::crash::{UnhandledError, describe_payload};
use pr_app::startup::recovery::{notify_reconcile_failed, prompt_for_failed_entries};
use pr_app::startup::ui_hop::{HopLost, ui_hop};
use pr_core::file_actions::journal_line::JournalEntry;
use pr_core::file_actions::startup_recovery;
use pr_l10n::localizer::Localizer;

use super::state::StartupState;

impl StartupState {
    /// C# `if (!_launch.Smoke) { _ = RecoverJournalAsync(services, main); }`: does nothing for smoke. Otherwise `utc_now` is read NOW on the UI thread, the reconcile starts on its own thread and a waiter thread sends the failed entries through a `ui_hop`. With `options.journal_recovery` set (tests) the worker runs that closure instead.
    /// The hop continuation opens Recovery through a SHARED borrow of the view model (`show_recovery`, `&self`: the nested loop of the dialog must still be able to paint), NEVER through `update_view_model` (that holds `borrow_mut` for the whole modal loop). It captures a `Weak` of the state and of the window slot, never a strong `Rc<MainWindow>` (a hop whose job never runs would keep the window alive past the shutdown).
    /// A panic or a `HopLost` is logged and swallowed (C# `catch (Exception) when not OOM`). Never fails the start-up.
    pub(super) fn start_journal_recovery(self: &Rc<Self>) {
        if self.launch.smoke {
            return;
        }
        let (journal, clock, log) = {
            let graph = self.graph.borrow();
            let Some(graph) = graph.as_ref() else {
                return;
            };
            (graph.journal.clone(), graph.clock.clone(), graph.log.clone())
        };
        let Some(services) = self.services.borrow().clone() else {
            return;
        };
        let custom = self.options.borrow_mut().journal_recovery.take();
        let weak_state = Rc::downgrade(self);
        let weak_slot = Rc::downgrade(&self.main);
        let sender = ui_hop::<(Vec<JournalEntry>, Option<String>)>(self.ui.clone(), move |result| {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let (failed, reconcile_error) = result?;
                // Rust-only: a reconcile that could not run is told to the user (C# only logged it).
                if let Some(reason) = reconcile_error {
                    notify_reconcile_failed(&reason, &Localizer::current(), &*services.dialog_service);
                    return Ok(());
                }
                if failed.is_empty() || weak_state.upgrade().is_none() {
                    return Ok(());
                }
                // A shared borrow of the view model: the nested loop of the dialog must still be able to paint.
                let window = weak_slot.upgrade().and_then(|slot| slot.borrow().clone());
                let mut show_recovery = || {
                    if let Some(window) = &window {
                        window.view_model().borrow().show_recovery();
                    }
                };
                prompt_for_failed_entries(
                    &failed,
                    &Localizer::current(),
                    &*services.dialog_service,
                    &mut show_recovery,
                );
                Ok::<(), HopLost>(())
            }));
            match outcome {
                Ok(Ok(())) => {}
                Ok(Err(lost)) => {
                    AppLog::global().error(
                        "Startup journal recovery failed",
                        Some(&UnhandledError(lost.to_string())),
                    );
                }
                Err(payload) => {
                    AppLog::global().error(
                        "Startup journal recovery failed",
                        Some(&UnhandledError(describe_payload(payload.as_ref()))),
                    );
                }
            }
        });
        // `utc_now` is read NOW (UI thread) by `spawn`; with a custom reconcile (tests) the closure runs on its own worker.
        let handle = custom
            .is_none()
            .then(|| startup_recovery::spawn(journal.clone(), &*clock, Some(log.clone())));
        let _waiter = std::thread::Builder::new()
            .name("PhotoReview.JournalRecoveryWait".into())
            .spawn(move || {
                let outcome = match (handle, custom) {
                    (Some(handle), _) => {
                        let result = handle.wait_result();
                        (result.failed, result.reconcile_error)
                    }
                    (None, Some(custom)) => (custom(journal, clock, log), None),
                    (None, None) => (Vec::new(), None),
                };
                sender.send(outcome);
            });
    }
}
