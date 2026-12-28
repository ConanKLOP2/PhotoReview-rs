//! Rust-only (no C# counterpart): the panels of the workspace (ADR-D-2026-12-24, plan section 2, step W6).
//!
//! One file per panel. Each has `Snapshot` (what it shows), `Action` (what a click means) and:
//! - `key`: `None` to read at every refresh (cheap data), or the part of [`Revisions`] that a folder-wide read depends
//!   on, so that it is read again only when that part changes;
//! - `read`: the snapshot from the view model; `build`: the items; `action`: what a pointer outcome means (`item` is the
//!   rectangle of the item, for positions on a slider or the navigator); `apply`: runs it.
//!
//! A panel with worker results also has `State` (kept by the view model), `Event` (a variant of
//! [`WorkspaceEvent`](crate::viewmodels::main::WorkspaceEvent)), `want` and `handle_event`. `want` is called at every
//! refresh with the panel's visibility: it must answer an empty change set unless something changed (the change set
//! leads to the next refresh), and report new data with
//! `MainViewModel::note_panel_data` under their own kind.
//!
//! A panel without content adds no items, so no empty header is ever shown; a closed section whose content only its
//! worker brings keeps its header (`closed_title`). Every panel is registered here; a later step fills only its own
//! file.

use crate::input::primitives::{PointD, RectD, SizeD};
use crate::localization::ai_texts::{self, AiText};
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};

use super::builder::PanelBuilder;
use super::interact::Outcome;
use super::layout::{Chrome, WorkspaceLayout, WorkspaceModule, WorkspaceView};
use super::toolbar::{cell_size as tool_cell, rating as tool_rating, sort as tool_sort, zoom as tool_zoom};

pub mod ai_models;
mod ai_status;
pub mod analysis;
pub mod assistant;
pub mod bursts;
pub mod calibration;
pub mod collections;
pub mod colour_mix;
pub mod crop;
pub mod curve;
pub mod details;
pub mod develop;
pub mod edit_rows;
pub mod effects;
pub mod export;
pub mod filmstrip;
pub mod filter_bar;
pub mod filters;
pub mod folders;
pub mod geometry;
pub mod grading;
pub mod grid;
pub mod histogram;
pub mod history;
pub mod keywords;
pub mod lens;
pub mod library_roots;
pub mod look_rows;
pub mod mask_overlay;
pub mod masks;
pub mod navigator;
pub mod neutral_pick;
pub mod people;
pub mod perspective;
pub mod photo_info;
pub mod places;
pub mod presets;
pub mod proof;
pub mod rating;
pub mod raw;
pub mod removal;
pub mod retouch;
pub mod searches;
pub mod sharpness;
pub mod tool_strip;
pub mod upright_guides;
pub mod versions;

/// What the drag moves of one frame ask of the panel of `snapshot`, as one action: a painting press keeps every
/// position ([`mask_overlay::Action::absorb`]), of anything else the newest counts.
pub fn frame_action(moves: &[(Outcome, Option<RectD>)], snapshot: &PanelSnapshot) -> Option<PanelAction> {
    moves
        .iter()
        .filter_map(|(outcome, item)| action(outcome, *item, snapshot))
        .reduce(|mut all, next| {
            match (&mut all, next) {
                (PanelAction::MaskOverlay(held), PanelAction::MaskOverlay(next)) => held.absorb(next),
                (_, next) => all = next,
            }
            all
        })
}

/// What the window knows that the view model does not.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ShellSnapshot {
    /// Scroll offset of the photo (W14).
    pub viewport_offset: PointD,
    /// Size of the photo's viewport (W14).
    pub viewport_extent: SizeD,
    /// The photo in viewport coordinates: origin and size on screen (W14).
    pub photo: RectD,
    /// Counts the thumbnails that arrived (W7).
    pub thumbnails_ready: u64,
    /// The cells of the filmstrip, under its header; empty while there is none.
    pub film_area: RectD,
    pub film_scroll: f64,
    /// The place of the grid; empty outside the Grid view.
    pub grid_area: RectD,
    pub grid_scroll: f64,
}

