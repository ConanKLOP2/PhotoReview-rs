//! The maths around the face models, on made-up network outputs.

use pr_ai::faces::{
    Detection, FaceError, MAX_FACES, Pass, Picture, Similarity, TEMPLATE, aligned_input, decode, detector_input,
    embedding, merge,
};
use pr_ai::protocol::{Frame, Kind, Tensor, TensorData};
use pr_core::faces::EMBEDDING_LEN;

/// The twelve outputs of the detector, all zero.
fn silent() -> Frame {
    let mut names = Vec::new();
    let mut tensors = Vec::new();
    for (kind, width) in [("cls", 1usize), ("obj", 1), ("bbox", 4), ("kps", 10)] {
        for stride in [8usize, 16, 32] {
            let cells = (640 / stride) * (640 / stride);
            names.push(format!("{kind}_{stride}"));
            tensors.push(Tensor {
                shape: vec![1, cells as u32, width as u32],
                data: TensorData::F32(vec![0.0; cells * width]),
            });
        }
    }
    Frame {
        kind: Kind::Output,
        text: names.join("\n"),
        tensors,
    }
}

fn put(frame: &mut Frame, name: &str, at: usize, values: &[f32]) {
    let index = frame.text.split('\n').position(|line| line == name).expect("name");
    let TensorData::F32(data) = &mut frame.tensors[index].data else {
        panic!("f32");
    };
    data[at..at + values.len()].copy_from_slice(values);
}

/// A face in the cell at column 10, row 8 of stride 16: a box of 80x96 canvas pixels around (168, 132).
fn one_face(class: f32, object: f32) -> Frame {
    let mut frame = silent();
    let cell = 8 * 40 + 10;
    put(&mut frame, "cls_16", cell, &[class]);
    put(&mut frame, "obj_16", cell, &[object]);
    put(&mut frame, "bbox_16", cell * 4, &[0.5, 0.25, 5.0f32.ln(), 6.0f32.ln()]);
    put(&mut frame, "kps_16", cell * 10, &[0.5, 0.25]);
    frame
}

fn near(actual: &[f32], expected: &[f32]) {
    assert!(
        actual.iter().zip(expected).all(|(a, e)| (a - e).abs() < 0.01),
        "{actual:?} != {expected:?}"
    );
}

fn letterbox_of(width: u32, height: u32, pass: Pass) -> pr_ai::faces::Letterbox {
    let rgb = vec![0; (width * height * 3) as usize];
    detector_input(&Picture::new(width, height, &rgb).expect("picture"), pass).1
}

#[test]
fn picture_needs_three_bytes_a_pixel() {
    assert!(Picture::new(2, 2, &[0; 12]).is_some());
    assert!(Picture::new(2, 2, &[0; 11]).is_none());
    assert!(Picture::new(0, 2, &[]).is_none());
}

#[test]
fn detector_input_is_bgr_at_the_top_left_with_zero_padding() {
    let rgb = [10u8, 20, 30].repeat(8);
    let picture = Picture::new(4, 2, &rgb).expect("picture");
    for (pass, width, height) in [(Pass::Whole, 640, 320), (Pass::CloseUp, 320, 160)] {
        let (tensor, _) = detector_input(&picture, pass);
        assert_eq!(tensor.shape, vec![1, 3, 640, 640]);
        let TensorData::F32(data) = &tensor.data else {
            panic!("f32");
        };
        let at = |plane: usize, x: usize, y: usize| data[plane * 640 * 640 + y * 640 + x];
        assert_eq!([at(0, 0, 0), at(1, 0, 0), at(2, 0, 0)], [30.0, 20.0, 10.0]);
        assert_eq!(at(0, width - 1, height - 1), 30.0);
        assert_eq!(at(0, width.min(639), 0), if width < 640 { 0.0 } else { 30.0 });
        assert_eq!(at(0, 0, height), 0.0);
    }
}

#[test]
fn decode_maps_a_cell_to_picture_pixels() {
    let faces = decode(&one_face(0.81, 0.49), &letterbox_of(1600, 1200, Pass::Whole)).expect("decode");
    assert_eq!(faces.len(), 1);
    near(&[faces[0].score], &[0.63]);
    near(&faces[0].rect, &[320.0, 210.0, 200.0, 240.0]);
    near(&faces[0].points[0], &[420.0, 330.0]);
    // An untouched point lies at the cell itself.
    near(&faces[0].points[1], &[400.0, 320.0]);
}

/// The close pass shows the picture half as large, so the same answer is a face twice the size.
#[test]
fn a_close_up_of_the_second_pass_is_scaled_twice_as_far() {
    let faces = decode(&one_face(1.0, 1.0), &letterbox_of(1600, 1200, Pass::CloseUp)).expect("decode");
    near(&faces[0].rect, &[640.0, 420.0, 400.0, 480.0]);
    let nothing = decode(&silent(), &letterbox_of(1600, 1200, Pass::Whole)).expect("decode");
    assert!(nothing.is_empty());
    assert_eq!(merge([nothing, faces.clone()].concat()), faces);
}

