//! Rust-only, no C# counterpart: the map of the colours of the photo that the red picture of a range mask is made from.
//! While the mask tool is open and the selected mask has a range, a worker reads it from the unedited picture, or from
//! the sensor base of a RAW developed from its sensor data, with the spots of the look applied, as a render takes it.
//! One job runs at a time and one map is kept: of the photo, the folder load, the picture, the spots and the sensor
//! values it was read with. Closing the tool frees it, and so does another photo.

use std::sync::Arc;

use pr_core::edit::recipe::RawRecipe;
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::Healing;
use pr_imaging::develop::range::RangeMap;
use pr_imaging::develop::render::healed_base;

use super::edit::EditEvent;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::develop::{EditLook, SensorSource};
use crate::coordinators::raw_sensor::BaseValues;
use crate::coordinators::raw_sensor::RawState;
use crate::coordinators::zoom_detail::catch_job;
use crate::localization::range_texts::{self, RangeText};
use crate::misc::app_log::AppLog;

/// Thread name of the job that reads a map.
const RANGE_THREAD: &str = "PhotoReviewRs.RangeMap";

/// What a map was read from.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RangeKey {
    photo: String,
    folder_epoch: i64,
    /// [`pr_imaging::pixels::PixelBuffer::id`] of the unedited picture; 0 for one without pixels.
    picture: i64,
    healing: Healing,
    raw: RawRecipe,
}

/// A map that was read.
#[derive(Debug)]
pub(crate) struct HeldRangeMap {
    /// Never 0, and another one for every map read.
    pub(crate) id: u64,
    pub(crate) map: RangeMap,
}

/// The map of one edit session.
#[derive(Debug, Default)]
pub(super) struct RangeState {
    /// The job in flight.
    running: Option<(u64, RangeKey)>,
    /// What the last job read; `None` when it could not.
    held: Option<(RangeKey, Option<Arc<HeldRangeMap>>)>,
    /// The status line this state wrote last.
    said: Option<RangeText>,
}

fn read_map(base: &PlatformImage, sensor: Option<&SensorSource>, look: &EditLook) -> Option<RangeMap> {
    let developed;
    let pixels = if look.raw.is_on() {
        developed = sensor?.base(BaseValues::of(look))?;
        &developed
    } else {
        base.as_pixels()?
    };
    let healed = match healed_base(pixels, look, &CancelToken::none()) {
        Ok(healed) => healed,
        Err(error) => {
            AppLog::global().error("The spots could not be applied for a range mask", Some(&error));
            return None;
        }
    };
    match RangeMap::of(healed.as_deref().unwrap_or(pixels), &look.raw) {
        Ok(map) => Some(map),
        Err(error) => {
            AppLog::global().error("The photo could not be read for a range mask", Some(&error));
            None
        }
    }
}

impl MainViewModel {
    /// The key of the map the selected mask needs now, and the look to read it with.
    fn wanted_range_map(&self) -> Option<(RangeKey, EditLook)> {
        let (_, mask) = self.selected_mask()?;
        mask.range.as_ref()?;
        let look = self.placed_look(EditLook::of(&self.edit_recipe()?));
        let base = self.presenter.unedited_image()?;
        let key = RangeKey {
            photo: self.edit_photo()?.to_owned(),
            folder_epoch: self.folder_load_epoch,
            picture: base.as_pixels().map_or(0, |pixels| pixels.id()),
            healing: look.healing(),
            raw: look.raw,
        };
        Some((key, look))
    }

    /// The map of the selected mask; `None` until it is read, and when it cannot be.
    pub(crate) fn range_map(&self) -> Option<Arc<HeldRangeMap>> {
        let (wanted, _) = self.wanted_range_map()?;
        let (key, held) = self.edit.session.as_ref()?.range.held.as_ref()?;
        held.clone().filter(|_| *key == wanted)
    }

