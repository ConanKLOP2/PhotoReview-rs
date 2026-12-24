//! The panel framework of the workspace (`docs/WORKSPACE-PLAN.md`, W6). Rust-only, no C# counterpart. Fake edit source,
//! temporary photos.

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::coordinators::presenter::photo_info::PhotoInfo;
use pr_app::input::primitives::{RectD, SizeD};
use pr_app::input::review_command::ReviewCommand;
use pr_app::localization::workspace_texts::{self, WorkspaceText};
use pr_app::viewmodels::main::WorkspaceStore;
use pr_app::workspace::builder::{Built, GROUP_FILM, GROUP_RIGHT, HEADER_INDEX, PanelBuilder, PanelUi};
use pr_app::workspace::frame::{FrameInfo, SWITCH_WIDTH};
use pr_app::workspace::layout::{Chrome, WorkspaceModule, WorkspaceView, compute};
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot, Slot, details};
use pr_app::workspace::scene::{ItemKind, Scene, SceneItem, WidgetId};
use pr_app::workspace::snapshot::{Composed, PanelCache, add_film, compose, develop_values_visible};
use pr_app::workspace::toolbar::arrange;
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::settings::workspace_settings::{LayoutChoice, PanelFlags, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::exif_summary::{ExifRational, ExifSummary};
use pr_imaging::pixels::PixelBufferError;
use support::main_env::MainEnv;
use support::presenter_fakes::FormatFixture;

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> std::io::Result<()> {
        Ok(())
    }
}

struct FakeEdits;

impl EditSource for FakeEdits {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: EditRecipe::default(),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Ok(())
    }
}

/// Two photos, the first with a long name, opened in the workspace with edits connected.
fn env() -> MainEnv {
    let mut env = MainEnv::new();
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook| {
        Ok::<_, PixelBufferError>(Some(PlatformImage::Opaque(Arc::new(look.tone))))
    });
    env.vm.set_develop(Arc::new(FakeEdits), renderer);
    env.vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
    env.vm.set_workspace_store(
        Arc::new(NoStore),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    let long = format!("a{}.jpg", "very-long-name-".repeat(8));
    let (folder, _) = env.images("album", &[long.as_str(), "b.jpg"]);
    env.open(&folder);
    settle(&mut env);
    env
}

fn settle(env: &mut MainEnv) {
    env.settle();
    env.settle_until("the edit renders", |env| {
        !env.vm.presenter().is_developing() && env.vm.is_idle()
    });
}

fn size(width: f64, height: f64) -> SizeD {
    SizeD { width, height }
}

fn refreshed(env: &MainEnv, client: SizeD, dpi: f64) -> (FrameInfo, PanelCache) {
    let info = env.vm.workspace_frame_info();
    let layout = compute(client, dpi, &info.chrome);
    let mut cache = PanelCache::default();
    cache.refresh(
        &env.vm,
        &ShellSnapshot::default(),
        &panels::visible(&info.chrome, &layout),
    );
    (info, cache)
}

/// The items of the panels; the toolbar segments lie outside the columns and are not clipped.
fn panel_items(composed: &Composed) -> Vec<(SceneItem, Option<RectD>)> {
    composed
        .scene
        .items()
        .filter(|(item, _)| PanelKind::from_owner(item.id.owner).is_some_and(|kind| kind.slot() != Slot::Toolbar))
        .map(|(item, clip)| (item.clone(), clip))
        .collect()
}

fn overlap(a: RectD, b: RectD) -> bool {
    a.x < b.right() - 1e-9 && b.x < a.right() - 1e-9 && a.y < b.bottom() - 1e-9 && b.y < a.bottom() - 1e-9
}

