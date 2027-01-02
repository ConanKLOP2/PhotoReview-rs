//! Port of `PhotoReview.Shell.Win32/Overlay/ToolbarPanel.cs`: the top-left toolbar (open folder, settings, fit, tools).
//!
//! Composition, not inheritance: the struct owns the four buttons as typed fields and implements `ElementNode`; the
//! `PanelElement` carries the box style only. `buttons()` is the Tab order.
//!
//! Traps: the Tools button is 34 x 32 fixed with zero padding, so the toolbar height is 40; the open-folder button has no
//! left margin, the other three have margin left 5; `move_focus` goes to "no button" past either end and never wraps;
//! `focused_index` and each button's `is_focused` are kept in step on every focus change (C# `SetFocus`).

use pr_l10n::keys::{
    MAIN_TOOLBAR_FIT, MAIN_TOOLBAR_FIT_AUTOMATION_NAME, MAIN_TOOLBAR_FIT_TOOL_TIP,
    MAIN_TOOLBAR_OPEN_FOLDER_AUTOMATION_NAME, MAIN_TOOLBAR_OPEN_FOLDER_TOOL_TIP, MAIN_TOOLBAR_SETTINGS_AUTOMATION_NAME,
    MAIN_TOOLBAR_SETTINGS_TOOL_TIP, MAIN_TOOLBAR_TOOLS_AUTOMATION_NAME, MAIN_TOOLBAR_TOOLS_TOOL_TIP,
};
use pr_l10n::localizer::Localizer;

use crate::input::primitives::{PointD, SizeD};
use crate::overlay::button::ButtonElement;
use crate::overlay::contracts::OverlayLayoutContext;
use crate::overlay::element::{
    ElementBase, ElementNode, OverlayElement, OverlayHorizontalAlignment, OverlayThickness, OverlayVerticalAlignment,
};
use crate::overlay::look::{self, PanelShape};
use crate::overlay::panel::{
    OverlayOrientation, PanelElement, arrange_stack, button_element, dark_color, find_at_children, find_in_children,
    measure_stack, render_stack,
};
use crate::services::render::DrawContext;
use crate::services::render::text::TextStyle;

/// C# `ToolbarPanel.PanelId`.
pub const PANEL_ID: &str = "ToolbarPanel";
/// C# `ToolbarPanel.OpenFolderId`.
pub const OPEN_FOLDER_ID: &str = "OpenFolderButton";
/// C# `ToolbarPanel.SettingsId`.
pub const SETTINGS_ID: &str = "SettingsButton";
/// C# `ToolbarPanel.FitId`.
pub const FIT_ID: &str = "FitButton";
/// C# `ToolbarPanel.ToolsId`.
pub const TOOLS_ID: &str = "ToolsButton";

/// Glyph of the open-folder button: C# `"\U0001F4C2"` (U+1F4C2, open file folder).
pub const OPEN_FOLDER_GLYPH: &str = "\u{1F4C2}";
/// Glyph of the settings button: C# `"⚙"` (U+2699, no variation selector).
pub const SETTINGS_GLYPH: &str = "\u{2699}";
/// Rust-only: the open-folder glyph of the iOS themes, `FolderOpen` of `look::icon_font_family`.
pub const IOS_OPEN_FOLDER_GLYPH: &str = "\u{E838}";
/// Rust-only: the settings glyph of the iOS themes, `Settings` of `look::icon_font_family`.
pub const IOS_SETTINGS_GLYPH: &str = "\u{E713}";
/// Glyph of the tools button: C# `"⋮"` (U+22EE, vertical ellipsis).
pub const TOOLS_GLYPH: &str = "\u{22EE}";

