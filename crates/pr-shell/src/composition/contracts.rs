//! Port of `PhotoReview.App.Shared/Composition/SharedServiceContracts.cs` (C# baseline `d92d6aae`, 23 lines).
//! The C# `IServiceProvider` is gone, so `Func<IServiceProvider, IImageDecoder>` becomes a plain [`DecoderProvider`] closure; the sink factory types live in `pr_app::coordinators::sink_callbacks`.
//! Threading: the callbacks and the sink run on the UI thread only (no `Send`/`Sync` bounds).
use std::fmt;
use std::sync::Arc;

use pr_imaging::decoder_traits::PlatformImageCodec;
use pr_imaging::factory::DecoderProvider;

/// C# `SharedServiceOptions(Codec, WpfFallbackDecoder, ThumbnailDecoder)`: what a host (old WPF app or Win32 shell) supplies.
#[derive(Clone)]
pub struct SharedServiceOptions {
    /// Platform codec (C-02). Win32 shell: `pr_imaging::pixel_memory::PixelBufferImageCodec`.
    pub codec: Arc<dyn PlatformImageCodec>,
    /// WPF fallback decoder (INV-12) of the WPF host. `None` on the Win32 host (NE-8): the saved "Wpf" setting is then
    /// served by `WicDirect` (`DefaultImageDecoderFactory` does the mapping). The Rust app is always the Win32 host, so
    /// production passes `None`.
    pub wpf_fallback_decoder: Option<DecoderProvider>,
    /// Decoder for the thumbnail cache. Reserved: C# only checks it for null (NOWPF-WP09).
    pub thumbnail_decoder: DecoderProvider,
}

impl fmt::Debug for SharedServiceOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedServiceOptions")
            .field("codec", &self.codec.name())
            .field("has_wpf_fallback_decoder", &self.wpf_fallback_decoder.is_some())
            .finish_non_exhaustive()
    }
}

// Defined in `pr_app::coordinators::sink_callbacks` so `pr-platform-win` can implement the factory; re-exported here.
pub use pr_app::coordinators::sink_callbacks::{
    MainViewModelSinkCallbacks, PresentationSinkFactory, SetCurrentImageCallback,
};
