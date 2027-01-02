//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E4 and E5; ADR-D-2026-12-22): edit mode, what its panel
//! shows, and the presets and copy/paste of its right-click submenu.
//!
//! The mode follows the photo on screen. Its recipe is read on a worker when the mode reaches the photo, one read at a
//! time: a photo passed while another is read is not read at all. Keys change it, the presenter shows it, and it is
//! saved [`EDIT_SAVE_DELAY`] after the last change, or at once when the photo, the folder or the mode is left. Saves run
//! one at a time. A deferred window close waits for them. A failed save is kept and tried again at the next of these;
//! one for a picture that is not there any more is dropped, and the session reads the photo anew.
//!
//! A slider drag is one step (W10): no save delay runs until it ends, and it ends with the drag, a key, an undo or the
//! photo being left. Before/After shows the unedited photo through the presenter's display look; any change of the
//! recipe, another photo and the end of the mode turn it off.
//!
//! The neutral point picker sets the white balance from one click on the photo: the pixels are read on a worker, and
//! the change is one history step. Auto works the same way from the whole picture ([`pr_imaging::develop::auto`]); its
//! answer is dropped when the recipe is not the one it was asked for.
//!
//! The preset file is read when edit mode opens and after a save, one job at a time on a worker. A window close waits
//! for a preset save.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::Arc;

use pr_core::abstractions::UiAction;
use pr_core::catalog::types::{is_raw_path, is_video_path};
use pr_core::edit::blob_store::BlobKey;
use pr_core::edit::local::Point;
use pr_core::edit::preset::{
    CopiedGeometry, EditClipboard, Preset, PresetChange, PresetStore, PresetValues, SaveOutcome, preset_name,
};
use pr_core::edit::recipe::{
    AI_NOISE_STRENGTH_MAX, AiNoise, CropRecipe, CropRect, DevelopTone, EditRecipe, Geometry, LensRecipe, RawRecipe,
    Vignette,
};
use pr_core::edit::store::Fingerprint;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::json_store::StoreError;
use pr_core::metadata::RawFrame;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::{eq_ignore_case, ignore_case_key};
use pr_imaging::develop::auto::{AutoTone, auto_balance, auto_tone};
use pr_imaging::develop::auto_upright::{AutoUprightError, auto_upright};
use pr_imaging::develop::blemish::Blemish;
use pr_imaging::develop::neutral::{NeutralError, WhiteBalance, pick_white_balance};
use pr_imaging::develop::range::RangeMap;
use pr_imaging::develop::upright::Upright;
use pr_imaging::develop::{ProfileRefusal, ProfileState};

use super::batch_edit::with_lens;
use super::blemishes::{
    BlemishFinder, BlemishSources, BlemishView, Blemishes, SENSITIVITY_DEFAULT, find_blemish_places,
    find_blemish_sources,
};
use super::curve::{CurveGrab, points_percent};
use super::masks::{
    BrushSettings, MaskTool, SpotFinder, SpotSearch, SpotSettings, find_spot_source, one_search_at_a_time,
};
use super::range_map::RangeState;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use super::upright::{Guides, with_upright};
use crate::coordinators::develop::{
    EditHandle, EditLook, EditSource, LOCALS_LOST, is_noise_picture_gone, is_photo_changed,
};
use crate::coordinators::latest_job::LatestJob;
use crate::coordinators::lens_lookup::{LensAnswers, LensFound};
use crate::coordinators::raw_sensor::{BaseValues, RawState};
use crate::coordinators::zoom_detail::{IndicatorDelay, catch_job, default_indicator_delay};
use crate::input::primitives::PointD;
use crate::input::review_command::{ReviewCommand, ReviewCommandType};
use crate::localization::batch_edit_texts;
use crate::localization::cull_texts;
use crate::localization::curve_texts::{self, CurveText};
use crate::localization::develop_texts;
use crate::localization::feature_texts::{FeatureText, text_for};
use crate::localization::look_texts::{self, LookText};
use crate::localization::proof_texts;
use crate::localization::range_texts;
use crate::localization::store_texts;
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::menus::edit::{EditAction, EditMenuState};
use crate::overlay::edit_panel::ROW_IDS;
use crate::overlay::model::EditPanelModel;
use crate::viewmodels::edit::{
    AutoKind, CurveChannel, CurvePoint, EDIT_SAVE_DELAY, EditParam, GradeRange, KeyValue, LookField, MixAxis,
    PendingSave, RawField, SaveQueue, TypedValue,
};
use crate::viewmodels::edit_history::EditHistory;
use crate::workspace::crop::{CropPart, dragged};
use crate::workspace::panels::mask_overlay::PictureCache;
use crate::workspace::panels::raw::raw_failed_text;
use crate::workspace::panels::{PanelKind, edit_rows};

/// What the RAW panel shows of the photo in edit mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPanelInfo {
    pub raw: RawRecipe,
    /// Name and copyright of the camera profile, once a render has read it.
    pub camera_profile: Option<(String, String)>,
    /// Why no photo can be developed from sensor data.
    pub unavailable: Option<String>,
    /// The photo shown is not the RAW of its pair: the RAW is to be shown.
    pub pair_hint: bool,
    pub state: Option<RawState>,
}

/// What the Lens corrections panel shows of the lens profile inside the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LensProfileInfo {
    /// The recipe applies it.
    pub on: bool,
    /// Why the profile the file has is not used; `None`: it can be.
    pub refused: Option<ProfileRefusal>,
}

/// Thread names of the three jobs.
const OPEN_THREAD: &str = "PhotoReviewRs.EditOpen";
const DELAY_THREAD: &str = "PhotoReviewRs.EditDelay";
const SAVE_THREAD: &str = "PhotoReviewRs.EditSave";
const PRESET_THREAD: &str = "PhotoReviewRs.Presets";
const PICK_THREAD: &str = "PhotoReviewRs.EditPick";
const AUTO_THREAD: &str = "PhotoReviewRs.EditAuto";

/// Work on the preset file.
#[derive(Debug, Clone)]
// One save job at a time, queued by the user; `replacing` is already boxed.
#[allow(clippy::large_enum_variant)]
enum PresetJob {
    Load,
    Save {
        name: String,
        values: PresetValues,
        /// The preset the user agreed to replace. Boxed to keep the job small.
        replacing: Option<Box<Preset>>,
    },
    Delete {
        expected: Box<Preset>,
    },
    Rename {
        expected: Box<Preset>,
        new_name: String,
    },
}

/// What a preset job that writes did.
#[derive(Debug)]
// One short-lived result; a box would only add noise at every match.
#[allow(clippy::large_enum_variant)]
pub enum PresetDone {
    Saved(SaveOutcome),
    Changed(PresetChange),
}

/// What the Lens corrections panel shows of the lens database.
#[derive(Debug, Clone, PartialEq)]
pub struct LensDatabaseInfo {
    /// The switch of the recipe.
    pub on: bool,
    /// The recipe asks for the lens profile inside the file, which goes first.
    pub file_profile: bool,
    /// What the database says about the photo; `None` until it was looked up.
    pub found: Option<LensFound>,
    /// The photo is developed from its sensor data; else the camera may have corrected the picture already.
    pub sensor: bool,
}

/// What a worker of edit mode reports.
#[derive(Debug)]
pub enum EditEvent {
    /// The recipe of the photo was read for the session that asked with `id`.
    Opened {
        id: u64,
        result: Result<EditHandle, String>,
    },
    /// The frame of the RAW was read for "Save settings to XMP".
    SettingsFrame {
        id: u64,
        folder_epoch: i64,
        photo: String,
        recipe: Box<EditRecipe>,
        frame: Option<RawFrame>,
    },
    /// The save delay with this `id` elapsed.
    DelayElapsed { id: u64 },
    /// The running save ended.
    Saved { result: Result<(), StoreError> },
    /// The search for the source of the spot placed with `id` ended.
    SpotFound { id: u64, source: Option<Point> },
    /// The search for blemishes with `id` ended; `None` when the picture could not be searched.
    BlemishesFound { id: u64, found: Option<Vec<Blemish>> },
    /// The sources of the chosen blemishes were searched.
    BlemishSources {
        id: u64,
        sources: Option<Vec<Option<Point>>>,
    },
    /// The pixels of the spot clicked with the neutral point picker were read.
    Picked {
        id: u64,
        result: Result<WhiteBalance, NeutralError>,
    },
    /// Auto measured the photo; `None` when it could not be read.
    AutoMeasured { id: u64, found: Option<AutoFound> },
    /// The colours of the photo were read for a range mask; `None` when they could not be.
    RangeMapped { id: u64, result: Option<RangeMap> },
    /// The chosen camera profile file was read and stored, or refused.
    CameraProfileStored {
        photo: String,
        folder_epoch: i64,
        result: Result<BlobKey, String>,
    },
    /// The running preset job ended.
    Presets {
        /// What the save did; `None` for a job that only reads.
        saved: Option<Result<PresetDone, StoreError>>,
        /// The presets after it.
        list: Result<Vec<Preset>, StoreError>,
    },
}

/// What Auto measured.
#[derive(Debug, Clone, Copy)]
pub enum AutoFound {
    Tone(AutoTone),
    /// `None`: the photo shows no trustworthy grey.
    Balance(Option<WhiteBalance>),
    Upright(Result<Upright, AutoUprightError>),
}

/// The Auto that is being measured.
struct AutoJob {
    id: u64,
    /// The recipe it was asked for.
    recipe: EditRecipe,
    /// Stops the work when the job is given up: its photo is left, or its answer has come.
    cancel: CancelToken,
}

impl Drop for AutoJob {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// What a drag holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Held {
    /// The slider of a parameter, or the crop frame.
    Param(EditParam),
    /// The slider of a sensor value.
    Raw(RawField),
    /// The strength of the AI noise reduction.
    NoiseStrength,
    /// A slider of colour grading or grain.
    Look(LookField),
    /// A slider of the selected mask or spot.
    MaskSlider,
    /// A slider of the selected removal.
    RemovalSlider,
    /// A mask on the photo.
    MaskShape,
    /// A point of the graph of the tone curve.
    Curve { channel: CurveChannel, grab: CurveGrab },
}

/// A slider being dragged.
struct Drag {
    held: Held,
    /// The recipe when it began: the start of its one history step.
    start: EditRecipe,
}

/// How a change of the recipe is recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Gesture {
    /// One history step; the save delay starts again.
    Step,
    /// Part of a drag: its step and the save delay wait for its end.
    Drag,
    /// A [`Self::Step`] of the wheel on this spot; the notches that follow each other are one history step.
    Notch(usize),
}

/// `recipe` with the grain seed of the picture `of`, when it has grain that has none yet.
pub(super) fn with_grain_seed(mut recipe: EditRecipe, of: Fingerprint) -> EditRecipe {
    recipe.develop.grain = recipe.develop.grain.seeded(of.grain_seed());
    recipe
}

/// The open neutral point picker.
#[derive(Debug, Clone, Copy)]
pub(super) struct Picking {
    /// The id of the job that reads the spot clicked last, and the sensor values it reads with.
    job: Option<(u64, RawRecipe)>,
}

/// Edit mode on one photo.
pub(super) struct Session {
    photo: String,
    /// Written through [`Session::set_param`] only.
    param: EditParam,
    /// The grading, grain or perspective slider the keys change instead of `param`.
    look: Option<LookField>,
    /// The tab of the colour mix: the axis of the mix value chosen last.
    mix_axis: MixAxis,
    /// The tab of colour grading.
    grade_tab: GradeRange,
    /// The tab of the tone curve.
    pub(super) curve_channel: CurveChannel,
    /// The point of the graph selected last; shown only while that channel has exactly this point.
    pub(super) curve_selected: Option<(CurveChannel, CurvePoint)>,
    /// The id of the job that reads the recipe.
    open_id: u64,
    /// `None` while it is read: the keys that change values do nothing yet.
    handle: Option<EditHandle>,
    /// Changed and not queued for saving.
    dirty: bool,
    /// The read in flight must not replace the status line: it says why the photo is read again.
    keep_status: bool,
    /// The running save delay.
    timer: Option<(u64, CancelToken)>,
    drag: Option<Drag>,
    /// The crop frame is open.
    cropping: Option<OpenCrop>,
    /// The mask tool is open.
    pub(super) masking: Option<MaskTool>,
    /// The spots that wait for their source, oldest first.
    pub(super) spot_searches: Vec<SpotSearch>,
    /// "Find blemishes" of the spot tool.
    pub(super) blemishes: Blemishes,
    /// The colours of the photo for the red picture of a range mask.
    pub(super) range: RangeState,
    /// The neutral point picker is open.
    pub(super) picking: Option<Picking>,
    auto: Option<AutoJob>,
    /// The guided upright tool and its lines.
    pub(super) guides: Guides,
    /// What "Apply previous" held when the photo was changed first in this session.
    recent_base: Option<RecentBase>,
    /// The frame and the size of the whole photo as last seen on screen: it stays while a turned photo is rendered.
    frame: Cell<Option<(CropRect, (i32, i32))>>,
    /// A drag begun under another number is stale: another photo, or a drag cancelled or interrupted by a key while
    /// the button is held.
    gesture: u64,
    /// As `gesture`, for a click on the photo in the spot tool: a spot that arrives by itself keeps it.
    area_gesture: u64,
}

/// What Esc of the open crop frame gives back.
#[derive(Clone, Copy)]
struct OpenCrop {
    /// The crop from which the changes made under the frame started.
    base: Option<CropRecipe>,
    /// The crop Esc gives now: `base`, or the one of an older history state walked to.
    back: Option<CropRecipe>,
    /// The last history state that was not made under the frame; `None` once the limit dropped them all.
    known: Option<usize>,
}

/// The state of edit mode in the view model.
pub(super) struct EditMode {
    pub(super) source: Option<Arc<dyn EditSource>>,
    /// Reads the recipe of `(id, photo)` from `source`; set with it.
    opens: Option<LatestJob<(u64, String)>>,
    delay: IndicatorDelay,
    pub(super) session: Option<Session>,
    queue: SaveQueue,
    /// Saves that failed, to be tried again. Not waited for.
    failed: Vec<PendingSave>,
    next_id: u64,
    /// The id of the read of a RAW frame that "Save settings to XMP" waits for.
    pub(super) settings_frame: Option<u64>,
    /// The status line edit mode wrote last; only that one is cleared again.
    shown_status: String,
    /// Window closes that wait for the saves.
    waiters: RefCell<Vec<UiAction>>,
    /// What was copied from a photo; kept while the window lives.
    clipboard: EditClipboard,
    preset_store: Option<Arc<PresetStore>>,
    /// The presets as last read.
    presets: Vec<Preset>,
    preset_queue: VecDeque<PresetJob>,
    preset_running: Option<PresetJob>,
    /// Rust-only (W4): the steps Ctrl+Z takes back in Develop.
    history: EditHistory,
    /// For "Apply previous".
    recent: RecentEdits,
    /// A drag of the crop frame changes its shape too (W15); kept while the window lives.
    crop_free: bool,
    /// The red picture of the selected mask, as last made.
    pub(super) mask_picture: PictureCache,
    pub(super) brush: BrushSettings,
    pub(super) spot: SpotSettings,
    pub(super) spot_finder: SpotFinder,
    pub(super) blemish_finder: BlemishFinder,
    pub(super) blemish_sources: BlemishSources,
    /// Of the next search for blemishes; kept while the window lives.
    pub(super) blemish_sensitivity: u8,
    /// The sensor development notice last shown.
    shown_raw: Option<RawState>,
    /// [`MainViewModel::noise_waits`] as the panels last saw it.
    shown_noise_waits: bool,
}

/// The values of the last two photos whose tone or colour was changed in the folder load on screen, newest first: two
/// are enough to name one that is not the photo shown.
#[derive(Debug, Default)]
struct RecentEdits {
    epoch: i64,
    photos: Vec<(String, PresetValues)>,
}

/// The values a photo had before its session changed them, and the list as it was then.
#[derive(Debug)]
struct RecentBase {
    epoch: i64,
    values: PresetValues,
    photos: Vec<(String, PresetValues)>,
}

impl RecentEdits {
    /// The recipe of `photo` went from `before` to `after`. A change of nothing a preset carries (a crop) is not kept.
    /// A change taken back (undo, Esc) puts the list back as `base` holds it; values that change nothing are not
    /// offered, or "Apply previous" would clear the photo they are given to.
    fn note(
        &mut self,
        epoch: i64,
        photo: &str,
        base: &mut Option<RecentBase>,
        before: &EditRecipe,
        after: &EditRecipe,
    ) {
        if self.epoch != epoch {
            self.epoch = epoch;
            self.photos.clear();
        }
        let values = PresetValues::of(after);
        let old = PresetValues::of(before);
        if values == old {
            return;
        }
        if base.as_ref().is_none_or(|base| base.epoch != epoch) {
            *base = Some(RecentBase {
                epoch,
                values: old,
                photos: self.photos.clone(),
            });
        }
        if let Some(base) = base.as_ref().filter(|base| base.values == values) {
            self.photos.clone_from(&base.photos);
            return;
        }
        self.photos.retain(|(other, _)| !eq_ignore_case(other, photo));
        if values == PresetValues::of(&EditRecipe::default()) {
            return;
        }
        self.photos.insert(0, (photo.to_owned(), values));
        self.photos.truncate(2);
    }

