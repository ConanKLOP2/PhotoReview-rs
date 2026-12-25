//! Panorama geometry and brightness (`pr_imaging::merge`, Rust-only): synthetic scenes and correspondences.

use pr_imaging::exif_parser::try_read_focal_length_35mm;
use pr_imaging::merge::align::PointPair;
use pr_imaging::merge::gain::{Overlap, measure_overlaps, solve_gains};
use pr_imaging::merge::pano_geometry::{
    Link, PanoError, PanoLayout, PanoPhoto, Rigid, arrange, arrange_links, focal_from_35mm, from_cylinder,
    search_focal, spanning_tree, to_cylinder,
};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

/// SplitMix64, for repeatable scenes.
struct Random(u64);

impl Random {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % bound
    }
}

const SCENE_WIDTH: usize = 1280;
const SCENE_HEIGHT: usize = 520;

/// Grey rectangles on a mid grey canvas: the unrolled cylinder around the camera.
fn scene(seed: u64) -> Vec<u8> {
    let mut random = Random(seed);
    let mut data = vec![128_u8; SCENE_WIDTH * SCENE_HEIGHT];
    for _ in 0..1200 {
        let left = random.below(SCENE_WIDTH as u64) as usize;
        let top = random.below(SCENE_HEIGHT as u64) as usize;
        let right = (left + (6 + random.below(50)) as usize).min(SCENE_WIDTH);
        let bottom = (top + (6 + random.below(50)) as usize).min(SCENE_HEIGHT);
        let grey = random.below(256) as u8;
        for row in top..bottom {
            data[row * SCENE_WIDTH + left..row * SCENE_WIDTH + right].fill(grey);
        }
    }
    data
}

fn picture(width: usize, height: usize, mut grey: impl FnMut(usize, usize) -> u8) -> PixelBuffer {
    let mut pixels = PixelBuffer::allocate(width as i32, height as i32, PixelLayout::Bgr32).unwrap();
    for y in 0..height {
        for (x, pixel) in pixels.get_row_mut(y as i32).unwrap().chunks_exact_mut(4).enumerate() {
            let value = grey(x, y);
            pixel.copy_from_slice(&[value, value, value, 255]);
        }
    }
    pixels
}

/// A 640 x 480 photo of `scene`, the camera turned so that its centre is `shift` cylinder pixels right of the middle.
fn view(scene: &[u8], focal: f64, shift: f64) -> PixelBuffer {
    picture(640, 480, |px, py| {
        let (cx, cy) = to_cylinder(focal, px as f64 - 319.5, py as f64 - 239.5);
        let x = cx + shift + (SCENE_WIDTH - 1) as f64 / 2.0;
        let y = cy + (SCENE_HEIGHT - 1) as f64 / 2.0;
        let (left, top) = (x as usize, y as usize);
        let (fx, fy) = (x - left as f64, y - top as f64);
        let mix = |row: usize| {
            let at = row * SCENE_WIDTH + left;
            f64::from(scene[at]) * (1.0 - fx) + f64::from(scene[at + 1]) * fx
        };
        (mix(top) * (1.0 - fy) + mix(top + 1) * fy + 0.5) as u8
    })
}

/// Exact correspondences of two `width x height` photos whose cylinders are `offset` apart: the second photo's centre
/// is `offset` right of and below the first's.
fn shifted_link(first: usize, second: usize, offset: (f64, f64), focal: f64, (width, height): (usize, usize)) -> Link {
    let (cx, cy) = ((width - 1) as f64 / 2.0, (height - 1) as f64 / 2.0);
    let mut pairs = Vec::new();
    for gy in 0..9 {
        for gx in 0..13 {
            let from = (
                f64::from(gx) * (width - 1) as f64 / 12.0,
                f64::from(gy) * (height - 1) as f64 / 8.0,
            );
            let (x, y) = to_cylinder(focal, from.0 - cx, from.1 - cy);
            let Some((x, y)) = from_cylinder(focal, x - offset.0, y - offset.1) else {
                continue;
            };
            let to = (x + cx, y + cy);
            if to.0 >= 0.0 && to.1 >= 0.0 && to.0 <= 2.0 * cx && to.1 <= 2.0 * cy {
                pairs.push(PointPair { from, to });
            }
        }
    }
    Link { first, second, pairs }
}

