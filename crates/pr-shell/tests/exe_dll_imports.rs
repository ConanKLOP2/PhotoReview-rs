//! Rust-only DLL planting guard (ADR-D-2026-12-03-security-hardening SH-7).
//! Reads the linked `PhotoReviewRs.exe` as data (never loads it): `/DEPENDENTLOADFLAG:0x800` makes the loader resolve
//! every static import from System32 only, so the flag must be present and every import must be a Windows component.
//! `PHOTOREVIEW_RS_RESOURCE_EXE` selects another exe (the release workflow points it at the shipped one).
#![cfg(all(windows, target_env = "msvc"))]
use std::fs;

/// `LOAD_LIBRARY_SEARCH_SYSTEM32`.
const SYSTEM32_ONLY: u16 = 0x0800;

/// Reviewed static imports, lower case. Add a name only when Windows resolves it from System32 (or it is an API set):
/// with the flag a DLL shipped next to the exe is NOT found and the app does not start. `vcruntime140.dll` comes from
/// the installed Visual C++ runtime in System32; the release zip does not ship it.
const ALLOWED: &[&str] = &[
    "advapi32.dll",
    "bcrypt.dll",
    "bcryptprimitives.dll",
    "combase.dll",
    "comctl32.dll",
    "comdlg32.dll",
    "d2d1.dll",
    "d3d11.dll",
    "dwmapi.dll",
    "dwrite.dll",
    "dxgi.dll",
    "gdi32.dll",
    "imm32.dll",
    "kernel32.dll",
    "mscms.dll",
    "ntdll.dll",
    "ole32.dll",
    "oleaut32.dll",
    "propsys.dll",
    "shell32.dll",
    "shlwapi.dll",
    "user32.dll",
    "uxtheme.dll",
    "vcruntime140.dll",
    "version.dll",
    "windowscodecs.dll",
    "winhttp.dll",
];

/// API sets are resolved by the loader from its own schema, never from a folder.
const API_SETS: &[&str] = &["api-ms-win-"];

struct Pe {
    bytes: Vec<u8>,
    optional: usize,
    sections: usize,
    count: usize,
}

impl Pe {
    fn open() -> Self {
        let path = std::env::var_os("PHOTOREVIEW_RS_RESOURCE_EXE")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_PhotoReviewRs").into());
        let bytes = fs::read(path).unwrap();
        assert_eq!(&bytes[..2], b"MZ");
        let pe = u32_at(&bytes, 60) as usize;
        assert_eq!(&bytes[pe..pe + 4], b"PE\0\0");
        let optional = pe + 24;
        assert_eq!(u16_at(&bytes, optional), 0x20b, "PE32+");
        Self {
            count: u16_at(&bytes, pe + 6) as usize,
            sections: optional + u16_at(&bytes, pe + 20) as usize,
            optional,
            bytes,
        }
    }

    fn offset(&self, rva: u32) -> usize {
        for i in 0..self.count {
            let section = self.sections + 40 * i;
            let start = u32_at(&self.bytes, section + 12);
            if rva >= start && rva - start < u32_at(&self.bytes, section + 16) {
                return (u32_at(&self.bytes, section + 20) + rva - start) as usize;
            }
        }
        panic!("RVA {rva:#x} outside the file sections")
    }

    /// RVA of data directory `index`; 0 when the image has none.
    fn directory(&self, index: usize) -> u32 {
        assert!(index < u32_at(&self.bytes, self.optional + 108) as usize);
        u32_at(&self.bytes, self.optional + 112 + 8 * index)
    }

    fn static_imports(&self) -> Vec<String> {
        let mut at = self.offset(self.directory(1));
        let mut names = Vec::new();
        // IMAGE_IMPORT_DESCRIPTOR: 20 bytes, the name RVA at 12, ended by an all-zero entry.
        while u32_at(&self.bytes, at + 12) != 0 {
            let start = self.offset(u32_at(&self.bytes, at + 12));
            let length = self.bytes[start..].iter().position(|b| *b == 0).unwrap();
            let name = std::str::from_utf8(&self.bytes[start..start + length]).unwrap();
            names.push(name.to_ascii_lowercase());
            at += 20;
        }
        names
    }

    /// `IMAGE_LOAD_CONFIG_DIRECTORY64.DependentLoadFlags` (offset 78).
    fn dependent_load_flags(&self) -> u16 {
        let rva = self.directory(10);
        assert_ne!(rva, 0, "the exe has no load configuration directory");
        let at = self.offset(rva);
        assert!(u32_at(&self.bytes, at) >= 80, "load configuration too small");
        u16_at(&self.bytes, at + 78)
    }
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(b[at..at + 2].try_into().unwrap())
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

#[test]
fn exe_resolves_its_static_imports_from_system32_only() {
    // New in Rust: no C# counterpart.
    assert_eq!(Pe::open().dependent_load_flags(), SYSTEM32_ONLY);
}

#[test]
fn exe_static_imports_are_reviewed_windows_components() {
    // New in Rust: no C# counterpart.
    let imports = Pe::open().static_imports();
    assert!(imports.iter().any(|name| name == "kernel32.dll"), "{imports:?}");
    let system32 = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
    for name in &imports {
        if API_SETS.iter().any(|prefix| name.starts_with(prefix)) {
            continue;
        }
        assert!(
            ALLOWED.contains(&name.as_str()),
            "new static import {name}: with /DEPENDENTLOADFLAG:0x800 it must come from System32; review it, then add it to ALLOWED"
        );
        assert!(system32.join(name).is_file(), "{name} is not in System32");
    }
}

#[test]
fn exe_has_no_delay_loaded_imports() {
    // New in Rust: a delay load is a later bare-name load and needs its own review.
    assert_eq!(Pe::open().directory(13), 0);
}
