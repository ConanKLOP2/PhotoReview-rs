//! Highlights, shadows, whites and blacks in the tone tables (Rust-only).

use pr_imaging::develop::lut::ToneLut;
use pr_imaging::develop::{DevelopTone, SLIDER_LIMIT, ToneRecipe};

/// The four light values, each with a name.
fn light_values(value: i32) -> [(&'static str, DevelopTone); 4] {
    let none = DevelopTone::default();
    [
        (
            "highlights",
            DevelopTone {
                highlights: value,
                ..none.clone()
            },
        ),
        (
            "shadows",
            DevelopTone {
                shadows: value,
                ..none.clone()
            },
        ),
        (
            "whites",
            DevelopTone {
                whites: value,
                ..none.clone()
            },
        ),
        (
            "blacks",
            DevelopTone {
                blacks: value,
                ..none.clone()
            },
        ),
    ]
}

fn exposed(exposure: i32) -> ToneRecipe {
    ToneRecipe {
        exposure,
        ..ToneRecipe::default()
    }
}

/// The largest difference between the two tables, over all channels and inputs.
fn largest_step(one: &ToneLut, other: &ToneLut) -> u8 {
    [
        (&one.blue, &other.blue),
        (&one.green, &other.green),
        (&one.red, &other.red),
    ]
    .into_iter()
    .flat_map(|(a, b)| a.iter().zip(b.iter()).map(|(a, b)| a.abs_diff(*b)))
    .max()
    .unwrap_or(0)
}

#[test]
fn neutral_light_values_leave_the_tables_of_the_tone_as_they_are() {
    for exposure in [0, 75, -150] {
        let tone = ToneRecipe {
            exposure,
            contrast: 20,
            ..ToneRecipe::default()
        };
        assert_eq!(
            ToneLut::from_look(&tone, &DevelopTone::default()),
            ToneLut::from_recipe(&tone)
        );
    }
}

#[test]
fn vibrance_and_saturation_leave_the_tables_alone() {
    let colour = DevelopTone {
        vibrance: 80,
        saturation: -60,
        ..DevelopTone::default()
    };
    assert!(ToneLut::from_look(&ToneRecipe::default(), &colour).is_identity());
}

#[test]
fn one_light_slider_at_an_end_moves_its_anchor_as_planned() {
    let none = DevelopTone::default();
    let anchors = [
        (
            DevelopTone {
                shadows: 100,
                ..none.clone()
            },
            51,
            103,
        ),
        (
            DevelopTone {
                shadows: -100,
                ..none.clone()
            },
            51,
            20,
        ),
        (
            DevelopTone {
                highlights: -100,
                ..none.clone()
            },
            204,
            152,
        ),
        (
            DevelopTone {
                highlights: 100,
                ..none.clone()
            },
            204,
            235,
        ),
        (
            DevelopTone {
                blacks: 100,
                ..none.clone()
            },
            0,
            35,
        ),
        (
            DevelopTone {
                blacks: -100,
                ..none.clone()
            },
            51,
            25,
        ),
        (
            DevelopTone {
                whites: 100,
                ..none.clone()
            },
            204,
            230,
        ),
        (
            DevelopTone {
                whites: -100,
                ..none.clone()
            },
            255,
            220,
        ),
    ];
    for (develop, input, output) in anchors {
        let lut = ToneLut::from_look(&ToneRecipe::default(), &develop);
        assert_eq!(lut.green[input], output, "{develop:?} at {input}");
        assert_eq!((lut.blue, lut.red), (lut.green, lut.green), "{develop:?}");
    }
}

/// Each pair of neighbouring steps in one look, at an input where the other order gives another level.
#[test]
fn the_steps_apply_in_their_order() {
    let none = DevelopTone::default();
    let contrasted = ToneRecipe {
        contrast: 50,
        ..ToneRecipe::default()
    };
    let anchors = [
        (
            ToneRecipe::default(),
            DevelopTone {
                shadows: 100,
                highlights: -100,
                ..none.clone()
            },
            113,
            108,
        ),
        (
            ToneRecipe::default(),
            DevelopTone {
                highlights: 100,
                blacks: 100,
                ..none.clone()
            },
            89,
            119,
        ),
        (
            ToneRecipe::default(),
            DevelopTone {
                blacks: 100,
                whites: -100,
                ..none.clone()
            },
            7,
            39,
        ),
        (
            contrasted,
            DevelopTone {
                whites: -100,
                ..none.clone()
            },
            243,
            255,
        ),
        (
            contrasted,
            DevelopTone {
                curve: [100; 3],
                ..none.clone()
            },
            43,
            1,
        ),
    ];
    for (tone, develop, input, output) in anchors {
        let lut = ToneLut::from_look(&tone, &develop);
        assert_eq!(lut.green[input], output, "{tone:?} {develop:?} at {input}");
    }
}

#[test]
fn highlights_down_bring_back_what_the_exposure_pushed_over_white() {
    let recover = DevelopTone {
        highlights: -100,
        ..DevelopTone::default()
    };
    assert_eq!(ToneLut::from_recipe(&exposed(100)).green[191], 255);
    assert_eq!(ToneLut::from_look(&exposed(100), &recover).green[191], 175);
}

#[test]
fn shadows_up_hardly_touch_the_highlights() {
    let lifted = DevelopTone {
        shadows: 100,
        ..DevelopTone::default()
    };
    let lut = ToneLut::from_look(&ToneRecipe::default(), &lifted);
    assert!(lut.green[204].abs_diff(204) <= 4, "{}", lut.green[204]);
}

#[test]
fn the_smallest_light_value_makes_no_jump() {
    for exposure in [-200, 0, 100, 200] {
        let tone = exposed(exposure);
        let without = ToneLut::from_recipe(&tone);
        for value in [-1, 1] {
            for (name, develop) in light_values(value) {
                let step = largest_step(&ToneLut::from_look(&tone, &develop), &without);
                assert!(step <= 1, "{name} {value} at exposure {exposure}: {step}");
            }
        }
    }
}

#[test]
fn light_values_outside_their_range_are_clamped() {
    for (value, limit) in [(i32::MIN, -SLIDER_LIMIT), (i32::MAX, SLIDER_LIMIT)] {
        for ((name, wild), (_, limited)) in light_values(value).into_iter().zip(light_values(limit)) {
            let tone = ToneRecipe::default();
            assert_eq!(
                ToneLut::from_look(&tone, &wild),
                ToneLut::from_look(&tone, &limited),
                "{name} {value}"
            );
        }
    }
}

#[test]
fn every_table_of_extreme_values_is_non_decreasing() {
    const ENDS: [i32; 3] = [-100, 0, 100];
    let curves = [[0; 3], [100; 3], [-100; 3], [100, -100, 100]];
    for exposure in [-200, 0, 200] {
        for contrast in ENDS {
            // White balance moves red and blue apart from the exposure, so the three channels differ.
            let tone = ToneRecipe {
                exposure,
                temperature: 100,
                tint: 100,
                contrast,
            };
            for highlights in ENDS {
                for shadows in ENDS {
                    for whites in ENDS {
                        for blacks in ENDS {
                            for curve in curves {
                                let develop = DevelopTone {
                                    highlights,
                                    shadows,
                                    whites,
                                    blacks,
                                    curve,
                                    ..DevelopTone::default()
                                };
                                let lut = ToneLut::from_look(&tone, &develop);
                                for table in [&lut.blue, &lut.green, &lut.red] {
                                    assert!(table.windows(2).all(|pair| pair[0] <= pair[1]), "{tone:?} {develop:?}");
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