/// Exact correspondences of a level camera of focal length `focal` turned about its vertical axis to `yaws`.
fn yaw_links(focal: f64, (width, height): (usize, usize), yaws: &[f64]) -> Vec<Link> {
    let (cx, cy) = ((width - 1) as f64 / 2.0, (height - 1) as f64 / 2.0);
    yaws.windows(2)
        .enumerate()
        .map(|(index, pair)| {
            let (a, b) = (pair[0], pair[1]);
            let mut pairs = Vec::new();
            for gy in 0..9 {
                for gx in 0..13 {
                    let from = (
                        f64::from(gx) * (width - 1) as f64 / 12.0,
                        f64::from(gy) * (height - 1) as f64 / 8.0,
                    );
                    let (x, y) = (from.0 - cx, from.1 - cy);
                    let across = a.sin() * focal + a.cos() * x;
                    let ahead = a.cos() * focal - a.sin() * x;
                    let turned = b.cos() * across - b.sin() * ahead;
                    let depth = b.sin() * across + b.cos() * ahead;
                    let to = (focal * turned / depth + cx, focal * y / depth + cy);
                    if to.0 >= 0.0 && to.1 >= 0.0 && to.0 <= 2.0 * cx && to.1 <= 2.0 * cy {
                        pairs.push(PointPair { from, to });
                    }
                }
            }
            Link {
                first: index,
                second: index + 1,
                pairs,
            }
        })
        .collect()
}

#[test]
fn cylinder_maps_a_point_and_back() {
    let (x, y) = to_cylinder(1000.0, 1000.0, 500.0);
    assert!((x - 785.398_163_397_448_3).abs() < 1e-6);
    assert!((y - 353.553_390_593_273_8).abs() < 1e-6);
    let (x, y) = from_cylinder(1000.0, x, y).unwrap();
    assert!((x - 1000.0).abs() < 1e-6 && (y - 500.0).abs() < 1e-6);
    assert_eq!(from_cylinder(1000.0, 1600.0, 0.0), None);
}

#[test]
fn focal_from_35mm_scales_by_the_diagonal() {
    // A 640 x 480 photo has a diagonal of 800 pixels.
    let focal = focal_from_35mm(54, 640, 480).unwrap();
    assert!((focal - 998.382_250_982_204_7).abs() < 1e-9);
    assert_eq!(focal_from_35mm(0, 640, 480), None);
}

#[test]
fn rigid_then_its_inverse_is_the_identity() {
    let motion = Rigid {
        angle: 0.4,
        x: 30.0,
        y: -7.0,
    };
    let (x, y) = motion.then(&motion.inverse()).apply(5.0, 9.0);
    assert!((x - 5.0).abs() < 1e-9 && (y - 9.0).abs() < 1e-9);
}

#[test]
fn search_focal_finds_1500_within_10_percent() {
    let sizes = [(2000, 1500); 3];
    let links = yaw_links(1500.0, sizes[0], &[0.0, 0.4, 0.8]);
    let focal = search_focal(&sizes, &links).unwrap();
    assert!((focal - 1500.0).abs() < 150.0, "{focal}");
    assert_eq!(search_focal(&sizes, &[]), None);
}

#[test]
fn spanning_tree_takes_the_strongest_edges_and_names_the_stray_photo() {
    let triangle = [(0, 1, 30), (1, 2, 40), (0, 2, 50)];
    assert_eq!(spanning_tree(3, &triangle), Ok(vec![2, 1]));
    assert_eq!(spanning_tree(5, &[(0, 1, 50), (1, 2, 40), (3, 4, 60)]), Err(3));
    assert_eq!(spanning_tree(4, &[(2, 3, 9)]), Err(0));
}

