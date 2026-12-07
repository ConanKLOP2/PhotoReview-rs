//! UI review 2026-12-07, Settings window on the real dialog: captions, hint, row and slider alignment, version label and the minimum width
//! (ADR-D-2026-12-07-settings-ui-divergences). Real controls and real fonts; the dialog is closed before each test ends.
#![cfg(windows)]
#[path = "common/dialogs_dialog_fixture.rs"]
mod desktop;
#[path = "common/settings_dialog_fixture.rs"]
mod fixture;

use std::sync::{Arc, Mutex};

use pr_app::presenters::settings::SettingsPresenter;
use pr_l10n::catalog::LanguageCatalog;
use pr_l10n::localizer::Localizer;
use pr_l10n::tr;
use pr_platform_win::dialogs::native::dialog::core::DialogContent;
use pr_platform_win::dialogs::native::template::DialogControlClass;
use pr_platform_win::dialogs::settings::builder::inputs::SettingsPageBuilder;
use pr_platform_win::dialogs::settings::dialog::create::is_group_box_style;
use pr_platform_win::dialogs::settings::dialog::frame::{VERSION_ID, page_id_base, viewport_id};
use pr_platform_win::dialogs::settings::dialog::{SettingsDialog, SettingsDialogArgs};
use pr_platform_win::dialogs::settings::page_view::SettingsPageView;
use pr_platform_win::dialogs::settings::pages::files::FilesSettingsPage;
use pr_platform_win::dialogs::settings::pages::performance::PerformanceSettingsPage;
use pr_platform_win::win32::structs::{Hwnd, Rect};
use pr_platform_win::win32::{api, dialog_chrome, dialog_native};

// The language and the remembered page are process-wide state.
static SERIAL: Mutex<()> = Mutex::new(());

fn localizer(language: &str) -> Arc<Localizer> {
    let mut warnings = Vec::new();
    let english = LanguageCatalog::try_parse(
        include_str!("../../../assets/languages/en.json"),
        "en.json",
        &mut warnings,
    )
    .expect("shipped catalog");
    let mut overlays = Vec::new();
    if language == "vi" {
        let text = include_str!("../../../assets/languages/vi.json");
        overlays.push(LanguageCatalog::try_parse(text, "vi.json", &mut warnings).expect("shipped catalog"));
    }
    Arc::new(Localizer::create(&english, &overlays, &warnings))
}

fn run(
    language: &'static str,
    make: impl FnOnce() -> SettingsDialogArgs + Send + 'static,
    body: impl Fn(&SettingsDialog) + Send + 'static,
) {
    struct Restore(Arc<Localizer>);
    impl Drop for Restore {
        fn drop(&mut self) {
            Localizer::set_current(Arc::clone(&self.0));
            SettingsPresenter::remember_page("General");
        }
    }
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _restore = Restore(Localizer::current());
    Localizer::set_current(localizer(language));
    SettingsPresenter::remember_page("General");
    desktop::on_sta(move || {
        let _styles = desktop::activate_visual_styles();
        let dialog = SettingsDialog::new(make()).unwrap();
        let ready = |d: &SettingsDialog| {
            body(d);
            d.close();
        };
        assert_eq!(dialog.show_modal(0, Some(&ready), None).unwrap(), 2);
    });
}

fn index_of(d: &SettingsDialog, key: &str) -> usize {
    (0..d.page_count())
        .find(|i| d.page_key(*i).as_deref() == Some(key))
        .expect("page")
}

fn show(d: &SettingsDialog, key: &str) -> usize {
    let index = index_of(d, key);
    d.activate_page(index as i32, false, true);
    index
}

fn window(hwnd: Hwnd) -> Rect {
    assert_ne!(hwnd, 0, "control exists");
    api::user32::get_window_rect(hwnd).expect("window rect")
}

/// The control declared right before `id` on the page (the label of a row).
fn label_of(d: &SettingsDialog, page: usize, id: i32) -> i32 {
    let items = d.page_items(page);
    let at = items.iter().position(|item| item.id == id).expect("declared");
    items[at - 1].id
}

fn performance_ids(index: usize) -> pr_platform_win::dialogs::settings::pages::performance::PerformanceIds {
    let mut page = PerformanceSettingsPage::new();
    page.declare(&mut SettingsPageBuilder::new(page_id_base(index as i32)));
    page.ids()
}

#[test]
#[ignore = "native: needs desktop"]
fn repeated_group_captions_are_empty_and_the_shortcuts_hint_is_capitalised_also_after_a_language_refresh() {
    run("en", fixture::args, |d| {
        let check = |d: &SettingsDialog| {
            let performance = show(d, "Performance");
            let boxes: Vec<_> = d
                .page_items(performance)
                .into_iter()
                .filter(|item| item.class == DialogControlClass::Button && is_group_box_style(item.style))
                .collect();
            assert_eq!(boxes.len(), 1);
            assert_eq!(d.native().get_item_text(boxes[0].id), "");
            let shortcuts = show(d, "Shortcuts");
            let hint = tr::settings_group_shortcuts_hint();
            let shown: Vec<String> = d
                .page_items(shortcuts)
                .iter()
                .map(|item| d.native().get_item_text(item.id))
                .filter(|text| text.to_lowercase() == hint.to_lowercase())
                .collect();
            assert_eq!(shown.len(), 1);
            assert!(shown[0].starts_with(char::is_uppercase), "{}", shown[0]);
        };
        check(d);
        d.content().refresh_localized_texts(d.native());
        check(d);
    });
}

