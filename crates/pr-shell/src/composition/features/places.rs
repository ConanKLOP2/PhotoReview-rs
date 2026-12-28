//! Connects places from GPS to what it needs from the services.

use std::sync::{Arc, OnceLock};

use pr_app::coordinators::locations::{PlaceDeps, UrlOpener};
use pr_app::viewmodels::main::MainViewModel;
use pr_core::abstractions::SourceReadPriority;
use pr_imaging::gps::{JpegHeaderLocationReader, LocationRead, LocationReader, LocationReaders};
use pr_imaging_raw::location::RawLocationReader;
use pr_platform_win::dialogs::settings::dialog::host::default_open_url;
use pr_platform_win::thread_priority::LowPriorityRunner;
use pr_platform_win::wic::decoder::WicDirectDecoder;
use pr_platform_win::wic::interop::ensure_com_initialized;

use crate::composition::registry::SharedServices;

/// The readers are built by the first read: nothing at start-up.
struct Reader {
    services: SharedServices,
    readers: OnceLock<LocationReaders>,
}

impl LocationReader for Reader {
    fn read_location(&self, path: &str, priority: SourceReadPriority) -> LocationRead {
        let readers = self.readers.get_or_init(|| {
            let deps = self.services.decoder_deps();
            let wic = Arc::new(WicDirectDecoder::new(
                Arc::clone(&deps.codec),
                Some(Arc::clone(&deps.source_reader)),
                Arc::clone(&deps.memory_info),
            ));
            LocationReaders {
                jpeg: Arc::new(JpegHeaderLocationReader::new(Arc::clone(&deps.source_reader))),
                raw: Arc::new(RawLocationReader::new(Arc::clone(&deps.source_reader))),
                other: wic,
            }
        });
        readers.read_location(path, priority)
    }
}

/// The browser of the user.
struct Browser;

impl UrlOpener for Browser {
    fn open(&self, url: &str) -> Result<(), String> {
        // The shell may hand the URL to a COM handler. Without COM it still opens the usual ones.
        let _ = ensure_com_initialized();
        default_open_url(url)
    }
}

pub fn connect(view_model: &mut MainViewModel, services: &SharedServices) {
    view_model.set_places(PlaceDeps {
        reader: Arc::new(Reader {
            services: services.clone(),
            readers: OnceLock::new(),
        }),
        file_system: services.file_system(),
        runner: Arc::new(LowPriorityRunner),
        opener: Arc::new(Browser),
    });
}
