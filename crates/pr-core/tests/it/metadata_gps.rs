//! `metadata/gps.rs`: [`GeoPoint`] and the position in an XMP packet.

use pr_core::metadata::XmpError;
use pr_core::metadata::gps::{GeoPoint, location_from_xmp};

fn packet(body: &str) -> String {
    format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
         <rdf:Description xmlns:exif=\"http://ns.adobe.com/exif/1.0/\"{body}</rdf:Description></rdf:RDF></x:xmpmeta>"
    )
}

fn attributes(latitude: &str, longitude: &str) -> String {
    packet(&format!(
        " exif:GPSLatitude=\"{latitude}\" exif:GPSLongitude=\"{longitude}\">"
    ))
}

fn point(xmp: &str) -> GeoPoint {
    location_from_xmp(xmp.as_bytes())
        .expect("readable")
        .expect("a position")
}

#[test]
fn a_point_refuses_what_is_not_a_position() {
    assert!(GeoPoint::new(90.0, -180.0, Some(-5.0)).is_some());
    assert!(GeoPoint::new(0.0, 1.0, None).is_some());
    for (latitude, longitude, altitude) in [
        (90.1, 0.0, None),
        (0.0, 180.1, None),
        (f64::NAN, 1.0, None),
        (1.0, f64::INFINITY, None),
        (0.0, 0.0, None),
        (1.0, 1.0, Some(f64::NAN)),
    ] {
        assert_eq!(
            GeoPoint::new(latitude, longitude, altitude),
            None,
            "{latitude} {longitude}"
        );
    }
}

#[test]
fn minutes_and_seconds_forms_are_read_as_attributes() {
    let found = point(&attributes("10,46.5N", "106,41,24E"));
    assert!((found.latitude - 10.775).abs() < 1e-9);
    assert!((found.longitude - 106.69).abs() < 1e-9);
    assert_eq!(found.altitude, None);
    let found = point(&attributes("10,46,30S", "106,41.4W"));
    assert!((found.latitude + 10.775).abs() < 1e-9);
    assert!((found.longitude + 106.69).abs() < 1e-9);
}

#[test]
fn elements_are_read_with_the_altitude() {
    let found = point(&packet(
        "><exif:GPSLatitude>10,46.5N</exif:GPSLatitude><exif:GPSLongitude>106,41.4E</exif:GPSLongitude>\
         <exif:GPSAltitude>125/10</exif:GPSAltitude><exif:GPSAltitudeRef>1</exif:GPSAltitudeRef>",
    ));
    assert_eq!(found.altitude, Some(-12.5));
}

#[test]
fn no_position_and_zero_zero_are_none() {
    assert_eq!(location_from_xmp(packet(">").as_bytes()), Ok(None));
    assert_eq!(location_from_xmp(attributes("0,0N", "0,0E").as_bytes()), Ok(None));
}

#[test]
fn a_position_that_cannot_be_read_is_an_error() {
    for (latitude, longitude) in [
        ("", "106,41E"),
        ("10N", "106,41E"),
        ("10,46", "106,41E"),
        ("10,46E", "106,41E"),
        ("-10,46N", "106,41E"),
        ("10,nanN", "106,41E"),
        ("10,61N", "106,41E"),
        ("10,46.5,30N", "106,41E"),
        ("91,0N", "106,41E"),
    ] {
        let read = location_from_xmp(attributes(latitude, longitude).as_bytes());
        assert!(
            matches!(read, Err(XmpError::UnsupportedValue(_))),
            "{latitude}: {read:?}"
        );
    }
    let half = packet(" exif:GPSLatitude=\"10,46N\">");
    assert!(location_from_xmp(half.as_bytes()).is_err());
    assert!(location_from_xmp(b"not xml").is_err());
}
