//! UI review capture of every native dialog (AGENTS.md "UI changes and UI review"): screenshots plus a geometry audit.
//!
//! Every test here is `#[ignore = "native: needs desktop"]` and returns at once unless `UI_REVIEW_OUT` names a folder. It never fails on a visual defect: a defect is
//! written to `<out>/violations.json` as `[{shot, rule, detail}]` and what could not be done to `<out>/manifest.json` (`notPossible`).
//!
//! How the windows are made: the real dialogs with fake services, themes through `pr_app::theme::set_active`, languages through `Localizer::set_current`, scales
//! through a synthetic `WM_DPICHANGED` (96 / 144 / 192 DPI), sizes through `SetWindowPos` between the dialog's own minimum track size and a large size. A dialog is
//! shown with `show_modeless` on a hidden owner, a `WH_CBT` hook of this thread vetoes every activation, and the window is moved to (-20000, -20000) at once, so
//! nothing takes the focus or stays on the user's screen; the picture is `PrintWindow`. Settings and data roots are isolated into `<out>/_data`.
//! Run: `cargo test -p pr-platform-win --locked --test ui_review_dialogs_shots -- --include-ignored --test-threads=1`.
#![cfg(windows)]
#![allow(clippy::too_many_lines, clippy::type_complexity)]

#[path = "common/dialogs_dialog_fixture.rs"]
mod fixture;
#[path = "common/dialogs_painter_fixture.rs"]
mod painter;
#[path = "common/mut3_png.rs"]
mod png;
#[path = "common/dialogs_recovery_fixture.rs"]
mod recovery_fx;
#[path = "common/settings_dialog_fixture.rs"]
mod settings_fx;

use std::any::Any;
use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use pr_app::localization::service::{CultureLookup, LocalizationPaths, LocalizationService};
use pr_app::presenters::recovery_presentation::RecoveryTimeFormatter;
use pr_app::presenters::recovery_window::{RecoveryChecker, RecoveryWindowOptions};
use pr_app::presenters::rename_prompt::{RenameCheck, RenamePromptPresenter};
use pr_app::presenters::secondary::{DiagnosticsDisplay, NumberFormatting};
use pr_app::theme::{self, Theme, ThemeChoice};
use pr_core::abstractions::{BatchReviewItem, SkippedEntry, SkippedKind};
use pr_core::file_actions::journal_line::JournalEntry;
use pr_core::file_actions::recovery_check::{
    RecoveryCheckResult, RecoveryPathCheck, RecoveryPathStatus, RecoveryVerdict,
};
use pr_core::file_actions::rename::RenameNamePolicy;
use pr_core::model::{FileOperationType, JournalState};
use pr_core::settings::app_settings::{AppSettings, EnglishSettingsTexts};
use pr_core::settings::external_editors::ExternalEditor;
use pr_core::settings::shortcuts::ReviewAction;
use pr_core::time::DateTimeUtc;
use pr_l10n::catalog::LanguageCatalog;
use pr_l10n::loader::UiCulture;
use pr_l10n::localizer::Localizer;
use pr_platform_win::dialogs::action_profiles::ActionProfilesDialog;
use pr_platform_win::dialogs::benchmark::layout as benchmark_layout;
use pr_platform_win::dialogs::benchmark::{BenchmarkDialog, BenchmarkOptions};
use pr_platform_win::dialogs::diagnostics::DiagnosticsDialog;
use pr_platform_win::dialogs::native::dialog::core::NativeDialog;
use pr_platform_win::dialogs::native::external_editors_dialog::ExternalEditorsDialog;
use pr_platform_win::dialogs::native::list_dialog::{ListDialog, ListDialogContent};
use pr_platform_win::dialogs::native::text_prompt_dialog::{self as text_prompt, TextPromptDialog};
use pr_platform_win::dialogs::recovery::{
    RecoveryDialog, RecoveryDialogSeams, RecoveryDialogServices, RecoveryTextSource,
};
use pr_platform_win::dialogs::rename_prompt::RenamePromptDialog;
use pr_platform_win::dialogs::settings::pages::general_appearance::AppearanceApplier;
use pr_platform_win::dialogs::zoom_prompt::{self as zoom_prompt, ZoomPromptDialog};
use pr_platform_win::win32::structs::{Hgdi, Hwnd, Point, Rect};
use pr_platform_win::win32::{api, comctl, dialog_native, messages};
use pr_test_support::{FakeFileSystem, RecordingLog};
use windows::Win32::Foundation::{LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HHOOK, MINMAXINFO, SetWindowsHookExW, UnhookWindowsHookEx, WH_CBT,
};

// ---- the matrix -----------------------------------------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Size {
    Default,
    Min,
    Large,
}

#[derive(Clone, Copy, Debug)]
struct Combo {
    theme: Theme,
    lang: &'static str,
    scale: u32,
    size: Size,
    hostile: bool,
    png: bool,
}

fn theme_slug(theme: Theme) -> &'static str {
    match theme {
        Theme::IosLight => "ios-light",
        Theme::IosDark => "ios-dark",
        Theme::ClassicDark => "classic-dark",
    }
}

impl Combo {
    fn tag(&self) -> String {
        format!(
            "{}__{}__{}{}{}",
            theme_slug(self.theme),
            self.lang,
            self.scale,
            match self.size {
                Size::Default => "",
                Size::Min => "__min",
                Size::Large => "__large",
            },
            if self.hostile { "__hostile" } else { "" }
        )
    }
}

/// All themes x both languages at 100 %; then scales with two themes; then hostile data with two themes; then sizes (resizable dialogs only).
fn matrix() -> Vec<Combo> {
    let mut all = Vec::new();
    let base = |theme, lang, scale, size, hostile, png| Combo {
        theme,
        lang,
        scale,
        size,
        hostile,
        png,
    };
    for theme in [Theme::IosLight, Theme::IosDark, Theme::ClassicDark] {
        for lang in ["en", "vi"] {
            all.push(base(theme, lang, 100, Size::Default, false, true));
        }
    }
    for scale in [150, 200] {
        for theme in [Theme::IosLight, Theme::ClassicDark] {
            for lang in ["en", "vi"] {
                // The Vietnamese scaled scenes are measured (violations.json) but not written: they differ from `en` only by text length.
                all.push(base(theme, lang, scale, Size::Default, false, lang == "en"));
            }
        }
    }
    for theme in [Theme::IosLight, Theme::ClassicDark] {
        for lang in ["en", "vi"] {
            all.push(base(theme, lang, 100, Size::Default, true, true));
        }
    }
    all.push(base(Theme::IosLight, "en", 200, Size::Default, true, true));
    // Overflowing lists (scroll bars) in iOS dark too.
    all.push(base(Theme::IosDark, "en", 100, Size::Default, true, true));
    for scale in [100, 150, 200] {
        for size in [Size::Min, Size::Large] {
            all.push(base(Theme::IosLight, "en", scale, size, false, true));
        }
    }
    // The minimum size with Vietnamese texts at every scale (column headers and wrapped paths are the tightest there).
    for scale in [100, 150, 200] {
        all.push(base(Theme::ClassicDark, "vi", scale, Size::Min, false, true));
    }
    all.push(base(Theme::ClassicDark, "en", 100, Size::Large, true, true));
    all
}

// ---- output and the global record ---------------------------------------------------------------------------------------------------------------------

