//! The "Filter and sort" submenu model (`docs/LIGHTROOM-PLAN.md`, L6). Rust-only, no C# counterpart. Pure.

use pr_app::menus::library::{self, FacetValue, LibraryAction, LibraryMenu, LibraryMenuState, MAX_VALUES};
use pr_app::menus::model::{MenuItemKind, MenuItemModel};
use pr_core::library::meta::{FlagValue, Stars};
use pr_core::library::view::{FacetCounts, Filter, SortKey, SortSpec};

fn many_values(language: &str) -> LibraryMenuState {
    let counts = FacetCounts {
        cameras: (0..150).map(|i| (format!("Camera {i:03}"), 2)).collect(),
        lenses: vec![(format!("R&D\tLens {}", "x".repeat(200)), 1)],
        isos: vec![(100, 3), (i32::MAX, 1)],
        missing_exif: 7,
        ratings: [4, 0, 0, 0, 0, 9],
        flags: [1, 0, 0, 2],
        labels: vec![(None, 5), (Some("Rouge".to_owned()), 2)],
        ..FacetCounts::default()
    };
    LibraryMenuState {
        total: 500,
        shown: 34,
        filter: Filter {
            cameras: vec!["camera 140".to_owned(), "Gone".to_owned()],
            ratings: vec![Stars::MAX],
            ..Filter::default()
        },
        counts,
        rating: true,
        language: language.to_owned(),
        ..LibraryMenuState::default()
    }
}

fn root(menu: &LibraryMenu) -> &MenuItemModel {
    assert_eq!(menu.items.len(), 2);
    assert_eq!(menu.items[0].kind, MenuItemKind::Separator);
    &menu.items[1]
}

fn child<'a>(item: &'a MenuItemModel, id: &str) -> &'a MenuItemModel {
    item.children
        .iter()
        .find(|child| child.id == id)
        .unwrap_or_else(|| panic!("no {id} in {}", item.id))
}

fn all_items(items: &[MenuItemModel]) -> Vec<&MenuItemModel> {
    items
        .iter()
        .flat_map(|item| std::iter::once(item).chain(all_items(&item.children)))
        .collect()
}

#[test]
fn a_menu_with_many_values_lists_counts_marks_and_a_clear_entry_in_english_and_vietnamese() {
    for (language, title, shown, unrated) in [
        ("en", "Filter and sort", "34/500 shown", "Unrated (4)"),
        ("vi", "Lọc và sắp xếp", "Đang hiện 34/500", "Chưa xếp sao (4)"),
    ] {
        let menu = library::entries(&many_values(language));
        let root = root(&menu);
        assert_eq!(root.text, title);
        assert!(root.is_checked);
        assert_eq!(child(root, "Library.Shown").text, shown);
        assert!(!child(root, "Library.Shown").is_enabled);
        assert!(child(root, "Library.Clear").is_enabled);

        let cameras = child(root, "Library.Camera");
        assert!(cameras.is_checked);
        // The first 100, the two ticked ones above the cap (one of them no photo has), and the note.
        assert_eq!(cameras.children.len(), MAX_VALUES + 3);
        let ticked: Vec<&str> = cameras
            .children
            .iter()
            .filter(|c| c.is_checked)
            .map(|c| c.text.as_str())
            .collect();
        assert_eq!(ticked, ["Camera 140 (2)", "Gone (0)"]);
        assert!(!cameras.children.last().unwrap().is_enabled);

        let lens = &child(root, "Library.Lens").children[0];
        assert!(
            !lens.text.contains('\t') && lens.text.ends_with("… (1)"),
            "{}",
            lens.text
        );
        assert_eq!(child(root, "Library.Rating").children[0].text, unrated);
        assert_eq!(child(root, "Library.Flag").children.len(), 2);
        assert_eq!(child(root, "Library.Label").children[1].text, "Rouge (2)");

        let mut ids: Vec<&str> = all_items(&menu.items).iter().map(|i| i.id.as_str()).collect();
        let count = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), count, "ids are unique");
        // Every enabled command does something.
        for item in all_items(&menu.items) {
            if item.is_enabled && matches!(item.kind, MenuItemKind::Command | MenuItemKind::Toggle) {
                assert!(menu.action(&item.id).is_some(), "{}", item.id);
            }
        }
    }
}