#[test]
fn every_item_lies_inside_its_column_and_none_overlap() {
    let mut env = env();
    for module in [WorkspaceModule::Library, WorkspaceModule::Develop] {
        env.vm.show_module(module);
        settle(&mut env);
        for (width, height) in [(320.0, 240.0), (960.0, 500.0), (1024.0, 720.0), (2560.0, 1400.0)] {
            for dpi in [1.0, 1.5, 2.0] {
                for language in ["en", "vi"] {
                    let client = size(width, height);
                    let (mut info, cache) = refreshed(&env, client, dpi);
                    info.language = language.to_owned();
                    let composed = compose(&info, &cache, &mut PanelUi::default(), client, dpi, None);
                    let layout = compute(client, dpi, &info.chrome);
                    let items = panel_items(&composed);
                    assert_eq!(items.is_empty(), layout.left.is_none() && layout.right.is_none());
                    for (at, (item, clip)) in items.iter().enumerate() {
                        let inside = [layout.left, layout.right]
                            .into_iter()
                            .flatten()
                            .any(|column| item.rect.x >= column.x - 1e-9 && item.rect.right() <= column.right() + 1e-9);
                        assert!(inside, "{width}x{height} {module:?}: {item:?}");
                        let clip = clip.expect("panel items are clipped");
                        let top = item.rect.y.max(clip.y);
                        let shown = RectD {
                            y: top,
                            height: (item.rect.bottom().min(clip.bottom()) - top).max(0.0),
                            ..item.rect
                        };
                        assert!(shown.height == 0.0 || !overlap(shown, layout.image_area), "{item:?}");
                        for (other, _) in &items[at + 1..] {
                            assert!(!overlap(item.rect, other.rect), "{item:?} and {other:?}");
                        }
                    }
                }
            }
        }
    }
}

fn built(env: &MainEnv, kind: PanelKind, collapsed: bool) -> Built {
    let snapshot = panels::read(kind, &env.vm, &ShellSnapshot::default());
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: 250.0,
        height: 600.0,
    };
    let mut builder = PanelBuilder::new(kind.owner(), area, "en");
    panels::build(&snapshot, &mut builder);
    builder.finish(collapsed)
}

#[test]
fn a_stub_panel_has_no_items_and_no_header() {
    let env = env();
    for &kind in panels::ALL {
        if matches!(
            kind,
            PanelKind::Details | PanelKind::Develop | PanelKind::Navigator | PanelKind::ToolZoom
        ) {
            continue;
        }
        let built = built(&env, kind, false);
        assert!(built.items.is_empty(), "{kind:?}");
        assert_eq!(built.height, 0.0, "{kind:?}");
    }
}

#[test]
fn a_collapsed_section_keeps_only_its_header() {
    let env = env();
    let open = built(&env, PanelKind::Details, false);
    let closed = built(&env, PanelKind::Details, true);

    assert!(open.items.len() > 1);
    assert_eq!(closed.items.len(), 1);
    assert_eq!(closed.items[0].id.index, HEADER_INDEX);
    assert!(matches!(closed.items[0].kind, ItemKind::Header { open: false, .. }));
    assert!(closed.height < open.height);
    assert!(closed.tips.is_empty());
}

#[test]
fn a_scroll_offset_stays_inside_the_content() {
    let mut ui = PanelUi::default();
    ui.set_extent(GROUP_RIGHT, 500.0, 200.0);

    assert!(!ui.scroll_by(GROUP_RIGHT, -10.0));
    assert!(ui.scroll_by(GROUP_RIGHT, 1000.0));
    assert_eq!(ui.scroll(GROUP_RIGHT), 300.0);
    assert_eq!(ui.set_extent(GROUP_RIGHT, 250.0, 200.0), 50.0);
    assert_eq!(ui.set_extent(GROUP_RIGHT, 100.0, 200.0), 0.0);
    assert_eq!(ui.set_extent(GROUP_RIGHT, f64::NAN, 200.0), 0.0);
}

#[test]
fn a_scroll_offset_survives_content_that_is_empty_for_a_moment() {
    let mut ui = PanelUi::default();
    ui.set_extent(GROUP_RIGHT, 266.0, 224.0);
    assert!(ui.scroll_by(GROUP_RIGHT, 40.0));

    assert_eq!(ui.set_extent(GROUP_RIGHT, 0.0, 224.0), 0.0);
    assert!(!ui.scroll_by(GROUP_RIGHT, 48.0), "nothing to scroll");

    assert_eq!(ui.set_extent(GROUP_RIGHT, 266.0, 224.0), 40.0);
}