#[test]
fn arrange_links_gives_the_same_level_order_for_shuffled_input() {
    let size = (1000, 750);
    // Centres on a sloping line, left to right, by photo name.
    let centres = [("a", 0.0), ("b", 300.0), ("c", 600.0), ("d", 900.0)];
    for shuffle in [[0, 1, 2, 3], [2, 0, 3, 1], [3, 2, 1, 0]] {
        let names: Vec<&str> = shuffle.iter().map(|&i| centres[i].0).collect();
        let mut links = Vec::new();
        for first in 0..4 {
            for second in first + 1..4 {
                let across = centres[shuffle[second]].1 - centres[shuffle[first]].1;
                links.push(shifted_link(first, second, (across, across / 10.0), 1000.0, size));
            }
        }
        let layout = arrange_links(&names, &[size; 4], &links, Some(1000.0)).unwrap();
        let ordered: Vec<&str> = layout.order().iter().map(|&i| names[i]).collect();
        assert_eq!(ordered, ["a", "b", "c", "d"]);
        assert_eq!(names[layout.reference()], "b");
        // 301.496 is the length of (300, 30): the row is level and keeps its spacing.
        for (step, &photo) in layout.order().iter().enumerate() {
            let placement = layout.placements()[photo];
            assert!((placement.x - (step as f64 - 1.0) * 301.496_268_633_627).abs() < 1e-3);
            assert!(placement.y.abs() < 1e-3);
        }
    }
}

#[test]
fn arrange_links_does_not_level_photos_that_form_no_row() {
    let size = (1000, 750);
    // Almost the same frame twice: the slope is hand shake, whether steeper than 45 degrees or shallow.
    for (across, down) in [(0.5, 3.0), (3.0, 1.0)] {
        let links = [shifted_link(0, 1, (across, down), 1000.0, size)];
        let layout = arrange_links(&["a", "b"], &[size; 2], &links, Some(1000.0)).unwrap();
        let second = layout.placements()[1];
        assert!(second.angle.abs() < 1e-6, "{second:?}");
        assert!(
            (second.x - across).abs() < 1e-6 && (second.y - down).abs() < 1e-6,
            "{second:?}"
        );
    }

    // Wide enough to be a row, but steeper than 45 degrees; then a column.
    for (across, down) in [(150.0, 300.0), (1.0, 300.0)] {
        let links = [
            shifted_link(0, 1, (across, down), 1000.0, size),
            shifted_link(1, 2, (across, down), 1000.0, size),
        ];
        let layout = arrange_links(&["a", "b", "c"], &[size; 3], &links, Some(1000.0)).unwrap();
        assert_eq!(layout.order(), [0, 1, 2]);
        for (placement, step) in layout.placements().iter().zip([-1.0, 0.0, 1.0]) {
            assert!(placement.angle.abs() < 1e-6, "{placement:?}");
            assert!((placement.x - step * across).abs() < 1e-6, "{placement:?}");
            assert!((placement.y - step * down).abs() < 1e-6, "{placement:?}");
        }
    }
}

#[test]
fn arrange_links_names_the_photo_that_does_not_overlap() {
    let size = (1000, 750);
    let links = [shifted_link(0, 1, (300.0, 0.0), 1000.0, size)];
    assert_eq!(
        arrange_links(&["one", "two", "three"], &[size; 3], &links, Some(1000.0)),
        Err(PanoError::Disconnected {
            photo: "three".to_owned()
        })
    );
    assert_eq!(
        arrange_links(&["one"], &[size], &[], Some(1000.0)),
        Err(PanoError::PhotoCount(1))
    );
}

