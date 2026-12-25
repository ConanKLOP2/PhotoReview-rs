//! L1 filter and sort planner (Rust-only, no C# counterpart).

use std::collections::HashMap;

use pr_core::catalog::types::CatalogEntry;
use pr_core::library::meta::{CaptureDay, ExifMeta, FlagValue, Loaded, PhotoMeta, Stars, XmpMeta};
use pr_core::library::view::{Filter, SortKey, SortSpec, ViewPlan, facet_counts, facet_counts_of, plan_view};
use pr_core::time::DateTimeUtc;

/// A folder: entries in input order and what has been read for them.
struct Folder {
    entries: Vec<CatalogEntry>,
    meta: HashMap<String, PhotoMeta>,
}

impl Folder {
    fn new(photos: Vec<(&str, Option<PhotoMeta>)>) -> Folder {
        let mut entries = Vec::new();
        let mut meta = HashMap::new();
        for (name, value) in photos {
            let path = format!("C:\\p\\{name}");
            entries.push(CatalogEntry::new(path.clone()).unwrap());
            if let Some(value) = value {
                meta.insert(path, value);
            }
        }
        Folder { entries, meta }
    }

    fn plan(&self, filter: &Filter, sort: Option<SortSpec>) -> ViewPlan {
        plan_view(&self.entries, |e| self.meta.get(e.path()), filter, sort)
    }

    fn names(&self, indices: &[usize]) -> Vec<&str> {
        indices
            .iter()
            .map(|&i| &self.entries[i].path()["C:\\p\\".len()..])
            .collect()
    }

    fn visible(&self, filter: &Filter) -> Vec<&str> {
        self.names(&self.plan(filter, None).visible)
    }

    fn sorted(&self, key: SortKey, descending: bool) -> Vec<&str> {
        let plan = self.plan(&Filter::default(), Some(SortSpec { key, descending }));
        self.names(&plan.visible)
    }
}

/// `day` of January 2024 at `hour`.
fn at(day: i64, hour: i64) -> DateTimeUtc {
    const TICKS_PER_HOUR: i64 = 36_000_000_000;
    // 2024-01-01T00:00:00 in .NET ticks.
    const JAN_1_2024: i64 = 638_396_640_000_000_000;
    DateTimeUtc::from_ticks(JAN_1_2024 + ((day - 1) * 24 + hour) * TICKS_PER_HOUR).unwrap()
}

fn exif(camera: &str, lens: &str, iso: i32, captured: DateTimeUtc) -> ExifMeta {
    ExifMeta {
        camera: Some(camera.to_owned()),
        lens: Some(lens.to_owned()),
        iso: Some(iso),
        captured: Some(captured),
    }
}

fn xmp(rating: i64, flag: FlagValue, label: Option<&str>) -> XmpMeta {
    XmpMeta {
        rating: Stars::from_value(rating),
        flag,
        label: label.map(str::to_owned),
        ..XmpMeta::default()
    }
}

fn read(exif: Option<ExifMeta>, xmp: XmpMeta) -> Option<PhotoMeta> {
    Some(PhotoMeta {
        exif: Loaded::Ready(exif),
        xmp: Loaded::Ready(xmp),
    })
}

fn sample() -> Folder {
    Folder::new(vec![
        (
            "a10.jpg",
            read(
                Some(exif("Canon R5", "RF50", 100, at(1, 10))),
                xmp(3, FlagValue::Pick, Some("Red")),
            ),
        ),
        (
            "a2.jpg",
            read(
                Some(exif("canon r5", "RF85", 800, at(2, 9))),
                xmp(5, FlagValue::Reject, None),
            ),
        ),
        (
            "b1.jpg",
            read(
                Some(exif("Nikon Z6", "Z50", 100, at(2, 23))),
                xmp(0, FlagValue::Unflagged, Some("blue")),
            ),
        ),
        ("c1.jpg", read(None, XmpMeta::default())),
    ])
}

#[test]
fn empty_filter_shows_everything_in_input_order_without_reading() {
    let folder = Folder::new(vec![("b.jpg", None), ("a.jpg", None)]);
    let plan = folder.plan(&Filter::default(), None);
    assert_eq!(folder.names(&plan.visible), ["b.jpg", "a.jpg"]);
    assert!(plan.pending.is_empty() && plan.hidden.is_empty());
}

