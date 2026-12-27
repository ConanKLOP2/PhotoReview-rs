//! Rust-only, no C# counterpart: the user's yes for one analysis job. A request can be built only from that
//! yes ([`AnalysisConsent`]), only for the photos the user was asked about, once each and within the cost limit.
//!
//! The consent comes from [`AnalysisConsent::ask`] alone and cannot be copied:
//!
//! ```
//! fn named<T>() {}
//! named::<pr_core::analysis::consent::AnalysisConsent>();
//! ```
//!
//! ```compile_fail
//! use pr_core::analysis::consent::AnalysisConsent;
//! let consent = AnalysisConsent { job: todo!(), sent: todo!(), open: None, settled: 0 };
//! ```
//!
//! ```compile_fail
//! fn copied<T: Clone>() {}
//! copied::<pr_core::analysis::consent::AnalysisConsent>();
//! ```
//!
//! ```compile_fail
//! fn made_from_nothing<T: Default>() {}
//! made_from_nothing::<pr_core::analysis::consent::AnalysisConsent>();
//! ```

use std::collections::HashSet;
use std::fmt;

use super::models::{
    AnalysisKind, AnalysisModel, COMPARE_MAX, COMPARE_MIN, LONG_EDGE, MAX_DESCRIBE, Usage, cost, estimate, worst_case,
};
use super::request::{self, AnswerLanguage};
use super::secret::{Secret, SecretKind};
use super::transport::{AuthorizedRequest, HOST};
use crate::abstractions::FileStat;
use crate::text::{eq_ignore_case, ignore_case_key};

/// One photo of a job, as it was when the user was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnalysisItem {
    pub path: String,
    pub stat: FileStat,
}

/// What the user is asked to say yes to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnalysisJob {
    pub kind: AnalysisKind,
    pub model: AnalysisModel,
    pub language: AnswerLanguage,
    pub secret: SecretKind,
    pub items: Vec<AnalysisItem>,
    /// The most the job may cost, in nano-dollars.
    pub limit: u64,
}

/// What a consent dialog shows.
#[derive(Clone, Copy, Debug)]
pub struct AnalysisQuestion<'a> {
    pub job: &'a AnalysisJob,
    /// The likely cost, in nano-dollars.
    pub estimate: u64,
    pub long_edge: u32,
    pub host: &'static str,
}

/// Why a job is not even asked about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobRefusal {
    NoPhotos,
    TooManyPhotos {
        most: usize,
    },
    TooFewPhotos,
    /// One path is in the job twice.
    Repeated,
    /// The likely cost, or the most the first request may cost, is above the limit. `photos_that_fit` is 0 when not
    /// even the smallest job fits.
    OverLimit {
        photos_that_fit: usize,
    },
}

/// A photo made ready to be sent.
pub struct PreparedPicture {
    pub path: String,
    /// The stat of the file the pixels were read from.
    pub stat: FileStat,
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl fmt::Debug for PreparedPicture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedPicture")
            .field("jpeg_length", &self.jpeg.len())
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

/// How one request ended, for the bill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Billing {
    Nothing,
    Used(Usage),
    Unknown,
}

/// Why a request is not built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsentRefusal {
    AlreadySent,
    /// The job has no such request, or another one is not settled yet.
    OutOfOrder,
    OtherPhoto,
    /// The file is not the one the user was asked about any more.
    Changed,
    /// A side is above the long edge, or the JPEG is not of the size given for it.
    TooLarge,
    /// Not a JPEG that is shown to hold no metadata.
    HoldsMetadata,
    LimitReached,
}

/// The user's yes for one job.
#[derive(Debug)]
pub struct AnalysisConsent {
    job: AnalysisJob,
    sent: Vec<bool>,
    /// The request that is not settled, and the most it may cost.
    open: Option<(usize, u64)>,
    settled: u64,
}

