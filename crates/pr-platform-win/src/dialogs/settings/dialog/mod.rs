//! The Settings window; port of `PhotoReview.Shell.Win32/Dialogs/SettingsUi/SettingsDialog.cs`, 1512 lines, baseline `d92d6aae`).
//!
//! The C# class `SettingsDialog : NativeDialog` is ONE `SettingsContent` (this directory; it implements `DialogContent` and, through the weak adapter
//! `host::PageHost`, `SettingsPageHost`) wrapped by the handle `SettingsDialog` (`frame.rs`: the `NativeDialog` plus the content). The 1512 C# lines are cut at METHOD
//! boundaries, not at the plan's line numbers. One `impl SettingsContent` block per file.
//!
//! | file | C# members (baseline lines) |
//! |---|---|
//! | `frame` | `SettingsDialogOptions` (17-52), ids and fields (54-117), constructor and properties (119-196), `BuildItems`, `Flatten` (200-269), `OnInitialized`, `FocusExternalEditor` (271-331); the `DialogContent` impl and every forwarding method of the handle |
//! | `create` | `EnsurePageCreated`, `EnsureAllPagesCreated`, `IsPageCreated` (333-438) |
//! | `nav` | `ActivatePage`, `CyclePage`, `HandleKeyForTest`, `OnDialogKey` (566-631), `PageOf` (778) |
//! | `state` | `WorkingFields`, `ActionsJson`, `RefreshActionsJsonFromPages`, `SetActionsJson`, `LoadAll`, `CollectAll` (464-564) |
//! | `dirty` | the control accessors for pages and `RelayoutActivePage` (1097-1181, 1418) |
//! | `keybox` | `IsKeyBox`, `CaptureKey`, `HookKeyBox`, `KeyBoxProc`, `KeyBoxColors`, `IsKeyBoxId` (633-743, 1421) |
//! | `host` | Rust only: `PageHost`, the `SettingsPageHost` adapter (what `SettingsPageContext` is a facade of) |
//! | `apply` | `OnCommand`, `OnOk`, `TrySaveAll`, `ResetActivePage`, `ExportSettings`, `ImportSettings`, `ImportSettingsFrom`, `Warn` (745-776, 795-813, 834-907) |
//! | `validate` | `FocusField` (815-832) and the pure plan of a save result |
//! | `messages` | `Forward`, `ForwardProc`, `OnWindowMessage`, `PostToUi`, `OnLocalizerChanged`, `RefreshLocalizedTexts`, `ApplyTextsToControls` (909-1095) |
//! | `footer` | `Margin` .. `RowWidth`, the button rows, `PreferredClientSize`, `MinimumClientSize`, `LayoutControls`, `PlaceRow` (1183-1279) |
//! | `page_layout` | `OnScroll`, `LayoutPage`, `UpdateScrollBar`, `SetScroll`, `ScrollByBar`, `ScrollByWheel`, `EnsureVisible` (780-793, 1281-1410) |
//! | `surface` | `StaticTextColor`, `PageSurface` (1412-1416, 1424-1512) |
//! | `close` | `OnClosed` (440-462) |

pub mod apply;
pub mod close;
pub mod create;
pub mod dirty;
pub mod footer;
pub mod frame;
pub mod host;
pub mod keybox;
pub mod messages;
pub mod nav;
pub mod page_layout;
pub mod state;
pub mod surface;
pub mod validate;

pub use self::frame::{
    OpenUrlFn, PageHandle, SettingsContent, SettingsDialog, SettingsDialogArgs, SettingsDialogError,
    SettingsDialogOptions, ShowActionProfilesFn, StartExplorerFn,
};
