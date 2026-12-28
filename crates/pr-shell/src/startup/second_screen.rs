//! Rust-only: the window of the second screen and the video of the Loupe, registered on the main window at start-up.

use std::rc::Rc;

use pr_app::localization::second_screen_texts as texts;
use pr_app::viewmodels::main::MainViewModel;
use pr_l10n::localizer::Localizer;
use pr_platform_win::host::main_window::MainWindow;
use pr_platform_win::render::text::renderer::DWriteTextRenderer;
use pr_platform_win::shell_second::feature::{self, SecondScreenDeps};
use pr_platform_win::shell_second::monitors::Win32Monitors;
use pr_platform_win::shell_viewing::video_feature;

use super::state::StartupState;

/// Layouts kept by the text renderer of the second window: a caption and the names under a grid.
const TEXT_CACHE_CAPACITY: i32 = 64;

/// A smoke run and a start without `load_second_screen` never open a second window.
fn second_screen_offered(smoke: bool, load: bool) -> bool {
    load && !smoke
}

impl StartupState {
    /// Adds the video of the Loupe. A failure only leaves it out: a video then stays a still poster.
    pub(super) fn register_video(&self, main: &Rc<MainWindow>) {
        let culture = pr_l10n::loader::current_ui_culture();
        match DWriteTextRenderer::new(None, &culture.name, TEXT_CACHE_CAPACITY) {
            Ok(text) => video_feature::register(main, Rc::new(text), Localizer::current().code().to_owned()),
            Err(error) => {
                if let Some(graph) = self.graph.borrow().as_ref() {
                    graph.log.error("Video playback is unavailable", Some(&error));
                }
            }
        }
    }

    /// Adds the second screen and reads its settings. A failure only leaves it out.
    pub(super) fn register_second_screen(&self, main: &Rc<MainWindow>) {
        if !second_screen_offered(self.launch.smoke, self.options.borrow().load_second_screen) {
            return;
        }
        let culture = pr_l10n::loader::current_ui_culture();
        let text = match DWriteTextRenderer::new(None, &culture.name, TEXT_CACHE_CAPACITY) {
            Ok(text) => Rc::new(text),
            Err(error) => {
                if let Some(graph) = self.graph.borrow().as_ref() {
                    graph.log.error("The second screen is unavailable", Some(&error));
                }
                return;
            }
        };
        let localizer = Localizer::current();
        let code = localizer.code();
        feature::register(
            main,
            SecondScreenDeps {
                text,
                title: format!("{} - {}", localizer.get("app.title"), texts::name(code)),
                failed_text: texts::open_failed(code),
                monitor_gone_text: texts::monitor_gone(code),
                monitors: Rc::new(Win32Monitors),
            },
        );
        main.update_view_model(MainViewModel::start_second_screen);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_second_screen_is_offered_only_to_a_real_start() {
        assert!(second_screen_offered(false, true));
        assert!(!second_screen_offered(true, true));
        assert!(!second_screen_offered(false, false));
    }
}
