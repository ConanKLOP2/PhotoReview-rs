//! Rust-only (no C# counterpart): the cache of the panel snapshots and the scene made from it (ADR-D-2026-12-24, plan
//! section 1.5, step W6). The view model is read in [`PanelCache::refresh`] only; [`compose`] works on the cache, so
//! painting and hit testing need no view model.

use std::collections::HashMap;

use pr_core::settings::workspace_settings::LayoutChoice;

use crate::input::primitives::{PointD, RectD, SizeD};
use crate::viewmodels::edit::EditParam;
use crate::viewmodels::main::{MainViewModel, Revisions};

use super::builder::{
    Built, GROUP_CROP, GROUP_FILM, GROUP_GRID, GROUP_LEFT, GROUP_RIGHT, HEADER_INDEX, PanelBuilder, PanelUi,
};
use super::frame::{FrameInfo, build_scene_in};
use super::layout::{FILMSTRIP_HEADER, WorkspaceLayout, WorkspaceView, compute};
use super::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot, Slot, edit_rows};
use super::scene::{GroupId, Scene, WidgetId};
use super::toolbar::{self, ToolbarRects};

/// The last snapshot of each visible panel.
#[derive(Debug, Default)]
pub struct PanelCache {
    slots: HashMap<PanelKind, (Option<Revisions>, PanelSnapshot)>,
    reads: HashMap<PanelKind, u64>,
    generation: u64,
}

impl PanelCache {
    /// Reads the `visible` panels that are due and forgets the others. True when a snapshot changed.
    pub fn refresh(&mut self, vm: &MainViewModel, shell: &ShellSnapshot, visible: &[PanelKind]) -> bool {
        let before = self.slots.len();
        self.slots.retain(|kind, _| visible.contains(kind));
        let mut changed = self.slots.len() != before;
        let revisions = vm.workspace_revisions();
        for &kind in visible {
            let key = panels::key(kind, &revisions);
            if key.is_some() && self.slots.get(&kind).is_some_and(|(old, _)| *old == key) {
                continue;
            }
            let snapshot = panels::read(kind, vm, shell);
            *self.reads.entry(kind).or_default() += 1;
            changed |= self.slots.get(&kind).is_none_or(|(_, old)| *old != snapshot);
            self.slots.insert(kind, (key, snapshot));
        }
        if changed {
            self.generation = self.generation.wrapping_add(1);
        }
        changed
    }

    /// Reads those of `kinds` that have a slot again, whatever their key; no slot is added or forgotten. True when a
    /// snapshot changed.
    pub fn refresh_only(&mut self, vm: &MainViewModel, shell: &ShellSnapshot, kinds: &[PanelKind]) -> bool {
        let mut changed = false;
        for &kind in kinds {
            let Some((_, old)) = self.slots.get_mut(&kind) else {
                continue;
            };
            let snapshot = panels::read(kind, vm, shell);
            *self.reads.entry(kind).or_default() += 1;
            if *old != snapshot {
                *old = snapshot;
                changed = true;
            }
        }
        if changed {
            self.generation = self.generation.wrapping_add(1);
        }
        changed
    }

    pub fn get(&self, kind: PanelKind) -> Option<&PanelSnapshot> {
        self.slots.get(&kind).map(|(_, snapshot)| snapshot)
    }

    /// How often the panel was read.
    pub fn reads(&self, kind: PanelKind) -> u64 {
        self.reads.get(&kind).copied().unwrap_or(0)
    }

    /// Changes whenever a snapshot does.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    fn filter_bar_open(&self) -> bool {
        matches!(self.get(PanelKind::FilterBar), Some(PanelSnapshot::FilterBar(s)) if s.bar.is_some())
    }

    /// The panel in the zoom place of the toolbar: the cell size in the grid.
    fn zoom_kind(&self) -> PanelKind {
        match self.get(PanelKind::ToolCell) {
            Some(PanelSnapshot::ToolCell(s)) if toolbar::cell_size::width(s) > 0.0 => PanelKind::ToolCell,
            _ => PanelKind::ToolZoom,
        }
    }

    fn toolbar(&self, bar: RectD) -> ToolbarRects {
        let width = |kind| match self.get(kind) {
            Some(PanelSnapshot::ToolRating(s)) => toolbar::rating::width(s),
            Some(PanelSnapshot::ToolSort(s)) => toolbar::sort::width(s),
            Some(PanelSnapshot::ToolZoom(s)) => toolbar::zoom::width(s),
            Some(PanelSnapshot::ToolCell(s)) => toolbar::cell_size::width(s),
            _ => 0.0,
        };
        toolbar::arrange(
            bar,
            width(PanelKind::ToolRating),
            width(PanelKind::ToolSort),
            width(self.zoom_kind()),
        )
    }
}

/// The scene of the frame and its panels.
#[derive(Debug, Default)]
pub struct Composed {
    pub scene: Scene,
    /// Hover texts of panel items.
    pub tips: Vec<(WidgetId, String)>,
}

