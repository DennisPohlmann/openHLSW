//! Game icons (assets/games/*.ico, packed into an atlas by build.rs).

use std::collections::HashMap;

use eframe::egui::{self, Color32, Rect, Sense, TextureHandle, Ui};

const ATLAS_PNG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/game_icons.png"));
const ATLAS16_PNG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/game_icons16.png"));
const ATLAS_NAMES: &str = include_str!(concat!(env!("OUT_DIR"), "/game_icons.txt"));
const COLUMNS: usize = 16;

/// Window icon (64x64 RGBA) from assets/openhlsw.ico.
pub const APP_ICON_RGBA: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/app_icon.rgba"));

pub struct GameIcons {
    /// 16 px cells (normal screens) and 32 px cells (high-DPI screens).
    small: TextureHandle,
    large: TextureHandle,
    index: HashMap<&'static str, usize>,
    rows: usize,
}

fn load_atlas(ctx: &egui::Context, name: &str, png_bytes: &[u8]) -> Option<TextureHandle> {
    let decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let size = [info.width as usize, info.height as usize];
    let image = egui::ColorImage::from_rgba_unmultiplied(size, &buf[..info.buffer_size()]);
    Some(ctx.load_texture(name, image, egui::TextureOptions::LINEAR))
}

impl GameIcons {
    pub fn load(ctx: &egui::Context) -> Option<Self> {
        let small = load_atlas(ctx, "game-icons-16", ATLAS16_PNG)?;
        let large = load_atlas(ctx, "game-icons-32", ATLAS_PNG)?;
        let rows = small.size()[1] / 16;
        let index = ATLAS_NAMES
            .split(',')
            .filter(|n| !n.is_empty())
            .enumerate()
            .map(|(i, n)| (n, i))
            .collect();
        Some(Self {
            small,
            large,
            index,
            rows: rows.max(1),
        })
    }

    /// Draws the icon (or reserves the space if there is none): 16x16 screen pixels on
    /// whole pixels, so it is sharp and never cut off. `size` is the most it may take
    /// (in points); in a row lower than that the icon is scaled down to fit completely.
    pub fn show(&self, ui: &mut Ui, key: &str, size: f32) -> egui::Response {
        let ppp = ui.pixels_per_point();
        // 16 points (16 screen pixels at 100 %), at most `size` and the row height.
        let limit = size.min(ui.available_height().max(8.0)).min(16.0) * ppp;
        let px = limit.floor().max(1.0);
        let side = px / ppp;
        let (rect, response) = ui.allocate_exact_size(egui::vec2(side, side), Sense::hover());
        self.paint(ui, key, rect);
        response
    }

    /// Size of the space [`Self::paint`] needs for a 16 px icon (whole screen pixels).
    pub fn slot(ui: &Ui) -> egui::Vec2 {
        let ppp = ui.pixels_per_point();
        egui::Vec2::splat((16.0 * ppp).floor().max(1.0) / ppp)
    }

    /// Draws the icon into `rect` (e.g. a [`Self::slot`] inside a button), at its left edge
    /// and vertically centered, as large as the rect's height allows (at most 16 px).
    pub fn paint(&self, ui: &Ui, key: &str, rect: Rect) {
        let ppp = ui.pixels_per_point();
        let px = (rect.height().min(16.0) * ppp).round().max(1.0);
        let side = px / ppp;
        if let Some(&i) = self.index.get(key) {
            let (col, row) = (i % COLUMNS, i / COLUMNS);
            let texture = if px > 16.0 { &self.large } else { &self.small };
            let (cols, rows) = (COLUMNS as f32, self.rows as f32);
            let uv = Rect::from_min_size(
                egui::pos2(col as f32 / cols, row as f32 / rows),
                egui::vec2(1.0 / cols, 1.0 / rows),
            );
            // On whole screen pixels: 1:1 copies of the 16 px pictures.
            let min = egui::pos2(
                (rect.min.x * ppp).round() / ppp,
                (rect.center().y * ppp - px / 2.0).round() / ppp,
            );
            let target = Rect::from_min_size(min, egui::vec2(side, side));
            ui.painter().image(texture.id(), target, uv, Color32::WHITE);
        }
    }
}

/// Icon for a server whose game is not recognized (no answer yet, offline).
pub const UNKNOWN: &str = "Unknown";

/// Icon of the server's operating system ([`openhlsw::a2s::ServerInfo::environment`]),
/// none when it is unknown or has no icon (OpenBSD, NetBSD: unreadable at 16 px).
/// The black Apple and iOS logos have white variants for the dark theme.
pub fn icon_for_os(environment: u8, dark: bool) -> Option<&'static str> {
    match environment {
        b'l' => Some("OS_Linux"),
        b'w' => Some("OS_Windows"),
        b'm' | b'o' if dark => Some("OS_macOS_dark"),
        b'm' | b'o' => Some("OS_macOS_light"),
        b'f' => Some("OS_FreeBSD"),
        b'a' => Some("OS_Android"),
        b'i' if dark => Some("OS_iOS_dark"),
        b'i' => Some("OS_iOS_light"),
        _ => None,
    }
}

