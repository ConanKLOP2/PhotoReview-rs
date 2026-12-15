//! Port of `PhotoReview.Shell.Win32/Dialogs/SettingsUi/SettingsPageBuilder.cs`, split at class boundaries:
//! - [`rows`] (C# lines 1-74 and 124-201 and 203-240): `SettingsRow`, `SettingsSliderRow`, `ISettingsLayoutSurface`, `SettingsLayoutElement` (the base class)
//!   and the elements `SettingsRowElement`, `SettingsSliderElement`, `SettingsTextElement`, `SettingsButtonsElement`;
//! - [`groups`] (C# lines 76-122 and 242-307): `SettingsGroupElement`, `SettingsCheckElement`, `SettingsRadioElement`, `SettingsCheckFlowElement`;
//! - [`layout`] (C# lines 309-365): `SettingsKeyCell`, `SettingsKeyCellSpec`, `SettingsKeyGridElement`;
//! - [`inputs`] (C# lines 367-645): `SettingsPageBuilder` itself (the declaration API of a page).
//!
//! WP-35 GD3: a page DECLARES its controls with the builder in reading order (= Tab order) and gets their ids back; the frame creates the dialog template from
//! `items()`, measures and places the controls with the layout elements in dialog units, so long Vietnamese strings wrap instead of being cut.

pub mod groups;
pub mod inputs;
pub mod layout;
pub mod rows;
