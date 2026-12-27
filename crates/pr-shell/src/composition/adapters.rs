//! Small adapters between the shell host services (`Rc`, UI thread) and the traits the view model and the graph take. No behaviour of their own: every method forwards.
//! Rust's orphan rule forbids `impl DialogService for Rc<Win32DialogService>`, so each service gets a one-field newtype. `Arc::new(SharedDialogService(..))` holds an `Rc`
//! (`clippy::arc_with_non_send_sync`): the view model and every coordinator that holds the `Arc` live on the UI thread only (`MainViewModel` is `!Send`).
//! C# source: none; `Lazy*` stand for the lazy container lookups and `LocalizedFormat` for the `FormatContext` built from `Localizer.Current` (baseline `d92d6aae`).

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use pr_app::coordinators::sink_callbacks::{MainViewModelSinkCallbacks, PresentationSinkFactory};
use pr_app::coordinators::traits::IPresentationSink;
use pr_app::services::contracts::ClipboardService;
use pr_app::services::prewarm::PrewarmPreviews;
use pr_app::viewmodels::format::context::FormatContext;
use pr_app::viewmodels::main::FormatContextSource;
use pr_core::abstractions::{
    BatchReviewItem, DialogService, FormLogic, FormValues, Log, RenamePromptRequest, SettingsTarget, SkippedEntry,
};
use pr_core::edit::export_settings::{ExportDialogRequest, ExportDialogResult};
use pr_core::model::enums::DecoderBackend;
use pr_core::settings::external_editors::ExternalEditor;
use pr_core::time::DateTimeUtc;
use pr_imaging::cache_key::{CacheKeyError, ImageCacheKey};
use pr_imaging::decode_types::DecodeBox;
use pr_imaging::decode_types::{DecodeRequest, DecodedImageView, ImageInfo};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder, ImageDecoderFactory};
use pr_imaging::service::PreviewError;
use pr_imaging::service::handle::PreviewHandle;
use pr_l10n::localizer::{Localizer, number_culture};
use pr_platform_win::culture::{WindowsDateText, utc_to_local};
use pr_platform_win::dialogs::dialog_service::Win32DialogService;
use pr_platform_win::shell_startup::locale::group_separator;
use pr_platform_win::shell_viewing::presentation_sink::{SinkCallbacks, Win32PresentationSinkFactory};

use super::registry::{RegistryError, SharedServices};

/// `IDialogService` of the shell as the `Arc<dyn DialogService>` the view model and its coordinators take. Every method forwards to the `Win32DialogService`.
pub struct SharedDialogService(pub Rc<Win32DialogService>);

impl std::fmt::Debug for SharedDialogService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedDialogService").finish_non_exhaustive()
    }
}

impl DialogService for SharedDialogService {
    fn show_export_options(&self, request: &ExportDialogRequest) -> Option<ExportDialogResult> {
        self.0.show_export_options(request)
    }

    fn show_form(&self, title: &str, logic: Rc<dyn FormLogic>) -> Option<FormValues> {
        self.0.show_form(title, logic)
    }

    fn show_confirmation(&self, title: &str, message: &str) -> bool {
        self.0.show_confirmation(title, message)
    }

    fn show_message(&self, title: &str, message: &str) {
        self.0.show_message(title, message);
    }

    fn show_error(&self, title: &str, message: &str) {
        self.0.show_error(title, message);
    }

    fn pick_folder(&self, initial_folder: Option<&Path>) -> Option<PathBuf> {
        self.0.pick_folder(initial_folder)
    }

    fn pick_file(&self, title: &str, extension: &str) -> Option<PathBuf> {
        self.0.pick_file(title, extension)
    }

    fn show_batch_review(&self, items: &[BatchReviewItem]) -> bool {
        self.0.show_batch_review(items)
    }

    fn show_recovery(&self) {
        self.0.show_recovery();
    }

    fn show_diagnostics(&self) {
        self.0.show_diagnostics();
    }

    fn show_settings(&self) -> bool {
        self.0.show_settings()
    }

    /// MUST forward (the trait default would drop `target`, e.g. `ExternalEditor`).
    fn show_settings_at(&self, target: SettingsTarget) -> bool {
        self.0.show_settings_at(target)
    }

    fn show_benchmark(&self, folder: Option<&Path>) {
        self.0.show_benchmark(folder);
    }

    fn show_skipped_files(&self, entries: &[SkippedEntry]) {
        self.0.show_skipped_files(entries);
    }

    /// MUST forward: the trait default answers `None` and would hide the editor prompts and the rename box.
    fn prompt_add_external_editor(&self, initial_folder: Option<&Path>) -> Option<ExternalEditor> {
        self.0.prompt_add_external_editor(initial_folder)
    }

