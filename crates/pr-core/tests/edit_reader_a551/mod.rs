//! The recipe, the `develop` object and both stores of commit a551d36e, the last build before `DevelopSet`: an
//! older app that shares `edits.json` and `presets.json` with this one. Copies of
//! `src/edit/{recipe,develop_json,store,preset}.rs` with only the `use` lines changed and the unit tests left out; do not
//! edit them.

mod develop_json;
pub mod preset;
pub mod recipe;
pub mod store;
