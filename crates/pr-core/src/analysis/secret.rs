//! Rust-only, no C# counterpart: the API key of the photo analysis. It is held in a type that cannot be printed,
//! copied or serialized, and no error holds its text.

use std::fmt;

const MIN_CHARS: usize = 8;
const MAX_CHARS: usize = 1024;
const WORKSPACE_PREFIX: &str = "wrkspc_";
const MAX_WORKSPACE_CHARS: usize = 128;

/// Where a key was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretKind {
    CredentialManager,
    Environment,
}

/// Why there is no usable key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretProblem {
    Empty,
    NotUsable,
    Unreadable,
}

/// An API key, and the workspace it is used in when the user named one.
pub struct Secret {
    key: String,
    workspace: Option<String>,
}

impl Secret {
    /// Trims white space and line ends, then takes 8 to 1024 visible ASCII characters.
    pub fn from_text(raw: &str) -> Result<Self, SecretProblem> {
        let text = raw.trim();
        if text.is_empty() {
            Err(SecretProblem::Empty)
        } else if (MIN_CHARS..=MAX_CHARS).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_graphic()) {
            Ok(Self {
                key: text.to_owned(),
                workspace: None,
            })
        } else {
            Err(SecretProblem::NotUsable)
        }
    }

    /// The workspace id a key of the whole organization has to name. Anything but `wrkspc_` followed by visible
    /// ASCII, at most 128 characters in all, is left out.
    #[must_use]
    pub fn with_workspace(mut self, raw: Option<&str>) -> Self {
        self.workspace = raw
            .map(str::trim)
            .filter(|id| id.len() <= MAX_WORKSPACE_CHARS && id.bytes().all(|byte| byte.is_ascii_graphic()))
            .filter(|id| id.strip_prefix(WORKSPACE_PREFIX).is_some_and(|rest| !rest.is_empty()))
            .map(str::to_owned);
        self
    }

    pub fn workspace(&self) -> Option<&str> {
        self.workspace.as_deref()
    }

    pub(crate) fn header_value(&self) -> &str {
        &self.key
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// The places a key is kept.
pub trait SecretSource: Send + Sync {
    /// Where there is a key: the Credential Manager is looked at first, then the environment.
    fn find(&self) -> Result<Option<SecretKind>, SecretProblem>;

    fn load(&self, kind: SecretKind) -> Result<Secret, SecretProblem>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(raw: &str) -> Result<String, SecretProblem> {
        Secret::from_text(raw).map(|secret| secret.header_value().to_owned())
    }

    #[test]
    fn white_space_and_line_ends_around_the_key_are_trimmed() {
        for raw in ["sk-test-0123456789\r\n", "  sk-test-0123456789\t\n"] {
            assert_eq!(read(raw), Ok("sk-test-0123456789".to_owned()));
        }
    }

    #[test]
    fn nothing_but_white_space_is_empty() {
        for raw in ["", "   ", "\r\n"] {
            assert_eq!(read(raw), Err(SecretProblem::Empty));
        }
    }

    #[test]
    fn only_visible_ascii_is_taken() {
        for raw in [
            "sk-test\n0123456789",
            "sk-test 0123456789",
            "sk-test-\u{e9}0123456789",
            "sk-test-\u{7f}0123456789",
            "sk-test-\u{1}0123456789",
        ] {
            assert_eq!(read(raw), Err(SecretProblem::NotUsable), "{raw:?}");
        }
        assert!(read("!~!~!~!~").is_ok());
    }

    #[test]
    fn the_length_is_from_8_to_1024() {
        assert_eq!(read(&"k".repeat(7)), Err(SecretProblem::NotUsable));
        assert!(read(&"k".repeat(8)).is_ok());
        assert!(read(&"k".repeat(1024)).is_ok());
        assert_eq!(read(&"k".repeat(1025)), Err(SecretProblem::NotUsable));
    }

    #[test]
    fn only_a_plain_workspace_id_is_taken() {
        let taken = |raw: &str| {
            let secret = Secret::from_text("sk-test-0123456789").expect("a key");
            secret.with_workspace(Some(raw)).workspace().map(str::to_owned)
        };
        assert_eq!(taken(" wrkspc_01AbC\r\n"), Some("wrkspc_01AbC".to_owned()));
        let longest = format!("wrkspc_{}", "a".repeat(121));
        assert_eq!(taken(&longest), Some(longest.clone()));
        for raw in [
            "",
            "wrkspc_",
            "org_01AbC",
            "wrkspc_01 AbC",
            "wrkspc_01\r\nx-api-key: other",
            "wrkspc_\u{e9}",
            &format!("{longest}a"),
        ] {
            assert_eq!(taken(raw), None, "{raw:?}");
        }
    }

    #[test]
    fn debug_never_holds_the_key() {
        let secret = Secret::from_text("sk-test-SENTINEL").expect("a key");
        assert_eq!(format!("{secret:?}"), "Secret(..)");
        assert_eq!(format!("{secret:#?}"), "Secret(..)");
    }
}
