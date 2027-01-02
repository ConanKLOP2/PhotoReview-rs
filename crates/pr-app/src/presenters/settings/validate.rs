//! Port of `PhotoReview.App.Shared/Presenters/SettingsPresenter.cs`, second half: `TrySave` (lines 124 to 179) and the live shortcut-conflict preview (lines 181 to 205).
//! Contract: `contracts/W8-10d.md`. Synchronous and UI-thread only: the store write is a blocking call, exactly as in C#.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, PoisonError};

use pr_core::settings::app_settings::AppSettings;
use pr_core::settings::normalizer::SettingsValidator;
use pr_core::settings::shortcuts::{ReviewAction, ShortcutMappings, canonicalize};
use pr_core::text::{eq_ignore_case, ignore_case_key};

use super::load::SettingsPresenter;
use super::shortcuts::shadowed_keys;
use crate::localization::cull_texts;
use crate::localization::language_options::{LanguageOption, to_setting};
use crate::localization::settings_texts;
use crate::menus::builder::shortcut_box_label;
use crate::misc::app_log::AppLog;
use crate::presenters::action_list_json::deserialize;
use crate::presenters::action_profiles::find_destination_problem;
use crate::presenters::settings_field_map::{
    FieldContext, bindings, read_shortcuts, shortcut_properties, shortcut_text,
};
use crate::presenters::settings_form_state::{
    SettingsFocusField, SettingsFormState, SettingsSaveOutcome, SettingsSaveResult,
};
use crate::services::shortcut_key_name::{KeyIdNameValidator, try_parse};

impl SettingsPresenter {
    /// C# `TrySave(state)`: validates `state`, writes it into the working copy, persists it and applies the language switch. Nothing is persisted unless the result is `Saved`.
    /// Steps in order: mandatory then optional shortcuts, every `bindings()` row, store shortcut validation, action destinations, language, `store.save`, language switch. Each `Invalid` ends the call; rows already written stay written (NOT atomic).
    /// On `Ok(saved)` the working copy becomes `(*saved).clone()`: C# `Persist` canonicalizes shortcuts and stamps `ConfigVersion` on the same object, Rust `save` takes ownership. Any `SettingsSaveError` gives `SaveFailed`.
    pub fn try_save(&mut self, state: &SettingsFormState, ctx: &FieldContext<'_>) -> SettingsSaveResult {
        let log = AppLog::global();
        log.info("Settings save requested");
        // A refused shortcut names the key (same text as the live duplicate warning) and moves focus to its box, which activates the Shortcuts page. C# showed only the generic text.
        let required_message = |presenter: &mut Self| {
            let (message, focus) = presenter.shortcut_refusal(state);
            SettingsSaveResult {
                outcome: SettingsSaveOutcome::Invalid,
                message: Some(message.unwrap_or_else(|| ctx.texts.get("dialog.settingsInvalid.shortcuts"))),
                focus,
            }
        };
        let required: Vec<&str> = shortcut_properties()
            .iter()
            .filter(|property| !ShortcutMappings::is_optional(property))
            .map(|property| shortcut_text(state, property))
            .collect();
        let canonical_keys: BTreeSet<String> = required
            .iter()
            .map(|text| ignore_case_key(&canonicalize(Some(text))))
            .collect();
        if required.iter().any(|text| try_parse(Some(text)).is_none()) || canonical_keys.len() != required.len() {
            return required_message(self);
        }
        // Optional shortcuts may be empty (= feature disabled); non-empty ones still have to be a real key name.
        let optional_junk = shortcut_properties()
            .iter()
            .filter(|property| ShortcutMappings::is_optional(property))
            .map(|property| shortcut_text(state, property))
            .any(|text| !text.trim().is_empty() && try_parse(Some(text)).is_none());
        if optional_junk {
            return required_message(self);
        }

        for binding in bindings() {
            if let Some(error) = (binding.apply)(state, &mut self.settings, ctx) {
                return Self::invalid(error.message, error.focus);
            }
        }

        let current = self.settings.clone();
        if let Some(message) = self.validate_shortcuts(&current) {
            return Self::invalid(message, SettingsFocusField::None);
        }
        // Destinations typed in the raw actions JSON get the same check as the Action Profiles editor.
        if let Some(problem) = find_destination_problem(&self.settings.actions, ctx.texts) {
            return Self::invalid(problem, SettingsFocusField::None);
        }
        if self.localization.is_some() {
            let selected = state.selected_language_code.as_ref().map(|code| LanguageOption {
                code: code.clone(),
                display_name: String::new(),
            });
            self.settings.ui_language = to_setting(selected.as_ref(), Some(&self.settings.ui_language));
        }
        let mut memory_only = false;
        if let Some(store) = &self.store {
            // A dialog built without a store (tests) has nothing to persist to; the working copy already reflects what was validated.
            match store.save(self.settings.clone()) {
                Ok(saved) => {
                    self.settings = (*saved).clone();
                    memory_only = store.is_read_only();
                }
                Err(error) => {
                    log.error("Settings save failed", Some(&error));
                    return SettingsSaveResult {
                        outcome: SettingsSaveOutcome::SaveFailed,
                        message: Some(error.to_string()),
                        focus: SettingsFocusField::None,
                    };
                }
            }
        }
        log.info("Settings saved");
        // The new language applies live (UI thread); every localized text follows the switch.
        if let Some(localization) = &self.localization {
            let mut service = localization.lock().unwrap_or_else(PoisonError::into_inner);
            if !eq_ignore_case(service.requested_language(), &self.settings.ui_language) {
                service.switch(Some(&self.settings.ui_language));
            }
        }
        SettingsSaveResult {
            message: memory_only.then(|| settings_texts::session_only(ctx.texts.code())),
            ..SettingsSaveResult::saved()
        }
    }

