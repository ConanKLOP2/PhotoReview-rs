//! Rust-only, no C# counterpart: where the API key of the photo analysis is read from: the generic credential
//! `PhotoReviewRs/AnthropicApiKey` of the Credential Manager, else the variable `ANTHROPIC_API_KEY`. The app only
//! reads; the user puts the key there. A Credential Manager that cannot be read stops the search, so that a key from
//! elsewhere is never used in its place. The workspace of the key, needed for one of the whole organization, comes from
//! the variable `ANTHROPIC_WORKSPACE_ID`.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::ptr::null_mut;

use pr_core::analysis::secret::{Secret, SecretKind, SecretProblem, SecretSource};
use windows::Win32::Foundation::ERROR_NOT_FOUND;
use windows::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW};
use windows::core::w;

type Environment = Box<dyn Fn() -> Option<OsString> + Send + Sync>;

/// The stored bytes of the credential.
trait Vault: Send + Sync {
    fn read(&self) -> Result<Option<Vec<u8>>, ()>;
}

/// The key of this user on this computer.
pub struct WindowsSecretSource {
    environment: Environment,
    workspace: Environment,
    vault: Box<dyn Vault>,
}

impl WindowsSecretSource {
    pub fn new() -> Self {
        Self {
            environment: Box::new(|| std::env::var_os("ANTHROPIC_API_KEY")),
            workspace: Box::new(|| std::env::var_os("ANTHROPIC_WORKSPACE_ID")),
            vault: Box::new(CredentialManager),
        }
    }
}

impl Default for WindowsSecretSource {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for WindowsSecretSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowsSecretSource").finish_non_exhaustive()
    }
}

impl SecretSource for WindowsSecretSource {
    fn find(&self) -> Result<Option<SecretKind>, SecretProblem> {
        match self.vault.read() {
            Err(()) => Err(SecretProblem::Unreadable),
            Ok(Some(mut blob)) => {
                blob.fill(0);
                Ok(Some(SecretKind::CredentialManager))
            }
            Ok(None) => Ok((self.environment)().map(|_| SecretKind::Environment)),
        }
    }

    fn load(&self, kind: SecretKind) -> Result<Secret, SecretProblem> {
        let secret = self.key(kind)?;
        let workspace = (self.workspace)();
        Ok(secret.with_workspace(workspace.as_deref().and_then(OsStr::to_str)))
    }
}

impl WindowsSecretSource {
    fn key(&self, kind: SecretKind) -> Result<Secret, SecretProblem> {
        match kind {
            SecretKind::CredentialManager => {
                let blob = self.vault.read().map_err(|()| SecretProblem::Unreadable)?;
                let mut blob = blob.ok_or(SecretProblem::Empty)?;
                let mut text = eight_bit(&blob);
                blob.fill(0);
                let secret = std::str::from_utf8(&text)
                    .map_err(|_| SecretProblem::NotUsable)
                    .and_then(Secret::from_text);
                text.fill(0);
                secret
            }
            SecretKind::Environment => {
                let value = (self.environment)().ok_or(SecretProblem::Empty)?;
                Secret::from_text(value.to_str().ok_or(SecretProblem::NotUsable)?)
            }
        }
    }
}

/// `cmdkey` and the Windows dialog store UTF-16LE, other tools 8-bit text. It is taken for UTF-16LE only when every
/// pair is a printable ASCII character or white space, so that an 8-bit key of even length stays as it is.
fn eight_bit(blob: &[u8]) -> Vec<u8> {
    let wide = blob.len() % 2 == 0
        && blob
            .chunks_exact(2)
            .all(|pair| matches!(pair, &[low, 0] if low.is_ascii_graphic() || low.is_ascii_whitespace()));
    if wide {
        blob.iter().copied().step_by(2).collect()
    } else {
        blob.to_vec()
    }
}

struct CredentialManager;

/// A credential `CredReadW` returned, freed when dropped.
struct Credential(*mut CREDENTIALW);

impl Drop for Credential {
    fn drop(&mut self) {
        // SAFETY: the pointer came from a successful CredReadW and is freed once.
        unsafe { CredFree(self.0.cast_const().cast()) }
    }
}

