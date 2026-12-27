//! Rust-only, no C# counterpart: the models the analysis may use, its limits and what a request costs. Money is in
//! nano-dollars (a billionth of a dollar) and every sum saturates.

/// The longest edge, in pixels, of a picture that is sent.
pub const LONG_EDGE: u32 = 1092;
/// The most photos of one description run.
pub const MAX_DESCRIBE: usize = 50;
/// The fewest photos of one comparison.
pub const COMPARE_MIN: usize = 2;
/// The most photos of one comparison.
pub const COMPARE_MAX: usize = 8;
/// The output limit of one description request, thinking included.
pub const MAX_TOKENS_DESCRIBE: u32 = 4000;
/// The output limit of one comparison request, thinking included.
pub const MAX_TOKENS_COMPARE: u32 = 8000;
/// When the prices below were read.
pub const PRICES_AS_OF: &str = "2026-12";

/// A picture is billed in square patches of this many pixels.
const PATCH: u32 = 28;
const ESTIMATE_TEXT_TOKENS: u64 = 900;
const WORST_CASE_TEXT_TOKENS: u64 = 1500;
/// Assumed, not measured: what the model writes for one described photo and for one comparison.
const ESTIMATE_DESCRIBE_OUTPUT: u64 = 1000;
const ESTIMATE_COMPARE_OUTPUT: u64 = 2000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AnalysisModel {
    #[default]
    Opus56,
    Sonnet56,
    /// Its price here holds for prompts of up to 100,000 tokens, which the limits above never reach.
    Haiku55,
}

impl AnalysisModel {
    pub const ALL: [Self; 3] = [Self::Opus56, Self::Sonnet56, Self::Haiku55];

