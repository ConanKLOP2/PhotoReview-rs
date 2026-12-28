//! Rust-only (no C# counterpart): the window of the second screen.
//!
//! This file holds the contract between the window and its painter, and what the main window tells them about itself.

pub mod feature;
pub mod grid;
pub mod monitors;
pub mod paint;
pub mod window;

use std::sync::Arc;

use pr_app::input::primitives::{RectD, SizeD};
use pr_app::services::render::DrawContext;
use pr_app::viewport::sync_view::SyncView;
use pr_imaging::pixels::PixelBuffer;

/// How the main window shows its photo.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MainPictureSnapshot {
    pub is_fit: bool,
    /// The photo in client DIP of the image area (the whole client area in the Classic layout).
    pub image: RectD,
    /// The size of that area, DIP.
    pub client: SizeD,
    pub dpi: f64,
    /// Width and height of the source photo, pixels.
    pub source: (i32, i32),
}

/// The cells the main window draws for Compare or the survey.
#[derive(Debug, Clone)]
pub struct MainCells {
    /// By cell; `None` while a photo is loading or when it failed.
    pub images: Vec<Option<Arc<PixelBuffer>>>,
    pub selected: Option<usize>,
    pub view: SyncView,
}

/// What the second window shows.
#[derive(Debug, Clone)]
pub enum SecondFrameContent {
    /// No photo: only this text.
    Empty(String),
    /// The picture of [`SecondPainter::set_picture`], which follows the main window.
    Follow,
    /// The picture of [`SecondPainter::set_picture`], kept while the main window moves on.
    Locked,
    /// The locked photo beside the picture of [`SecondPainter::set_picture`].
    Pair {
        locked: Option<Arc<PixelBuffer>>,
    },
    /// The cells of [`SecondFrame::cells`].
    MainCells,
    Grid,
}

/// Everything one frame of the second window is drawn from.
#[derive(Debug, Clone)]
pub struct SecondFrame {
    pub client: SizeD,
    pub dpi: f64,
    pub view: SecondFrameContent,
    pub caption: Option<String>,
    pub main: Option<MainPictureSnapshot>,
    pub cells: Option<MainCells>,
}

/// Draws the second window. UI thread only.
pub trait SecondPainter {
    fn set_picture(&self, picture: Option<Arc<PixelBuffer>>, is_file_change: bool);
    fn draw(&self, context: &mut dyn DrawContext, frame: &SecondFrame);
    /// The photos of the next frames go through the proof table.
    fn set_proof(&self, _on: bool) {}
    /// True once after a colour table was refused.
    fn take_table_failure(&self) -> bool {
        false
    }
    /// The ids of the bitmaps the GPU cache must keep.
    fn retained_ids(&self) -> Vec<i64>;
    /// Forgets the pictures.
    fn clear(&self);
    fn dispose(&self);
}
