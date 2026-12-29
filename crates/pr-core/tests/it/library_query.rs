//! The query model of saved filters. Rust-only, no C# counterpart.

use std::fs;
use std::sync::Arc;

use pr_core::edit::store::{EditBook, EditStore};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::Collection;
use pr_core::library::meta::{
    CaptureDay, ExifMeta, FlagValue, Loaded, PhotoMeta, SearchTexts, Stars, TextSearch, Texts, XmpMeta,
};
use pr_core::library::query::{
    CapturedRule, CollectionIndex, IsoRule, LastDays, MatchMode, Needs, PhotoFacts, PhotoKind, Query, RatingRule, Rule,
};
use pr_core::library::view::{Filter, MatchState};
use pr_core::metadata::TextField;
use pr_core::time::DateTimeUtc;
use pr_test_support::TempRoot;

use MatchState::{Match, NoMatch, Pending};

fn moment(text: &str) -> DateTimeUtc {
    DateTimeUtc::parse_json(text).expect("time").0
}

fn day(text: &str) -> CaptureDay {
    CaptureDay::of(moment(text))
}

fn stars(value: i64) -> Stars {
    Stars::from_value(value)
}

fn meta(exif: Option<ExifMeta>, xmp: XmpMeta) -> PhotoMeta {
    PhotoMeta {
        exif: Loaded::Ready(exif),
        xmp: Loaded::Ready(xmp),
    }
}

fn facts<'a>(members: &'a [&'a str], meta: Option<&'a PhotoMeta>) -> PhotoFacts<'a> {
    PhotoFacts {
        members,
        meta,
        edits: None,
        collections: None,
    }
}

fn one(rule: Rule) -> Query {
    Query {
        match_mode: MatchMode::All,
        rules: vec![rule],
    }
}

fn check(rule: Rule, facts: &PhotoFacts<'_>) -> MatchState {
    one(rule).matches(facts, day("2026-12-25T12:00:00"))
}

#[test]
fn rating_rules_compare_the_stars() {
    let photos: Vec<PhotoMeta> = [0, 1, 3, 4, 5, 5]
        .into_iter()
        .map(|value| {
            meta(
                None,
                XmpMeta {
                    rating: stars(value),
                    ..XmpMeta::default()
                },
            )
        })
        .collect();
    let count = |rule: RatingRule| {
        photos
            .iter()
            .filter(|photo| check(Rule::Rating(rule.clone()), &facts(&["C:\\p\\a.jpg"], Some(photo))) == Match)
            .count()
    };
    assert_eq!(count(RatingRule::AtLeast(stars(4))), 3);
    assert_eq!(count(RatingRule::AtMost(stars(1))), 2);
    assert_eq!(count(RatingRule::Equals(stars(5))), 2);
    assert_eq!(count(RatingRule::In(vec![stars(0), stars(3)])), 2);
}

#[test]
fn iso_rules_include_their_ends_and_need_a_value() {
    let with = |iso: Option<i32>| {
        meta(
            Some(ExifMeta {
                iso,
                ..ExifMeta::default()
            }),
            XmpMeta::default(),
        )
    };
    let photos = [with(Some(100)), with(Some(400)), with(Some(1600)), with(None)];
    let found = |rule: IsoRule| -> Vec<bool> {
        photos
            .iter()
            .map(|photo| check(Rule::Iso(rule.clone()), &facts(&["a.jpg"], Some(photo))) == Match)
            .collect()
    };
    assert_eq!(found(IsoRule::AtLeast(400)), [false, true, true, false]);
    assert_eq!(found(IsoRule::AtMost(400)), [true, true, false, false]);
    assert_eq!(found(IsoRule::Between(100, 400)), [true, true, false, false]);
    assert_eq!(found(IsoRule::In(vec![100, 1600])), [true, false, true, false]);
}

