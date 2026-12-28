//! Connects the backup of the app's own data to what it needs from the services.

use std::path::Path;
use std::sync::Arc;

use pr_app::viewmodels::main::{AppBackupHost, MainViewModel};
use pr_core::abstractions::FileSystem;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::output::app_backup::{
    BackupError, ExportReport, MergeReport, Plan, PrefixChange, apply_cancellable, export_cancellable, plan,
};
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;

use crate::composition::registry::SharedServices;

struct Host {
    services: SharedServices,
}

fn file_system() -> Arc<dyn FileSystem> {
    Arc::new(PhysicalFileSystem)
}

impl AppBackupHost for Host {
    fn export(&self, chosen: &Path, cancel: &CancelToken) -> Result<ExportReport, BackupError> {
        export_cancellable(
            &file_system(),
            self.services.paths(),
            chosen,
            DateTimeUtc::now(),
            cancel,
        )
    }

    fn plan(&self, folder: &Path, prefix: Option<PrefixChange>) -> Result<Plan, BackupError> {
        plan(&file_system(), self.services.paths(), folder, prefix)
    }

    fn apply(&self, planned: &Plan, cancel: &CancelToken) -> Result<MergeReport, BackupError> {
        apply_cancellable(&file_system(), self.services.paths(), planned, cancel)
    }
}

pub fn connect(view_model: &mut MainViewModel, services: &SharedServices) {
    view_model.set_app_backup_host(Arc::new(Host {
        services: services.clone(),
    }));
}