#[test]
fn each_facet_selects_with_or_inside_the_group() {
    let folder = sample();
    let cases: Vec<(Filter, Vec<&str>)> = vec![
        (
            Filter {
                cameras: vec!["CANON R5".into()],
                ..Filter::default()
            },
            vec!["a10.jpg", "a2.jpg"],
        ),
        (
            Filter {
                lenses: vec!["rf50".into(), "Z50".into()],
                ..Filter::default()
            },
            vec!["a10.jpg", "b1.jpg"],
        ),
        (
            Filter {
                isos: vec![800, 100],
                ..Filter::default()
            },
            vec!["a10.jpg", "a2.jpg", "b1.jpg"],
        ),
        (
            Filter {
                days: vec![CaptureDay::of(at(2, 0))],
                ..Filter::default()
            },
            vec!["a2.jpg", "b1.jpg"],
        ),
        (
            Filter {
                missing_exif: true,
                ..Filter::default()
            },
            vec!["c1.jpg"],
        ),
        (
            Filter {
                ratings: vec![Stars::UNRATED, Stars::MAX],
                ..Filter::default()
            },
            vec!["a2.jpg", "b1.jpg", "c1.jpg"],
        ),
        (
            Filter {
                flags: vec![FlagValue::Unflagged],
                ..Filter::default()
            },
            vec!["b1.jpg"],
        ),
        (
            Filter {
                flags: vec![FlagValue::Unknown],
                ..Filter::default()
            },
            vec!["c1.jpg"],
        ),
        (
            Filter {
                labels: vec![None, Some("BLUE".into())],
                ..Filter::default()
            },
            vec!["a2.jpg", "b1.jpg", "c1.jpg"],
        ),
    ];
    for (filter, expected) in cases {
        assert_eq!(folder.visible(&filter), expected, "{filter:?}");
    }
}

#[test]
fn groups_combine_with_and() {
    let folder = sample();
    let filter = Filter {
        cameras: vec!["Canon R5".into()],
        isos: vec![100],
        ratings: vec![Stars::from_value(3)],
        ..Filter::default()
    };
    assert_eq!(folder.visible(&filter), ["a10.jpg"]);
    let filter = Filter {
        lenses: vec!["RF85".into()],
        flags: vec![FlagValue::Pick],
        ..Filter::default()
    };
    assert!(folder.visible(&filter).is_empty());
    assert_eq!(folder.plan(&filter, None).hidden.len(), 4);
}

#[test]
fn unread_values_are_pending_unless_another_group_already_fails() {
    let folder = Folder::new(vec![
        ("none.jpg", None),
        (
            "exif-only-match.jpg",
            Some(PhotoMeta {
                exif: Loaded::Ready(Some(exif("X", "L", 100, at(1, 0)))),
                xmp: Loaded::Pending,
            }),
        ),
        (
            "exif-only-fail.jpg",
            Some(PhotoMeta {
                exif: Loaded::Ready(Some(exif("Y", "L", 100, at(1, 0)))),
                xmp: Loaded::Pending,
            }),
        ),
        (
            "xmp-only-fail.jpg",
            Some(PhotoMeta {
                exif: Loaded::Pending,
                xmp: Loaded::Ready(xmp(1, FlagValue::Unknown, None)),
            }),
        ),
    ]);
    let filter = Filter {
        cameras: vec!["X".into()],
        ratings: vec![Stars::MAX],
        ..Filter::default()
    };
    let plan = folder.plan(&filter, None);
    assert_eq!(folder.names(&plan.pending), ["none.jpg", "exif-only-match.jpg"]);
    assert_eq!(folder.names(&plan.hidden), ["exif-only-fail.jpg", "xmp-only-fail.jpg"]);
    assert!(plan.visible.is_empty());
}

#[test]
fn rating_outside_the_range_is_unrated() {
    for value in [i64::MIN, -1, 6, 256, i64::MAX] {
        assert_eq!(Stars::from_value(value), Stars::UNRATED, "{value}");
    }
    assert_eq!(Stars::from_value(5), Stars::MAX);
}

