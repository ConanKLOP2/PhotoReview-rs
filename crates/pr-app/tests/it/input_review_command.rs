//! Port of `tests/PhotoReview.App.Tests/Input/ReviewCommandAutoRepeatTests.cs`.
//!
//! Code under test: `input::review_command`.

use pr_app::input::review_command::{ReviewCommand, ReviewCommandType};
use pr_core::metadata::{Flag, Label, Rating, XmpChange};

/// All 32 kinds in C# declaration order (implicit values 0..=31), then the Rust-only ones. Its length is part of the type.
const ALL_KINDS: [ReviewCommandType; 73] = [
    ReviewCommandType::Fullscreen,
    ReviewCommandType::ExitFullscreen,
    ReviewCommandType::Close,
    ReviewCommandType::NextFolder,
    ReviewCommandType::PreviousFolder,
    ReviewCommandType::FirstImage,
    ReviewCommandType::LastImage,
    ReviewCommandType::Undo,
    ReviewCommandType::ToggleCompare,
    ReviewCommandType::RunAction,
    ReviewCommandType::Recycle,
    ReviewCommandType::Skip,
    ReviewCommandType::ToggleFit,
    ReviewCommandType::ZoomIn,
    ReviewCommandType::ZoomOut,
    ReviewCommandType::ZoomActualSize,
    ReviewCommandType::ToggleInfoOverlay,
    ReviewCommandType::Next,
    ReviewCommandType::Previous,
    ReviewCommandType::MoveToFolder,
    ReviewCommandType::CopyToFolder,
    ReviewCommandType::ClickZoom,
    ReviewCommandType::FitWidth,
    ReviewCommandType::FitHeight,
    ReviewCommandType::ToggleKeepZoom,
    ReviewCommandType::OpenFolder,
    ReviewCommandType::CustomZoom,
    ReviewCommandType::ToggleCaptureMember,
    ReviewCommandType::FitWidth2,
    ReviewCommandType::Refresh,
    ReviewCommandType::OpenInDefaultEditor,
    ReviewCommandType::RenameFile,
    ReviewCommandType::SetRating,
    ReviewCommandType::SetFlag,
    ReviewCommandType::SetLabel,
    ReviewCommandType::ToggleQuickCollection,
    ReviewCommandType::MarkForSurvey,
    ReviewCommandType::ToggleSurvey,
    ReviewCommandType::SurveyPrevious,
    ReviewCommandType::SurveyNext,
    ReviewCommandType::SurveyDrop,
    ReviewCommandType::ExportJpeg,
    ReviewCommandType::ToggleEdit,
    ReviewCommandType::EditSelect,
    ReviewCommandType::EditAdjust,
    ReviewCommandType::EditReset,
    ReviewCommandType::ShowGrid,
    ReviewCommandType::ShowLoupe,
    ReviewCommandType::ShowDevelop,
    ReviewCommandType::TwoPhotoView,
    ReviewCommandType::TogglePanels,
    ReviewCommandType::GridMove,
    ReviewCommandType::CellSize,
    ReviewCommandType::WorkspaceEscape,
    ReviewCommandType::ZoomToggleActual,
    ReviewCommandType::ToggleFilterBar,
    ReviewCommandType::ToggleBeforeAfter,
    ReviewCommandType::ToggleCrop,
    ReviewCommandType::CopyEdits,
    ReviewCommandType::PasteEdits,
    ReviewCommandType::EditUndo,
    ReviewCommandType::SelectAll,
    ReviewCommandType::EditRedo,
    ReviewCommandType::EditTurn,
    ReviewCommandType::AddKeywords,
    ReviewCommandType::MaskKey,
    ReviewCommandType::ApplyMetadataTemplate,
    ReviewCommandType::GuideKey,
    ReviewCommandType::CurveDelete,
    ReviewCommandType::AutoTone,
    ReviewCommandType::ToggleSpot,
    ReviewCommandType::Feature,
    ReviewCommandType::AppKey,
];