fn out_dir() -> Option<PathBuf> {
    std::env::var_os("UI_REVIEW_OUT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

#[derive(Default)]
struct Record {
    shots: Vec<serde_json::Value>,
    geometry_only: Vec<String>,
    violations: Vec<serde_json::Value>,
    seen: HashSet<(String, String, String)>,
    not_possible: Vec<String>,
}

static RECORD: Mutex<Option<Record>> = Mutex::new(None);

fn with_record<T>(f: impl FnOnce(&mut Record) -> T) -> T {
    let mut guard = RECORD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(guard.get_or_insert_with(Record::default))
}

fn violation(shot: &str, rule: &str, detail: String) {
    with_record(|r| {
        if r.seen.insert((shot.to_owned(), rule.to_owned(), detail.clone())) {
            r.violations
                .push(serde_json::json!({ "shot": shot, "rule": rule, "detail": detail }));
        }
    });
}

fn not_possible(text: &str) {
    with_record(|r| {
        if !r.not_possible.iter().any(|t| t == text) {
            r.not_possible.push(text.to_owned());
        }
    });
}

fn flush(out: &Path) {
    with_record(|r| {
        let _ = std::fs::write(
            out.join("violations.json"),
            serde_json::to_string_pretty(&r.violations).unwrap_or_default(),
        );
        let manifest = serde_json::json!({
            "shots": r.shots,
            "geometryOnly": r.geometry_only,
            "notPossible": r.not_possible,
            "violationCount": r.violations.len(),
        });
        let _ = std::fs::write(
            out.join("manifest.json"),
            serde_json::to_string_pretty(&manifest).unwrap_or_default(),
        );
    });
}

fn init_env(out: &Path) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let data = out.join("_data");
        let _ = std::fs::create_dir_all(&data);
        // SAFETY: runs once at the start of the first test, before the test opens any window or starts a thread of its own; nothing reads the environment concurrently.
        unsafe {
            std::env::set_var("PHOTOREVIEW_RS_DATA_ROOT", &data);
            std::env::set_var("PHOTOREVIEW_RS_ISOLATE_CONFIG", "1");
        }
    });
}

// ---- STA thread, activation veto, guards ----------------------------------------------------------------------------------------------------------------