impl AnalysisConsent {
    /// Checks the job, then calls `answer` once. `Ok(None)` is the user's no.
    pub fn ask(
        job: AnalysisJob,
        answer: impl FnOnce(&AnalysisQuestion<'_>) -> bool,
    ) -> Result<Option<Self>, JobRefusal> {
        check(&job)?;
        let likely = estimate(job.kind, job.model, LONG_EDGE, job.items.len());
        let yes = answer(&AnalysisQuestion {
            job: &job,
            estimate: likely,
            long_edge: LONG_EDGE,
            host: HOST,
        });
        Ok(yes.then(|| {
            let requests = match job.kind {
                AnalysisKind::Describe => job.items.len(),
                AnalysisKind::Compare => 1,
            };
            Self {
                job,
                sent: vec![false; requests],
                open: None,
                settled: 0,
            }
        }))
    }

    pub fn job(&self) -> &AnalysisJob {
        &self.job
    }

    /// A description has one request for each photo, in the order of the job; a comparison has one.
    pub fn requests(&self) -> usize {
        self.sent.len()
    }

    /// In nano-dollars. A request that is not settled counts with the most it may cost.
    pub fn spent(&self) -> u64 {
        self.settled.saturating_add(self.open.map_or(0, |(_, worst)| worst))
    }

    /// Builds request `request` from `pictures`, which must be its photos in order.
    pub fn authorize(
        &mut self,
        request: usize,
        pictures: Vec<PreparedPicture>,
        secret: &Secret,
    ) -> Result<AuthorizedRequest, ConsentRefusal> {
        if self.sent.get(request) == Some(&true) {
            return Err(ConsentRefusal::AlreadySent);
        }
        if self.open.is_some() {
            return Err(ConsentRefusal::OutOfOrder);
        }
        let items = match self.job.kind {
            AnalysisKind::Describe => self.job.items.get(request..=request),
            AnalysisKind::Compare => (request == 0).then_some(self.job.items.as_slice()),
        }
        .ok_or(ConsentRefusal::OutOfOrder)?;
        if pictures.len() != items.len() {
            return Err(ConsentRefusal::OtherPhoto);
        }
        for (picture, item) in pictures.iter().zip(items) {
            check_picture(picture, item)?;
        }
        let sizes: Vec<(u32, u32)> = pictures.iter().map(|picture| (picture.width, picture.height)).collect();
        let worst = worst_case(self.job.kind, self.job.model, &sizes);
        if self.spent().saturating_add(worst) > self.job.limit {
            return Err(ConsentRefusal::LimitReached);
        }
        let jpegs: Vec<&[u8]> = pictures.iter().map(|picture| picture.jpeg.as_slice()).collect();
        let body = request::body(self.job.kind, self.job.model, self.job.language, &jpegs);
        let sent = self.sent.get_mut(request).ok_or(ConsentRefusal::OutOfOrder)?;
        *sent = true;
        self.open = Some((request, worst));
        Ok(
            AuthorizedRequest::new(secret.header_value().to_owned(), body.into_bytes())
                .in_workspace(secret.workspace()),
        )
    }

    /// The open request is about to be sent again after an attempt that may have been billed: that attempt counts with
    /// the most it may cost. `false` when one more attempt no longer fits the limit, or `request` is not the open one.
    pub fn bill_attempt(&mut self, request: usize) -> bool {
        match self.open {
            Some((open, worst)) if open == request => {
                self.settled = self.settled.saturating_add(worst);
                self.spent() <= self.job.limit
            }
            _ => false,
        }
    }

    /// Records how the open request ended. A request that is not the open one changes nothing.
    pub fn settle(&mut self, request: usize, outcome: Billing) {
        let Some((open, worst)) = self.open else {
            return;
        };
        if open != request {
            return;
        }
        let billed = match outcome {
            Billing::Nothing => 0,
            Billing::Used(usage) => cost(self.job.model, usage),
            Billing::Unknown => worst,
        };
        self.settled = self.settled.saturating_add(billed);
        self.open = None;
    }
}

fn check(job: &AnalysisJob) -> Result<(), JobRefusal> {
    let photos = job.items.len();
    if photos == 0 {
        return Err(JobRefusal::NoPhotos);
    }
    let (fewest, most) = match job.kind {
        AnalysisKind::Describe => (1, MAX_DESCRIBE),
        AnalysisKind::Compare => (COMPARE_MIN, COMPARE_MAX),
    };
    if photos > most {
        return Err(JobRefusal::TooManyPhotos { most });
    }
    if photos < fewest {
        return Err(JobRefusal::TooFewPhotos);
    }
    let mut seen = HashSet::new();
    if !job.items.iter().all(|item| seen.insert(ignore_case_key(&item.path))) {
        return Err(JobRefusal::Repeated);
    }
    // The first request is reserved at its worst case, so a yes to a job that cannot start would send nothing.
    let largest = [(LONG_EDGE, LONG_EDGE); COMPARE_MAX];
    let first_request = |count: usize| {
        let pictures = match job.kind {
            AnalysisKind::Describe => 1,
            AnalysisKind::Compare => count,
        };
        worst_case(job.kind, job.model, largest.get(..pictures).unwrap_or(&largest))
    };
    let fits = |count: usize| {
        estimate(job.kind, job.model, LONG_EDGE, count) <= job.limit && first_request(count) <= job.limit
    };
    if !fits(photos) {
        let photos_that_fit = (fewest..photos).rev().find(|&count| fits(count)).unwrap_or(0);
        return Err(JobRefusal::OverLimit { photos_that_fit });
    }
    Ok(())
}

fn check_picture(picture: &PreparedPicture, item: &AnalysisItem) -> Result<(), ConsentRefusal> {
    if !eq_ignore_case(&picture.path, &item.path) {
        return Err(ConsentRefusal::OtherPhoto);
    }
    if picture.stat != item.stat {
        return Err(ConsentRefusal::Changed);
    }
    let side = 1..=LONG_EDGE;
    if !side.contains(&picture.width) || !side.contains(&picture.height) {
        return Err(ConsentRefusal::TooLarge);
    }
    match frame_without_metadata(&picture.jpeg) {
        None => Err(ConsentRefusal::HoldsMetadata),
        Some(size) if size != (picture.width, picture.height) => Err(ConsentRefusal::TooLarge),
        Some(_) => Ok(()),
    }
}

/// Width and height from the frame header of a JPEG whose segments up to the first scan hold no APP1 to APP13 and no
/// comment. `None` for any other bytes: what cannot be followed up to the scan counts as holding some.
fn frame_without_metadata(jpeg: &[u8]) -> Option<(u32, u32)> {
    let mut rest = jpeg.strip_prefix(&[0xFF_u8, 0xD8])?;
    let mut frame = None;
    loop {
        let Some((&0xFF, after)) = rest.split_first() else {
            return None;
        };
        // Any number of FF bytes may come before the marker.
        let start = after.iter().position(|&byte| byte != 0xFF)?;
        let (&marker, after) = after.get(start..).and_then(<[u8]>::split_first)?;
        match marker {
            0xDA => return frame,
            0x00 | 0xD8 | 0xD9 | 0xE1..=0xED | 0xFE => return None,
            // Markers without a length.
            0x01 | 0xD0..=0xD7 => rest = after,
            _ => {
                let length = usize::from(u16::from_be_bytes(*after.first_chunk::<2>()?));
                // The length counts its own two bytes.
                let next = after.get(length..).filter(|_| length >= 2)?;
                // A start of frame: C0 to CF without the tables C4 and CC and the reserved C8.
                if matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
                    // The sample precision, then the height, then the width.
                    let &[_, h0, h1, w0, w1] = after.get(2..length)?.first_chunk::<5>()?;
                    let size = (
                        u32::from(u16::from_be_bytes([w0, w1])),
                        u32::from(u16::from_be_bytes([h0, h1])),
                    );
                    // A picture of one frame is all that is sent.
                    if frame.replace(size).is_some() {
                        return None;
                    }
                }
                rest = next;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::DateTimeUtc;

    const KEY: &str = "sk-test-SENTINEL-0123";
    /// The most one description of a 1092 by 728 picture costs with Opus, and one comparison of two of them.
    const WORST_ONE: u64 = 99_061_600;
    const WORST_COMPARE: u64 = 191_523_200;
    /// The likely cost of one description with Opus.
    const LIKELY_ONE: u64 = 29_684_000;
    /// The most the first request may cost before the picture sizes are known: all of them squares of 1092.
    const FIRST_ONE: u64 = 101_292_400;
    const FIRST_COMPARE: u64 = 195_984_800;
    const PLENTY: u64 = 10_000_000_000;

    fn stat() -> FileStat {
        FileStat {
            length: 100,
            last_write_utc: DateTimeUtc::MIN,
        }
    }

    fn path(index: usize) -> String {
        format!(r"D:\Photos\p{index}.jpg")
    }

    fn job(kind: AnalysisKind, photos: usize, limit: u64) -> AnalysisJob {
        AnalysisJob {
            kind,
            model: AnalysisModel::Opus56,
            language: AnswerLanguage::English,
            secret: SecretKind::Environment,
            items: (0..photos)
                .map(|index| AnalysisItem {
                    path: path(index),
                    stat: stat(),
                })
                .collect(),
            limit,
        }
    }

    fn yes(kind: AnalysisKind, photos: usize, limit: u64) -> AnalysisConsent {
        AnalysisConsent::ask(job(kind, photos, limit), |_| true)
            .expect("a good job")
            .expect("a yes")
    }

    /// The least a JPEG needs for the walk: APP0, a table, the frame header and the start of the scan.
    fn jpeg_of(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = vec![
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x03, 0x00, 0xFF, 0xC0, 0x00, 0x0B, 0x08,
        ];
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&[0x01, 0x01, 0x11, 0x00, 0xFF, 0xDA, 0x00, 0x02, 0xFF, 0xD9]);
        bytes
    }

    fn jpeg() -> Vec<u8> {
        jpeg_of(1092, 728)
    }

    /// [`jpeg`] with one more segment behind the start of the image.
    fn jpeg_with(marker: u8) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xD8, 0xFF, marker, 0x00, 0x08];
        bytes.extend_from_slice(b"Exif\0\0");
        bytes.extend_from_slice(jpeg().get(2..).expect("a tail"));
        bytes
    }

