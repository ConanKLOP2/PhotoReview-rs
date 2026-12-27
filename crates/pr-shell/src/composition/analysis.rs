//! Rust-only, no C# counterpart: the real parts of the photo analysis. Connecting them reads, looks up and opens
//! nothing: the settings, the results and the key are asked for when the panel is shown, the pictures when a run starts.

use std::sync::{Arc, OnceLock};

use pr_app::coordinators::analysis::{AnalysisBackend, FileAnalysisSettings, TokenWait};
use pr_app::coordinators::develop::EditLook;
use pr_app::coordinators::reduced_picture::{ReducedPicture, ReducedPictureError, ReducedPictureSource};
use pr_app::misc::app_log::AppLog;
use pr_app::viewmodels::main::MainViewModel;
use pr_core::library::analysis_results::AnalysisResults;
use pr_core::library::analysis_spending::AnalysisSpending;
use pr_core::sync::CancelToken;
use pr_platform_win::credentials::WindowsSecretSource;
use pr_platform_win::http::WinHttpMessagesTransport;

use super::reduced_picture::ReducedPictures;
use super::registry::SharedServices;

/// [`SharedServices::reduced_pictures`] at its first use: making it builds the preview service, which needs the loaded
/// settings. A failure is not remembered.
struct LazyReducedPictures {
    services: SharedServices,
    pictures: OnceLock<Arc<ReducedPictures>>,
}

impl ReducedPictureSource for LazyReducedPictures {
    fn render(
        &self,
        photo: &str,
        held: Option<EditLook>,
        longest_side: i32,
        cancel: &CancelToken,
    ) -> Result<ReducedPicture, ReducedPictureError> {
        let pictures = match self.pictures.get() {
            Some(pictures) => pictures,
            None => {
                let built = self.services.reduced_pictures().map_err(|error| {
                    // The message may name files, so only the service is logged.
                    AppLog::global().error(&format!("analysis pictures not available: {}", error.service), None);
                    ReducedPictureError::Unreadable(error.service.to_owned())
                })?;
                self.pictures.get_or_init(|| built)
            }
        };
        pictures.render(photo, held, longest_side, cancel)
    }
}

/// Connects the photo analysis to the service, the key of this user and the files of the per-user folder.
pub fn connect_analysis(view_model: &mut MainViewModel, services: &SharedServices) {
    let file_system = services.file_system();
    view_model.set_analysis(AnalysisBackend {
        transport: Arc::new(WinHttpMessagesTransport::default()),
        secrets: Arc::new(WindowsSecretSource::new()),
        pictures: Arc::new(LazyReducedPictures {
            services: services.clone(),
            pictures: OnceLock::new(),
        }),
        results: Arc::new(AnalysisResults::new(
            Arc::clone(&file_system),
            services.paths().analysis_results_file(),
        )),
        spending: Arc::new(AnalysisSpending::new(
            Arc::clone(&file_system),
            services.paths().analysis_spending_file(),
        )),
        settings: Arc::new(FileAnalysisSettings::new(
            Arc::clone(&file_system),
            services.paths().analysis_settings_file(),
        )),
        file_system,
        clock: services.clock(),
        wait: Arc::new(TokenWait),
    });
}
