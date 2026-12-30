//! Look & feel: HLSW's layout in the flat look of current office suites. Plain light (or
//! dark gray) areas, one blue accent, rounded controls and a little more room.

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Shadow, Stroke,
    TextStyle, Visuals,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    /// "modern": test builds had the new look as an extra skin.
    #[serde(alias = "modern")]
    Light,
    /// The default for new installations; a saved skin is kept.
    #[default]
    #[serde(alias = "modern_dark")]
    Dark,
}

/// Text size (Settings → Misc): the size of the normal text in pixels (at 100 % display
/// scaling). Scales the whole UI so lists and columns stay aligned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TextSize {
    #[serde(rename = "px10")]
    Px10,
    #[serde(rename = "px11")]
    Px11,
    #[default]
    #[serde(rename = "px12", alias = "normal")]
    Px12,
    #[serde(rename = "px13")]
    Px13,
    #[serde(rename = "px14", alias = "large")]
    Px14,
    #[serde(rename = "px15")]
    Px15,
    #[serde(rename = "px16", alias = "extralarge")]
    Px16,
}

impl TextSize {
    pub const ALL: [TextSize; 7] = [
        TextSize::Px10,
        TextSize::Px11,
        TextSize::Px12,
        TextSize::Px13,
        TextSize::Px14,
        TextSize::Px15,
        TextSize::Px16,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TextSize::Px10 => "10 px",
            TextSize::Px11 => "11 px",
            TextSize::Px12 => "12 px",
            TextSize::Px13 => "13 px",
            TextSize::Px14 => "14 px",
            TextSize::Px15 => "15 px",
            TextSize::Px16 => "16 px",
        }
    }

    fn pixels(self) -> f32 {
        match self {
            TextSize::Px10 => 10.0,
            TextSize::Px11 => 11.0,
            TextSize::Px12 => 12.0,
            TextSize::Px13 => 13.0,
            TextSize::Px14 => 14.0,
            TextSize::Px15 => 15.0,
            TextSize::Px16 => 16.0,
        }
    }

    /// UI zoom that makes the body text (11 pt) exactly this many pixels tall.
    pub fn zoom(self) -> f32 {
        self.pixels() / BODY_SIZE
    }
}

/// Colors used by the custom-painted parts of the UI (lists, headers, tabs, graph).
#[derive(Clone, Copy)]
pub struct Palette {
    pub window: Color32,
    pub list_bg: Color32,
    pub list_border: Color32,
    pub text: Color32,
    pub weak_text: Color32,
    pub disabled_text: Color32,
    pub header_bg: Color32,
    pub header_border: Color32,
    pub selection_bg: Color32,
    pub selection_text: Color32,
    pub hover_bg: Color32,
    /// Row under the mouse or the keyboard focus in dropdowns and menus (white text).
    pub popup_hover_bg: Color32,
    pub offline_bg: Color32,
    /// Rules list: HLSW's grey rows with the server info after the cvars.
    pub info_bg: Color32,
    pub red: Color32,
    pub green: Color32,
    pub link: Color32,
    pub graph_bg: Color32,
    pub graph_hatch: Color32,
    pub graph_line: Color32,
    pub button_bg: Color32,
    pub button_border: Color32,
    pub button_hover_bg: Color32,
    pub button_hover_border: Color32,
    pub button_active_bg: Color32,
    pub group_border: Color32,
    /// Console: sent commands (dark) and server answers (light), like HLSW.
    pub console_cmd_bg: Color32,
    pub console_cmd_fg: Color32,
    pub console_resp_bg: Color32,
}

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

impl Theme {
    pub fn palette(self) -> Palette {
        match self {
            // Neutral grays, one blue accent, light blue selection with dark text.
            Theme::Light => Palette {
                window: rgb(243, 242, 241),
                list_bg: rgb(255, 255, 255),
                list_border: rgb(225, 223, 221),
                text: rgb(50, 49, 48),
                weak_text: rgb(96, 94, 92),
                disabled_text: rgb(161, 159, 157),
                header_bg: rgb(250, 249, 248),
                header_border: rgb(237, 235, 233),
                selection_bg: rgb(204, 222, 245),
                selection_text: rgb(32, 31, 30),
                hover_bg: rgb(235, 242, 251),
                popup_hover_bg: rgb(222, 234, 249),
                offline_bg: rgb(253, 231, 233),
                info_bg: rgb(232, 231, 230),
                red: rgb(209, 52, 56),
                green: rgb(16, 124, 16),
                link: rgb(24, 90, 189),
                graph_bg: rgb(250, 249, 248),
                graph_hatch: rgb(229, 227, 225),
                graph_line: rgb(43, 87, 154),
                button_bg: rgb(255, 255, 255),
                button_border: rgb(200, 198, 196),
                button_hover_bg: rgb(235, 242, 251),
                button_hover_border: rgb(43, 87, 154),
                button_active_bg: rgb(204, 222, 245),
                group_border: rgb(225, 223, 221),
                console_cmd_bg: rgb(43, 87, 154),
                console_cmd_fg: rgb(255, 255, 255),
                console_resp_bg: rgb(239, 244, 251),
            },
            // The same in dark: dark gray areas, a lighter blue accent.
            Theme::Dark => Palette {
                window: rgb(41, 41, 41),
                list_bg: rgb(31, 31, 31),
                list_border: rgb(64, 64, 64),
                text: rgb(230, 230, 230),
                weak_text: rgb(170, 170, 170),
                disabled_text: rgb(110, 110, 110),
                header_bg: rgb(36, 36, 36),
                header_border: rgb(56, 56, 56),
                selection_bg: rgb(40, 70, 115),
                selection_text: rgb(255, 255, 255),
                hover_bg: rgb(50, 56, 66),
                popup_hover_bg: rgb(45, 75, 120),
                offline_bg: rgb(80, 38, 42),
                info_bg: rgb(52, 52, 52),
                red: rgb(255, 120, 120),
                green: rgb(110, 210, 110),
                link: rgb(110, 170, 240),
                graph_bg: rgb(36, 36, 36),
                graph_hatch: rgb(55, 55, 55),
                graph_line: rgb(110, 170, 240),
                button_bg: rgb(52, 52, 52),
                button_border: rgb(80, 80, 80),
                button_hover_bg: rgb(60, 66, 76),
                button_hover_border: rgb(110, 170, 240),
                button_active_bg: rgb(40, 70, 115),
                group_border: rgb(64, 64, 64),
                console_cmd_bg: rgb(40, 70, 115),
                console_cmd_fg: rgb(255, 255, 255),
                console_resp_bg: rgb(33, 38, 46),
            },
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Theme::Light => tr!("White (HLSW classic)"),
            Theme::Dark => tr!("Black"),
        }
    }
}

