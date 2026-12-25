//! The seam through which file contents are hashed, so that the shell can inject the operating system's SHA-256.
//! Rust-only, no C# counterpart.

use std::io;

use super::store::Sha256;

/// One incremental SHA-256 computation, started by a [`Sha256Provider`]. It stays on the thread that created it.
pub trait Sha256Stream {
    /// Appends `data` to the message. Chunk boundaries do not change the digest.
    fn update(&mut self, data: &[u8]) -> io::Result<()>;
    /// The digest of everything appended.
    fn finish(self: Box<Self>) -> io::Result<[u8; 32]>;
}

/// The SHA-256 implementation used for file contents. The shell injects the operating system one
/// (`pr_platform_win::cng_sha256::CngSha256Provider`, Windows CNG as in C# `SHA256`); the default is the portable
/// [`PortableSha256Provider`]. Every implementation must produce the same digests.
pub trait Sha256Provider: Send + Sync {
    /// Starts a new, empty computation.
    fn start(&self) -> io::Result<Box<dyn Sha256Stream>>;
}

/// [`Sha256Provider`] over [`Sha256`] (no OS calls, never fails).
#[derive(Debug, Clone, Copy, Default)]
pub struct PortableSha256Provider;

impl Sha256Provider for PortableSha256Provider {
    fn start(&self) -> io::Result<Box<dyn Sha256Stream>> {
        Ok(Box::new(Sha256::new()))
    }
}

impl Sha256Stream for Sha256 {
    fn update(&mut self, data: &[u8]) -> io::Result<()> {
        Sha256::update(self, data);
        Ok(())
    }

    fn finish(self: Box<Self>) -> io::Result<[u8; 32]> {
        Ok((*self).finalize())
    }
}
