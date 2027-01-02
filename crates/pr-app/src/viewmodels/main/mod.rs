//! `MainViewModel` (C# `PhotoReview.App.Shared/ViewModels/MainViewModel.cs`, 1 385 lines), split over five files, cut at
//! method boundaries. The struct is defined once, in `state`; the other files add `impl MainViewModel` blocks.
//!
//! | file | C# lines |
//! |---|---|
//! | `state` | 1 to 326: fields, constructor, `NotifyCurrentImageChanged`, properties, status, skipped entries, capture-pair badge (+ the Rust-only change set, event inbox, `pump`, bridge) |
//! | `navigation` | 327 to 564: capture member, compare, open folder / path, ownership, next / previous / first / last / skip, sibling folder |
//! | `commands` | 565 to 854: queued file actions, recycle, undo, zoom, fullscreen, info overlay, refresh, external editor, clipboard, duplicates, dialogs |
//! | `session` | 855 to 1085: settings dialog entry and its reloads, close, instance label, title bar, folder line, language switch |
//! | `notify_move` | 1086 to 1385: change notification, the four sink recorders and their replay, move / copy to folder, EXIF line |
//! | `rating` | Rust-only (R5a): rating, flag and label commands and what waits for their writes |
//! | `keywords` | Rust-only: adding and removing keywords |
//! | `photo_info` | Rust-only: changing title, caption and the other texts of a photo |
//! | `library` | Rust-only (L5): the filtered or sorted view and its metadata index |
//! | `collections` | Rust-only (L8): collections and the Quick Collection |
//! | `list_view` | Rust-only: a collection or a search result shown across folders, without a session |
//! | `library_roots` | Rust-only: the library folders, their updates and the searches over them |
//! | `searches` | Rust-only: saved filters and their rule editor |
//! | `export` | Rust-only (E6): the JPEG export |
//! | `merge` | Rust-only: "Blend exposures" of the selected photos |
//! | `edit` | Rust-only (E4): edit mode and its delayed saves |
//! | `curve` | Rust-only: the tone curve drawn with the mouse in the workspace |
//! | `range_map` | Rust-only: the colours of the photo for the red picture of a range mask |
//! | `versions` | Rust-only: the stored versions of the edits of the photo in edit mode |
//! | `ai` | Rust-only: the AI masks and their model files |
//! | `assistant` | Rust-only: assistant access (MCP) to chosen folders |
//! | `assistant_undo` | Rust-only: the list of the assistant's changes and their Undo |
//! | `analysis` | Rust-only: the photo analysis by a hosted model |
//! | `bursts` | Rust-only: the photos taken in a row |
//! | `removal` | Rust-only: the Remove tool |
//! | `blemishes` | Rust-only: "Find blemishes" of the spot tool |
//! | `batch` | Rust-only (multi-select): the Delete of the selected photos and its Undo |
//! | `batch_export` | Rust-only (multi-select): the export of the selected photos |
//! | `batch_edit` | Rust-only (multi-select): paste and presets on the selected photos, and their Undo |
//! | `selection` | Rust-only (multi-select): the selected photos of the workspace layout |
//! | `workspace` | Rust-only (W4): the workspace layout's module, view, panels and `workspace.json` |
//! | `thumbnails` | Rust-only (W7): the thumbnails and badges of the workspace cells |
//! | `features` | Rust-only: the calls into the modules of the features (`second_screen` ... `video`) |

mod ai;
mod analysis;
mod app_backup;
mod assistant;
mod assistant_undo;
mod basic;
mod batch;
mod batch_collection;
mod batch_edit;
mod batch_export;
mod batch_rating;
mod blemishes;
mod bursts;
mod collections;
pub mod commands;
mod cull_actions;
mod curve;
mod edit;
mod export;
mod features;
mod follow;
mod import;
mod kept_view;
mod key_hints;
mod keywords;
mod library;
mod library_roots;
mod list_view;
mod masks;
mod merge;
mod minimise_trim;
pub mod navigation;
pub mod notify_move;
mod people;
mod photo_book;
mod photo_info;
mod places;
mod print;
mod proof;
mod range_map;
mod rating;
mod recent;
mod removal;
pub mod rename;
pub mod rename_prompt;
mod searches;
mod second_screen;
mod selection;
pub mod session;
mod settings_xmp;
mod slideshow;
mod stacks;
pub mod state;
mod thumbnails;
mod upright;
mod versions;
mod video;
mod web_gallery;
mod workspace;