#[test]
fn sort_by_every_key_puts_missing_last_both_ways() {
    let folder = sample();
    let cases = [
        (
            SortKey::Name,
            ["a2.jpg", "a10.jpg", "b1.jpg", "c1.jpg"],
            ["c1.jpg", "b1.jpg", "a10.jpg", "a2.jpg"],
        ),
        (
            SortKey::CaptureDate,
            ["a10.jpg", "a2.jpg", "b1.jpg", "c1.jpg"],
            ["b1.jpg", "a2.jpg", "a10.jpg", "c1.jpg"],
        ),
        (
            SortKey::Rating,
            ["a10.jpg", "a2.jpg", "b1.jpg", "c1.jpg"],
            ["a2.jpg", "a10.jpg", "b1.jpg", "c1.jpg"],
        ),
        (
            SortKey::Iso,
            ["a10.jpg", "b1.jpg", "a2.jpg", "c1.jpg"],
            ["a2.jpg", "a10.jpg", "b1.jpg", "c1.jpg"],
        ),
        (
            SortKey::Camera,
            ["a2.jpg", "a10.jpg", "b1.jpg", "c1.jpg"],
            ["b1.jpg", "a2.jpg", "a10.jpg", "c1.jpg"],
        ),
        (
            SortKey::Lens,
            ["a10.jpg", "a2.jpg", "b1.jpg", "c1.jpg"],
            ["b1.jpg", "a2.jpg", "a10.jpg", "c1.jpg"],
        ),
    ];
    for (key, ascending, descending) in cases {
        assert_eq!(folder.sorted(key, false), ascending, "{key:?} ascending");
        assert_eq!(folder.sorted(key, true), descending, "{key:?} descending");
    }
}

#[test]
fn ties_use_the_natural_name_then_the_input_order() {
    let same = || read(Some(exif("X", "L", 100, at(1, 0))), XmpMeta::default());
    let folder = Folder::new(vec![
        ("p10.jpg", same()),
        ("sub1\\p2.jpg", same()),
        ("sub2\\p2.jpg", same()),
        ("p1.jpg", same()),
    ]);
    let expected = ["p1.jpg", "sub1\\p2.jpg", "sub2\\p2.jpg", "p10.jpg"];
    assert_eq!(folder.sorted(SortKey::Iso, false), expected);
    assert_eq!(folder.sorted(SortKey::Iso, true), expected);
}

#[test]
fn extreme_numbers_sort_and_count() {
    let photo = |iso: i32, captured: DateTimeUtc| {
        read(
            Some(ExifMeta {
                iso: Some(iso),
                captured: Some(captured),
                ..ExifMeta::default()
            }),
            XmpMeta::default(),
        )
    };
    let folder = Folder::new(vec![
        ("max.jpg", photo(i32::MAX, DateTimeUtc::MAX)),
        ("min.jpg", photo(i32::MIN, DateTimeUtc::MIN)),
    ]);
    assert_eq!(folder.sorted(SortKey::Iso, false), ["min.jpg", "max.jpg"]);
    assert_eq!(folder.sorted(SortKey::CaptureDate, true), ["max.jpg", "min.jpg"]);
    let counts = facet_counts(&folder.entries, |e| folder.meta.get(e.path()));
    assert_eq!(counts.isos, [(i32::MIN, 1), (i32::MAX, 1)]);
    let dates: Vec<_> = counts.days.iter().map(|(day, _)| day.date()).collect();
    assert_eq!(dates, [(1, 1, 1), (9999, 12, 31)]);
}

#[test]
fn capture_day_is_the_camera_wall_clock_day() {
    assert_eq!(CaptureDay::of(at(2, 0)), CaptureDay::of(at(2, 23)));
    assert_ne!(CaptureDay::of(at(1, 23)), CaptureDay::of(at(2, 0)));
    assert_eq!(CaptureDay::of(at(2, 23)).date(), (2024, 1, 2));
}

