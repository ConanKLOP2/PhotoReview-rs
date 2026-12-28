//! Connects web galleries to what it needs from the services.

use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;

use pr_app::misc::explorer::explorer_command;
use pr_app::viewmodels::main::{GalleryHost, MainViewModel, WebGalleryDeps};
use pr_core::abstractions::FileSystem;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::JsonStore;
use pr_core::sync::CancelToken;
use pr_imaging::pixels::PixelBuffer;
use pr_platform_win::wic::cache_image::encode_jpeg;
use pr_platform_win::wic::export::{ExportContent, publish_new_file};

use crate::composition::page_source::PagePhotos;
use crate::composition::registry::SharedServices;

/// The `version` of `output-settings.json`.
const SETTINGS_VERSION: u64 = 1;
const JPEG_QUALITY: i32 = 85;

/// The page of a gallery, to publish.
struct Page(Vec<u8>);

impl ExportContent for Page {
    fn byte_len(&self) -> u64 {
        u64::try_from(self.0.len()).unwrap_or(u64::MAX)
    }

    fn write_to(&self, out: &mut dyn Write) -> io::Result<()> {
        out.write_all(&self.0)
    }

    fn is_complete(&self) -> bool {
        self.0.ends_with(b"</html>\n")
    }

    fn extension(&self) -> &'static str {
        "html"
    }
}

struct ShellGalleryHost {
    file_system: Arc<dyn FileSystem>,
}

impl GalleryHost for ShellGalleryHost {
    fn encode_jpeg(&self, pixels: &PixelBuffer) -> Result<Vec<u8>, String> {
        let mut jpeg = Vec::new();
        encode_jpeg(pixels, &mut jpeg, JPEG_QUALITY).map_err(|error| error.to_string())?;
        Ok(jpeg)
    }

    fn publish(&self, folder: &Path, name: &str, bytes: Vec<u8>, cancel: &CancelToken) -> Result<(), String> {
        let page;
        let content: &dyn ExportContent = if name.ends_with(".html") {
            page = Page(bytes);
            &page
        } else {
            &bytes
        };
        // One name only: a taken one is an error, never another file.
        let names = |attempt: u32| (attempt == 1).then(|| name.to_owned());
        publish_new_file(&*self.file_system, folder, &names, content, cancel)
            .map(drop)
            .map_err(|error| error.to_string())
    }

    fn open_folder(&self, folder: &Path) -> io::Result<()> {
        explorer_command(&format!("\"{}\"", folder.display())).spawn().map(drop)
    }
}

pub fn connect(view_model: &mut MainViewModel, services: &SharedServices) {
    let (Ok(exporter), Ok(edits)) = (services.jpeg_exporter(), services.edit_source()) else {
        services.log().error("Web galleries are not available", None);
        return;
    };
    view_model.set_web_gallery(WebGalleryDeps {
        pages: Arc::new(PagePhotos::new(exporter, edits)),
        host: Arc::new(ShellGalleryHost {
            file_system: services.file_system(),
        }),
        settings: Arc::new(JsonStore::new(
            Arc::new(PhysicalFileSystem),
            services.paths().output_settings_file(),
            SETTINGS_VERSION,
        )),
    });
}
