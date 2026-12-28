use pr_ai::protocol::{
    FailureKind, Frame, HEADER_LEN, Kind, MAGIC, MAX_BODY, MAX_TEXT, ProtocolError, Tensor, TensorData, VERSION,
    decode, encode, failed, failure, read_frame,
};

fn sample() -> Frame {
    Frame {
        kind: Kind::Run,
        text: "denoise é".to_owned(),
        tensors: vec![
            Tensor {
                shape: vec![1, 2, 2],
                data: TensorData::F32(vec![0.0, -1.5, 2.25, f32::MAX]),
            },
            Tensor {
                shape: vec![3],
                data: TensorData::U8(vec![0, 128, 255]),
            },
        ],
    }
}

/// A frame whose header announces exactly `body`.
fn framed(body: &[u8]) -> Vec<u8> {
    let mut bytes = MAGIC.to_vec();
    bytes.extend_from_slice(&VERSION.to_le_bytes());
    bytes.extend_from_slice(&(Kind::Run as u16).to_le_bytes());
    bytes.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
    bytes.extend_from_slice(body);
    bytes
}

#[test]
fn a_frame_survives_the_round_trip() {
    let frame = sample();
    let bytes = encode(&frame).unwrap();
    assert_eq!(decode(&bytes), Ok((frame.clone(), bytes.len())));
    assert_eq!(read_frame(&mut bytes.as_slice()).unwrap(), frame);
}

#[test]
fn every_truncation_is_refused() {
    let bytes = encode(&sample()).unwrap();
    for n in 0..bytes.len() {
        assert_eq!(decode(&bytes[..n]), Err(ProtocolError::Truncated), "cut at {n}");
        assert!(read_frame(&mut &bytes[..n]).is_err(), "stream cut at {n}");
    }
    let body = &bytes[HEADER_LEN..];
    for n in 0..body.len() {
        assert_eq!(
            decode(&framed(&body[..n])),
            Err(ProtocolError::Truncated),
            "body cut at {n}"
        );
    }
}

#[test]
fn hostile_lengths_are_refused() {
    let mut huge_body = framed(&[]);
    huge_body[8..12].copy_from_slice(&u32::try_from(MAX_BODY + 1).unwrap().to_le_bytes());
    assert_eq!(decode(&huge_body), Err(ProtocolError::TooLarge));

    let huge_text = u32::MAX.to_le_bytes();
    assert_eq!(decode(&framed(&huge_text)), Err(ProtocolError::TooLarge));

    // No text, then the tensors.
    let body = |tail: &[u8]| framed(&[&[0, 0, 0, 0][..], tail].concat());
    assert_eq!(decode(&body(&[200])), Err(ProtocolError::TooLarge));
    assert_eq!(decode(&body(&[1, 1, 7])), Err(ProtocolError::BadTensor));
    assert_eq!(decode(&body(&[1, 9, 0])), Err(ProtocolError::BadTensor));
    let max = u32::MAX.to_le_bytes();
    assert_eq!(
        decode(&body(&[&[1, 1, 3][..], &max, &max, &max].concat())),
        Err(ProtocolError::TooLarge)
    );
    assert_eq!(
        decode(&body(&[&[1, 1, 1][..], &max].concat())),
        Err(ProtocolError::Truncated)
    );
    assert_eq!(decode(&body(&[0, 0])), Err(ProtocolError::TrailingBytes));
}

#[test]
fn a_foreign_header_is_refused() {
    let good = encode(&sample()).unwrap();
    let with = |at: usize, value: u8| {
        let mut bytes = good.clone();
        bytes[at] = value;
        decode(&bytes)
    };
    assert_eq!(with(0, b'X'), Err(ProtocolError::BadMagic));
    assert_eq!(with(4, 9), Err(ProtocolError::BadVersion(9)));
    assert_eq!(with(6, 99), Err(ProtocolError::BadKind(99)));
}

#[test]
fn a_frame_takes_the_outputs_of_the_face_detector_and_no_more_than_sixteen() {
    let tensor = Tensor {
        shape: vec![1],
        data: TensorData::U8(vec![7]),
    };
    let with = |count: usize| Frame {
        kind: Kind::Output,
        text: String::new(),
        tensors: vec![tensor.clone(); count],
    };
    for count in [12, 16] {
        let frame = with(count);
        let bytes = encode(&frame).unwrap();
        assert_eq!(decode(&bytes), Ok((frame, bytes.len())), "{count}");
    }
    assert_eq!(encode(&with(17)), Err(ProtocolError::TooLarge));
    // No text, then a count of 17.
    assert_eq!(decode(&framed(&[0, 0, 0, 0, 17])), Err(ProtocolError::TooLarge));
}

#[test]
fn a_tensor_that_does_not_fill_its_shape_is_not_written() {
    let mut frame = sample();
    frame.tensors[1].shape = vec![4];
    assert_eq!(encode(&frame), Err(ProtocolError::BadTensor));
}

#[test]
fn a_failure_keeps_its_kind_and_a_long_message_is_cut() {
    for kind in [
        FailureKind::DeviceLost,
        FailureKind::ModelRefused,
        FailureKind::OutOfMemory,
        FailureKind::Other,
    ] {
        let frame = failed(kind, "why\nand more");
        assert_eq!(frame.kind, Kind::Failed);
        assert_eq!(failure(&frame.text), (kind, "why\nand more"));
    }
    assert_eq!(failure("something new\ntext"), (FailureKind::Other, "text"));
    let long = failed(FailureKind::Other, &"é".repeat(MAX_TEXT));
    assert!(long.text.len() <= MAX_TEXT);
    assert!(encode(&long).is_ok());
}
