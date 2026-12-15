//! Build script of `pr-shell`: embeds the manifest and icon into `PhotoReviewRs.exe` only (MSVC targets; never the test executables or `r0001-spike`).
//! Release builds (PHOTOREVIEW_RS_RELEASE=1) also add RT_VERSION; PHOTOREVIEW_RS_VERSION must be canonical X.Y.Z with u16 components.
//! `/DEPENDENTLOADFLAG:0x800` makes the loader resolve static imports from System32 only, so a planted DLL cannot satisfy them (`tests/exe_dll_imports.rs`).

#[path = "build_support/res_writer.rs"]
mod res_writer;
#[path = "build_support/version_info.rs"]
mod version_info;

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=PHOTOREVIEW_RS_VERSION");
    println!("cargo:rerun-if-env-changed=PHOTOREVIEW_RS_RELEASE");
    println!("cargo:rerun-if-changed=build_support/version_info.rs");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build_support/res_writer.rs");
    println!("cargo:rerun-if-changed=../pr-platform-win/src/win32/shell.manifest");
    println!("cargo:rerun-if-changed=../../assets");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    let manifest_dir =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by cargo"));
    let manifest_path = manifest_dir.join("../pr-platform-win/src/win32/shell.manifest");
    let manifest_xml = std::fs::read_to_string(&manifest_path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", manifest_path.display()));
    let ico_path = manifest_dir.join("../../assets/PhotoReviewRs.ico");
    let ico = match std::fs::read(&ico_path) {
        Ok(bytes) => Some(bytes),
        Err(_) => {
            println!(
                "cargo:warning=assets/PhotoReviewRs.ico is missing: the exe is built without an icon (run tools/sync-from-csharp.ps1)"
            );
            None
        }
    };
    let mut res = res_writer::build_res(&manifest_xml, ico.as_deref())
        .unwrap_or_else(|e| panic!("cannot build the resource file: {e:?}"));
    if std::env::var("PHOTOREVIEW_RS_RELEASE").as_deref() == Ok("1") {
        let version = match std::env::var("PHOTOREVIEW_RS_VERSION") {
            Ok(value) => value,
            Err(error) => panic!("release requires PHOTOREVIEW_RS_VERSION: {error}"),
        };
        let resource =
            version_info::version_resource(&version).unwrap_or_else(|e| panic!("invalid release version: {e:?}"));
        res_writer::append_version(&mut res, &resource);
    }
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR is set by cargo"));
    let res_path = out_dir.join("photoreview.res");
    std::fs::write(&res_path, res).unwrap_or_else(|e| panic!("cannot write {}: {e}", res_path.display()));
    println!("cargo:rustc-link-arg-bin=PhotoReviewRs={}", res_path.display());
    // 0x800 = LOAD_LIBRARY_SEARCH_SYSTEM32, written into the load configuration directory (Windows 10 1607+; older loaders ignore it).
    println!("cargo:rustc-link-arg-bin=PhotoReviewRs=/DEPENDENTLOADFLAG:0x800");
}
