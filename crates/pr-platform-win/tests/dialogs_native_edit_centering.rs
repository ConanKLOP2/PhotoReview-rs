use pr_platform_win::dialogs::native::edit_centering::{
    ES_READ_ONLY, PROP, SUBCLASS_ID, WM_CTL_COLOR_STATIC, padding_for_metrics, padding_rects,
};
use pr_platform_win::win32::structs::Rect;

// C#: DialogEditCenteringTests.PaddingForMetrics
#[test]
fn padding_for_metrics_table() {
    let cases = [
        (44, 20, 16, 4, 11),
        (30, 20, 16, 4, 4),
        (20, 20, 16, 4, 0),
        (26, 20, 16, 4, 2),
        (44, 40, 16, 4, 2),
        (20, 10, 3, 5, 3),
        (10, 20, 16, 4, 0),
    ];
    for (client, height, ascent, leading, expected) in cases {
        assert_eq!(padding_for_metrics(client, height, ascent, leading), expected);
    }
    let _ = padding_for_metrics(i32::MIN, i32::MAX, i32::MIN, i32::MAX);
    let _ = padding_for_metrics(i32::MAX, i32::MIN, i32::MAX, i32::MIN);
}

// C#: DialogEditCenteringTests.BandRect (Rust `padding_rects` replaces `BandRect`: without side padding the result is the same band).
#[test]
fn padding_rects_cases() {
    let rect = |left, top, right, bottom| Rect {
        left,
        top,
        right,
        bottom,
    };
    let tuples = |rects: Vec<Rect>| -> Vec<(i32, i32, i32, i32)> {
        rects.iter().map(|r| (r.left, r.top, r.right, r.bottom)).collect()
    };
    // 100 x 50, 2 px border, client moved down only: the band above it.
    assert_eq!(tuples(padding_rects(100, 50, rect(2, 8, 98, 48), 2)), [(2, 2, 98, 8)]);
    // No padding at all.
    assert!(padding_rects(100, 40, rect(2, 2, 98, 38), 2).is_empty());
    assert_eq!(tuples(padding_rects(101, 50, rect(2, 8, 99, 48), 2)), [(2, 2, 99, 8)]);
    // Top and side padding.
    assert_eq!(
        tuples(padding_rects(100, 50, rect(6, 8, 94, 48), 2)),
        [(2, 2, 98, 8), (2, 8, 6, 48), (94, 8, 98, 48)]
    );
    // Left-over side padding without top padding.
    assert_eq!(
        tuples(padding_rects(100, 40, rect(6, 2, 94, 38), 2)),
        [(2, 2, 6, 38), (94, 2, 98, 38)]
    );
}

// C#: DialogEditCenteringTests.Constants
#[test]
fn property_name_and_subclass_id_constants() {
    assert_eq!(SUBCLASS_ID, 0x4544_4354);
    assert_eq!(PROP, "PhotoReviewRs.EditCentering");
    assert_eq!(WM_CTL_COLOR_STATIC, 0x0138);
    assert_eq!(ES_READ_ONLY, 0x0800);
}