#[test]
fn unread_values_offer_reading_and_reading_shows_the_progress() {
    let mut state = LibraryMenuState {
        total: 500,
        shown: 500,
        counts: FacetCounts {
            exif_pending: 500,
            ..FacetCounts::default()
        },
        language: "en".to_owned(),
        ..LibraryMenuState::default()
    };
    let menu = library::entries(&state);
    assert_eq!(menu.action("Library.Read"), Some(&LibraryAction::Read));
    assert!(!child(root(&menu), "Library.Clear").is_enabled);
    assert!(!root(&menu).is_checked);
    // Rating is off: neither its facets nor its sort.
    let ids: Vec<&str> = all_items(&menu.items).iter().map(|i| i.id.as_str()).collect();
    assert!(!ids.iter().any(|id| id.contains("Rating")), "{ids:?}");

    state.reading = 380;
    let menu = library::entries(&state);
    assert_eq!(menu.action("Library.Read"), None);
    assert_eq!(
        child(root(&menu), "Library.Reading").text,
        "Reading photo information: 120/500"
    );
}

#[test]
fn a_shown_collection_can_be_cleared_from_the_filter_menu() {
    let state = LibraryMenuState {
        total: 2,
        shown: 1,
        language: "en".to_owned(),
        collection_active: true,
        ..LibraryMenuState::default()
    };
    let menu = library::entries(&state);
    assert!(child(root(&menu), "Library.Clear").is_enabled);
    assert!(root(&menu).is_checked);
}

#[test]
fn the_sort_menu_marks_the_key_and_the_direction() {
    let state = LibraryMenuState {
        total: 1,
        shown: 1,
        sort: Some(SortSpec {
            key: SortKey::Iso,
            descending: true,
        }),
        ..LibraryMenuState::default()
    };
    let menu = library::entries(&state);
    let sort = child(root(&menu), "Library.Sort");
    let ticked: Vec<&str> = sort
        .children
        .iter()
        .filter(|c| c.is_checked)
        .map(|c| c.id.as_str())
        .collect();
    assert_eq!(ticked, ["Library.Sort.Iso", "Library.Sort.Descending"]);
    assert_eq!(menu.action("Library.Sort.Folder"), Some(&LibraryAction::Sort(None)));
    assert!(child(root(&menu), "Library.Clear").is_enabled);
}

#[test]
fn toggling_a_value_adds_and_removes_it_without_regard_to_case() {
    let mut filter = Filter::default();
    FacetValue::Camera("Nikon".to_owned()).toggle(&mut filter);
    FacetValue::Flag(FlagValue::Pick).toggle(&mut filter);
    FacetValue::Label(None).toggle(&mut filter);
    FacetValue::MissingExif.toggle(&mut filter);
    assert_eq!(filter.cameras, ["Nikon"]);
    assert!(filter.missing_exif);

    FacetValue::Camera("NIKON".to_owned()).toggle(&mut filter);
    FacetValue::Flag(FlagValue::Pick).toggle(&mut filter);
    FacetValue::Label(None).toggle(&mut filter);
    FacetValue::MissingExif.toggle(&mut filter);
    assert_eq!(filter, Filter::default());
}

#[test]
fn the_keyword_facet_lists_no_keyword_first_and_keeps_a_ticked_word_no_photo_has() {
    let mut state = LibraryMenuState {
        total: 9,
        shown: 9,
        counts: FacetCounts {
            keywords: vec![(None, 4), (Some("beach".to_owned()), 2), (Some("sea".to_owned()), 1)],
            ..FacetCounts::default()
        },
        filter: Filter {
            keywords: vec![Some("BEACH".to_owned()), Some("gone".to_owned())],
            ..Filter::default()
        },
        rating: true,
        language: "en".to_owned(),
        ..LibraryMenuState::default()
    };
    let menu = library::entries(&state);
    let facet = child(root(&menu), "Library.Keyword");
    assert_eq!(facet.text, "Keyword");
    let listed: Vec<(&str, &str, bool)> = facet
        .children
        .iter()
        .map(|item| (item.id.as_str(), item.text.as_str(), item.is_checked))
        .collect();
    assert_eq!(
        listed,
        [
            ("Library.Keyword.0", "No keywords (4)", false),
            ("Library.Keyword.1", "beach (2)", true),
            ("Library.Keyword.2", "sea (1)", false),
            ("Library.Keyword.3", "gone (0)", true),
        ]
    );
    assert!(child(root(&menu), "Library.Clear").is_enabled);

    // The word no photo has can be unticked.
    let Some(LibraryAction::Toggle(value)) = menu.action("Library.Keyword.3") else {
        panic!("a toggle");
    };
    value.toggle(&mut state.filter);
    assert_eq!(state.filter.keywords, [Some("BEACH".to_owned())]);
    FacetValue::Keyword(None).toggle(&mut state.filter);
    assert_eq!(state.filter.keywords, [Some("BEACH".to_owned()), None]);

    // With rating off the facet stays only while a word is ticked.
    state.rating = false;
    assert!(
        root(&library::entries(&state))
            .children
            .iter()
            .any(|c| c.id == "Library.Keyword")
    );
    state.filter = Filter::default();
    assert!(
        !root(&library::entries(&state))
            .children
            .iter()
            .any(|c| c.id == "Library.Keyword")
    );
}