#[test]
fn sort_and_filter_together_and_count_unread_sort_values() {
    let folder = Folder::new(vec![
        ("u.jpg", None),
        ("low.jpg", read(None, xmp(1, FlagValue::Pick, None))),
        ("high.jpg", read(None, xmp(4, FlagValue::Pick, None))),
        ("no.jpg", read(None, xmp(5, FlagValue::Reject, None))),
    ]);
    let sort = Some(SortSpec {
        key: SortKey::Rating,
        descending: true,
    });
    let plan = folder.plan(&Filter::default(), sort);
    assert_eq!(folder.names(&plan.visible), ["no.jpg", "high.jpg", "low.jpg", "u.jpg"]);
    assert_eq!(plan.sort_pending, 1);
    let filter = Filter {
        flags: vec![FlagValue::Pick],
        ..Filter::default()
    };
    let plan = folder.plan(&filter, sort);
    assert_eq!(folder.names(&plan.visible), ["high.jpg", "low.jpg"]);
    assert_eq!(folder.names(&plan.hidden), ["no.jpg"]);
    assert_eq!(folder.names(&plan.pending), ["u.jpg"]);
    assert_eq!(plan.sort_pending, 1);
}

#[test]
fn text_sort_uses_the_same_order_as_the_facet_lists() {
    let camera = |name: &str| read(Some(exif(name, name, 100, at(1, 0))), XmpMeta::default());
    let folder = Folder::new(vec![("1.jpg", camera("A_")), ("2.jpg", camera("Aa"))]);
    let counts = facet_counts(&folder.entries, |e| folder.meta.get(e.path()));
    assert_eq!(counts.cameras, [("Aa".to_owned(), 1), ("A_".to_owned(), 1)]);
    assert_eq!(folder.sorted(SortKey::Camera, false), ["2.jpg", "1.jpg"]);
    assert_eq!(folder.sorted(SortKey::Lens, false), ["2.jpg", "1.jpg"]);
}

#[test]
fn a_hidden_photo_does_not_count_as_an_unread_sort_value() {
    let exif_unread = |flag| {
        Some(PhotoMeta {
            exif: Loaded::Pending,
            xmp: Loaded::Ready(xmp(0, flag, None)),
        })
    };
    let folder = Folder::new(vec![
        ("yes.jpg", exif_unread(FlagValue::Pick)),
        ("no.jpg", exif_unread(FlagValue::Reject)),
    ]);
    let filter = Filter {
        flags: vec![FlagValue::Pick],
        ..Filter::default()
    };
    let sort = Some(SortSpec {
        key: SortKey::Iso,
        descending: false,
    });
    let plan = folder.plan(&filter, sort);
    assert_eq!(folder.names(&plan.visible), ["yes.jpg"]);
    assert_eq!(folder.names(&plan.hidden), ["no.jpg"]);
    assert_eq!(plan.sort_pending, 1);
}

#[test]
fn facet_counts_merge_case_and_count_pending_and_missing() {
    let mut folder = sample();
    folder.entries.push(CatalogEntry::new("C:\\p\\unread.jpg").unwrap());
    let counts = facet_counts(&folder.entries, |e| folder.meta.get(e.path()));
    assert_eq!(counts.cameras, [("Canon R5".to_owned(), 2), ("Nikon Z6".to_owned(), 1)]);
    assert_eq!(
        counts.lenses,
        [("RF50".to_owned(), 1), ("RF85".to_owned(), 1), ("Z50".to_owned(), 1)]
    );
    assert_eq!(counts.isos, [(100, 2), (800, 1)]);
    assert_eq!(
        counts.days,
        [(CaptureDay::of(at(1, 0)), 1), (CaptureDay::of(at(2, 0)), 2)]
    );
    assert_eq!(counts.missing_exif, 1);
    assert_eq!(counts.ratings, [2, 0, 0, 1, 0, 1]);
    assert_eq!(counts.flags, [1, 1, 1, 1]);
    assert_eq!(
        counts.labels,
        [(None, 2), (Some("blue".to_owned()), 1), (Some("Red".to_owned()), 1)]
    );
    assert_eq!((counts.exif_pending, counts.xmp_pending), (1, 1));
}