impl Vault for CredentialManager {
    fn read(&self) -> Result<Option<Vec<u8>>, ()> {
        let mut found: *mut CREDENTIALW = null_mut();
        // SAFETY: a terminated target name and a live out pointer.
        let read = unsafe { CredReadW(w!("PhotoReviewRs/AnthropicApiKey"), CRED_TYPE_GENERIC, None, &mut found) };
        if let Err(error) = read {
            return if error.code() == ERROR_NOT_FOUND.to_hresult() {
                Ok(None)
            } else {
                Err(())
            };
        }
        if found.is_null() {
            return Err(());
        }
        let credential = Credential(found);
        // SAFETY: CredReadW succeeded, so the structure is initialised and lives until `credential` drops.
        let (blob, size) = unsafe { ((*credential.0).CredentialBlob, (*credential.0).CredentialBlobSize) };
        if blob.is_null() || size == 0 {
            return Ok(Some(Vec::new()));
        }
        // SAFETY: the credential holds `size` bytes at `blob`; they are copied before it is freed.
        Ok(Some(
            unsafe { std::slice::from_raw_parts(blob, size as usize) }.to_vec(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "sk-test-SENTINEL-0123";

    struct Fake(Result<Option<Vec<u8>>, ()>);

    impl Vault for Fake {
        fn read(&self) -> Result<Option<Vec<u8>>, ()> {
            self.0.clone()
        }
    }

    fn source(vault: Result<Option<Vec<u8>>, ()>, environment: Option<&'static str>) -> WindowsSecretSource {
        WindowsSecretSource {
            environment: Box::new(move || environment.map(OsString::from)),
            workspace: Box::new(|| None),
            vault: Box::new(Fake(vault)),
        }
    }

    fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    fn loaded(blob: Vec<u8>) -> Result<(), SecretProblem> {
        source(Ok(Some(blob)), None)
            .load(SecretKind::CredentialManager)
            .map(|_| ())
    }

    #[test]
    fn a_stored_key_is_read_in_both_encodings_and_without_its_line_end() {
        for text in [KEY.to_owned(), format!("{KEY}\r\n")] {
            assert_eq!(eight_bit(&utf16(&text)), text.as_bytes(), "{text:?}");
            assert_eq!(eight_bit(text.as_bytes()), text.as_bytes(), "{text:?}");
            assert_eq!(loaded(utf16(&text)), Ok(()), "{text:?}");
            assert_eq!(loaded(text.into_bytes()), Ok(()));
        }
        // An 8-bit key of even length is not taken for UTF-16.
        assert_eq!(eight_bit(b"abcdefgh"), b"abcdefgh");
        assert_eq!(loaded(b"abcdefgh".to_vec()), Ok(()));
    }

    #[test]
    fn a_stored_value_that_is_no_key_is_found_and_says_why_it_cannot_be_used() {
        for (blob, problem) in [
            (Vec::new(), SecretProblem::Empty),
            (b"\r\n".to_vec(), SecretProblem::Empty),
            (utf16("  "), SecretProblem::Empty),
            (vec![0xFF, 0xFE, 0xFD], SecretProblem::NotUsable),
            (utf16("sk-test-\u{e9}0123456789"), SecretProblem::NotUsable),
            (utf16(&format!("{KEY}\0")), SecretProblem::NotUsable),
        ] {
            let source = source(Ok(Some(blob.clone())), Some(KEY));
            assert_eq!(source.find(), Ok(Some(SecretKind::CredentialManager)), "{blob:?}");
            let got = source.load(SecretKind::CredentialManager);
            assert_eq!(got.err(), Some(problem), "{blob:?}");
        }
    }

    #[test]
    fn the_environment_is_used_only_when_the_vault_has_nothing() {
        assert_eq!(
            source(Ok(Some(utf16(KEY))), Some(KEY)).find(),
            Ok(Some(SecretKind::CredentialManager))
        );
        let environment = source(Ok(None), Some(KEY));
        assert_eq!(environment.find(), Ok(Some(SecretKind::Environment)));
        assert!(environment.load(SecretKind::Environment).is_ok());
        // A credential removed after `find` must not turn into the key of the other source.
        assert_eq!(
            environment.load(SecretKind::CredentialManager).err(),
            Some(SecretProblem::Empty)
        );
        let nothing = source(Ok(None), None);
        assert_eq!(nothing.find(), Ok(None));
        assert_eq!(nothing.load(SecretKind::Environment).err(), Some(SecretProblem::Empty));
        assert_eq!(
            nothing.load(SecretKind::CredentialManager).err(),
            Some(SecretProblem::Empty)
        );
        assert_eq!(
            source(Ok(None), Some("short")).load(SecretKind::Environment).err(),
            Some(SecretProblem::NotUsable)
        );
    }

    #[test]
    fn the_workspace_comes_with_the_key_of_either_place() {
        let mut source = source(Ok(Some(utf16(KEY))), Some(KEY));
        for kind in [SecretKind::CredentialManager, SecretKind::Environment] {
            source.workspace = Box::new(|| None);
            assert_eq!(source.load(kind).expect("a key").workspace(), None);
            source.workspace = Box::new(|| Some(OsString::from("wrkspc_01AbC")));
            assert_eq!(source.load(kind).expect("a key").workspace(), Some("wrkspc_01AbC"));
        }
    }

    #[test]
    fn a_vault_that_cannot_be_read_does_not_fall_through_to_the_environment() {
        let source = source(Err(()), Some(KEY));
        assert_eq!(source.find(), Err(SecretProblem::Unreadable));
        assert_eq!(
            source.load(SecretKind::CredentialManager).err(),
            Some(SecretProblem::Unreadable)
        );
    }

    #[test]
    fn the_key_is_in_no_debug_text() {
        let source = source(Ok(Some(utf16(KEY))), Some(KEY));
        let loaded = source.load(SecretKind::CredentialManager);
        let shown = format!("{source:?} {source:#?} {loaded:?}");
        assert!(!shown.contains("SENTINEL"), "{shown}");
    }
}