#[test]
fn last_days_ends_with_today_and_counts_it() {
    assert_eq!(LastDays::new(0), None);
    assert_eq!(LastDays::new(3651), None);
    assert_eq!(LastDays::new(1).map(LastDays::get), Some(1));
    assert_eq!(LastDays::new(3650).map(LastDays::get), Some(3650));

    let taken = |text: &str| {
        meta(
            Some(ExifMeta {
                captured: Some(moment(text)),
                ..ExifMeta::default()
            }),
            XmpMeta::default(),
        )
    };
    let week = Rule::Captured(CapturedRule::LastDays(LastDays::new(7).expect("days")));
    for (text, expected) in [
        ("2026-12-18T23:59:59", NoMatch),
        ("2026-12-19T00:00:00", Match),
        ("2026-12-25T23:59:59", Match),
        ("2026-12-26T00:00:00", NoMatch),
        ("9999-12-31T00:00:00", NoMatch),
    ] {
        assert_eq!(
            check(week.clone(), &facts(&["a.jpg"], Some(&taken(text)))),
            expected,
            "{text}"
        );
    }
}

#[test]
fn captured_between_and_days_use_the_calendar_day() {
    let photo = meta(
        Some(ExifMeta {
            captured: Some(moment("2026-12-20T18:30:00")),
            ..ExifMeta::default()
        }),
        XmpMeta::default(),
    );
    let facts = facts(&["a.jpg"], Some(&photo));
    let (before, on, after) = (
        day("2026-12-19T00:00:00"),
        day("2026-12-20T00:00:00"),
        day("2026-12-21T00:00:00"),
    );
    for (rule, expected) in [
        (CapturedRule::Between(on, on), Match),
        (CapturedRule::Between(before, after), Match),
        (CapturedRule::Between(after, after), NoMatch),
        (CapturedRule::Between(after, before), NoMatch),
        (CapturedRule::Days(vec![before, on]), Match),
        (CapturedRule::Days(vec![before, after]), NoMatch),
    ] {
        assert_eq!(check(Rule::Captured(rule.clone()), &facts), expected, "{rule:?}");
    }
}

#[test]
fn text_rules_ignore_case() {
    let photo = meta(
        Some(ExifMeta {
            camera: Some("Acme X1".to_owned()),
            lens: Some("50mm".to_owned()),
            ..ExifMeta::default()
        }),
        XmpMeta {
            label: Some("Red".to_owned()),
            flag: FlagValue::Pick,
            ..XmpMeta::default()
        },
    );
    let facts = facts(&["a.jpg"], Some(&photo));
    for (rule, expected) in [
        (Rule::Camera(vec!["ACME x1".to_owned()]), Match),
        (Rule::Camera(vec!["Acme".to_owned()]), NoMatch),
        (Rule::Lens(vec!["85mm".to_owned(), "50MM".to_owned()]), Match),
        (Rule::Label(vec![Some("RED".to_owned())]), Match),
        (Rule::Label(vec![None]), NoMatch),
        (Rule::Flag(vec![FlagValue::Reject, FlagValue::Pick]), Match),
        (Rule::Flag(vec![FlagValue::Reject]), NoMatch),
        (Rule::MissingExif, NoMatch),
    ] {
        assert_eq!(check(rule.clone(), &facts), expected, "{rule:?}");
    }
    let bare = meta(None, XmpMeta::default());
    let bare = self::facts(&["a.jpg"], Some(&bare));
    assert_eq!(check(Rule::MissingExif, &bare), Match);
    assert_eq!(check(Rule::Label(vec![None]), &bare), Match);
    assert_eq!(check(Rule::Camera(vec!["Acme X1".to_owned()]), &bare), NoMatch);
}

#[test]
fn title_caption_and_creator_rules_search_their_own_text_and_wait_for_unknown_ones() {
    let mut texts = SearchTexts::default();
    texts.set(TextField::Title, &["Old Harbour".to_owned()]);
    texts.set(TextField::Caption, &["Boats at dawn".to_owned()]);
    texts.set(TextField::Creator, &["Ann Lee".to_owned(), "Bo".to_owned()]);
    let with = |texts: Texts| {
        meta(
            None,
            XmpMeta {
                texts,
                ..XmpMeta::default()
            },
        )
    };
    let full = with(Texts::from(texts));
    let bare = with(Texts::None);
    let old = with(Texts::Unknown);
    let found = |field, part: &str, photo: &PhotoMeta| {
        check(Rule::Text(field, part.to_owned()), &facts(&["a.jpg"], Some(photo)))
    };
    for (field, part, expected) in [
        (TextSearch::Title, "harbOUR", Match),
        (TextSearch::Title, "dawn", NoMatch),
        (TextSearch::Caption, "DAWN", Match),
        (TextSearch::Creator, "lee", Match),
        (TextSearch::Creator, "bo", Match),
        (TextSearch::Creator, "harbour", NoMatch),
    ] {
        assert_eq!(found(field, part, &full), expected, "{field:?} {part}");
        assert_eq!(found(field, part, &bare), NoMatch);
        assert_eq!(found(field, part, &old), Pending);
    }
    let rule = Rule::Text(TextSearch::Title, "x".to_owned());
    assert_eq!(check(rule.clone(), &facts(&["a.jpg"], None)), Pending);
    assert!(one(rule.clone()).needs().xmp && one(rule).searches_texts());
    assert!(!one(Rule::MissingExif).searches_texts());
}