/// C# `ToolbarPanel : PanelElement`. Style: `HorizontalAlignment = Left`, `VerticalAlignment = Top`, margin 8,
/// padding (6, 4), corner radius 4, orientation `Horizontal`. Background from `PanelElement` (`Dark.Overlay`).
#[derive(Debug)]
pub struct ToolbarPanel {
    /// Box style and base state. Holds no children (the four buttons below are the children).
    panel: PanelElement,
    /// C# `OpenFolder`: content `📂` (glyph above; the iOS themes: `IOS_OPEN_FOLDER_GLYPH`), size 16, padding `(8, 2)`, margin zero. Localised tooltip and
    /// automation name (`MAIN_TOOLBAR_OPEN_FOLDER_*`).
    open_folder: ButtonElement,
    /// C# `Settings`: content `⚙` (the iOS themes: `IOS_SETTINGS_GLYPH`), size 12, padding `(8, 4)`, margin `(5, 0, 0, 0)` (the iOS themes: `look::settings_icon_metrics`). Localised tooltip and
    /// automation name (`MAIN_TOOLBAR_SETTINGS_*`).
    settings: ButtonElement,
    /// C# `Fit`: content from `MAIN_TOOLBAR_FIT` (set by `apply_localization`, empty before), size 12, padding `(8, 4)`,
    /// margin `(5, 0, 0, 0)`. Localised content, tooltip and automation name (`MAIN_TOOLBAR_FIT*`).
    fit: ButtonElement,
    /// C# `Tools`: content `⋮`, size 18, padding zero, margin `(5, 0, 0, 0)`, `FixedWidth = 34`, `FixedHeight = 32`.
    /// Localised tooltip and automation name (`MAIN_TOOLBAR_TOOLS_*`).
    tools: ButtonElement,
    /// C# `_focusedIndex`: index into `buttons()`, `None` = no button holds the keyboard (C# `-1`).
    focused_index: Option<usize>,
}

impl ToolbarPanel {
    /// C# constructor `ToolbarPanel()`: builds the four buttons (styles above, background `Dark.Input`, border
    /// `Dark.BorderToolbar`, corner radius 0, `Style = (Segoe UI, size)`), adds them in Tab order, then
    /// `ApplyLocalization()` with `texts`.
    pub fn new(texts: &Localizer) -> Self {
        let mut panel = PanelElement::new(PANEL_ID);
        {
            let base = panel.base_mut();
            base.horizontal_alignment = OverlayHorizontalAlignment::Left;
            base.vertical_alignment = OverlayVerticalAlignment::Top;
            base.margin = look::scale_margin(crate::theme::active(), OverlayThickness::uniform(8.0));
        }
        let theme = crate::theme::active();
        panel.padding = look::scale_padding(theme, OverlayThickness::symmetric(6.0, 4.0));
        panel.corner_radius = look::panel_radius(theme, PanelShape::Pill, 4.0);
        panel.orientation = OverlayOrientation::Horizontal;

        let gap = look::scale_margin(theme, OverlayThickness::new(5.0, 0.0, 0.0, 0.0));
        // Rust-only: the iOS themes draw the two icons from the Windows icon font (`look::icon_font_family`).
        let (folder_glyph, settings_glyph) = if look::is_classic(theme) {
            (OPEN_FOLDER_GLYPH, SETTINGS_GLYPH)
        } else {
            (IOS_OPEN_FOLDER_GLYPH, IOS_SETTINGS_GLYPH)
        };
        let mut open_folder = create_button(
            OPEN_FOLDER_ID,
            folder_glyph,
            16.0,
            OverlayThickness::symmetric(8.0, 2.0),
            OverlayThickness::ZERO,
        );
        let (settings_size, settings_pad_y) = look::settings_icon_metrics(theme);
        let mut settings = create_button(
            SETTINGS_ID,
            settings_glyph,
            settings_size,
            OverlayThickness::symmetric(8.0, settings_pad_y),
            gap,
        );
        let icons = look::icon_font_family(theme);
        for (button, size) in [(&mut open_folder, 16.0), (&mut settings, settings_size)] {
            button.set_style(TextStyle {
                font_family: icons.to_owned(),
                ..segoe_ui(size)
            });
        }
        let fit = create_button(FIT_ID, "", 12.0, OverlayThickness::symmetric(8.0, 4.0), gap);
        let mut tools = create_button(TOOLS_ID, TOOLS_GLYPH, 18.0, OverlayThickness::ZERO, gap);
        tools.fixed_width = look::scale_length(theme, 34.0);
        tools.fixed_height = look::scale_length(theme, 32.0);
        let mut this = Self {
            panel,
            open_folder,
            settings,
            fit,
            tools,
            focused_index: None,
        };
        this.apply_localization(texts);
        this
    }

    /// C# `OpenFolder`.
    pub fn open_folder(&self) -> &ButtonElement {
        &self.open_folder
    }

    /// C# `Settings`.
    pub fn settings(&self) -> &ButtonElement {
        &self.settings
    }

    /// C# `Fit`.
    pub fn fit(&self) -> &ButtonElement {
        &self.fit
    }

