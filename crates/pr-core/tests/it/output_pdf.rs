//! The PDF writer (Rust-only): the bytes are read back the way a reader finds them, from the cross-reference table.

use std::io::{self, Write};

use pr_core::output::pdf::{MAX_BYTES, PdfError, PdfWriter};

/// A stand-in picture: the writer only looks at the start marker. It holds a word of the PDF syntax on purpose.
fn jpeg(length: usize) -> Vec<u8> {
    let mut bytes = b"\xFF\xD8\nendstream\n\0".to_vec();
    bytes.resize(length, 0xAB);
    bytes
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

fn number_after(haystack: &[u8], key: &[u8]) -> usize {
    let at = find(haystack, key).expect("the key") + key.len();
    let digits: String = haystack[at..]
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .map(|&byte| char::from(byte))
        .collect();
    digits.parse().expect("a number")
}

/// Every object of the file, found through the cross-reference table: index 0 is object 1.
fn objects(file: &[u8]) -> Vec<&[u8]> {
    let table = number_after(file, b"startxref\n");
    assert!(file[table..].starts_with(b"xref\n0 "));
    let size = number_after(&file[table..], b"xref\n0 ");
    assert_eq!(number_after(file, b"/Size "), size);
    let first = table + find(&file[table..], b"0000000000 65535 f \n").expect("the free entry");
    (1..size)
        .map(|number| {
            let entry = &file[first + number * 20..first + number * 20 + 20];
            assert!(entry.ends_with(b" 00000 n \n"));
            let offset: usize = std::str::from_utf8(&entry[..10])
                .expect("digits")
                .parse()
                .expect("an offset");
            let object = &file[offset..];
            assert!(
                object.starts_with(format!("{number} 0 obj\n").as_bytes()),
                "object {number}"
            );
            object
        })
        .collect()
}

/// The data of a stream object, checked against its `/Length`.
fn stream(object: &[u8]) -> &[u8] {
    let length = number_after(object, b"/Length ");
    let start = find(object, b"stream\n").expect("a stream") + b"stream\n".len();
    assert!(object[start + length..].starts_with(b"\nendstream\nendobj\n"));
    &object[start..start + length]
}

fn two_pages() -> Vec<u8> {
    let mut file = Vec::new();
    let mut pdf = PdfWriter::begin(&mut file, "Ảnh cưới 😀").expect("begin");
    pdf.page(210.0, 297.0, &jpeg(100), 2480, 3508).expect("page 1");
    pdf.page(297.0, 210.0, &jpeg(300), 3508, 2480).expect("page 2");
    pdf.finish().expect("finish");
    file
}

#[test]
fn the_cross_reference_table_points_at_every_object_and_the_streams_have_their_length() {
    let file = two_pages();
    assert!(file.starts_with(b"%PDF-1.7\n%"));
    assert!(file.ends_with(b"%%EOF\n"));
    let objects = objects(&file);
    assert_eq!(objects.len(), 4 + 2 * 3);
    assert!(find(objects[1], b"/Type /Pages /Count 2 /Kids [ 5 0 R 8 0 R ]").is_some());
    assert!(find(objects[4], b"/MediaBox [0 0 595.2756 841.8898]").is_some());
    assert_eq!(stream(objects[5]), b"q 595.2756 0 0 841.8898 0 0 cm /Im0 Do Q");
    assert_eq!(stream(objects[6]), jpeg(100));
    assert!(find(objects[6], b"/Width 2480 /Height 3508 /ColorSpace [/ICCBased 4 0 R]").is_some());
    assert!(find(objects[6], b"/Filter /DCTDecode").is_some());
    assert!(find(objects[7], b"/MediaBox [0 0 841.8898 595.2756]").is_some());
    assert_eq!(stream(objects[9]), jpeg(300));
    assert_eq!(stream(objects[3]), pr_core::edit::srgb_icc::srgb_icc());
}

#[test]
fn the_title_is_utf16_and_no_date_is_written() {
    let file = two_pages();
    let info = objects(&file)[2];
    // "Ảnh cưới 😀" in UTF-16BE behind its byte order mark.
    let title = b"/Title <FEFF1EA2006E00680020006301B01EDB00690020D83DDE00> /Producer (PhotoReview)";
    assert!(find(info, title).is_some());
    assert!(find(&file, b"CreationDate").is_none());
    assert!(find(&file, b"ModDate").is_none());
}

#[test]
fn a_page_past_the_limit_is_refused_whole_and_the_book_still_closes() {
    const LIMIT: u64 = 8_000;
    const { assert!(MAX_BYTES < 2 * 1024 * 1024 * 1024) };
    let mut file = Vec::new();
    let mut pdf = PdfWriter::begin_with_limit(&mut file, "", LIMIT).expect("begin");
    pdf.page(100.0, 100.0, &jpeg(1_000), 10, 10).expect("fits");
    assert!(matches!(
        pdf.page(100.0, 100.0, &jpeg(10_000), 10, 10),
        Err(PdfError::TooLarge)
    ));
    pdf.finish().expect("finish");
    assert!(file.len() as u64 <= LIMIT);
    assert_eq!(objects(&file).len(), 4 + 3);

    let mut nothing = Vec::new();
    assert!(matches!(
        PdfWriter::begin_with_limit(&mut nothing, "", 100),
        Err(PdfError::TooLarge)
    ));
    assert!(nothing.is_empty());
}

#[test]
fn bad_pages_and_an_empty_book_are_refused() {
    let mut file = Vec::new();
    let mut pdf = PdfWriter::begin(&mut file, "t").expect("begin");
    for (width, height) in [(0.0, 10.0), (10.0, f64::NAN), (f64::INFINITY, 10.0), (10.0, 6000.0)] {
        assert!(matches!(
            pdf.page(width, height, &jpeg(20), 1, 1),
            Err(PdfError::Invalid(_))
        ));
    }
    assert!(matches!(pdf.page(10.0, 10.0, b"PNG", 1, 1), Err(PdfError::Invalid(_))));
    assert!(matches!(
        pdf.page(10.0, 10.0, &jpeg(20), 0, 1),
        Err(PdfError::Invalid(_))
    ));
    assert!(matches!(pdf.finish(), Err(PdfError::Invalid(_))));
}

/// Takes `room` bytes and then fails, like a full disk.
struct Full {
    room: usize,
}

impl Write for Full {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.room {
            return Err(io::Error::other("full"));
        }
        self.room -= bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_failed_write_cannot_end_in_a_finished_book() {
    let mut out = Full { room: 6_000 };
    let mut pdf = PdfWriter::begin(&mut out, "t").expect("begin");
    assert!(matches!(
        pdf.page(10.0, 10.0, &jpeg(10_000), 1, 1),
        Err(PdfError::Io(_))
    ));
    assert!(matches!(pdf.finish(), Err(PdfError::Invalid(_))));
}
