//! The "AI analysis (Claude API)" panel (view model level, no window). Rust-only, no C# counterpart. Most tests give the
//! panel a view made by hand; the wiring tests use the fake transport and files of `viewmodels_main_analysis`.
//!
//! Not looked at: the window itself.

use std::sync::atomic::Ordering;

use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::localization::analysis_texts::{self, PanelText};
use pr_app::viewmodels::main::{
    AnalysisDescriptionView, AnalysisKeywordView, AnalysisPhotoView, AnalysisRow, AnalysisView, AnalysisViewState,
};
use pr_app::workspace::builder::{CHAR_WIDTH, HEADER_INDEX, PanelBuilder, PanelUi};
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::{Chrome, WorkspaceModule, WorkspaceView, compute};
use pr_app::workspace::panels::analysis::{Action, Snapshot};
use pr_app::workspace::panels::{self, PanelAction, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, SceneItem, WidgetId};
use pr_core::analysis::models::AnalysisModel;
use pr_core::analysis::secret::SecretProblem;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings, parse_text};

use crate::support;
use crate::viewmodels_main_analysis::Rig;
use support::main_env::MainEnv;

const WIDTH: f64 = 240.0;

fn view(state: AnalysisViewState) -> AnalysisView {
    AnalysisView {
        state,
        settings: None,
        damaged: None,
        photo: None,
        comparison: Vec::new(),
        summary: String::new(),
        note: None,
        analysed: 0,
        stored: false,
        results_problem: None,
        key_rejected: false,
    }
}

fn ready(count: usize) -> AnalysisViewState {
    AnalysisViewState::Ready {
        count,
        model: AnalysisModel::Opus56,
        price: "Estimated cost: about $0.06".to_owned(),
        limit: "$1.00".to_owned(),
        month_limit: "$20.00".to_owned(),
        month: Vec::new(),
    }
}

fn running() -> AnalysisViewState {
    AnalysisViewState::Running {
        done: 1,
        total: 4,
        stage: "Preparing 2 of 4".to_owned(),
        spent: "$0.03".to_owned(),
    }
}

fn keyword(word: &str, ticked: bool, present: bool) -> AnalysisKeywordView {
    AnalysisKeywordView {
        word: word.to_owned(),
        ticked,
        present,
    }
}

fn description(keywords: Vec<AnalysisKeywordView>) -> AnalysisDescriptionView {
    AnalysisDescriptionView {
        title: "Boats".to_owned(),
        caption: "Two boats.".to_owned(),
        keywords,
        technical: "Fine.".to_owned(),
        aesthetic: "Calm.".to_owned(),
        rating: 4,
        new_text: true,
        model: "Claude Opus 5.6".to_owned(),
        date: "2026-12-27".to_owned(),
        applied_keywords: false,
        applied_rating: false,
    }
}

fn described(keywords: Vec<AnalysisKeywordView>) -> AnalysisView {
    AnalysisView {
        photo: Some(AnalysisPhotoView {
            path: r"D:\Photos\a.jpg".to_owned(),
            result: Some(description(keywords)),
            failure: None,
        }),
        ..view(ready(1))
    }
}

/// A ranking of `paths`, sent in the reverse order.
fn compared(paths: &[&str]) -> AnalysisView {
    AnalysisView {
        comparison: paths
            .iter()
            .enumerate()
            .map(|(place, path)| AnalysisRow {
                path: (*path).to_owned(),
                reason: "Better framing.".to_owned(),
                sent: paths.len() - place,
                listed: true,
            })
            .collect(),
        summary: "The first one.".to_owned(),
        ..view(ready(2))
    }
}

fn snapshot(view: AnalysisView) -> Snapshot {
    Snapshot {
        view: Some(view),
        ratings: true,
    }
}

fn built(snapshot: &Snapshot, language: &str, collapsed: bool) -> (Vec<SceneItem>, Vec<(WidgetId, String)>) {
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: WIDTH,
        height: 600.0,
    };
    let mut builder = PanelBuilder::new(PanelKind::Analysis.owner(), area, language);
    panels::build(&PanelSnapshot::Analysis(snapshot.clone()), &mut builder);
    let built = builder.finish(collapsed);
    (built.items, built.tips)
}

fn items(snapshot: &Snapshot) -> Vec<SceneItem> {
    built(snapshot, "en", false).0
}