    /// The values of the newest changed photo that is not `photo`.
    fn other_than(&self, epoch: i64, photo: &str) -> Option<PresetValues> {
        if self.epoch != epoch {
            return None;
        }
        self.photos
            .iter()
            .find(|(other, _)| !eq_ignore_case(other, photo))
            .map(|(_, values)| values.clone())
    }
}

impl Default for EditMode {
    fn default() -> Self {
        Self {
            source: None,
            opens: None,
            delay: default_indicator_delay(),
            session: None,
            queue: SaveQueue::default(),
            failed: Vec::new(),
            next_id: 0,
            settings_frame: None,
            shown_status: String::new(),
            waiters: RefCell::new(Vec::new()),
            clipboard: EditClipboard::default(),
            preset_store: None,
            presets: Vec::new(),
            preset_queue: VecDeque::new(),
            preset_running: None,
            history: EditHistory::default(),
            recent: RecentEdits::default(),
            crop_free: false,
            mask_picture: PictureCache::default(),
            brush: BrushSettings::default(),
            spot: SpotSettings::default(),
            spot_finder: one_search_at_a_time(Arc::default(), Arc::new(find_spot_source)),
            blemish_finder: Arc::new(find_blemish_places),
            blemish_sources: Arc::new(find_blemish_sources),
            blemish_sensitivity: SENSITIVITY_DEFAULT,
            shown_raw: None,
            shown_noise_waits: false,
        }
    }
}

impl EditMode {
    pub(super) fn take_id(&mut self) -> u64 {
        self.next_id = self.next_id.wrapping_add(1);
        self.next_id
    }

    /// The next notch of the wheel begins a history step of its own.
    pub(super) fn end_notches(&mut self) {
        self.history.end_notches();
    }

    /// A wheel notch on `spot`, in the spot tool, which has no crop frame open.
    fn push_notch(&mut self, of: Fingerprint, before: EditRecipe, after: EditRecipe, spot: usize) {
        if let Some(session) = self.session.as_ref() {
            self.history.push_notch(&session.photo, of, before, after, spot);
        }
    }

    /// Records one history step of the photo of the session, and that an open crop frame made it.
    fn push_step(&mut self, of: Fingerprint, before: EditRecipe, after: EditRecipe) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        if before == after {
            return;
        }
        let from = self.history.view(&session.photo, of, &before).map_or(0, |(_, at)| at);
        self.history.push(&session.photo, of, before.clone(), after.clone());
        let to = self.history.view(&session.photo, of, &after).map_or(0, |(_, at)| at);
        let Some(open) = session.cropping.as_mut() else {
            return;
        };
        if open.known.is_some_and(|known| from <= known) {
            // The later states are gone; the frame's own changes start here.
            open.known = to.checked_sub(1);
            open.base = before.crop;
        } else {
            // At the limit the oldest state went and every index moved down.
            let shift = (from + 1).saturating_sub(to);
            open.known = open.known.and_then(|known| known.checked_sub(shift));
        }
    }
}

impl Session {
    fn set_param(&mut self, param: EditParam) {
        self.param = param;
        self.look = None;
        if let EditParam::Mix(axis, _) = param {
            self.mix_axis = axis;
        }
    }

    fn key_value(&self) -> KeyValue {
        self.look.map_or(KeyValue::Param(self.param), KeyValue::Look)
    }

    /// A grading value brings its tab along.
    fn set_key_value(&mut self, value: KeyValue) {
        match value {
            KeyValue::Param(param) => self.set_param(param),
            KeyValue::Look(field) => {
                self.look = Some(field);
                if let LookField::Grade(range, _) = field {
                    self.grade_tab = range;
                }
            }
        }
    }

    fn stop_timer(&mut self) {
        if let Some((_, cancel)) = self.timer.take() {
            cancel.cancel();
        }
    }
}

/// Every value back to nothing. The Classic layout has no way to show or make masks, so there they stay.
fn reset_recipe(recipe: EditRecipe, keeps_masks: bool) -> EditRecipe {
    EditRecipe {
        locals: recipe.locals.filter(|_| keeps_masks),
        ..EditRecipe::default()
    }
}

/// The pair of sliders a picked neutral point sets.
fn with_white_balance(recipe: EditRecipe, balance: WhiteBalance) -> EditRecipe {
    EditRecipe {
        temperature: balance.temperature,
        tint: balance.tint,
        ..recipe
    }
}

/// `recipe` with its AI noise reduction, if it has one, at `value` percent.
fn with_noise_strength(mut recipe: EditRecipe, value: i32) -> EditRecipe {
    if let Some(noise) = recipe.ai_noise.as_mut() {
        let strength = u8::try_from(value.clamp(0, i32::from(AI_NOISE_STRENGTH_MAX))).unwrap_or_default();
        Arc::make_mut(noise).strength = strength;
    }
    recipe
}

/// The values of an automatic adjustment over `recipe`.
pub(super) fn with_auto_tone(recipe: EditRecipe, tone: AutoTone) -> EditRecipe {
    EditRecipe {
        exposure: tone.exposure,
        contrast: tone.contrast,
        develop: DevelopTone {
            highlights: tone.highlights,
            shadows: tone.shadows,
            whites: tone.whites,
            blacks: tone.blacks,
            vibrance: tone.vibrance,
            saturation: tone.saturation,
            ..recipe.develop
        },
        ..recipe
    }
}

/// What Before shows: the unedited photo, in the same frame: quarter turn, straighten, perspective and crop stay, so
/// that both pictures line up. It has no lens correction; that keeps the size of the picture, so Before and After share
/// their frame and only what the correction moves differs.
fn before_look(recipe: &EditRecipe) -> EditLook {
    let look = EditLook::of(recipe);
    EditLook {
        geometry: look.geometry,
        crop: look.crop,
        // A RAW developed from its sensor data keeps that base, with its denoised picture: another one would take a
        // decode and replace the thumbnail of the edited photo.
        raw: RawRecipe { profile: 0, ..look.raw },
        noise: look.noise,
        ..EditLook::default()
    }
}

/// The first of the `listed` parameters the overlay shows: a window of its rows with the chosen one near the middle.
fn first_overlay_row(listed: &[KeyValue], chosen: KeyValue) -> usize {
    let at = listed.iter().position(|&value| value == chosen).unwrap_or(0);
    at.saturating_sub(ROW_IDS.len() / 2 - 1)
        .min(listed.len().saturating_sub(ROW_IDS.len()))
}

impl MainViewModel {
    /// Edit mode is open.
    pub fn is_edit_mode(&self) -> bool {
        self.edit.session.is_some()
    }

    /// The parameter chosen last; `None` outside edit mode. The keys change it unless [`Self::chosen_look`] is one.
    pub fn edit_param(&self) -> Option<EditParam> {
        self.edit.session.as_ref().map(|session| session.param)
    }

    /// What the keys change; `None` outside edit mode.
    pub fn key_value(&self) -> Option<KeyValue> {
        self.edit.session.as_ref().map(Session::key_value)
    }

    /// [`Self::edit_param`] while the keys change it: the row a panel marks.
    pub fn chosen_param(&self) -> Option<EditParam> {
        match self.key_value()? {
            KeyValue::Param(param) => Some(param),
            KeyValue::Look(_) => None,
        }
    }

    /// The grading, grain or perspective slider the keys change.
    pub fn chosen_look(&self) -> Option<LookField> {
        self.edit.session.as_ref()?.look
    }

    /// The tab of the colour mix; hue outside edit mode.
    pub fn mix_axis(&self) -> MixAxis {
        self.edit
            .session
            .as_ref()
            .map_or(MixAxis::Hue, |session| session.mix_axis)
    }

    /// The recipe being edited; `None` outside edit mode and while it is read.
    pub fn edit_recipe(&self) -> Option<EditRecipe> {
        self.edit
            .session
            .as_ref()
            .and_then(|session| session.handle.as_ref())
            .map(|handle| handle.recipe.clone())
    }

    /// The photo of edit mode and its recipe as they are now; `None` outside edit mode and while it is read.
    pub(super) fn edit_photo_and_recipe(&self) -> Option<(String, EditRecipe)> {
        let session = self.edit.session.as_ref()?;
        let handle = session.handle.as_ref()?;
        Some((session.photo.clone(), handle.recipe.clone()))
    }

    /// The picture the recipe of edit mode belongs to; `None` outside edit mode and while it is read.
    pub(super) fn edit_picture(&self) -> Option<Fingerprint> {
        Some(self.edit.session.as_ref()?.handle.as_ref()?.fingerprint)
    }

    /// Test seam: replaces the wait before a save.
    pub fn set_edit_delay(&mut self, delay: IndicatorDelay) {
        self.edit.delay = delay;
    }

    /// Connects `presets.json`. Nothing is read until edit mode opens.
    pub fn set_preset_store(&mut self, store: Arc<PresetStore>) {
        self.edit.preset_store = Some(store);
    }

    /// What the "Quick edit" submenu shows now; `None` without edits connected or one photo on screen. Reads no file.
    pub fn edit_menu_state(&self) -> Option<EditMenuState> {
        if self.is_closed
            || self.basic_mode()
            || self.edit.source.is_none()
            || !self.has_images()
            || self.multi_view_visible()
        {
            return None;
        }
        let photo = self.presenter.current_presented_path()?.to_owned();
        // Rust-only (multi-select): paste and presets also act on a selection, outside edit mode.
        let ready = self.deferred.is_empty() && (self.selected_count() > 0 || self.edit_recipe().is_some());
        Some(EditMenuState {
            language: self.with_ctx(|ctx| ctx.texts.code().to_owned()),
            photo,
            folder_epoch: self.folder_load_epoch,
            editing: self.is_edit_mode(),
            ready,
            can_paste: ready && !self.edit.clipboard.is_empty(),
            lens_paste: self.workspace_layout_on(),
            presets_enabled: self.edit.preset_store.is_some(),
            presets: self.edit.presets.clone(),
            merge: self.merge_menu_state(),
            settings_xmp: self.settings_xmp_menu(),
        })
    }

    /// What "Apply previous" gives the photo on screen: the values of the photo changed last, other than this one, in
    /// this folder load.
    pub fn previous_edit_values(&self) -> Option<PresetValues> {
        let photo = self.presenter.current_presented_path()?;
        self.edit.recent.other_than(self.folder_load_epoch, photo)
    }