#[test]
fn arrange_of_turned_views_orders_and_places_them() {
    let focal = focal_from_35mm(54, 640, 480).unwrap();
    let wide = scene(7);
    let views = [300.0, -300.0, 0.0].map(|shift| view(&wide, focal, shift));
    let photos = |focal_35mm| {
        ["right", "left", "middle"]
            .into_iter()
            .zip(&views)
            .map(|(name, pixels)| PanoPhoto {
                name,
                pixels,
                focal_35mm,
            })
            .collect::<Vec<_>>()
    };
    let layout = arrange(&photos(Some(54))).unwrap();
    assert_eq!(layout.order(), [1, 2, 0]);
    assert_eq!(layout.reference(), 2);
    assert!((layout.focal() - focal).abs() < 1e-9);
    for (photo, x) in [(1, -300.0), (2, 0.0), (0, 300.0)] {
        let placement = layout.placements()[photo];
        assert!(
            (placement.x - x).abs() < 2.0 && placement.y.abs() < 2.0,
            "{placement:?}"
        );
    }
    let searched = arrange(&photos(None)).unwrap();
    assert_eq!(searched.order(), [1, 2, 0]);
    assert!((searched.focal() - focal).abs() < focal / 10.0, "{}", searched.focal());
}

#[test]
fn arrange_refuses_an_unrelated_photo_by_name() {
    let focal = focal_from_35mm(54, 640, 480).unwrap();
    let wide = scene(7);
    let views = [
        view(&wide, focal, -300.0),
        view(&wide, focal, 0.0),
        view(&scene(99), focal, 0.0),
    ];
    let photos: Vec<PanoPhoto<'_>> = ["left", "middle", "other"]
        .into_iter()
        .zip(&views)
        .map(|(name, pixels)| PanoPhoto {
            name,
            pixels,
            focal_35mm: Some(54),
        })
        .collect();
    assert_eq!(
        arrange(&photos),
        Err(PanoError::Disconnected {
            photo: "other".to_owned()
        })
    );
}

#[test]
fn solve_gains_of_means_100_and_150() {
    let overlap = Overlap {
        first: 0,
        second: 1,
        pixels: 10_000,
        mean_first: 100.0,
        mean_second: 150.0,
    };
    // The third photo overlaps nothing and keeps its brightness.
    let gains = solve_gains(3, &[overlap]).unwrap();
    assert!((gains[0] - 19.0 / 17.0).abs() < 1e-9, "{gains:?}");
    assert!((gains[1] - 14.0 / 17.0).abs() < 1e-9, "{gains:?}");
    assert!((gains[2] - 1.0).abs() < 1e-12, "{gains:?}");
    assert_eq!(solve_gains(1, &[overlap]), None);
    assert_eq!(solve_gains(13, &[]), None);
}

#[test]
fn measure_overlaps_means_are_in_linear_light() {
    let size = (400, 300);
    let links = [shifted_link(0, 1, (100.0, 0.0), 500.0, size)];
    let layout = arrange_links(&["a", "b"], &[size; 2], &links, Some(500.0)).unwrap();
    let (bright, dark) = (picture(400, 300, |_, _| 128), picture(400, 300, |_, _| 100));
    let overlaps = measure_overlaps(&layout, &[&bright, &dark]).unwrap();
    assert_eq!(overlaps.len(), 1);
    assert!(overlaps[0].pixels > 1000);
    assert!((overlaps[0].mean_first - 55.044_427_529_047_31).abs() < 1e-6);
    assert!((overlaps[0].mean_second - 32.496_608_511_090_1).abs() < 1e-6);
    assert_eq!(measure_overlaps(&layout, &[&bright]), Err(PanoError::FrameMismatch));
}

/// Two 400 x 300 photos, the second 100 canvas pixels right of the first (the reference).
fn pair_layout() -> PanoLayout {
    let size = (400, 300);
    let links = [shifted_link(0, 1, (100.0, 0.0), 500.0, size)];
    arrange_links(&["a", "b"], &[size; 2], &links, Some(500.0)).unwrap()
}