/// Rows of dropdown lists and menus: the row under the mouse or the keyboard focus is
/// highlighted (light blue with dark text in the light skin, blue with white text in the dark
/// one), the current entry of a dropdown a little stronger. The popups lay out top-down
/// justified, so the highlight runs across the whole width. Rows are 23 px apart at 100 %,
/// like the menus and lists of HLSW.
pub fn popup_rows(style: &mut egui::Style) {
    let s = &mut style.spacing;
    s.item_spacing.y = 0.0;
    s.button_padding.y = 0.0;
    s.interact_size.y = 21.0;
    let theme = if style.visuals.dark_mode {
        Theme::Dark
    } else {
        Theme::Light
    };
    let p = theme.palette();
    let v = &mut style.visuals;
    // The text takes the color of the row state (white on the highlight).
    v.override_text_color = None;
    for w in [
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.bg_fill = p.popup_hover_bg;
        w.weak_bg_fill = p.popup_hover_bg;
        w.fg_stroke = Stroke::new(1.0, p.selection_text);
    }
    v.selection.bg_fill = p.button_active_bg;
    v.selection.stroke = Stroke::new(1.0, p.text);
}

/// [`popup_rows`] for menus and context menus, on top of egui's menu style.
pub fn menu_rows(style: &mut egui::Style) {
    egui::containers::menu::menu_style(style);
    popup_rows(style);
}

/// A menu entry "Text\tCtrl+X": the shortcut right-aligned in its own column, like HLSW.
pub fn menu_text(label: &str) -> egui::Atoms<'_> {
    use egui::IntoAtoms as _;
    match label.split_once('\t') {
        Some((text, key)) => {
            (text, egui::Atom::grow(), egui::RichText::new(key).weak()).into_atoms()
        }
        None => label.into_atoms(),
    }
}

/// A dropdown whose list uses [`popup_rows`].
pub fn combo(id_salt: impl egui::AsIdSalt) -> egui::ComboBox<'static> {
    egui::ComboBox::from_id_salt(id_salt).popup_style(popup_rows.into())
}

/// Closes open menus and dropdowns on clicks egui itself ignores: a click into another
/// window or on the title bar (the window loses the focus), and a press outside the menu
/// that is held too long or moves too far to count as a click. Call once per frame, before
/// the widgets.
pub fn close_popups_on_click_away(ctx: &egui::Context) {
    let outside = egui::Id::unique("popup_press_outside");
    let (focus_lost, pressed, released, clicked, origin) = ctx.input(|i| {
        let focus_lost = i
            .events
            .iter()
            .any(|e| matches!(e, egui::Event::WindowFocused(false)));
        let p = &i.pointer;
        (
            focus_lost,
            p.any_pressed(),
            p.any_released(),
            p.any_click(),
            p.press_origin(),
        )
    });
    if pressed {
        // Menus are on the foreground layer, the rest of the window below it.
        let away = origin
            .and_then(|pos| ctx.layer_id_at(pos))
            .is_none_or(|layer| layer.order != egui::Order::Foreground);
        ctx.data_mut(|d| d.insert_temp(outside, away));
    }
    // A real click is left to egui: it closes the menu, or toggles it on its own button.
    let long_press = released && !clicked && ctx.data(|d| d.get_temp(outside)) == Some(true);
    if (focus_lost || long_press) && egui::Popup::is_any_open(ctx) {
        egui::Popup::close_all(ctx);
    }
}

/// The menu bar; its menus and submenus use [`menu_rows`].
pub fn menu_bar() -> egui::MenuBar {
    egui::MenuBar::new().config(egui::containers::menu::MenuConfig::new().style(menu_rows))
}

/// Context menus (right click) with [`menu_rows`]; submenus inherit the style.
pub trait RowsContextMenu {
    fn rows_context_menu(&self, add_contents: impl FnOnce(&mut egui::Ui));
}

impl RowsContextMenu for egui::Response {
    fn rows_context_menu(&self, add_contents: impl FnOnce(&mut egui::Ui)) {
        egui::Popup::context_menu(self)
            .style(menu_rows)
            .show(add_contents);
    }
}