/// Where a panel is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Left,
    /// Pinned to the bottom of the left panel.
    LeftFooter,
    Right,
    /// Pinned to the top of the right panel.
    RightHeader,
    Film,
    Grid,
    FilterBar,
    /// Over the photo.
    Photo,
    Toolbar,
}

/// The state of the panels that have workers.
#[derive(Debug, Default)]
pub struct PanelStates {
    pub histogram: histogram::State,
    pub folders: folders::State,
    pub keywords: keywords::State,
    pub lens: lens::State,
    pub photo_info: photo_info::State,
}

/// Tells the panels with workers whether they are on screen.
pub(crate) fn want(vm: &mut MainViewModel, visible: &[PanelKind]) -> ChangeSet {
    let mut result = histogram::want(vm, visible.contains(&PanelKind::Histogram));
    result.merge(folders::want(vm, visible.contains(&PanelKind::Folders)));
    result.merge(photo_info::want(vm, visible.contains(&PanelKind::PhotoInfo)));
    result.merge(keywords::want(vm, visible.contains(&PanelKind::Keywords)));
    result.merge(searches::want(vm, visible.contains(&PanelKind::Searches)));
    result.merge(library_roots::want(vm, visible.contains(&PanelKind::LibraryRoots)));
    result.merge(versions::want(vm, visible.contains(&PanelKind::Versions)));
    result.merge(lens::want(vm, visible.contains(&PanelKind::Lens)));
    result.merge(ai_models::want(vm, visible.contains(&PanelKind::AiModels)));
    result.merge(analysis::want(vm, visible.contains(&PanelKind::Analysis)));
    result.merge(assistant::want(vm, visible.contains(&PanelKind::Assistant)));
    result.merge(places::want(vm, visible.contains(&PanelKind::Places)));
    result.merge(people::want(vm, visible.contains(&PanelKind::People)));
    if !visible.contains(&PanelKind::Curve) {
        result.merge(vm.curve_panel_hidden());
    }
    // A drag cannot outlive its slider (the panel is closed or gone in mid-drag).
    // The crop frame is dragged without that panel.
    let holder = vm.edit_drag_panel();
    if holder.is_some_and(|holder| !visible.contains(&holder)) && !vm.is_cropping() {
        result.merge(vm.edit_drag_end());
    }
    result
}

/// The owner id of the frame's items is 1; panels start here.
const FIRST_OWNER: u16 = 10;

macro_rules! registry {
    ($($kind:ident => $module:ident, $slot:ident;)+) => {
        /// A panel or toolbar segment, in the order they are stacked.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum PanelKind {
            $($kind,)+
        }

        /// Every panel.
        pub const ALL: &[PanelKind] = &[$(PanelKind::$kind,)+];

        impl PanelKind {
            pub fn slot(self) -> Slot {
                match self {
                    $(Self::$kind => Slot::$slot,)+
                }
            }
        }

        /// What a panel shows.
        #[derive(Debug, Clone, PartialEq)]
        #[allow(clippy::large_enum_variant)] // One per panel, at most a few dozen, read once per change.
        pub enum PanelSnapshot {
            $($kind($module::Snapshot),)+
        }

        /// What a panel was asked to do.
        #[derive(Debug, Clone, PartialEq)]
        pub enum PanelAction {
            $($kind($module::Action),)+
        }

        /// See the module documentation.
        pub fn key(kind: PanelKind, revisions: &Revisions) -> Option<Revisions> {
            match kind {
                $(PanelKind::$kind => $module::key(revisions),)+
            }
        }

        pub fn read(kind: PanelKind, vm: &MainViewModel, shell: &ShellSnapshot) -> PanelSnapshot {
            match kind {
                $(PanelKind::$kind => PanelSnapshot::$kind($module::read(vm, shell)),)+
            }
        }

        pub fn build(snapshot: &PanelSnapshot, out: &mut PanelBuilder<'_>) {
            match snapshot {
                $(PanelSnapshot::$kind(snapshot) => $module::build(snapshot, out),)+
            }
        }

        pub fn action(outcome: &Outcome, item: Option<RectD>, snapshot: &PanelSnapshot) -> Option<PanelAction> {
            match snapshot {
                $(PanelSnapshot::$kind(snapshot) => {
                    $module::action(outcome, item, snapshot).map(PanelAction::$kind)
                })+
            }
        }

        pub fn apply(vm: &mut MainViewModel, action: &PanelAction) -> ChangeSet {
            match action {
                $(PanelAction::$kind(action) => $module::apply(vm, action),)+
            }
        }
    };
}