fn said(item: &SceneItem) -> Option<&str> {
    match &item.kind {
        ItemKind::Label { text }
        | ItemKind::Button { text, .. }
        | ItemKind::Check { text, .. }
        | ItemKind::Primary { text }
        | ItemKind::Row { text } => Some(text),
        _ => None,
    }
}

fn find(snapshot: &Snapshot, text: &str) -> SceneItem {
    let items = items(snapshot);
    items
        .iter()
        .find(|item| said(item) == Some(text))
        .unwrap_or_else(|| panic!("no {text} in {items:?}"))
        .clone()
}

/// The texts of the buttons and check rows, from the top.
fn controls(snapshot: &Snapshot) -> Vec<String> {
    items(snapshot)
        .iter()
        .filter(|item| {
            matches!(
                item.kind,
                ItemKind::Button { .. } | ItemKind::Check { .. } | ItemKind::Primary { .. } | ItemKind::Row { .. }
            )
        })
        .filter_map(said)
        .map(str::to_owned)
        .collect()
}

/// All texts of the labels, the lines of a wrapped text joined.
fn labels(snapshot: &Snapshot) -> String {
    let items = items(snapshot);
    let lines: Vec<&str> = items
        .iter()
        .filter(|item| matches!(item.kind, ItemKind::Label { .. }))
        .filter_map(said)
        .collect();
    lines.join(" ")
}

fn click(snapshot: &Snapshot, index: u32) -> Option<Action> {
    let outcome = Outcome::Click {
        id: WidgetId {
            owner: PanelKind::Analysis.owner(),
            index,
        },
        at: PointD::default(),
        ctrl: false,
        shift: false,
    };
    match panels::action(&outcome, None, &PanelSnapshot::Analysis(snapshot.clone())) {
        Some(PanelAction::Analysis(action)) => Some(action),
        None => None,
        Some(other) => panic!("{other:?}"),
    }
}

fn clicked(snapshot: &Snapshot, text: &str) -> Option<Action> {
    click(snapshot, find(snapshot, text).id.index)
}

#[test]
fn each_state_gives_its_rows() {
    let off = snapshot(view(AnalysisViewState::Off));
    assert_eq!(controls(&off), ["Turn on"]);
    assert_eq!(
        labels(&off),
        "Off. When it is on, photos are sent only after you agree, each time."
    );
    assert!(find(&off, "Turn on").enabled);

    let damaged = snapshot(AnalysisView {
        damaged: Some(analysis_texts::settings_damaged("en")),
        ..view(AnalysisViewState::Off)
    });
    assert!(!find(&damaged, "Turn on").enabled);
    assert!(labels(&damaged).contains(&analysis_texts::settings_damaged("en")));

    let no_key = snapshot(view(AnalysisViewState::NoKey {
        help: analysis_texts::key_help("en"),
        command: analysis_texts::KEY_COMMAND,
    }));
    assert_eq!(controls(&no_key), ["Copy command", "Check again", "Turn off"]);
    assert_eq!(labels(&no_key), analysis_texts::key_help("en"));

    let unusable = analysis_texts::secret_problem("en", SecretProblem::NotUsable);
    let problem = snapshot(view(AnalysisViewState::KeyProblem(unusable.clone())));
    assert_eq!(controls(&problem), ["Copy command", "Check again", "Turn off"]);
    assert_eq!(labels(&problem), unusable);

    let one = snapshot(view(ready(1)));
    assert_eq!(
        controls(&one),
        [
            "Claude Opus 5.6 ($4 in, $20 out)",
            "Limit per run: $1.00",
            "Limit per month: $20.00",
            "Describe this photo",
            "Compare 1 photo",
            "Turn off",
        ]
    );
    assert!(controls(&snapshot(view(ready(3)))).contains(&"Describe 3 photos".to_owned()));

    let run = snapshot(view(running()));
    assert_eq!(controls(&run), ["Stop"]);
    assert_eq!(labels(&run), "Preparing 2 of 4 Spent so far: $0.03");
    assert!(
        items(&run)
            .iter()
            .any(|item| matches!(item.kind, ItemKind::Progress { fraction: Some(share) } if share == 0.25))
    );

    let loading = snapshot(view(AnalysisViewState::Loading));
    assert!(controls(&loading).is_empty());
    assert_eq!(labels(&loading), "Reading...");

    assert!(items(&Snapshot::default()).is_empty());
}