fn run_sta<T: Send + 'static>(body: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    let worker = std::thread::Builder::new()
        .name("ui-review-sta".into())
        .spawn(move || {
            // SAFETY: plain arguments; CoUninitialize below pairs with a successful call on this same thread.
            let ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
            let result = catch_unwind(AssertUnwindSafe(body));
            if ok {
                // SAFETY: balances the successful CoInitializeEx above.
                unsafe { CoUninitialize() };
            }
            let _ = tx.send(result);
        })
        .expect("spawn the review thread");
    let result = rx
        .recv_timeout(Duration::from_secs(2400))
        .expect("the review thread did not finish in 40 minutes");
    worker.join().expect("join the review thread");
    match result {
        Ok(value) => value,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

// SAFETY: the system calls this WH_CBT hook procedure with its documented signature; it reads only its integer arguments and touches no pointer.
unsafe extern "system" fn veto_activation(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    const HCBT_ACTIVATE: i32 = 5;
    if code == HCBT_ACTIVATE {
        return LRESULT(1); // a non-zero answer prevents the activation
    }
    // SAFETY: forwards the hook arguments unchanged to the next hook of the chain.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// A thread-local `WH_CBT` hook that vetoes every window activation of this thread while it lives.
struct NoActivation(Option<HHOOK>);
impl NoActivation {
    fn install() -> Self {
        // SAFETY: the hook procedure is a `'static` function with the HOOKPROC signature; the hook is limited to this thread and removed in `Drop`.
        let hook = unsafe { SetWindowsHookExW(WH_CBT, Some(veto_activation), None, GetCurrentThreadId()) }.ok();
        if hook.is_none() {
            not_possible(
                "the WH_CBT activation veto could not be installed: dialogs may have been activated (offscreen)",
            );
        }
        Self(hook)
    }
}
impl Drop for NoActivation {
    fn drop(&mut self) {
        if let Some(hook) = self.0.take() {
            // SAFETY: the handle came from SetWindowsHookExW on this thread and is removed once.
            let _ = unsafe { UnhookWindowsHookEx(hook) };
        }
    }
}

struct Restore {
    localizer: Arc<Localizer>,
}
impl Drop for Restore {
    fn drop(&mut self) {
        Localizer::set_current(Arc::clone(&self.localizer));
        theme::set_active(Theme::ClassicDark);
    }
}

fn localizer(lang: &str) -> Arc<Localizer> {
    let mut warnings = Vec::new();
    let english = LanguageCatalog::try_parse(
        include_str!("../../../assets/languages/en.json"),
        "en.json",
        &mut warnings,
    )
    .expect("en catalog");
    let overlays = if lang == "vi" {
        vec![
            LanguageCatalog::try_parse(
                include_str!("../../../assets/languages/vi.json"),
                "vi.json",
                &mut warnings,
            )
            .expect("vi catalog"),
        ]
    } else {
        Vec::new()
    };
    Arc::new(Localizer::create(&english, &overlays, &warnings))
}

// ---- one scene -------------------------------------------------------------------------------------------------------------------------------------------

struct Scene {
    native: NativeDialog,
    _keep: Vec<Box<dyn Any>>,
    /// Calls `snap(variant)` once per state worth a picture (a Settings page, the error line, ...).
    drive: Box<dyn Fn(&mut dyn FnMut(&str))>,
}

fn simple(native: NativeDialog, keep: Vec<Box<dyn Any>>) -> Scene {
    Scene {
        native,
        _keep: keep,
        drive: Box::new(|snap| snap("main")),
    }
}

const GW_CHILD: u32 = 5;
const GW_HWNDNEXT: u32 = 2;
const GWL_STYLE: i32 = -16;

fn park(hwnd: Hwnd) {
    let _ = api::user32::set_window_pos(
        hwnd,
        0,
        -20000,
        -20000,
        0,
        0,
        messages::SWP_NOSIZE | messages::SWP_NOZORDER | messages::SWP_NOACTIVATE,
    );
}

fn set_dpi(native: &NativeDialog, dpi: u32) {
    let frame = fixture::window_rect(native.hwnd());
    let current = native.dpi() as i32;
    let suggested = RECT {
        left: frame.left,
        top: frame.top,
        right: frame.left + (frame.right - frame.left) * dpi as i32 / current,
        bottom: frame.top + (frame.bottom - frame.top) * dpi as i32 / current,
    };
    // SAFETY: WM_DPICHANGED synchronously reads the live suggested RECT; the packed DPI carries the same nonzero X and Y values.
    unsafe {
        dialog_native::user32::send_message(
            native.hwnd(),
            messages::WM_DPICHANGED,
            ((dpi << 16) | dpi) as usize,
            (&suggested as *const RECT) as isize,
        );
    }
}

fn is_resizable(hwnd: Hwnd) -> bool {
    (api::user32::get_window_long_ptr(hwnd, GWL_STYLE) as u32) & 0x0004_0000 != 0
}

fn apply_size(native: &NativeDialog, size: Size) {
    let mut info = MINMAXINFO::default();
    // SAFETY: WM_GETMINMAXINFO fills the live MINMAXINFO during this synchronous send.
    unsafe {
        dialog_native::user32::send_message(native.hwnd(), 0x0024, 0, (&mut info as *mut MINMAXINFO) as isize);
    }
    let (min_w, min_h) = (info.ptMinTrackSize.x.max(200), info.ptMinTrackSize.y.max(120));
    let (w, h) = match size {
        Size::Default => return,
        Size::Min => (min_w, min_h),
        Size::Large => (min_w * 3 / 2, (min_h * 3 / 2).min(740).max(min_h)),
    };
    let _ = api::user32::set_window_pos(
        native.hwnd(),
        0,
        -20000,
        -20000,
        w,
        h,
        messages::SWP_NOZORDER | messages::SWP_NOACTIVATE,
    );
}

// ---- geometry audit -------------------------------------------------------------------------------------------------------------------------------------

struct Node {
    hwnd: Hwnd,
    parent: Hwnd,
    class: String,
    style: u32,
    text: String,
    rect: Rect,
    visible_children: usize,
}

fn rect_in(dialog: Hwnd, hwnd: Hwnd) -> Rect {
    let rect = fixture::window_rect(hwnd);
    let mut tl = Point {
        x: rect.left,
        y: rect.top,
    };
    let mut br = Point {
        x: rect.right,
        y: rect.bottom,
    };
    dialog_native::user32::screen_to_client(dialog, &mut tl);
    dialog_native::user32::screen_to_client(dialog, &mut br);
    Rect {
        left: tl.x,
        top: tl.y,
        right: br.x,
        bottom: br.y,
    }
}

fn walk(dialog: Hwnd, parent: Hwnd, out: &mut Vec<Node>) {
    let mut child = dialog_native::user32::get_window(parent, GW_CHILD);
    while child != 0 {
        let current = child;
        child = dialog_native::user32::get_window(current, GW_HWNDNEXT);
        if !api::user32::is_window_visible(current) {
            continue;
        }
        out.push(Node {
            hwnd: current,
            parent,
            class: comctl::user32::get_class_name(current).unwrap_or_default(),
            style: api::user32::get_window_long_ptr(current, GWL_STYLE) as u32,
            text: dialog_native::user32::get_window_text(current),
            rect: rect_in(dialog, current),
            visible_children: 0,
        });
        walk(dialog, current, out);
    }
}

fn font_of(hwnd: Hwnd, fallback: Hgdi) -> Hgdi {
    // SAFETY: WM_GETFONT carries no pointers.
    let font = unsafe { dialog_native::user32::send_message(hwnd, dialog_native::WM_GETFONT, 0, 0) };
    if font == 0 { fallback } else { font }
}

/// (width, height) the text needs in the font of `hwnd`: one pass without wrapping, or word-wrapped at `wrap`.
fn measure(hwnd: Hwnd, text: &str, wrap: Option<i32>, fallback: Hgdi) -> (i32, i32) {
    let dc = dialog_native::user32::get_dc(hwnd);
    let old = dialog_native::gdi32::select_object(dc, font_of(hwnd, fallback));
    let mut rect = Rect {
        right: wrap.unwrap_or(100_000).max(1),
        ..Default::default()
    };
    let mut flags = dialog_native::DT_CALCRECT | dialog_native::DT_NOPREFIX;
    if wrap.is_some() {
        flags |= dialog_native::DT_WORDBREAK;
    }
    dialog_native::user32::draw_text(dc, text, &mut rect, flags);
    dialog_native::gdi32::select_object(dc, old);
    dialog_native::user32::release_dc(hwnd, dc);
    (rect.right - rect.left, rect.bottom - rect.top)
}

fn list_rows(list: Hwnd) -> Vec<String> {
    // SAFETY: LB_GETCOUNT has integer arguments only.
    let count = unsafe { dialog_native::user32::send_message(list, dialog_native::LB_GETCOUNT, 0, 0) };
    (0..count.clamp(0, 2000))
        .filter_map(|index| {
            // SAFETY: LB_GETTEXTLEN has integer arguments only.
            let len =
                unsafe { dialog_native::user32::send_message(list, dialog_native::LB_GETTEXTLEN, index as usize, 0) };
            if len < 0 {
                return None;
            }
            let mut buffer = vec![0u16; len as usize + 2];
            // SAFETY: the buffer holds the length LB_GETTEXTLEN reported plus a terminator and lives through this synchronous send.
            unsafe {
                dialog_native::user32::send_message(
                    list,
                    dialog_native::LB_GETTEXT,
                    index as usize,
                    buffer.as_mut_ptr() as isize,
                );
            }
            let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
            Some(String::from_utf16_lossy(&buffer[..end]))
        })
        .collect()
}

fn excerpt(text: &str) -> String {
    let mut short: String = text.chars().take(40).collect();
    if text.chars().count() > 40 {
        short.push_str("...");
    }
    short.replace(['\r', '\n'], " ")
}

fn intersect(a: &Rect, b: &Rect) -> (i32, i32) {
    (
        a.right.min(b.right) - a.left.max(b.left),
        a.bottom.min(b.bottom) - a.top.max(b.top),
    )
}

/// Control outside the client area, overlap, text wider than its box with the real font, element under a scroll bar, window taller than the CI screen.
fn audit(native: &NativeDialog, shot: &str, scene_key: &str) -> usize {
    let dialog = native.hwnd();
    let before = with_record(|r| r.violations.len());
    let scale = f64::from(native.dpi()) / 96.0;
    let px = |n: f64| (n * scale).round() as i32;
    let fallback = native.body_font();
    let window = fixture::window_rect(dialog);
    if window.bottom - window.top >= 768 {
        violation(
            scene_key,
            "window-height-over-768",
            format!(
                "window rectangle {}x{} px: the CI screen caps a requested window at 768 px high",
                window.right - window.left,
                window.bottom - window.top
            ),
        );
    }
    let client = fixture::client_rect(dialog);
    let (cw, ch) = (client.right - client.left, client.bottom - client.top);
    let mut nodes = Vec::new();
    walk(dialog, dialog, &mut nodes);
    let counts: Vec<usize> = nodes
        .iter()
        .map(|n| nodes.iter().filter(|c| c.parent == n.hwnd).count())
        .collect();
    for (node, count) in nodes.iter_mut().zip(counts) {
        node.visible_children = count;
    }
    // Hosts that scroll their content vertically: the page viewports (ids 110..130) of Settings.
    let scroll_hosts: Vec<Hwnd> = (110..130).map(|id| native.item(id)).filter(|&h| h != 0).collect();
    let scroll_bars: Vec<&Node> = nodes.iter().filter(|n| n.class == "ScrollBar").collect();
    let name = |n: &Node| {
        format!(
            "{} '{}' id {}",
            n.class,
            excerpt(&n.text),
            dialog_native::user32::get_dlg_ctrl_id(n.hwnd)
        )
    };
    for node in &nodes {
        let r = node.rect;
        if r.right <= r.left || r.bottom <= r.top {
            continue;
        }
        if node.parent == dialog {
            if r.left < 0 || r.top < 0 || r.right > cw || r.bottom > ch {
                violation(
                    shot,
                    "outside-client",
                    format!(
                        "{} at ({},{})-({},{}) lies outside the client area {}x{}",
                        name(node),
                        r.left,
                        r.top,
                        r.right,
                        r.bottom,
                        cw,
                        ch
                    ),
                );
            }
        } else if let Some(parent) = nodes.iter().find(|p| p.hwnd == node.parent) {
            let p = parent.rect;
            let scrolls = scroll_hosts.contains(&parent.hwnd);
            if r.left < p.left || r.right > p.right || (!scrolls && (r.top < p.top || r.bottom > p.bottom)) {
                violation(
                    shot,
                    "outside-parent",
                    format!(
                        "{} at ({},{})-({},{}) leaves its parent {} ({},{})-({},{})",
                        name(node),
                        r.left,
                        r.top,
                        r.right,
                        r.bottom,
                        name(parent),
                        p.left,
                        p.top,
                        p.right,
                        p.bottom
                    ),
                );
            }
        }
        let is_group = node.class == "Button" && node.style & 0xF == 7;
        let leaf = node.visible_children == 0 && !is_group;
        if !leaf {
            continue;
        }
        let width = r.right - r.left;
        let height = r.bottom - r.top;
        // Text that does not fit its box, measured with the real font of the control.
        match node.class.as_str() {
            "Static" if !node.text.is_empty() => {
                let kind = node.style & 0x1F;
                if matches!(kind, 0 | 1 | 2 | 0x0B | 0x0C) {
                    let single = kind == 0x0C || node.style & 0xC000 != 0;
                    if single {
                        let (w, _) = measure(node.hwnd, &node.text, None, fallback);
                        if w > width {
                            violation(
                                shot,
                                "text-clipped",
                                format!("{}: one-line text needs {w} px, the box is {width} px", name(node)),
                            );
                        }
                    } else {
                        let (w, h) = measure(node.hwnd, &node.text, Some(width), fallback);
                        if h > height + 1 || w > width + 1 {
                            violation(
                                shot,
                                "text-clipped",
                                format!(
                                    "{}: wrapped text needs {w}x{h} px, the box is {width}x{height} px",
                                    name(node)
                                ),
                            );
                        }
                    }
                }
            }
            "Button" if !node.text.is_empty() => {
                let kind = node.style & 0xF;
                let (w, _) = measure(node.hwnd, &node.text, None, fallback);
                let need = match kind {
                    0 | 1 | 0xB => w + px(8.0),
                    2..=6 | 9 => w + px(20.0),
                    _ => 0,
                };
                if need > width && !(matches!(kind, 2..=6 | 9) && node.style & 0x2000 != 0) {
                    violation(
                        shot,
                        "text-clipped",
                        format!(
                            "{}: text needs about {need} px (text {w} + chrome), the box is {width} px",
                            name(node)
                        ),
                    );
                }
            }
            "Edit" => {
                let (_, h) = measure(node.hwnd, "Ag", None, fallback);
                if h > height {
                    violation(
                        shot,
                        "text-clipped",
                        format!(
                            "{}: one text line needs {h} px, the box is {height} px high",
                            name(node)
                        ),
                    );
                }
            }
            "ComboBox" if !node.text.is_empty() => {
                let (w, _) = measure(node.hwnd, &node.text, None, fallback);
                if w + px(26.0) > width {
                    violation(
                        shot,
                        "text-clipped",
                        format!(
                            "{}: selected text needs about {} px, the box is {width} px",
                            name(node),
                            w + px(26.0)
                        ),
                    );
                }
            }
            "ListBox" if node.style & 0x40 != 0 => {
                let client = fixture::client_rect(node.hwnd);
                let avail = client.right - client.left - px(8.0);
                let rows = list_rows(node.hwnd);
                let mut clipped = 0;
                let mut worst: (i32, String) = (0, String::new());
                for row in &rows {
                    let (w, _) = measure(node.hwnd, row, None, fallback);
                    if w > avail {
                        clipped += 1;
                        if w > worst.0 {
                            worst = (w, excerpt(row));
                        }
                    }
                }
                if clipped > 0 {
                    violation(
                        shot,
                        "list-row-clipped",
                        format!(
                            "{}: {clipped} of {} rows are wider than the list ({avail} px usable); widest {} px: {}",
                            name(node),
                            rows.len(),
                            worst.0,
                            worst.1
                        ),
                    );
                }
            }
            _ => {}
        }
        // Under a scroll bar.
        for bar in &scroll_bars {
            if bar.hwnd != node.hwnd {
                let (w, h) = intersect(&r, &bar.rect);
                if w > 0 && h > 0 && node.parent != bar.hwnd {
                    violation(
                        shot,
                        "under-scrollbar",
                        format!("{} overlaps the scroll bar {} by {w}x{h} px", name(node), name(bar)),
                    );
                }
            }
        }
    }
    // Overlap of visible leaf siblings (2 px tolerance for rounding).
    let leaves: Vec<&Node> = nodes
        .iter()
        .filter(|n| {
            n.visible_children == 0
                && !(n.class == "Button" && n.style & 0xF == 7)
                && !(n.class == "Static" && n.text.is_empty())
                && n.class != "ScrollBar"
                && n.rect.right > n.rect.left
                && n.rect.bottom > n.rect.top
        })
        .collect();
    for (i, a) in leaves.iter().enumerate() {
        for b in &leaves[i + 1..] {
            if a.parent != b.parent {
                continue;
            }
            let (w, h) = intersect(&a.rect, &b.rect);
            if w >= 2 && h >= 2 {
                violation(
                    shot,
                    "overlap",
                    format!("{} and {} overlap by {w}x{h} px", name(a), name(b)),
                );
            }
        }
    }
    with_record(|r| r.violations.len()) - before
}

// ---- running a combo ---------------------------------------------------------------------------------------------------------------------------------

fn write_png(path: &Path, shot: &painter::Shot) {
    let w = shot.width.max(1) as u32;
    let bytes = png::png(w, shot.height.max(1) as u32, false, |x, y| {
        let c = shot.rgb[(y * w + x) as usize];
        [(c >> 16) as u8, (c >> 8) as u8, c as u8, 255]
    });
    let _ = std::fs::write(path, bytes);
}

/// Runs `build` for one combo and snaps every state its `drive` names. `Ok(false)` = skipped (a size on a fixed-size dialog).
fn run_combo(out: &Path, surface: &str, combo: &Combo, build: &dyn Fn(&Combo) -> Scene) -> bool {
    theme::set_active(combo.theme);
    Localizer::set_current(localizer(combo.lang));
    let _veto = NoActivation::install();
    let scene = build(combo);
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        scene
            .native
            .show_modeless(0, None, None, None) // no owner: `Shot::capture` climbs to the top-level parent and an owner would be captured instead
            .expect("show the dialog");
        let hwnd = scene.native.hwnd();
        park(hwnd);
        painter::drain(hwnd);
        if combo.scale != 100 {
            set_dpi(&scene.native, 96 * combo.scale / 100);
            park(hwnd);
            painter::drain(hwnd);
            if scene.native.dpi() != 96 * combo.scale / 100 {
                violation(
                    &format!("{surface}__{}", combo.tag()),
                    "scale-not-applied",
                    format!(
                        "WM_DPICHANGED to {} DPI left the dialog at {} DPI",
                        96 * combo.scale / 100,
                        scene.native.dpi()
                    ),
                );
            }
        }
        if combo.size != Size::Default {
            if !is_resizable(hwnd) {
                return false;
            }
            apply_size(&scene.native, combo.size);
            painter::drain(hwnd);
        }
        let mut first = true;
        let mut snap = |variant: &str| {
            let hwnd = scene.native.hwnd();
            park(hwnd);
            painter::drain(hwnd);
            let key = format!("{surface}__{variant}__{}", combo.tag());
            let found = audit(&scene.native, &key, &format!("{surface}__{}", combo.tag()));
            let shot = painter::Shot::capture(hwnd);
            let (w, h) = (shot.width, shot.height);
            let primary = std::mem::replace(&mut first, false);
            // Disk policy (PNGs are stored uncompressed): every state at the base matrix, the first state elsewhere.
            let base = combo.scale == 100 && combo.size == Size::Default && !combo.hostile;
            // The refused zoom value is a second state, and its border must be seen at every scale.
            let zoom_error = surface.starts_with("zoom-prompt") && variant == "error" && !combo.hostile;
            if combo.png
                && (base
                    || primary
                    || zoom_error
                    || surface.starts_with("settings")
                        && (combo.size == Size::Default
                            || combo.size == Size::Min && variant.starts_with("page5-files")))
            {
                let file = out.join(format!("{key}.png"));
                write_png(&file, &shot);
                let note = format!(
                    "{found} geometry violation(s); window {w}x{h} px at {} DPI",
                    scene.native.dpi()
                );
                with_record(|r| {
                    r.shots.push(serde_json::json!({
                        "file": file.to_string_lossy(),
                        "surface": format!("{surface}/{variant}"),
                        "theme": theme_slug(combo.theme),
                        "language": combo.lang,
                        "scale": format!("{}%", combo.scale),
                        "size": format!("{w}x{h} window px{}{}",
                            match combo.size { Size::Default => "", Size::Min => " (minimum)", Size::Large => " (large)" },
                            if combo.hostile { ", hostile data" } else { "" }),
                        "note": note,
                    }));
                });
            } else {
                with_record(|r| {
                    r.geometry_only
                        .push(format!("{key}: {found} violation(s), window {w}x{h} px"))
                });
            }
        };
        (scene.drive)(&mut snap);
        true
    }));
    if scene.native.hwnd() != 0 {
        scene.native.close();
        painter::drain(0);
    }
    match outcome {
        Ok(done) => done,
        Err(payload) => {
            let message = payload
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                .unwrap_or_else(|| "non-text panic".to_owned());
            violation(
                &format!("{surface}__{}", combo.tag()),
                "capture-error",
                format!("the scene failed before it was captured: {message}"),
            );
            true
        }
    }
}