/// Applies colors, rounded widgets, soft shadows and the spacing.
pub fn apply(ctx: &egui::Context, theme: Theme) {
    let p = theme.palette();
    let mut v = if theme == Theme::Dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };

    v.override_text_color = Some(p.text);
    v.weak_text_color = Some(p.weak_text);
    // Crisper text: no sub-pixel glyph positions (they blur small UI fonts) and, in the
    // light skin, slightly stronger anti-aliasing so dark text does not look washed out.
    v.text_options.subpixel_binning = false;
    v.text_options.font_hinting = true;
    v.text_options.color_transfer_function = text_transfer(theme == Theme::Dark);
    v.panel_fill = p.window;
    v.window_fill = p.window;
    v.window_stroke = Stroke::new(1.0, p.list_border);
    v.window_corner_radius = CornerRadius::same(8);
    v.window_shadow = Shadow {
        offset: [0, 4],
        blur: 16,
        spread: 0,
        color: Color32::from_black_alpha(36),
    };
    v.popup_shadow = Shadow {
        offset: [0, 2],
        blur: 8,
        spread: 0,
        color: Color32::from_black_alpha(30),
    };
    v.menu_corner_radius = CornerRadius::same(6);
    v.extreme_bg_color = p.list_bg;
    v.text_edit_bg_color = Some(p.list_bg);
    v.faint_bg_color = p.window;
    v.code_bg_color = p.list_bg;
    v.hyperlink_color = p.link;
    v.striped = false;
    v.selection.bg_fill = p.selection_bg;
    v.selection.stroke = Stroke::new(1.0, p.selection_text);

    let w = &mut v.widgets;
    for wv in [
        &mut w.noninteractive,
        &mut w.inactive,
        &mut w.hovered,
        &mut w.active,
        &mut w.open,
    ] {
        wv.corner_radius = CornerRadius::same(4);
        wv.expansion = 0.0;
        wv.fg_stroke = Stroke::new(1.0, p.text);
    }
    w.noninteractive.bg_fill = p.window;
    w.noninteractive.weak_bg_fill = p.window;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.header_border);
    w.inactive.bg_fill = p.list_bg; // checkbox / text edit inner fill
    w.inactive.weak_bg_fill = p.button_bg; // buttons
    w.inactive.bg_stroke = Stroke::new(1.0, p.button_border);
    w.hovered.bg_fill = p.hover_bg;
    w.hovered.weak_bg_fill = p.button_hover_bg;
    w.hovered.bg_stroke = Stroke::new(1.0, p.button_hover_border);
    w.active.bg_fill = p.button_active_bg;
    w.active.weak_bg_fill = p.button_active_bg;
    w.active.bg_stroke = Stroke::new(1.0, p.button_hover_border);
    w.open.bg_fill = p.button_active_bg;
    w.open.weak_bg_fill = p.button_active_bg;
    w.open.bg_stroke = Stroke::new(1.0, p.button_hover_border);

    ctx.set_theme(if theme == Theme::Dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    });
    ctx.set_visuals(v);

    ctx.global_style_mut(|style| {
        style.text_styles = [
            (
                TextStyle::Small,
                FontId::new(10.0, FontFamily::Proportional),
            ),
            (TextStyle::Body, FontId::new(11.0, FontFamily::Proportional)),
            (
                TextStyle::Button,
                FontId::new(11.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Heading,
                FontId::new(13.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Monospace,
                FontId::new(11.0, FontFamily::Monospace),
            ),
        ]
        .into();
        let s = &mut style.spacing;
        s.item_spacing = egui::vec2(8.0, 5.0);
        s.button_padding = egui::vec2(10.0, 3.0);
        s.interact_size = egui::vec2(20.0, 20.0);
        s.icon_width = 13.0;
        s.icon_width_inner = 7.0;
        s.icon_spacing = 4.0;
        s.menu_margin = egui::Margin::same(4);
        s.window_margin = egui::Margin::same(12);
        s.combo_width = 120.0;
        // Thin, faint scroll bars in room of their own: egui's default floats a 10 px bar
        // in text color over the content, which hid the end of the lines (About window).
        s.scroll = egui::style::ScrollStyle {
            floating: true,
            bar_width: 6.0,
            floating_width: 4.0,
            floating_allocated_width: 10.0,
            bar_inner_margin: 4.0,
            foreground_color: true,
            dormant_background_opacity: 0.0,
            active_background_opacity: 0.0,
            interact_background_opacity: 0.0,
            dormant_handle_opacity: 0.25,
            active_handle_opacity: 0.35,
            interact_handle_opacity: 0.55,
            // egui fades the first and last row of every scroll area; it read as a blur.
            fade: egui::style::ScrollFadeStyle {
                strength: 0.0,
                ..Default::default()
            },
            ..egui::style::ScrollStyle::floating()
        };
    });
}

/// Font sizes of the interface (points before scaling).
/// Size of the normal text before the zoom of [`TextSize`].
const BODY_SIZE: f32 = 11.0;

const TEXT_SIZES: [(TextStyle, f32); 5] = [
    (TextStyle::Small, 10.0),
    (TextStyle::Body, BODY_SIZE),
    (TextStyle::Button, BODY_SIZE),
    (TextStyle::Heading, 13.0),
    (TextStyle::Monospace, 11.0),
];

/// Snaps the font sizes to whole screen pixels for the current scale (text size × display
/// scaling). A 10 pt font at 14 px would otherwise be 12.7 px tall: every glyph is then
/// rendered between two pixel rows and looks blurry. Cheap; called every frame.
pub fn snap_text_sizes(ctx: &egui::Context) {
    let ppp = ctx.pixels_per_point();
    let snapped = |size: f32| (size * ppp).round().max(1.0) / ppp;
    let current = ctx.global_style();
    let needed = TEXT_SIZES.iter().any(|(style, size)| {
        current
            .text_styles
            .get(style)
            .is_none_or(|f| (f.size - snapped(*size)).abs() > 0.001)
    });
    if needed {
        ctx.global_style_mut(|style| {
            for (text_style, size) in &TEXT_SIZES {
                let family = if *text_style == TextStyle::Monospace {
                    FontFamily::Monospace
                } else {
                    FontFamily::Proportional
                };
                style
                    .text_styles
                    .insert(text_style.clone(), FontId::new(snapped(*size), family));
            }
        });
    }
}

/// Light hinting (like FreeType's "slight" and ClearType's vertical-only grid fitting):
/// horizontal strokes and the baseline snap to whole pixels, so small UI text is sharp,
/// while glyph widths stay as designed. Full hinting also squeezes glyphs horizontally,
/// which no longer matches their advance widths and leaves uneven gaps ("Rem ove").
/// No sub-pixel binning: every glyph starts on a whole pixel instead of being blurred
/// across two.
fn crisp(mut data: FontData) -> FontData {
    use egui::epaint::text::{HintingTarget, SmoothHinting};
    data.tweak.hinting = Some(true);
    data.tweak.subpixel_binning = Some(false);
    data.tweak.hinting_target = HintingTarget::Smooth(SmoothHinting {
        light: true,
        symmetric_rendering: false,
        preserve_linear_metrics: false,
    });
    data
}

/// Font of the user interface (Settings → Misc → Font): the family name of an installed
/// font, or "System" for the system's user interface font. openHLSW brings no fonts of its
/// own: a font that is not installed falls back to the system font.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UiFont(pub String);

impl Default for UiFont {
    /// The system's user interface font (Segoe UI on Windows).
    fn default() -> Self {
        UiFont::system()
    }
}

/// "System": Segoe UI on Windows, San Francisco / Helvetica on macOS, the desktop's
/// sans-serif font on Linux (fontconfig).
pub const SYSTEM_FONT: &str = "System";

impl UiFont {
    pub fn system() -> Self {
        UiFont(SYSTEM_FONT.into())
    }

    /// Family name (old config spellings fixed).
    pub fn family(&self) -> &str {
        match self.0.as_str() {
            "LiberationSans" => "Liberation Sans",
            name => name,
        }
    }

    pub fn label(&self) -> &str {
        if self.is_system() {
            tr!("System font")
        } else {
            self.family()
        }
    }

    pub fn is_system(&self) -> bool {
        self.0 == SYSTEM_FONT
    }

    /// Well-known files of the system font / Arial / Tahoma, tried before scanning all fonts.
    fn known_paths(&self) -> &'static [&'static str] {
        match self.family() {
            SYSTEM_FONT if cfg!(windows) => &[
                "C:\\Windows\\Fonts\\segoeui.ttf",
                "C:\\Windows\\Fonts\\tahoma.ttf",
            ],
            SYSTEM_FONT if cfg!(target_os = "macos") => &[
                "/System/Library/Fonts/SFNS.ttf",
                "/System/Library/Fonts/Helvetica.ttc",
                "/System/Library/Fonts/Supplemental/Arial.ttf",
            ],
            SYSTEM_FONT => &[
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                "/usr/share/fonts/TTF/DejaVuSans.ttf",
                "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
                "/usr/share/fonts/noto/NotoSans-Regular.ttf",
                "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf",
                "/usr/local/share/fonts/dejavu/DejaVuSans.ttf",
            ],
            "Arial" if cfg!(windows) => &["C:\\Windows\\Fonts\\arial.ttf"],
            "Arial" if cfg!(target_os = "macos") => &[
                "/System/Library/Fonts/Supplemental/Arial.ttf",
                "/Library/Fonts/Arial.ttf",
            ],
            "Tahoma" if cfg!(windows) => &["C:\\Windows\\Fonts\\tahoma.ttf"],
            "Tahoma" if cfg!(target_os = "macos") => &[
                "/System/Library/Fonts/Supplemental/Tahoma.ttf",
                "/Library/Fonts/Tahoma.ttf",
            ],
            _ => &[],
        }
    }

    /// The installed font file, `None` if this font is not installed.
    fn data(&self) -> Option<FontData> {
        let family = self.family();
        // Linux / BSD: ask fontconfig for the desktop's sans-serif font first.
        if self.is_system()
            && cfg!(all(unix, not(target_os = "macos")))
            && let Some(data) = fontconfig_file("sans-serif:style=Regular")
        {
            return Some(data);
        }
        if let Some(bytes) = self
            .known_paths()
            .iter()
            .find_map(|p| std::fs::read(p).ok())
        {
            return Some(FontData::from_owned(bytes));
        }
        if self.is_system() {
            return None;
        }
        // Any other installed font: look it up among all fonts of the system.
        let font = scanned_fonts()
            .iter()
            .find(|f| f.family.eq_ignore_ascii_case(family))?;
        let mut data = FontData::from_owned(std::fs::read(&font.path).ok()?);
        data.index = font.index;
        Some(data)
    }

    /// The bold face of this font (`None`: the font has none).
    fn bold_data(&self) -> Option<FontData> {
        let read = |path: &std::path::Path, index: u32| {
            let mut data = FontData::from_owned(std::fs::read(path).ok()?);
            data.index = index;
            Some(data)
        };
        let scanned = |family: &str| {
            scanned_fonts()
                .iter()
                .find(|f| f.family.eq_ignore_ascii_case(family))
                .and_then(|f| f.bold.as_ref())
                .and_then(|(path, index)| read(path, *index))
        };
        if !self.is_system() {
            return scanned(self.family());
        }
        if cfg!(all(unix, not(target_os = "macos")))
            && let Some(data) = fontconfig_file("sans-serif:style=Bold")
        {
            return Some(data);
        }
        let paths: &[&str] = if cfg!(windows) {
            &[
                "C:\\Windows\\Fonts\\segoeuib.ttf",
                "C:\\Windows\\Fonts\\tahomabd.ttf",
            ]
        } else if cfg!(target_os = "macos") {
            &[]
        } else {
            &[
                "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
                "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
                "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf",
            ]
        };
        if let Some(bytes) = paths.iter().find_map(|p| std::fs::read(p).ok()) {
            return Some(FontData::from_owned(bytes));
        }
        // macOS: the system font (San Francisco) is a variable font whose bold cannot be
        // picked here, so the bold of Helvetica Neue / Helvetica / Arial is used.
        ["Helvetica Neue", "Helvetica", "Arial"]
            .iter()
            .find_map(|f| scanned(f))
    }

    /// This font, otherwise the system font, otherwise any installed font.
    fn data_or_fallback(&self) -> Option<FontData> {
        self.data().or_else(|| UiFont::system().data()).or_else(|| {
            scanned_fonts().iter().find_map(|f| {
                let mut data = FontData::from_owned(std::fs::read(&f.path).ok()?);
                data.index = f.index;
                Some(data)
            })
        })
    }
}

