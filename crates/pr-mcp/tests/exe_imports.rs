//! DLL planting guard of `PhotoReviewMcp.exe`, as `pr-shell/tests/exe_dll_imports.rs` is for the app. Reads the linked
//! exe as data. `PHOTOREVIEW_RS_MCP_EXE` selects another exe (the release workflow points it at the shipped one).
#![cfg(all(windows, target_env = "msvc"))]

/// Reviewed static imports besides the API sets, lower case: each must come from System32. The list of the app, whose
/// libraries the server links.
const ALLOWED: &[&str] = &[
    "advapi32.dll",
    "bcrypt.dll",
    "bcryptprimitives.dll",
    "combase.dll",
    "comctl32.dll",
    "d2d1.dll",
    "d3d11.dll",
    "dwmapi.dll",
    "dwrite.dll",
    "dxgi.dll",
    "gdi32.dll",
    "imm32.dll",
    "kernel32.dll",
    "ntdll.dll",
    "ole32.dll",
    "oleaut32.dll",
    "shell32.dll",
    "shlwapi.dll",
    "user32.dll",
    "uxtheme.dll",
    "vcruntime140.dll",
    "version.dll",
    "windowscodecs.dll",
    "winhttp.dll",
];

struct Pe {
    bytes: Vec<u8>,
}

impl Pe {
    fn open() -> Self {
        let path =
            std::env::var_os("PHOTOREVIEW_RS_MCP_EXE").unwrap_or_else(|| env!("CARGO_BIN_EXE_PhotoReviewMcp").into());
        let pe = Self {
            bytes: std::fs::read(path).unwrap(),
        };
        assert_eq!(&pe.bytes[..2], b"MZ");
        assert_eq!(pe.u16_at(pe.optional()), 0x20b, "PE32+");
        pe
    }

    fn u16_at(&self, at: usize) -> u16 {
        u16::from_le_bytes(self.bytes[at..at + 2].try_into().unwrap())
    }

    fn u32_at(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.bytes[at..at + 4].try_into().unwrap())
    }

    fn optional(&self) -> usize {
        self.u32_at(60) as usize + 24
    }

    fn offset(&self, rva: u32) -> usize {
        let header = self.u32_at(60) as usize;
        let sections = self.optional() + usize::from(self.u16_at(header + 20));
        for i in 0..usize::from(self.u16_at(header + 6)) {
            let section = sections + 40 * i;
            let start = self.u32_at(section + 12);
            if rva >= start && rva - start < self.u32_at(section + 16) {
                return (self.u32_at(section + 20) + rva - start) as usize;
            }
        }
        panic!("RVA {rva:#x} outside the file sections")
    }

    /// RVA of data directory `index`; 0 when the image has none.
    fn directory(&self, index: usize) -> u32 {
        assert!(index < self.u32_at(self.optional() + 108) as usize);
        self.u32_at(self.optional() + 112 + 8 * index)
    }
}

#[test]
fn server_resolves_its_static_imports_from_system32_only() {
    // New in Rust: no C# counterpart.
    let pe = Pe::open();
    let rva = pe.directory(10);
    assert_ne!(rva, 0, "the exe has no load configuration directory");
    let at = pe.offset(rva);
    assert!(pe.u32_at(at) >= 80, "load configuration too small");
    // IMAGE_LOAD_CONFIG_DIRECTORY64.DependentLoadFlags; 0x800 is LOAD_LIBRARY_SEARCH_SYSTEM32.
    assert_eq!(pe.u16_at(at + 78), 0x0800);
}

#[test]
fn server_static_imports_are_reviewed_windows_components() {
    // New in Rust: no C# counterpart.
    let pe = Pe::open();
    // IMAGE_IMPORT_DESCRIPTOR: 20 bytes, the name RVA at 12, ended by an all-zero entry.
    let mut at = pe.offset(pe.directory(1));
    let mut names = Vec::new();
    while pe.u32_at(at + 12) != 0 {
        let start = pe.offset(pe.u32_at(at + 12));
        let length = pe.bytes[start..].iter().position(|b| *b == 0).unwrap();
        names.push(
            std::str::from_utf8(&pe.bytes[start..start + length])
                .unwrap()
                .to_ascii_lowercase(),
        );
        at += 20;
    }
    assert!(names.iter().any(|name| name == "kernel32.dll"), "{names:?}");
    for name in &names {
        assert!(
            name.starts_with("api-ms-win-") || ALLOWED.contains(&name.as_str()),
            "new static import {name}: it must come from System32; review it, then add it to ALLOWED"
        );
    }
    // A delay load is a later bare-name load.
    assert_eq!(pe.directory(13), 0);
}
