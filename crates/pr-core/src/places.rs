//! Rust-only (no C# counterpart): places where photos were taken. Pure: groups of near photos, the text of a position
//! and its map address. Positions are private data: they never go to a log.

use crate::metadata::gps::GeoPoint;

/// Photos this near the first photo of a group belong to it.
pub const GROUP_RADIUS_METRES: f64 = 1_000.0;

const EARTH_RADIUS_METRES: f64 = 6_371_008.8;

/// One photo with a position.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacePhoto {
    pub point: GeoPoint,
    pub city: Option<String>,
    pub country: Option<String>,
}

/// Photos taken near one another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceGroup {
    /// The most frequent city and country, else the rounded position of the first photo.
    pub name: String,
    /// Indexes into the photos given, ascending.
    pub members: Vec<usize>,
}

/// Great-circle distance by the haversine formula; right across 180 degrees and at the poles.
#[must_use]
pub fn distance_metres(a: GeoPoint, b: GeoPoint) -> f64 {
    let (first, second) = (a.latitude.to_radians(), b.latitude.to_radians());
    let north = ((second - first) / 2.0).sin();
    let east = ((b.longitude - a.longitude).to_radians() / 2.0).sin();
    let square = north * north + first.cos() * second.cos() * east * east;
    2.0 * EARTH_RADIUS_METRES * square.sqrt().min(1.0).asin()
}

/// Groups `photos` in their order: each one joins the first group whose first photo is within `radius_metres`, else it
/// starts a group. The groups are in the order of their first photo.
#[must_use]
pub fn group(photos: &[PlacePhoto], radius_metres: f64) -> Vec<PlaceGroup> {
    let mut groups: Vec<(GeoPoint, Vec<usize>)> = Vec::new();
    for (index, photo) in photos.iter().enumerate() {
        let near = groups.iter_mut().find(|(first, _)| {
            // The distance is never below the one along the meridian: most groups are told apart without trigonometry.
            (first.latitude - photo.point.latitude).abs().to_radians() * EARTH_RADIUS_METRES <= radius_metres
                && distance_metres(*first, photo.point) <= radius_metres
        });
        match near {
            Some((_, members)) => members.push(index),
            None => groups.push((photo.point, vec![index])),
        }
    }
    groups
        .into_iter()
        .map(|(first, members)| PlaceGroup {
            name: name_of(photos, &members).unwrap_or_else(|| format!("{:.3}, {:.3}", first.latitude, first.longitude)),
            members,
        })
        .collect()
}

/// The most frequent city and country of `members`; of two as frequent, the one seen first.
fn name_of(photos: &[PlacePhoto], members: &[usize]) -> Option<String> {
    let mut seen: Vec<(String, usize)> = Vec::new();
    for photo in members.iter().filter_map(|&index| photos.get(index)) {
        let parts: Vec<&str> = [photo.city.as_deref(), photo.country.as_deref()]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect();
        if parts.is_empty() {
            continue;
        }
        let name = parts.join(", ");
        match seen.iter_mut().find(|(known, _)| *known == name) {
            Some((_, count)) => *count += 1,
            None => seen.push((name, 1)),
        }
    }
    let mut best: Option<(String, usize)> = None;
    for (name, count) in seen {
        if best.as_ref().is_none_or(|(_, most)| count > *most) {
            best = Some((name, count));
        }
    }
    best.map(|(name, _)| name)
}

/// `latitude, longitude` with 6 decimals, whatever the number format of the user.
#[must_use]
pub fn coordinates_text(point: GeoPoint) -> String {
    format!("{:.6}, {:.6}", point.latitude, point.longitude)
}

/// The OpenStreetMap page that marks `point`; `None` for numbers that are no position. Made of the numbers only.
#[must_use]
pub fn map_url(point: GeoPoint) -> Option<String> {
    let GeoPoint {
        latitude, longitude, ..
    } = GeoPoint::new(point.latitude, point.longitude, None)?;
    Some(format!(
        "https://www.openstreetmap.org/?mlat={latitude:.6}&mlon={longitude:.6}#map=15/{latitude:.6}/{longitude:.6}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(latitude: f64, longitude: f64) -> GeoPoint {
        GeoPoint {
            latitude,
            longitude,
            altitude: None,
        }
    }

    fn photo(latitude: f64, longitude: f64, city: Option<&str>, country: Option<&str>) -> PlacePhoto {
        PlacePhoto {
            point: point(latitude, longitude),
            city: city.map(str::to_owned),
            country: country.map(str::to_owned),
        }
    }

    fn members(photos: &[PlacePhoto]) -> Vec<Vec<usize>> {
        group(photos, GROUP_RADIUS_METRES)
            .into_iter()
            .map(|group| group.members)
            .collect()
    }

    #[test]
    fn near_photos_share_a_group_in_the_order_given() {
        // 208 m and 2391 m north of the first.
        let photos = [
            photo(21.0285, 105.8048, None, None),
            photo(21.05, 105.8048, None, None),
            photo(21.03, 105.806, None, None),
        ];
        assert_eq!(members(&photos), [vec![0, 2], vec![1]]);
    }

    #[test]
    fn the_radius_is_about_one_kilometre() {
        // 990 m and 1012 m north.
        let near = [
            photo(21.0285, 105.8048, None, None),
            photo(21.0374, 105.8048, None, None),
        ];
        let far = [
            photo(21.0285, 105.8048, None, None),
            photo(21.0376, 105.8048, None, None),
        ];
        assert_eq!(members(&near), [vec![0, 1]]);
        assert_eq!(members(&far), [vec![0], vec![1]]);
    }

    #[test]
    fn photos_on_both_sides_of_180_degrees_and_at_a_pole_are_near() {
        // 890 m and 222 m apart; 2224 m is not near.
        let line = [photo(0.0, 179.996, None, None), photo(0.0, -179.996, None, None)];
        assert_eq!(members(&line), [vec![0, 1]]);
        let pole = [photo(89.999, 0.0, None, None), photo(89.999, 180.0, None, None)];
        assert_eq!(members(&pole), [vec![0, 1]]);
        let apart = [photo(0.0, 179.99, None, None), photo(0.0, -179.99, None, None)];
        assert_eq!(members(&apart), [vec![0], vec![1]]);
    }

    #[test]
    fn a_group_is_named_after_its_most_frequent_city_else_its_position() {
        let photos = [
            photo(10.0, 106.0, Some("Thu Duc"), Some("Vietnam")),
            photo(10.0, 106.0, Some("Saigon"), Some("Vietnam")),
            photo(10.0, 106.0, Some("Saigon"), Some("Vietnam")),
            photo(20.0, 30.0, None, None),
            photo(-0.5, -7.25, None, Some("Ghana")),
        ];
        let names: Vec<String> = group(&photos, GROUP_RADIUS_METRES)
            .into_iter()
            .map(|group| group.name)
            .collect();
        assert_eq!(names, ["Saigon, Vietnam", "20.000, 30.000", "Ghana"]);
    }

    #[test]
    fn the_map_address_is_made_of_the_numbers_with_a_dot() {
        assert_eq!(coordinates_text(point(-0.5, 7.25)), "-0.500000, 7.250000");
        assert_eq!(
            map_url(point(-0.5, 7.25)).as_deref(),
            Some("https://www.openstreetmap.org/?mlat=-0.500000&mlon=7.250000#map=15/-0.500000/7.250000")
        );
        assert_eq!(map_url(point(91.0, 0.0)), None);
        assert_eq!(map_url(point(f64::NAN, 1.0)), None);
    }
}