/// The system's monospace font, for the console (Consolas on Windows, Menlo on macOS, the
/// desktop's monospace font on Linux).
fn monospace_data() -> Option<FontData> {
    if cfg!(all(unix, not(target_os = "macos")))
        && let Some(data) = fontconfig_file("monospace:style=Regular")
    {
        return Some(data);
    }
    let paths: &[&str] = if cfg!(windows) {
        &[
            "C:\\Windows\\Fonts\\consola.ttf",
            "C:\\Windows\\Fonts\\lucon.ttf",
            "C:\\Windows\\Fonts\\cour.ttf",
        ]
    } else if cfg!(target_os = "macos") {
        &[
            "/System/Library/Fonts/Menlo.ttc",
            "/System/Library/Fonts/Monaco.ttf",
            "/System/Library/Fonts/Supplemental/Courier New.ttf",
        ]
    } else {
        &[
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
            "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
        ]
    };
    paths
        .iter()
        .find_map(|p| std::fs::read(p).ok())
        .map(FontData::from_owned)
}

/// An installed font family (its regular face and, if there is one, its bold face).
pub struct SystemFont {
    pub family: String,
    path: std::path::PathBuf,
    index: u32,
    bold: Option<(std::path::PathBuf, u32)>,
}

static SYSTEM_FONTS: std::sync::OnceLock<Vec<SystemFont>> = std::sync::OnceLock::new();

