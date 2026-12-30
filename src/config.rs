//! Persistent settings: server list, saved RCON passwords, refresh options.
//! Stored as JSON in the user's config directory
//! (Windows: %APPDATA%\openHLSW\config.json, Linux: ~/.config/openHLSW/config.json).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::settings::Settings;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Servers of the current server list.
    pub servers: Vec<SavedServer>,
    /// Name of the current server list.
    pub list_name: String,
    /// All other server lists.
    pub other_lists: Vec<SavedList>,
    /// "View Connect Log": newest last.
    pub connect_log: Vec<String>,
    /// RCON console command history, newest last; see [`history_to_save`] (shared with the
    /// console tool `openhlsw-tui`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub console_history: Vec<String>,
    pub selected: Option<String>,
    /// How the lists were sorted and which tab was open when the program was closed.
    pub list_state: ListState,
    /// The old global "Hide": only fills in servers of a config written before the RCON
    /// settings were kept per server (each server keeps its own in [`SavedServer`]). New
    /// servers always start with Hide on.
    pub hide_rcon_password: bool,
    /// The old global "Auto Update Status", like `hide_rcon_password`.
    pub auto_update_status: bool,
    #[serde(flatten)]
    pub settings: Settings,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            servers: Vec::new(),
            list_name: DEFAULT_LIST_NAME.into(),
            other_lists: Vec::new(),
            connect_log: Vec::new(),
            console_history: Vec::new(),
            selected: None,
            list_state: ListState::default(),
            hide_rcon_password: true,
            auto_update_status: true,
            settings: Settings::default(),
        }
    }
}

/// Sort column and ascending of the server, players and rules lists, the open tab and the
/// column widths of all lists;
/// `None` = the default. Columns and tabs by their (untranslated) titles, so a name this
/// version does not know just falls back to the default.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_sort: Option<(String, bool)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player_sort: Option<(String, bool)>,
    /// Rules list: 0 = server order, 1 = key, 2 = value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_sort: Option<(usize, bool)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab: Option<String>,
    /// Column widths of every list by its id, each column by its key (untranslated title,
    /// or its place in lists whose columns never change); not the last column, that one
    /// takes the rest. Kept here and not only in the egui memory: egui files its values
    /// under a type hash that changes with every build, so an update would lose them.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub column_widths: ColumnWidths,
}

/// List id -> column key -> width.
pub type ColumnWidths = std::collections::BTreeMap<String, std::collections::BTreeMap<String, f32>>;

pub const DEFAULT_LIST_NAME: &str = "Custom server list";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedList {
    pub name: String,
    #[serde(default)]
    pub servers: Vec<SavedServer>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavedServer {
    pub address: String,
    /// HLSW key of the game chosen when the server was added (decides the query
    /// protocol); missing = detected automatically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game: Option<String>,
    /// Only present when "Save" is checked. Stored in plain text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rcon_password: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
    /// Extra start parameters for this server (Server Properties → Additional parameters).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub params: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_connected: Option<String>,
    /// Last known server info (name, map, game, players, ...), shown while the server is
    /// offline or not answered yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info: Option<openhlsw::a2s::ServerInfo>,
    /// Last successful query (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<String>,
    /// Last known ping in ms (shown until the server answers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ping: Option<u32>,
    /// IP of the last answer (servers with a host name): only for the flag and location
    /// shown until the server answers again, never used to connect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ip: Option<std::net::IpAddr>,
    /// Why the server was offline when the list was saved ("Timeout", "Port unreachable"),
    /// so it starts red with its last seen time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline: Option<String>,
    /// The rules the server list columns need (AddOn, Anti Cheat, Ranking, Limits ...);
    /// present once the server sent its rules, even when none of them is among those.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<Vec<openhlsw::a2s::Rule>>,
    /// Rcon Config → Hide; missing = [`Config::hide_rcon_password`] for entries of this
    /// config, on for imported servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hide_rcon_password: Option<bool>,
    /// Rcon Config → Auto Update Status; missing = [`Config::auto_update_status`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_update_status: Option<bool>,
    /// Seconds between two automatic `status` commands; missing = the default (30 s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_interval: Option<u32>,
}

pub use openhlsw::history::{history_to_save, is_secret_command};

pub fn path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("openHLSW").join("config.json"))
}

pub fn load() -> Config {
    path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save(config: &Config) -> std::io::Result<()> {
    let Some(path) = path() else { return Ok(()) };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_string_pretty(config).map_err(std::io::Error::other)?;
    // Write to a temp file first so a crash never leaves a truncated config behind.
    let tmp = path.with_extension("json.tmp");
    openhlsw::write_private(&tmp, json.as_bytes())?;
    std::fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_config_without_history_loads() {
        let config: Config = serde_json::from_str(r#"{"servers": []}"#).unwrap();
        assert!(config.console_history.is_empty());
    }
}
