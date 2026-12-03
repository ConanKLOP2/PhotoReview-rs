//! Rust-only: the General page with the Appearance group (no C# test). The C# page itself is covered by `settings_page_general.rs` and the golden by name.
#![allow(dead_code)]

#[path = "common/settings_builder_fixture.rs"]
mod settings_builder_fixture;
#[path = "common/settings_page_fixture.rs"]
mod settings_page_fixture;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use pr_app::theme::ThemeChoice;
use pr_platform_win::dialogs::settings::{
    builder::inputs::SettingsPageBuilder,
    page_view::SettingsPageView,
    pages::general::GeneralSettingsPage,
    pages::general_appearance::{AppearanceApplier, GeneralAppearancePage},
};

/// Records every `apply` and answers `current` from the last one (the real applier sets the active theme the same way).
struct Recorder {
    applied: RefCell<Vec<ThemeChoice>>,
    current: Cell<ThemeChoice>,
}

impl Recorder {
    fn new(current: ThemeChoice) -> Rc<Self> {
        Rc::new(Self {
            applied: RefCell::new(Vec::new()),
            current: Cell::new(current),
        })
    }
}

impl AppearanceApplier for Recorder {
    fn apply(&self, choice: ThemeChoice) {
        self.applied.borrow_mut().push(choice);
        self.current.set(choice);
    }
    fn current(&self) -> ThemeChoice {
        self.current.get()
    }
}

fn page_over(recorder: &Rc<Recorder>) -> GeneralAppearancePage {
    GeneralAppearancePage::with_parts(GeneralSettingsPage::new(), recorder.clone())
}

#[test]
fn declare_keeps_the_csharp_ids_and_adds_one_group_with_four_choices_at_the_end() {
    let recorder = Recorder::new(ThemeChoice::IosAuto);
    let mut page = page_over(&recorder);
    let mut builder = SettingsPageBuilder::new(1000);
    page.declare(&mut builder);
    assert_eq!(page.key(), "General");
    // The ids the C# page allocates are the ones of the C# golden.
    let mut reference = GeneralSettingsPage::new();
    let mut reference_builder = SettingsPageBuilder::new(1000);
    reference.declare(&mut reference_builder);
    assert_eq!(reference.ids().language_group, 1001);
    assert_eq!(reference.ids().language, 1003);
    // Same builder base: the C# controls come first, so ours follow them.
    let last_csharp_id = reference.ids().shell_remove;
    let ids = page.appearance_ids();
    assert!(ids.group > last_csharp_id, "the new group is after every C# control");
    assert_eq!(ids.combo, ids.group + 2, "group box, combo label, combo");
    let items = builder.combo_items().get(&ids.combo).expect("combo items");
    let labels: Vec<String> = items.iter().map(|text| text()).collect();
    assert_eq!(labels, pr_app::theme::texts::choice_labels());
    assert_eq!(labels.len(), ThemeChoice::ALL.len());
}

#[test]
fn attach_shows_the_choice_in_force() {
    for choice in ThemeChoice::ALL {
        let recorder = Recorder::new(choice);
        let mut page = page_over(&recorder);
        let mut builder = SettingsPageBuilder::new(1000);
        page.declare(&mut builder);
        let host = settings_page_fixture::PageHost::new();
        host.configure_from(&builder);
        page.attach(host.context());
        assert_eq!(host.combo_index(page.appearance_ids().combo), choice.index() as i32);
        assert_eq!((page.selected(), page.committed()), (choice, choice));
        assert!(recorder.applied.borrow().is_empty(), "opening applies nothing");
    }
}

#[test]
fn selecting_a_choice_applies_it_live_and_an_unchanged_or_bad_index_does_nothing() {
    let recorder = Recorder::new(ThemeChoice::IosAuto);
    let page = page_over(&recorder);
    page.select_index(ThemeChoice::IosDark.index() as i32);
    assert_eq!(*recorder.applied.borrow(), vec![ThemeChoice::IosDark]);
    page.select_index(ThemeChoice::IosDark.index() as i32);
    page.select_index(-1);
    page.select_index(99);
    assert_eq!(recorder.applied.borrow().len(), 1);
    assert_eq!(page.selected(), ThemeChoice::IosDark);
    assert_eq!(page.committed(), ThemeChoice::IosAuto, "not permanent before Save");
}

#[test]
fn closing_without_save_restores_the_previous_choice() {
    // C#-less: Cancel restores the previous theme.
    let recorder = Recorder::new(ThemeChoice::ClassicDark);
    let mut page = page_over(&recorder);
    page.select_index(ThemeChoice::IosLight.index() as i32);
    page.select_index(ThemeChoice::IosDark.index() as i32);
    page.on_closed();
    assert_eq!(
        *recorder.applied.borrow(),
        vec![ThemeChoice::IosLight, ThemeChoice::IosDark, ThemeChoice::ClassicDark]
    );
    assert_eq!(page.selected(), ThemeChoice::ClassicDark);
}

#[test]
fn save_keeps_the_choice_and_closing_afterwards_restores_nothing() {
    let recorder = Recorder::new(ThemeChoice::IosAuto);
    let mut page = page_over(&recorder);
    page.select_index(ThemeChoice::IosLight.index() as i32);
    page.on_saved();
    assert_eq!(page.committed(), ThemeChoice::IosLight);
    page.on_closed();
    assert_eq!(
        *recorder.applied.borrow(),
        vec![ThemeChoice::IosLight],
        "no restore after a save"
    );
}

#[test]
fn apply_then_a_later_change_then_cancel_goes_back_to_the_applied_choice() {
    let recorder = Recorder::new(ThemeChoice::IosAuto);
    let mut page = page_over(&recorder);
    page.select_index(ThemeChoice::IosLight.index() as i32);
    page.on_saved(); // the Apply button
    page.select_index(ThemeChoice::ClassicDark.index() as i32);
    page.on_closed(); // Cancel
    assert_eq!(page.selected(), ThemeChoice::IosLight);
    assert_eq!(recorder.applied.borrow().last(), Some(&ThemeChoice::IosLight));
}

#[test]
fn only_a_selection_change_of_the_combo_reads_it_and_other_commands_go_to_the_csharp_page() {
    const CBN_SELCHANGE: u32 = 1;
    let recorder = Recorder::new(ThemeChoice::IosAuto);
    let mut page = page_over(&recorder);
    let mut builder = SettingsPageBuilder::new(1000);
    page.declare(&mut builder);
    let host = settings_page_fixture::PageHost::new();
    host.configure_from(&builder);
    page.attach(host.context());
    let combo = page.appearance_ids().combo;
    host.put_combo_index(combo, ThemeChoice::ClassicDark.index() as i32);
    // CBN_DROPDOWN (7) and friends are handled (swallowed) without applying.
    assert!(page.on_command(combo, 7));
    assert!(recorder.applied.borrow().is_empty());
    assert!(page.on_command(combo, CBN_SELCHANGE));
    assert_eq!(*recorder.applied.borrow(), vec![ThemeChoice::ClassicDark]);
    // A control of the C# page is not ours: an unknown id is not handled by either.
    assert!(!page.on_command(1, 0));
}