    /// What the status line says about the map of the selected mask.
    pub(super) fn range_status(&self) -> Option<RangeText> {
        let (wanted, _) = self.wanted_range_map()?;
        match &self.edit.session.as_ref()?.range.held {
            Some((key, held)) if *key == wanted => held.is_none().then_some(RangeText::Unreadable),
            _ => Some(RangeText::Reading),
        }
    }

    /// Reads the map the selected mask needs, unless it is there or a job runs, and frees it once the tool is closed.
    pub(super) fn sync_range_map(&mut self) -> ChangeSet {
        if !self.is_masking()
            && let Some(session) = self.edit.session.as_mut()
        {
            session.range.running = None;
            session.range.held = None;
        }
        let mut result = self.start_range_job();
        let now = self.range_status();
        let Some(session) = self.edit.session.as_mut() else {
            return result;
        };
        // Only a change is said.
        let previous = session.range.said;
        if previous == now {
            return result;
        }
        session.range.said = now;
        // A map arrives late: a later line of another command stays.
        let own = previous.is_some_and(|text| {
            let text = self.with_ctx(|ctx| range_texts::text_for(ctx.texts.code(), text));
            self.shows_edit_line(&text)
        });
        match now {
            Some(text) => {
                // The lines that come before the tool's, as for every line of edit mode.
                let outranked = self.is_before_shown()
                    || matches!(
                        self.presenter.raw_state(),
                        Some(RawState::Developing | RawState::Failed(_))
                    );
                let taken = previous.is_some() && !own && !self.event_status.text.is_empty();
                if !outranked && !taken {
                    let text = self.with_ctx(|ctx| range_texts::text_for(ctx.texts.code(), text));
                    result.merge(self.set_edit_status(text));
                }
            }
            None if own => result.merge(self.clear_edit_status()),
            None => {}
        }
        result
    }

    fn start_range_job(&mut self) -> ChangeSet {
        let Some((key, look)) = self.wanted_range_map() else {
            return ChangeSet::default();
        };
        let Some(base) = self.presenter.unedited_image() else {
            return ChangeSet::default();
        };
        let busy = self.edit.session.as_ref().is_none_or(|session| {
            session.range.running.is_some() || session.range.held.as_ref().is_some_and(|(held, _)| *held == key)
        });
        if busy {
            return ChangeSet::default();
        }
        let sensor = self.presenter.sensor_source();
        let reader = self.presenter.develop_planes().reader();
        let id = self.edit.take_id();
        let Some(session) = self.edit.session.as_mut() else {
            return ChangeSet::default();
        };
        // The old map is of no use any more: freed before the next one is made.
        session.range.held = None;
        session.range.running = Some((id, key));
        let inbox = self.inbox.clone();
        self.runner.run(
            RANGE_THREAD,
            Box::new(move || {
                let result = catch_job(
                    || reader.run(|| read_map(&base, sensor.as_ref(), &look)),
                    |text| {
                        AppLog::global().error(&format!("Reading a photo for a range mask panicked: {text}"), None);
                        None
                    },
                );
                inbox.send(MainEvent::Edit(EditEvent::RangeMapped { id, result }));
            }),
        );
        self.crop_changed()
    }

    /// A map arrived. One of a closed tool or of another session is dropped.
    pub(super) fn on_range_mapped(&mut self, id: u64, map: Option<RangeMap>) -> ChangeSet {
        let Some(session) = self.edit.session.as_mut() else {
            return ChangeSet::default();
        };
        let Some((_, key)) = session.range.running.take_if(|(running, _)| *running == id) else {
            return ChangeSet::default();
        };
        session.range.held = Some((key, map.map(|map| Arc::new(HeldRangeMap { id, map }))));
        let mut result = self.crop_changed();
        // Reads again when the picture or the spots changed meanwhile.
        result.merge(self.sync_range_map());
        result
    }

    /// Test seam: how often the red picture weighed its colours by a range.
    #[doc(hidden)]
    pub fn range_pictures_weighed(&self) -> u64 {
        self.edit.mask_picture.ranges_weighed()
    }
}
