//! UI review 2026-12-07, Settings window: the Rust-only display rules (ADR-D-2026-12-07-settings-ui-divergences). Pure: no window.
use pr_l10n::tr;
use pr_platform_win::dialogs::settings::builder::groups::{CheckElement, CheckFlowElement, GroupElement};
use pr_platform_win::dialogs::settings::builder::rows::{
    LayoutElement, RowElement, RowKind, SettingsLayoutElement, SettingsLayoutSurface,
};
use pr_platform_win::dialogs::settings::dialog::footer::floored_minimum_width;
use pr_platform_win::dialogs::settings::dialog::surface::slider_rect;
use pr_platform_win::dialogs::settings::presentation::{
    compact_warning, elide, shown_text, without_stop_after_ellipsis,
};
use std::collections::HashMap;

/// 1 dialog unit = 1 px, a character is 7 px wide, `untitled`/`uniform`/`combo` are the Rust-only answers.
#[derive(Default)]
struct Surface {
    texts: HashMap<i32, String>,
    placed: HashMap<i32, (i32, i32, i32, i32)>,
    untitled: bool,
    uniform: bool,
    combo: Option<i32>,
}

impl SettingsLayoutSurface for Surface {
    fn dx(&self, n: i32) -> i32 {
        n
    }
    fn dy(&self, n: i32) -> i32 {
        n
    }
    fn line_height(&self) -> i32 {
        16
    }
    fn field_height(&self) -> i32 {
        26
    }
    fn text_of(&self, id: i32) -> String {
        self.texts.get(&id).cloned().unwrap_or_default()
    }
    fn text_height(&self, _: i32, _: i32) -> i32 {
        16
    }
    fn text_width(&self, text: &str) -> i32 {
        text.chars().count() as i32 * 7
    }
    fn is_hidden(&self, _: i32) -> bool {
        false
    }
    fn combo_drop_height(&self, _: i32) -> i32 {
        100
    }
    fn place(&mut self, id: i32, x: i32, y: i32, w: i32, h: i32) {
        self.placed.insert(id, (x, y, w, h));
    }
    fn hide(&mut self, id: i32) {
        self.placed.remove(&id);
    }
    fn is_untitled_group(&self, _: i32) -> bool {
        self.untitled
    }
    fn combo_field_height(&self, _: i32) -> i32 {
        self.combo.unwrap_or_else(|| self.field_height())
    }
    fn uniform_check_columns(&self) -> bool {
        self.uniform
    }
}

#[test]
fn group_captions_that_repeat_a_page_title_are_not_shown() {
    for title in [
        tr::settings_nav_general(),
        tr::settings_nav_display(),
        tr::settings_nav_performance(),
        tr::settings_nav_diagnostics(),
    ] {
        assert_eq!(shown_text(true, &title), "", "{title}");
        assert_eq!(shown_text(false, &title), title, "only a group box loses it");
    }
    assert_eq!(shown_text(true, &tr::settings_group_zoom()), tr::settings_group_zoom());
}

#[test]
fn the_shortcuts_hint_line_starts_with_a_capital() {
    let hint = tr::settings_group_shortcuts_hint();
    let shown = shown_text(false, &hint);
    let first = hint.chars().next().expect("hint");
    assert!(first.is_lowercase(), "the catalog string is still lower case: {hint}");
    assert!(
        shown.starts_with(first.to_uppercase().next().expect("upper")),
        "{shown}"
    );
    assert_eq!(shown.to_lowercase(), hint.to_lowercase());
}

#[test]
fn elide_keeps_short_text_and_cuts_long_text_to_the_limit() {
    assert_eq!(elide("Beta", 40), "Beta");
    assert_eq!(elide(&"a".repeat(40), 40), "a".repeat(40));
    let cut = elide(&"\u{1ec7}".repeat(41), 40);
    assert_eq!(cut.chars().count(), 40);
    assert_eq!(cut, format!("{}\u{2026}", "\u{1ec7}".repeat(39)));
    assert_eq!(elide("abc", 0), "");
}

#[test]
fn a_short_warning_is_unchanged() {
    let text = "Duplicate key F9: Next, Previous.\r\nSecond  line";
    assert_eq!(compact_warning(text), text);
}

#[test]
fn a_long_warning_has_no_long_word_and_a_bounded_length() {
    let name = "A".repeat(90);
    let names = vec![name; 60].join(", ");
    let out = compact_warning(&format!("Duplicate key F9: {names}"));
    assert!(out.chars().count() <= 301, "{}", out.chars().count());
    assert!(out.ends_with('\u{2026}'));
    assert!(
        out.split_whitespace()
            .all(|word| word.trim_end_matches(',').chars().count() <= 40),
        "{out}"
    );
    let spaced = "word ".repeat(200);
    assert_eq!(
        compact_warning(&spaced).chars().count(),
        301,
        "no list separator: cut at the limit"
    );
}