    /// C# `Tools`.
    pub fn tools(&self) -> &ButtonElement {
        &self.tools
    }

    /// C# `Buttons` (`IReadOnlyList<ButtonElement>`, Tab order): `[open_folder, settings, fit, tools]`.
    pub fn buttons(&self) -> [&ButtonElement; 4] {
        [&self.open_folder, &self.settings, &self.fit, &self.tools]
    }

    /// Mutable view of the four buttons in Tab order, for the host to click or set hot/pressed state.
    pub fn buttons_mut(&mut self) -> [&mut ButtonElement; 4] {
        [
            &mut self.open_folder,
            &mut self.settings,
            &mut self.fit,
            &mut self.tools,
        ]
    }

    /// C# `FocusedIndex`: index in `buttons()`, `None` when no button holds the keyboard (C# `-1`).
    pub fn focused_index(&self) -> Option<usize> {
        self.focused_index
    }

    /// C# `HasKeyboardFocus` (`_focusedIndex >= 0`): the toolbar holds the keyboard (C# `IsKeyboardFocusWithin`).
    pub fn has_keyboard_focus(&self) -> bool {
        self.focused_index.is_some()
    }

    /// C# `FocusedButton`: the button at `focused_index`, `None` when there is none.
    pub fn focused_button(&self) -> Option<&ButtonElement> {
        let index = self.focused_index?;
        self.buttons().get(index).copied()
    }

    /// C# `ApplyLocalization()`: sets content, tooltip and automation name of the buttons from `texts`
    /// (`OpenFolder`/`Settings`/`Tools`: tooltip and automation name; `Fit`: content, tooltip, automation name).
    /// Called by the constructor and on every language change. Does not touch the glyph contents of the
    /// open-folder, settings and tools buttons (fixed glyphs).
    pub fn apply_localization(&mut self, texts: &Localizer) {
        self.open_folder.tool_tip = texts.get(MAIN_TOOLBAR_OPEN_FOLDER_TOOL_TIP);
        self.open_folder.automation_name = texts.get(MAIN_TOOLBAR_OPEN_FOLDER_AUTOMATION_NAME);
        self.settings.tool_tip = texts.get(MAIN_TOOLBAR_SETTINGS_TOOL_TIP);
        self.settings.automation_name = texts.get(MAIN_TOOLBAR_SETTINGS_AUTOMATION_NAME);
        self.fit.set_content(&texts.get(MAIN_TOOLBAR_FIT));
        self.fit.tool_tip = texts.get(MAIN_TOOLBAR_FIT_TOOL_TIP);
        self.fit.automation_name = texts.get(MAIN_TOOLBAR_FIT_AUTOMATION_NAME);
        self.tools.tool_tip = texts.get(MAIN_TOOLBAR_TOOLS_TOOL_TIP);
        self.tools.automation_name = texts.get(MAIN_TOOLBAR_TOOLS_AUTOMATION_NAME);
    }

    /// Rust-only: the hover texts that name the keys bound now; after [`apply_localization`](Self::apply_localization),
    /// which writes the catalog texts.
    pub fn set_key_tips(&mut self, open_folder: &str, fit: &str) {
        open_folder.clone_into(&mut self.open_folder.tool_tip);
        fit.clone_into(&mut self.fit.tool_tip);
    }

    /// C# `MoveFocus(bool forward)` (Tab / Shift+Tab): from no focus, forward goes to index 0 and backward to the last
    /// index; otherwise `index + 1` or `index - 1`; an index outside `0..4` means "no button". Calls
    /// `set_focus` with the result. Returns `true` when a button still holds the keyboard.
    pub fn move_focus(&mut self, forward: bool) -> bool {
        // Signed arithmetic like C#: backward from index 0 is -1, which is "no button" (never a wrap).
        let last = BUTTON_COUNT - 1;
        let next = match self.focused_index {
            None if forward => Some(0),
            None => Some(last),
            Some(index) if forward => index.checked_add(1),
            Some(index) => index.checked_sub(1),
        };
        self.set_focus(next.filter(|index| *index < BUTTON_COUNT));
        self.focused_index.is_some()
    }

    /// Rust-only: puts the keyboard focus back on `index` (a rebuilt toolbar after a theme change); an index outside the buttons means "none".
    pub fn restore_focus(&mut self, index: Option<usize>) {
        self.set_focus(index.filter(|index| *index < BUTTON_COUNT));
    }

