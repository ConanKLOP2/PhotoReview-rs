//! Rust-only (no C# counterpart): the "General" page plus the Appearance combo.
//!
//! The C# General page (`general::GeneralSettingsPage`) has a golden dump synced from C#, so it must not change. This wrapper delegates every call to it and
//! appends ONE group at the END of the page (the place that disturbs the existing layout and control ids least: every id the C# page allocates is the same):
//! a combo with the four appearance choices (iOS follow Windows, iOS light, iOS dark, Classic dark).
//!
//! The choice is not part of the settings JSON (`SettingsFormState` is untouched): it is applied LIVE when the combo changes (active theme set,
//! `appearance.json` written, every window repainted), kept by Save/Apply (`on_saved`), and put back when the window closes without a successful Save
//! (`on_closed`), which is how Cancel restores the previous theme.
//!
//! The text of the labels comes from `pr_app::theme::texts` (no catalog keys yet; see the upstream request of the theme work).

use std::cell::Cell;
use std::rc::Rc;

use pr_app::misc::app_log::AppLog;
use pr_app::presenters::settings_form_state::{SettingsFocusField, SettingsFormState};
use pr_app::theme::texts::{self, AppearanceText};
use pr_app::theme::{self, ThemeChoice};
use pr_core::app_paths::AppPaths;

use super::general::GeneralSettingsPage;
use crate::dialogs::settings::builder::inputs::SettingsPageBuilder;
use crate::dialogs::settings::context::SettingsPageContext;
use crate::dialogs::settings::page_view::{PageContextSlot, SettingsPageView, text_fn};
use crate::win32::control_constants::CBN_SELCHANGE;

/// What the page does to the application when the choice changes (production: [`LiveAppearance`]; tests: a recorder).
pub trait AppearanceApplier {
    /// Makes `choice` the active appearance everywhere (theme, file, windows).
    fn apply(&self, choice: ThemeChoice);
    /// The choice in force now.
    fn current(&self) -> ThemeChoice;
}

/// Production [`AppearanceApplier`]: `appearance::apply_and_save` for the real app paths, then a repaint of every window of the thread. A failed write is
/// logged without the path and does not undo the live change.
#[derive(Debug)]
pub struct LiveAppearance {
    paths: AppPaths,
}

impl LiveAppearance {
    /// For the real app paths (`AppPaths::from_environment`).
    pub fn new() -> Self {
        Self {
            paths: AppPaths::from_environment(),
        }
    }
}

impl Default for LiveAppearance {
    fn default() -> Self {
        Self::new()
    }
}

impl AppearanceApplier for LiveAppearance {
    fn apply(&self, choice: ThemeChoice) {
        let (_, saved) = crate::appearance::apply_and_save(&self.paths, choice);
        if let Err(error) = saved {
            AppLog::global().warn(&format!("Could not save the appearance choice ({:?})", error.kind()));
        }
        crate::appearance::repaint_all_windows();
    }

    fn current(&self) -> ThemeChoice {
        theme::current_choice()
    }
}

/// The ids this page adds (the C# page's ids are in `GeneralSettingsPage::ids`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AppearanceIds {
    /// The group box.
    pub group: i32,
    /// The combo (its label is the id before it).
    pub combo: i32,
}

/// The "General" page with the Appearance group.
pub struct GeneralAppearancePage {
    inner: Box<dyn SettingsPageView>,
    context: PageContextSlot,
    ids: AppearanceIds,
    applier: Rc<dyn AppearanceApplier>,
    /// The choice shown and applied now.
    selected: Cell<ThemeChoice>,
    /// The choice that Save/Apply (or the window opening) made permanent; what a close without Save goes back to.
    committed: Cell<ThemeChoice>,
}

impl std::fmt::Debug for GeneralAppearancePage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeneralAppearancePage")
            .field("ids", &self.ids)
            .field("selected", &self.selected.get())
            .field("committed", &self.committed.get())
            .finish_non_exhaustive()
    }
}

impl Default for GeneralAppearancePage {
    fn default() -> Self {
        Self::new()
    }
}

impl GeneralAppearancePage {
    /// The real general page and [`LiveAppearance`].
    pub fn new() -> Self {
        Self::wrap(Box::new(GeneralSettingsPage::new()), Rc::new(LiveAppearance::new()))
    }