    fn picture(index: usize) -> PreparedPicture {
        PreparedPicture {
            path: path(index),
            stat: stat(),
            jpeg: jpeg(),
            width: 1092,
            height: 728,
        }
    }

    fn secret() -> Secret {
        Secret::from_text(KEY).expect("a key")
    }

    fn send(consent: &mut AnalysisConsent, request: usize, pictures: Vec<PreparedPicture>) -> Option<ConsentRefusal> {
        consent.authorize(request, pictures, &secret()).err()
    }

    #[test]
    fn a_no_gives_no_consent_and_the_question_is_asked_once() {
        let mut questions = 0;
        let got = AnalysisConsent::ask(job(AnalysisKind::Describe, 2, PLENTY), |question| {
            questions += 1;
            assert_eq!(question.job, &job(AnalysisKind::Describe, 2, PLENTY));
            assert_eq!(question.estimate, 2 * LIKELY_ONE);
            assert_eq!(question.long_edge, 1092);
            assert_eq!(question.host, "api.anthropic.com");
            false
        });
        assert!(matches!(got, Ok(None)));
        assert_eq!(questions, 1);
    }

    #[test]
    fn a_bad_job_is_refused_without_a_question() {
        let mut repeated = job(AnalysisKind::Describe, 2, PLENTY);
        repeated.items[1].path = repeated.items[0].path.to_uppercase();
        for (bad, refusal) in [
            (job(AnalysisKind::Describe, 0, PLENTY), JobRefusal::NoPhotos),
            (job(AnalysisKind::Compare, 0, PLENTY), JobRefusal::NoPhotos),
            (
                job(AnalysisKind::Describe, 51, u64::MAX),
                JobRefusal::TooManyPhotos { most: 50 },
            ),
            (
                job(AnalysisKind::Compare, 9, u64::MAX),
                JobRefusal::TooManyPhotos { most: 8 },
            ),
            (job(AnalysisKind::Compare, 1, PLENTY), JobRefusal::TooFewPhotos),
            (repeated, JobRefusal::Repeated),
        ] {
            let got = AnalysisConsent::ask(bad, |_| panic!("asked about a bad job"));
            assert_eq!(got.err(), Some(refusal));
        }
        assert_eq!(yes(AnalysisKind::Describe, 50, u64::MAX).requests(), 50);
        assert_eq!(yes(AnalysisKind::Compare, 8, u64::MAX).requests(), 1);
    }

