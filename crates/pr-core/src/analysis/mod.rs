//! Rust-only, no C# counterpart: the photo analysis by a hosted model, as pure functions and types (models and
//! prices, the request body, the answer, the user's consent, the key, the error rules). Nothing here reads a file or
//! opens a connection.

pub mod answer;
pub mod consent;
pub mod models;
pub(crate) mod request;
pub mod secret;
pub mod transport;

pub use request::AnswerLanguage;