#[test]
fn the_overlay_keeps_the_values_while_any_develop_row_is_out_of_sight() {
    let mut env = env();
    env.vm.show_module(WorkspaceModule::Develop);
    settle(&mut env);
    let visible = |client: SizeD, ui: &mut PanelUi| {
        let (info, cache) = refreshed(&env, client, 1.0);
        develop_values_visible(&info, &compose(&info, &cache, ui, client, 1.0, None).scene)
    };

    assert!(visible(size(1024.0, 720.0), &mut PanelUi::default()));

    let mut collapsed = PanelUi::default();
    collapsed.toggle(PanelKind::Develop);
    assert!(!visible(size(1024.0, 720.0), &mut collapsed));

    // A low window: the last row is cut off, and after scrolling down the first one is.
    let low = size(800.0, 240.0);
    let mut ui = PanelUi::default();
    assert!(!visible(low, &mut ui));
    assert!(ui.scroll_by(GROUP_RIGHT, 1000.0));
    assert!(!visible(low, &mut ui));

    // No right panel at all.
    assert!(!visible(size(600.0, 720.0), &mut PanelUi::default()));

    // The overlay would cover the crop frame.
    let (mut info, cache) = refreshed(&env, low, 1.0);
    info.cropping = true;
    let composed = compose(&info, &cache, &mut PanelUi::default(), low, 1.0, None);
    assert!(develop_values_visible(&info, &composed.scene));
}

#[test]
fn filmstrip_header_items_are_not_clipped_to_the_cells() {
    let item = |index, x, y| SceneItem {
        id: WidgetId {
            owner: PanelKind::Filmstrip.owner(),
            index,
        },
        rect: RectD {
            x,
            y,
            width: 16.0,
            height: 16.0,
        },
        kind: ItemKind::Star { filled: false },
        enabled: true,
    };
    let cells = RectD {
        x: 0.0,
        y: 620.0,
        width: 100.0,
        height: 92.0,
    };
    let built = Built {
        items: vec![item(0, 40.0, 602.0), item(1, 40.0, 620.0)],
        extent: Some(300.0),
        ..Built::default()
    };
    let mut ui = PanelUi::default();
    let mut scene = Scene::default();
    add_film(&mut scene, &mut ui, built, cells);

    let clips: Vec<Option<RectD>> = scene.items().map(|(_, clip)| clip).collect();
    assert_eq!(clips, [None, Some(cells)]);
    assert!(ui.scroll_by(GROUP_FILM, 50.0));
}

#[test]
fn a_column_higher_than_the_panel_scrolls() {
    let mut env = env();
    env.vm.show_module(WorkspaceModule::Develop);
    settle(&mut env);
    let client = size(1024.0, 240.0);
    let (info, cache) = refreshed(&env, client, 1.0);
    let mut ui = PanelUi::default();
    // The left column comes first in the scene and does not move with the right one.
    let header = |composed: &Composed| {
        panel_items(composed)
            .iter()
            .find(|(item, _)| PanelKind::from_owner(item.id.owner).is_some_and(|kind| kind.slot() == Slot::Right))
            .expect("the right column has items")
            .0
            .rect
            .y
    };
    let before = header(&compose(&info, &cache, &mut ui, client, 1.0, None));

    assert!(ui.scroll_by(GROUP_RIGHT, 20.0));

    assert_eq!(
        header(&compose(&info, &cache, &mut ui, client, 1.0, None)),
        before - 20.0
    );
}

fn chrome(layout: LayoutChoice, module: WorkspaceModule) -> Chrome {
    Chrome {
        settings: WorkspaceSettings {
            layout,
            ..WorkspaceSettings::default()
        },
        module,
        view: WorkspaceView::Loupe,
        fullscreen: false,
        wanted_side: None,
    }
}

fn shown(chrome: &Chrome, width: f64) -> Vec<PanelKind> {
    panels::visible(chrome, &compute(size(width, 720.0), 1.0, chrome))
}