#[test]
#[ignore = "native: needs desktop"]
fn combo_and_slider_are_level_with_their_labels() {
    run("en", fixture::args, |d| {
        let page = show(d, "Performance");
        let ids = performance_ids(page);
        let n = d.native();
        // Twice the vertical centre, so that half pixels stay exact.
        let centre = |r: Rect| r.top + r.bottom;
        let combo = window(n.item(ids.decoder));
        let label = window(n.item(label_of(d, page, ids.decoder)));
        assert!(
            (centre(combo) - centre(label)).abs() <= 1,
            "combo {combo:?} label {label:?}"
        );

        let slider = n.item(ids.ram_slider);
        let level = || {
            let mut thumb = Rect::default();
            // SAFETY: TBM_GETTHUMBRECT writes one RECT into `thumb`, which outlives this synchronous send to this test's own control.
            unsafe {
                dialog_native::user32::send_message(
                    slider,
                    dialog_chrome::TBM_GETTHUMBRECT,
                    0,
                    std::ptr::from_mut(&mut thumb) as isize,
                );
            }
            assert!(thumb.bottom > thumb.top);
            let top = window(slider).top;
            let label = window(n.item(label_of(d, page, ids.ram_slider)));
            let off = (2 * top + thumb.top + thumb.bottom) - centre(label);
            assert!(off.abs() <= 2, "thumb {thumb:?} slider top {top} label {label:?}");
        };
        level();
        let before = window(slider);
        d.relayout_active_page();
        assert_eq!(window(slider), before, "a second layout keeps the slider");
        level();
        show(d, "General");
        show(d, "Performance");
        assert_eq!(window(slider), before, "hidden and shown again");
        level();
    });
}

#[test]
#[ignore = "native: needs desktop"]
fn a_very_long_version_is_cut_under_the_page_list() {
    let make = || {
        let mut args = fixture::args();
        args.options.version = Some("9999.9999.9999.99999-hostile-build-with-a-very-long-version-label".to_owned());
        args
    };
    run("en", make, |d| {
        assert_eq!(d.native().get_item_text(VERSION_ID), "9999.9999.9999.99999-ho\u{2026}");
    });
}

/// A synthetic `WM_DPICHANGED` keeping the window where it is.
fn set_dpi(d: &SettingsDialog, dpi: u32) {
    let suggested = window(d.hwnd());
    // SAFETY: WM_DPICHANGED reads the RECT during this synchronous send to this test's own dialog; the packed DPI is the same nonzero X and Y.
    unsafe {
        dialog_native::user32::send_message(
            d.hwnd(),
            0x02e0,
            ((dpi << 16) | dpi) as usize,
            std::ptr::from_ref(&suggested) as isize,
        );
    }
    assert_eq!(d.native().dpi(), dpi);
}

fn at_minimum_size_nothing_is_cut(language: &'static str, dpi: u32) {
    run(language, fixture::args, move |d| {
        let n = d.native();
        if dpi != 96 {
            set_dpi(d, dpi);
        }
        if n.work_area_client_width() < n.dx(460) {
            eprintln!("skipped: the monitor is too narrow for the minimum width at {dpi} DPI");
            return;
        }
        let min = DialogContent::minimum_client_size(d.content().as_ref(), n);
        assert!(min.0 >= n.dx(460), "{min:?}");
        // Lay out for exactly the minimum client size (after a synthetic DPI change the frame keeps the system's non-client sizes, so a resized window
        // would be a few pixels wider than on a real monitor).
        DialogContent::layout_controls(d.content().as_ref(), n, min.0, min.1);

        let page = show(d, "Performance");
        let value = window(n.item(performance_ids(page).ram_value));
        let viewport = window(n.item(viewport_id(page as i32)));
        assert!(value.right <= viewport.right, "value {value:?} viewport {viewport:?}");

        let files = show(d, "Files");
        let mut declared = FilesSettingsPage::new();
        let mut builder = SettingsPageBuilder::new(page_id_base(files as i32));
        declared.declare(&mut builder);
        for id in [declared.ids().raw_pair_mode, declared.ids().raw_full_decode] {
            let combo = window(n.item(id));
            let needed = builder.combo_items()[&id]
                .iter()
                .map(|text| n.measure_text_width(&text(), 0))
                .max()
                .expect("items")
                + 26 * dpi as i32 / 96;
            assert!(
                combo.right - combo.left >= needed,
                "{language} combo {id}: {} < {needed}",
                combo.right - combo.left
            );
        }
    });
}

#[test]
#[ignore = "native: needs desktop"]
fn at_the_minimum_size_the_ram_value_and_raw_combos_fit_in_english() {
    at_minimum_size_nothing_is_cut("en", 96);
}

#[test]
#[ignore = "native: needs desktop"]
fn at_the_minimum_size_the_ram_value_and_raw_combos_fit_in_vietnamese() {
    at_minimum_size_nothing_is_cut("vi", 96);
}

// Dialog units do not grow with the text exactly: 450 units fitted at 96 DPI and cut this combo box at 192 DPI.
#[test]
#[ignore = "native: needs desktop"]
fn at_the_minimum_size_the_raw_combos_fit_in_vietnamese_at_200_percent() {
    at_minimum_size_nothing_is_cut("vi", 192);
}