/// The 16 kinds for which C# `IgnoresAutoRepeat` is true, the three Rust-only metadata commands, the Quick Collection, the five survey commands, the export, four edit commands, the keywords box, the mask keys, the metadata template, the guided upright keys, the delete key of the curve, the feature keys, the application keys and the workspace commands except the grid move and the cell size.
const IGNORE_AUTO_REPEAT: [ReviewCommandType; 54] = [
    ReviewCommandType::Recycle,
    ReviewCommandType::RunAction,
    ReviewCommandType::Undo,
    ReviewCommandType::MoveToFolder,
    ReviewCommandType::CopyToFolder,
    ReviewCommandType::ToggleInfoOverlay,
    ReviewCommandType::Fullscreen,
    ReviewCommandType::ToggleCompare,
    ReviewCommandType::ClickZoom,
    ReviewCommandType::ToggleKeepZoom,
    ReviewCommandType::OpenFolder,
    ReviewCommandType::CustomZoom,
    ReviewCommandType::ToggleCaptureMember,
    ReviewCommandType::Refresh,
    ReviewCommandType::OpenInDefaultEditor,
    ReviewCommandType::RenameFile,
    ReviewCommandType::SetRating,
    ReviewCommandType::SetFlag,
    ReviewCommandType::SetLabel,
    ReviewCommandType::ToggleQuickCollection,
    ReviewCommandType::MarkForSurvey,
    ReviewCommandType::ToggleSurvey,
    ReviewCommandType::SurveyPrevious,
    ReviewCommandType::SurveyNext,
    ReviewCommandType::SurveyDrop,
    ReviewCommandType::ExportJpeg,
    ReviewCommandType::ToggleEdit,
    ReviewCommandType::EditSelect,
    ReviewCommandType::EditReset,
    ReviewCommandType::ShowGrid,
    ReviewCommandType::ShowLoupe,
    ReviewCommandType::ShowDevelop,
    ReviewCommandType::TwoPhotoView,
    ReviewCommandType::TogglePanels,
    ReviewCommandType::WorkspaceEscape,
    ReviewCommandType::ZoomToggleActual,
    ReviewCommandType::ToggleFilterBar,
    ReviewCommandType::ToggleBeforeAfter,
    ReviewCommandType::ToggleCrop,
    ReviewCommandType::CopyEdits,
    ReviewCommandType::PasteEdits,
    ReviewCommandType::EditUndo,
    ReviewCommandType::SelectAll,
    ReviewCommandType::EditRedo,
    ReviewCommandType::EditTurn,
    ReviewCommandType::AddKeywords,
    ReviewCommandType::MaskKey,
    ReviewCommandType::ApplyMetadataTemplate,
    ReviewCommandType::GuideKey,
    ReviewCommandType::CurveDelete,
    ReviewCommandType::AutoTone,
    ReviewCommandType::ToggleSpot,
    ReviewCommandType::Feature,
    ReviewCommandType::AppKey,
];

// C#: ReviewCommandAutoRepeatTests.FileChangingCommandsIgnoreAutoRepeat (10 InlineData rows, one test here)
#[test]
fn file_changing_commands_ignore_auto_repeat() {
    let kinds = [
        ReviewCommandType::Recycle,
        ReviewCommandType::RunAction,
        ReviewCommandType::Undo,
        ReviewCommandType::MoveToFolder,
        ReviewCommandType::CopyToFolder,
        ReviewCommandType::ToggleInfoOverlay,
        ReviewCommandType::Fullscreen,
        ReviewCommandType::ToggleCompare,
        ReviewCommandType::ClickZoom,
        ReviewCommandType::ToggleKeepZoom,
    ];
    for kind in kinds {
        assert!(kind.ignores_auto_repeat(), "{kind:?} must ignore auto-repeat");
    }
}

// C#: ReviewCommandAutoRepeatTests.NavigationCommandsKeepAutoRepeat (13 InlineData rows, one test here)
#[test]
fn navigation_commands_keep_auto_repeat() {
    let kinds = [
        ReviewCommandType::Next,
        ReviewCommandType::Previous,
        ReviewCommandType::ZoomIn,
        ReviewCommandType::ZoomOut,
        ReviewCommandType::FirstImage,
        ReviewCommandType::LastImage,
        ReviewCommandType::ZoomActualSize,
        ReviewCommandType::Skip,
        ReviewCommandType::NextFolder,
        ReviewCommandType::PreviousFolder,
        ReviewCommandType::FitWidth,
        ReviewCommandType::FitWidth2,
        ReviewCommandType::FitHeight,
    ];
    for kind in kinds {
        assert!(!kind.ignores_auto_repeat(), "{kind:?} must keep auto-repeat");
    }
}

// new: the C# method is true for exactly 16 kinds. The two C# tests above do not cover ToggleCaptureMember or
// ExitFullscreen, so every kind is checked here against the full list.
#[test]
fn ignore_auto_repeat_is_exactly_the_sixteen_listed_commands() {
    assert_eq!(IGNORE_AUTO_REPEAT.len(), 54);
    for kind in ALL_KINDS {
        let expected = IGNORE_AUTO_REPEAT.contains(&kind);
        assert_eq!(kind.ignores_auto_repeat(), expected, "{kind:?}");
    }
    assert!(ReviewCommandType::ToggleCaptureMember.ignores_auto_repeat());
    assert!(!ReviewCommandType::ExitFullscreen.ignores_auto_repeat());
}