    /// Tests: the general page and the applier are the caller's.
    pub fn with_parts(inner: GeneralSettingsPage, applier: Rc<dyn AppearanceApplier>) -> Self {
        Self::wrap(Box::new(inner), applier)
    }

    /// Wraps any page that is the "General" page (the dialog passes the page of the catalog or of its options).
    pub fn wrap(inner: Box<dyn SettingsPageView>, applier: Rc<dyn AppearanceApplier>) -> Self {
        let current = applier.current();
        Self {
            inner,
            context: PageContextSlot::new(),
            ids: AppearanceIds::default(),
            applier,
            selected: Cell::new(current),
            committed: Cell::new(current),
        }
    }

    /// The ids of the added group.
    pub fn appearance_ids(&self) -> AppearanceIds {
        self.ids
    }

    /// The choice shown now.
    pub fn selected(&self) -> ThemeChoice {
        self.selected.get()
    }

    /// The choice a close without Save goes back to.
    pub fn committed(&self) -> ThemeChoice {
        self.committed.get()
    }

    /// The combo selection changed to `index`: applies the choice live (an out-of-range index or an unchanged choice does nothing).
    pub fn select_index(&self, index: i32) {
        let Some(choice) = usize::try_from(index).ok().and_then(ThemeChoice::from_index) else {
            return;
        };
        if choice != self.selected.get() {
            self.selected.set(choice);
            self.applier.apply(choice);
        }
    }

    /// Back to the committed choice when the live one differs (the window closes without a successful Save).
    pub fn restore_committed(&self) {
        let committed = self.committed.get();
        if self.selected.get() != committed {
            self.selected.set(committed);
            self.applier.apply(committed);
        }
    }
}

impl SettingsPageView for GeneralAppearancePage {
    fn key(&self) -> &str {
        self.inner.key()
    }

    fn title(&self) -> String {
        self.inner.title()
    }

    /// The C# page first (its ids and element order are unchanged), then the Appearance group.
    fn declare(&mut self, page: &mut SettingsPageBuilder) {
        self.inner.declare(page);
        let mut combo = 0;
        let group = page.group(text_fn(|| texts::text(AppearanceText::Label).to_owned()), |g| {
            let items = ThemeChoice::ALL
                .into_iter()
                .map(|choice| text_fn(move || texts::text(AppearanceText::Choice(choice)).to_owned()))
                .collect();
            combo = g
                .combo(
                    text_fn(|| texts::text(AppearanceText::Label).to_owned()),
                    Some(items),
                    0,
                )
                .control;
        });
        self.ids = AppearanceIds { group, combo };
    }

    /// The C# attach, then the combo shows the choice in force (which is also what Cancel returns to).
    fn attach(&mut self, context: SettingsPageContext) {
        self.inner.attach(context.clone());
        self.context.attach(context);
        let current = self.applier.current();
        self.selected.set(current);
        self.committed.set(current);
        let index = i32::try_from(current.index()).unwrap_or(0);
        self.context.context().set_combo_index(self.ids.combo, index);
    }

    fn load(&mut self, state: &SettingsFormState) {
        self.inner.load(state);
    }

    fn collect(&mut self, state: &mut SettingsFormState) {
        self.inner.collect(state);
    }

    fn on_command(&mut self, id: i32, notification: u32) -> bool {
        if id != 0 && id == self.ids.combo {
            if i32::try_from(notification).ok() == Some(CBN_SELCHANGE) {
                let index = self.context.context().combo_index(self.ids.combo);
                self.select_index(index);
            }
            return true;
        }
        self.inner.on_command(id, notification)
    }

    fn on_scroll(&mut self, id: i32) {
        self.inner.on_scroll(id);
    }

    fn on_language_changed(&mut self) {
        self.inner.on_language_changed();
    }

    fn focus_target(&self, field: SettingsFocusField) -> Option<i32> {
        self.inner.focus_target(field)
    }

    fn focus_external_editor(&mut self) -> bool {
        self.inner.focus_external_editor()
    }

    fn on_saved(&mut self) {
        self.inner.on_saved();
        self.committed.set(self.selected.get());
    }

    fn on_closed(&mut self) {
        self.inner.on_closed();
        self.restore_committed();
    }

    fn on_activated(&mut self) {
        self.inner.on_activated();
    }
}