#[test]
fn layout_maps_frame_points_to_the_canvas_and_back() {
    let layout = pair_layout();
    let (x, y) = layout.to_canvas(1, 199.5, 149.5).unwrap();
    assert!((x - 100.0).abs() < 1e-6 && y.abs() < 1e-6, "{x} {y}");
    // 500 * tan(100 / 500) right of the centre of the reference photo.
    let (x, y) = layout.to_frame(0, 100.0, 0.0).unwrap();
    assert!(
        (x - 300.855_017_754_336_2).abs() < 1e-6 && (y - 149.5).abs() < 1e-6,
        "{x} {y}"
    );
    let (cx, cy) = layout.to_canvas(1, 37.0, 251.0).unwrap();
    let (x, y) = layout.to_frame(1, cx, cy).unwrap();
    assert!((x - 37.0).abs() < 1e-6 && (y - 251.0).abs() < 1e-6, "{x} {y}");
    assert_eq!(layout.to_canvas(2, 0.0, 0.0), None);
    assert_eq!(layout.to_frame(2, 0.0, 0.0), None);
}

#[test]
fn measure_overlaps_samples_the_same_scene_points() {
    // The expected values come from the same projection computed outside this crate.
    const PIXELS: u64 = 86_116;
    const MEAN_FIRST: f64 = 82.154_041_599_228_95;
    const MEAN_SECOND: f64 = 36.346_448_191_623_07;
    // Brightness that depends on the position, so only the right overlap gives these means.
    let slope = picture(400, 300, |x, y| ((x * 4 + y) / 8) as u8);
    let overlaps = measure_overlaps(&pair_layout(), &[&slope, &slope]).unwrap();
    assert_eq!(overlaps.len(), 1);
    assert_eq!(overlaps[0].pixels, PIXELS);
    assert!((overlaps[0].mean_first - MEAN_FIRST).abs() < 1e-6, "{overlaps:?}");
    assert!((overlaps[0].mean_second - MEAN_SECOND).abs() < 1e-6, "{overlaps:?}");
}

#[test]
fn measure_overlaps_leaves_out_burnt_out_pixels() {
    let layout = pair_layout();
    let sky_over = |ground: u8| picture(400, 300, move |_, y| if y < 150 { 255 } else { ground });
    let overlaps = measure_overlaps(&layout, &[&sky_over(128), &sky_over(100)]).unwrap();
    assert_eq!(overlaps.len(), 1);
    assert!(
        (overlaps[0].mean_first - 55.044_427_529_047_31).abs() < 1e-6,
        "{overlaps:?}"
    );
    assert!(
        (overlaps[0].mean_second - 32.496_608_511_090_1).abs() < 1e-6,
        "{overlaps:?}"
    );
    let white = picture(400, 300, |_, _| 250);
    assert_eq!(measure_overlaps(&layout, &[&white, &sky_over(100)]), Ok(Vec::new()));
}

#[test]
fn focal_length_in_35mm_film_is_read_from_the_exif_ifd() {
    let jpeg = |focal: u16| {
        let entry = |tag: u16, field_type: u16, value: u32| {
            let mut bytes = tag.to_le_bytes().to_vec();
            bytes.extend(field_type.to_le_bytes());
            bytes.extend(1_u32.to_le_bytes());
            bytes.extend(value.to_le_bytes());
            bytes
        };
        let mut block = b"II\x2A\0\x08\0\0\0".to_vec();
        // IFD0 at 8 points to the Exif IFD at 26.
        for (tag, field_type, value) in [(0x8769, 4, 26), (0xA405, 3, u32::from(focal))] {
            block.extend(1_u16.to_le_bytes());
            block.extend(entry(tag, field_type, value));
            block.extend(0_u32.to_le_bytes());
        }
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        jpeg.extend(u16::try_from(block.len() + 8).unwrap().to_be_bytes());
        jpeg.extend(b"Exif\0\0");
        jpeg.extend(block);
        jpeg.extend([0xFF, 0xD9]);
        jpeg
    };
    assert_eq!(try_read_focal_length_35mm(&jpeg(54)), Some(54));
    assert_eq!(try_read_focal_length_35mm(&jpeg(0)), None);
    assert_eq!(try_read_focal_length_35mm(&[0xFF, 0xD8, 0xFF, 0xD9]), None);
}