#[test]
fn visible_panels_follow_module_layout_and_flags() {
    use PanelKind as P;
    let library = chrome(LayoutChoice::Workspace, WorkspaceModule::Library);
    assert_eq!(
        shown(&library, 1024.0),
        [
            P::Navigator,
            P::Folders,
            P::Collections,
            P::Filters,
            P::Export,
            P::Histogram,
            P::Rating,
            P::Details,
            P::Filmstrip,
            P::ToolRating,
            P::ToolSort,
            P::ToolZoom
        ]
    );
    let develop = chrome(LayoutChoice::Workspace, WorkspaceModule::Develop);
    let in_develop = shown(&develop, 1024.0);
    assert!(in_develop.contains(&P::Presets) && in_develop.contains(&P::Develop));
    assert!(!in_develop.contains(&P::Folders) && !in_develop.contains(&P::Details));

    // Only one panel fits: Library keeps the left one; under 634 neither.
    assert!(!shown(&library, 700.0).contains(&P::Details));
    assert!(shown(&library, 700.0).contains(&P::Collections));
    assert!(!shown(&library, 633.0).contains(&P::Collections));

    let mut closed = library;
    closed.settings.panels = PanelFlags {
        right: false,
        film: false,
        ..closed.settings.panels
    };
    let without = shown(&closed, 1024.0);
    assert!(!without.contains(&P::Details) && !without.contains(&P::Filmstrip));

    let mut fullscreen = library;
    fullscreen.fullscreen = true;
    assert!(shown(&fullscreen, 1024.0).is_empty());
    assert!(shown(&chrome(LayoutChoice::Classic, WorkspaceModule::Library), 1024.0).is_empty());
}

#[test]
fn details_show_every_value_the_photo_has() {
    let ratio = |numerator, denominator| Some(ExifRational { numerator, denominator });
    let mut info = PhotoInfo {
        file_name: "IMG_1.jpg".to_owned(),
        width: 6000,
        height: 4000,
        exif: Some(ExifSummary {
            date_taken: DateTimeUtc::from_ticks(638_500_000_000_000_000),
            camera_make: Some("Canon".to_owned()),
            camera_model: Some("Canon EOS R5".to_owned()),
            lens_model: Some("RF24-70mm F2.8".to_owned()),
            iso: Some(400),
            focal_length: ratio(50, 1),
            f_number: ratio(28, 10),
            exposure_time: ratio(1, 250),
        }),
        raw_preview_width: 0,
        raw_preview_height: 0,
    };
    let format = FormatFixture::new();

    let rows = details::rows_of(&info, &format.ctx());
    assert_eq!(rows.len(), 9, "{rows:?}");
    assert_eq!(rows[0], "IMG_1.jpg");

    info.exif = None;
    assert_eq!(details::rows_of(&info, &format.ctx()).len(), 2);
}

#[test]
fn details_follow_the_photo_on_screen_and_are_empty_in_a_multi_view() {
    let mut env = env();
    let rows = |env: &MainEnv| details::read(&env.vm, &ShellSnapshot::default()).rows;
    assert!(rows(&env)[0].starts_with('a'));

    env.vm.show_view(WorkspaceView::Compare);
    settle(&mut env);
    assert!(rows(&env).is_empty());

    env.vm.show_view(WorkspaceView::Loupe);
    env.vm.next();
    settle(&mut env);
    assert_eq!(rows(&env)[0], "b.jpg");
}

#[test]
fn develop_rows_appear_with_an_open_recipe_and_mark_the_chosen_value() {
    let mut env = env();
    assert!(built(&env, PanelKind::Develop, false).items.is_empty());

    env.vm.apply_workspace_command(ReviewCommand::SHOW_DEVELOP);
    settle(&mut env);

    let PanelSnapshot::Develop(snapshot) = panels::read(PanelKind::Develop, &env.vm, &ShellSnapshot::default()) else {
        panic!("develop snapshot");
    };
    assert!(snapshot.shows_values());
    assert_eq!(snapshot.rows.len(), 8);
    assert_eq!(snapshot.rows.iter().filter(|row| row.starts_with("▸ ")).count(), 1);
    assert!(snapshot.rows[0].starts_with("▸ "));
}

