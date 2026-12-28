use pr_imaging::display_lut::DisplayLut;

/// Entries in table order: red fastest.
fn table(size: usize, node: impl Fn(usize, usize, usize) -> [u8; 3]) -> DisplayLut {
    let mut rgb = Vec::new();
    for b in 0..size {
        for g in 0..size {
            for r in 0..size {
                rgb.push(node(r, g, b));
            }
        }
    }
    DisplayLut::from_rgb(size, &rgb).expect("a full cube")
}

#[test]
fn from_rgb_wrong_length_or_size_is_refused() {
    assert!(DisplayLut::from_rgb(2, &[[0; 3]; 7]).is_none());
    assert!(DisplayLut::from_rgb(1, &[[0; 3]]).is_none());
    assert!(DisplayLut::from_rgb(0, &[]).is_none());
    assert!(DisplayLut::from_rgb(usize::MAX, &[]).is_none());
}

#[test]
fn from_rgb_stores_bgra_with_red_fastest() {
    let lut = table(2, |r, g, b| [(r * 10) as u8, (g * 20) as u8, (b * 30) as u8]);
    assert_eq!(lut.size(), 2);
    assert_eq!(lut.bgra().len(), 32);
    assert_eq!(&lut.bgra()[4..8], &[0, 0, 10, 255]);
    assert_eq!(&lut.bgra()[8..12], &[0, 20, 0, 255]);
    assert_eq!(&lut.bgra()[16..20], &[30, 0, 0, 255]);
}

#[test]
fn apply_linear_table_is_exact_between_points() {
    let lut = table(2, |r, g, b| [(b * 255) as u8, (g * 255) as u8, (r * 255) as u8]);
    assert_eq!(lut.apply([0, 0, 0]), [0, 0, 0]);
    assert_eq!(lut.apply([255, 255, 255]), [255, 255, 255]);
    assert_eq!(lut.apply([200, 100, 30]), [30, 100, 200]);
}

#[test]
fn apply_interpolates_within_the_cell_that_holds_the_value() {
    let lut = table(3, |r, _, _| [[0, 200, 255][r], 0, 0]);
    assert_eq!(lut.apply([64, 0, 0]), [100, 0, 0]);
    assert_eq!(lut.apply([192, 255, 255]), [228, 0, 0]);
}