    #[test]
    fn a_job_above_the_limit_says_how_many_photos_fit() {
        for (kind, photos, limit, photos_that_fit) in [
            (AnalysisKind::Describe, 6, 5 * LIKELY_ONE, 5),
            (AnalysisKind::Describe, 6, 5 * LIKELY_ONE - 1, 4),
            // Three are likely to fit, and so does the first request at its worst.
            (AnalysisKind::Describe, 6, FIRST_ONE, 3),
            // Likely to fit, but the first request could not be built.
            (AnalysisKind::Describe, 3, FIRST_ONE - 1, 0),
            (AnalysisKind::Describe, 3, 0, 0),
            (AnalysisKind::Compare, 3, FIRST_COMPARE, 2),
            (AnalysisKind::Compare, 3, FIRST_COMPARE - 1, 0),
        ] {
            let got = AnalysisConsent::ask(job(kind, photos, limit), |_| panic!("asked above the limit"));
            assert_eq!(got.err(), Some(JobRefusal::OverLimit { photos_that_fit }), "{limit}");
        }
    }

    #[test]
    fn a_job_that_is_asked_about_can_send_its_first_request() {
        for (kind, photos, limit) in [
            (AnalysisKind::Describe, 3, FIRST_ONE),
            (AnalysisKind::Compare, 2, FIRST_COMPARE),
        ] {
            let mut consent = yes(kind, photos, limit);
            let count = if kind == AnalysisKind::Compare { photos } else { 1 };
            let largest = (0..count)
                .map(|index| PreparedPicture {
                    jpeg: jpeg_of(1092, 1092),
                    height: 1092,
                    ..picture(index)
                })
                .collect();
            assert_eq!(send(&mut consent, 0, largest), None, "{kind:?}");
            assert_eq!(consent.spent(), limit);
        }
    }