struct Composer<'a> {
    cache: &'a PanelCache,
    language: &'a str,
    /// The chosen parameter of [`FrameInfo`], which may be newer than the snapshots.
    edit_param: Option<EditParam>,
    out: Composed,
}

impl Composer<'_> {
    fn build(&self, kind: PanelKind, area: RectD, ui: &PanelUi) -> Built {
        let Some(snapshot) = self.cache.get(kind) else {
            return Built::default();
        };
        let mut builder = PanelBuilder::new(kind.owner(), area, self.language);
        panels::build(snapshot, &mut builder);
        builder.finish(ui.is_collapsed(kind))
    }

    /// A snapshot from before the latest choice must not bring its row into view: after a pointer choice that would
    /// move the column under the pointer.
    fn may_reveal(&self, kind: PanelKind) -> bool {
        match self.cache.get(kind) {
            Some(PanelSnapshot::Develop(snapshot)) => snapshot.chosen == self.edit_param,
            Some(PanelSnapshot::ColourMix(snapshot)) => snapshot.chosen == self.edit_param,
            Some(PanelSnapshot::Sharpness(snapshot)) => snapshot.chosen == self.edit_param,
            Some(PanelSnapshot::Effects(snapshot)) => snapshot.chosen == self.edit_param,
            Some(PanelSnapshot::Lens(snapshot)) => snapshot.chosen == self.edit_param,
            Some(PanelSnapshot::Geometry(snapshot)) => snapshot.chosen == self.edit_param,
            _ => true,
        }
    }

    fn add(&mut self, built: Built) {
        for item in built.items {
            self.out.scene.push(item);
        }
        self.out.tips.extend(built.tips);
    }

    /// Stacks the panels of `slot` in `column`, above the pinned ones of `footer`.
    fn column(&mut self, ui: &mut PanelUi, column: RectD, slot: Slot, footer: Option<Slot>, group: GroupId) {
        let mut pinned = Vec::new();
        let mut pinned_height = 0.0;
        for &kind in panels::ALL.iter().filter(|kind| Some(kind.slot()) == footer) {
            let area = RectD {
                y: column.y + pinned_height,
                ..column
            };
            let built = self.build(kind, area, ui);
            pinned_height += built.height;
            pinned.push(built);
        }
        let pinned_height = pinned_height.min(column.height);
        let view = RectD {
            height: column.height - pinned_height,
            ..column
        };

        let mut stacked = Vec::new();
        let mut height = 0.0;
        let mut reveal = None;
        for &kind in panels::ALL.iter().filter(|kind| kind.slot() == slot) {
            let area = RectD {
                y: column.y + height,
                ..column
            };
            let built = self.build(kind, area, ui);
            if let Some(row) = built.reveal.as_ref().filter(|_| self.may_reveal(kind)) {
                reveal = Some((row.clone(), height + row.top));
            }
            height += built.height;
            stacked.push(built);
        }
        if let Some((row, top)) = reveal {
            ui.reveal(group, &row, top, height, view.height);
        }
        let scroll = ui.set_extent(group, height, view.height);
        self.out.scene.begin_group(group, view, PointD { x: 0.0, y: scroll });
        for built in stacked {
            self.add(built);
        }
        self.out.scene.end_group();

        for mut built in pinned {
            for item in &mut built.items {
                item.rect.y += view.height;
            }
            self.add(built);
        }
    }

    /// A panel with a place of its own, which scrolls itself (`extent`: along `view_size`).
    fn single(&mut self, ui: &mut PanelUi, kind: PanelKind, area: RectD, group: Option<(GroupId, f64)>) {
        let built = self.build(kind, area, ui);
        match group {
            Some((group, view_size)) if !built.items.is_empty() || built.extent.is_some() => {
                ui.set_extent(group, built.extent.unwrap_or(0.0), view_size);
                self.out.scene.begin_group(group, area, PointD::default());
                self.add(built);
                self.out.scene.end_group();
            }
            _ => self.add(built),
        }
    }
}

/// The row of the chosen edit parameter is wholly on screen, so the overlay need not show the values. A row that is cut
/// off, scrolled away, collapsed or missing answers no: the value being changed must stay visible. While cropping,
/// masking, picking a neutral point or drawing guide lines always yes: the overlay would cover the frame, the handles or the photo.
pub fn develop_values_visible(info: &FrameInfo, scene: &Scene) -> bool {
    const SLACK: f64 = 1e-9;
    if info.cropping || info.masking || info.picking || info.guiding {
        return true;
    }
    let Some(param) = info.edit_param else {
        return false;
    };
    let owner = edit_rows::panel_of(param).owner();
    let mut rows = scene
        .items()
        .filter(|(item, _)| {
            item.id.owner == owner && item.id.index != HEADER_INDEX && edit_rows::is_row_of(item.id.index, param)
        })
        .peekable();
    rows.peek().is_some()
        && rows.all(|(item, clip)| {
            clip.is_none_or(|clip| {
                item.rect.x >= clip.x - SLACK
                    && item.rect.y >= clip.y - SLACK
                    && item.rect.right() <= clip.right() + SLACK
                    && item.rect.bottom() <= clip.bottom() + SLACK
            })
        })
}