    /// C# `ClearFocus()`: `set_focus(None)`.
    pub fn clear_focus(&mut self) {
        self.set_focus(None);
    }

    /// C# `SetFocus(int index)` (private): stores `focused_index` and sets `is_focused` on each button to
    /// `i == index`.
    fn set_focus(&mut self, index: Option<usize>) {
        self.focused_index = index;
        for (i, button) in self.buttons_mut().into_iter().enumerate() {
            button.is_focused = Some(i) == index;
        }
    }
}

/// Element tree of the toolbar. Children in C# order: open folder, settings, fit, tools (the `Add` loop over `Buttons`).
/// Layout and paint are the `PanelElement` stack rules (horizontal orientation).
impl ElementNode for ToolbarPanel {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn base(&self) -> &ElementBase {
        self.panel.base()
    }

    fn base_mut(&mut self) -> &mut ElementBase {
        self.panel.base_mut()
    }

    fn measure_core(&mut self, available: SizeD, ctx: &OverlayLayoutContext<'_>) -> SizeD {
        let style = self.panel.style();
        let mut children: [&mut dyn ElementNode; 4] = [
            &mut self.open_folder,
            &mut self.settings,
            &mut self.fit,
            &mut self.tools,
        ];
        measure_stack(style, available, &mut children, ctx)
    }

    fn arrange_children(&mut self, ctx: &OverlayLayoutContext<'_>) {
        let style = self.panel.style();
        let bounds = self.panel.base().bounds();
        let mut children: [&mut dyn ElementNode; 4] = [
            &mut self.open_folder,
            &mut self.settings,
            &mut self.fit,
            &mut self.tools,
        ];
        arrange_stack(style, bounds, &mut children, ctx);
    }

    fn render_core(&self, dc: &mut dyn DrawContext) {
        let children: [&dyn ElementNode; 4] = [&self.open_folder, &self.settings, &self.fit, &self.tools];
        render_stack(self.panel.style(), self.panel.base().bounds(), &children, dc);
    }

    fn find_at(&self, point: PointD) -> Option<&dyn ElementNode> {
        if !self.hit_test(point) {
            return None;
        }
        let children: [&dyn ElementNode; 4] = [&self.open_folder, &self.settings, &self.fit, &self.tools];
        find_at_children(&children, point).or(Some(self as &dyn ElementNode))
    }

    fn find(&self, id: &str) -> Option<&dyn ElementNode> {
        if self.panel.base().id() == id {
            return Some(self);
        }
        let children: [&dyn ElementNode; 4] = [&self.open_folder, &self.settings, &self.fit, &self.tools];
        find_in_children(&children, id)
    }

    fn release_resources(&mut self) {
        self.open_folder.release_resources();
        self.settings.release_resources();
        self.fit.release_resources();
        self.tools.release_resources();
    }
}

/// C# `Buttons.Count`.
const BUTTON_COUNT: usize = 4;

/// The family of every button text in the toolbar (C# `private const string Family = "Segoe UI"`).
const FAMILY: &str = "Segoe UI";

/// `new TextStyle(Family, size)` with the C# default bold `false`.
fn segoe_ui(size_dip: f64) -> TextStyle {
    TextStyle {
        font_family: FAMILY.to_owned(),
        font_size_dip: size_dip,
        bold: false,
    }
}

/// C# `CreateButton(id, content, size, padding, margin)`: the shared button style (`Style`, `Padding`, `Margin`,
/// `Background = Dark.Input`, `BorderColor = Dark.BorderToolbar`, `CornerRadius = 0`). Content is set by the caller.
fn create_button(
    id: &str,
    content: &str,
    size_dip: f64,
    padding: crate::overlay::element::OverlayThickness,
    margin: crate::overlay::element::OverlayThickness,
) -> ButtonElement {
    let mut button = button_element(id);
    button.set_content(content);
    button.set_style(segoe_ui(size_dip));
    let theme = crate::theme::active();
    button.padding = look::scale_padding(theme, padding);
    button.base_mut().margin = margin;
    button.background = look::resting_button_background(theme, dark_color("Dark.Input"));
    button.border_color = dark_color("Dark.BorderToolbar");
    button.border_thickness = look::button_border_thickness(theme, button.border_thickness);
    button.corner_radius = look::button_radius(theme, 0.0);
    button
}