#[test]
fn name_folder_and_kind_rules_read_only_the_paths() {
    let pair = ["D:\\Shoot\\Day1\\IMG_01.JPG", "D:\\Shoot\\Day1\\IMG_01.CR2"];
    let pair = facts(&pair, None);
    let under = |folder: &str| Rule::FolderUnder(folder.to_owned());
    for (rule, expected) in [
        (Rule::NameContains("img_0".to_owned()), Match),
        (Rule::NameContains(".cr2".to_owned()), Match),
        (Rule::NameContains("Day1".to_owned()), NoMatch),
        (under("d:\\shoot"), Match),
        (under("D:/Shoot/Day1/"), Match),
        (under("D:\\"), Match),
        (under("D:\\Shoot\\Day"), NoMatch),
        (under(""), NoMatch),
        (Rule::Kind(PhotoKind::Jpeg), Match),
        (Rule::Kind(PhotoKind::Raw), Match),
        (Rule::Kind(PhotoKind::Other), NoMatch),
    ] {
        assert_eq!(check(rule.clone(), &pair), expected, "{rule:?}");
    }
    assert_eq!(PhotoKind::of("a.png"), PhotoKind::Other);

    // A UNC path starts with a separator, which an empty folder must not match.
    let share = ["\\\\server\\share\\a.jpg"];
    let share = facts(&share, None);
    for (folder, expected) in [
        ("", NoMatch),
        ("\\", NoMatch),
        ("/", NoMatch),
        ("\\\\server\\share", Match),
    ] {
        assert_eq!(check(under(folder), &share), expected, "{folder:?}");
    }
}

#[test]
fn collection_rule_takes_either_file_of_a_pair() {
    let index = CollectionIndex::new(&[Collection {
        name: "Best".to_owned(),
        members: vec!["D:\\p\\A.CR2".to_owned()],
    }]);
    let pair = ["D:\\p\\a.jpg", "D:\\p\\a.cr2"];
    let other = ["D:\\p\\b.jpg"];
    let loaded = |members| PhotoFacts {
        collections: Some(&index),
        ..facts(members, None)
    };
    let best = Rule::Collection("BEST".to_owned());
    assert_eq!(check(best.clone(), &loaded(&pair)), Match);
    assert_eq!(check(best.clone(), &loaded(&other)), NoMatch);
    assert_eq!(check(Rule::Collection("Gone".to_owned()), &loaded(&pair)), NoMatch);
    assert_eq!(check(best, &facts(&pair, None)), Pending);
}