/// The items of the filmstrip: those above `cells` are its header, which is neither clipped nor scrolled; the others
/// scroll along the cells.
pub fn add_film(scene: &mut Scene, ui: &mut PanelUi, built: Built, cells: RectD) {
    let (header, strip): (Vec<_>, Vec<_>) = built.items.into_iter().partition(|item| item.rect.y < cells.y);
    for item in header {
        scene.push(item);
    }
    if strip.is_empty() && built.extent.is_none() {
        return;
    }
    ui.set_extent(GROUP_FILM, built.extent.unwrap_or(0.0), cells.width);
    scene.begin_group(GROUP_FILM, cells, PointD::default());
    for item in strip {
        scene.push(item);
    }
    scene.end_group();
}

/// The cells of the filmstrip, under its header.
pub fn film_area(layout: &WorkspaceLayout) -> Option<RectD> {
    layout.filmstrip.map(|film| RectD {
        y: film.y + FILMSTRIP_HEADER,
        height: (film.height - FILMSTRIP_HEADER).max(0.0),
        ..film
    })
}

/// Height of the filter bar at the top of the grid, DIP.
pub const FILTER_BAR_HEIGHT: f64 = 32.0;

/// The cells of the grid: the image area, below the filter bar while that is open.
pub fn grid_area(layout: &WorkspaceLayout, filter_bar: bool) -> RectD {
    let area = layout.image_area;
    let bar = if filter_bar {
        FILTER_BAR_HEIGHT.min(area.height)
    } else {
        0.0
    };
    RectD {
        y: area.y + bar,
        height: area.height - bar,
        ..area
    }
}

/// The frame and the panels of `cache` for a client of this size. In Classic only the frame's switch button.
pub fn compose(
    info: &FrameInfo,
    cache: &PanelCache,
    ui: &mut PanelUi,
    client: SizeD,
    dpi_scale: f64,
    classic_toolbar: Option<RectD>,
) -> Composed {
    if info.chrome.settings.layout == LayoutChoice::Classic {
        return Composed {
            scene: build_scene_in(info, client, dpi_scale, classic_toolbar, None),
            tips: Vec::new(),
        };
    }
    ui.follow_context(info.chrome.module, info.chrome.view, info.edit_photo.as_deref());
    let layout = compute(client, dpi_scale, &info.chrome);
    let segments = layout.tool_bar.map(|bar| cache.toolbar(bar));
    let view_bar = segments.map(|segments| segments.views);
    let mut composer = Composer {
        cache,
        language: &info.language,
        edit_param: info.edit_param,
        out: Composed {
            scene: build_scene_in(info, client, dpi_scale, classic_toolbar, view_bar),
            tips: Vec::new(),
        },
    };
    if let Some(left) = layout.left {
        composer.column(ui, left, Slot::Left, Some(Slot::LeftFooter), GROUP_LEFT);
    }
    if let Some(right) = layout.right {
        composer.column(ui, right, Slot::Right, None, GROUP_RIGHT);
    }
    // The panel's place is the whole strip, so that its header row can hold items.
    if let (Some(film), Some(cells)) = (layout.filmstrip, film_area(&layout)) {
        let mut built = composer.build(PanelKind::Filmstrip, film, ui);
        composer.out.tips.append(&mut built.tips);
        add_film(&mut composer.out.scene, ui, built, cells);
    }
    // Also with an old snapshot: no cell may stay over the photo until the next refresh.
    if info.chrome.view == WorkspaceView::Grid {
        let area = grid_area(&layout, cache.filter_bar_open());
        composer.single(ui, PanelKind::Grid, area, Some((GROUP_GRID, area.height)));
    }
    let filter_bar = RectD {
        height: FILTER_BAR_HEIGHT.min(layout.image_area.height),
        ..layout.image_area
    };
    composer.single(ui, PanelKind::FilterBar, filter_bar, None);
    // Also with an old snapshot, like the grid: a frame that is closed takes no press.
    if info.cropping {
        let area = layout.image_area;
        composer.single(ui, PanelKind::Crop, area, Some((GROUP_CROP, area.height)));
    }
    // The tools on the photo are never open together, so they share the group.
    if info.masking {
        let area = layout.image_area;
        composer.single(ui, PanelKind::MaskOverlay, area, Some((GROUP_CROP, area.height)));
    }
    if info.picking {
        let area = layout.image_area;
        composer.single(ui, PanelKind::NeutralPick, area, Some((GROUP_CROP, area.height)));
    }
    if info.guiding {
        let area = layout.image_area;
        composer.single(ui, PanelKind::UprightGuides, area, Some((GROUP_CROP, area.height)));
    }
    if let Some(segments) = segments {
        for (kind, area) in [
            (PanelKind::ToolRating, segments.rating),
            (PanelKind::ToolSort, segments.sort),
            (cache.zoom_kind(), segments.zoom),
        ] {
            if let Some(area) = area {
                composer.single(ui, kind, area, None);
            }
        }
    }
    composer.out
}