/// Starts looking up the installed fonts in the background (takes a moment on systems with
/// many fonts), so the font list in the settings is ready when it is opened.
pub fn scan_fonts_in_background() {
    std::thread::spawn(|| {
        scanned_fonts();
        coverage();
    });
}

/// Which characters an installed font has: (font, sorted code point ranges, number of
/// characters).
type Coverage = (&'static SystemFont, Vec<(u32, u32)>, u32);

/// Built in the background after the font list.
static COVERAGE: std::sync::OnceLock<Vec<Coverage>> = std::sync::OnceLock::new();

fn coverage() -> &'static [Coverage] {
    use skrifa::MetadataProvider as _;
    COVERAGE.get_or_init(|| {
        scanned_fonts()
            .iter()
            .filter_map(|f| {
                let bytes = std::fs::read(&f.path).ok()?;
                let font = skrifa::FontRef::from_index(&bytes, f.index).ok()?;
                let ranges = code_point_ranges(font.charmap().mappings().map(|(c, _)| c));
                let count = ranges.iter().map(|(a, b)| b - a + 1).sum();
                Some((f, ranges, count))
            })
            .collect()
    })
}

/// Merges code points in ascending order into inclusive ranges.
fn code_point_ranges(points: impl Iterator<Item = u32>) -> Vec<(u32, u32)> {
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for c in points {
        match ranges.last_mut() {
            Some((_, end)) if c <= *end + 1 => *end = (*end).max(c),
            _ => ranges.push((c, c)),
        }
    }
    ranges
}

/// Finds an installed font for characters that neither the interface font nor the fixed
/// fallbacks of [`install_fonts`] have (e.g. Yi syllables in a player name), the way browsers do.
/// Of the fonts with the character, the one with the most characters wins (a broad Unicode
/// font rather than a decorative one).
pub struct SystemFontFallback;

impl egui::FontProvider for SystemFontFallback {
    fn font_for(&self, request: &egui::FallbackRequest<'_>) -> Option<egui::FontInsert> {
        let c = u32::from(request.cluster.chars().next()?);
        // Waits for the background scan: egui asks only once per character, so a `None`
        // while the scan still runs would leave the character a box for good.
        let (font, _, _) = coverage()
            .iter()
            .filter(|(_, ranges, _)| {
                ranges
                    .binary_search_by(|&(a, b)| {
                        if b < c {
                            std::cmp::Ordering::Less
                        } else if a > c {
                            std::cmp::Ordering::Greater
                        } else {
                            std::cmp::Ordering::Equal
                        }
                    })
                    .is_ok()
            })
            .max_by_key(|(_, _, count)| *count)?;
        let mut data = FontData::from_owned(std::fs::read(&font.path).ok()?);
        data.index = font.index;
        let families = [FontFamily::Proportional, FontFamily::Monospace, bold()]
            .into_iter()
            .map(|family| egui::epaint::text::InsertFontFamily {
                family,
                priority: egui::epaint::text::FontPriority::Lowest,
            })
            .collect();
        Some(egui::FontInsert {
            name: format!("system:{}:{}", font.path.display(), font.index),
            data: crisp(data),
            families,
        })
    }
}

/// The installed fonts, `None` while they are still being looked up.
pub fn system_fonts() -> Option<&'static [SystemFont]> {
    SYSTEM_FONTS.get().map(Vec::as_slice)
}

/// The installed fonts (waits for the lookup).
fn scanned_fonts() -> &'static [SystemFont] {
    SYSTEM_FONTS.get_or_init(|| {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        // Per family the face closest to regular (weight 400, upright, normal width) and the
        // one closest to bold (weight 700).
        let mut best: std::collections::BTreeMap<String, (u32, SystemFont)> = Default::default();
        let mut bold: std::collections::HashMap<String, (u32, std::path::PathBuf, u32)> =
            Default::default();
        for face in db.faces() {
            let fontdb::Source::File(path) = &face.source else {
                continue;
            };
            let Some((family, _)) = face.families.first() else {
                continue;
            };
            // Names starting with "." are the system's private fonts (macOS).
            if family.is_empty() || family.starts_with('.') {
                continue;
            }
            let shape = if face.style == fontdb::Style::Normal {
                0
            } else {
                1000
            } + (face.stretch.to_number() as i32 - 5).unsigned_abs() * 100;
            let score = u32::from(face.weight.0.abs_diff(400)) + shape;
            let key = family.to_lowercase();
            if face.weight.0 >= 600 {
                let bold_score = u32::from(face.weight.0.abs_diff(700)) + shape;
                if bold.get(&key).is_none_or(|(s, _, _)| bold_score < *s) {
                    bold.insert(key.clone(), (bold_score, path.clone(), face.index));
                }
            }
            if best.get(&key).is_none_or(|(s, _)| score < *s) {
                best.insert(
                    key,
                    (
                        score,
                        SystemFont {
                            family: family.clone(),
                            path: path.clone(),
                            index: face.index,
                            bold: None,
                        },
                    ),
                );
            }
        }
        best.into_iter()
            .map(|(key, (_, mut f))| {
                f.bold = bold.remove(&key).map(|(_, path, index)| (path, index));
                f
            })
            .collect()
    })
}

/// All fonts the settings offer: the system font and the installed fonts. `None` while the
/// installed fonts are still being looked up.
pub fn font_choices() -> Option<Vec<UiFont>> {
    let installed = system_fonts()?;
    let mut out = vec![UiFont::system()];
    let mut names: Vec<&str> = installed.iter().map(|f| f.family.as_str()).collect();
    names.sort_by_key(|n| n.to_lowercase());
    out.extend(names.into_iter().map(|n| UiFont(n.to_string())));
    Some(out)
}