pub use ai::{
    AiClock, AiDeps, AiEvent, AiNoiseView, AiOfferView, AiPanelView, AiPicture, AiPrepareError, AiProgressView,
    DEFAULT_NOISE_STRENGTH, StoredPicture,
};
pub use analysis::{
    AnalysisDescriptionView, AnalysisEvent, AnalysisKeywordView, AnalysisPhotoView, AnalysisRow, AnalysisView,
    AnalysisViewState,
};
pub use app_backup::{AppBackupEvent, AppBackupHost};
pub use assistant::{
    AssistantChange, AssistantDeps, AssistantEvent, AssistantRequest, AssistantSaved, AssistantStore, AssistantView,
    FileAssistantStore, claude_code_command, claude_desktop_settings,
};
pub use assistant_undo::{
    LogDetail, LogField, LogFieldLine, LogPlace, LogRow, LogSettled, LogStatus, LogSummary, LogTally, LogValue,
    LogValues,
};
pub use batch_edit::BatchEditEvent;
pub use batch_rating::EachQuestion;
pub use blemishes::{
    BlemishFinder, BlemishProposal, BlemishRequest, BlemishSources, BlemishView, SENSITIVITY_DEFAULT, VisiblePart,
    find_blemish_places, find_blemish_sources,
};
pub use bursts::{BurstRowView, BurstsResultView, BurstsView};
pub use collections::{CollectionDone, CollectionsEvent};
pub use commands::{ExternalEditorBug, ExternalEditorFailure, ExternalEditorLauncher, ProcessEditorLauncher};
pub use edit::{EditEvent, LensDatabaseInfo, LensProfileInfo, RawPanelInfo};
pub use export::ExportDialogAsk;
pub use features::{FeatureEvent, more_tools_menu};
pub use follow::{FolderFollower, FollowEvent, Followed};
pub use import::ImportEvent;
pub use key_hints::ToolbarTips;
pub(crate) use key_hints::routed_key;
pub use keywords::{KeywordPrompt, KeywordTarget};
pub use library_roots::{FoundView, LibraryDeps, LibraryEvent, RootAction, RootRow, RootsView};
pub use list_view::{MAX_LIST_PHOTOS, list_view_allows};
pub use masks::{
    BrushSettings, BrushValue, DEFAULT_FEATHER, MASK_PARAMS, MAX_BRUSH_STROKES, MaskDrag, MaskKind, MaskTool,
    MaskValue, RangeChoice, RangeValue, SpotFinder, SpotSettings, SpotValue, find_spot_source, mask_param_range,
    mask_tone_value, one_search_at_a_time,
};
pub use navigation::{OpenFolderError, OpenPurpose, OwnershipRequest};
pub use notify_move::{SinkLog, remember_move_copy_folder};
pub use people::{PeopleContent, PeopleDeps, PeopleEvent, PeopleView, PersonTile, ScanView};
pub use photo_book::PhotoBookEvent;
pub use photo_info::{PhotoInfoPrompt, PhotoInfoRead, PhotoInfoTarget};
pub use places::PlacesEvent;
pub use print::PrintEvent;
pub use proof::ProofEvent;
pub(crate) use range_map::HeldRangeMap;
pub use rating::NamedApply;
pub use removal::{FillInput, RemovalValue, removal_raw_moved};
pub use searches::{DraftView, FoundRow, RuleField, SearchAction, SearchDone, SearchRow, SearchesEvent, SearchesView};
pub use second_screen::{
    SecondKeyPolicy, SecondScreenContent, SecondScreenEvent, SecondScreenStore, SecondScreenView, second_grid_hit,
};
pub use selection::SelectKind;
pub use slideshow::{KeepAwake, SlideTimer, SlideshowEvent, SlideshowSettings, SlideshowStore};
pub use stacks::StacksEvent;
pub use state::{
    ChangeSet, FormatContextSource, ImageChangingEventArgs, MainChanges, MainEvent, MainFolderInfoLabels, MainProperty,
    MainViewModel, MainViewModelDeps, MainWorkerPort, PresentationBridge, SettingsEdit, SettingsSource, ViewerHandle,
};
pub use thumbnails::{
    CellDelay, EditedThumbnail, LATER_RETRIES, PhotoBadge, StackBadge, ThumbnailDelay, ThumbnailFactory,
    ThumbnailReport, VideoBadge,
};
pub use versions::{VersionCommand, VersionsEvent, VersionsView};
pub use video::{VideoEvent, VideoPlayback, VideoPlayerFactory, VideoSettingsStore, VideoShell, VideoView};
pub use web_gallery::{GalleryHost, WebGalleryDeps, WebGalleryEvent};
pub use workspace::{Revisions, WorkspaceEvent, WorkspaceStore};