#[test]
fn the_ready_buttons_are_enabled_only_for_a_count_that_fits() {
    for (count, describe, compare) in [(0, false, false), (1, true, false), (2, true, true), (8, true, true)] {
        let shown = snapshot(view(ready(count)));
        let text = analysis_texts::describe_button("en", count);
        assert_eq!(find(&shown, &text).enabled, describe, "{count}");
        let text = analysis_texts::compare_button("en", count);
        assert_eq!(find(&shown, &text).enabled, compare, "{count}");
        assert_eq!(clicked(&shown, &text), compare.then_some(Action::Compare), "{count}");
    }
    let nine = snapshot(view(ready(9)));
    assert!(!find(&nine, "Compare 9 photos").enabled);
    assert_eq!(clicked(&nine, "Compare 9 photos"), None);
}

#[test]
fn clicks_map_to_their_commands() {
    let off = snapshot(view(AnalysisViewState::Off));
    assert_eq!(clicked(&off, "Turn on"), Some(Action::TurnOn));
    let problem = snapshot(view(AnalysisViewState::KeyProblem("x".to_owned())));
    assert_eq!(clicked(&problem, "Copy command"), Some(Action::CopyCommand));
    assert_eq!(clicked(&problem, "Check again"), Some(Action::CheckAgain));

    let ready = snapshot(view(ready(2)));
    assert_eq!(
        clicked(&ready, "Claude Opus 5.6 ($4 in, $20 out)"),
        Some(Action::Model(AnalysisModel::Sonnet56))
    );
    assert_eq!(clicked(&ready, "Limit per run: $1.00"), Some(Action::Limit));
    assert_eq!(clicked(&ready, "Limit per month: $20.00"), Some(Action::MonthLimit));
    assert_eq!(clicked(&ready, "Describe 2 photos"), Some(Action::Describe));
    assert_eq!(clicked(&ready, "Compare 2 photos"), Some(Action::Compare));
    assert_eq!(clicked(&ready, "Turn off"), Some(Action::TurnOff));
    assert_eq!(clicked(&snapshot(view(running())), "Stop"), Some(Action::Stop));

    let last = snapshot(view(AnalysisViewState::Ready {
        count: 1,
        model: AnalysisModel::Haiku55,
        price: String::new(),
        limit: "$1.00".to_owned(),
        month_limit: "$20.00".to_owned(),
        month: Vec::new(),
    }));
    assert_eq!(
        clicked(&last, "Claude Haiku 5.5 ($0.1 in, $0.5 out)"),
        Some(Action::Model(AnalysisModel::Opus56))
    );
}

#[test]
fn a_result_has_its_keywords_and_applies() {
    let shown = snapshot(described(vec![
        keyword("boat", true, false),
        keyword("sea", false, true),
    ]));
    let path = r"D:\Photos\a.jpg".to_owned();

    assert!(labels(&shown).starts_with("Estimated cost: about $0.06 Suggestions only."));
    for text in [
        "Boats",
        "Two boats.",
        "Technical:",
        "Impression:",
        "Claude Opus 5.6 \u{b7} 2026-12-27",
    ] {
        assert!(labels(&shown).contains(text), "{text}");
    }
    let sea = find(&shown, "sea");
    assert!(!sea.enabled);
    assert!(matches!(sea.kind, ItemKind::Check { checked: true, .. }));
    assert_eq!(click(&shown, sea.id.index), None);
    assert_eq!(
        clicked(&shown, "boat"),
        Some(Action::Toggle {
            photo: path.clone(),
            word: "boat".to_owned(),
        })
    );
    assert_eq!(clicked(&shown, "Add keywords"), Some(Action::AddKeywords(path.clone())));
    assert_eq!(clicked(&shown, "Set 4 stars"), Some(Action::SetStars(path.clone())));
    assert_eq!(clicked(&shown, "Delete this result"), Some(Action::Delete(path)));

    let unticked = snapshot(described(vec![keyword("boat", false, false)]));
    assert!(!find(&unticked, "Add keywords").enabled);

    // The word of the pressed row went away before the release.
    let gone = snapshot(described(vec![keyword("harbour", true, false)]));
    assert_eq!(click(&gone, find(&shown, "boat").id.index), None);
}

