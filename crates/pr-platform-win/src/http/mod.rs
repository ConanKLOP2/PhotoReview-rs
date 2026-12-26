//! WinHTTP adapters: the C# UpdateChecker request and the download of model files.

pub mod download;
pub mod policy;
pub mod transport;

pub use download::{WinHttpModelTransport, WindowsDiskSpace};
pub use transport::WinHttpTransport;
