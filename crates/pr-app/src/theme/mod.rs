//! Rust-only (no C# counterpart): the "modern iOS-style" look and the option to change it.
//!
//! * [`Theme`]: the palette in force: [`Theme::ClassicDark`] (the original C# palette, byte-identical, the process default so every
//!   library, test and golden keeps today's output), [`Theme::IosLight`], [`Theme::IosDark`].
//! * [`ThemeChoice`]: what the user picks (adds `IosAuto`, which follows Windows); stored in `appearance.json` by
//!   `pr_core::settings::appearance`.
//! * A process-wide active theme (an atomic): [`set_active`] / [`active`] / [`generation`]; `overlay::palette` and the native dialogs
//!   read it, [`metrics()`] gives the shape language of the active theme.
//! * [`resolve`] maps a choice and the Windows light/dark state to a theme. The Windows reading itself sits behind
//!   [`SystemThemeSource`] (registry implementation in `pr-platform-win`).
//!
//! Pure; no unsafe, no I/O.

pub mod metrics;
pub mod tables;
pub mod texts;

use std::sync::atomic::{AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

pub use metrics::{MotionKind, ThemeMetrics};
pub use pr_core::settings::appearance::AppearanceChoice as ThemeChoice;

/// The palette and shape language in force.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Theme {
    /// The original C# palette; the default of the process.
    #[default]
    ClassicDark,
    IosLight,
    IosDark,
}

impl Theme {
    /// Every theme.
    pub const ALL: [Theme; 3] = [Self::ClassicDark, Self::IosLight, Self::IosDark];

    const fn to_u8(self) -> u8 {
        match self {
            Self::ClassicDark => 0,
            Self::IosLight => 1,
            Self::IosDark => 2,
        }
    }

    const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::IosLight,
            2 => Self::IosDark,
            _ => Self::ClassicDark,
        }
    }

    /// Whether the chrome (windows, dialogs, panels) is light. The image canvas stays near-black in every theme.
    pub const fn is_light(self) -> bool {
        matches!(self, Self::IosLight)
    }
}

/// Reads the Windows "apps use light theme" state. `None` = cannot tell (resolved as light, the Windows meaning of a missing value).
pub trait SystemThemeSource {
    /// `Some(true)` when apps should use the light theme, `Some(false)` for dark.
    fn apps_use_light_theme(&self) -> Option<bool>;
}

/// A fixed answer (tests, and the fallback where there is no registry).
#[derive(Debug, Clone, Copy)]
pub struct FixedSystemTheme(pub Option<bool>);

impl SystemThemeSource for FixedSystemTheme {
    fn apps_use_light_theme(&self) -> Option<bool> {
        self.0
    }
}

/// `choice` and the Windows state to the theme to show. `IosAuto` picks light or dark from `system_is_light`.
pub const fn resolve(choice: ThemeChoice, system_is_light: bool) -> Theme {
    match choice {
        ThemeChoice::IosAuto => {
            if system_is_light {
                Theme::IosLight
            } else {
                Theme::IosDark
            }
        }
        ThemeChoice::IosLight => Theme::IosLight,
        ThemeChoice::IosDark => Theme::IosDark,
        ThemeChoice::ClassicDark => Theme::ClassicDark,
    }
}

/// [`resolve`] with the Windows state read from `source` (only asked for `IosAuto`; an unknown state counts as light).
pub fn resolve_with(choice: ThemeChoice, source: &dyn SystemThemeSource) -> Theme {
    let light = match choice {
        ThemeChoice::IosAuto => source.apps_use_light_theme().unwrap_or(true),
        _ => true,
    };
    resolve(choice, light)
}

static ACTIVE: AtomicU8 = AtomicU8::new(0);
static CHOICE: AtomicU8 = AtomicU8::new(0);
static GENERATION: AtomicU32 = AtomicU32::new(0);

/// The theme in force (default [`Theme::ClassicDark`]).
pub fn active() -> Theme {
    Theme::from_u8(ACTIVE.load(Ordering::Acquire))
}

/// Makes `theme` the active one. Bumps [`generation`] when it changed, so a cache of colours knows to rebuild.
/// The change handlers run after the new theme is visible, outside every lock, on the calling thread.
pub fn set_active(theme: Theme) {
    let changed = {
        let _state = lock_state();
        commit_active(theme)
    };
    if changed {
        notify_changed();
    }
}

/// Serializes every write of the theme state (`CHOICE`, `ACTIVE`, `GENERATION`) so a choice and its theme are committed together. Never held
/// while a [`SystemThemeSource`] or a change handler runs.
static STATE_LOCK: Mutex<()> = Mutex::new(());

fn lock_state() -> std::sync::MutexGuard<'static, ()> {
    STATE_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Stores `theme` as the active one (caller holds the state lock). True when it changed (the generation is bumped).
fn commit_active(theme: Theme) -> bool {
    let previous = ACTIVE.swap(theme.to_u8(), Ordering::AcqRel);
    let changed = previous != theme.to_u8();
    if changed {
        GENERATION.fetch_add(1, Ordering::AcqRel);
    }
    changed
}

type Handler = Arc<dyn Fn() + Send + Sync>;

static HANDLERS: Mutex<Vec<(usize, Handler)>> = Mutex::new(Vec::new());
static NEXT_HANDLER_ID: AtomicUsize = AtomicUsize::new(1);

