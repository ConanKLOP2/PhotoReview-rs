use pr_ai::tiles::Tiling;

#[test]
fn every_pixel_is_covered_with_weights_that_add_to_one() {
    for (width, height, tile, overlap) in [
        (1, 1, 8, 0),
        (8, 8, 8, 4),
        (17, 9, 8, 3),
        (40, 33, 16, 15),
        (100, 7, 32, 0),
        (65, 64, 64, 16),
    ] {
        let tiling = Tiling::new(width, height, tile, overlap).unwrap();
        let tiles = tiling.tiles();
        for t in &tiles {
            assert!(t.x + t.width <= width && t.y + t.height <= height, "{t:?}");
            assert!(t.width <= tile && t.height <= tile, "{t:?}");
        }
        for y in 0..height {
            for x in 0..width {
                let sum: f32 = tiles.iter().map(|t| tiling.weight(t, x, y)).sum();
                assert!((sum - 1.0).abs() < 1e-5, "{width}x{height} at {x},{y}: {sum}");
            }
        }
    }
}

#[test]
fn joining_tiles_of_the_same_picture_gives_the_picture() {
    let (width, height) = (21u32, 13u32);
    let tiling = Tiling::new(width, height, 8, 3).unwrap();
    let value = |c: u32, x: u32, y: u32| (c * 1000 + y * 50 + x) as f32;
    let results: Vec<Vec<f32>> = tiling
        .tiles()
        .iter()
        .map(|t| {
            let mut out = Vec::new();
            for c in 0..2 {
                for y in t.y..t.y + t.height {
                    out.extend((t.x..t.x + t.width).map(|x| value(c, x, y)));
                }
            }
            out
        })
        .collect();
    let joined = tiling.join(2, &results).unwrap();
    for c in 0..2 {
        for y in 0..height {
            for x in 0..width {
                let got = joined[(c * width * height + y * width + x) as usize];
                assert!((got - value(c, x, y)).abs() < 1e-2, "{c},{x},{y}: {got}");
            }
        }
    }
    assert_eq!(tiling.join(3, &results), None);
}

#[test]
fn impossible_tilings_are_refused() {
    for (width, height, tile, overlap) in [
        (0, 4, 4, 0),
        (4, 0, 4, 0),
        (4, 4, 0, 0),
        (4, 4, 4, 4),
        (70_000, 4, 4, 0),
    ] {
        assert!(
            Tiling::new(width, height, tile, overlap).is_none(),
            "{width} {height} {tile} {overlap}"
        );
    }
}
