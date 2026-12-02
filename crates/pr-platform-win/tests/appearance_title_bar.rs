//! Rust-only: the title bar follows the active theme. One test function in its own binary because it changes the process-wide active theme.
#![cfg(windows)]

use std::cell::RefCell;

use pr_app::theme::{self, FixedSystemTheme, Theme, ThemeChoice};
use pr_platform_win::dark_title_bar::BackdropMaterial;
use pr_platform_win::host::main_window::windowing::{
    CAPTION_COLOR_BGR, DWMWA_USE_IMMERSIVE_DARK_MODE_LEGACY, DwmWindowAttributes, apply_title_bar, apply_window_chrome,
    caption_color_bgr,
};
use pr_platform_win::win32::structs::Hwnd;

struct Recorder {
    calls: RefCell<Vec<(Hwnd, u32, u32)>>,
}

impl DwmWindowAttributes for Recorder {
    fn set(&self, hwnd: Hwnd, attribute: u32, value: u32) -> bool {
        self.calls.borrow_mut().push((hwnd, attribute, value));
        true
    }
}

#[test]
fn caption_colour_is_the_csharp_one_for_classic_and_the_window_colour_for_ios_and_the_light_theme_asks_for_a_light_bar()
{
    assert_eq!(caption_color_bgr(Theme::ClassicDark), CAPTION_COLOR_BGR);
    // Dark.Window #FFFFFF (light) and #000000 (dark), as COLORREF.
    assert_eq!(caption_color_bgr(Theme::IosLight), 0x00FF_FFFF);
    assert_eq!(caption_color_bgr(Theme::IosDark), 0x0000_0000);
    let _ = DWMWA_USE_IMMERSIVE_DARK_MODE_LEGACY;

    let dwm = Recorder {
        calls: RefCell::new(Vec::new()),
    };
    // The process default (ClassicDark): exactly the C# calls.
    assert_eq!(theme::active(), Theme::ClassicDark);
    assert!(apply_title_bar(7, Some(&dwm)));
    assert_eq!(*dwm.calls.borrow(), vec![(7, 20, 1), (7, 35, 0x0017_1717)]);

    dwm.calls.borrow_mut().clear();
    // Rust-only (changed with the window chrome): the iOS themes also set the text colour and round corners on Windows 11, so the calls are
    // checked with a fixed build (22631) instead of the build of the machine.
    theme::apply_choice(ThemeChoice::IosLight, &FixedSystemTheme(None));
    assert!(apply_window_chrome(
        7,
        &dwm,
        theme::active(),
        22631,
        BackdropMaterial::None
    ));
    assert_eq!(
        *dwm.calls.borrow(),
        vec![(7, 20, 0), (7, 35, 0x00FF_FFFF), (7, 36, 0), (7, 33, 2)]
    );

    dwm.calls.borrow_mut().clear();
    theme::apply_choice(ThemeChoice::IosDark, &FixedSystemTheme(None));
    assert!(apply_window_chrome(
        7,
        &dwm,
        theme::active(),
        22631,
        BackdropMaterial::None
    ));
    assert_eq!(
        *dwm.calls.borrow(),
        vec![(7, 20, 1), (7, 35, 0), (7, 36, 0x00FF_FFFF), (7, 33, 2)]
    );

    // IosDark (applied above) -> ClassicDark on the same window: the text colour, corner and backdrop the iOS plan set are handed back to the
    // system, so the caption text is not left black on #171717.
    dwm.calls.borrow_mut().clear();
    theme::apply_choice(ThemeChoice::ClassicDark, &FixedSystemTheme(None));
    assert!(apply_window_chrome(
        7,
        &dwm,
        theme::active(),
        22631,
        BackdropMaterial::None
    ));
    assert_eq!(
        *dwm.calls.borrow(),
        vec![
            (7, 20, 1),
            (7, 35, 0x0017_1717),
            (7, 36, 0xFFFF_FFFF),
            (7, 33, 0),
            (7, 38, 0)
        ]
    );
}
