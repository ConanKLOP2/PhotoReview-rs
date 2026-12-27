//! Rust-only, no C# counterpart: the photo analysis by a hosted model, as pure functions (models and prices, the
//! request body, the answer). Nothing here reads a file or opens a connection.

pub mod answer;
pub mod models;
pub(crate) mod request;

pub use request::AnswerLanguage;