/// `UI_REVIEW_ONLY` (comma separated substrings of `<surface>__<combo tag>`) re-runs part of the matrix, e.g. after a run that ran out of memory.
fn selected(scene: &str) -> bool {
    std::env::var("UI_REVIEW_ONLY")
        .ok()
        .is_none_or(|only| only.split(',').any(|part| !part.is_empty() && scene.contains(part)))
}

/// Runs the whole matrix of one surface.
fn run_surface(out: &Path, surface: &str, only: impl Fn(&Combo) -> bool, build: &dyn Fn(&Combo) -> Scene) {
    let mut skipped_sizes = false;
    for combo in matrix()
        .iter()
        .filter(|c| only(c) && selected(&format!("{surface}__{}", c.tag())))
    {
        if !run_combo(out, surface, combo, build) {
            skipped_sizes = true;
        }
    }
    if skipped_sizes {
        not_possible(&format!(
            "{surface}: the dialog has a fixed size (no WS_THICKFRAME): the minimum and large size scenes do not apply"
        ));
    }
    flush(out);
}

fn setup() -> Option<(PathBuf, Restore)> {
    let out = out_dir()?;
    let _ = std::fs::create_dir_all(&out);
    init_env(&out);
    Some((
        out,
        Restore {
            localizer: Localizer::current(),
        },
    ))
}