    /// The first refused shortcut of `state` in `ShortcutMappings::PROPERTY_NAMES` order (the order of the store validator, so the
    /// named key and the focused box agree): `(message naming it, focus on its box)`. A blank optional one is skipped; a blank mandatory
    /// or unparsable one is "invalid"; else the first key used twice. `(None, None)` when nothing is found (the caller shows the generic text).
    fn shortcut_refusal(&mut self, state: &SettingsFormState) -> (Option<String>, SettingsFocusField) {
        let mut seen: Vec<(&'static str, String)> = Vec::new();
        let mut offender: Option<&'static str> = None;
        for name in ShortcutMappings::PROPERTY_NAMES {
            if name == "MoveToFolder2" {
                continue;
            }
            let text = shortcut_text(state, name);
            if text.trim().is_empty() && ShortcutMappings::is_optional(name) {
                continue;
            }
            if try_parse(Some(text)).is_none() {
                offender = Some(name);
                break;
            }
            let key = ignore_case_key(&canonicalize(Some(text)));
            if let Some((first, _)) = seen.iter().find(|(_, other)| *other == key) {
                offender = Some(first);
                break;
            }
            seen.push((name, key));
        }
        let Some(property) = offender else {
            return (None, SettingsFocusField::None);
        };
        let mut probe = AppSettings::new(&*self.settings_texts);
        probe.shortcuts = read_shortcuts(state);
        (self.validate_shortcuts(&probe), SettingsFocusField::Shortcut(property))
    }

    /// C# private `Invalid(message, focus = None)`.
    fn invalid(message: String, focus: SettingsFocusField) -> SettingsSaveResult {
        SettingsSaveResult {
            outcome: SettingsSaveOutcome::Invalid,
            message: Some(message),
            focus,
        }
    }

    /// C# private `ValidateShortcuts(settings)`: `store.validate_shortcuts(settings)` when a store exists, else a lazily created
    /// `SettingsValidator::new(Arc::new(KeyIdNameValidator), self.settings_texts.clone())` kept in `fallback_validator`.
    /// Rust-only: the key of the duplicate message reads as in the key boxes (`shortcut_box_label`).
    fn validate_shortcuts(&mut self, settings: &AppSettings) -> Option<String> {
        match &self.store {
            Some(store) => store.validate_shortcuts_labelled(settings, &shortcut_box_label),
            None => {
                let texts = Arc::clone(&self.settings_texts);
                self.fallback_validator
                    .get_or_insert_with(|| SettingsValidator::new(Arc::new(KeyIdNameValidator), texts))
                    .validate_shortcuts_labelled(settings, &shortcut_box_label)
            }
        }
    }

    /// C# `DuplicateShortcutWarning(shortcutTexts, actionsJson)`: the live "two actions use the same key" message for the text
    /// currently typed, or `None`. Builds a probe `AppSettings::new(&*self.settings_texts)` whose `shortcuts` are
    /// `settings_field_map::read_shortcuts(&form)` (a `SettingsFormState::default()` whose `shortcut_texts` are a COPY of the argument,
    /// NOT canonicalized) and whose `actions` are `parsed_actions_for_probe(actions_json)`, then `validate_shortcuts(&probe)`. Runs on
    /// every keystroke, never throws: broken actions JSON means no actions.
    pub fn duplicate_shortcut_warning(
        &mut self,
        shortcut_texts: &BTreeMap<String, String>,
        actions_json: &str,
    ) -> Option<String> {
        let mut form = SettingsFormState::default();
        for (property, text) in shortcut_texts {
            form.shortcut_texts.insert(property.clone(), text.clone());
        }
        let mut probe = AppSettings::new(&*self.settings_texts);
        probe.shortcuts = read_shortcuts(&form);
        probe.actions = self.parsed_actions_for_probe(actions_json);
        self.validate_shortcuts(&probe)
    }

    /// Rust-only: the note of the Shortcuts page about keys that turn a built-in feature off
    /// ([`shadowed_keys`]). A note only: it never blocks Save.
    pub fn shadowed_key_note(
        &mut self,
        shortcut_texts: &BTreeMap<String, String>,
        actions_json: &str,
        language_code: &str,
    ) -> Option<String> {
        let mut form = SettingsFormState::default();
        for (property, text) in shortcut_texts {
            form.shortcut_texts.insert(property.clone(), text.clone());
        }
        let actions = self.parsed_actions_for_probe(actions_json);
        let list: Vec<String> = shadowed_keys(&read_shortcuts(&form), &actions)
            .into_iter()
            .map(|(key, feature)| {
                let feature = cull_texts::fixed_feature(language_code, feature);
                format!("{} ({feature})", shortcut_box_label(&key))
            })
            .collect();
        (!list.is_empty()).then(|| cull_texts::shadowed_keys(language_code, &list.join(", ")))
    }

    /// C# private `ParsedActionsForProbe(text)`: the cached list when `text` equals the cached text (compared as a string), else
    /// `action_list_json::deserialize(text, &settings_texts.action_default_name(2))`; an `Err` gives an EMPTY list; either way the
    /// cache (text and list) is replaced, so a broken text is not re-parsed on the next keystroke either.
    fn parsed_actions_for_probe(&mut self, text: &str) -> Vec<ReviewAction> {
        if self.cached_probe_actions_json.as_deref() == Some(text) {
            return self.cached_probe_actions.clone();
        }
        // Invalid JSON while typing: Save's own check reports that separately.
        self.cached_probe_actions = deserialize(text, &self.settings_texts.action_default_name(2)).unwrap_or_default();
        self.cached_probe_actions_json = Some(text.to_owned());
        self.cached_probe_actions.clone()
    }
}