// new: the discriminants are the C# implicit values, in declaration order. Reordering breaks the shortcut tables.
#[test]
fn discriminants_follow_csharp_declaration_order() {
    for (index, kind) in ALL_KINDS.iter().enumerate() {
        assert_eq!(*kind as u8, index as u8, "{kind:?}");
    }
    assert_eq!(ReviewCommandType::Fullscreen as u8, 0);
    assert_eq!(ReviewCommandType::Refresh as u8, 29);
    assert_eq!(ReviewCommandType::OpenInDefaultEditor as u8, 30);
    assert_eq!(ReviewCommandType::RenameFile as u8, 31);
}

// new: the Rust-only metadata commands carry their value and Shift, and nothing else decodes as one.
#[test]
fn metadata_commands_round_trip_every_key_value() {
    let changes = (0..=5)
        .map(|stars| XmpChange::Rating(Rating::new(stars).unwrap()))
        .chain([Flag::Picked, Flag::Rejected, Flag::Unflagged].map(XmpChange::Flag))
        .chain([Label::Red, Label::Yellow, Label::Green, Label::Blue].map(|label| XmpChange::Label(Some(label))));
    for change in changes {
        for advance in [false, true] {
            let command = ReviewCommand::metadata(&change, advance).unwrap();
            assert_eq!(command.metadata_change(), Some((change.clone(), advance)), "{change:?}");
            assert!(command.kind.ignores_auto_repeat());
        }
    }
    assert_eq!(ReviewCommand::metadata(&XmpChange::Label(None), false), None);
    assert_eq!(
        ReviewCommand::metadata(&XmpChange::Label(Some(Label::Custom("x".into()))), false),
        None
    );
    for kind in [
        ReviewCommandType::SetRating,
        ReviewCommandType::SetFlag,
        ReviewCommandType::SetLabel,
    ] {
        for action_index in [-2, 6, 256] {
            let command = ReviewCommand {
                kind,
                action_index,
                force_picker: false,
            };
            assert_eq!(command.metadata_change(), None, "{kind:?} {action_index}");
        }
    }
    assert_eq!(ReviewCommand::NEXT.metadata_change(), None);
    assert_eq!(ReviewCommand::action(1).metadata_change(), None);
}

// new: `new(kind)` and the constants use ActionIndex -1, and only `action` sets a real index.
#[test]
fn constructors_use_action_index_minus_one_unless_it_is_an_action() {
    assert_eq!(
        ReviewCommand::FULLSCREEN,
        ReviewCommand {
            kind: ReviewCommandType::Fullscreen,
            action_index: -1,
            force_picker: false,
        },
        "C# ReviewCommand.Fullscreen has ActionIndex -1, ForcePicker false"
    );
    assert_eq!(
        ReviewCommand::new(ReviewCommandType::Undo),
        ReviewCommand::UNDO,
        "constant equals the constructor"
    );

    let run = ReviewCommand::action(3);
    assert_eq!(run.kind, ReviewCommandType::RunAction);
    assert_eq!(run.action_index, 3);
    assert!(!run.force_picker);

    let forced = ReviewCommand::move_to_folder(true);
    assert_eq!(forced.kind, ReviewCommandType::MoveToFolder);
    assert!(forced.force_picker);
    assert_eq!(forced.action_index, -1);

    let copy = ReviewCommand::copy_to_folder(false);
    assert_eq!(copy.kind, ReviewCommandType::CopyToFolder);
    assert_eq!(copy.action_index, -1);
    assert!(!copy.force_picker);

    let forced_copy = ReviewCommand::copy_to_folder(true);
    assert_eq!(forced_copy.kind, ReviewCommandType::CopyToFolder);
    assert!(forced_copy.force_picker);
    assert_eq!(forced_copy.action_index, -1);
}

// new: copy_to_folder sets force_picker.
#[test]
fn review_command_constants_map_to_the_right_kind() {
    assert!(ReviewCommand::copy_to_folder(true).force_picker);
    assert!(ReviewCommand::move_to_folder(true).force_picker);
    assert!(!ReviewCommand::move_to_folder(false).force_picker);
}

// new: move_to_folder and copy_to_folder set force_picker.
#[test]
fn folder_commands_preserve_both_force_picker_values() {
    for force_picker in [false, true] {
        let moved = ReviewCommand::move_to_folder(force_picker);
        let copied = ReviewCommand::copy_to_folder(force_picker);
        assert_eq!(moved.kind, ReviewCommandType::MoveToFolder);
        assert_eq!(copied.kind, ReviewCommandType::CopyToFolder);
        assert_eq!(moved.force_picker, force_picker);
        assert_eq!(copied.force_picker, force_picker);
        assert_eq!(moved.action_index, -1);
        assert_eq!(copied.action_index, -1);
    }
}
