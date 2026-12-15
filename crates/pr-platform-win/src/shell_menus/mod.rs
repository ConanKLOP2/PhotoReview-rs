//! `pr_platform_win::shell_menus`: the Win32 menus of `PhotoReview.Shell.Win32/Menus`. The menu MODEL is `pr_app::menus`; this module shows it with a native `TrackPopupMenuEx` menu
//! that the app paints itself (owner-draw, dark palette), so it does not depend on undocumented uxtheme ordinals. UI-thread code, `!Send`; `TrackPopupMenuEx` pumps messages, so the
//! window procedure is re-entered while a menu is open: no `RefCell` borrow is held across `PopupMenuHost::show`.

pub mod controller;
pub mod main_window;
pub mod mapping;
pub mod message_handler;
pub mod owner_draw;
pub mod owner_draw_style;
pub mod popup_host;