#[test]
fn the_title_and_caption_button_is_shown_grey_or_hidden() {
    let path = r"D:\Photos\a.jpg".to_owned();
    let shown = snapshot(described(Vec::new()));
    assert!(find(&shown, "Set title and caption").enabled);
    assert_eq!(clicked(&shown, "Set title and caption"), Some(Action::SetText(path)));

    let edited = |edit: fn(&mut AnalysisDescriptionView)| {
        let mut view = described(Vec::new());
        if let Some(result) = view.photo.as_mut().and_then(|photo| photo.result.as_mut()) {
            edit(result);
        }
        snapshot(view)
    };
    let held = edited(|result| result.new_text = false);
    assert!(!find(&held, "Set title and caption").enabled);
    let blank = edited(|result| {
        result.title.clear();
        result.caption.clear();
    });
    assert!(!controls(&blank).contains(&"Set title and caption".to_owned()));
    let vietnamese = built(&shown, "vi", false).0;
    assert!(
        vietnamese
            .iter()
            .any(|item| said(item) == Some("Đặt tiêu đề và chú thích"))
    );
}

#[test]
fn without_ratings_nothing_is_applied_and_the_panel_says_why() {
    let shown = Snapshot {
        ratings: false,
        ..snapshot(AnalysisView {
            analysed: 2,
            ..described(vec![keyword("boat", true, false)])
        })
    };
    for text in [
        "Add keywords",
        "Set 4 stars",
        "Set title and caption",
        "Add keywords to all analysed\u{2026}",
        "Set suggested stars on all\u{2026}",
        "All titles and captions",
    ] {
        assert!(!find(&shown, text).enabled, "{text}");
    }
    assert!(labels(&shown).contains("Turn on ratings first (panel Rating)."));
}

#[test]
fn the_buttons_for_all_photos_come_after_a_run_over_several() {
    let all = |analysed, state| {
        snapshot(AnalysisView {
            analysed,
            ..view(state)
        })
    };
    let two = all(2, ready(1));
    assert_eq!(
        clicked(&two, "Add keywords to all analysed\u{2026}"),
        Some(Action::AllKeywords)
    );
    assert_eq!(
        clicked(&two, "Set suggested stars on all\u{2026}"),
        Some(Action::AllStars)
    );
    assert_eq!(clicked(&two, "All titles and captions"), Some(Action::AllText));
    for hidden in [all(1, ready(1)), all(0, ready(1)), all(2, running())] {
        assert!(!controls(&hidden).iter().any(|text| text.ends_with('\u{2026}')));
        assert!(!controls(&hidden).contains(&"All titles and captions".to_owned()));
    }
}

#[test]
fn a_comparison_lists_the_photos_and_a_click_shows_one() {
    let shown = snapshot(compared(&[r"D:\Photos\b.jpg", r"D:\Photos\a.jpg"]));
    assert!(controls(&shown).ends_with(&["1. [Photo 2] b.jpg".to_owned(), "2. [Photo 1] a.jpg".to_owned()]));
    assert!(labels(&shown).contains("Ranking (sharpness not checked)"));
    assert!(labels(&shown).contains("Better framing."));
    assert!(labels(&shown).ends_with("Numbers in the text are the ones in brackets. The first one."));
    let vietnamese = built(&shown, "vi", false).0;
    assert!(vietnamese.iter().any(|item| said(item) == Some("1. [Ảnh 2] b.jpg")));
    let first = find(&shown, "1. [Photo 2] b.jpg").id.index;
    assert_eq!(click(&shown, first), Some(Action::Show(r"D:\Photos\b.jpg".to_owned())));
    // Another ranking: the row of the press went away.
    let other = snapshot(compared(&[r"D:\Photos\c.jpg"]));
    assert_eq!(click(&other, first), None);
}

#[test]
fn a_ranked_photo_that_left_the_list_cannot_be_picked() {
    let mut gone = compared(&[r"D:\Photos\b.jpg", r"D:\Photos\a.jpg"]);
    if let Some(row) = gone.comparison.first_mut() {
        row.listed = false;
    }
    let shown = snapshot(gone);
    assert!(!find(&shown, "1. [Photo 2] b.jpg").enabled);
    assert!(find(&shown, "2. [Photo 1] a.jpg").enabled);
}