// ---- hostile data ----------------------------------------------------------------------------------------------------------------------------------------

fn long_name(stem: &str, n: usize) -> String {
    format!("{}{}", stem, "_very_long_file_name_segment".repeat(n))
}

fn long_path(depth: usize) -> String {
    let mut path = String::from(r"C:\Users\Photographer\Pictures");
    for i in 0..depth {
        path.push_str(&format!(r"\Wedding_2026_Session_{i}_Final_Selects_Retouched"));
    }
    path.push_str(r"\IMG_0042_edit_final_v3_export_for_print_and_web.JPG");
    path
}

fn grouped(value: i64) -> String {
    let digits = value.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if value < 0 { format!("-{out}") } else { out }
}

struct Numbers;
impl NumberFormatting for Numbers {
    fn grouped_i64(&self, value: i64) -> String {
        grouped(value)
    }
    fn grouped_f64(&self, value: f64) -> String {
        grouped(value as i64)
    }
    fn percent_one_decimal(&self, ratio: f64) -> String {
        format!("{:.1}%", ratio * 100.0)
    }
}

fn editors(count: usize, hostile: bool) -> Vec<ExternalEditor> {
    (0..count)
        .map(|i| ExternalEditor {
            id: format!("ed{i}"),
            name: if hostile {
                long_name(&format!("Editor {i} "), 6)
            } else {
                ["Lightroom Classic", "Topaz Photo AI", "DxO PhotoLab", "Capture One"][i % 4].to_owned()
            },
            path: if hostile {
                long_path(6)
            } else {
                format!(r"C:\Program Files\Editor{i}\editor{i}.exe")
            },
            arguments: if hostile {
                format!("--open \"{{file}}\" --profile {}", "x".repeat(300))
            } else {
                ExternalEditor::DEFAULT_ARGUMENTS.to_owned()
            },
        })
        .collect()
}

// ---- Settings --------------------------------------------------------------------------------------------------------------------------------------------

struct FixedAppearance(ThemeChoice);
impl AppearanceApplier for FixedAppearance {
    fn apply(&self, _: ThemeChoice) {}
    fn current(&self) -> ThemeChoice {
        self.0
    }
}

