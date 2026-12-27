//! WinHTTP adapters: the C# UpdateChecker request, the download of model files and the POST of the photo analysis.

pub mod download;
pub mod messages;
pub mod policy;
pub mod transport;

pub use download::{WinHttpModelTransport, WindowsDiskSpace};
pub use messages::WinHttpMessagesTransport;
pub use transport::WinHttpTransport;