registry! {
    Navigator => navigator, Left;
    Presets => presets, Left;
    Versions => versions, Left;
    Folders => folders, Left;
    LibraryRoots => library_roots, Left;
    Collections => collections, Left;
    Filters => filters, Left;
    Searches => searches, Left;
    Bursts => bursts, Left;
    Places => places, Left;
    People => people, Left;
    Export => export, LeftFooter;
    Histogram => histogram, Right;
    Rating => rating, Right;
    Details => details, Right;
    Raw => raw, Right;
    Develop => develop, Right;
    Curve => curve, Right;
    ColourMix => colour_mix, Right;
    Grading => grading, Right;
    Sharpness => sharpness, Right;
    Effects => effects, Right;
    Calibration => calibration, Right;
    Lens => lens, Right;
    Geometry => geometry, Right;
    Perspective => perspective, Right;
    Retouch => retouch, Right;
    Masks => masks, Right;
    Removal => removal, Right;
    AiModels => ai_models, Right;
    History => history, Right;
    PhotoInfo => photo_info, Right;
    Keywords => keywords, Right;
    Analysis => analysis, Right;
    Assistant => assistant, Right;
    Proof => proof, Right;
    Filmstrip => filmstrip, Film;
    Grid => grid, Grid;
    FilterBar => filter_bar, FilterBar;
    Crop => crop, Photo;
    MaskOverlay => mask_overlay, Photo;
    NeutralPick => neutral_pick, Photo;
    UprightGuides => upright_guides, Photo;
    ToolRating => tool_rating, Toolbar;
    ToolSort => tool_sort, Toolbar;
    ToolZoom => tool_zoom, Toolbar;
    ToolCell => tool_cell, Toolbar;
    ToolStrip => tool_strip, RightHeader;
}

impl PanelKind {
    /// The builder id of the panel's items.
    pub fn owner(self) -> u16 {
        FIRST_OWNER + self as u16
    }

    /// A press here can make the right column grow under the pointer, so what is asked past its content is forgotten.
    /// Elsewhere the asked offset stays: the content may be short only while a photo is read.
    pub fn settles_right_scroll(self) -> bool {
        matches!(self.slot(), Slot::Right | Slot::Photo)
    }

    /// The stored name of the panel's section, one of
    /// [`SECTION_NAMES`](pr_core::settings::workspace_settings::SECTION_NAMES); `None` for a panel without a header.
    pub fn section_name(self) -> Option<&'static str> {
        match self {
            Self::Navigator => Some("navigator"),
            Self::Presets => Some("presets"),
            Self::Versions => Some("versions"),
            Self::Folders => Some("folders"),
            Self::LibraryRoots => Some("roots"),
            Self::Collections => Some("collections"),
            Self::Filters => Some("filters"),
            Self::Searches => Some("searches"),
            Self::Bursts => Some("bursts"),
            Self::Histogram => Some("histogram"),
            Self::Rating => Some("rating"),
            Self::Details => Some("details"),
            Self::Raw => Some("raw"),
            Self::Develop => Some("develop"),
            Self::Curve => Some("curve"),
            Self::ColourMix => Some("mix"),
            Self::Grading => Some("grading"),
            Self::Sharpness => Some("sharpness"),
            Self::Effects => Some("effects"),
            Self::Lens => Some("lens"),
            Self::Geometry => Some("geometry"),
            Self::Perspective => Some("perspective"),
            Self::Retouch => Some("retouch"),
            Self::Masks => Some("masks"),
            Self::Removal => Some("removal"),
            Self::AiModels => Some("models"),
            Self::History => Some("history"),
            Self::PhotoInfo => Some("info"),
            Self::Keywords => Some("keywords"),
            Self::Analysis => Some("analysis"),
            Self::Assistant => Some("assistant"),
            Self::Places => Some("places"),
            Self::People => Some("people"),
            Self::Proof => Some("proof"),
            Self::Calibration => Some("calibration"),
            Self::Export
            | Self::Filmstrip
            | Self::Grid
            | Self::FilterBar
            | Self::Crop
            | Self::MaskOverlay
            | Self::NeutralPick
            | Self::UprightGuides
            | Self::ToolRating
            | Self::ToolSort
            | Self::ToolZoom
            | Self::ToolCell
            | Self::ToolStrip => None,
        }
    }

    pub fn from_owner(owner: u16) -> Option<Self> {
        ALL.get(usize::from(owner.checked_sub(FIRST_OWNER)?)).copied()
    }
}