/// Icon of a Source server, from its Steam AppID or game folder.
pub fn icon_for_server(app_id: u32, folder: &str) -> &'static str {
    if openhlsw::a2s::is_goldsrc_app(app_id) {
        return match folder.to_ascii_lowercase().as_str() {
            "cstrike" => "HL_CS",
            "czero" => "HL_CZ",
            "dod" => "HL_DoD",
            "tfc" => "HL_TFC",
            "dmc" => "HL_DMC",
            "ns" => "HL_NS",
            "ts" => "HL_TS",
            "firearms" => "HL_FA",
            "frontline" => "HL_FLF",
            "ios" => "HL_IOS",
            _ => "HL",
        };
    }
    match app_id {
        240 => "HL2_CSS",
        730 => "HL2_CS2",
        440 => "HL2_TF2",
        300 => "HL2_DoD",
        4000 => "HL2_GM",
        222880 | 447820 => "HL2_INS",
        17520 => "HL2_Synergy",
        17500 => "HL2_ZPS",
        500 => "L4D",
        550 => "L4D2",
        630 => "HL2_AS",
        _ => match folder.to_ascii_lowercase().as_str() {
            "ageofchivalry" => "HL2_AoC",
            "fortressforever" | "ff" => "HL2_FF",
            "sourceforts" => "HL2_SourceForts",
            "obsidian" => "HL2_OC",
            "diprip" => "HL2_DIPRIP",
            "cspromod" => "HL2_CSPromod",
            _ => "HL2",
        },
    }
}

/// Icon for a GameSpy server by its `gamename`, else by its protocol `version` (1, 2, 3).
/// `folder` is the gamename, for Battlefield 2 / 2142 mods "gamename/mod".
pub fn icon_for_gamespy(folder: &str, version: u8) -> &'static str {
    let folder = folder.to_ascii_lowercase();
    let (gamename, mod_dir) = folder.split_once('/').unwrap_or((folder.as_str(), ""));
    match gamename {
        "dh2005" | "deerhunter2005" | "deerhunt2005" => "DH2005",
        "battlefield2" if mod_dir == "xpack" => "BF2_XPACK",
        "battlefield2" => "BF2",
        "stella" => "BF2142",
        "bfvietnam" => "BFV",
        "armedass" => "ARMA",
        "arma2" | "arma2pc" => "ARMA2",
        "crysis" => "Crysis",
        "crysiswars" => "CrysisWars",
        "minecraft" => "Minecraft",
        _ => match version {
            1 => "GS1",
            3 => "GS3",
            _ => "GS2",
        },
    }
}

/// Icon for an entry of the "My Games" list: the game picker's icon, so both always agree.
/// Steam games missing from the picker (auto-detected Source games) get their server icon.
pub fn icon_for_game(name: &str, app_id: Option<u32>) -> &'static str {
    crate::games::GAMES
        .iter()
        .find(|g| g.name == name)
        .map(|g| g.icon)
        .or_else(|| app_id.map(|id| icon_for_server(id, "")))
        .unwrap_or("Generic")
}

#[cfg(test)]
mod tests {
    /// Every operating system icon has its file (and so its row in ICONS.tsv).
    #[test]
    fn os_icons_exist() {
        for env in *b"lwmofai" {
            for dark in [false, true] {
                let key = super::icon_for_os(env, dark).unwrap();
                let file = format!("{}/assets/games/{key}.ico", env!("CARGO_MANIFEST_DIR"));
                assert!(std::path::Path::new(&file).exists(), "no {file}");
            }
        }
        assert_eq!(super::icon_for_os(b'b', false), None);
        assert_eq!(super::icon_for_os(0, true), None);
    }

    /// The "game not recognized" icon has its file, so the key keeps its place in the list.
    #[test]
    fn unknown_icon_exists() {
        let file = format!(
            "{}/assets/games/GameType_{}.ico",
            env!("CARGO_MANIFEST_DIR"),
            super::UNKNOWN
        );
        assert!(std::path::Path::new(&file).exists(), "no {file}");
    }

    /// Known GameSpy games keep their icon; others get the icon of their protocol version.
    #[test]
    fn gamespy_icons() {
        use super::icon_for_gamespy;
        assert_eq!(icon_for_gamespy("battlefield2", 3), "BF2");
        assert_eq!(icon_for_gamespy("stella", 3), "BF2142");
        assert_eq!(icon_for_gamespy("ut", 1), "GS1");
        assert_eq!(icon_for_gamespy("halor", 2), "GS2");
        assert_eq!(icon_for_gamespy("swat4", 3), "GS3");
        assert_eq!(icon_for_gamespy("x", 0), "GS2");
        assert_eq!(icon_for_gamespy("minecraft", 3), "Minecraft");
    }
}
