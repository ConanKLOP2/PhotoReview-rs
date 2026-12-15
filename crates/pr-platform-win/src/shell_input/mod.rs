//! `pr_platform_win::shell_input`: the Win32 input layer of `PhotoReview.Shell.Win32/Input`.
//! UI-thread code (`!Send`); the window procedure re-enters the handler chain through nested `SendMessage`, so no `RefCell` borrow is held across a call that can reach the OS or the host.
//! The pure decisions are in `pr_app::input`; this module only decodes messages and wires those controllers to the window.

pub mod click_counter;
pub mod dispatch;
pub mod drop_target;
pub mod environment;
pub mod handlers;
pub mod main_window;
pub mod native;
pub mod surface;