/// The hover text of a section header, for a language code (`"vi"`, `"vi-VN"` = Vietnamese; everything else English).
pub fn header_tip(language_code: &str) -> &'static str {
    if crate::localization::is_vietnamese(language_code) {
        "Ctrl+bấm: đóng các mục khác"
    } else {
        "Ctrl+click: close the other sections"
    }
}

/// The title of a closed section whose content is there only while it is open: its header must not go with the content,
/// or the section could not be opened again.
pub(super) fn closed_title(kind: PanelKind, view: WorkspaceView, language: &str) -> Option<String> {
    match kind {
        // Only one photo has a histogram.
        PanelKind::Histogram if view == WorkspaceView::Loupe => {
            Some(workspace_texts::text_for(language, WorkspaceText::PanelHistogram))
        }
        PanelKind::Folders => Some(workspace_texts::text_for(language, WorkspaceText::PanelFolders)),
        PanelKind::AiModels => Some(ai_texts::text_for(language, AiText::ModelsPanel)),
        _ => None,
    }
}

/// The panels on screen. A panel that is not listed is neither read nor built.
pub fn visible(chrome: &Chrome, layout: &WorkspaceLayout) -> Vec<PanelKind> {
    if chrome.settings.layout != pr_core::settings::workspace_settings::LayoutChoice::Workspace {
        return Vec::new();
    }
    let library = chrome.module == WorkspaceModule::Library;
    ALL.iter()
        .copied()
        .filter(|kind| {
            let module = match kind {
                PanelKind::Presets
                | PanelKind::Versions
                | PanelKind::Raw
                | PanelKind::Develop
                | PanelKind::Curve
                | PanelKind::ColourMix
                | PanelKind::Grading
                | PanelKind::Sharpness
                | PanelKind::Effects
                | PanelKind::Calibration
                | PanelKind::Proof
                | PanelKind::Lens
                | PanelKind::Geometry
                | PanelKind::Perspective
                | PanelKind::History
                | PanelKind::Retouch
                | PanelKind::Masks
                | PanelKind::Removal
                | PanelKind::Crop
                | PanelKind::MaskOverlay
                | PanelKind::NeutralPick
                | PanelKind::UprightGuides
                | PanelKind::ToolStrip => !library,
                PanelKind::Folders
                | PanelKind::LibraryRoots
                | PanelKind::Filters
                | PanelKind::Searches
                | PanelKind::Bursts
                | PanelKind::Places
                | PanelKind::People
                | PanelKind::Details => library,
                // They share the zoom place of the toolbar.
                PanelKind::ToolZoom => chrome.view != WorkspaceView::Grid,
                PanelKind::ToolCell => chrome.view == WorkspaceView::Grid,
                _ => true,
            };
            module
                && match kind.slot() {
                    Slot::Left | Slot::LeftFooter => layout.left.is_some(),
                    Slot::Right | Slot::RightHeader => layout.right.is_some(),
                    Slot::Film => layout.filmstrip.is_some(),
                    Slot::Grid | Slot::FilterBar => chrome.view == WorkspaceView::Grid,
                    Slot::Photo => true,
                    Slot::Toolbar => layout.tool_bar.is_some(),
                }
        })
        .collect()
}