    #[test]
    fn a_jpeg_of_another_size_than_the_one_given_is_refused() {
        let two_frames = [&jpeg()[..26], &jpeg()[13..]].concat();
        let without_frame = [&jpeg()[..13], &jpeg()[26..]].concat();
        for (bytes, refusal) in [
            (jpeg_of(6000, 4000), ConsentRefusal::TooLarge),
            (jpeg_of(728, 1092), ConsentRefusal::TooLarge),
            (two_frames, ConsentRefusal::HoldsMetadata),
            (without_frame, ConsentRefusal::HoldsMetadata),
        ] {
            let mut consent = yes(AnalysisKind::Describe, 1, PLENTY);
            let mut picture = picture(0);
            picture.jpeg.clone_from(&bytes);
            assert_eq!(send(&mut consent, 0, vec![picture]), Some(refusal), "{bytes:02X?}");
        }
    }

    #[test]
    fn every_billed_request_counts_against_the_limit() {
        let mut consent = yes(AnalysisKind::Describe, 3, 3 * WORST_ONE - 1);
        for request in 0..2 {
            assert_eq!(send(&mut consent, request, vec![picture(request)]), None);
            consent.settle(request, Billing::Unknown);
        }
        assert_eq!(consent.spent(), 2 * WORST_ONE);
        assert_eq!(
            send(&mut consent, 2, vec![picture(2)]),
            Some(ConsentRefusal::LimitReached)
        );
    }

    #[test]
    fn a_description_sends_each_photo_once_and_one_at_a_time() {
        let mut consent = yes(AnalysisKind::Describe, 2, PLENTY);
        assert_eq!(
            send(&mut consent, 2, vec![picture(2)]),
            Some(ConsentRefusal::OutOfOrder)
        );
        assert_eq!(send(&mut consent, usize::MAX, vec![]), Some(ConsentRefusal::OutOfOrder));
        // The second request holds the second photo.
        assert_eq!(
            send(&mut consent, 1, vec![picture(0)]),
            Some(ConsentRefusal::OtherPhoto)
        );
        assert_eq!(send(&mut consent, 0, vec![picture(0)]), None);
        assert_eq!(
            send(&mut consent, 0, vec![picture(0)]),
            Some(ConsentRefusal::AlreadySent)
        );
        assert_eq!(
            send(&mut consent, 1, vec![picture(1)]),
            Some(ConsentRefusal::OutOfOrder)
        );
        // Only the open request can be settled.
        consent.settle(1, Billing::Nothing);
        assert_eq!(consent.spent(), WORST_ONE);
        consent.settle(0, Billing::Nothing);
        assert_eq!(
            send(&mut consent, 0, vec![picture(0)]),
            Some(ConsentRefusal::AlreadySent)
        );
        assert_eq!(send(&mut consent, 1, vec![picture(1)]), None);
    }

