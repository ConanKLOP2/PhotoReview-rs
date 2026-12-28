//! Rust-only, no C# counterpart: people in the photos. Its state, events and hooks; `features` calls them.

use std::cell::RefCell;
use std::fmt;
use std::sync::Arc;

use pr_core::abstractions::UiAction;

use super::features::FeatureEvent;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::faces::FaceFollow;
use crate::coordinators::zoom_detail::catch_job;
use crate::input::feature_keys::FeatureKey;
use crate::menus::model::MenuItemModel;

#[derive(Default)]
pub(super) struct PeopleState {
    follow: Option<Arc<FaceFollow>>,
    /// Window closes that wait for the stored faces to follow.
    close_waiters: RefCell<Vec<UiAction>>,
    /// A close has applied the moves itself once; what still fails then does not keep the window open.
    close_applied: bool,
}

impl fmt::Debug for PeopleState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PeopleState").finish_non_exhaustive()
    }
}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum PeopleEvent {
    /// The file action a window close waited for is over.
    ActionOver,
    /// The job of a window close has applied the noted moves, or failed to.
    Followed,
}

impl MainViewModel {
    /// Connect the face store: its records follow moves, renames and their undo. Once, before the first key.
    pub fn set_face_follow(&mut self, follow: Arc<FaceFollow>) {
        self.file_action_controller
            .set_face_follow(Arc::clone(&follow), Arc::clone(&self.runner));
        self.features.people.follow = Some(follow);
    }

    /// Noted moves are not applied yet and a window close has to wait for them.
    pub(super) fn faces_outstanding(&self) -> bool {
        let people = &self.features.people;
        !people.close_applied && people.follow.as_ref().is_some_and(|follow| follow.is_outstanding())
    }

    /// Keeps a window-close waiter until the stored faces have followed; `Err` gives it back when there is nothing to
    /// wait for. Under a held gate the action may still note moves, so the question is asked again once it is free.
    pub(super) fn hold_for_faces(&self, waiter: UiAction) -> Result<(), UiAction> {
        let Some(follow) = self.features.people.follow.clone() else {
            return Err(waiter);
        };
        let held = self.file_action_gate.is_held();
        if !held && !self.faces_outstanding() {
            return Err(waiter);
        }
        self.features.people.close_waiters.borrow_mut().push(waiter);
        let inbox = self.inbox.clone();
        let done = |event| MainEvent::Feature(FeatureEvent::People(event));
        if held {
            self.file_action_gate
                .when_released(Box::new(move || inbox.send(done(PeopleEvent::ActionOver))));
        } else {
            // The job of the file action is not waited for by anything: this one applies what that one has not.
            let log = Arc::clone(&self.log);
            self.runner.run(
                "face-follow",
                Box::new(move || {
                    catch_job(
                        || {
                            if let Err(error) = follow.apply() {
                                log.error(&format!("Faces did not follow a moved file: {error}"), None);
                            }
                        },
                        |text| log.error(&format!("Faces did not follow a moved file: {text}"), None),
                    );
                    inbox.send(done(PeopleEvent::Followed));
                }),
            );
        }
        Ok(())
    }

    pub(super) fn people_idle(&self) -> bool {
        true
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn people_heavy(&self) -> bool {
        false
    }

    /// Cancels the heavy job because the window closes; `people_heavy` stays true until it has cleaned up.
    pub(super) fn people_stop_job(&self) {}

    pub(super) fn people_menu(&self) -> Vec<MenuItemModel> {
        Vec::new()
    }

    pub(super) fn people_action(&mut self, _id: &str) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn people_takes(&self, _key: FeatureKey) -> bool {
        false
    }

    pub(super) fn people_key(&mut self, _key: FeatureKey) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn people_event(&mut self, event: PeopleEvent) -> ChangeSet {
        match event {
            PeopleEvent::ActionOver => {}
            PeopleEvent::Followed => self.features.people.close_applied = true,
        }
        for waiter in std::mem::take(self.features.people.close_waiters.get_mut()) {
            self.when_file_action_idle(waiter);
        }
        ChangeSet::default()
    }

    pub(super) fn people_pumped(&mut self) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn people_source_left(&mut self) {}

    pub(super) fn people_close(&mut self) {}

    /// Esc: true when this call stopped something.
    pub(super) fn people_cancel(&mut self) -> bool {
        false
    }
}