    /// An entry of that submenu was chosen, for the `photo` and the folder load it was built from.
    pub fn apply_edit_action(&mut self, photo: &str, folder_epoch: i64, action: &EditAction) -> ChangeSet {
        if folder_epoch != self.folder_load_epoch || self.is_closed {
            return ChangeSet::default();
        }
        let same_photo = self
            .presenter
            .current_presented_path()
            .is_some_and(|shown| eq_ignore_case(shown, photo));
        if !self.deferred.is_empty() || self.multi_view_visible() || !same_photo {
            return self.show_action_not_run();
        }
        // Rust-only (multi-select): what would change one photo of a selection.
        if matches!(
            action,
            EditAction::Paste
                | EditAction::PasteLens
                | EditAction::PasteGeometry
                | EditAction::ApplyPreset(_)
                | EditAction::Auto
                | EditAction::Turn(_)
                | EditAction::SaveSettingsXmp
                | EditAction::RemoveSettingsXmp
        ) && let Some(refused) = self.route_photo_command(super::selection::PhotoCommand::Edit(action.clone()))
        {
            return refused;
        }
        // Rust-only: no edit command for a video. A blend and the settings switch are not about the photo on screen.
        if !matches!(action, EditAction::Merge(_) | EditAction::ToggleSettingsXmp) && is_video_path(photo) {
            return self.refuse_video();
        }
        match action {
            EditAction::Toggle => self.toggle_edit_mode(),
            EditAction::BeforeAfter => self.toggle_before_after(),
            EditAction::Auto => self.auto_adjust(photo, folder_epoch, AutoKind::Tone),
            EditAction::Turn(turns) => self.edit_turn(photo, folder_epoch, *turns),
            EditAction::Copy => {
                let Some(recipe) = self.edit_recipe() else {
                    return ChangeSet::default();
                };
                self.edit.clipboard.copy(&recipe);
                // Rust-only (W9): the panel offers Paste now.
                self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
                let text = self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::EditCopied));
                let mut result = self.set_edit_status(text);
                result.workspace |= self.workspace_layout_on();
                result
            }
            EditAction::Paste => {
                let clipboard = self.edit.clipboard.clone();
                self.change_edit(Gesture::Step, move |_, recipe| {
                    clipboard.paste(&recipe).unwrap_or(recipe)
                })
            }
            EditAction::PasteLens => {
                let Some(lens) = self.edit.clipboard.lens() else {
                    return ChangeSet::default();
                };
                let mut result = self.change_edit(Gesture::Step, move |_, recipe| with_lens(&recipe, lens));
                // Rust-only: the switch comes along also where the database has no profile, which an export refuses.
                let unanswered = !self.batch_edit_running()
                    && self
                        .lens_database_info()
                        .is_some_and(|info| info.on && !matches!(info.found, Some(LensFound::Found { .. })));
                if unanswered {
                    let text = self.with_ctx(|ctx| batch_edit_texts::lens_database_note(ctx.texts.code()));
                    result.merge(self.set_edit_status(text));
                }
                result
            }
            EditAction::PasteGeometry => {
                let Some(geometry) = self.edit.clipboard.geometry() else {
                    return ChangeSet::default();
                };
                // An open crop frame is closed first: its Esc would put the old crop back.
                let mut result = self.close_crop();
                result.merge(self.change_edit(Gesture::Step, move |_, recipe| geometry.apply_to(&recipe)));
                result
            }
            EditAction::ApplyPreset(values) => {
                let values = values.clone();
                self.change_edit(Gesture::Step, move |_, recipe| values.apply_to(&recipe))
            }
            // The values are taken before the name box opens.
            EditAction::SavePreset => match self.edit_recipe() {
                Some(recipe) => self.save_preset_as(PresetValues::of(&recipe)),
                None => ChangeSet::default(),
            },
            EditAction::UpdatePreset(preset) => self.update_preset(preset),
            EditAction::RenamePreset(preset) => self.rename_preset(preset),
            EditAction::DeletePreset(preset) => self.delete_preset(preset),
            EditAction::Merge(action) => self.apply_merge_action(*action),
            EditAction::ToggleSettingsXmp => self.toggle_settings_xmp(),
            EditAction::SaveSettingsXmp => self.save_settings_xmp(),
            EditAction::RemoveSettingsXmp => self.remove_settings_xmp(),
        }
    }

    /// What Paste would give now: the copied values; `None` when nothing was copied.
    pub(super) fn copied_values(&self) -> Option<PresetValues> {
        let pasted = self.edit.clipboard.paste(&EditRecipe::default())?;
        Some(PresetValues::of(&pasted))
    }

    /// What "Paste crop and straighten" would give now; `None` when nothing was copied.
    pub(super) fn copied_geometry(&self) -> Option<CopiedGeometry> {
        self.edit.clipboard.geometry()
    }

    /// What "Paste lens correction" would give now; `None` when nothing was copied.
    pub(super) fn copied_lens(&self) -> Option<LensRecipe> {
        self.edit.clipboard.lens()
    }

    /// Reads the preset file again, on a worker.
    pub(super) fn load_presets(&mut self) {
        self.queue_preset_job(PresetJob::Load);
    }

    /// The recipe of `photo` is written outside its session: the steps end, and a session without a change of its own
    /// reads it again.
    pub(super) fn edit_written_elsewhere(&mut self, photo: &str) {
        if self.unsaved_edit(photo).is_none() {
            self.reread_edit(photo);
        }
    }

    /// Recipes were added to the store from outside: a session without a change of its own reads its photo again. The
    /// steps stay, as no stored recipe was changed.
    pub(super) fn edits_added_elsewhere(&mut self) {
        // No photo has the empty path, so the session is never taken for the one just saved.
        self.refresh_edit("");
    }

    /// What the panel shows; `None` outside edit mode and while the recipe is read.
    pub(super) fn edit_panel_model(&self) -> Option<EditPanelModel> {
        let session = self.edit.session.as_ref()?;
        let recipe = &session.handle.as_ref()?.recipe;
        let chosen = session.key_value();
        let classic = !self.workspace_layout_on();
        let listed = KeyValue::walk(classic);
        let start = first_overlay_row(&listed, chosen);
        Some(self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            EditPanelModel {
                title: text_for(code, FeatureText::QuickEdit),
                rows: listed
                    .into_iter()
                    .skip(start)
                    .take(ROW_IDS.len())
                    .map(|shown| {
                        let row = match shown {
                            KeyValue::Param(param) => match points_percent(param, recipe) {
                                Some(percent) => curve_texts::text_for(code, CurveText::PointsRow { percent }),
                                None => text_for(
                                    code,
                                    FeatureText::EditPanelRow {
                                        param,
                                        value: param.value(recipe),
                                    },
                                ),
                            },
                            KeyValue::Look(field) => look_texts::text_for(
                                code,
                                LookText::Named {
                                    field,
                                    value: field.value(recipe),
                                },
                            ),
                        };
                        if shown == chosen { format!("▸ {row}") } else { row }
                    })
                    .collect(),
            }
        }))
    }

    /// One command of the edit column of the key table.
    pub fn apply_edit_command(&mut self, command: ReviewCommand) -> ChangeSet {
        match command.kind {
            ReviewCommandType::ToggleEdit => self.toggle_edit_mode(),
            ReviewCommandType::EditSelect if command.force_picker => self.edit_select_group(command.action_index),
            ReviewCommandType::EditSelect => self.edit_select(command.action_index),
            ReviewCommandType::EditAdjust if command.action_index.unsigned_abs() > 1 => {
                self.edit_adjust_fine(command.action_index)
            }
            ReviewCommandType::EditAdjust => self.edit_adjust(command.action_index, command.force_picker),
            ReviewCommandType::EditReset => self.edit_reset(command.force_picker),
            ReviewCommandType::EditTurn => match self.edit_photo().map(str::to_owned) {
                Some(photo) => self.edit_turn(&photo, self.folder_load_epoch, command.action_index),
                None => ChangeSet::default(),
            },
            _ => ChangeSet::default(),
        }
    }

    /// Closes edit mode, or opens it on the photo on screen. It does not open without edits connected, in Compare or
    /// the survey, or while keys that will change the photo still wait.
    pub fn toggle_edit_mode(&mut self) -> ChangeSet {
        if self.edit.session.is_some() {
            return self.leave_edit_mode();
        }
        if self.is_closed
            || self.basic_mode()
            || self.edit.source.is_none()
            || !self.has_images()
            || self.multi_view_visible()
            || !self.deferred.is_empty()
        {
            return ChangeSet::default();
        }
        // Rust-only: a video is not edited, and looking its edit up would read it.
        let Some(photo) = self.presenter.current_presented_path().map(str::to_owned) else {
            return ChangeSet::default();
        };
        if is_video_path(&photo) {
            return self.refuse_video();
        }
        // Each time the mode opens: another window may have saved a preset.
        self.queue_preset_job(PresetJob::Load);
        let mut result = self.open_edit_session(photo, EditParam::Exposure, MixAxis::Hue);
        self.slideshow_view_changed(&mut result);
        result
    }

    /// Chooses the value above (`delta` below zero) or below.
    pub fn edit_select(&mut self, delta: i32) -> ChangeSet {
        let classic = !self.workspace_layout_on();
        self.select_value(|value| value.neighbour(delta, classic))
    }

    /// Chooses the first value of the group above (`delta` below zero) or below.
    pub fn edit_select_group(&mut self, delta: i32) -> ChangeSet {
        let classic = !self.workspace_layout_on();
        self.select_value(|value| value.neighbour_group(delta, classic))
    }

    fn select_value(&mut self, to: impl FnOnce(KeyValue) -> KeyValue) -> ChangeSet {
        let Some(session) = self.edit.session.as_mut().filter(|session| session.handle.is_some()) else {
            return ChangeSet::default();
        };
        let before = session.key_value();
        let value = to(before);
        session.set_key_value(value);
        // A held slider of another tab has left the screen.
        let hidden = session.drag.as_ref().is_some_and(|drag| match drag.held {
            Held::Param(EditParam::Mix(axis, _)) => axis != session.mix_axis,
            Held::Look(LookField::Grade(range, _)) => range != session.grade_tab,
            _ => false,
        });
        let mut result = if hidden {
            self.interrupt_drag()
        } else {
            ChangeSet::default()
        };
        // The grading tab and the marked row are no parameter: the panels are read again.
        if matches!(before, KeyValue::Look(_)) || matches!(value, KeyValue::Look(_)) {
            result.merge(self.crop_changed());
        }
        result.merge(self.show_edit_status());
        result
    }

    /// Chooses `param` without changing the recipe (a tab of the colour mix).
    pub fn edit_choose(&mut self, photo: &str, folder_epoch: i64, param: EditParam) -> ChangeSet {
        let mut result = self.interrupt_drag();
        if !self.choose_param(photo, folder_epoch, param) {
            return result;
        }
        self.drop_curve_selection();
        self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
        result.merge(self.show_edit_status());
        result.metadata = true;
        result.workspace = self.workspace_layout_on();
        result
    }

    /// One step of the chosen value.
    pub fn edit_adjust(&mut self, delta: i32, large: bool) -> ChangeSet {
        match self.chosen_look() {
            Some(field) => self.change_held(Gesture::Step, Held::Look(field), move |_, recipe| {
                field.stepped(recipe, delta, large)
            }),
            None => self.change_edit(Gesture::Step, |param, recipe| param.stepped(recipe, delta, large)),
        }
    }

    /// The smallest step of the chosen value, as one history step.
    pub fn edit_adjust_fine(&mut self, delta: i32) -> ChangeSet {
        match self.chosen_look() {
            Some(field) => self.change_held(Gesture::Step, Held::Look(field), move |_, recipe| {
                field.fine_stepped(recipe, delta)
            }),
            None => self.change_edit(Gesture::Step, |param, recipe| param.fine_stepped(recipe, delta)),
        }
    }

    /// Neither layout lists every value. Called on the change to one (`classic` or the workspace), so that the value the
    /// keys act on is the one marked before the first of them.
    pub(super) fn leave_unlisted_param(&mut self, classic: bool) -> ChangeSet {
        let Some(session) = self
            .edit
            .session
            .as_mut()
            .filter(|session| !KeyValue::walk(classic).contains(&session.key_value()))
        else {
            return ChangeSet::default();
        };
        session.set_param(EditParam::Exposure);
        self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
        // A status line that names the old value is written again.
        if self.edit.shown_status.is_empty() || self.event_status.text != self.edit.shown_status {
            return ChangeSet::default();
        }
        self.show_edit_status()
    }

    /// Resets the chosen parameter, or all of them, the crop included.
    pub fn edit_reset(&mut self, all: bool) -> ChangeSet {
        let keeps_masks = !self.workspace_layout_on();
        let mut result = if all {
            self.drop_pending_for_reset()
        } else {
            ChangeSet::default()
        };
        match self.chosen_look().filter(|_| !all) {
            Some(field) => result.merge(self.change_held(Gesture::Step, Held::Look(field), move |_, recipe| {
                field.set_to(recipe, field.neutral())
            })),
            None => result.merge(self.change_edit(Gesture::Step, move |param, recipe| {
                if all {
                    reset_recipe(recipe, keeps_masks)
                } else {
                    param.cleared(recipe)
                }
            })),
        }
        result
    }

    /// Nothing asked before a reset may come back onto the photo: AI jobs, and spots still searched or proposed. Kept
    /// where the reset is refused. The Classic reset keeps the masks, spots and removals, so their work goes on there.
    fn drop_pending_for_reset(&mut self) -> ChangeSet {
        if !self.deferred.is_empty() || self.batch_edit_running() || self.edit_recipe().is_none() {
            return ChangeSet::default();
        }
        let workspace = self.workspace_layout_on();
        let mut result = self.cancel_ai_for_reset(!workspace);
        if workspace && (!self.pending_spots().is_empty() || self.blemish_view() != BlemishView::Idle) {
            self.forget_spot_searches();
            self.drop_blemishes();
            result.merge(self.crop_changed());
        }
        result
    }

    /// The photo edit mode is on; with [`Revisions::folder`](super::Revisions) it says what a panel's command is for.
    pub fn edit_photo(&self) -> Option<&str> {
        self.edit.session.as_ref().map(|session| session.photo.as_str())
    }

    /// The number a panel's drag belongs to; `None` outside edit mode.
    pub fn edit_gesture(&self) -> Option<u64> {
        self.edit.session.as_ref().map(|session| session.gesture)
    }

    /// [`Self::edit_gesture`] of a click on the photo in the spot tool.
    pub(crate) fn spot_area_gesture(&self) -> Option<u64> {
        self.edit.session.as_ref().map(|session| session.area_gesture)
    }

    /// A slider of `param` is dragged to `value`, on the `photo` and folder load the drag began on. The first call
    /// begins the drag; [`Self::edit_drag_end`] ends it. Refused for another photo, while the recipe is read and while
    /// keys that will change the photo wait. A panel sends at most one of these per frame.
    pub fn edit_drag(&mut self, photo: &str, folder_epoch: i64, param: EditParam, value: i32) -> ChangeSet {
        if !self.choose_param(photo, folder_epoch, param) {
            return ChangeSet::default();
        }
        let gesture = self.drag_gesture();
        self.change_edit(gesture, |param, recipe| param.set_to(recipe, value))
    }

    /// A window that waits to close must not wait for the mouse button too: each move is a step of its own then.
    pub(super) fn drag_gesture(&mut self) -> Gesture {
        if self.close_deferred.get() {
            // The press stays valid: this is the drag itself, not a key that interrupts it.
            self.edit_drag_end();
            Gesture::Step
        } else {
            Gesture::Drag
        }
    }

    /// The drag ended (button released, or the capture was lost): one history step, and the save delay starts. Without
    /// a drag nothing happens.
    pub fn edit_drag_end(&mut self) -> ChangeSet {
        let curve = matches!(self.held_by_drag(), Some(Held::Curve { .. }));
        if !self.end_drag() {
            return ChangeSet::default();
        }
        // A later move of a press still held would take the graph anew and add another point.
        if curve {
            self.retire_press();
        }
        if self.edit.session.as_ref().is_some_and(|session| session.dirty) {
            self.restart_edit_timer();
        }
        // The thumbnail waited for the end.
        ChangeSet {
            workspace: self.workspace_layout_on(),
            ..ChangeSet::default()
        }
    }

    /// A slider or the crop frame is held.
    pub(super) fn is_edit_dragging(&self) -> bool {
        self.edit.session.as_ref().is_some_and(|session| session.drag.is_some())
    }

    /// Esc in mid-drag: the recipe from before the drag is back, no history step is added, and the press still held is
    /// stale. `None` without a drag.
    pub fn edit_drag_cancel(&mut self) -> Option<ChangeSet> {
        if self.is_closed || !self.deferred.is_empty() {
            return None;
        }
        let id = self.edit.take_id();
        let session = self.edit.session.as_mut()?;
        let drag = session.drag.take()?;
        session.gesture = id;
        session.area_gesture = id;
        let moved = session.handle.as_ref()?.recipe != drag.start;
        if moved {
            // Without a drag now: the save delay starts again.
            return Some(self.apply_recipe(drag.start));
        }
        if session.dirty {
            self.restart_edit_timer();
        }
        self.presenter.set_edit_dragging(false);
        self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
        let mut result = self.show_edit_status();
        result.metadata = true;
        result.workspace = self.workspace_layout_on();
        Some(result)
    }

    /// Sets `param` to `value` as one step; refused like [`Self::edit_drag`].
    pub fn edit_set(&mut self, photo: &str, folder_epoch: i64, param: EditParam, value: i32) -> ChangeSet {
        if !self.choose_param(photo, folder_epoch, param) {
            return ChangeSet::default();
        }
        self.change_edit(Gesture::Step, |param, recipe| param.set_to(recipe, value))
    }

    /// Asks for the value of a slider and sets it as one step (double click on its value text). Refused like
    /// [`Self::edit_drag`], also when the photo changed while the box was open.
    pub fn edit_type(&mut self, photo: &str, folder_epoch: i64, value: TypedValue) -> ChangeSet {
        if !self.takes_commands_for(photo, folder_epoch) {
            return ChangeSet::default();
        }
        let (Some(scale), Some(recipe)) = (value.scale(), self.edit_recipe()) else {
            return ChangeSet::default();
        };
        let current = value.value(&recipe);
        let (min, max) = value.range();
        let (title, label) = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            let title = match value {
                TypedValue::Param(param) => text_for(code, FeatureText::EditPanelRow { param, value: current }),
                TypedValue::Look(field) => look_texts::text_for(code, LookText::Named { field, value: current }),
                TypedValue::Raw(field) => text_for(code, FeatureText::RawRow { field, value: current }),
            };
            let label = develop_texts::value_range(code, &scale.show(min), &scale.show(max));
            (title, label)
        });
        let Some(typed) = self.dialog_service.prompt_text(&title, &label, &scale.show(current)) else {
            return ChangeSet::default();
        };
        let Some(stored) = scale.parse(&typed, (min, max)) else {
            let text = self.with_ctx(|ctx| develop_texts::value_not_a_number(ctx.texts.code()));
            return self.set_failure_status(&text);
        };
        if stored == current {
            return ChangeSet::default();
        }
        match value {
            TypedValue::Param(param) => self.edit_set(photo, folder_epoch, param, stored),
            TypedValue::Look(field) => self.look_set(photo, folder_epoch, field, stored),
            TypedValue::Raw(field) => self.raw_set(photo, folder_epoch, field, stored),
        }
    }

    /// Puts `param` back where it changes nothing (double click on a slider).
    pub fn edit_clear(&mut self, photo: &str, folder_epoch: i64, param: EditParam) -> ChangeSet {
        if !self.choose_param(photo, folder_epoch, param) {
            return ChangeSet::default();
        }
        self.change_edit(Gesture::Step, |param, recipe| param.cleared(recipe))
    }

    /// Resets every value, the crop included, as one step (the reset button).
    pub fn edit_reset_all(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if !self.takes_commands_for(photo, folder_epoch) {
            return ChangeSet::default();
        }
        let keeps_masks = !self.workspace_layout_on();
        let mut result = self.drop_pending_for_reset();
        result.merge(self.change_edit(Gesture::Step, move |_, recipe| reset_recipe(recipe, keeps_masks)));
        result
    }

    /// Resets the sliders of one panel, as one step ("Reset section"); refused like [`Self::edit_drag`].
    pub fn edit_reset_section(&mut self, photo: &str, folder_epoch: i64, panel: PanelKind) -> ChangeSet {
        if !self.takes_commands_for(photo, folder_epoch) {
            return ChangeSet::default();
        }
        self.change_edit(Gesture::Step, move |_, recipe| {
            edit_rows::cleared_section(recipe, panel)
        })
    }

    /// Turns the photo by `turns` quarter turns clockwise, as one step; refused like [`Self::edit_drag`]. The chosen
    /// parameter stays.
    pub fn edit_turn(&mut self, photo: &str, folder_epoch: i64, turns: i32) -> ChangeSet {
        if !self.takes_commands_for(photo, folder_epoch) {
            return ChangeSet::default();
        }
        self.change_edit(Gesture::Step, move |_, mut recipe| {
            recipe.geometry.turns = (recipe.geometry.turns.rem_euclid(4) + turns.rem_euclid(4)) % 4;
            recipe
        })
    }

    /// The parameter whose slider or crop frame is held.
    pub(crate) fn edit_drag_param(&self) -> Option<EditParam> {
        let session = self.edit.session.as_ref()?;
        match session.drag.as_ref()?.held {
            Held::Param(param) => Some(param),
            Held::Raw(_)
            | Held::NoiseStrength
            | Held::Look(_)
            | Held::MaskSlider
            | Held::RemovalSlider
            | Held::MaskShape
            | Held::Curve { .. } => None,
        }
    }

    /// What the open drag holds.
    pub(super) fn held_by_drag(&self) -> Option<Held> {
        let session = self.edit.session.as_ref()?;
        session.drag.as_ref().map(|drag| drag.held)
    }

    /// The panel whose slider (or crop frame) is held. `None` also for a mask on the photo: it is dragged without the
    /// panel of the masks.
    pub(crate) fn edit_drag_panel(&self) -> Option<PanelKind> {
        match self.held_by_drag()? {
            Held::Param(param) => Some(edit_rows::panel_of(param)),
            Held::Raw(_) | Held::NoiseStrength => Some(PanelKind::Raw),
            Held::Look(field) => Some(field.panel()),
            // The sliders of a spot are held as mask sliders, in a panel of their own.
            Held::MaskSlider if self.is_spotting() => Some(PanelKind::Retouch),
            Held::MaskSlider => Some(PanelKind::Masks),
            Held::RemovalSlider => Some(PanelKind::Removal),
            Held::MaskShape => None,
            Held::Curve { .. } => Some(PanelKind::Curve),
        }
    }

    /// What the RAW panel shows: for a RAW in edit mode, and for the other half of a RAW pair. `None` otherwise, and
    /// without a decoder of sensor data.
    pub fn raw_panel_info(&self) -> Option<RawPanelInfo> {
        let unavailable = self.presenter.raw_unavailable()?.map(str::to_owned);
        let session = self.edit.session.as_ref()?;
        let recipe = &session.handle.as_ref()?.recipe;
        let pair_hint = !is_raw_path(&session.photo);
        if pair_hint {
            let paired = self
                .catalog
                .find(&session.photo)
                .and_then(|entry| entry.capture_group.as_ref())
                .is_some_and(|group| group.paths().iter().any(|path| is_raw_path(path)));
            if !paired {
                return None;
            }
        }
        let camera_profile = recipe
            .raw
            .camera_profile
            .and_then(|key| self.presenter.camera_profile(key))
            .map(|profile| (profile.name.clone(), profile.copyright.clone()));
        Some(RawPanelInfo {
            raw: recipe.raw,
            camera_profile,
            unavailable,
            pair_hint,
            state: self.presenter.raw_state(),
        })
    }

    /// `None`: the panel says nothing about a lens profile. It does so for a photo developed from sensor data whose
    /// file carries one or whose edit has the profile on, so that it can always be switched off.
    pub fn lens_profile_info(&self) -> Option<LensProfileInfo> {
        let session = self.edit.session.as_ref()?;
        let raw = session.handle.as_ref()?.recipe.raw;
        if !raw.is_on() || !is_raw_path(&session.photo) {
            return None;
        }
        let on = raw.profile > 0;
        let refused = match self.presenter.raw_profile() {
            ProfileState::None if !on => return None,
            ProfileState::None | ProfileState::Usable(_) => None,
            ProfileState::Refused(reason) => Some(reason),
        };
        Some(LensProfileInfo { on, refused })
    }

    /// Switches the lens profile of the file on or off, as one step. It is on only with a sensor development and only
    /// switched on for a file whose profile can be used.
    pub fn lens_profile_toggle(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if !self.raw_target(photo, folder_epoch) {
            return ChangeSet::default();
        }
        let Some(info) = self
            .lens_profile_info()
            .filter(|info| info.on || info.refused.is_none())
        else {
            return ChangeSet::default();
        };
        let profile = i32::from(!info.on);
        self.change_edit(Gesture::Step, move |_, mut recipe| {
            recipe.raw.profile = profile;
            // One of the two corrects the lens.
            if profile > 0 {
                recipe.lens.database = 0;
            }
            recipe
        })
    }

    /// `None`: no lens database is connected, or no recipe is open.
    pub fn lens_database_info(&self) -> Option<LensDatabaseInfo> {
        let lens = self.presenter.lens_answers()?;
        let session = self.edit.session.as_ref()?;
        let recipe = &session.handle.as_ref()?.recipe;
        let sensor = recipe.raw.is_on() && is_raw_path(&session.photo);
        Some(LensDatabaseInfo {
            on: recipe.lens.database > 0,
            file_profile: recipe.raw.is_on() && recipe.raw.profile > 0,
            found: lens.known(&ignore_case_key(&session.photo)),
            sensor,
        })
    }

    /// Switches the correction by the lens database on or off, as one step. It is only switched on for a photo the
    /// database has a profile for, and switching it on switches the lens profile of the file off.
    pub fn lens_database_toggle(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if !self.takes_commands_for(photo, folder_epoch) {
            return ChangeSet::default();
        }
        let Some(info) = self
            .lens_database_info()
            .filter(|info| info.on || matches!(info.found, Some(LensFound::Found { .. })))
        else {
            return ChangeSet::default();
        };
        let on = !info.on;
        self.change_edit(Gesture::Step, move |_, mut recipe| {
            recipe.lens.database = i8::from(on);
            if on {
                recipe.raw.profile = 0;
            }
            recipe
        })
    }

    /// The open photo, when the lens database has no answer for it yet or could not read it: for the panel that shows
    /// the answer.
    pub(crate) fn lens_lookup_wanted(&self) -> Option<(Arc<LensAnswers>, String)> {
        let lens = self.presenter.lens_answers()?;
        let session = self.edit.session.as_ref().filter(|session| session.handle.is_some())?;
        (!lens.has_answer(&ignore_case_key(&session.photo))).then(|| (Arc::clone(lens), session.photo.clone()))
    }

    /// The panel read the photo: a picture rendered while it could not be read is rendered again.
    pub(crate) fn redo_missed_lens(&mut self) {
        self.presenter.redo_missed_lens();
    }

    /// `look` with the lens profiles of the photo on screen, so that a place on screen is found on the photo.
    pub(super) fn placed_look(&self, mut look: EditLook) -> EditLook {
        look.profile = self.presenter.raw_profile().usable().cloned();
        look.database = self
            .edit_photo()
            .zip(self.presenter.lens_answers())
            .and_then(|(photo, lens)| lens.known(&ignore_case_key(photo)))
            .and_then(|found| found.profile());
        look
    }

    /// A RAW command for `photo` of folder load `folder_epoch` would act on the session now.
    pub(super) fn raw_target(&self, photo: &str, folder_epoch: i64) -> bool {
        self.takes_commands_for(photo, folder_epoch) && is_raw_path(photo) && self.presenter.raw_unavailable().is_some()
    }

    /// Switches "develop from sensor data" on (with neutral sensor values) or off, as one step. It is not switched on
    /// while the decoder cannot be used.
    pub fn raw_toggle(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if !self.raw_target(photo, folder_epoch) {
            return ChangeSet::default();
        }
        let on = self.edit_recipe().is_some_and(|recipe| recipe.raw.is_on());
        if !on && !matches!(self.presenter.raw_unavailable(), Some(None)) {
            return ChangeSet::default();
        }
        self.change_edit(Gesture::Step, move |_, mut recipe| {
            recipe.raw = if on {
                RawRecipe::default()
            } else {
                RawRecipe::switched_on()
            };
            recipe
        })
    }

    /// Sets a sensor value as one step.
    pub fn raw_set(&mut self, photo: &str, folder_epoch: i64, field: RawField, value: i32) -> ChangeSet {
        if !self.raw_target(photo, folder_epoch) {
            return ChangeSet::default();
        }
        self.change_edit(Gesture::Step, move |_, recipe| field.set_to(recipe, value))
    }

    /// A slider of a sensor value is dragged to `value`; [`Self::edit_drag_end`] ends it.
    pub fn raw_drag(&mut self, photo: &str, folder_epoch: i64, field: RawField, value: i32) -> ChangeSet {
        if !self.raw_target(photo, folder_epoch) {
            return ChangeSet::default();
        }
        let gesture = self.drag_gesture();
        self.change_held(gesture, Held::Raw(field), move |_, recipe| field.set_to(recipe, value))
    }

    /// Asks for a camera profile file; a worker stores it and the photo is then developed with it. AI noise reduction
    /// cannot be on with it, so that is asked first.
    pub fn camera_profile_choose(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if !self.camera_profile_target(photo, folder_epoch) {
            return ChangeSet::default();
        }
        let Some(source) = self.edit.source.clone() else {
            return ChangeSet::default();
        };
        // A noise reduction that is still on its way would be cancelled too.
        let noise_on = self.noise_pending() || self.edit_recipe().is_some_and(|recipe| recipe.ai_noise.is_some());
        if noise_on && !self.confirm_camera_switch(proof_texts::camera_confirm_noise_off) {
            return ChangeSet::default();
        }
        let title = self.with_ctx(|ctx| proof_texts::camera_choose_title(ctx.texts.code()));
        let Some(file) = self.dialog_service.pick_file(&title, "dcp") else {
            return ChangeSet::default();
        };
        // The dialogs ran nested loops.
        if !self.camera_profile_target(photo, folder_epoch) {
            return ChangeSet::default();
        }
        let (inbox, photo) = (self.inbox.clone(), photo.to_owned());
        self.runner.run(
            OPEN_THREAD,
            Box::new(move || {
                let result = catch_job(|| source.store_camera_profile(&file), Err);
                inbox.send(MainEvent::Edit(EditEvent::CameraProfileStored {
                    photo,
                    folder_epoch,
                    result,
                }));
            }),
        );
        ChangeSet::default()
    }

    /// Takes the camera profile out of the recipe, as one step.
    pub fn camera_profile_clear(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if !self.camera_profile_target(photo, folder_epoch) {
            return ChangeSet::default();
        }
        self.change_edit(Gesture::Step, |_, mut recipe| {
            recipe.raw.camera_profile = None;
            recipe
        })
    }

    /// "Reduce noise with AI": a camera profile cannot be on with it, so switching the profile off is asked first. The
    /// profile goes only when the denoised picture is stored (`add_noise`): a job that does not start or fails
    /// takes nothing away.
    pub fn reduce_noise_without_profile(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if self
            .edit_recipe()
            .is_some_and(|recipe| recipe.raw.camera_profile.is_some())
            && (!self.camera_profile_target(photo, folder_epoch)
                || !self.confirm_camera_switch(proof_texts::camera_confirm_profile_off))
        {
            return ChangeSet::default();
        }
        self.reduce_noise(photo, folder_epoch)
    }

    /// A camera profile command for `photo` would act on a photo developed from sensor data.
    fn camera_profile_target(&self, photo: &str, folder_epoch: i64) -> bool {
        self.raw_target(photo, folder_epoch) && self.edit_recipe().is_some_and(|recipe| recipe.raw.is_on())
    }

    fn confirm_camera_switch(&mut self, question: fn(&str) -> String) -> bool {
        let (title, question) = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            (proof_texts::camera_confirm_title(code), question(code))
        });
        self.dialog_service.show_confirmation(&title, &question)
    }

    /// The chosen profile file was stored, or refused.
    fn on_camera_profile_stored(
        &mut self,
        photo: &str,
        folder_epoch: i64,
        result: Result<BlobKey, String>,
    ) -> ChangeSet {
        if !self.camera_profile_target(photo, folder_epoch) {
            return ChangeSet::default();
        }
        match result {
            Err(detail) => {
                let text = self.with_ctx(|ctx| proof_texts::camera_not_used(ctx.texts.code(), &detail));
                self.log.error(&text, None);
                self.set_failure_status(&text)
            }
            Ok(key) => {
                let held = self
                    .edit_photo_and_recipe()
                    .filter(|(_, recipe)| recipe.raw.camera_profile == Some(key) && recipe.ai_noise.is_none());
                let mut changes = if let Some((photo, recipe)) = held {
                    // The same file again, maybe because the stored copy was lost: developed again, with no step.
                    self.presenter.drop_renders(&photo);
                    let shown = self.presenter.edit_preview(&photo, EditLook::of(&recipe));
                    self.finish_presenter_call(shown)
                } else {
                    let change = move |mut recipe: EditRecipe| {
                        recipe.raw.camera_profile = Some(key);
                        recipe.ai_noise = None;
                        recipe
                    };
                    // What the user holds stays held.
                    if self.is_edit_dragging() {
                        self.change_beneath_drag(change)
                    } else {
                        self.change_edit(Gesture::Step, move |_, recipe| change(recipe))
                    }
                };
                changes.merge(self.cancel_noise());
                changes
            }
        }
    }

    /// Names the denoised picture a job stored in the recipe and, with `develop`, turns on development from sensor
    /// data, as one step.
    pub(super) fn add_noise(&mut self, noise: AiNoise, develop: bool) -> ChangeSet {
        let change = move |mut recipe: EditRecipe| {
            if develop && !recipe.raw.is_on() {
                recipe.raw = RawRecipe::switched_on();
            }
            let mut named = noise.clone();
            // The strength is the user's: it may have moved while the job ran.
            if let Some(held) = &recipe.ai_noise {
                named.strength = held.strength;
            }
            recipe.ai_noise = Some(Arc::new(named));
            // The stored picture is in sRGB.
            recipe.raw.camera_profile = None;
            recipe
        };
        // What the user holds stays held.
        if self.is_edit_dragging() {
            return self.change_beneath_drag(change);
        }
        self.change_edit(Gesture::Step, move |_, recipe| change(recipe))
    }

    /// Sets the strength of the AI noise reduction as one step.
    pub fn noise_set(&mut self, photo: &str, folder_epoch: i64, value: i32) -> ChangeSet {
        if !self.raw_target(photo, folder_epoch) {
            return ChangeSet::default();
        }
        self.change_edit(Gesture::Step, move |_, recipe| with_noise_strength(recipe, value))
    }

    /// The strength slider is dragged to `value`; [`Self::edit_drag_end`] ends it.
    pub fn noise_drag(&mut self, photo: &str, folder_epoch: i64, value: i32) -> ChangeSet {
        if !self.raw_target(photo, folder_epoch) {
            return ChangeSet::default();
        }
        let gesture = self.drag_gesture();
        self.change_held(gesture, Held::NoiseStrength, move |_, recipe| {
            with_noise_strength(recipe, value)
        })
    }

    /// Takes the AI noise reduction out of the recipe, as one step. Development from sensor data stays on.
    pub fn noise_remove(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if !self.raw_target(photo, folder_epoch) {
            return ChangeSet::default();
        }
        let mut result = self.change_edit(Gesture::Step, |_, mut recipe| {
            recipe.ai_noise = None;
            recipe
        });
        if self.edit_recipe().is_some_and(|recipe| recipe.ai_noise.is_none()) {
            result.merge(self.cancel_noise());
        }
        result
    }

    /// The range the Colour grading panel shows.
    pub fn grade_tab(&self) -> GradeRange {
        self.edit
            .session
            .as_ref()
            .map_or_else(GradeRange::default, |session| session.grade_tab)
    }

    /// Shows another range of colour grading. A held slider of the range left behind ends as its own step.
    pub fn grade_choose(&mut self, photo: &str, folder_epoch: i64, range: GradeRange) -> ChangeSet {
        if !self.takes_commands_for(photo, folder_epoch) || self.grade_tab() == range {
            return ChangeSet::default();
        }
        let hidden = matches!(
            self.held_by_drag(),
            Some(Held::Look(LookField::Grade(held, _))) if held != range
        );
        let mut result = if hidden {
            self.interrupt_drag()
        } else {
            ChangeSet::default()
        };
        if let Some(session) = self.edit.session.as_mut() {
            session.grade_tab = range;
            // The chosen value follows to the tab, as with the colour mix.
            if let Some(LookField::Grade(_, axis)) = session.look {
                session.look = Some(LookField::Grade(range, axis));
            }
        }
        result.merge(self.crop_changed());
        result
    }

    /// Sets a colour grading or grain value as one step; refused like [`Self::edit_drag`].
    pub fn look_set(&mut self, photo: &str, folder_epoch: i64, field: LookField, value: i32) -> ChangeSet {
        if !self.takes_commands_for(photo, folder_epoch) {
            return ChangeSet::default();
        }
        self.choose_look(field);
        self.change_held(Gesture::Step, Held::Look(field), move |_, recipe| {
            field.set_to(recipe, value)
        })
    }

    /// The pointer used the slider of `field`: the keys change it now, as with a slider of a parameter. Calibration is
    /// not walked by the keys and leaves the choice as it is.
    fn choose_look(&mut self, field: LookField) {
        if !KeyValue::walk(false).contains(&KeyValue::Look(field)) {
            return;
        }
        if let Some(session) = self.edit.session.as_mut()
            && session.look != Some(field)
        {
            session.set_key_value(KeyValue::Look(field));
            self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
        }
    }

    /// A colour grading or grain slider is dragged to `value`; [`Self::edit_drag_end`] ends it.
    pub fn look_drag(&mut self, photo: &str, folder_epoch: i64, field: LookField, value: i32) -> ChangeSet {
        if !self.takes_commands_for(photo, folder_epoch) {
            return ChangeSet::default();
        }
        self.choose_look(field);
        let gesture = self.drag_gesture();
        self.change_held(gesture, Held::Look(field), move |_, recipe| field.set_to(recipe, value))
    }

    /// Puts a colour grading or grain value back to neutral (double click on its slider).
    pub fn look_clear(&mut self, photo: &str, folder_epoch: i64, field: LookField) -> ChangeSet {
        self.look_set(photo, folder_epoch, field, field.neutral())
    }

    /// Shows or clears the line about the sensor development of the photo on screen. Shows it again when the status
    /// line went blank under it (another photo with the same state, edit mode left): the preview must not pass for the
    /// developed photo. Another message on the line stays.
    pub(super) fn sync_raw_notice(&mut self) -> ChangeSet {
        let now = self.presenter.raw_state();
        let waits = self.noise_waits();
        let waits_changed = waits != self.edit.shown_noise_waits;
        self.edit.shown_noise_waits = waits;
        let lost = now.is_some() && self.event_status.text.is_empty();
        if now == self.edit.shown_raw && !lost {
            if !waits_changed {
                return ChangeSet::default();
            }
            // The panel only: the status line is not about this.
            self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
            return ChangeSet {
                workspace: self.workspace_layout_on(),
                ..ChangeSet::default()
            };
        }
        self.edit.shown_raw.clone_from(&now);
        let mut result = match &now {
            Some(state) => self.show_raw_state(state),
            None => self.clear_edit_status(),
        };
        // The panel says it too.
        self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
        result.metadata = true;
        result.workspace |= self.workspace_layout_on();
        result
    }

    /// The picture on screen does not show the noise reduction of the edit yet.
    pub(super) fn noise_waits(&self) -> bool {
        self.edit
            .session
            .as_ref()
            .and_then(|session| session.handle.as_ref())
            .filter(|handle| handle.recipe.ai_noise.is_some())
            .is_some_and(|handle| self.presenter.noise_waits(EditLook::of(&handle.recipe).noise))
    }

    fn show_raw_state(&mut self, state: &RawState) -> ChangeSet {
        let workspace = self.workspace_layout_on();
        let text = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            match state {
                RawState::Developing => text_for(code, FeatureText::RawDeveloping),
                RawState::Reduced => text_for(code, FeatureText::RawReduced),
                // Only the workspace has the "Make again" the short line names.
                RawState::Failed(reason) => raw_failed_text(code, reason, workspace),
            }
        });
        self.set_edit_status(text)
    }

    /// The crop frame is open.
    pub fn is_cropping(&self) -> bool {
        self.edit
            .session
            .as_ref()
            .is_some_and(|session| session.cropping.is_some())
    }

    /// A drag of the crop frame keeps the ratio.
    pub fn crop_keeps_ratio(&self) -> bool {
        !self.edit.crop_free
    }

    pub fn toggle_crop_ratio(&mut self) -> ChangeSet {
        if !self.is_cropping() {
            return ChangeSet::default();
        }
        self.edit.crop_free = !self.edit.crop_free;
        self.crop_changed()
    }

    /// The kept part and the size of the whole photo, in pixels, both as turned on screen; `None` without the frame and
    /// until the whole photo is on screen. While a turned photo is rendered the frame of the one still shown stays.
    pub fn crop_frame(&self) -> Option<(CropRect, (i32, i32))> {
        if !self.is_cropping() {
            return None;
        }
        let session = self.edit.session.as_ref()?;
        if let Some(frame) = self.crop_frame_now() {
            session.frame.set(Some(frame));
            return Some(frame);
        }
        session
            .frame
            .get()
            .filter(|_| self.presenter.uncropped_size().is_some())
    }

    /// [`Self::crop_frame`] only while the screen shows the whole photo of the current recipe.
    fn crop_frame_now(&self) -> Option<(CropRect, (i32, i32))> {
        if !self.is_cropping() {
            return None;
        }
        let recipe = self.edit_recipe()?;
        let (width, height) = self.presenter.uncropped_size()?;
        let look = EditLook {
            crop: None,
            ..EditLook::of(&recipe)
        };
        let whole = look.size(width, height);
        let shown = (
            self.presenter.current_original_width(),
            self.presenter.current_original_height(),
        );
        if shown != whole {
            return None;
        }
        // The stored crop is of the photo before its turn.
        let turns = look.geometry.turns;
        let unturned = EditLook {
            geometry: Geometry {
                turns: 0,
                ..look.geometry
            },
            ..look
        };
        let (across, down) = unturned.size(width, height);
        let rect = recipe.crop.unwrap_or_default().rect(across, down);
        Some((rect.turned(across, down, turns), whole))
    }

    /// Opens the crop frame over the whole photo, or closes it and keeps the crop (R, Enter, the button). The frame is
    /// the crop of the recipe itself, so whatever comes next (another photo, an export, a file command) already has it.
    pub fn toggle_crop(&mut self) -> ChangeSet {
        if self.is_cropping() {
            return self.close_crop();
        }
        if self.is_closed || !self.workspace_layout_on() || !self.deferred.is_empty() {
            return ChangeSet::default();
        }
        if self.current_is_video() {
            return self.refuse_video();
        }
        let Some(recipe) = self.edit_recipe() else {
            return ChangeSet::default();
        };
        let mut result = self.close_masks();
        result.merge(self.close_neutral_pick());
        result.merge(self.close_guided_upright());
        result.merge(self.interrupt_drag());
        if let Some(session) = self.edit.session.as_mut() {
            session.set_param(EditParam::CropSize);
        }
        self.remember_crop(recipe.crop);
        let screen = self.tool_look(&recipe);
        result.merge(self.show_look(screen));
        // The whole frame must be in reach.
        result.merge(self.toggle_fit());
        result.merge(self.show_edit_status());
        result.merge(self.crop_changed());
        result
    }

    /// Closes the crop frame and keeps the crop. Without the frame nothing happens.
    pub(super) fn close_crop(&mut self) -> ChangeSet {
        if !self.is_cropping() {
            return ChangeSet::default();
        }
        let mut result = self.interrupt_drag();
        if let Some(session) = self.edit.session.as_mut() {
            session.cropping = None;
        }
        result.merge(self.show_look(None));
        result.merge(self.crop_changed());
        result
    }

    /// Esc: closes the crop frame; the crop from before it is back, as one step.
    pub(super) fn cancel_crop(&mut self) -> ChangeSet {
        let open = self.edit.session.as_ref().and_then(|session| session.cropping);
        let mut result = self.close_crop();
        if let Some(crop) = open.map(|open| open.back) {
            result.merge(self.change_edit(Gesture::Step, |_, recipe| EditRecipe { crop, ..recipe }));
        }
        result
    }

    /// `part` of the crop frame is `by` (fractions of the photo) from where the drag began, on the `photo` and folder load
    /// it began on. Ended by [`Self::edit_drag_end`]; refused like [`Self::edit_drag`].
    pub fn crop_drag(&mut self, photo: &str, folder_epoch: i64, part: CropPart, by: PointD) -> ChangeSet {
        let Some((_, (width, height))) = self.crop_frame_now() else {
            return ChangeSet::default();
        };
        if !self.choose_param(photo, folder_epoch, EditParam::CropSize) {
            return ChangeSet::default();
        }
        // `by` counts from the press: a step of its own would add it to a frame that has it already. A window that
        // waits to close takes no more moves of the frame.
        if self.close_deferred.get() {
            return self.interrupt_drag();
        }
        let keep = self.crop_keeps_ratio();
        self.change_edit(Gesture::Drag, |_, recipe| {
            let crop = recipe.crop.unwrap_or_default();
            // The frame is dragged as the screen shows it, turned; the crop is stored before the turn.
            let turns = recipe.geometry.clamped().turns;
            let seen = crop.turned(turns);
            let (across, down) = if turns % 2 == 1 {
                (height, width)
            } else {
                (width, height)
            };
            let own = seen.ratio_width == 0 || seen.ratio_height == 0;
            let terms = if own {
                (width, height)
            } else {
                (seen.ratio_width, seen.ratio_height)
            };
            let shape = f64::from(terms.0) / f64::from(terms.1.max(1));
            let delta = (by.x * f64::from(width), by.y * f64::from(height));
            let rect = dragged(
                crop.rect(across, down).turned(across, down, turns),
                part,
                delta,
                (width, height),
                keep.then_some(shape),
            );
            // Moving keeps the shape as it is written.
            let moves = part == CropPart::at(0, 0);
            let ratio = (keep || moves).then_some((crop.ratio_width, crop.ratio_height));
            EditRecipe {
                crop: Some(CropRecipe::from_rect(
                    rect.turned(width, height, 4 - turns),
                    across,
                    down,
                    ratio,
                )),
                ..recipe
            }
            .clamped()
        })
    }

    /// The look on screen while a tool works on the photo; `None` without one. The crop frame lies on the whole photo;
    /// guide lines are drawn on the photo before its straightening and perspective.
    pub(super) fn tool_look(&self, recipe: &EditRecipe) -> Option<EditLook> {
        let guiding = self.is_guiding();
        (guiding || self.is_cropping()).then(|| {
            let mut look = EditLook {
                crop: None,
                ..EditLook::of(recipe)
            };
            if guiding {
                look.geometry = Geometry {
                    turns: look.geometry.turns,
                    ..Geometry::default()
                };
            }
            // A vignette of the whole frame would not be the one of the cropped photo.
            look.develop.vignette = Vignette::default();
            look
        })
    }

    pub(super) fn show_look(&mut self, look: Option<EditLook>) -> ChangeSet {
        let changes = self.presenter.set_display_look(look);
        if changes.is_empty() {
            return ChangeSet::default();
        }
        self.finish_presenter_call(changes)
    }

    /// The frame, its panel and its keys are shown anew.
    pub(super) fn crop_changed(&mut self) -> ChangeSet {
        self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
        ChangeSet {
            metadata: true,
            workspace: self.workspace_layout_on(),
            ..ChangeSet::default()
        }
    }

    /// The neutral point picker is open.
    pub fn is_picking_neutral(&self) -> bool {
        self.edit
            .session
            .as_ref()
            .is_some_and(|session| session.picking.is_some())
    }

    /// Opens the neutral point picker on the `photo` and folder load the button was built for, or closes it. It takes
    /// the place of the crop frame and of the mask tool. Refused outside the workspace and like [`Self::edit_drag`].
    pub fn toggle_neutral_pick(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if !self.workspace_layout_on() || !self.takes_commands_for(photo, folder_epoch) {
            return ChangeSet::default();
        }
        if self.is_picking_neutral() {
            return self.close_neutral_pick();
        }
        let mut result = self.close_crop();
        result.merge(self.close_masks());
        result.merge(self.close_guided_upright());
        result.merge(self.interrupt_drag());
        result.merge(self.set_before_after(false));
        let Some(session) = self.edit.session.as_mut() else {
            return result;
        };
        session.picking = Some(Picking { job: None });
        result.merge(self.crop_changed());
        result.merge(self.show_edit_status());
        result
    }

    /// Closes the neutral point picker; a spot still being read is dropped. Without the picker nothing happens.
    pub fn close_neutral_pick(&mut self) -> ChangeSet {
        let open = self.edit.session.as_mut().and_then(|session| session.picking.take());
        if open.is_none() {
            return ChangeSet::default();
        }
        let mut result = self.crop_changed();
        result.merge(self.show_edit_status());
        result
    }

    /// The look of the recipe and the size of the upright photo, while the picker is open and the screen shows a
    /// picture of that size: only then does a position on screen say where it lies on the photo.
    pub fn neutral_frame(&self) -> Option<(EditLook, (i32, i32))> {
        if !self.is_picking_neutral() || self.is_before_shown() {
            return None;
        }
        let look = self.placed_look(EditLook::of(&self.edit_recipe()?));
        let (width, height) = self.presenter.uncropped_size()?;
        let shown = (
            self.presenter.current_original_width(),
            self.presenter.current_original_height(),
        );
        (shown == look.size(width, height)).then_some((look, (width, height)))
    }

    /// The photo was clicked at `at` (fractions of the photo as it is shown) with the picker: the spot is read on a
    /// worker. Of several clicks the last one counts.
    pub fn pick_neutral(&mut self, photo: &str, folder_epoch: i64, at: PointD) -> ChangeSet {
        let inside = 0.0..=1.0;
        if !self.workspace_layout_on()
            || !self.takes_commands_for(photo, folder_epoch)
            || !inside.contains(&at.x)
            || !inside.contains(&at.y)
        {
            return ChangeSet::default();
        }
        let (Some((look, upright)), Some(base)) = (self.neutral_frame(), self.presenter.unedited_image()) else {
            return ChangeSet::default();
        };
        let (width, height) = look.size(upright.0, upright.1);
        let from = look.source_point(
            at.x * f64::from(width) - 0.5,
            at.y * f64::from(height) - 0.5,
            upright.0,
            upright.1,
        );
        let id = self.edit.take_id();
        let Some(picking) = self.edit.session.as_mut().and_then(|session| session.picking.as_mut()) else {
            return ChangeSet::default();
        };
        // What the sliders act on: with sensor values that is the sensor base, not the camera's preview.
        let raw = look.raw;
        picking.job = Some((id, raw));
        let values = BaseValues::of(&look);
        let sensor = self.presenter.sensor_source();
        let inbox = self.inbox.clone();
        self.runner.run(
            PICK_THREAD,
            Box::new(move || {
                let read = || {
                    let developed;
                    let pixels = if raw.is_on() {
                        developed = sensor.as_ref().and_then(|sensor| sensor.base(values));
                        developed.as_ref()
                    } else {
                        base.as_pixels()
                    };
                    pixels
                        .ok_or(NeutralError::Unreadable)
                        .and_then(|pixels| pick_white_balance(pixels, from, upright))
                };
                let result = catch_job(read, |_| Err(NeutralError::Unreadable));
                inbox.send(MainEvent::Edit(EditEvent::Picked { id, result }));
            }),
        );
        ChangeSet::default()
    }

    /// The spot was read. A grey one sets the white balance as one step and closes the picker; a refused one leaves it
    /// open for another click, as does a read made with sensor values that have changed since.
    fn on_neutral_picked(&mut self, id: u64, result: Result<WhiteBalance, NeutralError>) -> ChangeSet {
        let now = self.edit_recipe().map(|recipe| EditLook::of(&recipe).raw);
        let Some(picking) = self.edit.session.as_mut().and_then(|session| session.picking.as_mut()) else {
            return ChangeSet::default();
        };
        let Some((_, read_with)) = picking.job.filter(|&(job, _)| job == id) else {
            return ChangeSet::default();
        };
        picking.job = None;
        if now != Some(read_with) {
            return ChangeSet::default();
        }
        match result {
            Ok(balance) => {
                if !self.deferred.is_empty() {
                    return ChangeSet::default();
                }
                // Rust-only (multi-select): the running write of many photos must not be overtaken.
                if self.batch_edit_running() {
                    return self.show_operation_busy();
                }
                let mut changes = self.close_neutral_pick();
                if let Some(session) = self.edit.session.as_mut() {
                    session.set_param(EditParam::Temperature);
                }
                changes.merge(self.change_edit(Gesture::Step, move |_, recipe| with_white_balance(recipe, balance)));
                changes
            }
            Err(error) => {
                let refusal = match error {
                    NeutralError::TooDark => WorkspaceText::NeutralTooDark,
                    NeutralError::Clipped => WorkspaceText::NeutralClipped,
                    NeutralError::Outside | NeutralError::Unreadable => WorkspaceText::NeutralUnreadable,
                };
                let text = self.with_ctx(|ctx| workspace_texts::text_for(ctx.texts.code(), refusal));
                self.set_edit_status(text)
            }
        }
    }

    /// Auto on the `photo` and folder load the command was built for: the whole picture the sliders act on is measured
    /// on a worker, and the values are one history step. Refused like [`Self::edit_drag`], and while another Auto or a
    /// write of many photos runs.
    pub fn auto_adjust(&mut self, photo: &str, folder_epoch: i64, kind: AutoKind) -> ChangeSet {
        if !self.takes_commands_for(photo, folder_epoch) {
            return ChangeSet::default();
        }
        let measuring = self.edit.session.as_ref().is_some_and(|session| session.auto.is_some());
        if measuring || self.batch_edit_running() {
            return self.show_operation_busy();
        }
        // The guide tool shows the photo without the values an automatic upright sets.
        let mut result = match kind {
            AutoKind::Upright(_) => self.close_guided_upright(),
            AutoKind::Tone | AutoKind::Balance => ChangeSet::default(),
        };
        result.merge(self.interrupt_drag());
        let (Some(recipe), Some(base)) = (self.edit_recipe(), self.presenter.unedited_image()) else {
            return result;
        };
        let id = self.edit.take_id();
        let mut look = EditLook::of(&recipe);
        if matches!(kind, AutoKind::Upright(_)) {
            // The lens correction is undone on the edges, with the profile of the photo.
            look = self.placed_look(look);
        }
        let cancel = CancelToken::new();
        let Some(session) = self.edit.session.as_mut() else {
            return result;
        };
        session.auto = Some(AutoJob {
            id,
            recipe,
            cancel: cancel.clone(),
        });
        let sensor = self.presenter.sensor_source();
        let inbox = self.inbox.clone();
        self.runner.run(
            AUTO_THREAD,
            Box::new(move || {
                let measure = || -> Option<AutoFound> {
                    let developed;
                    let pixels = if look.raw.is_on() {
                        developed = sensor.as_ref().and_then(|sensor| sensor.base(BaseValues::of(&look)));
                        developed.as_ref()
                    } else {
                        base.as_pixels()
                    }?;
                    match kind {
                        AutoKind::Tone => auto_tone(pixels, &look, &cancel).ok().map(AutoFound::Tone),
                        AutoKind::Balance => auto_balance(pixels, &look, &cancel).ok().map(AutoFound::Balance),
                        AutoKind::Upright(mode) => Some(AutoFound::Upright(auto_upright(pixels, &look, mode, &cancel))),
                    }
                };
                let found = catch_job(measure, |_| None);
                inbox.send(MainEvent::Edit(EditEvent::AutoMeasured { id, found }));
            }),
        );
        // A slow measurement (sensor data, upright) must not look like a dead button.
        let text = self.with_ctx(|ctx| develop_texts::auto_measuring(ctx.texts.code()));
        result.merge(self.set_edit_status(text));
        result
    }

    /// The photo was measured. Dropped when it is not the recipe that was asked for any more (another photo has another
    /// session), and while a drag or a waiting key would be overtaken.
    fn on_auto_measured(&mut self, id: u64, found: Option<AutoFound>) -> ChangeSet {
        let Some(session) = self.edit.session.as_mut() else {
            return ChangeSet::default();
        };
        let Some(job) = session.auto.take_if(|job| job.id == id) else {
            return ChangeSet::default();
        };
        if self.edit_recipe().as_ref() != Some(&job.recipe) || self.is_edit_dragging() || !self.deferred.is_empty() {
            let text = self.with_ctx(|ctx| develop_texts::auto_discarded(ctx.texts.code()));
            return self.set_edit_status(text);
        }
        let refusal = match found {
            Some(AutoFound::Tone(tone)) => {
                return self.change_edit(Gesture::Step, move |_, recipe| with_auto_tone(recipe, tone));
            }
            Some(AutoFound::Balance(Some(balance))) => {
                return self.change_edit(Gesture::Step, move |_, recipe| with_white_balance(recipe, balance));
            }
            Some(AutoFound::Upright(Ok(found))) => {
                // The guide tool may have been opened while the photo was measured.
                let mut result = self.close_guided_upright();
                result.merge(self.change_held(
                    Gesture::Step,
                    Held::Look(LookField::PerspVertical),
                    move |_, recipe| with_upright(recipe, found),
                ));
                return result;
            }
            Some(AutoFound::Upright(Err(error))) => return self.show_upright_refusal(error),
            Some(AutoFound::Balance(None)) => WorkspaceText::AutoNoGrey,
            None => WorkspaceText::AutoUnreadable,
        };
        let text = self.with_ctx(|ctx| workspace_texts::text_for(ctx.texts.code(), refusal));
        self.set_edit_status(text)
    }

    /// The unedited photo is on screen, turned as the edit turns it.
    pub fn is_before_shown(&self) -> bool {
        !self.is_cropping() && !self.is_guiding() && self.presenter.display_look().is_some()
    }

    /// Before/After: the unedited photo, or the edited one again.
    pub fn toggle_before_after(&mut self) -> ChangeSet {
        self.set_before_after(!self.is_before_shown())
    }

    /// Shows the unedited photo (`before`) or the edited one. Only the screen changes: the recipe, its save and an
    /// export keep the edit. The unedited one needs edit mode with its recipe read.
    pub fn set_before_after(&mut self, before: bool) -> ChangeSet {
        if before == self.is_before_shown() {
            return ChangeSet::default();
        }
        let mut before_changes = ChangeSet::default();
        let changes = if before {
            if self.is_closed || !self.deferred.is_empty() || self.edit_recipe().is_none() {
                return ChangeSet::default();
            }
            // The frame would lie on a photo without its edit.
            before_changes = self.close_crop();
            before_changes.merge(self.close_guided_upright());
            if self.is_masking() {
                before_changes.merge(self.interrupt_mask_drag());
                self.forget_spot_searches();
                self.cancel_blemish_job();
            } else {
                self.edit_drag_end();
            }
            let look = self.edit_recipe().map(|recipe| before_look(&recipe));
            self.presenter.set_display_look(look)
        } else {
            self.presenter.set_display_look(None)
        };
        let mut result = before_changes;
        if !changes.is_empty() {
            result.merge(self.finish_presenter_call(changes));
        }
        if before {
            // No single photo on screen: nothing was set.
            if !self.is_before_shown() {
                return result;
            }
            result.merge(self.show_before_status());
        } else {
            result.merge(self.show_edit_status());
        }
        self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
        result.metadata = true;
        result.workspace = self.workspace_layout_on();
        result
    }

    /// Makes `param` the chosen one of the session on `photo`; false when a command for that photo is refused.
    fn choose_param(&mut self, photo: &str, folder_epoch: i64, param: EditParam) -> bool {
        if !self.takes_commands_for(photo, folder_epoch) {
            return false;
        }
        let Some(session) = self.edit.session.as_mut() else {
            return false;
        };
        // The mark leaves the slider row.
        if session.look.is_some() {
            self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
        }
        session.set_param(param);
        true
    }

    /// A panel's command for `photo` and that folder load is not refused.
    pub(super) fn takes_commands_for(&self, photo: &str, folder_epoch: i64) -> bool {
        !self.is_closed
            && folder_epoch == self.folder_load_epoch
            && self.deferred.is_empty()
            && self
                .edit
                .session
                .as_ref()
                .is_some_and(|session| session.handle.is_some() && eq_ignore_case(&session.photo, photo))
    }

    /// Opens the drag of `held`, ending one of something else. No save delay runs during it.
    fn begin_drag(&mut self, held: Held) {
        let Some(session) = self.edit.session.as_ref() else {
            return;
        };
        if session.drag.as_ref().is_some_and(|drag| drag.held != held) {
            self.end_drag();
        }
        let Some(session) = self.edit.session.as_mut() else {
            return;
        };
        if session.drag.is_none()
            && let Some(handle) = &session.handle
        {
            session.drag = Some(Drag {
                held,
                start: handle.recipe.clone(),
            });
            session.stop_timer();
        }
    }

    /// Closes an open drag into one history step; false without one.
    fn end_drag(&mut self) -> bool {
        let Some(session) = self.edit.session.as_mut() else {
            return false;
        };
        let Some(drag) = session.drag.take() else {
            return false;
        };
        if let Some(handle) = session.handle.clone() {
            self.edit.push_step(handle.fingerprint, drag.start, handle.recipe);
        }
        self.presenter.set_edit_dragging(false);
        true
    }

    /// A key or a button closes an open drag as its own step. The press still held is stale from then on, as after
    /// [`Self::edit_drag_cancel`]: its next move or its release would undo what the key did. Without a drag nothing
    /// happens.
    pub(super) fn interrupt_drag(&mut self) -> ChangeSet {
        if self.edit.session.as_ref().is_none_or(|session| session.drag.is_none()) {
            return ChangeSet::default();
        }
        let mut result = self.edit_drag_end();
        self.retire_press();
        result.metadata = true;
        result.workspace = self.workspace_layout_on();
        result
    }

    /// The press held now is stale: the panels take a new number.
    pub(super) fn retire_press(&mut self) {
        self.retire_selection_press();
        if let Some(session) = self.edit.session.as_mut() {
            session.area_gesture = session.gesture;
        }
    }

    /// As [`Self::retire_press`], but a press on the photo in the spot tool stays: for a change of the selection that
    /// the user's hand did not make.
    pub(super) fn retire_selection_press(&mut self) {
        let id = self.edit.take_id();
        if let Some(session) = self.edit.session.as_mut() {
            session.gesture = id;
        }
        // The panel is rebuilt under the new number, also when the key changes no value.
        self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
    }

    /// Queues a changed recipe for saving now, and the ones whose save failed again.
    pub fn flush_edit(&mut self) {
        // A drag cut short (photo, folder or window left) keeps its last value, on the photo it began on.
        // The crop frame moves by the way from the press: what is left of that press would add it again.
        let curve = matches!(self.held_by_drag(), Some(Held::Curve { .. }));
        let drag_ended = self.end_drag();
        if drag_ended && (curve || self.is_cropping() || self.is_masking()) {
            self.retire_press();
        }
        // Before the change of the session: a newer recipe of the same photo replaces the failed one.
        for save in std::mem::take(&mut self.edit.failed) {
            self.edit.queue.push(save);
        }
        if let Some(session) = self.edit.session.as_mut() {
            session.stop_timer();
            if session.dirty
                && let Some(handle) = session.handle.clone()
            {
                session.dirty = false;
                self.edit.queue.push(PendingSave {
                    photo: session.photo.clone(),
                    handle,
                });
            }
        }
        self.start_next_save();
        // No save delay is left to end in the full render that the drag held back.
        if drag_ended {
            self.presenter.edit_settled();
        }
    }

    /// A render measured the camera match of the photo in edit mode: the recipe holds it from now on. No history step
    /// and no new render, as the picture on screen was made with it.
    pub(super) fn adopt_camera_match(&mut self) -> ChangeSet {
        if !self.deferred.is_empty() || self.batch_edit_running() {
            return ChangeSet::default();
        }
        let Some(session) = self.edit.session.as_mut() else {
            return ChangeSet::default();
        };
        let Some(handle) = session.handle.as_mut() else {
            return ChangeSet::default();
        };
        if !handle.recipe.raw.needs_camera_match() {
            return ChangeSet::default();
        }
        let Some(found) = self.presenter.camera_match(&session.photo) else {
            return ChangeSet::default();
        };
        handle.recipe.raw.base_exposure = Some(found);
        let dragging = session.drag.is_some();
        if let Some(drag) = session.drag.as_mut()
            && drag.start.raw.needs_camera_match()
        {
            drag.start.raw.base_exposure = Some(found);
        }
        session.dirty = true;
        self.edit
            .history
            .fill_camera_match(&session.photo, handle.fingerprint, found);
        self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
        if !dragging {
            self.restart_edit_timer();
        }
        ChangeSet {
            metadata: true,
            ..ChangeSet::default()
        }
    }

    fn change_edit(&mut self, gesture: Gesture, change: impl FnOnce(EditParam, EditRecipe) -> EditRecipe) -> ChangeSet {
        let Some(param) = self.edit_param() else {
            return ChangeSet::default();
        };
        self.change_held(gesture, Held::Param(param), change)
    }

    /// Changes the recipe; a [`Gesture::Drag`] is one of `held`.
    pub(super) fn change_held(
        &mut self,
        gesture: Gesture,
        held: Held,
        change: impl FnOnce(EditParam, EditRecipe) -> EditRecipe,
    ) -> ChangeSet {
        if !self.deferred.is_empty() || self.edit_recipe().is_none() {
            return ChangeSet::default();
        }
        // Rust-only (multi-select): the running write of many photos must not be overtaken.
        if self.batch_edit_running() {
            return self.show_operation_busy();
        }
        // Another control is used: the point of the graph takes no key any more. The graph is redrawn without its mark,
        // also when the recipe and the status line stay the same.
        let mut result = if !matches!(held, Held::Curve { .. }) && self.drop_curve_selection() {
            self.crop_changed()
        } else {
            ChangeSet::default()
        };
        match gesture {
            Gesture::Step | Gesture::Notch(_) => result.merge(self.interrupt_drag()),
            Gesture::Drag => self.begin_drag(held),
        }
        let Some(session) = self.edit.session.as_mut() else {
            return result;
        };
        let param = session.param;
        let Some(handle) = session.handle.as_mut() else {
            return result;
        };
        let before = handle.recipe.clone();
        // Every move of a drag starts from the recipe it began with: a value passed on the way (a crop that keeps the
        // whole photo is dropped, its offsets with it) takes nothing along.
        let from = session
            .drag
            .as_ref()
            .map_or_else(|| before.clone(), |drag| drag.start.clone());
        // Before the comparison and the step: the history holds the recipes that are shown.
        let recipe = with_grain_seed(change(param, from), handle.fingerprint);
        if recipe == before {
            result.merge(self.show_edit_status());
            return result;
        }
        let of = handle.fingerprint;
        match gesture {
            Gesture::Step => self.edit.push_step(of, before, recipe.clone()),
            Gesture::Notch(spot) => self.edit.push_notch(of, before, recipe.clone(), spot),
            Gesture::Drag => {}
        }
        result.merge(self.apply_recipe(recipe));
        result
    }

    /// A change the user's hand did not make (a spot whose source arrived) while a drag is open: a history step of its
    /// own, before the one of the drag, which goes on from the recipe with the change in it. Nothing without a drag.
    pub(super) fn change_beneath_drag(&mut self, change: impl Fn(EditRecipe) -> EditRecipe) -> ChangeSet {
        if !self.deferred.is_empty() {
            return ChangeSet::default();
        }
        if self.batch_edit_running() {
            return self.show_operation_busy();
        }
        let Some(session) = self.edit.session.as_mut() else {
            return ChangeSet::default();
        };
        let (Some(handle), Some(drag)) = (session.handle.as_ref(), session.drag.as_mut()) else {
            return ChangeSet::default();
        };
        let of = handle.fingerprint;
        let recipe = with_grain_seed(change(handle.recipe.clone()), of);
        let start = with_grain_seed(change(drag.start.clone()), of);
        let before = std::mem::replace(&mut drag.start, start.clone());
        self.edit.push_step(of, before, start);
        self.apply_recipe(recipe)
    }

    /// Takes back the last edit step of the photo (Ctrl+Z in Develop). Only edits: the file undo is never reached from
    /// here. Nothing happens without a recipe on screen. In the Remove tool the painting goes first, stroke by stroke.
    pub fn edit_undo(&mut self) -> ChangeSet {
        if !self.deferred.is_empty() {
            return ChangeSet::default();
        }
        if let Some(changes) = self.undo_painted_stroke() {
            return changes;
        }
        self.forget_undone_strokes();
        let Some(session) = self.edit.session.as_ref() else {
            return ChangeSet::default();
        };
        let Some(handle) = session.handle.clone() else {
            return ChangeSet::default();
        };
        let photo = session.photo.clone();
        // Ctrl+Z in mid-drag takes that drag back.
        let mut result = self.interrupt_drag();
        result.merge(
            match self.edit.history.undo(&photo, handle.fingerprint, &handle.recipe) {
                Some(before) => self.show_state(before),
                // The unedited photo stays on screen, and so does the line that says it.
                None if self.is_before_shown() => self.show_before_status(),
                None => {
                    // Classic: Ctrl+Z stays with the edit here, so the line says how to reach the file undo.
                    let classic = !self.workspace_layout_on();
                    let text = self.with_ctx(|ctx| {
                        if classic {
                            cull_texts::nothing_to_undo_classic(ctx.texts.code())
                        } else {
                            workspace_texts::text_for(ctx.texts.code(), WorkspaceText::NothingToUndo)
                        }
                    });
                    self.set_edit_status(text)
                }
            },
        );
        result
    }

    /// The states of the photo in edit mode, oldest first, and the index of the current one; `None` without a step. A
    /// drag is no step until it ends: during one these are the states from before it.
    pub fn edit_history(&self) -> Option<(&[EditRecipe], usize)> {
        let session = self.edit.session.as_ref()?;
        let handle = session.handle.as_ref()?;
        let current = session.drag.as_ref().map_or(&handle.recipe, |drag| &drag.start);
        self.edit.history.view(&session.photo, handle.fingerprint, current)
    }

    /// Changes whenever [`Self::edit_history`] does; 0 while it answers `None`.
    pub(super) fn edit_history_stamp(&self) -> u64 {
        let Some(session) = self.edit.session.as_ref() else {
            return 0;
        };
        let Some(handle) = session.handle.as_ref() else {
            return 0;
        };
        let current = session.drag.as_ref().map_or(&handle.recipe, |drag| &drag.start);
        self.edit.history.stamp(&session.photo, handle.fingerprint, current)
    }

    /// Brings back the step the last undo or jump left (Ctrl+Y in Develop). Like [`Self::edit_undo`] it changes edits
    /// only. A drag open at the time becomes a step of its own first, so nothing is left to redo after a changed one.
    pub fn edit_redo(&mut self) -> ChangeSet {
        if !self.deferred.is_empty() {
            return ChangeSet::default();
        }
        if let Some(changes) = self.redo_painted_stroke() {
            return changes;
        }
        let Some(session) = self.edit.session.as_ref() else {
            return ChangeSet::default();
        };
        let Some(handle) = session.handle.clone() else {
            return ChangeSet::default();
        };
        let photo = session.photo.clone();
        let mut result = self.interrupt_drag();
        result.merge(
            match self.edit.history.redo(&photo, handle.fingerprint, &handle.recipe) {
                Some(after) => self.show_state(after),
                None if self.is_before_shown() => self.show_before_status(),
                None => {
                    let text =
                        self.with_ctx(|ctx| workspace_texts::text_for(ctx.texts.code(), WorkspaceText::NothingToRedo));
                    self.set_edit_status(text)
                }
            },
        );
        result
    }

    /// Shows the state `state` of [`Self::edit_history`] on the `photo` and folder load the row was built from, without
    /// adding a step. `expected` is the recipe that row showed: an old row is refused. A drag open at the time ends.
    pub fn edit_jump(&mut self, photo: &str, folder_epoch: i64, state: usize, expected: EditRecipe) -> ChangeSet {
        if self.is_closed || folder_epoch != self.folder_load_epoch || !self.deferred.is_empty() {
            return ChangeSet::default();
        }
        let Some((photo, handle)) = self
            .edit
            .session
            .as_ref()
            .filter(|session| eq_ignore_case(&session.photo, photo))
            .and_then(|session| session.handle.clone().map(|handle| (session.photo.clone(), handle)))
        else {
            return ChangeSet::default();
        };
        let dragging = self.is_edit_dragging();
        // The current state is no change, except that a drag is still away from it.
        let jumps = self
            .edit_history()
            .is_some_and(|(states, at)| states.get(state) == Some(&expected) && (dragging || at != state));
        if !jumps {
            return ChangeSet::default();
        }
        let mut result = self.interrupt_drag();
        // The drag as it was left, when it had moved.
        let current = self.edit_recipe().unwrap_or(handle.recipe);
        match self
            .edit
            .history
            .jump(&photo, handle.fingerprint, &current, state, &expected)
        {
            Some(recipe) if recipe != current => result.merge(self.show_state(recipe)),
            // The same values at another place of the list: only the mark moves.
            Some(_) => {
                self.keep_crop_on_escape();
                result.metadata = true;
                result.workspace |= self.workspace_layout_on();
            }
            None => {}
        }
        result
    }

    /// Shows a recipe of the history.
    fn show_state(&mut self, recipe: EditRecipe) -> ChangeSet {
        self.forget_fresh_mask();
        self.forget_noise_note();
        let result = self.apply_recipe(recipe);
        self.keep_crop_on_escape();
        result
    }

    /// The crop frame is over `crop`, at the current place of the history.
    fn remember_crop(&mut self, crop: Option<CropRecipe>) {
        let known = self.edit_history().map_or(0, |(states, _)| states.len() - 1);
        if let Some(session) = self.edit.session.as_mut() {
            session.frame.set(None);
            session.cropping = Some(OpenCrop {
                base: crop,
                back: crop,
                known: Some(known),
            });
        }
    }

    /// After a move in the history, Esc of an open crop frame keeps the crop walked to when that state is older than
    /// the frame's own changes: another crop would be a new step there and drop the later ones. A state made under the
    /// frame is cancelled with it.
    fn keep_crop_on_escape(&mut self) {
        let Some((at, crop)) = self.edit_history().map(|(states, at)| (at, states[at].crop)) else {
            return;
        };
        if let Some(open) = self.edit.session.as_mut().and_then(|session| session.cropping.as_mut()) {
            open.back = if open.known.is_some_and(|known| at <= known) {
                crop
            } else {
                open.base
            };
        }
    }

    /// Shows `recipe` on the photo of the session and, outside a drag, starts its save delay.
    fn apply_recipe(&mut self, recipe: EditRecipe) -> ChangeSet {
        // A step of the graph selects its point again afterwards; any other step leaves none selected.
        self.drop_curve_selection();
        let Some(session) = self.edit.session.as_mut() else {
            return ChangeSet::default();
        };
        let Some(handle) = session.handle.as_mut() else {
            return ChangeSet::default();
        };
        // The proposals are places on the picture as it was.
        let removals = |recipe: &EditRecipe| recipe.locals.as_deref().map(|locals| locals.removals.clone());
        if handle.recipe.geometry != recipe.geometry
            || handle.recipe.crop != recipe.crop
            || removals(&handle.recipe).unwrap_or_default() != removals(&recipe).unwrap_or_default()
        {
            session.blemishes = Blemishes::default();
        }
        self.edit.recent.note(
            self.folder_load_epoch,
            &session.photo,
            &mut session.recent_base,
            &handle.recipe,
            &recipe,
        );
        handle.recipe = recipe.clone();
        session.dirty = true;
        let dragging = session.drag.is_some();
        let photo = session.photo.clone();
        // Rust-only (multi-select, D17): an edit has no Library Undo.
        self.drop_batch_undos();
        self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
        // A change is shown: Before/After ends. A tool on the photo keeps its own look.
        let screen = self.tool_look(&recipe);
        if dragging {
            self.presenter.set_edit_dragging(true);
        }
        let mut changes = self.presenter.set_display_look(screen);
        changes |= self.presenter.edit_preview(&photo, EditLook::of(&recipe));
        // After the look is set: what is rendered in full is the latest one.
        if !dragging {
            self.presenter.set_edit_dragging(false);
        }
        let mut result = self.finish_presenter_call(changes);
        result.merge(self.cancel_lost_remake(&recipe));
        // The panel repaints, also when the status line of the chosen parameter reads the same.
        result.metadata = true;
        if !dragging {
            self.restart_edit_timer();
        }
        result.merge(self.show_edit_status());
        result
    }

    fn restart_edit_timer(&mut self) {
        let id = self.edit.take_id();
        let Some(session) = self.edit.session.as_mut() else {
            return;
        };
        session.stop_timer();
        let cancel = CancelToken::new();
        session.timer = Some((id, cancel.clone()));
        let delay = Arc::clone(&self.edit.delay);
        let inbox = self.inbox.clone();
        self.runner.run(
            DELAY_THREAD,
            Box::new(move || {
                if delay(EDIT_SAVE_DELAY, &cancel) {
                    inbox.send(MainEvent::Edit(EditEvent::DelayElapsed { id }));
                }
            }),
        );
    }

    /// Rust-only (D16): tells the presenter whether Develop is open. The quick edit of the Classic layout is not it.
    pub(super) fn sync_develop_detail(&mut self) -> ChangeSet {
        let open = self.is_edit_mode() && self.workspace_layout_on();
        let changes = self.presenter.set_develop_open(open);
        if changes.is_empty() {
            ChangeSet::default()
        } else {
            self.finish_presenter_call(changes)
        }
    }

    /// Edit mode on `photo`: with the recipe still waiting to be saved when there is one, else read on a worker.
    fn open_edit_session(&mut self, photo: String, param: EditParam, mix_axis: MixAxis) -> ChangeSet {
        // Rust-only (W4): edit mode is the Develop module, not the grid.
        self.workspace.grid = false;
        // Rust-only (W9): another session; a recipe that still waits to be saved is there with no event to say so.
        self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
        let open_id = self.edit.take_id();
        let handle = self.edit.queue.latest(&photo).or_else(|| {
            self.edit
                .failed
                .iter()
                .find(|save| eq_ignore_case(&save.photo, &photo))
                .map(|save| save.handle.clone())
        });
        let known = handle.is_some();
        if !known {
            self.read_edit(open_id, photo.clone());
        }
        let mut session = Session {
            photo,
            param,
            look: None,
            mix_axis,
            grade_tab: GradeRange::default(),
            curve_channel: CurveChannel::All,
            curve_selected: None,
            open_id,
            handle,
            dirty: false,
            keep_status: false,
            timer: None,
            drag: None,
            cropping: None,
            masking: None,
            spot_searches: Vec::new(),
            blemishes: Blemishes::default(),
            range: RangeState::default(),
            picking: None,
            auto: None,
            guides: Guides::default(),
            recent_base: None,
            frame: Cell::new(None),
            gesture: open_id,
            area_gesture: open_id,
        };
        session.set_param(param);
        self.edit.session = Some(session);
        let mut result = if known {
            self.show_edit_status()
        } else {
            // The panel of the photo left behind goes away.
            ChangeSet {
                metadata: true,
                ..ChangeSet::default()
            }
        };
        result.merge(self.sync_develop_detail());
        result.workspace = self.workspace_layout_on();
        result
    }

    /// Connects the recipe store of edit mode.
    pub(super) fn set_edit_source(&mut self, source: Arc<dyn EditSource>) {
        self.edit.source = Some(Arc::clone(&source));
        let inbox = self.inbox.clone();
        let runner = Arc::clone(&self.runner);
        self.edit.opens = Some(LatestJob::new(
            OPEN_THREAD,
            runner,
            move |(id, photo): (u64, String), _, _| {
                let result = catch_job(|| source.open(&photo), Err);
                inbox.send(MainEvent::Edit(EditEvent::Opened { id, result }));
            },
        ));
    }

    /// Asks for the recipe of `photo`. A request still waiting is dropped and never answers: every request is for the
    /// one session, which takes only the answer with its latest id.
    fn read_edit(&self, id: u64, photo: String) {
        if let Some(opens) = &self.edit.opens {
            opens.submit((id, photo));
        }
    }

    fn start_next_save(&mut self) {
        let Some(source) = self.edit.source.clone() else {
            return;
        };
        let Some(save) = self.edit.queue.start() else {
            return;
        };
        let inbox = self.inbox.clone();
        self.runner.run(
            SAVE_THREAD,
            Box::new(move || {
                let result = catch_job(
                    || source.save(&save.photo, &save.handle),
                    |text| Err(StoreError::Io(std::io::Error::other(text))),
                );
                inbox.send(MainEvent::Edit(EditEvent::Saved { result }));
            }),
        );
    }

    /// The line that says the unedited photo is on screen.
    fn show_before_status(&mut self) -> ChangeSet {
        let text = self.with_ctx(|ctx| workspace_texts::text_for(ctx.texts.code(), WorkspaceText::BeforeShown));
        self.set_edit_status(text)
    }

    /// The chosen parameter and its value; during Before/After the Before line stays instead.
    pub(super) fn show_edit_status(&mut self) -> ChangeSet {
        let Some(session) = self.edit.session.as_ref() else {
            return ChangeSet::default();
        };
        let Some(handle) = &session.handle else {
            return ChangeSet::default();
        };
        let masking = session.masking.is_some();
        let points = points_percent(session.param, &handle.recipe).filter(|_| session.look.is_none());
        let look = session.look.map(|field| LookText::EditStatus {
            field,
            value: field.value(&handle.recipe),
        });
        let text = FeatureText::EditValue {
            param: session.param,
            value: session.param.value(&handle.recipe),
        };
        if self.is_before_shown() {
            let mut result = self.show_before_status();
            // The status line may read the same while another parameter is chosen: the panel repaints.
            result.metadata = true;
            return result;
        }
        // The preview on screen must not pass for the developed photo, whatever tool is open.
        if let Some(state @ (RawState::Developing | RawState::Failed(_))) = self.presenter.raw_state() {
            return self.show_raw_state(&state);
        }
        if self.is_guiding() {
            let text = self.guide_status();
            return self.set_edit_status(text);
        }
        if session.picking.is_some() {
            let text = self.with_ctx(|ctx| workspace_texts::text_for(ctx.texts.code(), WorkspaceText::PickNeutralHint));
            return self.set_edit_status(text);
        }
        // The chosen parameter of the photo is not what the mask tool changes.
        if masking {
            return match self.range_status() {
                Some(text) => {
                    let text = self.with_ctx(|ctx| range_texts::text_for(ctx.texts.code(), text));
                    self.set_edit_status(text)
                }
                None => self.clear_edit_status(),
            };
        }
        let text = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            match (look, points) {
                (Some(look), _) => look_texts::text_for(code, look),
                (None, Some(percent)) => curve_texts::text_for(code, CurveText::PointsStatus { percent }),
                (None, None) => text_for(code, text),
            }
        });
        self.set_edit_status(text)
    }

    /// A status line of edit mode: cleared again when the mode is left.
    pub(super) fn set_edit_status(&mut self, text: String) -> ChangeSet {
        self.edit.shown_status.clone_from(&text);
        self.set_status_text(&text)
    }

    /// The status line is still the one edit mode wrote, and it reads `text`.
    pub(super) fn shows_edit_line(&self, text: &str) -> bool {
        self.edit.shown_status == text && self.event_status.text == text
    }

    pub(super) fn clear_edit_status(&mut self) -> ChangeSet {
        let shown = std::mem::take(&mut self.edit.shown_status);
        if shown.is_empty() || self.event_status.text != shown {
            return ChangeSet::default();
        }
        self.set_status_text("")
    }

    /// Closes edit mode; a changed recipe is queued for saving.
    pub(super) fn leave_edit_mode(&mut self) -> ChangeSet {
        // Also without the mode: a failed save is tried again when the folder or the window is left.
        self.flush_edit();
        if self.edit.session.take().is_none() {
            return ChangeSet::default();
        }
        self.ai_photo_left();
        // Before/After belongs to the mode. After the session is gone: the presenter call syncs edit mode again.
        let changes = self.presenter.set_display_look(None);
        let shown = if changes.is_empty() {
            ChangeSet::default()
        } else {
            self.finish_presenter_call(changes)
        };
        // The save delay may not have run: a full-resolution image on screen would keep showing the preview's edit.
        self.presenter.edit_settled();
        let mut result = shown;
        result.merge(self.sync_develop_detail());
        result.merge(self.clear_edit_status());
        result.merge(self.sync_raw_notice());
        // The panel goes away.
        result.metadata = true;
        result.workspace = self.workspace_layout_on();
        self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
        result
    }

    /// Edit mode follows the photo on screen and closes when there is none or several.
    pub(super) fn sync_edit_mode(&mut self) -> ChangeSet {
        let Some(session) = self.edit.session.as_ref() else {
            return ChangeSet::default();
        };
        let shown = self
            .presenter
            .current_presented_path()
            .filter(|path| !self.presenter.multi_view_visible() && !is_video_path(path));
        let Some(shown) = shown else {
            return self.leave_edit_mode();
        };
        if eq_ignore_case(&session.photo, shown) {
            // The picture on screen may be another one now.
            return self.sync_range_map();
        }
        let (photo, param, mix_axis) = (shown.to_owned(), session.param, session.mix_axis);
        let curve_channel = session.curve_channel;
        let grade_tab = session.grade_tab;
        let look = session.look;
        let mut result = self.leave_edit_mode();
        result.merge(self.open_edit_session(photo, param, mix_axis));
        if let Some(session) = self.edit.session.as_mut() {
            session.curve_channel = curve_channel;
            session.grade_tab = grade_tab;
            session.look = look;
        }
        result
    }

    pub(super) fn handle_edit_event(&mut self, event: EditEvent) -> ChangeSet {
        match event {
            EditEvent::Opened { id, result } => self.on_edit_opened(id, result),
            EditEvent::SettingsFrame {
                id,
                folder_epoch,
                photo,
                recipe,
                frame,
            } => self.on_settings_frame(id, folder_epoch, photo, *recipe, frame),
            EditEvent::DelayElapsed { id } => {
                let current = self
                    .edit
                    .session
                    .as_ref()
                    .and_then(|session| session.timer.as_ref())
                    .is_some_and(|(running, _)| *running == id);
                if current {
                    self.flush_edit();
                    self.presenter.edit_settled();
                }
                ChangeSet::default()
            }
            EditEvent::Saved { result } => self.on_edit_saved(result),
            EditEvent::SpotFound { id, source } => self.on_spot_found(id, source),
            EditEvent::BlemishesFound { id, found } => self.on_blemishes_found(id, found),
            EditEvent::BlemishSources { id, sources } => self.on_blemish_sources(id, sources),
            EditEvent::Picked { id, result } => self.on_neutral_picked(id, result),
            EditEvent::AutoMeasured { id, found } => self.on_auto_measured(id, found),
            EditEvent::RangeMapped { id, result } => self.on_range_mapped(id, result),
            EditEvent::Presets { saved, list } => self.on_presets_done(saved, list),
            EditEvent::CameraProfileStored {
                photo,
                folder_epoch,
                result,
            } => self.on_camera_profile_stored(&photo, folder_epoch, result),
        }
    }

    fn on_edit_opened(&mut self, id: u64, result: Result<EditHandle, String>) -> ChangeSet {
        let Some(session) = self.edit.session.as_mut() else {
            return ChangeSet::default();
        };
        if session.open_id != id || session.handle.is_some() {
            return ChangeSet::default();
        }
        match result {
            Ok(handle) => {
                self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
                session.handle = Some(handle.clone());
                let keep_status = std::mem::take(&mut session.keep_status);
                let photo = session.photo.clone();
                // A mask tool left open over a reread has another list now.
                self.forget_fresh_mask();
                // The recipe may be newer than what is shown (saved by another window, or for a copy of the picture).
                let changes = self.presenter.edit_opened(&photo, EditLook::of(&handle.recipe));
                let mut result = self.finish_presenter_call(changes);
                result.merge(self.cancel_lost_remake(&handle.recipe));
                // The photo was read anew under the crop frame.
                if self.is_cropping() {
                    self.remember_crop(handle.recipe.crop);
                    let screen = self.tool_look(&handle.recipe);
                    result.merge(self.show_look(screen));
                } else if self.is_guiding() {
                    let screen = self.tool_look(&handle.recipe);
                    result.merge(self.show_look(screen));
                } else if self.is_before_shown() {
                    result.merge(self.show_look(Some(before_look(&handle.recipe))));
                }
                // The panel shows the values that were read, also when the status line reads the same.
                result.metadata = true;
                if !keep_status {
                    result.merge(self.show_edit_status());
                }
                result
            }
            Err(detail) => {
                let photo = session.photo.clone();
                if detail == LOCALS_LOST && self.offer_to_drop_locals(id, &photo) {
                    return ChangeSet::default();
                }
                self.edit.session = None;
                // Rust-only (W9): edit mode closed, so the panels of the session are read again.
                self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
                let restored = self.presenter.set_display_look(None);
                let file = get_file_name(&photo);
                let text = self
                    .with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::EditUnavailable { file, detail: &detail }));
                self.log.error(&text, None);
                let mut result = if restored.is_empty() {
                    ChangeSet::default()
                } else {
                    self.finish_presenter_call(restored)
                };
                // Develop closed without `leave_edit_mode`.
                result.merge(self.sync_develop_detail());
                result.merge(self.set_failure_status(&text));
                result
            }
        }
    }

    /// The masks of `photo` are lost, so it cannot be edited: asks to drop them and then reads the recipe again for the
    /// session `id`. `false`: the failed read is to be reported.
    fn offer_to_drop_locals(&mut self, id: u64, photo: &str) -> bool {
        if self.is_closed || self.close_deferred.get() {
            return false;
        }
        let Some(source) = self.edit.source.clone() else {
            return false;
        };
        let file = get_file_name(photo);
        let (title, question) = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            (
                workspace_texts::drop_locals_title(code),
                workspace_texts::drop_locals_question(code, file),
            )
        });
        let agreed = self.dialog_service.show_confirmation(&title, &question);
        // The dialog ran a nested loop.
        let waiting = self
            .edit
            .session
            .as_ref()
            .is_some_and(|session| session.open_id == id && session.handle.is_none());
        if !waiting || !agreed {
            return !waiting;
        }
        let (inbox, photo) = (self.inbox.clone(), photo.to_owned());
        self.runner.run(
            OPEN_THREAD,
            Box::new(move || {
                let read = || {
                    source
                        .drop_locals(&photo)
                        .map_err(|error| error.to_string())
                        .and_then(|()| source.open(&photo))
                };
                let result = catch_job(read, Err);
                inbox.send(MainEvent::Edit(EditEvent::Opened { id, result }));
            }),
        );
        true
    }

    fn on_edit_saved(&mut self, result: Result<(), StoreError>) -> ChangeSet {
        let Some(done) = self.edit.queue.finish() else {
            return ChangeSet::default();
        };
        let changed = matches!(&result, Err(error) if is_photo_changed(error));
        if changed {
            self.reread_edit(&done.photo);
        }
        if result.is_ok() {
            self.refresh_edit(&done.photo);
        }
        let newer = self.edit.queue.has(&done.photo)
            || self
                .edit
                .session
                .as_ref()
                .is_some_and(|session| session.dirty && eq_ignore_case(&session.photo, &done.photo));
        // Kept to be tried again, and still shown. Not for another picture, and not while a window close waits: that
        // one reports it and goes on.
        if !newer && result.is_err() && !changed && !self.close_deferred.get() {
            self.edit.failed.push(done.clone());
        } else if !newer {
            self.presenter.edit_saved(&done.photo, result.is_ok());
            self.stored_edits_changed();
        }
        let mut changes = ChangeSet::default();
        if let Err(error) = result {
            let file = get_file_name(&done.photo);
            let detail = self.store_error_text(&error);
            let text =
                self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::EditNotSaved { file, detail: &detail }));
            self.log.error(&text, None);
            changes.merge(self.set_failure_status(&text));
            if self.close_deferred.get() {
                self.close_failures.push(text);
            }
        }
        self.start_next_save();
        // A list of versions waits for the save of its photo.
        self.start_version_job();
        // Before anything can release a gate: a waiting close must not run under the dialog.
        self.show_close_failures();
        self.release_idle_waiters();
        changes
    }

    /// Why a write of the edits failed, for the user.
    pub(super) fn store_error_text(&self, error: &StoreError) -> String {
        if is_noise_picture_gone(error) {
            return self.with_ctx(|ctx| workspace_texts::noise_picture_gone(ctx.texts.code()));
        }
        self.store_detail(&error.to_string(), "edits.json")
    }

    /// The text of a store error in the UI language, with what to do about it.
    pub(super) fn store_detail(&self, detail: &str, file: &str) -> String {
        self.with_ctx(|ctx| store_texts::detail(ctx.texts.code(), detail, file))
    }

    /// Asks for a name and queues the save of `values` under it.
    fn save_preset_as(&mut self, values: PresetValues) -> ChangeSet {
        if self.edit.preset_store.is_none() {
            return ChangeSet::default();
        }
        let (title, label) = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            (
                text_for(code, FeatureText::SavePresetTitle),
                text_for(code, FeatureText::PresetNameLabel),
            )
        });
        let Some(typed) = self.dialog_service.prompt_text(&title, &label, "") else {
            return ChangeSet::default();
        };
        let Some(name) = preset_name(&typed) else {
            let text = self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::PresetNameInvalid));
            return self.set_failure_status(&text);
        };
        self.queue_preset_job(PresetJob::Save {
            name,
            values,
            replacing: None,
        });
        ChangeSet::default()
    }

    /// Asks, then queues the values of the photo as the new values of `preset`. Refused by the store (and asked again)
    /// when the preset changed meanwhile.
    fn update_preset(&mut self, preset: &Preset) -> ChangeSet {
        if self.edit.preset_store.is_none() {
            return ChangeSet::default();
        }
        let Some(recipe) = self.edit_recipe() else {
            return ChangeSet::default();
        };
        let values = PresetValues::of(&recipe);
        let (title, question) = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            (
                develop_texts::manage_presets(code),
                develop_texts::update_question(code, &preset.name),
            )
        });
        if self.dialog_service.show_confirmation(&title, &question) {
            self.queue_preset_job(PresetJob::Save {
                name: preset.name.clone(),
                values,
                replacing: Some(Box::new(preset.clone())),
            });
        }
        ChangeSet::default()
    }

    fn rename_preset(&mut self, preset: &Preset) -> ChangeSet {
        if self.edit.preset_store.is_none() {
            return ChangeSet::default();
        }
        let (title, label) = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            (
                develop_texts::manage_presets(code),
                text_for(code, FeatureText::PresetNameLabel),
            )
        });
        let Some(typed) = self.dialog_service.prompt_text(&title, &label, &preset.name) else {
            return ChangeSet::default();
        };
        let Some(new_name) = preset_name(&typed) else {
            let text = self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::PresetNameInvalid));
            return self.set_failure_status(&text);
        };
        if new_name != preset.name {
            self.queue_preset_job(PresetJob::Rename {
                expected: Box::new(preset.clone()),
                new_name,
            });
        }
        ChangeSet::default()
    }

    fn delete_preset(&mut self, preset: &Preset) -> ChangeSet {
        if self.edit.preset_store.is_none() {
            return ChangeSet::default();
        }
        let (title, question) = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            (
                develop_texts::manage_presets(code),
                develop_texts::delete_question(code, &preset.name),
            )
        });
        if self.dialog_service.show_confirmation(&title, &question) {
            self.queue_preset_job(PresetJob::Delete {
                expected: Box::new(preset.clone()),
            });
        }
        ChangeSet::default()
    }

    fn queue_preset_job(&mut self, job: PresetJob) {
        if self.edit.preset_store.is_none() {
            return;
        }
        // One read that has not started is enough.
        if matches!(job, PresetJob::Load) && matches!(self.edit.preset_queue.back(), Some(PresetJob::Load)) {
            return;
        }
        self.edit.preset_queue.push_back(job);
        self.start_preset_job();
    }

    fn start_preset_job(&mut self) {
        if self.edit.preset_running.is_some() {
            return;
        }
        let Some(store) = self.edit.preset_store.clone() else {
            return;
        };
        let Some(job) = self.edit.preset_queue.pop_front() else {
            return;
        };
        self.edit.preset_running = Some(job.clone());
        let writes = !matches!(job, PresetJob::Load);
        let inbox = self.inbox.clone();
        self.runner.run(
            PRESET_THREAD,
            Box::new(move || {
                let (saved, list) = catch_job(
                    || {
                        let saved = match &job {
                            PresetJob::Load => None,
                            PresetJob::Save {
                                name,
                                values,
                                replacing,
                            } => Some(
                                store
                                    .save(name, values.clone(), replacing.as_deref())
                                    .map(PresetDone::Saved),
                            ),
                            PresetJob::Delete { expected } => Some(store.delete(expected).map(PresetDone::Changed)),
                            PresetJob::Rename { expected, new_name } => {
                                Some(store.rename(expected, new_name).map(PresetDone::Changed))
                            }
                        };
                        (saved, store.load())
                    },
                    |text| {
                        let error = || StoreError::Io(std::io::Error::other(text.clone()));
                        (writes.then(|| Err(error())), Err(error()))
                    },
                );
                inbox.send(MainEvent::Edit(EditEvent::Presets { saved, list }));
            }),
        );
    }

    fn on_presets_done(
        &mut self,
        saved: Option<Result<PresetDone, StoreError>>,
        list: Result<Vec<Preset>, StoreError>,
    ) -> ChangeSet {
        let Some(job) = self.edit.preset_running.take() else {
            return ChangeSet::default();
        };
        let mut changes = ChangeSet::default();
        let list_changed = matches!(&list, Ok(list) if *list != self.edit.presets);
        match list {
            Ok(list) => self.edit.presets = list,
            // The old list stays. A failed save is told to the user below, a failed read alone here.
            Err(error) => {
                self.log.error(&format!("Presets could not be read: {error}"), None);
                if saved.is_none() {
                    let detail = self.store_detail(&error.to_string(), "presets.json");
                    changes = self.presets_not_read(&detail);
                }
            }
        }
        if let Some(result) = saved {
            changes = match job {
                PresetJob::Load => changes,
                PresetJob::Save { name, values, .. } => self.on_preset_saved(name, values, result),
                PresetJob::Delete { expected } => self.on_preset_changed(&expected.name, None, result),
                PresetJob::Rename { expected, new_name } => {
                    self.on_preset_changed(&expected.name, Some(&new_name), result)
                }
            };
        }
        // Rust-only (W9): the panel lists the new presets.
        if list_changed {
            self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
            changes.workspace |= self.workspace_layout_on();
        }
        self.start_preset_job();
        // Before anything can release a gate: a waiting close must not run under the dialog.
        self.show_close_failures();
        self.release_idle_waiters();
        changes
    }

    fn on_preset_saved(
        &mut self,
        name: String,
        values: PresetValues,
        result: Result<PresetDone, StoreError>,
    ) -> ChangeSet {
        match result {
            Ok(PresetDone::Saved(SaveOutcome::Saved | SaveOutcome::Unchanged)) => {
                let text = self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::PresetSaved { name: &name }));
                self.set_edit_status(text)
            }
            Ok(PresetDone::Saved(SaveOutcome::InvalidName)) => {
                let text = self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::PresetNameInvalid));
                self.set_failure_status(&text)
            }
            Ok(PresetDone::Saved(SaveOutcome::NameTaken(old))) => self.ask_to_replace(name, values, old),
            // A save answers with the outcome of a save only.
            Ok(PresetDone::Changed(_)) => ChangeSet::default(),
            Err(error) => {
                let detail = self.store_detail(&error.to_string(), "presets.json");
                self.preset_not_saved(&name, &detail)
            }
        }
    }

    /// The answer to a delete (`new_name` is `None`) or a rename of the preset `name`.
    fn on_preset_changed(
        &mut self,
        name: &str,
        new_name: Option<&str>,
        result: Result<PresetDone, StoreError>,
    ) -> ChangeSet {
        let detail = match result {
            Ok(PresetDone::Changed(PresetChange::Done)) => {
                let text = self.with_ctx(|ctx| {
                    let code = ctx.texts.code();
                    new_name.map_or_else(
                        || develop_texts::preset_deleted(code, name),
                        |new_name| develop_texts::preset_renamed(code, new_name),
                    )
                });
                return self.set_edit_status(text);
            }
            Ok(PresetDone::Changed(PresetChange::Changed)) => {
                self.with_ctx(|ctx| develop_texts::preset_changed_meanwhile(ctx.texts.code()))
            }
            Ok(PresetDone::Changed(PresetChange::NameTaken)) => {
                self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::PresetNameTaken))
            }
            Ok(PresetDone::Changed(PresetChange::InvalidName)) => {
                self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::PresetNameInvalid))
            }
            // A delete or a rename answers with the outcome of one only.
            Ok(PresetDone::Saved(_)) => return ChangeSet::default(),
            Err(error) => self.store_detail(&error.to_string(), "presets.json"),
        };
        let text = self.with_ctx(|ctx| develop_texts::preset_not_changed(ctx.texts.code(), name, &detail));
        self.log.error(&text, None);
        if self.close_deferred.get() {
            self.close_failures.push(text.clone());
        }
        self.set_failure_status(&text)
    }

    fn presets_not_read(&mut self, detail: &str) -> ChangeSet {
        let text = self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::PresetsNotRead { detail }));
        // The recipe may still be on its way: its status line must not cover this one.
        if let Some(session) = self.edit.session.as_mut()
            && session.handle.is_none()
        {
            session.keep_status = true;
        }
        self.set_failure_status(&text)
    }

    /// The name is taken by `old`. A closing window is told instead of asked; nothing is replaced then.
    fn ask_to_replace(&mut self, name: String, values: PresetValues, old: Preset) -> ChangeSet {
        let (title, question) = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            (
                text_for(code, FeatureText::SavePresetTitle),
                text_for(code, FeatureText::ReplacePresetQuestion { name: &old.name }),
            )
        });
        if self.close_deferred.get() || self.is_closed {
            let detail = self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::PresetNameTaken));
            return self.preset_not_saved(&name, &detail);
        }
        if self.dialog_service.show_confirmation(&title, &question) {
            // Refused and asked again when the stored preset changed while the question was open.
            self.edit.preset_queue.push_front(PresetJob::Save {
                name,
                values,
                replacing: Some(Box::new(old)),
            });
        }
        ChangeSet::default()
    }

    fn preset_not_saved(&mut self, name: &str, detail: &str) -> ChangeSet {
        let text = self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::PresetNotSaved { name, detail }));
        self.log.error(&text, None);
        if self.close_deferred.get() {
            self.close_failures.push(text.clone());
        }
        self.set_failure_status(&text)
    }

    /// A preset save waits or runs.
    fn presets_writing(&self) -> bool {
        self.edit
            .preset_running
            .iter()
            .chain(&self.edit.preset_queue)
            .any(|job| !matches!(job, PresetJob::Load))
    }

    /// Another picture is at `photo`: a session on it forgets its values and reads them anew.
    fn reread_edit(&mut self, photo: &str) {
        // The steps were made on the picture that is gone.
        self.edit.history.forget(photo);
        let id = self.edit.take_id();
        let Some(session) = self.edit.session.as_mut() else {
            return;
        };
        if !eq_ignore_case(&session.photo, photo) {
            return;
        }
        session.stop_timer();
        session.dirty = false;
        session.handle = None;
        // The recipe read anew is the one to compare with.
        session.recent_base = None;
        // It started from the values that are gone.
        session.drag = None;
        session.keep_status = true;
        session.open_id = id;
        self.read_edit(id, photo.to_owned());
    }

    /// The recipe of `saved` was stored. A copy of that picture has the same one, so a session on another photo that was
    /// read, or is being read, before the save ended may hold the old values: it is read again, and the keys change
    /// nothing until then. A recipe of this window that is not stored yet stays.
    fn refresh_edit(&mut self, saved: &str) {
        let Some(photo) = self
            .edit
            .session
            .as_ref()
            .filter(|session| !eq_ignore_case(&session.photo, saved))
            .map(|session| session.photo.clone())
        else {
            return;
        };
        if self.unsaved_edit(&photo).is_some() {
            return;
        }
        // Only the line of edit mode follows the new values.
        let own_line = !self.edit.shown_status.is_empty() && self.event_status.text == self.edit.shown_status;
        let id = self.edit.take_id();
        if let Some(session) = self.edit.session.as_mut() {
            if session.handle.take().is_some() {
                session.keep_status = !own_line;
            }
            session.drag = None;
            session.open_id = id;
        }
        self.read_edit(id, photo);
    }

    /// The photo of the session, its picture and its recipe; `None` outside edit mode and while the recipe is read.
    pub(super) fn version_subject(&self) -> Option<(String, Fingerprint, EditRecipe)> {
        let session = self.edit.session.as_ref()?;
        let handle = session.handle.as_ref()?;
        Some((session.photo.clone(), handle.fingerprint, handle.recipe.clone()))
    }

    /// A save of `photo` waits or runs.
    pub(super) fn edit_save_pending(&self, photo: &str) -> bool {
        self.edit.queue.has(photo)
    }

    /// A version becomes the edit of the photo on screen, as one history step. An open crop frame is closed first: its
    /// Esc would put the old crop into the version.
    pub(super) fn apply_stored_recipe(&mut self, recipe: EditRecipe, keeps_masks: bool) -> ChangeSet {
        let mut result = self.close_crop();
        // A version that says nothing about masks leaves those of the photo.
        result.merge(self.change_edit(Gesture::Step, move |_, current| EditRecipe {
            locals: if keeps_masks {
                current.locals
            } else {
                recipe.locals.clone()
            },
            ..recipe
        }));
        if !keeps_masks {
            // The list was replaced, and a search of the old one must not add to the new, also when both are empty.
            self.forget_fresh_mask();
            self.retire_press();
        }
        result
    }

    /// The session and the waiting saves follow renamed files.
    pub(super) fn retarget_edit(&mut self, renames: &PathKeyMap) {
        self.edit.queue.rename(renames);
        self.edit.history.rename(renames);
        self.retarget_versions(renames);
        if let Some(source) = &self.edit.source {
            source.retarget(renames);
        }
        for save in &mut self.edit.failed {
            if let Some(renamed) = renames.get(&save.photo) {
                save.photo.clone_from(renamed);
            }
        }
        let mut reread = None;
        if let Some(session) = self.edit.session.as_mut()
            && let Some(renamed) = renames.get(&session.photo)
        {
            session.photo.clone_from(renamed);
            // The read in flight names the old file.
            if session.handle.is_none() {
                reread = Some(renamed.clone());
            }
        }
        if let Some(photo) = reread {
            let id = self.edit.take_id();
            if let Some(session) = self.edit.session.as_mut() {
                session.open_id = id;
            }
            self.read_edit(id, photo);
        }
    }

    /// The newest recipe of `photo` that may not be in the store yet.
    pub(super) fn unsaved_edit(&self, photo: &str) -> Option<EditRecipe> {
        let session = self
            .edit
            .session
            .as_ref()
            .filter(|session| session.dirty && eq_ignore_case(&session.photo, photo))
            .and_then(|session| session.handle.clone());
        let failed = || {
            let save = self
                .edit
                .failed
                .iter()
                .rev()
                .find(|save| eq_ignore_case(&save.photo, photo));
            save.map(|save| save.handle.clone())
        };
        session
            .or_else(|| self.edit.queue.latest(photo))
            .or_else(failed)
            .map(|handle| handle.recipe)
    }

    /// A save failed and was not tried again yet.
    pub(super) fn edit_retry_waiting(&self) -> bool {
        !self.edit.failed.is_empty()
    }

    /// A change is not in the store yet.
    pub(super) fn edit_outstanding(&self) -> bool {
        !self.edit.queue.is_empty()
            || self.edit.session.as_ref().is_some_and(|session| session.dirty)
            || self.presets_writing()
            || self.versions_writing()
    }

    /// A change is not stored or a recipe is being read.
    pub(super) fn edit_busy(&self) -> bool {
        self.edit_outstanding()
            || self.versions_busy()
            || self
                .edit
                .session
                .as_ref()
                .is_some_and(|session| session.handle.is_none())
    }

    pub(super) fn add_edit_waiter(&self, waiter: UiAction) {
        self.edit.waiters.borrow_mut().push(waiter);
    }

    pub(super) fn take_edit_waiters(&self) -> Vec<UiAction> {
        std::mem::take(&mut *self.edit.waiters.borrow_mut())
    }
}