fn edit_book() -> EditBook {
    let entry = |path: &str, extra: &str| {
        let hash = "0".repeat(64);
        let path = path.replace('\\', "\\\\");
        format!(r#"{{"path":"{path}","hash":"{hash}","length":1{extra}}}"#)
    };
    let entries = [
        entry("D:\\p\\edited.jpg", r#","exposure":10"#),
        entry("D:\\p\\developed.jpg", r#","develop":{"highlights":-5}"#),
        entry("D:\\p\\neutral.jpg", ""),
        entry("D:\\p\\gone.jpg", r#","exposure":10,"gone":true"#),
        entry("D:\\p\\newer.jpg", r#","develop":{"process":99}"#),
        entry("D:\\p\\gone-neutral.jpg", r#","gone":true"#),
        entry("D:\\p\\gone-newer.jpg", r#","develop":{"process":99},"gone":true"#),
    ];
    let root = TempRoot::new("query-edits");
    let file = root.path().join("edits.json");
    fs::write(&file, format!(r#"{{"version":1,"edits":[{}]}}"#, entries.join(","))).expect("write");
    EditStore::new(Arc::new(PhysicalFileSystem), file).load().expect("load")
}

#[test]
fn edited_rule_ignores_neutral_entries_and_cannot_tell_from_a_gone_or_unreadable_one() {
    let book = edit_book();
    let found = |wanted: bool, members: &[&str]| {
        let facts = PhotoFacts {
            edits: Some(&book),
            ..facts(members, None)
        };
        check(Rule::Edited(wanted), &facts)
    };
    for (name, expected) in [
        ("D:\\p\\edited.jpg", Match),
        ("D:\\P\\DEVELOPED.JPG", Match),
        ("D:\\p\\neutral.jpg", NoMatch),
        ("D:\\p\\gone.jpg", Pending),
        ("D:\\p\\gone-neutral.jpg", NoMatch),
        ("D:\\p\\gone-newer.jpg", Pending),
        ("D:\\p\\none.jpg", NoMatch),
        ("D:\\p\\newer.jpg", Pending),
    ] {
        assert_eq!(found(true, &[name]), expected, "{name}");
    }
    assert_eq!(found(false, &["D:\\p\\neutral.jpg"]), Match);
    assert_eq!(found(false, &["D:\\p\\edited.jpg"]), NoMatch);
    assert_eq!(found(false, &["D:\\p\\newer.jpg"]), Pending);
    assert_eq!(found(false, &["D:\\p\\gone.jpg"]), Pending);
    assert_eq!(found(true, &["D:\\p\\gone.jpg", "D:\\p\\edited.jpg"]), Match);
    assert_eq!(found(true, &["D:\\p\\newer.jpg", "D:\\p\\edited.jpg"]), Match);
}

#[test]
fn edited_rule_without_a_loaded_book_is_pending() {
    for wanted in [true, false] {
        assert_eq!(check(Rule::Edited(wanted), &facts(&["a.jpg"], None)), Pending);
    }
}

#[test]
fn all_and_any_truth_tables() {
    let photo = PhotoMeta {
        exif: Loaded::Ready(Some(ExifMeta {
            camera: Some("A".to_owned()),
            ..ExifMeta::default()
        })),
        xmp: Loaded::Pending,
    };
    let facts = facts(&["a.jpg"], Some(&photo));
    let rule = |state: MatchState| match state {
        Match => Rule::Camera(vec!["A".to_owned()]),
        NoMatch => Rule::Camera(vec!["B".to_owned()]),
        Pending => Rule::Rating(RatingRule::AtLeast(Stars::UNRATED)),
    };
    let result = |match_mode: MatchMode, states: &[MatchState]| {
        let rules = states.iter().map(|&state| rule(state)).collect();
        Query { match_mode, rules }.matches(&facts, day("2026-12-25T00:00:00"))
    };
    for (first, second, all, any) in [
        (Match, Match, Match, Match),
        (Match, NoMatch, NoMatch, Match),
        (Match, Pending, Pending, Match),
        (NoMatch, Match, NoMatch, Match),
        (NoMatch, NoMatch, NoMatch, NoMatch),
        (NoMatch, Pending, NoMatch, Pending),
        (Pending, Match, Pending, Match),
        (Pending, NoMatch, NoMatch, Pending),
        (Pending, Pending, Pending, Pending),
    ] {
        assert_eq!(
            result(MatchMode::All, &[first, second]),
            all,
            "all {first:?} {second:?}"
        );
        assert_eq!(
            result(MatchMode::Any, &[first, second]),
            any,
            "any {first:?} {second:?}"
        );
    }
    assert_eq!(result(MatchMode::All, &[]), Match);
    assert_eq!(result(MatchMode::Any, &[]), NoMatch);
}

#[test]
fn needs_names_what_the_rules_read() {
    assert_eq!(Query::default().needs(), Needs::default());
    let paths_only = Query {
        match_mode: MatchMode::Any,
        rules: vec![
            Rule::NameContains("a".to_owned()),
            Rule::FolderUnder("D:\\p".to_owned()),
            Rule::Kind(PhotoKind::Raw),
        ],
    };
    assert_eq!(paths_only.needs(), Needs::default());
    let none = Needs::default();
    for (rule, expected) in [
        (Rule::MissingExif, Needs { exif: true, ..none }),
        (Rule::Iso(IsoRule::AtLeast(1)), Needs { exif: true, ..none }),
        (Rule::Flag(Vec::new()), Needs { xmp: true, ..none }),
        (Rule::Edited(true), Needs { edits: true, ..none }),
        (
            Rule::Collection("a".to_owned()),
            Needs {
                collections: true,
                ..none
            },
        ),
    ] {
        assert_eq!(one(rule.clone()).needs(), expected, "{rule:?}");
    }
}

/// Photo `i` of a mixed folder: every field varies with its own period, unread and missing values included.
fn generated(i: usize) -> Option<PhotoMeta> {
    let text = |values: [&str; 2], at: usize| values.get(at % 3).map(|value| (*value).to_owned());
    let exif = (i % 7 != 1).then(|| ExifMeta {
        camera: text(["Acme X1", "ACME X1"], i / 2),
        lens: text(["50mm", "85mm"], i / 3),
        iso: [Some(100), Some(400), None].get(i % 3).copied().flatten(),
        captured: (i % 4 != 0).then(|| {
            moment(if i % 8 < 4 {
                "2026-12-19T10:00:00"
            } else {
                "2026-12-20T10:00:00"
            })
        }),
    });
    let xmp = XmpMeta {
        rating: stars((i % 6) as i64),
        flag: FlagValue::ALL.get(i / 5 % 4).copied().unwrap_or_default(),
        label: text(["Red", "red"], i / 7),
        keywords: match i % 4 {
            0 => Vec::new(),
            1 => vec!["Sea".to_owned()],
            2 => vec!["sea".to_owned(), "Port".to_owned()],
            _ => vec!["City".to_owned()],
        }
        .into(),
        texts: Texts::None,
    };
    (i % 11 != 0).then_some(PhotoMeta {
        exif: if i % 9 == 0 {
            Loaded::Pending
        } else {
            Loaded::Ready(exif)
        },
        xmp: if i % 5 == 0 {
            Loaded::Pending
        } else {
            Loaded::Ready(xmp)
        },
    })
}

#[test]
fn from_filter_decides_like_the_filter() {
    let filters = [
        Filter::default(),
        Filter {
            cameras: vec!["acme x1".to_owned()],
            ..Filter::default()
        },
        Filter {
            lenses: vec!["50MM".to_owned(), "85mm".to_owned()],
            isos: vec![100],
            ..Filter::default()
        },
        Filter {
            days: vec![day("2026-12-19T00:00:00")],
            ratings: vec![stars(3), stars(5)],
            ..Filter::default()
        },
        Filter {
            missing_exif: true,
            flags: vec![FlagValue::Pick, FlagValue::Unknown],
            ..Filter::default()
        },
        Filter {
            missing_exif: true,
            cameras: vec!["Acme X1".to_owned()],
            ..Filter::default()
        },
        Filter {
            labels: vec![None, Some("RED".to_owned())],
            ..Filter::default()
        },
        Filter {
            keywords: vec![Some("SEA".to_owned())],
            ..Filter::default()
        },
        Filter {
            keywords: vec![None, Some("port".to_owned())],
            isos: vec![400],
            ..Filter::default()
        },
        Filter {
            cameras: vec!["Acme X1".to_owned()],
            isos: vec![400],
            ratings: vec![stars(1), stars(4)],
            labels: vec![Some("red".to_owned())],
            ..Filter::default()
        },
    ];
    let mut seen = [false; 3];
    for filter in &filters {
        let query = Query::from_filter(filter);
        for i in 0..200 {
            let photo = generated(i);
            let expected = filter.matches(photo.as_ref());
            let actual = query.matches(&facts(&["a.jpg"], photo.as_ref()), day("2026-12-25T00:00:00"));
            assert_eq!(actual, expected, "photo {i}, {filter:?}");
            seen[match expected {
                Match => 0,
                NoMatch => 1,
                Pending => 2,
            }] = true;
        }
    }
    assert_eq!(seen, [true; 3]);
}