    #[test]
    fn a_comparison_sends_all_its_photos_in_one_request() {
        let mut consent = yes(AnalysisKind::Compare, 2, PLENTY);
        assert_eq!(
            send(&mut consent, 1, vec![picture(1)]),
            Some(ConsentRefusal::OutOfOrder)
        );
        for pictures in [
            vec![picture(0)],
            vec![picture(1), picture(0)],
            vec![picture(0), picture(1), picture(2)],
        ] {
            assert_eq!(send(&mut consent, 0, pictures), Some(ConsentRefusal::OtherPhoto));
        }
        assert_eq!(consent.spent(), 0);
        assert_eq!(send(&mut consent, 0, vec![picture(0), picture(1)]), None);
        assert_eq!(consent.spent(), WORST_COMPARE);
    }

    #[test]
    fn a_picture_that_is_not_the_one_asked_about_is_refused() {
        let mut consent = yes(AnalysisKind::Describe, 1, PLENTY);
        let mut longer = picture(0);
        longer.stat.length += 1;
        let mut newer = picture(0);
        newer.stat.last_write_utc = DateTimeUtc::MAX;
        for pictures in [vec![longer], vec![newer]] {
            assert_eq!(send(&mut consent, 0, pictures), Some(ConsentRefusal::Changed));
        }
        for (width, height) in [(0, 728), (1092, 0), (1093, 728), (728, 1093)] {
            let mut sized = picture(0);
            (sized.width, sized.height) = (width, height);
            let got = send(&mut consent, 0, vec![sized]);
            assert_eq!(got, Some(ConsentRefusal::TooLarge), "{width}x{height}");
        }
        assert_eq!(consent.spent(), 0);
        let mut other_case = picture(0);
        other_case.path = other_case.path.to_uppercase();
        assert_eq!(send(&mut consent, 0, vec![other_case]), None);
    }