/// Text smoothing (Settings → Misc → Font): sub-pixel ("ClearType") anti-aliasing uses the
/// red, green and blue stripes of each screen pixel, which makes small text much sharper on
/// normal screens. It needs OpenGL 3.3 (see `vendor/README.md`); without it, text is drawn
/// in gray.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TextSmoothing {
    /// Sub-pixel (RGB) on normal screens, gray on high-DPI screens (150 % and up, Retina),
    /// where the pixels are too small for it to help.
    #[default]
    Auto,
    /// Sub-pixel for screens with red, green, blue stripes (almost all).
    Rgb,
    /// Sub-pixel for screens with blue, green, red stripes.
    Bgr,
    /// Gray anti-aliasing.
    Gray,
}

impl TextSmoothing {
    pub const ALL: [TextSmoothing; 4] = [
        TextSmoothing::Auto,
        TextSmoothing::Rgb,
        TextSmoothing::Bgr,
        TextSmoothing::Gray,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TextSmoothing::Auto => tr!("Automatic"),
            TextSmoothing::Rgb => tr!("ClearType (RGB)"),
            TextSmoothing::Bgr => tr!("ClearType (BGR)"),
            TextSmoothing::Gray => tr!("Grayscale"),
        }
    }

    fn order(self, pixels_per_point: f32) -> egui::epaint::text::SubpixelOrder {
        use egui::epaint::text::SubpixelOrder;
        match self {
            TextSmoothing::Auto if pixels_per_point < 1.5 => SubpixelOrder::Rgb,
            TextSmoothing::Auto | TextSmoothing::Gray => SubpixelOrder::None,
            TextSmoothing::Rgb => SubpixelOrder::Rgb,
            TextSmoothing::Bgr => SubpixelOrder::Bgr,
        }
    }
}

/// How strongly glyph coverage is darkened. Gray anti-aliasing in the light skin needs fuller
/// strokes (thin gray text looks blurry); sub-pixel text is sharp already and a strong curve
/// would only make its color fringes stand out, so it gets a mild one (like ClearType's).
fn text_transfer(dark: bool) -> egui::epaint::FontColorTransferFunction {
    use egui::epaint::FontColorTransferFunction;
    if egui::epaint::text::subpixel_order() != egui::epaint::text::SubpixelOrder::None {
        FontColorTransferFunction::Gamma(0.8)
    } else if dark {
        FontColorTransferFunction::DARK_MODE_DEFAULT
    } else {
        FontColorTransferFunction::Gamma(0.55)
    }
}

/// Can the graphics driver show sub-pixel text (known after the first frame)?
pub fn subpixel_supported() -> bool {
    eframe::egui_glow::SUBPIXEL_TEXT_SUPPORTED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Applies the text smoothing for the current screen; installs the fonts again when it
/// changes (e.g. the window moved to a screen with another scaling). Cheap; every frame.
pub fn update_text_smoothing(ctx: &egui::Context, smoothing: TextSmoothing, font: &UiFont) {
    let order = if subpixel_supported() {
        smoothing.order(ctx.pixels_per_point())
    } else {
        egui::epaint::text::SubpixelOrder::None
    };
    if order != egui::epaint::text::subpixel_order() {
        egui::epaint::text::set_subpixel_order(order);
        ctx.global_style_mut(|style| {
            style.visuals.text_options.color_transfer_function =
                text_transfer(style.visuals.dark_mode);
        });
        install_fonts(ctx, font);
    }
}

/// Font list previews: the name of a font drawn in that font.
struct Preview {
    texture: egui::TextureHandle,
    /// Size in points.
    size: egui::Vec2,
}

type PreviewCache = std::collections::HashMap<(String, u32), Option<Preview>>;
static PREVIEWS: std::sync::Mutex<Option<PreviewCache>> = std::sync::Mutex::new(None);

/// `text` drawn in `font` at `size` points, for the font list in the settings. Fonts are
/// only read when their entry is shown, at most `budget` per frame (it is counted down);
/// `Err(true)` = not drawn yet (ask again next frame), `Err(false)` = this font cannot draw
/// the text (show it in the interface font instead).
pub fn font_preview(
    ctx: &egui::Context,
    font: &UiFont,
    text: &str,
    size: f32,
    budget: &mut u32,
) -> Result<(egui::TextureId, egui::Vec2), bool> {
    let ppp = ctx.pixels_per_point();
    let key = (font.0.clone(), (ppp * 100.0).round() as u32);
    let mut cache = PREVIEWS.lock().unwrap_or_else(|e| e.into_inner());
    let cache = cache.get_or_insert_with(Default::default);
    if let Some(entry) = cache.get(&key) {
        return entry
            .as_ref()
            .map(|p| (p.texture.id(), p.size))
            .ok_or(false);
    }
    if *budget == 0 {
        return Err(true);
    }
    *budget -= 1;
    let preview = font
        .data()
        .and_then(|data| rasterize(&data, text, size * ppp))
        .map(|image| {
            let size = egui::vec2(image.size[0] as f32, image.size[1] as f32) / ppp;
            let texture = ctx.load_texture(
                format!("font-preview-{}", font.0),
                image,
                egui::TextureOptions::LINEAR,
            );
            Preview { texture, size }
        });
    let result = preview
        .as_ref()
        .map(|p| (p.texture.id(), p.size))
        .ok_or(false);
    cache.insert(key, preview);
    result
}

/// White text with the coverage as alpha (tinted when drawn); `None` if the font has none of
/// the letters.
fn rasterize(data: &FontData, text: &str, em_px: f32) -> Option<egui::ColorImage> {
    use skrifa::MetadataProvider as _;
    use skrifa::instance::{LocationRef, Size};
    use skrifa::outline::{DrawSettings, OutlinePen};
    use vello_cpu::{color, kurbo};

    /// Collects a glyph outline into a `kurbo` path at (`x`, `y`), Y pointing down.
    struct Pen<'a> {
        path: &'a mut kurbo::BezPath,
        x: f64,
        y: f64,
    }
    impl Pen<'_> {
        fn p(&self, x: f32, y: f32) -> (f64, f64) {
            (self.x + f64::from(x), self.y - f64::from(y))
        }
    }
    impl OutlinePen for Pen<'_> {
        fn move_to(&mut self, x: f32, y: f32) {
            let p = self.p(x, y);
            self.path.move_to(p);
        }
        fn line_to(&mut self, x: f32, y: f32) {
            let p = self.p(x, y);
            self.path.line_to(p);
        }
        fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
            let (c, p) = (self.p(cx0, cy0), self.p(x, y));
            self.path.quad_to(c, p);
        }
        fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
            let (c0, c1, p) = (self.p(cx0, cy0), self.p(cx1, cy1), self.p(x, y));
            self.path.curve_to(c0, c1, p);
        }
        fn close(&mut self) {
            self.path.close_path();
        }
    }

    let font = skrifa::FontRef::from_index((*data.font).as_ref(), data.index).ok()?;
    let size = Size::new(em_px);
    let location = LocationRef::default();
    let charmap = font.charmap();
    if text
        .chars()
        .all(|c| charmap.map(c).is_none_or(|g| g.to_u32() == 0))
    {
        return None;
    }
    let metrics = font.metrics(size, location);
    let glyph_metrics = font.glyph_metrics(size, location);
    let outlines = font.outline_glyphs();
    let (ascent, descent) = (metrics.ascent, metrics.descent);
    let baseline = f64::from(ascent.ceil() + 1.0);
    let mut path = kurbo::BezPath::new();
    let mut x = 1.0f32;
    for c in text.chars() {
        let id = charmap.map(c).unwrap_or_default();
        if let Some(outline) = outlines.get(id) {
            let mut pen = Pen {
                path: &mut path,
                x: f64::from(x),
                y: baseline,
            };
            // A broken glyph only leaves a gap in the preview.
            let _ = outline.draw(DrawSettings::unhinted(size, location), &mut pen);
        }
        x += glyph_metrics.advance_width(id).unwrap_or(0.0);
    }
    let (w, h) = (
        x.ceil() as usize + 2,
        (ascent.ceil() - descent.floor()) as usize + 2,
    );
    if w > 4000 || h > 400 {
        return None;
    }
    let (w16, h16) = (w as u16, h as u16);
    let mut ctx = vello_cpu::RenderContext::new(w16, h16);
    ctx.set_paint(color::OpaqueColor::<color::Srgb>::WHITE);
    ctx.fill_path(&path);
    let mut pixmap = vello_cpu::Pixmap::new(w16, h16);
    ctx.render(&mut pixmap, &mut vello_cpu::Resources::new());
    // White, premultiplied: the alpha channel is the coverage.
    let pixels = pixmap
        .data_as_u8_slice()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|px| egui::Color32::from_white_alpha(px[3]))
        .collect();
    Some(egui::ColorImage::new([w, h], pixels))
}