#[cfg(test)]
mod before_look_tests {
    use pr_core::edit::blob_store::BlobKey;
    use pr_core::edit::recipe::AiNoise;

    use super::*;

    #[test]
    fn before_keeps_the_sensor_base_with_its_denoised_picture() {
        let recipe = EditRecipe {
            exposure: 50,
            raw: RawRecipe {
                source: 1,
                ..RawRecipe::default()
            },
            ai_noise: Some(Arc::new(AiNoise {
                base: BlobKey::parse(&"ab".repeat(32)).expect("key"),
                model: "rawnind".to_owned(),
                version: "1".to_owned(),
                strength: 60,
            })),
            ..EditRecipe::default()
        };

        let before = before_look(&recipe);

        assert_eq!(BaseValues::of(&before), BaseValues::of(&EditLook::of(&recipe)));
        assert_eq!(before.tone, EditLook::default().tone);
    }

    #[test]
    fn before_keeps_the_frame_of_a_cropped_and_straightened_photo() {
        let recipe = EditRecipe {
            exposure: 50,
            crop: Some(CropRecipe {
                ratio_width: 1,
                ratio_height: 1,
                ..CropRecipe::default()
            }),
            geometry: Geometry {
                turns: 1,
                straighten: 200,
                ..Geometry::default()
            },
            ..EditRecipe::default()
        };

        let before = before_look(&recipe);
        let after = EditLook::of(&recipe);

        assert_eq!((before.crop, before.geometry), (after.crop, after.geometry));
        assert_eq!(before.size(6000, 4000), after.size(6000, 4000));
        assert_eq!(before.tone, EditLook::default().tone);
    }
}