#[test]
fn a_cut_name_keeps_its_comma_and_the_list_is_cut_after_a_whole_name() {
    let names: Vec<String> = (0..20).map(|i| format!("{i:02}{}", "A".repeat(60))).collect();
    let cut_names: Vec<String> = names.iter().map(|name| elide(name, 40)).collect();
    let short = compact_warning(&format!("Key F9: {}.", names[..2].join(", ")));
    assert_eq!(short, format!("Key F9: {}.", cut_names[..2].join(", ")));
    // 8 + 40 + 2 + 40 + ... : six whole names fit below 300 characters.
    let long = compact_warning(&format!("Key F9: {}.", names.join(", ")));
    assert_eq!(long, format!("Key F9: {}, \u{2026}", cut_names[..6].join(", ")));
}

#[test]
fn no_full_stop_follows_an_ellipsis() {
    assert_eq!(
        without_stop_after_ellipsis("Default: ab\u{2026}.".to_owned()),
        "Default: ab\u{2026}"
    );
    assert_eq!(
        without_stop_after_ellipsis("Default: Beta.".to_owned()),
        "Default: Beta."
    );
}

#[test]
fn the_minimum_width_floor_stops_at_the_work_area() {
    assert_eq!(floored_minimum_width(630, 805, 1904), 805, "room: the floor");
    assert_eq!(floored_minimum_width(630, 805, 700), 700, "small screen: what fits");
    assert_eq!(floored_minimum_width(630, 805, 500), 630, "never below the C# minimum");
}

#[test]
fn slider_rect_moves_a_thumb_near_the_top_to_the_middle() {
    assert_eq!(slider_rect(100, 60, 3, 25), (116, 44));
    assert_eq!(slider_rect(100, 60, 19, 41), (100, 60), "already centred");
    assert_eq!(slider_rect(100, 60, 30, 58), (100, 60), "low thumb");
    assert_eq!(slider_rect(100, 60, 0, 0), (100, 60), "no thumb rectangle");
}

#[test]
fn an_untitled_group_starts_its_content_below_the_frame_line() {
    let group = || GroupElement::new(1, vec![Box::new(CheckElement::new(2, 0)) as LayoutElement]);
    let mut titled = Surface::default();
    let titled_height = group().place(&mut titled, 0, 0, 400);
    assert_eq!(titled.placed[&2].1, 16 + 5);
    let mut untitled = Surface {
        untitled: true,
        ..Surface::default()
    };
    let untitled_height = group().place(&mut untitled, 0, 0, 400);
    assert_eq!(untitled.placed[&2].1, 16 / 2 + 7);
    assert_eq!(titled_height - untitled_height, (16 + 5) - (8 + 7));
}

#[test]
fn a_closed_combo_is_centred_on_its_label() {
    let mut surface = Surface {
        combo: Some(20),
        ..Surface::default()
    };
    RowElement::new(1, 2, RowKind::Combo, 0).place(&mut surface, 0, 0, 400);
    let (label, combo) = (surface.placed[&1], surface.placed[&2]);
    assert_eq!(2 * label.1 + label.3, 2 * combo.1 + 20);
    assert_eq!(combo.3, 26 + 100, "the window height still holds the drop-down list");
    let mut edit = Surface {
        combo: Some(20),
        ..Surface::default()
    };
    RowElement::new(1, 2, RowKind::Edit, 0).place(&mut edit, 0, 0, 400);
    assert_eq!(edit.placed[&2].1, 0, "an edit box keeps the field slot");
}

fn flow(width: i32) -> (Surface, i32) {
    let mut surface = Surface {
        uniform: true,
        ..Surface::default()
    };
    for (id, len) in [(1, 3), (2, 12), (3, 5), (4, 4), (5, 9), (6, 2), (7, 6)] {
        surface.texts.insert(id, "x".repeat(len));
    }
    let height = CheckFlowElement::new((1..=7).collect(), 0).place(&mut surface, 0, 0, width);
    (surface, height)
}

#[test]
fn check_boxes_of_a_flow_stand_in_equal_columns() {
    let (surface, height) = flow(320);
    // The widest text is 12 * 7 + 16 = 100 px: three columns of 100 with a 10 px gap.
    for id in 1..=7 {
        let (x, y, w, _) = surface.placed[&id];
        assert_eq!((x, y, w), (((id - 1) % 3) * 110, ((id - 1) / 3) * 22, 100), "box {id}");
    }
    assert_eq!(height, 2 * 22 + 18 + 5);
}

#[test]
fn a_narrow_flow_has_one_column_no_wider_than_the_page() {
    let (surface, height) = flow(60);
    for id in 1..=7 {
        let (x, y, w, _) = surface.placed[&id];
        assert_eq!((x, y, w), (0, (id - 1) * 22, 60), "box {id}");
    }
    assert_eq!(height, 6 * 22 + 18 + 5);
}