/// The font file fontconfig picks for `pattern` (e.g. "monospace:style=Regular").
fn fontconfig_file(pattern: &str) -> Option<FontData> {
    let out = std::process::Command::new("fc-match")
        .args(["-f", "%{file}\n%{index}", pattern])
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let mut lines = text.lines();
    let path = lines.next()?.trim();
    let lower = path.to_ascii_lowercase();
    if ![".ttf", ".otf", ".ttc", ".otc"]
        .iter()
        .any(|e| lower.ends_with(e))
    {
        return None;
    }
    let mut data = FontData::from_owned(std::fs::read(path).ok()?);
    data.index = lines
        .next()
        .and_then(|i| i.trim().parse().ok())
        .unwrap_or(0);
    Some(data)
}

/// Installs the chosen interface font and the system's monospace font (console) with
/// fallbacks for all other scripts. Only fonts of the system are used.
pub fn install_fonts(ctx: &egui::Context, font: &UiFont) {
    // Fallbacks for characters the interface font does not have (symbols, CJK, Cyrillic variants,
    // emoji, ...) - player and server names use all of Unicode.
    let fallbacks: &[&str] = if cfg!(windows) {
        &[
            "C:\\Windows\\Fonts\\segoeui.ttf",
            "C:\\Windows\\Fonts\\seguisym.ttf",
            "C:\\Windows\\Fonts\\seguiemj.ttf",
            "C:\\Windows\\Fonts\\arialuni.ttf",
            "C:\\Windows\\Fonts\\msyh.ttc",
            "C:\\Windows\\Fonts\\msgothic.ttc",
            "C:\\Windows\\Fonts\\malgun.ttf",
            "C:\\Windows\\Fonts\\Nirmala.ttf",
            "C:\\Windows\\Fonts\\ebrima.ttf",
            "C:\\Windows\\Fonts\\taile.ttf",
            "C:\\Windows\\Fonts\\himalaya.ttf",
            "C:\\Windows\\Fonts\\mmrtext.ttf",
            "C:\\Windows\\Fonts\\phagspa.ttf",
            "C:\\Windows\\Fonts\\gadugi.ttf",
        ]
    } else if cfg!(target_os = "macos") {
        &[
            "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
            "/Library/Fonts/Arial Unicode.ttf",
            "/System/Library/Fonts/Apple Symbols.ttf",
            "/System/Library/Fonts/PingFang.ttc",
            "/System/Library/Fonts/AppleSDGothicNeo.ttc",
            "/System/Library/Fonts/Hiragino Sans GB.ttc",
        ]
    } else {
        &[
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansSymbols-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansSymbols2-Regular.ttf",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            "/usr/share/fonts/truetype/unifont/unifont.ttf",
        ]
    };

    let mut fonts = FontDefinitions::default();
    let ui_font = font.data_or_fallback();
    let monospace = monospace_data().or_else(|| ui_font.clone());
    if let Some(data) = ui_font {
        fonts.font_data.insert("ui".to_owned(), crisp(data).into());
    }
    if let Some(data) = monospace {
        fonts
            .font_data
            .insert("mono".to_owned(), crisp(data).into());
    }
    let first = |fonts: &mut FontDefinitions, family: FontFamily, name: &str| {
        fonts
            .families
            .entry(family)
            .or_default()
            .insert(0, name.to_owned());
    };
    if fonts.font_data.contains_key("ui") {
        first(&mut fonts, FontFamily::Proportional, "ui");
    }
    if fonts.font_data.contains_key("mono") {
        first(&mut fonts, FontFamily::Monospace, "mono");
    }
    // Bold text (server name in the info panel): the font's bold face, else the font itself.
    let bold_data = font.bold_data().or_else(|| {
        font.data()
            .is_none()
            .then(|| UiFont::system().bold_data())
            .flatten()
    });
    let mut bold_family = Vec::new();
    if let Some(data) = bold_data {
        fonts
            .font_data
            .insert("ui-bold".to_owned(), crisp(data).into());
        bold_family.push("ui-bold".to_owned());
    }
    bold_family.extend(
        fonts
            .families
            .get(&FontFamily::Proportional)
            .cloned()
            .unwrap_or_default(),
    );
    fonts.families.insert(bold(), bold_family);

    // Fallbacks go right after the main font in both families.
    let mut position = 1;
    for (i, path) in fallbacks.iter().enumerate() {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let name = format!("fallback-{i}");
        fonts
            .font_data
            .insert(name.clone(), crisp(FontData::from_owned(bytes)).into());
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            let list = fonts.families.entry(family).or_default();
            let at = position.min(list.len());
            list.insert(at, name.clone());
        }
        // Bold: after the bold face and the interface font.
        let list = fonts.families.entry(bold()).or_default();
        let at = list
            .iter()
            .position(|n| n == "ui")
            .map_or(list.len(), |i| i + position);
        list.insert(at.min(list.len()), name.clone());
        position += 1;
    }
    ctx.set_fonts(fonts);
}