    /// The name the API knows.
    pub fn id(self) -> &'static str {
        match self {
            Self::Opus56 => "claude-opus-5-6",
            Self::Sonnet56 => "claude-sonnet-5-6",
            Self::Haiku55 => "claude-haiku-5-5",
        }
    }

    /// The name shown to the user.
    pub fn name(self) -> &'static str {
        match self {
            Self::Opus56 => "Claude Opus 5.6",
            Self::Sonnet56 => "Claude Sonnet 5.6",
            Self::Haiku55 => "Claude Haiku 5.5",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|model| model.id() == id)
    }

    /// Nano-dollars per input token.
    pub fn input_price(self) -> u64 {
        match self {
            Self::Opus56 => 4000,
            Self::Sonnet56 => 2000,
            Self::Haiku55 => 100,
        }
    }

    /// Nano-dollars per output token.
    pub fn output_price(self) -> u64 {
        match self {
            Self::Opus56 => 20_000,
            Self::Sonnet56 => 10_000,
            Self::Haiku55 => 500,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnalysisKind {
    /// One request for each photo.
    Describe,
    /// One request for all the photos.
    Compare,
}

impl AnalysisKind {
    pub fn max_tokens(self) -> u32 {
        match self {
            Self::Describe => MAX_TOKENS_DESCRIBE,
            Self::Compare => MAX_TOKENS_COMPARE,
        }
    }
}

/// What the API says one request used.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Run inside the US, which costs a tenth more on every token.
    pub us_inference: bool,
}

pub fn picture_tokens(width: u32, height: u32) -> u64 {
    u64::from(width.div_ceil(PATCH)).saturating_mul(u64::from(height.div_ceil(PATCH)))
}

pub fn cost(model: AnalysisModel, usage: Usage) -> u64 {
    let input = usage.input_tokens.saturating_mul(model.input_price());
    let output = usage.output_tokens.saturating_mul(model.output_price());
    let plain = input.saturating_add(output);
    if usage.us_inference {
        plain.saturating_add(plain.div_ceil(10))
    } else {
        plain
    }
}

/// The likely cost of a run on `photos` photos, each taken as a square of `long_edge`. The output size is an
/// assumption, not a measurement.
pub fn estimate(kind: AnalysisKind, model: AnalysisModel, long_edge: u32, photos: usize) -> u64 {
    if photos == 0 {
        return 0;
    }
    let photos = u64::try_from(photos).unwrap_or(u64::MAX);
    let picture = picture_tokens(long_edge, long_edge);
    match kind {
        AnalysisKind::Describe => {
            let one = Usage {
                input_tokens: picture.saturating_add(ESTIMATE_TEXT_TOKENS),
                output_tokens: ESTIMATE_DESCRIBE_OUTPUT,
                us_inference: false,
            };
            cost(model, one).saturating_mul(photos)
        }
        AnalysisKind::Compare => cost(
            model,
            Usage {
                input_tokens: picture.saturating_mul(photos).saturating_add(ESTIMATE_TEXT_TOKENS),
                output_tokens: ESTIMATE_COMPARE_OUTPUT,
                us_inference: false,
            },
        ),
    }
}

/// The most a run on pictures of these sizes may cost: every request writes its whole output limit, and runs inside
/// the US, which the workspace may choose without the request saying so.
pub fn worst_case(kind: AnalysisKind, model: AnalysisModel, pictures: &[(u32, u32)]) -> u64 {
    if pictures.is_empty() {
        return 0;
    }
    let output_tokens = u64::from(kind.max_tokens());
    let request = |tokens: u64| {
        cost(
            model,
            Usage {
                input_tokens: tokens.saturating_add(WORST_CASE_TEXT_TOKENS),
                output_tokens,
                us_inference: true,
            },
        )
    };
    let tokens = pictures.iter().map(|&(width, height)| picture_tokens(width, height));
    match kind {
        AnalysisKind::Describe => tokens.map(request).fold(0, u64::saturating_add),
        AnalysisKind::Compare => request(tokens.fold(0, u64::saturating_add)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDE_AND_TALL: [(u32, u32); 2] = [(1092, 728), (728, 1092)];

    #[test]
    fn ids_names_and_the_default() {
        assert_eq!(AnalysisModel::default(), AnalysisModel::Opus56);
        for (model, id, name) in [
            (AnalysisModel::Opus56, "claude-opus-5-6", "Claude Opus 5.6"),
            (AnalysisModel::Sonnet56, "claude-sonnet-5-6", "Claude Sonnet 5.6"),
            (AnalysisModel::Haiku55, "claude-haiku-5-5", "Claude Haiku 5.5"),
        ] {
            assert_eq!(model.id(), id);
            assert_eq!(model.name(), name);
            assert_eq!(AnalysisModel::from_id(id), Some(model));
        }
        assert_eq!(AnalysisModel::from_id("claude-opus-5-6 "), None);
    }

    #[test]
    fn picture_tokens_counts_whole_patches() {
        assert_eq!(picture_tokens(1092, 1092), 1521);
        assert_eq!(picture_tokens(1092, 728), 1014);
        assert_eq!(picture_tokens(1, 1), 1);
        assert_eq!(picture_tokens(28, 29), 2);
        assert_eq!(picture_tokens(0, 500), 0);
    }

    #[test]
    fn prices_match_the_hand_computed_cases() {
        let usage = Usage {
            input_tokens: 1234,
            output_tokens: 567,
            us_inference: false,
        };
        // (model, 12 descriptions, one comparison of 3, worst descriptions, worst comparison, cost of `usage`)
        for (model, describe, compare, worst_describe, worst_compare, used) in [
            (
                AnalysisModel::Opus56,
                356_208_000,
                61_852_000,
                198_123_200,
                191_523_200,
                16_276_000,
            ),
            (
                AnalysisModel::Sonnet56,
                178_104_000,
                30_926_000,
                99_061_600,
                95_761_600,
                8_138_000,
            ),
            (
                AnalysisModel::Haiku55,
                8_905_200,
                1_546_300,
                4_953_080,
                4_788_080,
                406_900,
            ),
        ] {
            let kind = AnalysisKind::Describe;
            assert_eq!(estimate(kind, model, LONG_EDGE, 12), describe);
            assert_eq!(worst_case(kind, model, &WIDE_AND_TALL), worst_describe);
            let kind = AnalysisKind::Compare;
            assert_eq!(estimate(kind, model, LONG_EDGE, 3), compare);
            assert_eq!(worst_case(kind, model, &WIDE_AND_TALL), worst_compare);
            assert_eq!(cost(model, usage), used);
        }
    }

    #[test]
    fn inference_inside_the_us_costs_a_tenth_more() {
        let usage = Usage {
            input_tokens: 1234,
            output_tokens: 567,
            us_inference: true,
        };
        assert_eq!(cost(AnalysisModel::Opus56, usage), 17_903_600);
    }

    #[test]
    fn no_photos_cost_nothing() {
        for kind in [AnalysisKind::Describe, AnalysisKind::Compare] {
            assert_eq!(estimate(kind, AnalysisModel::Opus56, LONG_EDGE, 0), 0);
            assert_eq!(worst_case(kind, AnalysisModel::Opus56, &[]), 0);
        }
    }

    #[test]
    fn sums_saturate() {
        let usage = Usage {
            input_tokens: u64::MAX,
            output_tokens: u64::MAX,
            us_inference: true,
        };
        assert_eq!(cost(AnalysisModel::Opus56, usage), u64::MAX);
        let kind = AnalysisKind::Describe;
        assert_eq!(estimate(kind, AnalysisModel::Opus56, u32::MAX, usize::MAX), u64::MAX);
        let huge = [(u32::MAX, u32::MAX); 2];
        assert_eq!(worst_case(kind, AnalysisModel::Opus56, &huge), u64::MAX);
    }

    #[test]
    fn the_largest_request_stays_in_the_lower_haiku_price() {
        let largest = [(LONG_EDGE, LONG_EDGE); COMPARE_MAX];
        let pictures: u64 = largest
            .iter()
            .map(|&(width, height)| picture_tokens(width, height))
            .sum();
        assert_eq!(pictures + WORST_CASE_TEXT_TOKENS, 13_668);
        assert!(pictures + WORST_CASE_TEXT_TOKENS <= 100_000);
    }
}
