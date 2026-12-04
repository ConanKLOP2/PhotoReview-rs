//! SHA-256 of file contents through Windows CNG (`bcrypt.dll`), the implementation behind C# `SHA256.HashData` /
//! `SHA256.HashDataAsync`. CNG picks the code path for the CPU (SHA extensions where present, vector code otherwise).
//! Digests are identical to `pr_core::session::store::Sha256`.

use std::io;

use pr_app::misc::file_hash::{Sha256Provider, Sha256Stream};
use windows::Win32::Foundation::NTSTATUS;
use windows::Win32::Security::Cryptography::{
    BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALG_HANDLE, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData,
};

/// `BCryptHashData` takes a 32-bit length, so a longer slice is passed in pieces of this size.
const MAX_CALL_BYTES: usize = 1 << 30;

/// The [`Sha256Provider`] the shell injects into `FileHashService`.
#[derive(Debug, Clone, Copy, Default)]
pub struct CngSha256Provider;

impl Sha256Provider for CngSha256Provider {
    fn start(&self) -> io::Result<Box<dyn Sha256Stream>> {
        Ok(Box::new(CngSha256::new()?))
    }
}

/// One incremental CNG SHA-256 computation. The handle is destroyed on drop.
#[derive(Debug)]
pub struct CngSha256 {
    handle: BCRYPT_HASH_HANDLE,
}

impl CngSha256 {
    /// Starts an empty computation (CNG allocates the hash object).
    pub fn new() -> io::Result<Self> {
        let mut handle = BCRYPT_HASH_HANDLE::default();
        // SAFETY: the algorithm is the documented SHA-256 pseudo-handle, `handle` is a live out parameter, and neither a
        // hash object buffer nor a secret is passed (CNG allocates the object).
        let status = unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut handle, None, None, 0) };
        check(status, "BCryptCreateHash")?;
        Ok(Self { handle })
    }
}

impl Sha256Stream for CngSha256 {
    fn update(&mut self, data: &[u8]) -> io::Result<()> {
        for piece in data.chunks(MAX_CALL_BYTES) {
            // SAFETY: `handle` was created by `BCryptCreateHash` and is not finished (`finish` consumes `self`); `piece`
            // is a live slice whose length fits in 32 bits.
            let status = unsafe { BCryptHashData(self.handle, piece, 0) };
            check(status, "BCryptHashData")?;
        }
        Ok(())
    }

    fn finish(self: Box<Self>) -> io::Result<[u8; 32]> {
        let mut digest = [0u8; 32];
        // SAFETY: `handle` is live and not yet finished; `digest` has exactly the SHA-256 digest length.
        let status = unsafe { BCryptFinishHash(self.handle, &mut digest, 0) };
        check(status, "BCryptFinishHash")?;
        Ok(digest)
    }
}

impl Drop for CngSha256 {
    fn drop(&mut self) {
        // SAFETY: `handle` was created by `BCryptCreateHash` and is destroyed only here, once.
        let _ = unsafe { BCryptDestroyHash(self.handle) };
    }
}

fn check(status: NTSTATUS, call: &str) -> io::Result<()> {
    if status.is_ok() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{call} failed: NTSTATUS {:#010X}", status.0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A CNG failure must not be swallowed: the digest would be of whatever the buffer holds.
    #[test]
    fn a_failed_ntstatus_is_an_error_that_names_the_call() {
        assert!(check(NTSTATUS(0), "BCryptHashData").is_ok());
        // STATUS_INVALID_PARAMETER.
        let error = check(NTSTATUS(0xC000_000Du32 as i32), "BCryptHashData").expect_err("a failure");
        assert_eq!(error.to_string(), "BCryptHashData failed: NTSTATUS 0xC000000D");
    }
}