#[test]
fn decode_drops_weak_small_and_non_finite_faces() {
    let letterbox = letterbox_of(1600, 1200, Pass::Whole);
    // sqrt(0.7 * 0.5) = 0.59.
    assert!(decode(&one_face(0.7, 0.5), &letterbox).expect("decode").is_empty());
    // Clamped to 1.
    near(
        &[decode(&one_face(2.0, 1.0), &letterbox).expect("decode")[0].score],
        &[1.0],
    );
    let cell = 8 * 40 + 10;
    let mut broken = one_face(1.0, 1.0);
    put(&mut broken, "bbox_16", cell * 4 + 2, &[f32::INFINITY]);
    assert!(decode(&broken, &letterbox).expect("decode").is_empty());
    let mut small = one_face(1.0, 1.0);
    // exp(0) * 16 * 2.5 = 40 is kept, a little less is not.
    put(&mut small, "bbox_16", cell * 4 + 2, &[0.01, 1.0]);
    assert_eq!(decode(&small, &letterbox).expect("decode").len(), 1);
    put(&mut small, "bbox_16", cell * 4 + 2, &[-0.01]);
    assert!(decode(&small, &letterbox).expect("decode").is_empty());
}

#[test]
fn decode_refuses_an_answer_with_a_missing_or_short_output() {
    let letterbox = letterbox_of(1600, 1200, Pass::Whole);
    let mut missing = silent();
    missing.text = missing.text.replace("kps_32", "other");
    assert_eq!(decode(&missing, &letterbox), Err(FaceError::BadOutput));
    let mut short = silent();
    short.tensors[0].data = TensorData::F32(vec![0.0; 3]);
    assert_eq!(decode(&short, &letterbox), Err(FaceError::BadOutput));
}

fn detection(x: f32, score: f32) -> Detection {
    Detection {
        score,
        rect: [x, 0.0, 100.0, 100.0],
        points: [[0.0; 2]; 5],
    }
}

#[test]
fn merge_keeps_the_best_of_overlapping_faces_and_at_most_a_hundred() {
    // Overlap 0.54 and 0.18.
    let kept = merge(vec![detection(0.0, 0.7), detection(30.0, 0.9), detection(100.0, 0.8)]);
    assert_eq!(kept, vec![detection(30.0, 0.9), detection(100.0, 0.8)]);
    let many = (0..150u16).map(|i| detection(f32::from(i) * 200.0, 0.9)).collect();
    assert_eq!(merge(many).len(), MAX_FACES);
}

/// The template turned by 30 degrees, made three times as large and moved.
fn turned_face() -> [[f32; 2]; 5] {
    let (sin, cos) = 30.0f32.to_radians().sin_cos();
    TEMPLATE.map(|[x, y]| [3.0 * (cos * x - sin * y) + 300.0, 3.0 * (sin * x + cos * y) + 100.0])
}

#[test]
fn similarity_turns_and_scales_the_points_onto_the_template() {
    let points = turned_face();
    let similarity = Similarity::to_template(&points).expect("similarity");
    for (point, target) in points.iter().zip(&TEMPLATE) {
        near(&similarity.apply(*point), target);
    }
    assert_eq!(Similarity::to_template(&[[5.0; 2]; 5]), None);
    assert_eq!(Similarity::to_template(&[[f32::NAN; 2]; 5]), None);
}

#[test]
fn aligned_input_cuts_the_face_upright_in_rgb() {
    let points = turned_face();
    let nose = points[2];
    let mut rgb = vec![0u8; 800 * 800 * 3];
    for y in 0..800usize {
        for x in 0..800usize {
            if (x as f32 - nose[0]).abs() <= 10.0 && (y as f32 - nose[1]).abs() <= 10.0 {
                rgb[(y * 800 + x) * 3..][..3].copy_from_slice(&[10, 20, 30]);
            }
        }
    }
    let picture = Picture::new(800, 800, &rgb).expect("picture");
    let tensor = aligned_input(&picture, &points).expect("aligned");
    assert_eq!(tensor.shape, vec![1, 3, 112, 112]);
    let TensorData::F32(data) = &tensor.data else {
        panic!("f32");
    };
    let at = |plane: usize, x: usize, y: usize| data[plane * 112 * 112 + y * 112 + x];
    // The nose of the template is at (56.0, 71.7).
    near(&[at(0, 56, 72), at(1, 56, 72), at(2, 56, 72)], &[10.0, 20.0, 30.0]);
    assert_eq!(at(0, 56, 40), 0.0);
    assert_eq!(at(0, 80, 72), 0.0);
}

#[test]
fn embedding_needs_128_f32_values() {
    let good = Tensor {
        shape: vec![1, EMBEDDING_LEN as u32],
        data: TensorData::F32(vec![1.0; EMBEDDING_LEN]),
    };
    assert!(embedding(&good).is_some());
    let wrong = Tensor {
        shape: vec![1, EMBEDDING_LEN as u32],
        data: TensorData::U8(vec![1; EMBEDDING_LEN]),
    };
    assert_eq!(embedding(&wrong), None);
}
