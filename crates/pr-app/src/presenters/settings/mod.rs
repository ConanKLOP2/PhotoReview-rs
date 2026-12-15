//! `SettingsPresenter`: one C# class (`Presenters/SettingsPresenter.cs`) split over `load`, `validate`, `apply` (import/export, actions, language, Explorer, update check) and `shortcuts`.

pub mod apply;
pub mod load;
pub mod shortcuts;
pub mod validate;

pub use apply::{
    ContextMenuRow, PendingSettingsImport, SettingsExplorerRequest, SettingsImportResult, ShellIntegrationStatus,
    TranslationReloadResult, UpdateCheckCompleted, UpdateCheckDisplay, UpdateCheckJob, UpdateCheckOutcome,
};
pub use load::{SettingsPageInfo, SettingsPresenter, SettingsPresenterOptions, SharedLocalization};
