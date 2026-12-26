use pr_ai::manifest::{ManifestError, file_digest, parse};
use pr_test_support::TempRoot;

// SHA-256 of "abc" (FIPS 180-2).
const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn model(id: &str, file: &str, sha256: &str) -> String {
    format!(
        r#"{{"id":"{id}","feature":"denoise","version":"1","file":"{file}","bytes":3,"sha256":"{sha256}",
        "inputs":[{{"name":"input","shape":[1,3,8,8]}}],
        "normalisation":{{"scale":1.0,"mean":[0,0,0],"std":[1,1,1]}},"licence":"MIT","url":"ignored"}}"#
    )
}

fn catalog(models: &[String]) -> String {
    format!(r#"{{"models":[{}]}}"#, models.join(","))
}

#[test]
fn a_file_is_matched_by_length_and_hash() {
    let root = TempRoot::new("ai-manifest");
    let path = root.path().join("m.onnx");
    std::fs::write(&path, b"abc").unwrap();
    let (bytes, digest) = file_digest(&path).unwrap();
    let parsed = parse(&catalog(&[model("a", "m.onnx", &ABC.to_uppercase())])).unwrap();
    assert!(parsed.models[0].matches(bytes, &digest));
    assert!(!parsed.models[0].matches(bytes + 1, &digest));
    assert!(!parsed.models[0].matches(bytes, &[0; 32]));
}

#[test]
fn bad_hashes_are_rejected() {
    for hash in ["", "ab", &ABC[1..], &format!("{ABC}0"), &format!("g{}", &ABC[1..])] {
        assert_eq!(
            parse(&catalog(&[model("a", "m.onnx", hash)])),
            Err(ManifestError::Field("a".to_owned(), "sha256")),
            "{hash}"
        );
    }
}

#[test]
fn file_names_with_a_path_and_repeated_ids_are_rejected() {
    for file in ["", "..", "../m.onnx", "sub/m.onnx", "c:m.onnx"] {
        assert_eq!(
            parse(&catalog(&[model("a", file, ABC)])),
            Err(ManifestError::Field("a".to_owned(), "file")),
            "{file}"
        );
    }
    let twice = catalog(&[model("a", "m.onnx", ABC), model("a", "n.onnx", ABC)]);
    assert_eq!(parse(&twice), Err(ManifestError::Field("a".to_owned(), "id")));
}
