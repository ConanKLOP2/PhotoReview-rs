//! Rust-only, no C# counterpart (ADR-D-2026-12-24, step W4): `workspace.json` next to `config.json`, read before the
//! first photo and written by the view model on a worker.

use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use pr_app::viewmodels::main::{MainViewModel, WorkspaceStore};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::settings::workspace_settings::{self, WORKSPACE_FILE_NAME, WorkspaceSettings};
use pr_platform_win::host::main_window::MainWindow;
use pr_platform_win::host::main_window::core::{SharedViewModel, UiLocalPoster};
use pr_platform_win::render::text::renderer::DWriteTextRenderer;
use pr_platform_win::shell_workspace::feature::WorkspaceDeps;

use super::error::StartupError;
use super::state::StartupState;

/// Layouts the workspace text renderer keeps. The cache is a strict LRU and one frame asks for all labels in the same
/// order, so a frame with more distinct labels than entries misses on all of them.
const WORKSPACE_TEXT_CACHE_CAPACITY: i32 = 512;

struct FileWorkspaceStore {
    path: PathBuf,
}

impl WorkspaceStore for FileWorkspaceStore {
    fn save(&self, value: &WorkspaceSettings) -> io::Result<()> {
        workspace_settings::save(&PhysicalFileSystem, &self.path, value)
    }
}

fn connect(view_model: &mut MainViewModel, path: PathBuf) {
    let settings = workspace_settings::load(&PhysicalFileSystem, &path);
    view_model.set_workspace_store(Arc::new(FileWorkspaceStore { path }), settings);
}

impl StartupState {
    /// Gives the view model its workspace settings. Not for a smoke run, and only with `options.load_workspace`.
    pub(super) fn connect_workspace(&self, view_model: &SharedViewModel) {
        if self.launch.smoke || !self.options.borrow().load_workspace {
            return;
        }
        let path = self
            .graph
            .borrow()
            .as_ref()
            .map(|graph| graph.config_file.with_file_name(WORKSPACE_FILE_NAME));
        if let Some(path) = path {
            connect(&mut view_model.borrow_mut(), path);
        }
    }

    /// Adds the layout switch button and the workspace frame, after the overlay. Without connected workspace settings
    /// (smoke, tests) the window stays as it is.
    pub(super) fn register_workspace_frame(&self, main: &Rc<MainWindow>) -> Result<(), StartupError> {
        if main.view_model().borrow().layout_switch_state().is_none() {
            return Ok(());
        }
        let culture = pr_l10n::loader::current_ui_culture();
        let text = DWriteTextRenderer::new(None, &culture.name, WORKSPACE_TEXT_CACHE_CAPACITY)
            .map_err(|error| StartupError::Overlay(error.to_string()))?;
        main.register_workspace(WorkspaceDeps {
            text: Rc::new(text),
            poster: Rc::new(UiLocalPoster::new(self.dispatcher.clone())),
            tooltip_factory: None,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::startup::options::ShellStartupOptions;
    use pr_core::settings::workspace_settings::LayoutChoice;
    use pr_test_support::TempRoot;

    #[test]
    fn workspace_is_read_by_default() {
        assert!(ShellStartupOptions::default().load_workspace);
    }

    #[test]
    fn file_store_round_trips_what_the_view_model_reads() {
        let root = TempRoot::new("workspace-store");
        let path = root.join(WORKSPACE_FILE_NAME);
        assert_eq!(
            workspace_settings::load(&PhysicalFileSystem, &path),
            WorkspaceSettings::default()
        );
        let value = WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            cell_dip: 200,
            ..WorkspaceSettings::default()
        };

        FileWorkspaceStore { path: path.clone() }
            .save(&value)
            .expect("save into the temporary folder");

        assert_eq!(workspace_settings::load(&PhysicalFileSystem, &path), value);
    }
}
