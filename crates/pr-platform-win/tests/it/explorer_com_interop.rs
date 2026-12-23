#![cfg(windows)]

// The source is path-included, so the unit is compiled in isolation.
#[path = "../../src/explorer_com_interop.rs"]
mod explorer_com_interop;