#[test]
fn a_long_answer_and_note_are_shown_to_their_end() {
    let caption = vec!["word"; 120].join(" ");
    let note = vec!["note"; 40].join(" ");
    let mut long = described(Vec::new());
    if let Some(result) = long.photo.as_mut().and_then(|photo| photo.result.as_mut()) {
        result.caption.clone_from(&caption);
        result.technical.clone_from(&caption);
    }
    long.note = Some(note.clone());
    let shown = snapshot(long);

    assert_eq!(labels(&shown).matches(&caption).count(), 2);
    assert!(labels(&shown).contains(&note));
    let items = items(&shown);
    let ids: std::collections::HashSet<u32> = items.iter().map(|item| item.id.index).collect();
    assert_eq!(ids.len(), items.len());
}

#[test]
fn what_keeps_results_or_the_key_away_is_shown() {
    let problem = "The stored results could not be read.";
    let shown = snapshot(AnalysisView {
        results_problem: Some(problem.to_owned()),
        key_rejected: true,
        ..view(ready(1))
    });
    assert!(labels(&shown).starts_with(problem));
    assert_eq!(clicked(&shown, "Copy command"), Some(Action::CopyCommand));
    assert!(!controls(&snapshot(view(ready(1)))).contains(&"Copy command".to_owned()));
}

#[test]
fn deleting_all_results_is_the_last_row_while_results_exist() {
    let stored = snapshot(AnalysisView {
        stored: true,
        note: Some("A note.".to_owned()),
        ..compared(&[r"D:\Photos\a.jpg"])
    });
    assert_eq!(items(&stored).last().and_then(said), Some("Delete all stored results"));
    assert_eq!(clicked(&stored, "Delete all stored results"), Some(Action::DeleteAll));
    let none = snapshot(view(ready(1)));
    assert!(!controls(&none).contains(&"Delete all stored results".to_owned()));
}

#[test]
fn every_row_fits_a_narrow_column_in_both_languages() {
    let caption = "word ".repeat(120);
    let long_word = "k".repeat(64);
    let long_path = format!(r"D:\Photos\{}.jpg", "n".repeat(196));
    for language in ["en", "vi"] {
        let mut result = described(vec![keyword(&long_word, true, false)]);
        if let Some(found) = result.photo.as_mut().and_then(|photo| photo.result.as_mut()) {
            found.caption = caption.clone();
        }
        result.analysed = 2;
        result.stored = true;
        result.comparison = compared(&[&long_path]).comparison;
        let mut states = vec![
            view(AnalysisViewState::Loading),
            view(AnalysisViewState::Off),
            view(AnalysisViewState::NoKey {
                help: analysis_texts::key_help(language),
                command: analysis_texts::KEY_COMMAND,
            }),
            view(running()),
            result,
        ];
        for model in AnalysisModel::ALL {
            states.push(view(AnalysisViewState::Ready {
                count: 50,
                model,
                price: analysis_texts::price_line(language, 60_000_000),
                limit: analysis_texts::money(language, 10_000_000_000),
                month_limit: analysis_texts::month_limit(language, None),
                month: vec![analysis_texts::month_note(language)],
            }));
        }
        for (state, ratings) in states
            .into_iter()
            .flat_map(|state| [(state.clone(), true), (state, false)])
        {
            let shown = Snapshot {
                view: Some(state),
                ratings,
            };
            let (items, tips) = built(&shown, language, false);
            for item in &items {
                assert!(item.rect.x >= 0.0 && item.rect.right() <= WIDTH, "{item:?}");
                if item.id.index == HEADER_INDEX {
                    continue;
                }
                let Some(text) = said(item) else {
                    continue;
                };
                let width = match item.kind {
                    ItemKind::Check { .. } => item.rect.width - 18.0,
                    _ => item.rect.width,
                };
                let fits = f64::from(u32::try_from(text.chars().count()).expect("short")) * CHAR_WIDTH <= width;
                // A wrapped text too long for its lines is cut, with the whole of it on hover.
                let cut = matches!(item.kind, ItemKind::Label { .. }) && tips.iter().any(|(id, _)| *id == item.id);
                assert!(fits || cut, "{language}: {text}");
            }
        }
    }
}