    fn prompt_default_external_editor(&self, editors: &[ExternalEditor], current_id: Option<&str>) -> Option<String> {
        self.0.prompt_default_external_editor(editors, current_id)
    }

    fn prompt_rename(&self, request: &RenamePromptRequest) -> Option<String> {
        self.0.prompt_rename(request)
    }

    fn prompt_text(&self, title: &str, label: &str, initial: &str) -> Option<String> {
        self.0.prompt_text(title, label, initial)
    }

    fn prompt_text_allow_empty(&self, title: &str, label: &str, initial: &str) -> Option<String> {
        self.0.prompt_text_allow_empty(title, label, initial)
    }
}

/// `IClipboardService` of the shell as a `Box<dyn ClipboardService>` (`MainViewModelDeps::clipboard`). The shared `Rc` stays with `ShellServices` (the Recovery and Diagnostics
/// dialogs use the same object).
pub struct SharedClipboard(pub Rc<dyn ClipboardService>);

impl std::fmt::Debug for SharedClipboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedClipboard").finish_non_exhaustive()
    }
}

impl ClipboardService for SharedClipboard {
    fn try_set_text(&self, text: &str) -> bool {
        self.0.try_set_text(text)
    }
}

/// `Win32PresentationSinkFactory` as the composition contract `PresentationSinkFactory`: `create(callbacks)` moves the five closures of `MainViewModelSinkCallbacks` field by field
/// into `SinkCallbacks` and calls `Win32PresentationSinkFactory::create`. Deleted once `pr-platform-win` implements the trait itself.
pub struct Win32SinkFactoryAdapter(pub Rc<Win32PresentationSinkFactory>);

impl std::fmt::Debug for Win32SinkFactoryAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Win32SinkFactoryAdapter").finish_non_exhaustive()
    }
}

impl PresentationSinkFactory for Win32SinkFactoryAdapter {
    fn create(&self, callbacks: MainViewModelSinkCallbacks) -> Box<dyn IPresentationSink> {
        let MainViewModelSinkCallbacks {
            set_current_image,
            set_status_text,
            apply_initial_view_mode,
            on_presented,
            take_viewer_zoom_change,
        } = callbacks;
        self.0.create(SinkCallbacks {
            set_current_image,
            set_status_text,
            apply_initial_view_mode,
            on_presented,
            take_viewer_zoom_change,
        })
    }
}

/// The preview service as the prewarm seam, resolved on first use: the graph is built BEFORE the settings worker runs and the service captures cache sizes from the settings at construction.
/// A registry `Err` is a composition defect: logged, then `current_cache_key` answers `Err(CacheKeyError::SourceNoLongerExists { full_name: full_path })` (the early decode ends silently);
/// `start_viewer_preview` only gets keys this wrapper gave out, so its `Err` branch answers `PreviewHandle::failed(PreviewError::Spawn(..))` instead of panicking.
pub struct LazyPrewarmPreviews {
    services: SharedServices,
}

impl std::fmt::Debug for LazyPrewarmPreviews {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LazyPrewarmPreviews").finish_non_exhaustive()
    }
}

impl LazyPrewarmPreviews {
    /// A lazy view over `services`; builds nothing.
    pub fn new(services: SharedServices) -> Self {
        Self { services }
    }
}

impl PrewarmPreviews for LazyPrewarmPreviews {
    fn current_cache_key(
        &self,
        full_path: &str,
        target_box: Option<DecodeBox>,
    ) -> Result<ImageCacheKey, CacheKeyError> {
        match self.services.preview_service() {
            Ok(service) => PrewarmPreviews::current_cache_key(service.as_ref(), full_path, target_box),
            Err(error) => {
                self.services.log().error(
                    "Prewarm: the preview service could not be created, so the early decode is skipped",
                    Some(&error),
                );
                Err(CacheKeyError::SourceNoLongerExists {
                    full_name: full_path.to_owned(),
                })
            }
        }
    }

    fn start_viewer_preview(&self, full_path: &str, key: &ImageCacheKey) -> PreviewHandle {
        match self.services.preview_service() {
            Ok(service) => PrewarmPreviews::start_viewer_preview(service.as_ref(), full_path, key),
            // Unreachable by contract (`key` came from `current_cache_key`, which only answers `Ok` after the service was built), but a panic here is a
            // user-path panic: log it and answer an already-failed handle; the prewarm treats it like any failed preview.
            Err(error) => {
                self.services.log().error(
                    "Prewarm: the preview service could not be created, so the viewer preview is skipped",
                    Some(&error),
                );
                PreviewHandle::failed(PreviewError::Spawn(Arc::new(std::io::Error::other(error.to_string()))))
            }
        }
    }
}

