//! Links `PhotoReviewAi.exe` (MSVC only) with `/DEPENDENTLOADFLAG:0x800`: the loader takes its static imports from System32 only, so a
//! `vcruntime140.dll` planted beside the app cannot run in the worker (`tests/it/exe_imports.rs`).

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bin=PhotoReviewAi=/DEPENDENTLOADFLAG:0x800");
    }
}