const KEYED: [PanelKind; 4] = [
    PanelKind::Presets,
    PanelKind::Folders,
    PanelKind::Collections,
    PanelKind::Filters,
];

#[test]
fn next_reads_no_folder_wide_panel_again() {
    let mut env = env();
    let mut cache = PanelCache::default();
    let shell = ShellSnapshot::default();
    assert!(cache.refresh(&env.vm, &shell, panels::ALL));
    assert!(!cache.refresh(&env.vm, &shell, panels::ALL), "nothing changed");

    env.vm.next();
    settle(&mut env);
    assert!(cache.refresh(&env.vm, &shell, panels::ALL));

    for kind in KEYED {
        assert_eq!(cache.reads(kind), 1, "{kind:?}");
    }
    assert_eq!(cache.reads(PanelKind::Details), 3);
}

#[test]
fn a_closed_panel_is_not_read_and_new_panel_data_reads_again() {
    let mut env = env();
    let shell = ShellSnapshot::default();
    let mut cache = PanelCache::default();
    cache.refresh(&env.vm, &shell, &[PanelKind::Folders]);
    assert_eq!(cache.reads(PanelKind::Details), 0);
    assert!(cache.get(PanelKind::Details).is_none());

    assert!(env.vm.note_panel_data(PanelKind::Histogram).workspace);
    cache.refresh(&env.vm, &shell, &[PanelKind::Folders]);
    assert_eq!(cache.reads(PanelKind::Folders), 1, "another panel's worker");

    assert!(env.vm.note_panel_data(PanelKind::Folders).workspace);
    cache.refresh(&env.vm, &shell, &[PanelKind::Folders]);
    assert_eq!(cache.reads(PanelKind::Folders), 2);

    assert!(cache.refresh(&env.vm, &shell, &[]), "the panel was closed");
    assert!(cache.get(PanelKind::Folders).is_none());
}

#[test]
fn classic_has_no_panel_and_starts_no_job() {
    let mut env = env();
    env.vm.switch_layout();
    settle(&mut env);
    let info = env.vm.workspace_frame_info();
    let visible = panels::visible(&info.chrome, &compute(size(1024.0, 720.0), 1.0, &info.chrome));
    assert!(visible.is_empty());
    let jobs = env.runner.pending();

    assert!(env.vm.want_panels(&visible).is_empty());

    assert_eq!(env.runner.pending(), jobs);
}

#[test]
fn every_workspace_text_exists_in_both_languages() {
    for &text in WorkspaceText::ALL {
        for language in ["en", "vi"] {
            assert!(!workspace_texts::text_for(language, text).is_empty(), "{text:?}");
        }
    }
}

#[test]
fn the_toolbar_gives_the_views_what_the_segments_leave() {
    let bar = RectD {
        x: 100.0,
        y: 600.0,
        width: 500.0,
        height: 36.0,
    };
    let empty = arrange(bar, 0.0, 0.0, 0.0);
    assert_eq!(empty.views, bar);
    assert_eq!((empty.rating, empty.sort, empty.zoom), (None, None, None));

    let full = arrange(bar, 100.0, 80.0, 90.0);
    let parts = [Some(full.views), full.rating, full.sort, full.zoom];
    let parts: Vec<RectD> = parts.into_iter().flatten().collect();
    assert_eq!(parts.len(), 4);
    for (at, part) in parts.iter().enumerate() {
        assert!(part.x >= bar.x && part.right() <= bar.right());
        assert!(parts[at + 1..].iter().all(|other| !overlap(*part, *other)));
    }
    assert!(full.views.width >= 4.0 * SWITCH_WIDTH);

    // Sort goes first, then rating, then zoom.
    let narrow = |width| arrange(RectD { width, ..bar }, 100.0, 80.0, 90.0);
    assert!(narrow(400.0).sort.is_none() && narrow(400.0).rating.is_some());
    assert!(narrow(300.0).rating.is_none() && narrow(300.0).zoom.is_some());
    assert!(narrow(200.0).zoom.is_none());
}