/// Keeps a change handler registered; dropping it unsubscribes (like `Localizer::on_current_changed`).
#[must_use = "dropping the subscription unsubscribes the handler"]
pub struct ChangeSubscription {
    id: usize,
}

impl std::fmt::Debug for ChangeSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangeSubscription").finish_non_exhaustive()
    }
}

impl Drop for ChangeSubscription {
    fn drop(&mut self) {
        // Take the entry out under the lock but drop it after the guard is gone: the handler's closure may own another subscription, whose
        // own `drop` locks `HANDLERS` again.
        let removed = {
            let mut handlers = HANDLERS.lock().unwrap_or_else(PoisonError::into_inner);
            handlers
                .iter()
                .position(|(id, _)| *id == self.id)
                .map(|index| handlers.remove(index))
        };
        drop(removed);
    }
}

/// Registers `handler`, called every time the active theme changes (on the thread that changed it: post to your window, do not touch
/// UI objects directly).
pub fn on_changed(handler: impl Fn() + Send + Sync + 'static) -> ChangeSubscription {
    let id = NEXT_HANDLER_ID.fetch_add(1, Ordering::Relaxed);
    HANDLERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push((id, Arc::new(handler)));
    ChangeSubscription { id }
}

/// How many handlers are registered (tests).
pub fn changed_handler_count() -> usize {
    HANDLERS.lock().unwrap_or_else(PoisonError::into_inner).len()
}

fn notify_changed() {
    // Copy first: a handler may unsubscribe or change the theme again.
    let handlers: Vec<Handler> = HANDLERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|(_, h)| Arc::clone(h))
        .collect();
    for handler in handlers {
        handler();
    }
}

/// Counts the changes of the active theme (wraps around; compare for inequality only).
pub fn generation() -> u32 {
    GENERATION.load(Ordering::Acquire)
}

/// The choice behind the active theme (what the Settings combo shows). Until [`apply_choice`] runs it is `ClassicDark`, matching the
/// process default.
pub fn current_choice() -> ThemeChoice {
    match CHOICE.load(Ordering::Acquire) {
        1 => ThemeChoice::IosAuto,
        2 => ThemeChoice::IosLight,
        3 => ThemeChoice::IosDark,
        _ => ThemeChoice::ClassicDark,
    }
}

fn choice_to_u8(choice: ThemeChoice) -> u8 {
    match choice {
        ThemeChoice::ClassicDark => 0,
        ThemeChoice::IosAuto => 1,
        ThemeChoice::IosLight => 2,
        ThemeChoice::IosDark => 3,
    }
}

/// Resolves `choice` against `source`, remembers it and makes the result active. Returns the theme now in force.
/// The choice and the theme are committed together under the state lock; `source` is read before it and the change handlers run after it.
pub fn apply_choice(choice: ThemeChoice, source: &dyn SystemThemeSource) -> Theme {
    let theme = resolve_with(choice, source);
    let changed = {
        let _state = lock_state();
        CHOICE.store(choice_to_u8(choice), Ordering::Release);
        commit_active(theme)
    };
    if changed {
        notify_changed();
    }
    theme
}

/// WM_SETTINGCHANGE "ImmersiveColorSet": re-resolves the remembered choice. Returns `Some(theme)` when the active theme changed
/// (the caller repaints), `None` otherwise (only `IosAuto` can change).
/// The system state is read outside the lock; the choice is checked again under it, so a fixed choice applied meanwhile is never overwritten.
pub fn reresolve_for_system_change(source: &dyn SystemThemeSource) -> Option<Theme> {
    if current_choice() != ThemeChoice::IosAuto {
        return None;
    }
    let theme = resolve_with(ThemeChoice::IosAuto, source);
    let changed = {
        let _state = lock_state();
        if current_choice() != ThemeChoice::IosAuto {
            return None;
        }
        commit_active(theme)
    };
    if changed {
        notify_changed();
        Some(theme)
    } else {
        None
    }
}

/// The shape language of the active theme.
pub fn metrics() -> ThemeMetrics {
    metrics::for_theme(active())
}

#[cfg(test)]
mod tests {
    use super::*;

    // The tests that change the process-wide active theme live in `tests/theme_active.rs` (their own binary), so they cannot
    // change the colours under the other unit tests of this crate.

    #[test]
    fn resolve_maps_every_choice() {
        assert_eq!(resolve(ThemeChoice::IosAuto, true), Theme::IosLight);
        assert_eq!(resolve(ThemeChoice::IosAuto, false), Theme::IosDark);
        for light in [true, false] {
            assert_eq!(resolve(ThemeChoice::IosLight, light), Theme::IosLight);
            assert_eq!(resolve(ThemeChoice::IosDark, light), Theme::IosDark);
            assert_eq!(resolve(ThemeChoice::ClassicDark, light), Theme::ClassicDark);
        }
    }

    #[test]
    fn resolve_with_treats_an_unknown_system_state_as_light() {
        assert_eq!(
            resolve_with(ThemeChoice::IosAuto, &FixedSystemTheme(None)),
            Theme::IosLight
        );
        assert_eq!(
            resolve_with(ThemeChoice::IosAuto, &FixedSystemTheme(Some(false))),
            Theme::IosDark
        );
        assert_eq!(
            resolve_with(ThemeChoice::ClassicDark, &FixedSystemTheme(Some(true))),
            Theme::ClassicDark
        );
    }

    #[test]
    fn default_theme_is_classic_dark() {
        assert_eq!(Theme::default(), Theme::ClassicDark);
    }
}