#[test]
fn the_texts_exist_in_both_languages() {
    for text in PanelText::ALL {
        for language in ["en", "vi"] {
            let found = analysis_texts::panel(language, text);
            assert!(!found.is_empty(), "{text:?}");
            assert!(!found.contains("Adobe") && !found.contains("Lightroom"), "{found}");
        }
        assert_ne!(
            analysis_texts::panel("en", text),
            analysis_texts::panel("vi", text),
            "{text:?}"
        );
    }
    assert_eq!(
        analysis_texts::model_button("vi", "Claude Opus 5.6", AnalysisModel::Opus56),
        "Claude Opus 5.6 (vào 4, ra 20 USD)"
    );
}

#[test]
fn an_old_workspace_file_still_loads() {
    let old = r#"{"version":1,"layout":"workspace","closed":["assistant"]}"#;
    let closed = parse_text(old).closed.expect("stored");
    assert!(closed.contains("assistant"));
    // Written before the section existed: it must not start open and read the key.
    assert!(closed.contains("analysis"));
}

fn analysis_snapshot(rig: &Rig) -> Snapshot {
    match panels::read(PanelKind::Analysis, &rig.env.vm, &ShellSnapshot::default()) {
        PanelSnapshot::Analysis(snapshot) => snapshot,
        other => panic!("{other:?}"),
    }
}

/// A click on the item that says `text`, run as the window runs it.
fn press(rig: &mut Rig, text: &str) {
    let action = clicked(&analysis_snapshot(rig), text).expect("the item does something");
    panels::apply(&mut rig.env.vm, &PanelAction::Analysis(action));
    rig.env.settle();
}

#[test]
fn a_closed_section_asks_for_nothing() {
    let mut rig = Rig::new(&["a.jpg"]);
    let mut ui = PanelUi::default();
    ui.set_closed(rig.env.vm.closed_sections());
    assert!(ui.is_collapsed(PanelKind::Analysis));
    let jobs = rig.env.runner.pending();

    assert!(
        rig.env
            .vm
            .want_panels(&ui.open_panels(&[PanelKind::Analysis]))
            .is_empty()
    );

    assert_eq!(rig.env.runner.pending(), jobs);
    assert_eq!(rig.view().state, AnalysisViewState::Loading);
    let (header, _) = built(&analysis_snapshot(&rig), "en", true);
    assert_eq!(header.len(), 1);
    assert_eq!(header[0].id.index, HEADER_INDEX);

    // Open, it reads.
    assert!(!rig.env.vm.want_panels(&[PanelKind::Analysis]).is_empty());
    rig.env.settle();
    assert!(matches!(rig.view().state, AnalysisViewState::Ready { count: 1, .. }));

    let env = MainEnv::new();
    let none = panels::read(PanelKind::Analysis, &env.vm, &ShellSnapshot::default());
    assert!(matches!(none, PanelSnapshot::Analysis(Snapshot { view: None, .. })));
}

#[test]
fn only_the_workspace_layout_has_the_panel() {
    let shown = |layout, module| {
        let chrome = Chrome {
            settings: WorkspaceSettings {
                layout,
                ..WorkspaceSettings::default()
            },
            module,
            view: WorkspaceView::Loupe,
            fullscreen: false,
            wanted_side: None,
        };
        let size = SizeD {
            width: 1024.0,
            height: 720.0,
        };
        panels::visible(&chrome, &compute(size, 1.0, &chrome))
    };
    for module in [WorkspaceModule::Library, WorkspaceModule::Develop] {
        assert!(shown(LayoutChoice::Workspace, module).contains(&PanelKind::Analysis));
        assert!(!shown(LayoutChoice::Classic, module).contains(&PanelKind::Analysis));
    }
}

#[test]
fn a_click_runs_the_command_of_the_view_model() {
    let mut rig = Rig::shown(&["a.cr3"]);

    press(&mut rig, "Describe this photo");
    assert_eq!(rig.calls(), 1);
    let result = rig.view().photo.and_then(|photo| photo.result).expect("a result");
    assert_eq!(result.model, "Claude Opus 5.6");
    assert_eq!(result.date.len(), 10);
    assert!(rig.view().stored);

    press(&mut rig, "Set 4 stars");
    assert_eq!(rig.sidecar_stars(0), Some(4));

    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);
    press(&mut rig, "Delete all stored results");
    assert!(rig.view().stored);

    rig.env.dialog.confirm_answer.store(true, Ordering::SeqCst);
    press(&mut rig, "Delete all stored results");
    assert!(!rig.view().stored);
    assert_eq!(rig.view().photo, None);
}