/// Font family of bold text (the interface font's bold face).
pub fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One frame with a dropdown at the top; returns whether its list is open and its rect.
    fn combo_frame(
        ctx: &egui::Context,
        events: Vec<egui::Event>,
        t: &mut f64,
    ) -> (bool, egui::Rect) {
        *t += 0.1;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            events,
            time: Some(*t),
            ..Default::default()
        };
        let mut open = false;
        let mut rect = egui::Rect::NOTHING;
        let mut out = ctx.run_ui(input, |ui| {
            close_popups_on_click_away(ui.ctx());
            let r = combo("c").selected_text("x").show_ui(ui, |ui| {
                open = true;
                ui.label("a");
            });
            rect = r.response.rect;
        });
        out.textures_delta.clear();
        (open, rect)
    }

    fn button(pos: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        }
    }

    /// Opens the dropdown with a click; returns the context and the time.
    fn open_combo() -> (egui::Context, f64) {
        let ctx = egui::Context::default();
        let mut t = 0.0;
        let (_, rect) = combo_frame(&ctx, vec![], &mut t);
        let p = rect.center();
        combo_frame(
            &ctx,
            vec![egui::Event::PointerMoved(p), button(p, true)],
            &mut t,
        );
        combo_frame(&ctx, vec![button(p, false)], &mut t);
        assert!(combo_frame(&ctx, vec![], &mut t).0, "dropdown did not open");
        (ctx, t)
    }

    #[test]
    fn dropdown_closes_when_the_window_loses_focus() {
        let (ctx, mut t) = open_combo();
        combo_frame(&ctx, vec![egui::Event::WindowFocused(false)], &mut t);
        assert!(!combo_frame(&ctx, vec![], &mut t).0);
    }

    #[test]
    fn dropdown_closes_on_a_long_press_outside() {
        let (ctx, mut t) = open_combo();
        let p = egui::pos2(700.0, 500.0);
        combo_frame(
            &ctx,
            vec![egui::Event::PointerMoved(p), button(p, true)],
            &mut t,
        );
        t += 2.0; // held longer than a click
        combo_frame(&ctx, vec![button(p, false)], &mut t);
        assert!(!combo_frame(&ctx, vec![], &mut t).0);
    }

    #[test]
    fn dropdown_button_still_toggles() {
        let (ctx, mut t) = open_combo();
        let (_, rect) = combo_frame(&ctx, vec![], &mut t);
        let p = rect.center();
        combo_frame(&ctx, vec![button(p, true)], &mut t);
        combo_frame(&ctx, vec![button(p, false)], &mut t);
        assert!(
            !combo_frame(&ctx, vec![], &mut t).0,
            "a click on its button closes it"
        );
    }

    #[test]
    fn code_points_merge_into_ranges() {
        let points = [0x41, 0x42, 0x43, 0x61, 0xA000, 0xA001, 0xA48C];
        assert_eq!(
            code_point_ranges(points.into_iter()),
            vec![
                (0x41, 0x43),
                (0x61, 0x61),
                (0xA000, 0xA001),
                (0xA48C, 0xA48C)
            ]
        );
    }

    #[test]
    fn small_text_sizes_load_unchanged() {
        for (json, size) in [("\"px10\"", TextSize::Px10), ("\"px11\"", TextSize::Px11)] {
            assert_eq!(serde_json::from_str::<TextSize>(json).unwrap(), size);
            assert_eq!(serde_json::to_string(&size).unwrap(), json);
        }
        assert_eq!(TextSize::Px10.zoom(), 10.0 / BODY_SIZE);
        assert_eq!(TextSize::default(), TextSize::Px12);
    }

    #[test]
    fn scroll_areas_do_not_fade_their_edges() {
        let ctx = egui::Context::default();
        apply(&ctx, Theme::Dark);
        assert_eq!(ctx.global_style().spacing.scroll.fade.strength, 0.0);
    }

    #[test]
    fn skins_load_and_dark_is_default() {
        for (json, theme) in [
            ("\"light\"", Theme::Light),
            ("\"dark\"", Theme::Dark),
            ("\"modern\"", Theme::Light),
            ("\"modern_dark\"", Theme::Dark),
        ] {
            assert_eq!(serde_json::from_str::<Theme>(json).unwrap(), theme);
        }
        assert_eq!(serde_json::to_string(&Theme::Dark).unwrap(), "\"dark\"");
        assert_eq!(Theme::default(), Theme::Dark);
    }
}