/// The decoder factory as the `Option<Arc<dyn ImageDecoderFactory>>` of `DialogServices::decoder_factory`, resolved when the Settings window opens: the real factory reads the settings,
/// so it must not be built before they are loaded. A registry `Err` (only a failing `SourceBytesCache::new`) is logged and answered with an [`UnavailableDecoderFactory`].
pub struct LazyDecoderFactory {
    services: SharedServices,
}

impl std::fmt::Debug for LazyDecoderFactory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LazyDecoderFactory").finish_non_exhaustive()
    }
}

impl LazyDecoderFactory {
    /// A lazy view over `services`; builds nothing.
    pub fn new(services: SharedServices) -> Self {
        Self { services }
    }

    /// The real factory (the registry builds it once). A registry `Err` is logged once per call and answered with [`UnavailableDecoderFactory`]: Settings shows every
    /// backend as unregistered and a decode fails with a typed error instead of a panic on the UI thread.
    fn resolve(&self) -> Arc<dyn ImageDecoderFactory> {
        factory_or_unavailable(self.services.decoder_factory(), self.services.log().as_ref())
    }
}

/// `result` when it is `Ok`; else the error is logged (`log.error`) and the answer is an [`UnavailableDecoderFactory`] carrying the error text.
pub fn factory_or_unavailable(
    result: Result<Arc<dyn ImageDecoderFactory>, RegistryError>,
    log: &dyn Log,
) -> Arc<dyn ImageDecoderFactory> {
    match result {
        Ok(factory) => factory,
        Err(error) => {
            log.error("The decoder factory could not be created", Some(&error));
            Arc::new(UnavailableDecoderFactory {
                message: error.to_string(),
            })
        }
    }
}

/// The factory used when the real one could not be built: no backend is registered and every decoder fails with `DecodeError::NotSupported` (the error text of the registry).
#[derive(Debug)]
pub struct UnavailableDecoderFactory {
    message: String,
}

impl ImageDecoderFactory for UnavailableDecoderFactory {
    fn create(&self, _backend: DecoderBackend) -> Arc<dyn ImageDecoder> {
        Arc::new(UnavailableDecoder {
            message: self.message.clone(),
        })
    }

    fn is_registered(&self, _backend: DecoderBackend) -> bool {
        false
    }
}

struct UnavailableDecoder {
    message: String,
}

impl UnavailableDecoder {
    fn error(&self) -> DecodeError {
        DecodeError::NotSupported {
            message: self.message.clone(),
            user_text: None,
            inner_hresult: None,
        }
    }
}

impl ImageDecoder for UnavailableDecoder {
    fn decode(&self, _request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        Err(self.error())
    }

    fn read_info(&self, _path: &str) -> Result<ImageInfo, DecodeError> {
        Err(self.error())
    }
}

impl ImageDecoderFactory for LazyDecoderFactory {
    fn create(&self, backend: DecoderBackend) -> Arc<dyn ImageDecoder> {
        self.resolve().create(backend)
    }

    fn is_registered(&self, backend: DecoderBackend) -> bool {
        self.resolve().is_registered(backend)
    }
}

/// Production `FormatContextSource` of `MainViewModelDeps::format`: the display texts of the CURRENT language, evaluated on every call (a language switch applies at once).
/// `group_separator` is read ONCE by `new` (the user locale cannot change under a running process in a way the C# `CurrentCulture` would follow either).
pub struct LocalizedFormat {
    group_separator: String,
}

impl std::fmt::Debug for LocalizedFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalizedFormat").finish_non_exhaustive()
    }
}

impl LocalizedFormat {
    /// Reads the group separator of the user locale.
    pub fn new() -> Self {
        Self {
            group_separator: group_separator(),
        }
    }

    /// For tests: a fixed separator (no Win32 call).
    pub fn with_group_separator(group_separator: String) -> Self {
        Self { group_separator }
    }
}

impl Default for LocalizedFormat {
    fn default() -> Self {
        Self::new()
    }
}

impl FormatContextSource for LocalizedFormat {
    fn with_context(&self, run: &mut dyn FnMut(&FormatContext<'_>)) {
        let localizer = Localizer::current();
        let numbers = number_culture();
        let context = FormatContext {
            texts: &localizer,
            numbers: &numbers,
            group_separator: &self.group_separator,
            dates: &WindowsDateText,
        };
        run(&context);
    }

    fn to_local_time(&self, utc: DateTimeUtc) -> DateTimeUtc {
        utc_to_local(utc)
    }
}