fn slug(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

struct KnownCultures;
impl CultureLookup for KnownCultures {
    fn lookup(&self, name: &str) -> Option<UiCulture> {
        matches!(name, "en" | "vi").then(|| UiCulture::from_name(name))
    }
}

/// A localization service over an empty in-memory disk: only the built-in choices are listed.
fn localization() -> Arc<Mutex<LocalizationService>> {
    let shipped = PathBuf::from(r"C:\App\Languages");
    let disk = FakeFileSystem::new();
    disk.add_dir(&shipped);
    Arc::new(Mutex::new(LocalizationService::new(
        Arc::new(disk),
        LocalizationPaths {
            shipped_dir: shipped,
            user_languages_dir: PathBuf::from(r"C:\App\UserLanguages"),
        },
        UiCulture::from_name("en"),
        Arc::new(KnownCultures),
        Arc::new(RecordingLog::new()),
    )))
}

fn settings_scene(combo: &Combo, follow_windows: bool) -> Scene {
    let mut settings = AppSettings::new(&EnglishSettingsTexts);
    if combo.hostile {
        settings.external_editor_path = long_path(8);
        settings.external_editors = editors(60, true);
        settings.default_external_editor_id = "ed3".to_owned();
        settings.last_move_to_folder = Some(long_path(8));
        settings.last_copy_to_folder = Some(long_path(8));
        settings.image_cache_capacity_bytes = i64::MAX;
        settings.memory_reserve_bytes = i64::MAX;
        settings.preview_disk_cache_capacity_bytes = i64::MAX;
        settings.source_bytes_capacity_bytes = i64::MAX;
        settings.preload_worker_count = 999_999;
        settings.preload_forward_count = 999_999;
        settings.preload_backward_count = 999_999;
        settings.toolbar_auto_hide_delay_ms = i32::MAX;
        settings.image_transition_ms = i32::MAX;
        settings.actions = (0..40)
            .map(|i| {
                let mut a = ReviewAction::new(long_name(&format!("Action {i} "), 4));
                a.destination = long_path(5);
                a
            })
            .collect();
    }
    let mut args = settings_fx::args();
    // With a localization service, as in the app, the General page starts with the Language group.
    args.presenter.localization = Some(localization());
    args.current = settings;
    args.options.version = Some(if combo.hostile {
        "9999.9999.9999.99999-hostile-build-with-a-very-long-version-label".to_owned()
    } else {
        "1.2.3.4567".to_owned()
    });
    let choice = if follow_windows {
        ThemeChoice::IosAuto
    } else {
        match combo.theme {
            Theme::IosLight => ThemeChoice::IosLight,
            Theme::IosDark => ThemeChoice::IosDark,
            Theme::ClassicDark => ThemeChoice::ClassicDark,
        }
    };
    args.options.appearance = Some(Rc::new(FixedAppearance(choice)));
    let dialog = pr_platform_win::dialogs::settings::dialog::SettingsDialog::new(args).expect("Settings dialog");
    let native = dialog.native().clone();
    let handle = dialog.clone();
    Scene {
        native,
        _keep: vec![Box::new(dialog)],
        drive: Box::new(move |snap| {
            let d = &handle;
            let pages = if follow_windows { 1 } else { d.page_count() };
            for index in 0..pages {
                d.activate_page(index as i32, false, true);
                painter::drain(0);
                let key = slug(&d.page_key(index).unwrap_or_else(|| format!("page{index}")));
                snap(&format!("page{index}-{key}"));
                if d.content_height(index) > d.viewport_height() {
                    // To the very end (a wheel delta of -32760 is far more than any page): `ensure_visible` of the last control stops above the bottom
                    // edge of its group box.
                    // SAFETY: integer-only wheel message sent synchronously to the test-owned dialog.
                    unsafe {
                        dialog_native::user32::send_message(
                            d.hwnd(),
                            0x020a,
                            usize::from((-32_760_i16) as u16) << 16,
                            0,
                        );
                    }
                    painter::drain(0);
                    snap(&format!("page{index}-{key}-bottom"));
                }
            }
        }),
    }
}

#[test]
#[ignore = "native: needs desktop"]
fn review_settings_every_page() {
    let Some((out, _restore)) = setup() else { return };
    run_sta(move || {
        let _styles = fixture::activate_visual_styles();
        run_surface(&out, "settings", |_| true, &|c| settings_scene(c, false));
        // iOS (follow Windows) is the choice IosAuto: the General page with that choice, resolved to light and to dark.
        run_surface(
            &out,
            "settings-follow-windows",
            |c| c.scale == 100 && c.size == Size::Default && !c.hostile && c.theme != Theme::ClassicDark,
            &|c| settings_scene(c, true),
        );
        not_possible(
            "iOS (follow Windows) has no draw path of its own: `IosAuto` resolves to IosLight or IosDark before any window paints; only the Appearance combo of the General page differs and it is captured in settings-follow-windows",
        );
    });
}

// ---- the other dialogs ---------------------------------------------------------------------------------------------------------------------------------

#[test]
#[ignore = "native: needs desktop"]
fn review_external_editors_and_prompts() {
    let Some((out, _restore)) = setup() else { return };
    run_sta(move || {
        let _styles = fixture::activate_visual_styles();
        run_surface(&out, "external-editors", |_| true, &|c| {
            let list = editors(if c.hostile { 230 } else { 4 }, c.hostile);
            let dialog = ExternalEditorsDialog::new(&list, Some("ed1"), None, None, None, None);
            simple(dialog.native().clone(), vec![Box::new(dialog)])
        });
        run_surface(&out, "text-prompt-add-editor", |_| true, &|c| {
            let (title, label) = (
                pr_l10n::tr::dialog_external_editor_name_title(),
                pr_l10n::tr::dialog_external_editor_name_label(),
            );
            let initial = if c.hostile {
                long_name("Editor ", 30)
            } else {
                "Lightroom Classic".to_owned()
            };
            let label = if c.hostile {
                format!("{label} {}", long_name("", 12))
            } else {
                label
            };
            let dialog = TextPromptDialog::new(&title, &label, &initial, None);
            let _ = (text_prompt::EDIT_ID, text_prompt::LABEL_ID);
            simple(dialog.native().clone(), vec![Box::new(dialog)])
        });
        run_surface(&out, "list-choose-default-editor", |_| true, &|c| {
            let loc = Localizer::current();
            let lines: Vec<String> = editors(if c.hostile { 230 } else { 4 }, c.hostile)
                .iter()
                .map(ExternalEditor::display_name)
                .collect();
            let content = ListDialogContent::for_choice(
                &pr_l10n::tr::dialog_external_editor_set_default_title(),
                &pr_l10n::tr::dialog_external_editor_set_default_intro(),
                &lines,
                1,
                &loc,
            );
            let list = Rc::new(ListDialog::new(content));
            simple(NativeDialog::new(list.clone()), vec![Box::new(list)])
        });
        run_surface(&out, "list-skipped-files", |_| true, &|c| {
            let count = if c.hostile { 240 } else { 4 };
            let entries: Vec<SkippedEntry> = (0..count)
                .map(|i| SkippedEntry {
                    path: PathBuf::from(if c.hostile {
                        long_path(6)
                    } else {
                        format!(r"C:\photos\IMG_{i:04}.jpg")
                    }),
                    reason: if c.hostile {
                        "The process cannot access the file because it is being used by another process. ".repeat(4)
                    } else {
                        "Access to the path is denied.".to_owned()
                    },
                    kind: if i % 3 == 2 {
                        SkippedKind::ListingInterrupted
                    } else {
                        SkippedKind::FileUnreadable
                    },
                })
                .collect();
            let content = ListDialogContent::for_skipped_files(&entries, &Localizer::current());
            let list = Rc::new(ListDialog::new(content));
            simple(NativeDialog::new(list.clone()), vec![Box::new(list)])
        });
        run_surface(&out, "list-batch-review", |_| true, &|c| {
            let count = if c.hostile { 240 } else { 5 };
            let items: Vec<BatchReviewItem> = (0..count)
                .map(|i| BatchReviewItem {
                    path: PathBuf::from(if c.hostile {
                        long_path(6)
                    } else {
                        format!(r"C:\photos\IMG_{i:04}.jpg")
                    }),
                    length: if i % 4 == 3 {
                        None
                    } else if c.hostile {
                        Some(u64::MAX / 3)
                    } else {
                        Some(1_234_567 * (i as u64 + 1))
                    },
                })
                .collect();
            let content = ListDialogContent::for_batch_review(&items, &Localizer::current(), &Numbers);
            let list = Rc::new(ListDialog::new(content));
            simple(NativeDialog::new(list.clone()), vec![Box::new(list)])
        });
    });
}

fn rename_request(path: &str) -> pr_core::abstractions::RenamePromptRequest {
    let owned = path.to_owned();
    #[allow(clippy::arc_with_non_send_sync)] // the request type is Arc-based; one STA thread uses it
    let check: RenameCheck = Arc::new(move |typed| RenameNamePolicy::check(Some(typed), &owned, false));
    RenamePromptPresenter::new(path.to_owned(), check, None)
        .expect("a source path")
        .to_request()
}

#[test]
#[ignore = "native: needs desktop"]
fn review_rename_zoom_action_profiles_diagnostics_benchmark() {
    let Some((out, _restore)) = setup() else { return };
    run_sta(move || {
        let _styles = fixture::activate_visual_styles();
        run_surface(&out, "rename", |_| true, &|c| {
            let path = if c.hostile {
                format!(r"C:\Photos\{}\{}.JPG", "Trip".repeat(30), long_name("IMG_0042", 12))
            } else {
                r"C:\Photos\Trip\IMG_0042.JPG".to_owned()
            };
            let dialog = RenamePromptDialog::new(rename_request(&path), None);
            let native = dialog.native().clone();
            let keep = native.clone();
            Scene {
                native,
                _keep: vec![Box::new(dialog)],
                drive: Box::new(move |snap| {
                    snap("main");
                    fixture::set_text(&keep, RenamePromptDialog::EDIT_ID, "a?b:c*d"); // shows the error line
                    painter::drain(0);
                    snap("error");
                }),
            }
        });
        run_surface(&out, "zoom-prompt-click-zoom-custom", |_| true, &|c| {
            let dialog = ZoomPromptDialog::new(if c.hostile { i32::MAX } else { 200 }, None);
            let native = dialog.native().clone();
            let keep = native.clone();
            Scene {
                native,
                _keep: vec![Box::new(dialog)],
                drive: Box::new(move |snap| {
                    snap("main");
                    fixture::set_text(&keep, zoom_prompt::EDIT_ID, "99999999999");
                    fixture::command(&keep, zoom_prompt::APPLY_ID, 0); // the number is refused: the error line appears
                    painter::drain(0);
                    snap("error");
                }),
            }
        });
        run_surface(&out, "action-profiles", |_| true, &|c| {
            let count = if c.hostile { 230 } else { 4 };
            let actions: Vec<ReviewAction> = (0..count)
                .map(|i| {
                    let mut a = ReviewAction::new(if c.hostile {
                        long_name(&format!("Action {i} "), 6)
                    } else {
                        ["Keep", "Copy out", "Trash", "Move to Selects"][i % 4].to_owned()
                    });
                    // Stored names that differ from what a person reads (UI finding 102); the hostile list keeps F keys.
                    a.shortcut = if c.hostile {
                        format!("F{}", 5 + i % 8)
                    } else {
                        ["D1", "Add", "OemPlus", "NumPad1"][i % 4].to_owned()
                    };
                    a.operation = [
                        FileOperationType::Move,
                        FileOperationType::Copy,
                        FileOperationType::Recycle,
                    ][i % 3];
                    a.destination = if c.hostile { long_path(6) } else { format!("Group-{i}") };
                    a.confirm = i % 2 == 0;
                    a
                })
                .collect();
            let dialog = ActionProfilesDialog::new(&actions, None, None, None);
            simple(dialog.native().clone(), vec![Box::new(dialog)])
        });
        run_surface(&out, "diagnostics", |_| true, &|c| {
            let big = |v: &str| {
                if c.hostile {
                    format!("{v}{}", "9".repeat(60))
                } else {
                    v.to_owned()
                }
            };
            let long = |v: &str| {
                if c.hostile {
                    format!("{v} {}", "very long state description ".repeat(10))
                } else {
                    v.to_owned()
                }
            };
            let display = DiagnosticsDisplay {
                cache_hits: big("1,234"),
                cache_misses: big("567"),
                hit_rate: big("68.5%"),
                source_bytes: big("12,345,678 bytes"),
                source_reads: big("890"),
                decode_time: big("12.5 ms"),
                present_latency: big("3.2 ms"),
                explorer_order: long("Name ascending"),
                explorer_metadata: long("Metadata ready"),
                source_opens: big("456"),
                stat_count: big("789"),
                session_writes: big("12"),
                decoder_fallbacks: big("0"),
                present_histogram: long("<4 ms: 90%, <8 ms: 8%, slower: 2%"),
                cross_thread_presents: big("0"),
            };
            let dialog = DiagnosticsDialog::new(display, None, None);
            simple(dialog.native().clone(), vec![Box::new(dialog)])
        });
        run_surface(&out, "benchmark", |_| true, &|c| {
            let folder = if c.hostile {
                long_path(10)
            } else {
                r"C:\Users\Photographer\Pictures\Bench".to_owned()
            };
            let factory: pr_app::presenters::benchmark::BenchmarkSessionFactory =
                Arc::new(|_, _| panic!("a capture does not run a benchmark"));
            let dialog = BenchmarkDialog::new(
                Some(&folder),
                factory,
                BenchmarkOptions {
                    pictures_folder: Some(r"C:\Users\Photographer\Pictures".to_owned()),
                    ..Default::default()
                },
            );
            simple(dialog.native().clone(), vec![Box::new(dialog)])
        });
        // The benchmark after a run (a fake session: nothing is decoded), so the result columns can be judged.
        run_surface(&out, "benchmark-results", |_| true, &|_| {
            let factory: pr_app::presenters::benchmark::BenchmarkSessionFactory =
                Arc::new(|profile, _| Ok(Box::new(FakeSession(profile.clone()))));
            let dialog = BenchmarkDialog::new(
                Some(r"C:\Users\Photographer\Pictures\Bench"),
                factory,
                BenchmarkOptions {
                    pictures_folder: Some(r"C:\Users\Photographer\Pictures".to_owned()),
                    scan: Some(Arc::new(|_, _, _| Ok(vec!["fake.jpg".to_owned()]))),
                    save: Some(Arc::new(|_| Ok(r"C:\Temp\summary.json".to_owned()))),
                    runner: Some(Arc::new(InlineRunner)),
                    ..Default::default()
                },
            );
            let native = dialog.native().clone();
            let handle = Rc::new(dialog);
            let drive = Rc::clone(&handle);
            Scene {
                native,
                _keep: vec![Box::new(handle)],
                drive: Box::new(move |snap| {
                    fixture::command(drive.native(), benchmark_layout::SELECT_ALL_ID, 0);
                    fixture::command(drive.native(), benchmark_layout::RUN_ID, 0);
                    // The jobs run inline: every completion is already posted, one drain applies them in order.
                    painter::drain(0);
                    snap("results");
                }),
            }
        });
        not_possible(
            "About: the app has no About dialog (no native dialog or string for it exists in pr-platform-win or pr-shell)",
        );
        not_possible(
            "the Yes/No import question, the delete and other confirmations are system TaskDialogs (comctl32 TaskDialogIndirect) and the file/folder pickers are Shell dialogs: the OS draws them, they cannot be created offscreen or captured with a fake service; only their callers are faked",
        );
        not_possible(
            "ListView based controls and owner-drawn lists without LBS_HASSTRINGS are not measured row by row by the generic audit (only visible by eye in the PNG)",
        );
        not_possible(
            "the process is DPI unaware like every other native test binary: the synthetic WM_DPICHANGED scales fonts and units, but PrintWindow bitmaps are those of an unaware window",
        );
    });
}

struct InlineRunner;
impl pr_app::coordinators::zoom_detail::BackgroundRunner for InlineRunner {
    fn run(&self, _: &'static str, job: pr_app::coordinators::zoom_detail::BackgroundJob) {
        job();
    }
}

struct FakeSession(pr_bench::models::BenchmarkProfile);
impl pr_app::presenters::benchmark::BenchmarkProfileSession for FakeSession {
    fn run(
        &mut self,
        folder: &str,
        _: &dyn pr_bench::engine::BenchmarkProgressSink,
        _: &pr_core::sync::CancelToken,
    ) -> Result<pr_bench::models::BenchmarkReport, pr_bench::engine::BenchmarkError> {
        use pr_bench::models::{BenchmarkPhaseResult, BenchmarkReport, BenchmarkResultStatus, BenchmarkTimestamp};
        Ok(BenchmarkReport {
            run_id: "capture".to_owned(),
            started_utc: BenchmarkTimestamp::unix_epoch(),
            folder: folder.to_owned(),
            phases: vec![BenchmarkPhaseResult::new(
                self.0.id.clone(),
                self.0.workload,
                vec![42.4, 185.6, 412.8],
                BenchmarkResultStatus::Pass,
                None,
                None,
            )],
            metrics: None,
            machine: None,
        })
    }

    fn dispose(&mut self) {}
}

// ---- Recovery ---------------------------------------------------------------------------------------------------------------------------------------------

struct StampTime;
impl RecoveryTimeFormatter for StampTime {
    fn format_local_general(&self, _: DateTimeUtc) -> String {
        "12/07/2026 9:15 AM".to_owned()
    }
}

struct RowChecker;
impl RecoveryChecker for RowChecker {
    fn check(&self, entry: &JournalEntry) -> Result<RecoveryCheckResult, String> {
        let n: usize = entry.id.trim_start_matches('e').parse().unwrap_or(0);
        let verdicts = [
            RecoveryVerdict::CanRetry,
            RecoveryVerdict::AlreadyDone,
            RecoveryVerdict::Conflict,
            RecoveryVerdict::SourceChanged,
            RecoveryVerdict::DestinationChanged,
            RecoveryVerdict::Lost,
            RecoveryVerdict::Unknown,
            RecoveryVerdict::RecycleUnverifiable,
            RecoveryVerdict::NotRecycled,
            RecoveryVerdict::PermanentlyDeleted,
        ];
        let verdict = verdicts[n % verdicts.len()];
        let status = match verdict {
            RecoveryVerdict::Lost | RecoveryVerdict::NotRecycled => RecoveryPathStatus::Missing,
            RecoveryVerdict::SourceChanged => RecoveryPathStatus::Changed,
            RecoveryVerdict::Unknown => RecoveryPathStatus::Unreadable,
            _ => RecoveryPathStatus::Exists,
        };
        Ok(RecoveryCheckResult {
            entry: entry.clone(),
            source: RecoveryPathCheck::new(entry.source.clone(), status, Some(entry.size), None, true),
            destination: entry
                .destination
                .as_ref()
                .map(|d| RecoveryPathCheck::new(d.clone(), RecoveryPathStatus::Exists, Some(entry.size), None, true)),
            group_members: None,
            verdict,
        })
    }
}

struct SilentMessages;
impl pr_platform_win::dialogs::task_dialog::TaskDialogPort for SilentMessages {
    fn show(&self, _: Hwnd, _: &str, _: &str, _: pr_platform_win::dialogs::task_dialog::TaskDialogKind) -> i32 {
        messages::IDOK
    }
}

#[test]
#[ignore = "native: needs desktop"]
fn review_recovery() {
    let Some((out, _restore)) = setup() else { return };
    run_sta(move || {
        let _styles = fixture::activate_visual_styles();
        let build = |c: &Combo, details_only: bool| -> Scene {
            let count = if c.hostile { 230 } else { 8 };
            let entries: Vec<JournalEntry> = (0..count)
                .map(|i| {
                    let mut e = recovery_fx::entry(&format!("e{i}"));
                    e.state = if i % 5 == 4 {
                        JournalState::Prepared
                    } else {
                        JournalState::Failed
                    };
                    e.op_type = [
                        FileOperationType::Move,
                        FileOperationType::Copy,
                        FileOperationType::Recycle,
                    ][i % 3];
                    e.size = if c.hostile {
                        i64::MAX / 7
                    } else {
                        1_234_567 * (i as i64 + 1)
                    };
                    e.source = if c.hostile {
                        long_path(8)
                    } else {
                        format!(r"C:\Photos\Trip\IMG_{i:04}.JPG")
                    };
                    e.destination = if c.hostile {
                        Some(long_path(9))
                    } else {
                        Some(format!(r"D:\Selects\IMG_{i:04}.JPG"))
                    };
                    e.error = Some(if c.hostile {
                        "The process cannot access the file because it is being used by another process. ".repeat(5)
                    } else {
                        "Access to the path is denied.".to_owned()
                    });
                    e
                })
                .collect();
            let runner = Arc::new(recovery_fx::QueuedRunner::default());
            let options = RecoveryWindowOptions {
                retry: Some(Arc::new(|_| Err("a capture does not retry".to_owned()))),
                dismiss: Some(Box::new(|_| Err("a capture does not dismiss".to_owned()))),
                checker: Arc::new(RowChecker),
                allow_permanent_delete: None,
                current_time_text: Arc::new(|| "9:16:01 AM".to_owned()),
            };
            let services = RecoveryDialogServices {
                texts: RecoveryTextSource::new(Localizer::current(), Rc::new(StampTime), ","),
                runner: runner.clone(),
            };
            let dialog = RecoveryDialog::new(
                entries,
                options,
                services,
                RecoveryDialogSeams {
                    messages: Some(Rc::new(SilentMessages)),
                    auto_check: false,
                    ..Default::default()
                },
                None,
            );
            let native = dialog.native().clone();
            let handle = Rc::new(dialog);
            let drive_handle = Rc::clone(&handle);
            Scene {
                native,
                _keep: vec![Box::new(handle)],
                drive: Box::new(move |snap| {
                    let d = &drive_handle;
                    if details_only {
                        d.start_checks();
                        runner.run_all();
                        d.pump_completions();
                        d.select_rows(&[5]);
                        painter::drain(0);
                        snap("single-selected-details");
                        return;
                    }
                    snap("before-checks");
                    d.start_checks();
                    runner.run_all();
                    d.pump_completions();
                    painter::drain(0);
                    snap("checked");
                    d.select_rows(&[0, 1]);
                    painter::drain(0);
                    snap("selected");
                    d.select_rows(&[5]);
                    painter::drain(0);
                    snap("single-selected-details");
                }),
            }
        };
        run_surface(&out, "recovery", |_| true, &|c| build(c, false));
        // The details box with more text than fits (long paths, or the minimum window): its scroll bar must show.
        run_surface(&out, "recovery-overflow", |c| c.hostile || c.size == Size::Min, &|c| {
            build(c, true)
        });
    });
}