    #[test]
    fn a_jpeg_with_metadata_is_refused() {
        let mut filled = vec![0xFF, 0xD8, 0xFF, 0xFF];
        filled.extend_from_slice(jpeg_with(0xE1).get(2..).expect("a tail"));
        let bad = [
            jpeg_with(0xE1),
            jpeg_with(0xE2),
            jpeg_with(0xED),
            jpeg_with(0xFE),
            filled,
            Vec::new(),
            b"\x89PNG".to_vec(),
            vec![0xFF, 0xD8],
            vec![0xFF, 0xD8, 0xFF, 0xD9],
            // A length that runs past the end, and one that does not count itself.
            vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x09, 0xFF, 0xDA],
            vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x01, 0xFF, 0xDA],
        ];
        for bytes in bad {
            let mut consent = yes(AnalysisKind::Describe, 1, PLENTY);
            let mut picture = picture(0);
            picture.jpeg.clone_from(&bytes);
            let got = send(&mut consent, 0, vec![picture]);
            assert_eq!(got, Some(ConsentRefusal::HoldsMetadata), "{bytes:02X?}");
        }
        // C4, C8 and CC lie between the start of frame markers and are not one.
        for marker in [0xC4, 0xC8, 0xCC, 0xE0, 0xEE] {
            let frame = frame_without_metadata(&jpeg_with(marker));
            assert_eq!(frame, Some((1092, 728)), "{marker:02X}");
        }
    }

    #[test]
    fn every_start_of_frame_marker_gives_the_size() {
        for marker in [
            0xC0, 0xC1, 0xC2, 0xC3, 0xC5, 0xC6, 0xC7, 0xC9, 0xCA, 0xCB, 0xCD, 0xCE, 0xCF,
        ] {
            let mut bytes = jpeg();
            assert_eq!(bytes[14], 0xC0);
            bytes[14] = marker;
            assert_eq!(frame_without_metadata(&bytes), Some((1092, 728)), "{marker:02X}");
        }
    }

    #[test]
    fn the_limit_holds_to_the_nano_dollar() {
        for (limit, second) in [
            (2 * WORST_ONE, None),
            (2 * WORST_ONE - 1, Some(ConsentRefusal::LimitReached)),
        ] {
            let mut consent = yes(AnalysisKind::Describe, 2, limit);
            assert_eq!(send(&mut consent, 0, vec![picture(0)]), None);
            consent.settle(0, Billing::Unknown);
            assert_eq!(consent.spent(), WORST_ONE);
            assert_eq!(send(&mut consent, 1, vec![picture(1)]), second);
        }
    }

    #[test]
    fn what_was_billed_replaces_the_worst_case() {
        let small = Usage {
            input_tokens: 1000,
            output_tokens: 100,
            us_inference: false,
        };
        let large = Usage {
            input_tokens: 100_000,
            output_tokens: 10_000,
            us_inference: false,
        };
        for (outcome, spent, second) in [
            (Billing::Nothing, 0, None),
            (Billing::Used(small), 6_000_000, None),
            (Billing::Used(large), 600_000_000, Some(ConsentRefusal::LimitReached)),
            (Billing::Unknown, WORST_ONE, Some(ConsentRefusal::LimitReached)),
        ] {
            // Room for one worst case and the small bill.
            let mut consent = yes(AnalysisKind::Describe, 2, WORST_ONE + 6_000_000);
            assert_eq!(send(&mut consent, 0, vec![picture(0)]), None);
            assert_eq!(consent.spent(), WORST_ONE);
            consent.settle(0, outcome);
            assert_eq!(consent.spent(), spent, "{outcome:?}");
            assert_eq!(send(&mut consent, 1, vec![picture(1)]), second, "{outcome:?}");
        }
    }

    #[test]
    fn an_attempt_that_may_have_been_billed_counts_beside_the_next_one() {
        for (limit, room) in [(2 * WORST_ONE, true), (2 * WORST_ONE - 1, false)] {
            let mut consent = yes(AnalysisKind::Describe, 1, limit);
            assert!(!consent.bill_attempt(0), "nothing is open");
            assert_eq!(send(&mut consent, 0, vec![picture(0)]), None);
            assert!(!consent.bill_attempt(1));
            assert_eq!(consent.spent(), WORST_ONE);
            assert_eq!(consent.bill_attempt(0), room);
            assert_eq!(consent.spent(), 2 * WORST_ONE);
            consent.settle(0, Billing::Nothing);
            assert_eq!(consent.spent(), WORST_ONE);
        }
    }

    #[test]
    fn a_request_names_the_workspace_of_the_key() {
        let mut consent = yes(AnalysisKind::Describe, 1, PLENTY);
        let secret = secret().with_workspace(Some("wrkspc_01AbC"));
        let request = consent.authorize(0, vec![picture(0)], &secret).expect("authorized");
        assert_eq!(
            request.headers().last(),
            Some(&("anthropic-workspace-id", "wrkspc_01AbC"))
        );
    }

    #[test]
    fn the_key_is_in_the_header_and_nowhere_else() {
        let mut consent = yes(AnalysisKind::Describe, 1, PLENTY);
        let request = consent.authorize(0, vec![picture(0)], &secret()).expect("authorized");
        assert_eq!(request.headers().first(), Some(&("x-api-key", KEY)));
        let body = String::from_utf8(request.body().to_vec()).expect("the body is text");
        assert!(body.starts_with(r#"{"model":"claude-opus-5-6""#));
        let refusal = consent.authorize(0, vec![picture(0)], &secret()).err();
        for text in [
            body,
            format!("{request:?}"),
            format!("{consent:?}"),
            format!("{refusal:?}"),
        ] {
            assert!(!text.contains("SENTINEL"), "{text}");
        }
    }
}