#[test]
fn facet_counts_take_references_and_keep_the_first_spelling_seen() {
    let camera = |name: &str| read(Some(exif(name, "Lens", 100, at(1, 0))), XmpMeta::default());
    let folder = Folder::new(vec![("1.jpg", camera("Canon")), ("2.jpg", camera("CANON"))]);
    let meta_of = |e: &CatalogEntry| folder.meta.get(e.path());
    let forward = facet_counts(&folder.entries, meta_of);
    let refs: Vec<&CatalogEntry> = folder.entries.iter().collect();
    assert_eq!(facet_counts(refs, meta_of), forward);
    assert_eq!(forward.cameras, [("Canon".to_owned(), 2)]);
    let backward = facet_counts(folder.entries.iter().rev(), meta_of);
    assert_eq!(backward.cameras, [("CANON".to_owned(), 2)]);
}

#[test]
fn facet_counts_keep_the_first_spelling_of_repeats_and_list_them_in_natural_order() {
    let spellings = ["b10", "canon a01", "B2", "CANON A1", "Canon A01", "canon a1", "b10"];
    let metas = spellings.map(|name| {
        read(
            Some(exif(name, "Lens", 100, at(1, 0))),
            xmp(0, FlagValue::Unflagged, Some(name)),
        )
    });
    let expected = [
        ("B2".to_owned(), 1),
        ("b10".to_owned(), 2),
        ("canon a01".to_owned(), 2),
        ("CANON A1".to_owned(), 2),
    ];

    let counts = facet_counts_of(metas);

    assert_eq!(counts.cameras, expected);
    let labels: Vec<_> = expected.iter().map(|(name, n)| (Some(name.clone()), *n)).collect();
    assert_eq!(counts.labels, labels);
    assert_eq!(counts.lenses, [("Lens".to_owned(), 7)]);
}

#[test]
fn facet_counts_of_a_photo_without_values_are_pending() {
    let known = read(Some(exif("Canon", "Lens", 100, at(1, 0))), XmpMeta::default());

    let counts = facet_counts_of([None, known, None]);

    assert_eq!((counts.exif_pending, counts.xmp_pending), (2, 2));
    assert_eq!(counts.cameras, [("Canon".to_owned(), 1)]);
    assert_eq!(counts.ratings, [1, 0, 0, 0, 0, 0]);
}

fn tagged(words: &[&str]) -> Option<PhotoMeta> {
    let keywords = words.iter().map(|word| (*word).to_owned()).collect();
    read(
        None,
        XmpMeta {
            keywords,
            ..XmpMeta::default()
        },
    )
}

#[test]
fn keyword_filter_matches_any_selected_word_or_the_photos_without_one() {
    let mut folder = Folder::new(vec![
        ("dog.jpg", tagged(&["dog"])),
        ("cat.jpg", tagged(&["cat", "Zoo"])),
        ("none.jpg", tagged(&[])),
    ]);
    folder.entries.push(CatalogEntry::new("C:\\p\\unread.jpg").unwrap());
    let selecting = |keywords: &[Option<&str>]| Filter {
        keywords: keywords.iter().map(|word| word.map(str::to_owned)).collect(),
        ..Filter::default()
    };

    assert_eq!(folder.visible(&selecting(&[Some("DOG")])), ["dog.jpg"]);
    assert_eq!(folder.visible(&selecting(&[None])), ["none.jpg"]);
    assert_eq!(
        folder.visible(&selecting(&[Some("zoo"), None])),
        ["cat.jpg", "none.jpg"]
    );
    let plan = folder.plan(&selecting(&[Some("dog")]), None);
    assert_eq!(folder.names(&plan.pending), ["unread.jpg"]);
    assert!(selecting(&[None]).needs_xmp());
    assert!(!selecting(&[None]).needs_exif());
}

#[test]
fn keyword_counts_merge_case_and_list_the_photos_without_a_word_first() {
    let metas = [tagged(&["a"]), tagged(&["A", "b"]), tagged(&[]), None];

    let counts = facet_counts_of(metas);

    assert_eq!(
        counts.keywords,
        [(None, 1), (Some("a".to_owned()), 2), (Some("b".to_owned()), 1)]
    );
    assert_eq!(counts.xmp_pending, 1);
}
