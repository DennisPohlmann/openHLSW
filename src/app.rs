//! The openHLSW main window, laid out like HLSW 1.4:
//!
//! ```text
//! ┌ menu ─────────────────────────────────────────────────────────┐
//! │ Server list: [List (N)] [Half-Life 2] [address        ] [Add] │
//! │ toolbar · Password · Search                                   │
//! ├ server list ──────────────────────────────────────────────────┤
//! ├ server info ───────┬ players ─────────────────────────────────┤
//! │                    ├ rules (key / value) ─────────────────────┤
//! ├ Rcon Config / Console content ────────────────────────────────┤
//! │ Rcon Config | Console | Chat | …                              │
//! └ status bar ───────────────────────────────────────────────────┘
//! ```

mod mcp_tools;

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Button, Color32, DragValue, Frame, Key, Label, Layout, Margin, RichText,
    ScrollArea, Sense, Stroke, StrokeKind, TextEdit, TextStyle, TextWrapMode, Ui, WidgetText,
};
use egui_extras::{Column, TableBuilder, TableRow};

use openhlsw::a2s::{Player, QueryMeta, Rule, ServerInfo};
use openhlsw::address::ServerAddress;
use openhlsw::rcon::RconKind;
use openhlsw::rcon_text::{
    BanEntry, StatusPlayer, map_matches, parse_ban_list, parse_map_list, parse_status_players,
    players_from_status, stock_maps,
};
use openhlsw::serverlog::{
    ChatLine, LogListener, mask_rcon_password, parse_chat_line, parse_log_stamp,
};
use openhlsw::steamid::SteamId;

use crate::config::{self, Config, SavedList, SavedServer};
use crate::discover;
use crate::firewall;
use crate::flags::Flags;
use crate::game_icons::{self, GameIcons};
use crate::games;
use crate::geo::{self, GeoInfo};
use crate::iddb::{self, IdDb, IdEntry, IdKind};
use crate::native_window::NativeWindow;
use crate::server_io::{self, Field};
use crate::settings::{
    ConsoleLayout, ConsoleTabConfig, DialogResult, OnConnect, Settings, SettingsDialog,
    SettingsTab, SoundEvent, StartupSelection,
};
use crate::theme::{self, Palette, RowsContextMenu, Theme, menu_text};
use crate::typeahead::TypeAhead;
use crate::worker::{
    self, Event, Notifier, PortMapper, PortMapping, QueryKind, RconEvent, RconHandle, RconRequest,
    RconStatus, RconTag, ServerId,
};
use openhlsw::query::Protocol;

/// Seconds between two automatic `status` commands (Auto Update Status), per server.
const STATUS_INTERVAL_DEFAULT: u32 = 30;
const STATUS_INTERVAL_RANGE: std::ops::RangeInclusive<u32> = 5..=600;
/// After an RCON error (server down, connection refused) wait at least this long.
const STATUS_RETRY_AFTER_ERROR: u32 = 60;

/// Rules (cvars) change rarely; they are queried less often than info/players.
const RULES_REFRESH: Duration = Duration::from_secs(10);
/// Time for the first log line after Get Log (`log on` and every RCON command are logged).
/// Typing pause before the address field makes an entry in the list (see `update_draft`).
const ADDRESS_PAUSE: Duration = Duration::from_millis(800);
const LOG_WAIT: Duration = Duration::from_secs(15);
/// Queries per second to one IP address, for all servers on it together (at least the
/// per-server limit). Game server hosters run many servers on one address and their
/// firewalls limit the queries per sender: above that they answer with ICMP "port
/// unreachable" or "administratively prohibited" instead of letting the queries through.
const HOST_QUERY_RATE: f32 = 10.0;

/// Shared query budget of all servers on one IP address (see [`HOST_QUERY_RATE`]).
struct HostBudget {
    budget: f32,
    at: Instant,
    /// 0.1 … 1.0: halved after each ICMP error from the address, recovers with answers.
    factor: f32,
}

impl Default for HostBudget {
    fn default() -> Self {
        Self {
            // Full at the start, so all servers on one address are asked in the first round.
            budget: HOST_QUERY_RATE,
            at: Instant::now(),
            factor: 1.0,
        }
    }
}

impl HostBudget {
    fn answered(&mut self, packets: u32) {
        self.budget -= packets.saturating_sub(1) as f32;
        self.factor = (self.factor + 0.05).min(1.0);
    }

    fn failed(&mut self, unreachable: bool) {
        self.budget -= 1.0; // the retry
        if unreachable {
            // The address rejects us: slow down and pause until the budget has recovered.
            self.factor = (self.factor * 0.5).max(0.1);
            self.budget = self.budget.min(0.0);
        }
    }
}

/// Rules saved with a server for the server list columns (see `addon_list`, `addons_short`,
/// `ranking`, `anticheat`, `limits`, `game_short`) and the query limit.
const LIST_RULES: [&str; 32] = [
    "metamod_version",
    "sourcemod_version",
    "stripper_version",
    "mani_admin_plugin_version",
    "eventscripts_ver",
    "amxmodx_version",
    "amx_version",
    "atac_version",
    "amx_ptb_version",
    "adminmod_version",
    "dproto_version",
    "hlxce_version",
    "gamewe_plugin_version",
    "bf2_voip",
    "bf2142_voip",
    "bf2_anticheat",
    "bf2142_anticheat",
    "hlg_version",
    "__sxei",
    "sxei_version",
    "smac_version",
    "mp_timelimit",
    "mp_maxrounds",
    "mp_winlimit",
    "mp_fraglimit",
    "timelimit",
    "fraglimit",
    "gametype",
    "sv_max_queries_sec",
    "max_queries_sec",
    "sv_max_queries_window",
    "max_queries_window",
];

/// How long ago, counting up like HLSW: "42s", "5m 03s", "3h 07m", "4d 08h".
fn elapsed_short(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {:02}s", secs / 60, secs % 60),
        3600..86400 => format!("{}h {:02}m", secs / 3600, secs % 3600 / 60),
        _ => format!("{}d {:02}h", secs / 86400, secs % 86400 / 3600),
    }
}

/// A server that has not answered for this long is shown as offline (red line).
const OFFLINE_AFTER: Duration = Duration::from_secs(10);
const CHAT_MAX_LINES: usize = 1000;
/// Samples kept for the ping graph (about two minutes at the default interval).
const PING_HISTORY: usize = 300;
const ROW_HEIGHT: f32 = 17.0;
const HEADER_HEIGHT: f32 = 20.0;

// --------------------------------------------------------------------------
// Server state
// --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum QueryState {
    Unknown,
    Online,
    Offline(String),
}

struct Server {
    id: ServerId,
    address: ServerAddress,
    /// Game chosen in the IP/Port list when the server was added (decides how it is
    /// queried); `None` = detected automatically (A2S, or GameSpy 2 with a query port).
    game: Option<&'static games::Game>,
    /// Protocol found by auto detection (no game chosen): A2S, GameSpy 2 or GameSpy 1.
    detected: Option<Protocol>,
    comment: String,
    /// Extra start parameters for Connect (Server Properties).
    params: String,
    info: Option<ServerInfo>,
    ping: Option<u32>,
    /// Ping per info query, `None` for a timeout (drawn as a red bar).
    ping_history: VecDeque<Option<u32>>,
    /// Kills, deaths, team, damage … per player name, from the server log.
    log_players: HashMap<String, LogPlayer>,
    state: QueryState,
    players: Vec<Player>,
    /// Voice servers: channels for the tree in place of the player list.
    channels: Vec<openhlsw::query::Channel>,
    rules: Vec<Rule>,
    /// `rules` came from the config ([`LIST_RULES`] only): the server had sent rules, even
    /// when none of those is among them (the columns then show "None").
    rules_saved: bool,
    /// In-flight queries: info, players, rules.
    busy: [bool; 3],
    /// When info, players and rules were last asked for (to take turns when the server only
    /// allows few queries per second).
    sent: [Option<Instant>; 3],
    rcon_password: String,
    /// The password the RCON connection logs in with: the typed one once Test (or a command)
    /// used it. Typing alone never logs in (servers ban addresses after failed logins).
    rcon_login: String,
    save_password: bool,
    /// Rcon Config → Hide: the password field shows dots.
    hide_password: bool,
    /// Rcon Config → Auto Update Status: players and `status` while the server is selected.
    auto_update_status: bool,
    /// Seconds between two automatic `status` commands ([`STATUS_INTERVAL_RANGE`]).
    status_interval: u32,
    rcon_status: RconStatus,
    rcon: RconHandle,
    console: VecDeque<ConsoleLine>,
    console_cache: usize,
    resolved: Option<SocketAddr>,
    /// IP of the last answer, also from the config: only for the flag and location shown
    /// before (or without) an answer, never to connect to (see [`Server::display_ip`]).
    last_ip: Option<IpAddr>,
    /// Last answer, or when the server was added / the program started.
    last_ok: Instant,
    last_seen: Option<jiff::ZonedDateTime>,
    /// When we last joined this server via Connect (saved in the config).
    last_connected: Option<String>,
    /// Last A2S challenge the server accepted (reused to save a round trip).
    challenge: Option<[u8; 4]>,
    /// Token bucket for the per-server query limit (srcds sv_max_queries_sec).
    budget: f32,
    /// 0.25 … 1.0: query rate is halved after each timeout and recovers slowly, so a server
    /// (or a firewall in front of it) that drops our queries gets fewer of them.
    rate_factor: f32,
    budget_at: Instant,
    last_rules: Option<Instant>,
    bans: Vec<BanEntry>,
    ban_selected: Option<usize>,
    ban_filter: String,
    maps: Vec<String>,
    map_selected: Option<String>,
    /// Search text of the Change Level tab (see [`map_matches`]).
    map_search: String,
    /// Shown in the Change Level tab ("Loading…", "42 maps", errors).
    maps_status: String,
    maps_loading: bool,
    /// Map to change to once the players have been kicked.
    pending_change: Option<String>,
    /// Players from RCON `status` (Steam ID, IP, ping, loss).
    status_players: Vec<StatusPlayer>,
    /// `players` was filled from `status` because A2S_PLAYER answered none (CS2).
    players_from_status: bool,
    last_status: Option<Instant>,
    /// Last automatic Get Log request (Auto Update Status).
    log_requested: Option<Instant>,
    chat: Vec<ChatLine>,
    /// Where the server currently sends its log, and whether it was the Internet variant.
    log_target: Option<(SocketAddr, bool)>,
    /// The log was asked for over HTTP (Counter-Strike 2, TCP port) instead of UDP.
    log_http: bool,
    /// Get Log succeeded at this time and no log line has arrived since.
    log_waiting: Option<Instant>,
    /// Typed into the address field and not added with "Add" yet: shown in italics and not
    /// saved (see [`App::update_draft`]).
    draft: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LineKind {
    /// Command we sent (dark highlight).
    Command,
    /// Server answer to a command (light highlight, hidden with "F").
    Response,
    /// Server log line (logaddress_add).
    Log,
    /// Message from openHLSW itself.
    Note,
}

struct ConsoleLine {
    /// Local wall-clock time when the line arrived.
    time: jiff::civil::DateTime,
    kind: LineKind,
    automatic: bool,
    text: String,
}

/// Per player statistics from the server log (since the current map started).
#[derive(Clone, Debug, Default, PartialEq)]
struct LogPlayer {
    team: String,
    kills: u32,
    deaths: u32,
    teamkills: u32,
    suicides: u32,
    damage_hp: u32,
    damage_armor: u32,
    /// Health and armor after the last hit taken.
    health: Option<(i32, i32)>,
}

impl Server {
    fn new(id: ServerId, address: ServerAddress, notifier: &Notifier) -> Self {
        Self {
            id,
            address,
            game: None,
            detected: None,
            comment: String::new(),
            params: String::new(),
            info: None,
            ping: None,
            ping_history: VecDeque::new(),
            log_players: HashMap::new(),
            state: QueryState::Unknown,
            players: Vec::new(),
            channels: Vec::new(),
            rules: Vec::new(),
            rules_saved: false,
            busy: [false; 3],
            sent: [None; 3],
            rcon_password: String::new(),
            rcon_login: String::new(),
            save_password: false,
            hide_password: true,
            auto_update_status: true,
            status_interval: STATUS_INTERVAL_DEFAULT,
            rcon_status: RconStatus::Unknown,
            rcon: RconHandle::spawn(notifier, id),
            console: VecDeque::new(),
            console_cache: 1000,
            resolved: None,
            last_ip: None,
            last_ok: Instant::now(),
            last_seen: None,
            last_connected: None,
            challenge: None,
            budget: 2.0,
            rate_factor: 1.0,
            budget_at: Instant::now(),
            last_rules: None,
            bans: Vec::new(),
            ban_selected: None,
            ban_filter: String::new(),
            maps: Vec::new(),
            map_selected: None,
            map_search: String::new(),
            maps_status: String::new(),
            maps_loading: false,
            pending_change: None,
            status_players: Vec::new(),
            players_from_status: false,
            last_status: None,
            log_requested: None,
            chat: Vec::new(),
            log_target: None,
            log_http: false,
            log_waiting: None,
            draft: false,
        }
    }

    /// Typed into the address field and not recognized yet: typing still changes it.
    fn editable_draft(&self) -> bool {
        self.draft && self.info.is_none()
    }

    /// Key of the shared query budget of all servers on the same IP address.
    fn host_key(&self) -> String {
        match self.resolved {
            Some(addr) => addr.ip().to_string(),
            None => self.address.host.to_ascii_lowercase(),
        }
    }

    /// False while the server is shown as offline: it is then asked on its own budget only,
    /// so its timeouts and ICMP errors ("port unreachable" from a stopped server) neither use
    /// up nor slow down the budget of the other servers on the same address.
    fn shares_host_budget(&self) -> bool {
        !matches!(self.state, QueryState::Offline(_))
    }

    /// A query failed: the retry counts too, and after an ICMP error (the address
    /// rejects us, often for sending too much) the server gets fewer queries.
    fn query_failed(&mut self, unreachable: bool) {
        self.budget -= 1.0;
        if unreachable {
            self.rate_factor = (self.rate_factor * 0.5).max(0.25);
        }
    }

    /// Accounts for the packets a query really needed (challenge round trips, retries)
    /// and remembers the accepted challenge.
    fn charge(&mut self, meta: &QueryMeta) {
        self.budget -= meta.packets.saturating_sub(1) as f32;
        if meta.challenge.is_some() {
            self.challenge = meta.challenge;
        }
    }

    /// How the server is queried: the protocol of the chosen game, otherwise GameSpy 2 for
    /// `ip:port:queryport` and Valve A2S for everything else.
    fn protocol(&self) -> Protocol {
        if let Some(g) = self.game {
            return g.protocol;
        }
        if let Some(p) = self.detected {
            return p;
        }
        if self.address.query_port.is_some() {
            Protocol::GameSpy2
        } else {
            Protocol::A2s
        }
    }

    /// Game of the list for the icon and name of servers that do not speak A2S / GameSpy 2.
    fn listed_game(&self) -> Option<&'static games::Game> {
        self.game
            .filter(|g| !matches!(g.protocol, Protocol::A2s | Protocol::GameSpy2))
    }

    /// Source, Half-Life 1 and Quake engine servers have RCON; the other protocols not.
    /// Medal of Honor is left out: its RCON differs (`0x02` byte) and is not verified.
    fn supports_rcon(&self) -> bool {
        match self.protocol() {
            Protocol::A2s => !self.info.as_ref().is_some_and(|i| i.gamespy),
            Protocol::Quake3 | Protocol::Quake => true,
            _ => false,
        }
    }

    /// Quake engine RCON (UDP, `rcon <password> <command>`): no server log over the
    /// network, no Source ban list or map list.
    fn is_quake_rcon(&self) -> bool {
        matches!(self.protocol(), Protocol::Quake3 | Protocol::Quake)
    }

    fn rcon_kind(&self) -> RconKind {
        if self.is_quake_rcon() {
            RconKind::Quake
        } else if self.is_goldsrc() {
            RconKind::GoldSrc
        } else {
            RconKind::Source
        }
    }

    /// IP for the flag and location: the current answer, else the IP of the address, else
    /// the IP of the last answer (offline, not answered yet after a start).
    fn display_ip(&self) -> Option<IpAddr> {
        self.resolved
            .map(|a| a.ip())
            .or_else(|| self.address.host.parse().ok())
            .or(self.last_ip)
    }

    fn is_offline(&self) -> bool {
        matches!(self.state, QueryState::Offline(_))
    }

    /// What the config knows from the last run (info, ping, offline, rules, last seen), shown
    /// until the server answers.
    fn restore_last_known(&mut self, saved: &SavedServer) {
        self.info = saved.info.clone();
        self.last_ip = saved.last_ip;
        self.ping = saved.ping;
        if let Some(reason) = &saved.offline {
            self.state = QueryState::Offline(reason.clone());
        }
        if let Some(rules) = &saved.rules {
            self.rules = rules.clone();
            self.rules_saved = true;
        }
        self.last_seen = saved
            .last_seen
            .as_deref()
            .and_then(|t| t.parse::<jiff::Timestamp>().ok())
            .map(|t| t.to_zoned_datetime(jiff::tz::TimeZone::system()));
    }

    /// The server sent its rules (now or, from the config, in an earlier run).
    fn has_rules(&self) -> bool {
        !self.rules.is_empty() || self.rules_saved
    }

    fn rule(&self, key: &str) -> Option<&str> {
        self.rules
            .iter()
            .find(|r| r.key.eq_ignore_ascii_case(key))
            .map(|r| r.value.as_str())
    }

    fn push_ping(&mut self, ping: Option<u32>) {
        self.ping_history.push_back(ping);
        while self.ping_history.len() > PING_HISTORY {
            self.ping_history.pop_front();
        }
    }

    fn avg_ping(&self) -> Option<f32> {
        let (sum, n) = self
            .ping_history
            .iter()
            .flatten()
            .fold((0u32, 0u32), |(s, n), &p| (s + p, n + 1));
        (n > 0).then_some(sum as f32 / n as f32)
    }

    /// "34, Ø42.2" / "Timeout (4d 08h), Ø61.5" like HLSW: the time in brackets is how long
    /// ago the server last answered.
    fn ping_text(&self) -> String {
        let avg = self
            .avg_ping()
            .map(|a| format!(", Ø{a:.1}"))
            .unwrap_or_default();
        let since = self
            .last_seen
            .as_ref()
            .map(|t| {
                let secs = t
                    .timestamp()
                    .duration_until(jiff::Timestamp::now())
                    .as_secs();
                format!(" ({})", elapsed_short(secs.max(0) as u64))
            })
            .unwrap_or_default();
        match (&self.state, self.ping) {
            // Unknown: the last known ping from the config until the server answers.
            (QueryState::Online | QueryState::Unknown, Some(p)) => format!("{p}{avg}"),
            (QueryState::Offline(reason), _) if reason == "Timeout" => {
                format!("{}{since}{avg}", tr!("Timeout"))
            }
            (QueryState::Offline(reason), _) => format!("{reason}{since}"),
            _ => String::new(),
        }
    }

    /// "HL2 - CS:S" style short game name.
    fn game_short(&self) -> String {
        if let Some(g) = self.listed_game() {
            return g.name.to_string();
        }
        let Some(i) = &self.info else {
            return String::new();
        };
        if i.gamespy {
            // Like HLSW: "BF2 - Special Forces Expansion (gpm_coop)", "BF2 (gpm_cq)".
            let folder = i.folder.to_ascii_lowercase();
            let (gamename, mod_dir) = folder.split_once('/').unwrap_or((folder.as_str(), ""));
            let short = match gamename {
                "battlefield2" => Some("BF2"),
                "stella" => Some("BF2142"),
                _ => None,
            };
            let mut text = match short {
                Some(short) => {
                    let m = openhlsw::gamespy2::bf_mod_name(mod_dir);
                    if m.is_empty() {
                        short.to_string()
                    } else {
                        format!("{short} - {m}")
                    }
                }
                None => i.game.clone(),
            };
            if let Some(t) = self.rule("gametype").filter(|t| !t.is_empty()) {
                text.push_str(&format!(" ({t})"));
            }
            return text;
        }
        if i.goldsrc {
            let short = match i.folder.to_ascii_lowercase().as_str() {
                "cstrike" => "CS",
                "czero" => "CZ",
                "dod" => "DoD",
                "tfc" => "TFC",
                "dmc" => "DMC",
                "valve" => "DM",
                "gearbox" => "OpFor",
                "ricochet" => "Ricochet",
                "ns" => "NS",
                "ts" => "TS",
                _ => i.game.as_str(),
            };
            return format!("HL - {short}");
        }
        let short = match i.real_app_id() {
            240 => "CS:S",
            730 => return "CS2".into(),
            440 => "TF2",
            320 => "DM",
            300 => "DoD:S",
            4000 => "GMod",
            500 => return "L4D".into(),
            550 => return "L4D2".into(),
            _ => i.game.as_str(),
        };
        format!("HL2 - {short}")
    }

    fn players_text(&self) -> String {
        let Some(i) = &self.info else {
            return String::new();
        };
        if i.bots > 0 {
            format!(
                "{} ({}) / {}",
                i.players.saturating_sub(i.bots),
                i.players,
                i.max_players
            )
        } else {
            format!("{} / {}", i.players, i.max_players)
        }
    }

    fn humans(&self) -> u32 {
        self.info
            .as_ref()
            .map_or(0, |i| i.players.saturating_sub(i.bots))
    }

    /// No free slot for a human player (bots do not count).
    fn is_full(&self) -> bool {
        self.info
            .as_ref()
            .is_some_and(|i| i.max_players > 0 && self.humans() >= i.max_players)
    }

    /// Plugins detected from public cvars: (short, long) names like HLSW shows them.
    fn addon_list(&self) -> Vec<(String, String)> {
        const SOURCE: [(&str, &str, &str); 5] = [
            ("metamod_version", "MM:S", "MetaMod:Source"),
            ("sourcemod_version", "SMod", "SourceMod"),
            ("stripper_version", "STRP", "Stripper:Source"),
            ("mani_admin_plugin_version", "Mani", "Mani Admin Plugin"),
            ("eventscripts_ver", "ES", "EventScripts"),
        ];
        // Half-Life 1 (order like HLSW: "AMXX v1.8.2, ATAC v3.0.1, PTB v1.8b3, MM v1.21.1-am").
        const GOLDSRC: [(&str, &str, &str); 7] = [
            ("amxmodx_version", "AMXX", "AMX Mod X"),
            ("amx_version", "AMX", "AMX Mod"),
            ("atac_version", "ATAC", "Advanced Team Attack Control"),
            ("amx_ptb_version", "PTB", "Ptahhotep's Team Balancer"),
            ("adminmod_version", "AM", "Admin Mod"),
            ("dproto_version", "DPROTO", "dproto"),
            ("metamod_version", "MM", "Metamod"),
        ];
        let known: &[(&str, &str, &str)] = if self.is_goldsrc() { &GOLDSRC } else { &SOURCE };
        known
            .iter()
            .filter_map(|(key, short, long)| {
                self.rule(key)
                    .map(|v| (format!("{short} v{v}"), format!("{long} v{v}")))
            })
            .collect()
    }

    fn addons_short(&self) -> String {
        if self.is_gamespy() {
            // Battlefield 2 / 2142: built-in voice chat, like HLSW shows it.
            return match self.rule("bf2_voip").or(self.rule("bf2142_voip")) {
                Some("1") => "VOIP".into(),
                Some(_) => tr!("None").into(),
                None => String::new(),
            };
        }
        if !self.has_rules() {
            return String::new();
        }
        let list = self.addon_list();
        if list.is_empty() {
            return tr!("None").into();
        }
        list.into_iter()
            .map(|(s, _)| s)
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Ranking plugins found in the rules (HLstatsX:CE, gameWE); a server with both lists both.
    fn ranking(&self) -> String {
        let list: Vec<String> = [
            ("hlxce_version", "HLstatsX:CE"),
            ("gamewe_plugin_version", "gameWE"),
        ]
        .into_iter()
        .filter_map(|(k, name)| self.rule(k).map(|v| format!("{name} v{v}")))
        .collect();
        if !list.is_empty() {
            list.join(", ")
        } else if !self.has_rules() || self.is_gamespy() {
            String::new()
        } else {
            tr!("None").into()
        }
    }

    /// "VAC", PunkBuster, plus server side anti-cheat plugins found in the rules (HLGuard,
    /// sXe, ...); `long` spells VAC out for the details ("Valve Anti-Cheat").
    fn anticheat(&self, long: bool) -> String {
        let Some(i) = &self.info else {
            return String::new();
        };
        match openhlsw::anticheat_tools(i.vac, i.gamespy, |k| self.rule(k)) {
            None => String::new(),
            Some(list) if list.is_empty() => tr!("None").into(),
            Some(list) => list
                .into_iter()
                .map(|t| {
                    if long && t == "VAC" {
                        tr!("Valve Anti-Cheat")
                    } else {
                        t
                    }
                })
                .collect::<Vec<_>>()
                .join(", "),
        }
    }

    /// Query limit the server announces in its rules (`sv_max_queries_sec` on srcds,
    /// `max_queries_sec` on HLDS) and the averaging window in seconds.
    fn announced_query_limit(&self) -> Option<(f32, f32)> {
        let num = |keys: [&str; 2]| {
            keys.iter()
                .find_map(|k| self.rule(k))
                .and_then(|v| v.trim().parse::<f32>().ok())
                .filter(|v| *v > 0.0)
        };
        let rate = num(["sv_max_queries_sec", "max_queries_sec"])?;
        let window = num(["sv_max_queries_window", "max_queries_window"]).unwrap_or(30.0);
        Some((rate, window))
    }

    fn limits(&self) -> String {
        let mut parts = Vec::new();
        let mut add = |key: &str, unit: &str| {
            if let Some(v) = self.rule(key).filter(|v| !v.is_empty() && *v != "0") {
                parts.push(format!("{v} {unit}"));
            }
        };
        add("mp_timelimit", tr!("min"));
        add("mp_maxrounds", tr!("rounds"));
        add("mp_winlimit", tr!("wins"));
        add("mp_fraglimit", tr!("frags"));
        if self.is_gamespy() {
            add("timelimit", tr!("min"));
            add("fraglimit", tr!("frags"));
        }
        if parts.is_empty() && self.has_rules() && !self.is_gamespy() {
            return tr!("None").into();
        }
        parts.join(", ")
    }

    fn version_text(&self) -> String {
        self.info
            .as_ref()
            .filter(|i| !i.version.is_empty())
            .map(|i| format!("v{}", i.version))
            .unwrap_or_default()
    }

    /// Adds console lines. The prefix decides the kind: "] " sent command,
    /// "*** " note from openHLSW, "L " server log line, anything else a note.
    fn append_console(&mut self, text: &str) {
        if let Some(cmd) = text.strip_prefix("] ") {
            self.console_add(LineKind::Command, cmd, false);
        } else if let Some(note) = text.strip_prefix("*** ") {
            self.console_add(LineKind::Note, note, false);
        } else if let Some(log) = text.strip_prefix("L ") {
            self.console_add(LineKind::Log, log, false);
        } else {
            self.console_add(LineKind::Note, text, false);
        }
    }

    /// One entry per line; `automatic` = caused by Auto Update Status (hidden with "A").
    /// Sends an RCON command and shows it in the console; the server's answer is shown there
    /// too, so every command a button triggers can be followed. Periodic `status` counts as
    /// automatic (shown by default; console switch "A" hides it).
    fn rcon_send(&mut self, command: impl Into<String>, tag: RconTag) {
        let command = command.into();
        self.console_add(LineKind::Command, &command, tag == RconTag::PlayerStatus);
        self.rcon.exec(command, tag);
    }

    fn console_add(&mut self, kind: LineKind, text: &str, automatic: bool) {
        let time = jiff::ZonedDateTime::now().datetime();
        for line in text.trim_end_matches(['\n', '\r']).split('\n') {
            self.console.push_back(ConsoleLine {
                time,
                kind,
                automatic,
                text: line.trim_end_matches('\r').to_string(),
            });
        }
        self.trim_console(self.console_cache);
    }

    /// Keeps the last `max_lines` console lines ("Cache size" in the Rcon settings).
    fn trim_console(&mut self, max_lines: usize) {
        self.console_cache = max_lines.max(1);
        while self.console.len() > self.console_cache {
            self.console.pop_front();
        }
    }

    fn configure_rcon(&self) {
        // RCON goes to the game port; a query port in the address marks a server without
        // RCON (GameSpy), unless the server speaks Valve A2S (ARK, Squad … query port).
        let mut address = self.address.clone();
        if self.supports_rcon() {
            address.query_port = None;
        }
        self.rcon.send(RconRequest::Configure {
            address,
            password: self.rcon_login.clone(),
            kind: self.rcon_kind(),
        });
    }

    /// Key of the game icon (the chosen game's, else from the server's answer, else the
    /// "unknown" icon while the game is not recognized: no answer yet, offline).
    fn icon_key(&self) -> &'static str {
        if let Some(g) = self.listed_game() {
            return g.icon;
        }
        match &self.info {
            Some(i) if i.gamespy => game_icons::icon_for_gamespy(&i.folder, i.gamespy_version),
            Some(i) => game_icons::icon_for_server(i.real_app_id(), &i.folder),
            None => game_icons::UNKNOWN,
        }
    }

    /// Logs in with the typed password from now on (Test, console commands, …).
    fn use_typed_rcon_password(&mut self) {
        self.rcon_login = self.rcon_password.clone();
        self.configure_rcon();
    }

    fn is_gamespy(&self) -> bool {
        self.info.as_ref().is_some_and(|i| i.gamespy)
    }

    /// Counter-Strike 2: sends its log only over HTTP (`logaddress_add_http`).
    fn is_cs2(&self) -> bool {
        self.info.as_ref().is_some_and(|i| i.real_app_id() == 730)
    }

    /// Half-Life 1 engine server (UDP RCON, `kick #userid`, `logaddress_add ip port`).
    fn is_goldsrc(&self) -> bool {
        self.info.as_ref().is_some_and(|i| i.goldsrc)
    }

    /// Kick command for this engine (HLDS has no `kickid`).
    fn kick_cmd(&self, userid: u32, reason: &str) -> String {
        if self.is_goldsrc() {
            format!("kick #{userid} \"{reason}\"")
        } else {
            format!("kickid {userid} \"{reason}\"")
        }
    }

    /// `amx_map` (AMX Mod X) or `sm_map` (SourceMod) if the server has it (public cvar in
    /// the rules). Both check the map, tell the players and log the change, then run the
    /// engine's changelevel a few seconds later.
    fn admin_map_cmd(&self) -> Option<&'static str> {
        if self.rule("amxmodx_version").is_some() {
            Some("amx_map")
        } else if self.rule("sourcemod_version").is_some() {
            Some("sm_map")
        } else {
            None
        }
    }

    /// The command that changes the level to `map`.
    fn change_level_cmd(&self, with_admin_plugin: bool, map: &str) -> String {
        let cmd = with_admin_plugin
            .then(|| self.admin_map_cmd())
            .flatten()
            .unwrap_or("changelevel");
        format!("{cmd} {map}")
    }

    fn matches(&self, needle: &str) -> bool {
        if needle.is_empty() {
            return true;
        }
        let hit = |s: &str| s.to_lowercase().contains(needle);
        hit(&self.address.to_string())
            || hit(&self.comment)
            || self
                .info
                .as_ref()
                .is_some_and(|i| hit(&i.name) || hit(&i.map) || hit(&i.game))
    }
}

// --------------------------------------------------------------------------
// App
// --------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    RconConfig,
    Console,
    Chat,
    BanList,
    ChangeLevel,
}

/// Bottom tabs like HLSW; `None` = not implemented yet (shown greyed out).
const TABS: [(&str, Option<Tab>); 5] = [
    ("Rcon Config", Some(Tab::RconConfig)),
    ("Console", Some(Tab::Console)),
    ("Chat", Some(Tab::Chat)),
    ("Ban List", Some(Tab::BanList)),
    ("Change Level", Some(Tab::ChangeLevel)),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Col {
    Index,
    Address,
    Name,
    Game,
    Map,
    Players,
    Ping,
    Version,
    Location,
    AddOn,
    AntiCheat,
    Ranking,
    Limits,
    Comment,
    /// Sort-only: game, then name / then address (Settings > Sort Server List).
    GameName,
    GameAddress,
}

const SERVER_COLUMNS: [(Col, &str, f32); 14] = [
    (Col::Index, "#", 58.0),
    (Col::Address, "Addr", 130.0),
    (Col::Name, "Name", 285.0),
    (Col::Game, "Game", 130.0),
    (Col::Map, "Map", 145.0),
    (Col::Players, "Players", 62.0),
    (Col::Ping, "Ping", 150.0),
    (Col::Version, "Version", 78.0),
    (Col::Location, "Location", 128.0),
    (Col::AddOn, "AddOn", 320.0),
    (Col::AntiCheat, "Anti Cheat Tool", 72.0),
    (Col::Ranking, "Ranking", 110.0),
    (Col::Limits, "Limits", 160.0),
    (Col::Comment, "Comment", 120.0),
];

/// Name of a server list sort column in the config: its title, the sort-only ones by name.
fn col_key(col: Col) -> &'static str {
    match col {
        Col::GameName => "Game+Name",
        Col::GameAddress => "Game+Addr",
        _ => SERVER_COLUMNS
            .iter()
            .find(|c| c.0 == col)
            .map_or("#", |c| c.1),
    }
}

fn col_from_key(key: &str) -> Option<Col> {
    [Col::GameName, Col::GameAddress]
        .into_iter()
        .chain(SERVER_COLUMNS.iter().map(|c| c.0))
        .find(|&col| col_key(col) == key)
}

/// Players are sorted by the title of a column.
type PlayerCol = &'static str;

enum Action {
    Select(ServerId),
    /// The address field was typed in: an entry follows after a pause (`update_draft`).
    AddressEdited,
    Add,
    /// "New server" wizard → OK.
    AddFromWizard(Box<NewServerDraft>),
    Refresh(ServerId),
    RefreshAll,
    /// Asks first ("Delete … ?"), then `RemoveConfirmed`.
    Remove(ServerId),
    RemoveConfirmed(ServerId),
    /// Connect with HLSW's checks (password needed, waiting for a free slot).
    Connect(ServerId),
    /// Connect although the server wants a password and none is entered.
    ConnectAnyway(ServerId),
    /// Connect right away (no checks).
    ConnectNow(ServerId),
    /// Stop waiting for a free slot.
    CancelWait,
    /// Select the next server of the Find window (F3).
    FindNext,
    /// Toolbar: show / hide the Rcon section, server list or rules.
    ToggleView(crate::toolbar_icons::ToolIcon),
    /// Toolbar: About openHLSW.
    ShowAbout,
    /// Toolbar: switch "Auto refresh every" on / off.
    ToggleAutoRefresh,
    CopyText(String),
    /// Opens a web page in the default browser.
    OpenUrl(String),
    EditComment(ServerId),
    NewList(String),
    OpenList(String),
    DeleteList,
    RenameList(String),
    /// Server list → Import: choose the file (the wizard opens again with it).
    PickImportFile,
    ImportServers(Box<ImportFile>),
    /// Server list: add the servers of Steam's favorites / history.
    ImportSteamFavorites,
    /// File → Advanced.
    ClearGeoCache,
    ResetAllPings,
    /// Server list: broadcast for servers in the LAN.
    LanSearch,
    ExportServers(ExportDraft),
    MultiInsert(String),
    MoveToList(ServerId, String),
    CopyToList(ServerId, String),
    FocusSearch,
    OpenDialog(Dialog),
    ApplyServerProps(ServerId, ServerPropsDraft),
    TraceRoute(ServerId),
    ResetPing(ServerId),
    /// "Rcon Status Command": run `status` and show it in the console.
    RconStatus(ServerId),
    Minimize {
        no_traffic: bool,
    },
    OpenAppData,
    RconTest(ServerId),
    RconDisconnect(ServerId),
    SendConsole(ServerId),
    ClearConsole(ServerId),
    ClearChat(ServerId),
    /// Open or close the big console and chat window (toolbar).
    ToggleConsoleWindow,
    SwitchTab(Tab),
    FetchBans(ServerId),
    /// Open the Global Player ID Database Editor, optionally on an ID.
    OpenIdDb(Option<String>),
    /// Player menu: add the player to the ID database, then set the type (`Some`) or open
    /// the editor on it (`None`).
    IdDbSetKind {
        id: String,
        name: String,
        kind: Option<IdKind>,
    },
    IdDbImport,
    IdDbExport,
    /// Ban list: mark the banned IDs of the server as banned in the ID database.
    BansToIdDb(ServerId),
    /// Ban list: ban all IDs marked as banned in the ID database on the server.
    BansFromIdDb(ServerId),
    /// Rcon command on the ban list (write / reload), then re-fetch.
    BanCommand(ServerId, &'static str),
    FetchMaps(ServerId),
    Unban(ServerId),
    AddBan {
        id: ServerId,
        ip: bool,
    },
    /// Asks first ("Change level to …?"), then `ChangeLevelConfirmed`.
    ChangeLevel(ServerId, String),
    ChangeLevelConfirmed(ServerId, String),
    Say(ServerId),
    StartLog {
        id: ServerId,
        internet: bool,
    },
    KickPlayer(ServerId, u32),
    /// Kick the player, then connect to the server ourselves (HLSW "Kick & Connect").
    KickAndConnect(ServerId, u32),
    /// minutes 0 = permanent. `target` is the Steam ID (or userid for players without
    /// one) for ID bans, the IP address for IP bans.
    BanPlayer {
        id: ServerId,
        userid: u32,
        target: String,
        ip: bool,
        kick: bool,
        minutes: u32,
    },
    /// Header menu: show/hide a column of the server list (`players == false`) or players.
    ToggleColumn {
        players: bool,
        title: String,
    },
    /// "Change ID → Increase / Decrease": move the server one place down / up in the list.
    MoveServer(ServerId, i32),
    /// "Change ID → Set": move the server to this number (1-based).
    SetServerId(ServerId, usize),
    /// "Set all server IDs to current sequence": number the servers as currently sorted.
    RenumberServers,
    /// Set a cvar via RCON ("Change Value..." in the rules list).
    SetCvar(ServerId, String, String),
    SetTheme(Theme),
    OpenSettings(SettingsTab),
    ApplySettings(Box<Settings>),
    SaveConfig,
    Quit,
}

fn ui_modifiers(resp: &egui::Response) -> egui::Modifiers {
    resp.ctx.input(|i| i.modifiers)
}

/// The list the arrow keys move in: the one clicked last ("servers", "players", "rules").
fn active_list(ctx: &egui::Context) -> &'static str {
    ctx.data(|d| d.get_temp(egui::Id::unique("active_list")))
        .unwrap_or("servers")
}

fn set_active_list(ctx: &egui::Context, list: &'static str) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("active_list"), list));
}

/// Arrow up / down (with Shift) for the list `name`, when no text field has the focus.
fn arrow_keys(ctx: &egui::Context, name: &str) -> Option<(bool, bool)> {
    // A clicked row also takes the focus; only a text field should keep the keys.
    if active_list(ctx) != name || ctx.text_edit_focused() {
        return None;
    }
    ctx.input(|i| {
        let shift = i.modifiers.shift;
        if i.modifiers.command || i.modifiers.alt {
            None
        } else if i.key_pressed(Key::ArrowDown) {
            Some((true, shift))
        } else if i.key_pressed(Key::ArrowUp) {
            Some((false, shift))
        } else {
            None
        }
    })
}

/// Marked rows of a list: a click marks one row, Ctrl+click adds / removes a row,
/// Shift+click marks the range from the last clicked row (like in HLSW / Windows lists).
#[derive(Default)]
struct Selection {
    keys: HashSet<String>,
    anchor: Option<String>,
    /// Row moved with the arrow keys.
    cursor: Option<String>,
}

impl Selection {
    fn contains(&self, key: &str) -> bool {
        self.keys.contains(key)
    }

    /// Left click on `key`; `order` are the keys as shown.
    fn click(&mut self, key: &str, order: &[&str], mods: egui::Modifiers) {
        let range = mods
            .shift
            .then(|| {
                let a = order
                    .iter()
                    .position(|k| Some(*k) == self.anchor.as_deref())?;
                let b = order.iter().position(|k| *k == key)?;
                Some(order[a.min(b)..=a.max(b)].iter().map(|k| k.to_string()))
            })
            .flatten();
        if let Some(range) = range {
            if !mods.command {
                self.keys.clear();
            }
            self.keys.extend(range);
            return;
        }
        if mods.command {
            if !self.keys.remove(key) {
                self.keys.insert(key.to_string());
            }
        } else {
            self.keys.clear();
            self.keys.insert(key.to_string());
        }
        self.anchor = Some(key.to_string());
        self.cursor = Some(key.to_string());
    }

    /// Arrow key: moves the mark one row up / down (with Shift the marked range grows).
    /// Returns the new row index.
    fn step(&mut self, order: &[&str], down: bool, shift: bool) -> Option<usize> {
        if order.is_empty() {
            return None;
        }
        let current = self
            .cursor
            .as_deref()
            .and_then(|c| order.iter().position(|k| *k == c));
        let new = match current {
            Some(i) if down => (i + 1).min(order.len() - 1),
            Some(i) => i.saturating_sub(1),
            None if down => 0,
            None => order.len() - 1,
        };
        let key = order[new].to_string();
        let anchor = self
            .anchor
            .as_deref()
            .and_then(|a| order.iter().position(|k| *k == a));
        match (shift, anchor) {
            (true, Some(a)) => {
                self.keys = order[a.min(new)..=a.max(new)]
                    .iter()
                    .map(|k| k.to_string())
                    .collect();
            }
            _ => {
                self.keys.clear();
                self.keys.insert(key.clone());
                self.anchor = Some(key.clone());
            }
        }
        self.cursor = Some(key);
        Some(new)
    }

    /// Right click: keeps a marked group, otherwise marks just this row.
    fn right_click(&mut self, key: &str) {
        if !self.keys.contains(key) {
            self.keys.clear();
            self.keys.insert(key.to_string());
            self.anchor = Some(key.to_string());
            self.cursor = Some(key.to_string());
        }
    }

    /// Drops marks of rows that are gone.
    fn retain(&mut self, order: &[&str]) {
        self.keys.retain(|k| order.contains(&k.as_str()));
    }
}

/// Game chosen in the "IP/Port" box (HLSW's game list); `None` = detect automatically.
type AddGame = Option<&'static games::Game>;

/// Puts the address of the selected server into the address field when the selection (or its
/// address) differs from what the field was last filled with; `None` empties it. Text the
/// user types stays until then. Returns whether the field was filled again.
fn refill_address(
    last: &mut Option<(ServerId, String)>,
    now: Option<(ServerId, String)>,
    input: &mut String,
) -> bool {
    if *last == now {
        return false;
    }
    *input = now.as_ref().map(|(_, a)| a.clone()).unwrap_or_default();
    *last = now;
    true
}

/// Hint of the address field for the chosen game.
fn add_game_hint(game: AddGame) -> String {
    match game {
        Some(g) if g.default_query_port > 0 => tr!(
            "ip:gameport (query port {port}) or ip:gameport:queryport, Enter to add",
            port = g.default_query_port
        ),
        Some(g) if g.default_port > 0 => tr!(
            "host or host:port (port {port}), Enter to add",
            port = g.default_port
        ),
        _ => tr!("host:port or steam://connect/… and press Enter to add").into(),
    }
}

/// Tooltip of a game in the game list: how it is queried and its usual ports.
fn game_ports_text(g: &games::Game) -> String {
    let mut text = tr!("Server query: {protocol}", protocol = g.protocol.name());
    if g.default_port > 0 {
        text += "\n";
        text += &tr!("Game port: {port}", port = g.default_port);
    }
    if g.default_query_port > 0 {
        text += "\n";
        text += &tr!("Query port: {port}", port = g.default_query_port);
    } else if g.port_diff != 0 {
        text += "\n";
        text += &tr!("Query port: game port + {offset}", offset = g.port_diff);
    }
    text
}

/// Whether the address input names a port (`host:port`, `[v6]:port`, `host:port:query`).
fn has_port(input: &str) -> bool {
    let s = input.trim().trim_end_matches('/');
    let s = s.strip_prefix("steam://connect/").unwrap_or(s);
    if let Some(rest) = s.strip_prefix('[') {
        return rest
            .split_once(']')
            .is_some_and(|(_, t)| t.starts_with(':'));
    }
    matches!(s.matches(':').count(), 1 | 2)
}

/// Game of the list that matches a detected server (shown when it is selected).
fn add_game_of(info: &ServerInfo) -> AddGame {
    // The game of the list with the server's icon; else the base game's (BF2 mod →
    // Battlefield 2, unknown Source mod → Half-Life 2); a bare GameSpy server stays None.
    let (protocol, icons) = if info.gamespy {
        let v = info.gamespy_version;
        let base = info.folder.split('/').next().unwrap_or_default();
        let protocol = if v == 1 {
            Protocol::GameSpy1
        } else {
            Protocol::GameSpy2
        };
        (
            protocol,
            [
                game_icons::icon_for_gamespy(&info.folder, v),
                game_icons::icon_for_gamespy(base, v),
            ],
        )
    } else {
        let icon = game_icons::icon_for_server(info.real_app_id(), &info.folder);
        (
            Protocol::A2s,
            [icon, if info.goldsrc { "HL" } else { "HL2" }],
        )
    };
    // Same icon, older version: Counter-Strike 1.5, Half-Life (WON).
    const OLDER: [&str; 2] = ["CS15", "HLWON"];
    icons.iter().find_map(|icon| {
        let hits: Vec<_> = games::GAMES
            .iter()
            .filter(|g| g.protocol == protocol && g.icon == *icon)
            .collect();
        hits.iter()
            .find(|g| g.name.eq_ignore_ascii_case(&info.game))
            .or_else(|| hits.iter().find(|g| !OLDER.contains(&g.key)))
            .copied()
    })
}

const COPYRIGHT_HOLDER: &str = "the openHLSW contributors";
const HOMEPAGE: &str = "https://github.com/DennisPohlmann/openHLSW";
/// Ports, query ports, RCON and server log of every game (docs/games.md).
const GAMES_DOC: &str = "https://github.com/DennisPohlmann/openHLSW/blob/main/docs/games.md";
const LICENSE_TEXT: &str = include_str!("../LICENSE");
const GAME_ICONS_NOTICE: &str = include_str!("../assets/games/NOTICE.txt");
const FLAGS_NOTICE: &str = include_str!("../assets/FLAGS-LICENSE.txt");
/// Source and license of every game icon (one row per file in assets/games).
const GAME_ICONS_TABLE: &str = include_str!("../assets/games/ICONS.tsv");
/// License texts of the icons taken from open-source games, and the Tux notice.
const GAME_ICON_LICENSES: [(&str, &str); 4] = [
    (
        "Teeworlds (zlib)",
        include_str!("../assets/games/licenses/Teeworlds-zlib.txt"),
    ),
    (
        "Soldat (MIT)",
        include_str!("../assets/games/licenses/Soldat-MIT.txt"),
    ),
    (
        "Mumble (BSD-3-Clause)",
        include_str!("../assets/games/licenses/Mumble-BSD-3-Clause.txt"),
    ),
    (
        "Tux (README by Simon Budig)",
        include_str!("../assets/games/licenses/Tux-README.txt"),
    ),
];
/// Every crate openHLSW is built from (tools/gen-dependency-licenses.py).
const DEPENDENCIES_TABLE: &str = include_str!("../assets/DEPENDENCIES.tsv");

/// Joins the hard-wrapped lines of a notice file into paragraphs that wrap with the window.
fn unwrap_paragraphs(text: &str) -> String {
    text.trim()
        .split("\n\n")
        .map(|p| p.lines().map(str::trim).collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// "? → License": the program's license, the notice for the game icons and the other
/// third-party parts.
/// "About openHLSW", laid out like HLSW's About window: a banner, the program details in a
/// white box, the homepage link and Close.
#[allow(clippy::too_many_arguments)]
fn about_view(
    ui: &mut Ui,
    icon: Option<&egui::TextureHandle>,
    close: &mut bool,
    open_license: &mut bool,
    update: UpdateStatus,
    download: DownloadView,
    click: &mut Option<UpdateClick>,
    actions: &mut Vec<Action>,
) {
    let width = 400.0;
    // Banner: dark red to orange with soft light curves, the icon and the name.
    // As wide as the window (which is a few points wider than `width` from the frames
    // below), so no strip of window background shows right of it.
    let banner_width = ui.available_width().max(width);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(banner_width, 120.0), Sense::hover());
    let painter = ui.painter_at(rect);
    let mut mesh = egui::Mesh::default();
    mesh.add_colored_rect(rect, Color32::WHITE);
    let corners = [
        Color32::from_rgb(140, 24, 14),  // top left
        Color32::from_rgb(232, 96, 40),  // top right
        Color32::from_rgb(245, 150, 70), // bottom right
        Color32::from_rgb(178, 40, 22),  // bottom left
    ];
    for (v, c) in mesh.vertices.iter_mut().zip(corners) {
        v.color = c;
    }
    painter.add(mesh);
    for i in 0..9 {
        let t = i as f32 / 8.0;
        let points: Vec<egui::Pos2> = (0..=24)
            .map(|k| {
                let x = rect.left() + rect.width() * k as f32 / 24.0;
                let phase = k as f32 / 24.0 * std::f32::consts::PI;
                let y = rect.bottom() - 10.0 - t * 70.0 - phase.sin() * (18.0 + t * 22.0);
                egui::pos2(x, y)
            })
            .collect();
        painter.add(egui::Shape::line(
            points,
            Stroke::new(1.0, Color32::from_white_alpha(28 + (t * 40.0) as u8)),
        ));
    }
    let mut x = rect.left() + 20.0;
    if let Some(icon) = icon {
        let r = egui::Rect::from_min_size(
            egui::pos2(x, rect.center().y - 32.0),
            egui::vec2(64.0, 64.0),
        );
        painter.image(
            icon.id(),
            r,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        x = r.right() + 14.0;
    }
    let shadow = Color32::from_black_alpha(90);
    for (text, size, dy) in [("openHLSW", 30.0, -26.0), ("Gameserver Tool", 15.0, 10.0)] {
        let font = egui::FontId::proportional(size);
        let pos = egui::pos2(x, rect.center().y + dy);
        painter.text(
            pos + egui::vec2(1.0, 1.0),
            egui::Align2::LEFT_TOP,
            text,
            font.clone(),
            shadow,
        );
        painter.text(pos, egui::Align2::LEFT_TOP, text, font, Color32::WHITE);
    }

    // Details in a white box.
    Frame::new()
        .fill(ui.visuals().extreme_bg_color)
        .stroke(Stroke::new(1.0, Color32::from_gray(170)))
        .inner_margin(Margin::symmetric(10, 8))
        .outer_margin(Margin::symmetric(8, 8))
        .show(ui, |ui| {
            ui.set_width(width - 36.0);
            // Tall enough for all of it at the default text size; scrolls only when larger.
            ScrollArea::vertical()
                .min_scrolled_height(170.0)
                .max_height(360.0)
                .show(ui, |ui| {
                egui::Grid::new("about_grid")
                    .num_columns(2)
                    .spacing([16.0, 2.0])
                    .show(ui, |ui| {
                        ui.label("openHLSW");
                        ui.label(format!("v{}", env!("CARGO_PKG_VERSION")));
                        ui.end_row();
                        ui.label(tr!("Copyright"));
                        ui.label(format!("(c) 2026 {COPYRIGHT_HOLDER}"));
                        ui.end_row();
                        ui.label(tr!("System"));
                        ui.label(format!("{} {}", std::env::consts::OS, std::env::consts::ARCH));
                        ui.end_row();
                        ui.label(tr!("License"));
                        if ui.link("GNU GPL v3.0 or later").clicked() {
                            *open_license = true;
                        }
                        ui.end_row();
                    });
                ui.add_space(8.0);
                update_status_view(ui, update, download, click);
                ui.add_space(8.0);
                ui.label(tr!("Free game server browser and RCON admin tool."));
                ui.label(tr!(
                    "A remake of HLSW. Not affiliated with the original HLSW authors."
                ));
                ui.add_space(6.0);
                ui.label(tr!(
                    "openHLSW only talks to the servers in your lists. Server and player locations are looked up at ip-api.com (can be switched off under Settings → Misc). No account, no master server, no tracking."
                ));
                if let Some(path) = config::path() {
                    ui.add_space(6.0);
                    ui.weak(tr!("Settings: {path}", path = path.display()));
                }
            });
        });

    // Homepage and Close.
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        ui.label(tr!("Visit openHLSW homepage:"));
        if ui.link("GitHub").clicked() {
            actions.push(Action::OpenUrl(HOMEPAGE.into()));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(10.0);
            if ui
                .add(Button::new(tr!("Close")).min_size(egui::vec2(75.0, 22.0)))
                .clicked()
            {
                *close = true;
            }
        });
    });
    ui.add_space(8.0);
}

/// What the About window says about updates ("? → Check for updates..." opens it).
#[derive(Clone, Copy)]
enum UpdateStatus<'a> {
    /// Updates come with apt / dnf ([`crate::update::package_managed`]).
    PackageManager,
    NotChecked,
    Checking,
    Done(&'a crate::update::Outcome),
}

/// "Download now" of a newer release: running, or its result.
enum UpdateDownload {
    Running(String),
    Done(std::path::PathBuf),
    Failed(String),
}

/// What the update box shows for "Download now": the package of the release that fits this
/// installation (none: only the download page is offered) and the download's state.
#[derive(Clone, Copy)]
struct DownloadView<'a> {
    package: Option<&'a str>,
    state: Option<&'a UpdateDownload>,
}

/// A click in the update box of the About window.
#[derive(Clone, Copy, PartialEq)]
enum UpdateClick {
    Check,
    DownloadPage,
    DownloadNow,
    OpenFile,
    ShowFolder,
}

/// The update box of the About window: a link to check, the running check, or its answer
/// with "Download now" (the package that fits this installation, checked with its SHA-256)
/// and the download page for a newer version. Tinted green, orange or red with a painted
/// mark, so it needs no symbol font.
fn update_status_view(
    ui: &mut Ui,
    update: UpdateStatus,
    download: DownloadView,
    click: &mut Option<UpdateClick>,
) {
    let mut clicked = |c: UpdateClick, yes: bool| {
        if yes {
            *click = Some(c);
        }
    };
    use crate::update::Outcome;
    let current = crate::update::CURRENT;
    let accent = match update {
        UpdateStatus::Done(Outcome::UpToDate) => Color32::from_rgb(60, 170, 90),
        UpdateStatus::Done(Outcome::Offer(_)) => Color32::from_rgb(232, 110, 40),
        UpdateStatus::Done(Outcome::Failed) => Color32::from_rgb(210, 70, 60),
        _ => ui.visuals().weak_text_color(),
    };
    Frame::new()
        .fill(accent.gamma_multiply(0.12))
        .stroke(Stroke::new(1.0, accent.gamma_multiply(0.6)))
        .corner_radius(4)
        .inner_margin(Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let (rect, _) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), Sense::hover());
                let p = ui.painter();
                let c = rect.center();
                let mark = Stroke::new(2.0, Color32::WHITE);
                match update {
                    UpdateStatus::Checking => {
                        ui.put(rect, egui::Spinner::new().size(16.0));
                    }
                    UpdateStatus::NotChecked | UpdateStatus::PackageManager => {
                        p.circle_stroke(c, 7.0, Stroke::new(1.5, accent));
                        p.line_segment([c + egui::vec2(0.0, -4.0), c + egui::vec2(0.0, 3.0)], Stroke::new(1.5, accent));
                        p.line_segment([c + egui::vec2(-3.0, 0.0), c + egui::vec2(0.0, 3.0)], Stroke::new(1.5, accent));
                        p.line_segment([c + egui::vec2(3.0, 0.0), c + egui::vec2(0.0, 3.0)], Stroke::new(1.5, accent));
                    }
                    UpdateStatus::Done(Outcome::UpToDate) => {
                        p.circle_filled(c, 8.0, accent);
                        p.line_segment([c + egui::vec2(-4.0, 0.0), c + egui::vec2(-1.0, 3.0)], mark);
                        p.line_segment([c + egui::vec2(-1.0, 3.0), c + egui::vec2(4.0, -3.0)], mark);
                    }
                    UpdateStatus::Done(Outcome::Offer(_)) => {
                        p.circle_filled(c, 8.0, accent);
                        p.line_segment([c + egui::vec2(0.0, -4.0), c + egui::vec2(0.0, 4.0)], mark);
                        p.line_segment([c + egui::vec2(-4.0, 0.0), c + egui::vec2(0.0, 4.0)], mark);
                        p.line_segment([c + egui::vec2(4.0, 0.0), c + egui::vec2(0.0, 4.0)], mark);
                    }
                    UpdateStatus::Done(Outcome::Failed) => {
                        p.circle_filled(c, 8.0, accent);
                        p.line_segment([c + egui::vec2(0.0, -4.5), c + egui::vec2(0.0, 1.0)], mark);
                        p.circle_filled(c + egui::vec2(0.0, 4.0), 1.2, Color32::WHITE);
                    }
                }
                ui.vertical(|ui| match update {
                    UpdateStatus::PackageManager => {
                        ui.add(
                            Label::new(tr!("Updates come with the package manager (apt / dnf)."))
                                .wrap(),
                        );
                    }
                    UpdateStatus::NotChecked => {
                        clicked(UpdateClick::Check, ui.link(tr!("Check for updates")).clicked());
                    }
                    UpdateStatus::Checking => {
                        ui.label(tr!("Checking for updates..."));
                    }
                    UpdateStatus::Done(Outcome::UpToDate) => {
                        ui.add(
                            Label::new(tr!(
                                "You are using the latest version (v{current}).",
                                current = current
                            ))
                            .wrap(),
                        );
                    }
                    UpdateStatus::Done(Outcome::Failed) => {
                        ui.add(
                            Label::new(tr!("Could not check for updates. Please try again later."))
                                .wrap(),
                        );
                        clicked(UpdateClick::Check, ui.link(tr!("Check for updates")).clicked());
                    }
                    UpdateStatus::Done(Outcome::Offer(new)) => {
                        ui.add(
                            Label::new(
                                RichText::new(tr!(
                                    "A new version of openHLSW is available (v{new}). You are using v{current}.",
                                    new = new,
                                    current = current
                                ))
                                .strong(),
                            )
                            .wrap(),
                        );
                        ui.add_space(4.0);
                        let running = matches!(download.state, Some(UpdateDownload::Running(_)));
                        ui.horizontal(|ui| {
                            if download.package.is_some() {
                                let b = ui.add_enabled(
                                    !running,
                                    Button::new(tr!("Download now"))
                                        .min_size(egui::vec2(90.0, 22.0)),
                                );
                                clicked(UpdateClick::DownloadNow, b.clicked());
                            }
                            clicked(
                                UpdateClick::DownloadPage,
                                ui.link(tr!("Open the download page")).clicked(),
                            );
                        });
                        match download.state {
                            None => {
                                if let Some(name) = download.package {
                                    ui.add(Label::new(RichText::new(name).weak().small()).wrap());
                                }
                            }
                            Some(UpdateDownload::Running(name)) => {
                                ui.horizontal(|ui| {
                                    ui.add(egui::Spinner::new().size(12.0));
                                    ui.add(
                                        Label::new(tr!("Downloading {file}...", file = name))
                                            .wrap(),
                                    );
                                });
                            }
                            Some(UpdateDownload::Done(path)) => {
                                ui.add(
                                    Label::new(tr!(
                                        "Downloaded and checked (SHA-256): {file}",
                                        file = path.display()
                                    ))
                                    .wrap(),
                                );
                                ui.horizontal(|ui| {
                                    clicked(
                                        UpdateClick::OpenFile,
                                        ui.button(tr!("Open")).clicked(),
                                    );
                                    clicked(
                                        UpdateClick::ShowFolder,
                                        ui.button(tr!("Show in folder")).clicked(),
                                    );
                                });
                            }
                            Some(UpdateDownload::Failed(e)) => {
                                ui.add(
                                    Label::new(
                                        RichText::new(tr!("Download failed: {e}", e = e))
                                            .color(Color32::from_rgb(210, 70, 60)),
                                    )
                                    .wrap(),
                                );
                            }
                        }
                    }
                });
            });
        });
}

/// A table file (tab-separated, the first line "# " + column titles) as a grid.
fn tsv_grid(ui: &mut Ui, id: &str, table: &str) {
    // Columns share the window's width; long cells wrap instead of running off the side.
    let columns = table.lines().next().map_or(1, |l| l.split('\t').count()) as f32;
    let width = (ui.available_width() - 8.0 * columns) / columns;
    egui::Grid::new(id)
        .striped(true)
        .max_col_width(width.max(60.0))
        .show(ui, |ui| {
            for (i, line) in table.lines().enumerate() {
                for cell in line.trim_start_matches("# ").split('\t') {
                    if i == 0 {
                        ui.strong(crate::i18n::t(cell));
                    } else {
                        ui.label(cell);
                    }
                }
                ui.end_row();
            }
        });
}

fn license_view(ui: &mut Ui) {
    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        ui.heading(tr!("openHLSW"));
        ui.label(format!(
            "Copyright (C) 2026 {COPYRIGHT_HOLDER}\n\n\
             This program is free software: you can redistribute it and/or modify it under the \
             terms of the GNU General Public License as published by the Free Software \
             Foundation, either version 3 of the License, or (at your option) any later version.\n\n\
             This program is distributed in the hope that it will be useful, but WITHOUT ANY \
             WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A \
             PARTICULAR PURPOSE. See the GNU General Public License for more details."
        ));
        ui.add_space(8.0);
        ui.heading(tr!("Game icons"));
        ui.label(unwrap_paragraphs(GAME_ICONS_NOTICE));
        egui::CollapsingHeader::new(tr!("Source and license of every game icon"))
            .default_open(false)
            .show(ui, |ui| tsv_grid(ui, "game_icon_licenses", GAME_ICONS_TABLE));
        for (name, text) in GAME_ICON_LICENSES {
            egui::CollapsingHeader::new(name)
                .default_open(false)
                .show(ui, |ui| {
                    ui.label(RichText::new(text).monospace().size(11.0));
                });
        }
        ui.add_space(8.0);
        ui.heading(tr!("Country flags"));
        ui.label(unwrap_paragraphs(FLAGS_NOTICE));
        ui.add_space(8.0);
        ui.heading(tr!("Other components"));
        ui.label(
            tr!("openHLSW is built with Rust libraries (egui/eframe, serde and others), each \
             listed below with its license; two of egui's crates are included in a modified \
             form (sharper text). openHLSW brings no fonts of its own: all text uses the fonts \
             of your system. Server locations come from ip-api.com."),
        );
        egui::CollapsingHeader::new(tr!("Libraries and their licenses"))
            .default_open(false)
            .show(ui, |ui| tsv_grid(ui, "dependency_licenses", DEPENDENCIES_TABLE));
        if cfg!(all(unix, not(target_os = "macos"))) {
            ui.label(tr!(
                "On Linux and FreeBSD, the title bar under Wayland draws its text with FreeType \
                 (FreeType License or GPL-2.0-or-later, used here under the GPL) and the \
                 system's Fontconfig."
            ));
        }
        ui.add_space(8.0);
        egui::CollapsingHeader::new(tr!("GNU General Public License v3.0 (full text)"))
            .default_open(false)
            .show(ui, |ui| {
                ui.label(RichText::new(LICENSE_TEXT).monospace().size(11.0));
            });
    });
}

/// Small modal windows opened from the menus.
#[derive(Clone)]
enum Dialog {
    NewList(String),
    ListProperties(String),
    MultiInsert(String),
    ServerProperties(ServerId, ServerPropsDraft),
    /// "New server" wizard: the game first, then every setting of the server.
    NewServer(Box<NewServerDraft>),
    ConfirmDeleteList,
    ConnectLog,
    /// "Change ID → Set": server and the new number being typed.
    SetId(ServerId, String),
    /// Server, cvar, new value.
    ChangeRule(ServerId, String, String),
    /// Yes/No question before an action.
    Confirm(Confirm),
    /// A message with OK (title, text), like HLSW's message boxes.
    Message(String, String),
    /// Server list → Export: what to write.
    ExportServers(ExportDraft),
    /// Server list → Import: the format guide, then what to take from the chosen file.
    ImportServers(Box<ImportDraft>),
}

#[derive(Clone)]
struct ExportDraft {
    /// Name of the server list to export; `None` = all lists.
    list: Option<String>,
    csv: bool,
    fields: Vec<(Field, bool)>,
}

impl Default for ExportDraft {
    fn default() -> Self {
        Self {
            list: None,
            csv: false,
            fields: Field::ALL
                .into_iter()
                .map(|f| (f, f.exported_by_default()))
                .collect(),
        }
    }
}

#[derive(Clone, Default)]
struct ImportDraft {
    /// Why the last chosen file could not be read.
    error: Option<String>,
    /// The chosen and read file.
    file: Option<ImportFile>,
}

#[derive(Clone)]
struct ImportFile {
    path: String,
    data: server_io::Imported,
    /// The fields the file has, ticked = imported.
    fields: Vec<(Field, bool)>,
    /// Put servers into the server lists the file names instead of the current one.
    as_lists: bool,
    /// Servers already in the list get the imported values.
    overwrite: bool,
}

fn chosen(fields: &[(Field, bool)]) -> Vec<Field> {
    fields
        .iter()
        .filter(|(_, on)| *on)
        .map(|(f, _)| *f)
        .collect()
}

/// Questions HLSW asks before doing something.
#[derive(Clone)]
enum Confirm {
    DeleteServer(ServerId),
    ChangeLevel(ServerId, String),
    /// The server is password protected and no password is entered.
    ConnectNoPassword(ServerId),
}

#[derive(Clone)]
struct ServerPropsDraft {
    address: String,
    comment: String,
    params: String,
    rcon_password: String,
    save_password: bool,
    /// The server's protocol has RCON (Valve A2S servers).
    rcon: bool,
}

/// The fields of the "New server" wizard.
#[derive(Clone)]
struct NewServerDraft {
    game: AddGame,
    host: String,
    port: String,
    query_port: String,
    rcon_password: String,
    save_password: bool,
    hide_password: bool,
    auto_update_status: bool,
    status_interval: u32,
    comment: String,
    params: String,
    /// Search text of the game list, and whether the list was open in the last frame.
    search: String,
    list_open: bool,
}

impl Default for NewServerDraft {
    fn default() -> Self {
        Self {
            game: None,
            host: String::new(),
            port: String::new(),
            query_port: String::new(),
            rcon_password: String::new(),
            save_password: true,
            hide_password: true,
            auto_update_status: true,
            status_interval: STATUS_INTERVAL_DEFAULT,
            comment: String::new(),
            params: String::new(),
            search: String::new(),
            list_open: false,
        }
    }
}

/// RCON of a game in openHLSW (docs/games.md, "RCON in openHLSW").
#[derive(Clone, Copy, PartialEq)]
enum RconSupport {
    Yes,
    /// Answers Valve A2S on the game port: Source RCON is tried there.
    Maybe,
    No,
    /// Valve A2S on a query port of its own.
    OwnQueryPort,
    /// Quake engine RCON over UDP on the game port (Quake 2/3, Enemy Territory, Call of Duty …).
    Quake,
}

/// Valve's own games (Games.cfg keys): RCON on the game port for sure.
const VALVE_GAMES: &[&str] = &[
    "CS15", "CS16", "CS2", "CSCZ", "CSGO", "CSS", "DoD", "DoDS", "GMod", "HL", "HLWON", "HL2",
    "HL2DM", "L4D", "L4D2", "TF2",
];

fn rcon_support(game: AddGame) -> RconSupport {
    match game {
        None => RconSupport::Yes,
        Some(g) if matches!(g.protocol, Protocol::Quake3 | Protocol::Quake) => RconSupport::Quake,
        Some(g) if g.protocol != Protocol::A2s => RconSupport::No,
        Some(g) if g.query_port(1).is_some() => RconSupport::OwnQueryPort,
        Some(g) if VALVE_GAMES.contains(&g.key) => RconSupport::Yes,
        Some(_) => RconSupport::Maybe,
    }
}

impl NewServerDraft {
    /// RCON fields are shown: Valve A2S on the game port (a typed query port means GameSpy).
    fn rcon(&self) -> bool {
        matches!(
            rcon_support(self.game),
            RconSupport::Yes | RconSupport::Maybe | RconSupport::Quake
        ) && self.query_port.trim().is_empty()
    }

    /// The game has no usual query port and the user must enter it (GameSpy 2/3).
    fn needs_query_port(&self) -> bool {
        self.game
            .is_some_and(|g| g.protocol == Protocol::GameSpy2 && g.query_port(1).is_none())
    }

    /// Removes blanks, keeps only digits in the ports and moves a port typed with the host
    /// (`ip:port`, `ip:port:queryport`, `[v6]:port`, steam://connect/…) into the port fields.
    /// `typing`: the host field has focus and got one character, so "1.2.3.4:2" waits for
    /// the rest of the port; a paste or leaving the field moves it.
    fn tidy(&mut self, typing: bool) {
        self.host.retain(|c| !c.is_whitespace());
        self.port.retain(|c| c.is_ascii_digit());
        self.query_port.retain(|c| c.is_ascii_digit());
        if typing {
            return;
        }
        // A bare IPv6 address parses to itself and stays as it is.
        if let Some(a) = ServerAddress::parse(&self.host).filter(|a| a.host != self.host) {
            if has_port(&self.host) {
                self.port = a.port.to_string();
                self.query_port = a.query_port.map_or(String::new(), |q| q.to_string());
            }
            self.host = a.host;
        }
    }

    fn error(&self) -> Option<String> {
        let input = self.address_input();
        let bad_port = |p: &str| !p.is_empty() && p.parse::<u16>().map_or(true, |p| p == 0);
        if self.host.trim().is_empty() {
            Some(tr!("Enter the host name or IP address of the server").into())
        } else if bad_port(self.port.trim()) {
            Some(tr!("The game port must be a number from 1 to 65535").into())
        } else if bad_port(self.query_port.trim()) {
            Some(tr!("The query port must be a number from 1 to 65535").into())
        } else if self.needs_query_port() && self.query_port.trim().is_empty() {
            Some(tr!("Enter the query port of the server").into())
        } else if ServerAddress::parse(&input).is_none() {
            Some(tr!("Invalid address: {input}", input = input))
        } else {
            None
        }
    }

    /// The address as typed in the "IP/Port" field: `host`, `host:port` or
    /// `host:port:queryport`; empty ports take the game's usual ones (see `Action::Add`).
    fn address_input(&self) -> String {
        let host = self.host.trim();
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        let (port, query) = (self.port.trim(), self.query_port.trim());
        if query.is_empty() {
            return if port.is_empty() {
                host
            } else {
                format!("{host}:{port}")
            };
        }
        let port = if port.is_empty() {
            self.game
                .map(|g| g.default_port)
                .filter(|&p| p > 0)
                .unwrap_or(openhlsw::address::DEFAULT_PORT)
                .to_string()
        } else {
            port.to_string()
        };
        format!("{host}:{port}:{query}")
    }
}

struct Traffic {
    last: (u64, u64),
    at: Instant,
    rate: (u64, u64),
}

pub struct OpenHlswApp {
    servers: Vec<Server>,
    next_id: ServerId,
    selected: Option<ServerId>,

    notifier: Notifier,
    events: Receiver<Event>,

    settings: Settings,
    settings_dialog: Option<SettingsDialog>,
    list_name: String,
    other_lists: Vec<SavedList>,
    connect_log: Vec<String>,
    dialog: Option<Dialog>,
    /// The Trace Route window, while open.
    trace: Option<crate::trace::TraceRoute>,
    /// Console and chat in a big window of their own (button next to the console input).
    console_window: bool,
    /// Its current size; goes into the settings when it is closed.
    console_window_size: Option<egui::Vec2>,
    /// When the main window last changed its normal size or maximized state; it is saved
    /// once that has not changed for a second.
    window_changed_at: Option<Instant>,
    /// The main window is maximized: the panels have a layout of their own for that.
    layout_maximized: bool,
    /// The window still has to be maximized after the start, if the settings say so.
    maximize_at_start: bool,
    /// When eframe should save the egui memory (panel sizes, column widths) next,
    /// after a panel border or column was dragged.
    layout_save_at: Option<Instant>,
    /// Column widths of the lists drawn in this run (see [`header_cell`]), copied each frame.
    column_widths: config::ColumnWidths,
    /// The app itself, for the big console window (see [`AppHandle`]).
    this: std::sync::Weak<std::sync::Mutex<OpenHlswApp>>,
    search_id: Option<egui::Id>,
    flags: Option<Flags>,
    game_icons: Option<GameIcons>,
    geo: HashMap<IpAddr, GeoInfo>,
    geo_pending: HashSet<IpAddr>,
    /// Query budgets per server IP address (see [`HOST_QUERY_RATE`]).
    hosts: HashMap<String, HostBudget>,
    /// Batch requests to ip-api.com in the last minute (see [`geo_request_allowed`]).
    geo_requests: VecDeque<Instant>,
    /// Row order shown last frame (kept while hovering if keep_order_on_hover).
    list_order: Vec<ServerId>,
    /// Queries paused because we minimized for a game (OnConnect::MinimizeNoTraffic).
    paused_for_game: bool,
    /// Inputs and scroll state of console and chat: the main window's, swapped with an
    /// area's while the big console window draws that area (see `console_pane`).
    console_io: ConsoleIo,
    /// Tabs of the big console window and the one shown.
    console_tabs: Vec<ConsoleTab>,
    console_tab: usize,
    /// Area of the shown tab that gets the find shortcuts (last clicked).
    console_pane: usize,
    /// The window was open last frame (opening it shows the selected server there).
    console_window_open: bool,
    address_input: String,
    /// Selected server and its address the address field was last filled with: a change
    /// fills the field again, a list refresh does not overwrite what the user types.
    address_shown: Option<(ServerId, String)>,
    add_game: AddGame,
    /// Search text of the game list in the top bar, and whether it was open last frame.
    add_game_search: String,
    add_game_list_open: bool,
    /// The selected server's game as last detected, to follow it until picked by hand.
    add_game_detected: AddGame,
    /// When the address field was last typed in (or the game picked for the entry being
    /// typed): the entry is made after a short pause (see [`App::update_draft`]).
    address_edit: Option<Instant>,
    /// The entry made from the address field; it can be changed until the server answers.
    draft_id: Option<ServerId>,
    search: String,
    join_password: String,
    hide_join_password: bool,
    status_message: String,
    /// The old global Hide / Auto Update Status: only fill in servers loaded from a config
    /// written before they were kept per server (see [`Server::hide_password`]). New servers
    /// always start with both on.
    legacy_auto_update_status: bool,
    legacy_hide_password: bool,
    last_list_refresh: Option<Instant>,
    traffic: Traffic,
    log_listener: Option<Result<LogListener, String>>,
    /// Secret in the URL Counter-Strike 2 servers send their log to (see `httplog`).
    log_token: String,
    /// Secret key for the number in each server's log URL: a CS2 server that knows its own
    /// URL cannot guess another server's (the ids only count up).
    log_keys: std::collections::hash_map::RandomState,
    /// Keeps the log port forwarded in the router (UPnP) while the listener runs.
    port_mapper: PortMapper,
    /// Last answer of the router to the forwarding (None: not asked / switched off).
    port_mapping: Option<Result<PortMapping, String>>,
    ban_input: String,
    ban_minutes: u32,

    sort: (Col, bool),
    player_sort: (PlayerCol, bool),
    /// Sort of the users in the voice channel tree ("": the server's order).
    voice_sort: (PlayerCol, bool),
    player_filter: String,
    /// Marked players (by name) and rules (by key): click, Ctrl+click, Shift+click.
    player_sel: Selection,
    rule_sel: Selection,
    /// Rules list: column (0 = server order, 1 = key, 2 = value) and ascending.
    rule_sort: (usize, bool),
    rules_filter: String,
    tab: Tab,
    history: Vec<String>,
    show_about: bool,
    /// Program icon for the About window (loaded when it is first opened).
    about_icon: Option<egui::TextureHandle>,
    toolbar_icons: Option<crate::toolbar_icons::ToolbarIcons>,
    /// Scroll the server list to the selected server in the next frame (after Add).
    scroll_to_selected: bool,
    show_license: bool,
    /// Result window of the update check, with the state of "Don't remind me about this
    /// version" for an offer.
    update_offer: Option<(crate::update::Outcome, bool)>,
    /// An update check is running; `true` when it was asked for from the menu.
    update_checking: Option<bool>,
    /// Answer of the check from the menu, shown in the About window.
    about_update: Option<crate::update::Outcome>,
    /// Tag and package names of the latest release from the last update check.
    latest_release: Option<crate::update::Latest>,
    /// "Download now" in the About window.
    update_download: Option<UpdateDownload>,
    editing_comment: Option<(ServerId, String)>,
    /// "Connecting..." window: server we wait on for a free slot, since when.
    waiting: Option<(ServerId, Instant)>,
    /// Filter properties window open.
    show_filter: bool,
    /// Find player / rule window.
    find: Option<Find>,
    /// Global Player ID Database.
    iddb: IdDb,
    iddb_dirty: bool,
    iddb_saved: Instant,
    /// Global Player ID Database Editor window.
    iddb_editor: Option<IdDbEditor>,
    /// Running LAN search.
    lan_search: Option<Receiver<std::io::Result<Vec<SocketAddr>>>>,
    /// The MCP server for AI clients while it is switched on (Settings → MCP), or why
    /// it could not start.
    mcp: Option<Result<openhlsw::mcp::McpServer, String>>,
    /// Sorting and tab as last written to the config (saved again at exit when changed).
    saved_list_state: config::ListState,
    /// Tab open when the program was closed: opened in the first frame, like a click on it.
    restore_tab: Option<Tab>,
}

/// What console and chat keep per place they are shown in: the Console/Chat tabs of the
/// main window and each area of the big console window.
struct ConsoleIo {
    console_input: String,
    /// Position in the command history while Up/Down walk through it.
    history_pos: Option<usize>,
    console_input_id: Option<egui::Id>,
    console_autoscroll: bool,
    /// What the console showed at its end when it last scrolled there (see console_tab).
    console_end_key: Option<u64>,
    /// Find bar of the Rcon console.
    console_find: Option<ConsoleFind>,
    chat_input: String,
    /// "S" of the chat, and what it showed at its end when it last scrolled there.
    chat_autoscroll: bool,
    chat_end_key: Option<u64>,
}

impl Default for ConsoleIo {
    fn default() -> Self {
        Self {
            console_input: String::new(),
            history_pos: None,
            console_input_id: None,
            console_autoscroll: true,
            console_end_key: None,
            console_find: None,
            chat_input: String::new(),
            chat_autoscroll: true,
            chat_end_key: None,
        }
    }
}

/// A tab of the big console window: its arrangement and the server of each area (the
/// areas the arrangement does not show keep theirs for when it shows them again).
#[derive(Default)]
struct ConsoleTab {
    layout: ConsoleLayout,
    panes: [ConsolePane; 4],
}

#[derive(Default)]
struct ConsolePane {
    server: Option<ServerId>,
    io: ConsoleIo,
    /// The saved RCON password was tried once for this area (not again after Disconnect).
    login_tried: bool,
}

/// Find bar of the Rcon console.
#[derive(Default)]
struct ConsoleFind {
    text: String,
    /// Current hit (index into all hits of the shown lines).
    pos: usize,
    focus: bool,
    /// Scroll to the current hit on the next frame.
    scroll: bool,
}

/// Byte ranges of `needle` in `hay`, ignoring ASCII case.
fn find_ascii_ci(hay: &str, needle: &str) -> Vec<std::ops::Range<usize>> {
    if needle.is_empty() {
        return Vec::new();
    }
    let h = hay.to_ascii_lowercase();
    let n = needle.to_ascii_lowercase();
    h.match_indices(&n).map(|(i, m)| i..i + m.len()).collect()
}

/// State of the Global Player ID Database Editor.
#[derive(Default)]
struct IdDbEditor {
    selected: Option<String>,
    filter: String,
    hide_auto: bool,
    id: String,
    kind: IdKind,
    names: String,
    comment: String,
    banned: bool,
    message: String,
}

impl IdDbEditor {
    fn select(&mut self, db: &IdDb, id: &str) {
        let key = iddb::normalize(id).unwrap_or_else(|| id.trim().to_string());
        let e = db.entries.get(&key).cloned().unwrap_or_default();
        self.selected = Some(key.clone());
        self.id = key;
        self.kind = e.kind;
        self.names = e.names_text();
        self.comment = e.comment;
        self.banned = e.banned;
        self.message.clear();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FindKind {
    Player,
    Rule,
}

/// "Find → Player / Rule": searches all servers of the list.
struct Find {
    kind: FindKind,
    text: String,
    /// Index of the last selected result (F3 goes on from here).
    pos: Option<usize>,
    focus: bool,
}

impl Find {
    fn new(kind: FindKind) -> Self {
        Self {
            kind,
            text: String::new(),
            pos: None,
            focus: true,
        }
    }
}

impl OpenHlswApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let (notifier, events) = Notifier::new(cc.egui_ctx.clone());
        let port_mapper = worker::spawn_port_mapper(&notifier);
        let mut config = config::load();
        crate::i18n::set_language(config.settings.language);
        // Old configs: switch once to the current default look (system font, 12 px).
        if config.settings.appearance < crate::settings::APPEARANCE {
            config.settings.font = crate::theme::UiFont::default();
            config.settings.text_size = crate::theme::TextSize::default();
            config.settings.appearance = crate::settings::APPEARANCE;
        }
        theme::install_fonts(&cc.egui_ctx, &config.settings.font);
        // Characters none of those fonts have: look for an installed font that has them.
        cc.egui_ctx
            .add_font_provider(std::sync::Arc::new(theme::SystemFontFallback));
        // The font list of Settings → Misc.
        theme::scan_fonts_in_background();
        theme::apply(&cc.egui_ctx, config.settings.theme);
        cc.egui_ctx
            .set_zoom_factor(config.settings.text_size.zoom());

        let mut app = Self {
            servers: Vec::new(),
            next_id: 1,
            selected: None,
            notifier,
            events,
            settings: {
                let mut st = config.settings.clone();
                migrate_defaults(&mut st);
                st.refresh_interval =
                    sanitize_interval(st.refresh_interval, st.max_queries_per_sec);
                st
            },
            settings_dialog: None,
            list_name: if config.list_name.trim().is_empty() {
                config::DEFAULT_LIST_NAME.into()
            } else {
                config.list_name.clone()
            },
            other_lists: config.other_lists.clone(),
            connect_log: config.connect_log.clone(),
            dialog: None,
            trace: None,
            console_window: false,
            console_window_size: None,
            window_changed_at: None,
            layout_maximized: config.settings.view.window_maximized,
            maximize_at_start: true,
            layout_save_at: None,
            column_widths: BTreeMap::new(),
            this: std::sync::Weak::new(),
            search_id: None,
            flags: Flags::load(&cc.egui_ctx),
            game_icons: GameIcons::load(&cc.egui_ctx),
            geo: geo::load_cache(),
            geo_pending: HashSet::new(),
            hosts: HashMap::new(),
            geo_requests: VecDeque::new(),
            list_order: Vec::new(),
            paused_for_game: false,
            console_io: ConsoleIo::default(),
            console_tabs: Vec::new(),
            console_tab: 0,
            console_pane: 0,
            console_window_open: false,
            address_input: String::new(),
            address_shown: None,
            add_game: None,
            add_game_search: String::new(),
            add_game_list_open: false,
            add_game_detected: None,
            address_edit: None,
            draft_id: None,
            search: String::new(),
            join_password: String::new(),
            hide_join_password: true,
            status_message: tr!("Ready").into(),
            legacy_auto_update_status: config.auto_update_status,
            legacy_hide_password: config.hide_rcon_password,
            last_list_refresh: None,
            log_listener: None,
            log_token: openhlsw::httplog::new_token(),
            log_keys: Default::default(),
            port_mapper,
            port_mapping: None,
            ban_input: String::new(),
            ban_minutes: 0,
            traffic: Traffic {
                last: openhlsw::stats::totals(),
                at: Instant::now(),
                rate: (0, 0),
            },
            sort: config
                .list_state
                .server_sort
                .as_ref()
                .and_then(|(key, asc)| Some((col_from_key(key)?, *asc)))
                .unwrap_or((Col::Index, true)),
            voice_sort: ("", true),
            player_sort: config
                .list_state
                .player_sort
                .as_ref()
                .and_then(|(key, asc)| {
                    let col = PLAYER_COLUMNS.iter().find(|c| c.0 == key)?;
                    Some((col.0, *asc))
                })
                .unwrap_or(("#", true)),
            player_filter: String::new(),
            player_sel: Selection::default(),
            rule_sel: Selection::default(),
            rule_sort: config
                .list_state
                .rule_sort
                .filter(|(col, _)| *col <= 2)
                .unwrap_or((0, true)),
            rules_filter: String::new(),
            tab: Tab::RconConfig,
            history: config::history_to_save(&config.console_history),
            show_about: false,
            about_icon: None,
            toolbar_icons: crate::toolbar_icons::ToolbarIcons::load(&cc.egui_ctx),
            scroll_to_selected: false,
            show_license: false,
            update_offer: None,
            update_checking: None,
            about_update: None,
            latest_release: None,
            update_download: None,
            editing_comment: None,
            waiting: None,
            show_filter: false,
            iddb: IdDb::load(),
            iddb_dirty: false,
            iddb_saved: Instant::now(),
            iddb_editor: None,
            lan_search: None,
            mcp: None,
            find: None,
            saved_list_state: config.list_state.clone(),
            restore_tab: config
                .list_state
                .tab
                .as_deref()
                .and_then(|name| TABS.iter().find(|t| t.0 == name)?.1),
        };

        load_column_widths(&cc.egui_ctx, config.list_state.column_widths.clone());
        app.add_saved_servers(&config.servers, true);
        let startup = match config.settings.startup {
            StartupSelection::None => None,
            StartupSelection::LastUsed => config.selected.clone(),
            StartupSelection::This => Some(config.settings.startup_address.clone()),
        };
        app.selected = startup
            .as_deref()
            .and_then(ServerAddress::parse)
            .and_then(|a| app.servers.iter().find(|s| s.address == a))
            .map(|s| s.id);
        app.play(SoundEvent::StartUp);
        if app.settings.check_updates && !crate::update::package_managed() {
            app.update_checking = Some(false);
            worker::spawn_update_check(&app.notifier, HOMEPAGE);
        }
        app
    }

    /// Adds servers from the config / an import. Duplicates are skipped.
    /// `from_config`: entries of this program's config (current or another server list), whose
    /// missing RCON options come from the old global ones; anything else (LAN search, imports,
    /// Steam favorites, Multi Insert) is a new server with the new-server defaults.
    /// Returns how many were added.
    fn add_saved_servers(&mut self, saved: &[SavedServer], from_config: bool) -> usize {
        let (hide_default, auto_default) = rcon_fallback(
            from_config,
            self.legacy_hide_password,
            self.legacy_auto_update_status,
        );
        let mut added = 0;
        for saved in saved {
            let Some(address) = ServerAddress::parse(&saved.address) else {
                continue;
            };
            if self.servers.iter().any(|s| s.address == address) {
                continue;
            }
            let id = self.alloc_id();
            let mut server = Server::new(id, address, &self.notifier);
            server.game = saved.game.as_deref().and_then(games::by_key);
            server.comment = saved.comment.clone();
            server.params = saved.params.clone();
            server.last_connected = saved.last_connected.clone();
            server.restore_last_known(saved);
            server.console_cache = self.settings.console_cache.max(1);
            (
                server.hide_password,
                server.auto_update_status,
                server.status_interval,
            ) = rcon_options(saved, hide_default, auto_default);
            if let Some(pw) = &saved.rcon_password {
                server.rcon_password = pw.clone();
                server.rcon_login = pw.clone();
                server.save_password = true;
            }
            self.servers.push(server);
            added += 1;
        }
        added
    }

    /// Import with "Update servers already in the list": servers of the current list get the
    /// values the import has (empty ones are left alone). Returns how many were updated.
    fn update_servers(&mut self, saved: &[SavedServer]) -> usize {
        let mut updated = 0;
        for saved in saved {
            let Some(address) = ServerAddress::parse(&saved.address) else {
                continue;
            };
            let Some(s) = self.servers.iter_mut().find(|s| s.address == address) else {
                continue;
            };
            if let Some(game) = saved.game.as_deref().and_then(games::by_key) {
                s.game = Some(game);
            }
            if !saved.comment.is_empty() {
                s.comment.clone_from(&saved.comment);
            }
            if !saved.params.is_empty() {
                s.params.clone_from(&saved.params);
            }
            if let Some(pw) = &saved.rcon_password {
                s.rcon_password.clone_from(pw);
                s.save_password = true;
                s.rcon_status = RconStatus::Unknown;
                s.use_typed_rcon_password();
            }
            let interval = s.status_interval;
            (s.hide_password, s.auto_update_status, s.status_interval) =
                rcon_options(saved, s.hide_password, s.auto_update_status);
            if saved.status_interval.is_none() {
                // rcon_options gives the default for a missing interval: keep the server's.
                s.status_interval = interval;
            }
            updated += 1;
        }
        updated
    }

    /// The servers to save: entries typed into the address field count only after "Add".
    fn saved_servers(servers: &[Server]) -> Vec<SavedServer> {
        servers
            .iter()
            .filter(|s| !s.draft)
            .map(Self::saved_server)
            .collect()
    }

    fn saved_server(s: &Server) -> SavedServer {
        SavedServer {
            address: s.address.to_string(),
            game: s.game.map(|g| g.key.to_string()),
            rcon_password: s.save_password.then(|| s.rcon_password.clone()),
            comment: s.comment.clone(),
            params: s.params.clone(),
            last_connected: s.last_connected.clone(),
            info: s.info.clone(),
            last_seen: s
                .last_seen
                .as_ref()
                .map(|t| t.timestamp().display_with_offset(t.offset()).to_string()),
            ping: s.ping,
            last_ip: s.resolved.map(|a| a.ip()).or(s.last_ip),
            offline: match &s.state {
                QueryState::Offline(reason) => Some(reason.clone()),
                _ => None,
            },
            rules: s.has_rules().then(|| {
                s.rules
                    .iter()
                    .filter(|r| LIST_RULES.iter().any(|k| r.key.eq_ignore_ascii_case(k)))
                    .cloned()
                    .collect()
            }),
            hide_rcon_password: Some(s.hide_password),
            auto_update_status: Some(s.auto_update_status),
            status_interval: Some(s.status_interval),
        }
    }

    fn list_names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::iter::once(self.list_name.clone())
            .chain(self.other_lists.iter().map(|l| l.name.clone()))
            .collect();
        names.sort_by_key(|n| n.to_lowercase());
        names
    }

    /// Makes another server list the current one. `keep_current` = false drops the
    /// current list (Server list > Delete).
    fn switch_list(&mut self, name: &str, keep_current: bool) {
        let Some(pos) = self.other_lists.iter().position(|l| l.name == name) else {
            return;
        };
        let target = self.other_lists.remove(pos);
        if keep_current {
            let current = SavedList {
                name: std::mem::take(&mut self.list_name),
                servers: Self::saved_servers(&self.servers),
            };
            self.other_lists.push(current);
        }
        self.servers.clear();
        self.selected = None;
        self.list_order.clear();
        self.list_name = target.name;
        self.add_saved_servers(&target.servers, true);
        self.selected = self.servers.first().map(|s| s.id);
        self.last_list_refresh = None;
        self.status_message = tr!("Server list: {list_name}", list_name = self.list_name);
        self.save_config();
    }

    /// The address field shows the address of the selected server (as it would be typed:
    /// `ip:port:queryport`) and the game list its game, filled again when the selection or its
    /// address changes; with no server selected the field is empty. Editing the field and
    /// pressing Enter or "Add" adds a new server, the selected one stays as it is.
    fn sync_address_input(&mut self) {
        let selected = self.selected.and_then(|id| self.server(id));
        let shown = selected.map(|s| (s.id, s.address.to_string()));
        let game = selected.and_then(|s| s.game.or_else(|| s.info.as_ref().and_then(add_game_of)));
        if refill_address(&mut self.address_shown, shown, &mut self.address_input) {
            self.add_game = game;
        } else if !same_game(game, self.add_game_detected)
            && same_game(self.add_game, self.add_game_detected)
            && self
                .address_shown
                .as_ref()
                .is_some_and(|(_, a)| *a == self.address_input)
        {
            // Recognized later (first answer): follow, unless the game was picked by hand
            // or another address is being typed.
            self.add_game = game;
        }
        self.add_game_detected = game;
    }

    /// The entry made from the address field while the server has not answered yet (it is
    /// still changed by typing and by the game list).
    fn editable_draft(&self) -> Option<ServerId> {
        self.draft_id
            .filter(|&id| self.server(id).is_some_and(Server::editable_draft))
    }

    /// The address typed into the address field, completed with the chosen game's usual
    /// ports; `None` if it is not a valid address.
    fn typed_address(&self, input: &str) -> Option<ServerAddress> {
        let mut address = ServerAddress::parse(input)?;
        if let Some(g) = self.add_game {
            // Without a port in the input the game's usual port is meant.
            if g.default_port > 0 && !has_port(input) {
                address.port = g.default_port;
            }
            // Query port of the game (ArmA 2303, ARK game port + 19238 …).
            if address.query_port.is_none() {
                address.query_port = g.query_port(address.port);
            }
        }
        Some(address)
    }

    fn new_server(&mut self, address: ServerAddress) -> ServerId {
        let id = self.alloc_id();
        let mut server = Server::new(id, address, &self.notifier);
        server.console_cache = self.settings.console_cache.max(1);
        // The chosen game decides how the server is queried; A2S and GameSpy servers without
        // a game are detected.
        server.game = self
            .add_game
            .filter(|g| g.protocol != Protocol::A2s || g.port_diff != 0);
        self.servers.push(server);
        id
    }

    /// Removes the entry still being typed, so that no unknown server is left in the list.
    /// Answers to its address are ignored from then on (they come for its id).
    fn drop_editable_draft(&mut self) {
        let Some(id) = self.editable_draft() else {
            return;
        };
        self.servers.retain(|s| s.id != id);
        self.draft_id = None;
        if self.selected == Some(id) {
            self.selected = None;
            // Keep what is typed: no server selected must not empty the field.
            self.address_shown = None;
        }
    }

    /// A short pause after typing in the address field (or picking the game for the entry
    /// being typed) makes an entry in the list and asks the server, without "Add": the game
    /// list shows "Auto detect" unless picked by hand. Until the server answers, further
    /// typing changes that entry; after that the next change makes a new one. The pause keeps
    /// half-typed addresses (54.37.245.5 on the way to …51) from being asked. Entries are
    /// only saved with "Add" (or Enter).
    fn update_draft(&mut self, ctx: &egui::Context) {
        let Some(at) = self.address_edit else { return };
        let left = ADDRESS_PAUSE.saturating_sub(at.elapsed());
        if !left.is_zero() {
            ctx.request_repaint_after(left);
            return;
        }
        self.address_edit = None;
        // A new entry for the changed address, so that answers to the old one do not count.
        self.drop_editable_draft();
        let input = self.address_input.trim().to_string();
        let Some(address) = self.typed_address(&input) else {
            return;
        };
        if self.servers.iter().any(|s| s.address == address) {
            return;
        }
        let id = self.new_server(address);
        if let Some(s) = self.server_mut(id) {
            s.draft = true;
        }
        self.draft_id = Some(id);
        self.selected = Some(id);
        self.console_io.history_pos = None;
        // The field keeps what is typed (see `refill_address`).
        self.address_shown = self.server(id).map(|s| (id, s.address.to_string()));
        self.scroll_to_selected = true;
        self.refresh(id, true);
    }

    fn alloc_id(&mut self) -> ServerId {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn index_of(&self, id: ServerId) -> Option<usize> {
        self.servers.iter().position(|s| s.id == id)
    }

    fn server(&self, id: ServerId) -> Option<&Server> {
        self.servers.iter().find(|s| s.id == id)
    }

    fn server_mut(&mut self, id: ServerId) -> Option<&mut Server> {
        self.servers.iter_mut().find(|s| s.id == id)
    }

    fn selected_index(&self) -> Option<usize> {
        self.selected.and_then(|id| self.index_of(id))
    }

    /// Info always; players for the selected server; rules every [`RULES_REFRESH`]
    /// (the list shows AddOn/Ranking/Limits from them) or when `force_details`.
    fn refresh(&mut self, id: ServerId, force_details: bool) {
        let notifier = self.notifier.clone();
        let selected = self.selected == Some(id);
        let base_rate = self.settings.max_queries_per_sec.max(0.1);
        let Some(s) = self.servers.iter_mut().find(|s| s.id == id) else {
            return;
        };
        // All servers on this IP address share one budget as well.
        let host = self.hosts.entry(s.host_key()).or_default();
        let host_rate = HOST_QUERY_RATE.max(base_rate) * host.factor;
        host.budget =
            (host.budget + host.at.elapsed().as_secs_f32() * host_rate).min(host_rate.max(1.0));
        host.at = Instant::now();
        // Never more than the server itself announces (HLDS often uses max_queries_sec 1 with a
        // 1 s window: a short burst would already be dropped).
        let (limit, window) = s.announced_query_limit().unwrap_or((f32::INFINITY, 30.0));
        let rate = base_rate.min(limit * 0.9) * s.rate_factor;

        // Refill the token bucket. A short burst is fine for srcds: it averages
        // queries over sv_max_queries_window (30 s).
        let burst = (rate * window.min(2.0)).max(1.0);
        s.budget = (s.budget + s.budget_at.elapsed().as_secs_f32() * rate).min(burst);
        s.budget_at = Instant::now();

        let rules_due = s.last_rules.is_none_or(|t| t.elapsed() >= RULES_REFRESH);
        // An offline server is only asked for its info, on its own budget: servers that are
        // down must not hold up the others on the same address.
        let shared = s.shares_host_budget();
        // Info always; the rules when due (every 10 s); the players of the selected server.
        // They take turns: the one asked for longest ago goes first. With a fixed order, a
        // server that allows only about one query per second (many HLDS, or after dropped
        // queries) spent its whole budget on info, and the players (time, frags) and the
        // rules were never updated.
        let mut kinds = vec![(0, QueryKind::Info)];
        if force_details || (shared && rules_due) {
            kinds.push((2, QueryKind::Rules));
        }
        if force_details || (shared && selected && s.auto_update_status) {
            kinds.push((1, QueryKind::Players));
        }
        kinds.sort_by_key(|&(slot, _)| s.sent[slot]);
        for (slot, kind) in kinds {
            if s.busy[slot] {
                continue;
            }
            // Explicit refreshes (click, F5) always go out; the budget may go negative
            // and the automatic refresh then waits until it has recovered.
            if !force_details && (s.budget < 1.0 || (shared && host.budget < 1.0)) {
                break;
            }
            s.budget -= 1.0;
            if shared {
                host.budget -= 1.0;
            }
            s.busy[slot] = true;
            s.sent[slot] = Some(Instant::now());
            if slot == 2 {
                s.last_rules = Some(Instant::now());
            }
            worker::spawn_query(
                &notifier,
                worker::QueryTarget {
                    id: s.id,
                    address: s.address.clone(),
                    protocol: s.protocol(),
                    game: s.game.map_or("", |g| g.key),
                    detect: s.game.is_none() && s.detected.is_none(),
                    details: selected || force_details,
                },
                kind,
                s.challenge,
            );
        }
    }

    fn refresh_all(&mut self, force_details: bool) {
        // The selected server first, then the one whose info was asked for longest ago:
        // when servers share an address budget, they take turns.
        let mut order: Vec<(bool, Option<Instant>, ServerId)> = self
            .servers
            .iter()
            .map(|s| (Some(s.id) != self.selected, s.sent[0], s.id))
            .collect();
        order.sort();
        for (_, _, id) in order {
            let force = force_details && Some(id) == self.selected;
            self.refresh(id, force);
        }
        self.last_list_refresh = Some(Instant::now());
    }

    /// "Auto Update Status" (per server): RCON `status` for the selected server every
    /// `status_interval` seconds (default 30; Steam IDs, IPs, ping) and make sure the server
    /// sends us its log (`logaddress_add`), so the log shows up in the Console and Chat tabs.
    /// Never retries after a bad password (srcds bans IPs after repeated failed logins).
    fn poll_player_status(&mut self, ctx: &egui::Context) {
        let Some(id) = self.selected else { return };
        let Some(s) = self.server_mut(id) else { return };
        if !s.auto_update_status {
            return;
        }
        // Only with a password that was used on purpose (Test, a command), never one that
        // is still being typed.
        if s.rcon_login.is_empty()
            || matches!(
                s.rcon_status,
                RconStatus::BadPassword | RconStatus::Connecting
            )
        {
            return;
        }
        let wait = status_wait(
            s.status_interval,
            matches!(s.rcon_status, RconStatus::Error(_)),
        );
        if s.last_status
            .is_some_and(|t| t.elapsed() < Duration::from_secs(wait.into()))
        {
            return;
        }
        s.last_status = Some(Instant::now());
        s.configure_rcon();
        s.rcon_send("status", RconTag::PlayerStatus);

        let wants_log = s.rcon_status == RconStatus::Ok
            && !s.is_quake_rcon()
            && s.log_target.is_none()
            && s.log_requested
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(60));
        if wants_log {
            s.log_requested = Some(Instant::now());
            // LAN for servers in the local network, otherwise our public IP.
            let internet = s.resolved.is_some_and(|a| geo::is_public(a.ip()));
            self.apply(Action::StartLog { id, internet }, ctx);
        }
    }

    /// Asks ip-api.com for the location of server IPs we do not know yet, as soon as
    /// they are known (see [`geo_request_allowed`] for the limit).
    fn lookup_locations(&mut self) {
        if !self.settings.geo_lookup || !geo_request_allowed(&mut self.geo_requests, Instant::now())
        {
            return;
        }
        let mut ips: Vec<IpAddr> = self
            .servers
            .iter()
            .filter_map(Server::display_ip)
            .chain(
                self.selected_index()
                    .map(|i| {
                        self.servers[i]
                            .status_players
                            .iter()
                            .filter_map(|p| p.ip)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default(),
            )
            .chain(
                self.trace
                    .iter()
                    .flat_map(|t| t.hops.iter().filter_map(|h| h.ip)),
            )
            .filter(|ip| {
                geo::is_public(*ip) && !self.geo.contains_key(ip) && !self.geo_pending.contains(ip)
            })
            .collect();
        ips.sort();
        ips.dedup();
        ips.truncate(100);
        if ips.is_empty() {
            return;
        }
        self.geo_pending.extend(ips.iter().copied());
        self.geo_requests.push_back(Instant::now());
        worker::spawn_geo_lookup(&self.notifier, ips);
    }

    /// Location of a server: `Some(None)` = private/LAN address.
    fn location_of(&self, s: &Server) -> Option<Option<&GeoInfo>> {
        location_in(&self.geo, s)
    }

    /// Starts the log listener: on the fixed port from the settings, otherwise on a free
    /// port chosen by the OS (kept until the program ends).
    fn ensure_log_listener(&mut self) -> Result<u16, String> {
        let wanted = self
            .settings
            .fixed_log_port
            .then_some(self.settings.log_port);
        if let Some(Ok(listener)) = &self.log_listener
            && wanted.is_none_or(|w| w == listener.port)
        {
            return Ok(listener.port);
        }
        let result =
            worker::spawn_log_listener(&self.notifier, wanted.unwrap_or(0), self.log_token.clone())
                .map_err(|e| match wanted {
                    Some(log_port) => tr!(
                        "Cannot listen on UDP port {log_port}: {e}",
                        log_port = log_port,
                        e = e
                    ),
                    None => tr!("Cannot open a UDP port for server logs: {e}", e = e),
                });
        let port = result.as_ref().map(|l| l.port).map_err(Clone::clone);
        self.log_listener = Some(result);
        self.update_port_mapping();
        port
    }

    /// The port the log listener runs on, if it runs.
    fn log_port(&self) -> Option<u16> {
        match &self.log_listener {
            Some(Ok(listener)) => Some(listener.port),
            _ => None,
        }
    }

    /// The path a Counter-Strike 2 server is told to send its log to, if `cs2`
    /// (`Ok(None)`: not CS2, the UDP log is used); `Err`: the HTTP log does not run.
    /// The number in the log URL of server `id` (see `log_keys`).
    fn log_key(&self, id: ServerId) -> u64 {
        std::hash::BuildHasher::hash_one(&self.log_keys, id)
    }

    fn log_http_path(&self, id: ServerId, cs2: bool) -> Result<Option<String>, String> {
        if !cs2 {
            return Ok(None);
        }
        match &self.log_listener {
            Some(Ok(LogListener { http: Err(e), port })) => Err(tr!(
                "Cannot receive the log of Counter-Strike 2 (HTTP) on TCP port {port}: {e}",
                port = port,
                e = e
            )),
            _ => Ok(Some(openhlsw::httplog::log_path(
                &self.log_token,
                self.log_key(id),
            ))),
        }
    }

    /// Forwards the log port in the router while the listener runs and UPnP is on.
    fn update_port_mapping(&mut self) {
        let port = match &self.log_listener {
            Some(Ok(listener)) if self.settings.upnp => Some(worker::MappedPort {
                port: listener.port,
                tcp: listener.http.is_ok(),
            }),
            _ => None,
        };
        if port.is_none() {
            self.port_mapping = None;
        }
        self.port_mapper.set(port);
    }

    /// The address servers on the Internet send their log to: the one from the settings,
    /// otherwise the router's (UPnP); `None` = ask api.ipify.org.
    fn public_ip(&self) -> Option<IpAddr> {
        self.settings
            .public_ip
            .trim()
            .parse::<IpAddr>()
            .ok()
            .or_else(|| match &self.port_mapping {
                Some(Ok(m)) => m.external_ip.filter(|ip| geo::is_public(*ip)),
                _ => None,
            })
    }

    /// Text for Settings → Connections about the forwarding in the router.
    /// Starts the MCP server when it is switched on and not running yet, stops it when
    /// it was switched off. A failed start is not retried until the settings change.
    fn update_mcp(&mut self) {
        if !self.settings.mcp_enabled {
            self.mcp = None;
            return;
        }
        if self.mcp.is_some() {
            return;
        }
        if self.settings.mcp_token.is_empty() {
            self.settings.mcp_token = openhlsw::httplog::new_token();
            self.save_config();
        }
        self.mcp = Some(mcp_tools::start(self));
    }

    fn mcp_status(&self) -> Option<String> {
        Some(match self.mcp.as_ref()? {
            Ok(server) => tr!(
                "MCP server running on {url}",
                url = openhlsw::mcp::url(server.addr().port())
            ),
            Err(e) => e.clone(),
        })
    }

    fn port_mapping_status(&self) -> Option<String> {
        if !self.settings.upnp {
            return None;
        }
        let mut text = self.udp_mapping_status();
        if let Some(Ok(m)) = &self.port_mapping
            && m.tcp == Some(false)
        {
            text.push(' ');
            text.push_str(&tr!(
                "TCP port {port} (log of Counter-Strike 2) could not be forwarded: forward it by hand.",
                port = m.port
            ));
        }
        Some(text)
    }

    fn udp_mapping_status(&self) -> String {
        match &self.port_mapping {
            None if matches!(self.log_listener, Some(Ok(_))) => {
                tr!("Asking the router to forward the port…").into()
            }
            None => tr!("The port is forwarded once the server log is requested (Get Log).").into(),
            Some(Ok(m)) => match m.external_ip {
                Some(ip) if !geo::is_public(ip) => tr!(
                    "UDP port {port} is forwarded, but the router has no public IPv4 address ({ip}, e.g. CGNAT / DS-Lite): Internet servers cannot reach it.",
                    port = m.port,
                    ip = ip
                ),
                Some(ip) => tr!(
                    "UDP port {port} is forwarded in the router (public IP {ip}).",
                    port = m.port,
                    ip = ip
                ),
                None => tr!("UDP port {port} is forwarded in the router.", port = m.port),
            },
            // 606 Action not authorized / 403 Not available Action: FRITZ!Box without the
            // per-device permission.
            Some(Err(e)) if e.starts_with("UPnP error 606") || e.starts_with("UPnP error 403") => {
                tr!(
                    "The router refused the port forwarding ({e}). FRITZ!Box: Internet → Permit Access → Port Sharing → this device → \"Permit independent port sharing for this device\", or forward UDP port {port} to this computer by hand.",
                    e = e,
                    port = self.log_port().unwrap_or(self.settings.log_port)
                )
            }
            Some(Err(e)) => tr!(
                "Port forwarding via UPnP failed: {e}. Enable UPnP in the router or forward the port by hand.",
                e = e
            ),
        }
    }

    fn handle_log_line(&mut self, from: SocketAddr, server: Option<u64>, line: String) {
        let line = mask_rcon_password(line);
        // HTTP (CS2): the URL carries the secret token and the server's own secret key
        // (`log_key`) only that server was given. UDP: match by address; srcds sends from
        // its game port, fall back to the IP alone.
        let idx = match server {
            Some(key) => self
                .servers
                .iter()
                .position(|s| s.log_http && self.log_key(s.id) == key),
            None => self
                .servers
                .iter()
                .position(|s| s.resolved == Some(from))
                .or_else(|| {
                    self.servers
                        .iter()
                        .position(|s| s.resolved.map(|a| a.ip()) == Some(from.ip()))
                }),
        };
        let Some(idx) = idx else { return };
        let chat = parse_chat_line(&line);
        let joined = line.contains("\" entered the game");
        let address = self.servers[idx].address.to_string();
        if self.settings.save_server_log {
            append_log_file(&address, &line, "log");
        }
        if self.settings.save_chat_log && chat.is_some() {
            append_log_file(&address, &line, "chat.log");
        }

        let s = &mut self.servers[idx];
        s.log_waiting = None;
        apply_log_stats(&mut s.log_players, &line);
        s.append_console(&format!("L {line}"));
        let mut sound = joined.then_some(SoundEvent::PlayerJoin);
        let mut admin_call = None;
        if let Some(chat) = chat {
            if chat.name != "Console" {
                sound = Some(SoundEvent::IncomingMessage);
                if self.settings.admin_notification
                    && let Some(text) = chat.text.trim_start().strip_prefix('@')
                {
                    sound = Some(SoundEvent::Notification);
                    admin_call = Some(tr!(
                        "{server}: {name} wrote: {text}",
                        server = s
                            .info
                            .as_ref()
                            .map(|i| i.name.clone())
                            .unwrap_or_else(|| s.address.to_string()),
                        name = chat.name,
                        text = text.trim()
                    ));
                }
            }
            // Our own message is shown right away when sent; the server log repeats it as
            // "Console" – take that as confirmation instead of showing it twice.
            let echo = (chat.name == "Console")
                .then(|| {
                    s.chat
                        .iter_mut()
                        .rev()
                        .take(20)
                        .find(|c| c.own && c.text == chat.text)
                })
                .flatten();
            if let Some(own) = echo {
                own.own = false;
                own.time = chat.time;
            } else {
                s.chat.push(chat);
                if s.chat.len() > CHAT_MAX_LINES {
                    s.chat.remove(0);
                }
            }
        }
        if let Some(msg) = admin_call {
            self.status_message = msg;
        }
        if let Some(sound) = sound {
            self.play(sound);
        }
    }

    fn play(&self, event: SoundEvent) {
        if let Some(file) = self.settings.sound_file(event) {
            play_sound(file);
        }
    }

    /// Joins a server: game executable from "My Games" or steam://connect, then the
    /// "On Connection" action and the user's "Execute applications".
    /// Connect like HLSW: ask when the server wants a password and none is entered, and wait
    /// for a free slot when the server is full ("Connecting..." window).
    fn request_connect(&mut self, id: ServerId, password_checked: bool, ctx: &egui::Context) {
        let Some(s) = self.server(id) else { return };
        if let Some(info) = &s.info {
            if !password_checked && info.passworded && self.join_password.trim().is_empty() {
                self.dialog = Some(Dialog::Confirm(Confirm::ConnectNoPassword(id)));
                return;
            }
            if s.is_full() && !s.is_offline() {
                self.waiting = Some((id, Instant::now()));
                self.status_message = tr!("Waiting for free slot").into();
                return;
            }
        }
        self.connect(id, ctx);
    }

    fn connect(&mut self, id: ServerId, ctx: &egui::Context) {
        let Some(s) = self.server(id) else { return };
        if let Some(game) = s.listed_game() {
            self.connect_listed(id, game, ctx);
            return;
        }
        if s.protocol() != Protocol::A2s {
            // GameSpy games have no connect URL: start the game, join from its server list.
            let game = s.info.as_ref().map(|i| i.game.clone()).unwrap_or_default();
            let addr = s.address.game_address();
            let exe = crate::settings::game_by_name(&game)
                .and_then(|g| self.settings.game_paths.get(g.name))
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty());
            self.status_message = match exe {
                Some(exe) => {
                    let mut cmd = std::process::Command::new(&exe);
                    cmd.args(self.start_params(&game, s));
                    cmd.args(self.battlefield_join_args(s));
                    if let Some(dir) = std::path::Path::new(&exe).parent() {
                        cmd.current_dir(dir);
                    }
                    match cmd.spawn() {
                        Ok(_) => tr!(
                            "Started {game} – join {addr} in the game",
                            game = game,
                            addr = addr
                        ),
                        Err(e) => tr!("Could not start {exe}: {e}", exe = exe, e = e),
                    }
                }
                None => tr!(
                    "Set the path of {game} in Settings → My Games to start it (server: {addr})",
                    game = if game.is_empty() {
                        tr!("the game")
                    } else {
                        &game
                    },
                    addr = addr
                ),
            };
            return;
        }
        let addr = s.address.game_address();
        let (host, port) = (s.address.host.clone(), s.address.port.to_string());
        let app_id = s.info.as_ref().map(|i| i.real_app_id());
        let password = self.join_password.trim().to_string();
        let game_def = app_id.and_then(crate::settings::game_by_app_id);
        // My Games parameters, player name, server parameters.
        let mut params = self.start_params(game_def.map(|g| g.name).unwrap_or(""), s);
        let base_params = if password.is_empty() { 2 } else { 4 };
        params.extend(["+connect".to_string(), addr.clone()]);
        if !password.is_empty() {
            params.extend(["+password".to_string(), password.clone()]);
        }

        let game_exe = game_def
            .and_then(|g| self.settings.game_paths.get(g.name))
            .filter(|p| !p.trim().is_empty());
        let result = if let Some(exe) = game_exe {
            let mut cmd = std::process::Command::new(exe.trim());
            cmd.args(&params);
            if let Some(dir) = std::path::Path::new(exe.trim()).parent() {
                cmd.current_dir(dir);
            }
            cmd.spawn().map(|_| ())
        } else if let Some(app_id) = app_id.filter(|_| params.len() > base_params) {
            // Extra parameters or a player name: let Steam start the game with them.
            let args: Vec<String> = params.iter().map(|a| quote_arg(a)).collect();
            open_url(&format!(
                "steam://run/{app_id}//{}/",
                args.join(" ").replace(' ', "%20").replace('"', "%22")
            ))
        } else {
            let mut url = format!("steam://connect/{addr}");
            if !password.is_empty() {
                url = format!("{url}/{password}");
            }
            open_url(&url)
        };
        if let Err(e) = result {
            self.status_message = tr!("Could not start the game: {e}", e = e);
            return;
        }
        self.status_message = tr!("Connecting to {addr}", addr = addr);
        self.connected(id, &addr, &host, &port, ctx);
    }

    /// After starting the game: connect log, "Execute applications", "On Connection".
    fn connected(&mut self, id: ServerId, addr: &str, host: &str, port: &str, ctx: &egui::Context) {
        let now = jiff::ZonedDateTime::now()
            .strftime("%d.%m.%Y %H:%M:%S")
            .to_string();
        if let Some(s) = self.server_mut(id) {
            s.last_connected = Some(now.clone());
            let name = s.info.as_ref().map(|i| i.name.clone()).unwrap_or_default();
            self.connect_log.push(format!("{now}   {addr}   {name}"));
            if self.connect_log.len() > 500 {
                self.connect_log.remove(0);
            }
        }
        self.save_config();

        for app in self
            .settings
            .connect_apps
            .iter()
            .filter(|a| a.enabled && !a.command.trim().is_empty())
        {
            if let Err(e) = run_command(&app.command, addr, host, port) {
                self.status_message =
                    tr!("Could not run {command}: {e}", command = app.command, e = e);
            }
        }
        match self.settings.on_connect {
            OnConnect::Nothing => {}
            OnConnect::Minimize => ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
            OnConnect::MinimizeNoTraffic => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                self.paused_for_game = true;
            }
            OnConnect::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }

    /// Connect for the games of the list that do not speak A2S / GameSpy 2: voice servers
    /// open their client by URL, games start from "My Games" with the server address.
    fn connect_listed(&mut self, id: ServerId, game: &'static games::Game, ctx: &egui::Context) {
        let Some(s) = self.server(id) else { return };
        let host = s.address.host.clone();
        let port = s
            .info
            .as_ref()
            .and_then(|i| i.game_port)
            .unwrap_or(s.address.port);
        let addr = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        let password = self.join_password.trim().to_string();
        let nick = self.settings.player_name.trim().to_string();
        let server_name = s.info.as_ref().map(|i| i.name.clone()).unwrap_or_default();

        let voice_url = match game.protocol {
            Protocol::TeamSpeak3 => {
                let mut url = format!("ts3server://{host}?port={port}");
                if !nick.is_empty() {
                    url += &format!("&nickname={}", url_encode(&nick));
                }
                if !password.is_empty() {
                    url += &format!("&password={}", url_encode(&password));
                }
                Some(url)
            }
            Protocol::TeamSpeak2 => {
                let mut query = Vec::new();
                if !nick.is_empty() {
                    query.push(format!("nickname={}", url_encode(&nick)));
                }
                if !password.is_empty() {
                    query.push(format!("password={}", url_encode(&password)));
                }
                Some(format!("teamspeak://{addr}/?{}", query.join("?")))
            }
            Protocol::Ventrilo => Some(format!(
                "ventrilo://{addr}/servername={}",
                url_encode(&server_name)
            )),
            Protocol::Mumble => Some(if nick.is_empty() {
                format!("mumble://{addr}/?version=1.2.0")
            } else {
                format!("mumble://{}@{addr}/?version=1.2.0", url_encode(&nick))
            }),
            Protocol::Samp => Some(format!("samp://{addr}")),
            Protocol::Cfx if game.key == "RedM" => Some(format!("redm://connect/{addr}")),
            Protocol::Cfx => Some(format!("fivem://connect/{addr}")),
            _ => None,
        };
        if let Some(url) = voice_url {
            if let Err(e) = open_url(&url) {
                self.status_message = tr!("Could not start the game: {e}", e = e);
                return;
            }
            self.status_message = tr!("Connecting to {addr}", addr = addr);
            self.connected(id, &addr, &host, &port.to_string(), ctx);
            return;
        }

        let exe = self
            .settings
            .game_paths
            .get(game.name)
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());
        let Some(exe) = exe else {
            self.status_message = tr!(
                "Set the path of {game} in Settings → My Games to start it (server: {addr})",
                game = game.name,
                addr = addr
            );
            return;
        };
        let mut params = split_args(
            self.settings
                .game_params
                .get(game.name)
                .map_or("", |p| p.as_str()),
        );
        let join = connect_args(game, &addr, &password, &nick);
        let joins = !join.is_empty();
        params.extend(join);
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(&params);
        if let Some(dir) = std::path::Path::new(&exe).parent() {
            cmd.current_dir(dir);
        }
        if let Err(e) = cmd.spawn() {
            self.status_message = tr!("Could not start {exe}: {e}", exe = exe, e = e);
            return;
        }
        self.status_message = if joins {
            tr!("Connecting to {addr}", addr = addr)
        } else {
            tr!(
                "Started {game} – join {addr} in the game",
                game = game.name,
                addr = addr
            )
        };
        self.connected(id, &addr, &host, &port.to_string(), ctx);
    }

    /// Start parameters for Connect: the game's (My Games), the player name, the server's.
    /// HLSW placeholders are replaced: `<SERVERIP>`, `<SERVERPORT>`, `<SERVERADDR>`,
    /// `<CONNECTADDRPORT>`, `<PASSWORD>`, `<RCONPASSWORD>`, `<PLAYERNAME>`, `<RULE(cvar)>`.
    /// Battlefield 2 / 2142 join the server directly (HLSW's "BF" connect type):
    /// `+modPath mods/<mod> +restart 1 +joinServer <ip> +port <port> [+password …]`.
    fn battlefield_join_args(&self, s: &Server) -> Vec<String> {
        let Some(i) = &s.info else { return Vec::new() };
        let folder = i.folder.to_ascii_lowercase();
        let (gamename, mod_dir) = folder.split_once('/').unwrap_or((folder.as_str(), ""));
        let default_mod = match gamename {
            "battlefield2" => "bf2",
            "stella" => "bf2142",
            _ => return Vec::new(),
        };
        let ip = s
            .resolved
            .map(|a| a.ip().to_string())
            .unwrap_or_else(|| s.address.host.clone());
        let port = i.game_port.unwrap_or(s.address.port).to_string();
        let mut args = vec![
            "+modPath".to_string(),
            format!(
                "mods/{}",
                if mod_dir.is_empty() {
                    default_mod
                } else {
                    mod_dir
                }
            ),
            "+restart".into(),
            "1".into(),
            "+joinServer".into(),
            ip,
            "+port".into(),
            port,
        ];
        let password = self.join_password.trim();
        if !password.is_empty() {
            args.extend(["+password".to_string(), password.to_string()]);
        }
        args
    }

    fn start_params(&self, game: &str, s: &Server) -> Vec<String> {
        let mut out = split_args(
            self.settings
                .game_params
                .get(game)
                .map_or("", |p| p.as_str()),
        );
        let name = self.settings.player_name.trim();
        if !name.is_empty() {
            // Battlefield 2 / 2142 take +playerName, the Source and HL1 games +name.
            let bf = s.info.as_ref().is_some_and(|i| {
                let f = i.folder.to_ascii_lowercase();
                f.starts_with("battlefield2") || f.starts_with("stella")
            });
            let flag = if bf { "+playerName" } else { "+name" };
            out.extend([flag.to_string(), name.to_string()]);
        }
        out.extend(split_args(&s.params));
        let addr = s.address.to_string();
        out.into_iter()
            .map(|arg| {
                expand_placeholders(&arg, |key| {
                    Some(match key {
                        "SERVERIP" => s.address.host.clone(),
                        "SERVERPORT" => s.address.port.to_string(),
                        "SERVERADDR" | "CONNECTADDRPORT" => addr.clone(),
                        "PASSWORD" => self.join_password.trim().to_string(),
                        "RCONPASSWORD" => s.rcon_password.clone(),
                        "PLAYERNAME" => name.to_string(),
                        _ => {
                            let cvar = key.strip_prefix("RULE(")?.strip_suffix(')')?;
                            s.rule(cvar).unwrap_or_default().to_string()
                        }
                    })
                })
            })
            .collect()
    }

    fn process_events(&mut self) {
        let mut went_offline = false;
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Info {
                    id,
                    result,
                    detected,
                } => {
                    let public_ip = self.public_ip();
                    let log_port = self.log_port();
                    let http_path = self.log_http_path(id, true);
                    let Some(s) = self.servers.iter_mut().find(|s| s.id == id) else {
                        continue;
                    };
                    s.busy[0] = false;
                    if detected.is_some() {
                        s.detected = detected;
                    }
                    let host = self.hosts.entry(s.host_key()).or_default();
                    match result {
                        Ok((info, meta, addr)) => {
                            let ping = meta.rtt.as_millis() as u32;
                            s.charge(&meta);
                            host.answered(meta.packets);
                            let map_changed =
                                s.info.as_ref().is_some_and(|old| old.map != info.map);
                            s.resolved = Some(addr);
                            s.last_ip = Some(addr.ip());
                            s.last_ok = Instant::now();
                            if map_changed {
                                s.last_rules = None; // limits / next map may have changed
                            }
                            // Asked again the same way (UDP or HTTP) as the first time.
                            if map_changed
                                && self.settings.log_on_map_change
                                && let Some((_, internet)) = s.log_target
                                && let Some(port) = log_port
                                && (!s.log_http || http_path.is_ok())
                            {
                                s.rcon.send(RconRequest::StartLog {
                                    internet,
                                    port,
                                    public_ip,
                                    http_path: s
                                        .log_http
                                        .then(|| http_path.clone().ok().flatten())
                                        .flatten(),
                                });
                            }
                            let engine_changed = s.is_goldsrc() != info.goldsrc;
                            s.info = Some(*info);
                            if engine_changed && !s.rcon_password.is_empty() {
                                s.configure_rcon(); // GoldSrc uses UDP RCON
                            }
                            s.ping = Some(ping);
                            s.push_ping(Some(ping));
                            s.rate_factor = (s.rate_factor + 0.02).min(1.0);
                            s.state = QueryState::Online;
                            s.last_seen = Some(jiff::ZonedDateTime::now());
                        }
                        Err(e) => {
                            s.query_failed(e.unreachable); // the retry
                            if s.shares_host_budget() {
                                host.failed(e.unreachable);
                            }
                            if s.info.is_some() {
                                s.push_ping(None);
                                if !e.unreachable {
                                    s.rate_factor = (s.rate_factor * 0.5).max(0.25);
                                }
                            }
                            if s.last_ok.elapsed() >= OFFLINE_AFTER {
                                if s.state == QueryState::Online {
                                    went_offline = true;
                                }
                                s.ping = None;
                                s.state = QueryState::Offline(e.message);
                            }
                        }
                    }
                }
                Event::Players {
                    id,
                    result,
                    channels,
                } => {
                    let Some(s) = self.servers.iter_mut().find(|s| s.id == id) else {
                        continue;
                    };
                    s.busy[1] = false;
                    let host = self.hosts.entry(s.host_key()).or_default();
                    match result {
                        Ok((players, meta)) => {
                            s.charge(&meta);
                            host.answered(meta.packets);
                            s.players_from_status =
                                players.is_empty() && !s.status_players.is_empty();
                            s.players = if s.players_from_status {
                                players_from_status(&s.status_players)
                            } else {
                                players
                            };
                            s.channels = channels;
                        }
                        Err(e) => {
                            s.query_failed(e.unreachable);
                            if s.shares_host_budget() {
                                host.failed(e.unreachable);
                            }
                        }
                    }
                }
                Event::Rules { id, result } => {
                    let Some(s) = self.servers.iter_mut().find(|s| s.id == id) else {
                        continue;
                    };
                    s.busy[2] = false;
                    let host = self.hosts.entry(s.host_key()).or_default();
                    match result {
                        Ok((rules, meta)) => {
                            s.charge(&meta);
                            host.answered(meta.packets);
                            s.rules = rules;
                            s.rules_saved = false;
                        }
                        Err(e) => {
                            s.query_failed(e.unreachable);
                            if s.shares_host_budget() {
                                host.failed(e.unreachable);
                            }
                        }
                    }
                }
                Event::Rcon { id, event } => {
                    let Some(s) = self.servers.iter_mut().find(|s| s.id == id) else {
                        continue;
                    };
                    match event {
                        RconEvent::Status(status) => {
                            s.rcon_status = status;
                        }
                        RconEvent::Output { tag, text } => match tag {
                            RconTag::Console => {
                                if !text.trim().is_empty() {
                                    s.console_add(LineKind::Response, &text, false);
                                }
                            }
                            RconTag::Silent => {
                                if !text.trim().is_empty() {
                                    s.console_add(LineKind::Response, &text, false);
                                }
                            }
                            RconTag::BanIds | RconTag::BanIps => {
                                if !text.trim().is_empty() {
                                    s.console_add(LineKind::Response, &text, false);
                                }
                                let is_ip = tag == RconTag::BanIps;
                                s.bans.retain(|b| b.is_ip != is_ip);
                                s.bans.extend(parse_ban_list(&text, is_ip));
                                s.ban_selected = None;
                            }
                            RconTag::Maps => {
                                if !text.trim().is_empty() {
                                    s.console_add(LineKind::Response, &text, false);
                                }
                                let found = parse_map_list(&text);
                                // The answer is in the console already; only an empty one needs a note.
                                if found.is_empty() && text.trim().is_empty() {
                                    s.append_console(&tr!("*** maps * returned no map names. Server answer:\n{answer}", answer = if text.trim().is_empty() {
                                            tr!("(empty)")
                                        } else {
                                            text.trim_end()
                                        }));
                                }
                                merge_maps(&mut s.maps, found);
                                // `maps *` does not list maps inside the game's VPK files, so
                                // add the stock maps of the game.
                                if let Some(i) = &s.info {
                                    let stock = stock_maps(i.real_app_id(), &i.folder);
                                    merge_maps(
                                        &mut s.maps,
                                        stock.iter().map(|m| m.to_string()).collect(),
                                    );
                                }
                            }
                            RconTag::MapCycle => {
                                if !text.trim().is_empty() {
                                    s.console_add(LineKind::Response, &text, false);
                                }
                                merge_maps(&mut s.maps, parse_map_cycle(&text));
                                s.maps_loading = false;
                                s.maps_status = if s.maps.is_empty() {
                                    tr!("No maps found. The server's answer is in the Console tab.")
                                        .into()
                                } else {
                                    tr!("{count} maps", count = s.maps.len())
                                };
                            }
                            RconTag::PlayerStatus => {
                                s.console_add(LineKind::Response, &text, true);
                                s.status_players = parse_status_players(&text);
                                if s.players_from_status || s.players.is_empty() {
                                    s.players = players_from_status(&s.status_players);
                                    s.players_from_status = !s.players.is_empty();
                                }
                                if self.settings.iddb_auto_add {
                                    for pl in &s.status_players {
                                        if self.iddb.observe(&pl.steam_id, &pl.name, true) {
                                            self.iddb_dirty = true;
                                        }
                                    }
                                }
                            }
                            RconTag::KickAllStatus => {
                                if !text.trim().is_empty() {
                                    s.console_add(LineKind::Response, &text, false);
                                }
                                let ids = parse_status_userids(&text);
                                for uid in &ids {
                                    let cmd = s.kick_cmd(*uid, tr!("Map change"));
                                    s.rcon_send(cmd, RconTag::Silent);
                                }
                                if let Some(map) = s.pending_change.take() {
                                    s.append_console(&tr!(
                                        "*** Kicked {count} players, changelevel {map}",
                                        count = ids.len(),
                                        map = map
                                    ));
                                    let cmd = s.change_level_cmd(
                                        self.settings.change_level_with_admin_plugin,
                                        &map,
                                    );
                                    s.rcon_send(cmd, RconTag::Console);
                                }
                            }
                        },
                        RconEvent::Error(msg) => {
                            if s.maps_loading {
                                s.maps_loading = false;
                                s.maps_status = tr!("Could not load maps: {msg}", msg = msg);
                            }
                            s.pending_change = None;
                            s.append_console(&format!("*** {msg}"));
                        }
                        RconEvent::Sent { command, answer } => {
                            s.console_add(LineKind::Command, &command, false);
                            if !answer.trim().is_empty() {
                                s.console_add(LineKind::Response, &answer, false);
                            }
                        }
                        RconEvent::LogStarted(Ok(target)) => {
                            let internet = s.log_target.map(|(_, i)| i).unwrap_or(false);
                            s.log_target = Some((target, internet));
                            s.log_waiting = Some(Instant::now());
                            s.append_console(&tr!(
                                "*** Server log is now sent to {target}",
                                target = target
                            ));
                            self.status_message = tr!(
                                "Receiving log of {address} on {target}",
                                address = s.address,
                                target = target
                            );
                        }
                        RconEvent::LogStarted(Err(e)) => {
                            s.log_target = None;
                            s.append_console(&tr!("*** Get Log failed: {e}", e = e));
                            self.status_message = tr!("Get Log failed: {e}", e = e);
                        }
                    }
                }
                Event::Log { from, server, line } => self.handle_log_line(from, server, line),
                Event::PortMap(result) => {
                    // Stale answer after UPnP was switched off.
                    if !self.settings.upnp {
                        continue;
                    }
                    let changed = self.port_mapping.as_ref() != Some(&result);
                    self.port_mapping = Some(result);
                    if changed && let Some(text) = self.port_mapping_status() {
                        self.status_message = text;
                    }
                }
                Event::NoLog {
                    id,
                    port,
                    http,
                    firewall,
                } => self.report_no_log(id, port, http, firewall),
                Event::Geo(result) => match result {
                    Ok(list) => {
                        for (ip, info) in list {
                            self.geo_pending.remove(&ip);
                            self.geo.insert(ip, info);
                        }
                        geo::save_cache(&self.geo);
                    }
                    Err(e) => {
                        self.geo_pending.clear(); // try again on the next round
                        self.status_message = tr!("Location lookup failed: {e}", e = e);
                    }
                },
                Event::LatestRelease(latest) => {
                    let manual = self.update_checking.take() == Some(true);
                    let outcome = crate::update::outcome(
                        latest.as_ref().map(|l| l.tag.as_str()),
                        crate::update::CURRENT,
                        &self.settings.skipped_update,
                        manual,
                    );
                    self.latest_release = latest;
                    if manual {
                        self.about_update = outcome;
                    } else if let Some(outcome) = outcome {
                        self.update_offer = Some((outcome, false));
                    }
                }
                Event::UpdateDownloaded(result) => {
                    // Also in the status bar, for when the About window was closed meanwhile.
                    self.status_message = match &result {
                        Ok(path) => tr!(
                            "Downloaded and checked (SHA-256): {file}",
                            file = path.display()
                        ),
                        Err(e) => tr!("Download failed: {e}", e = e),
                    };
                    self.update_download = Some(match result {
                        Ok(path) => UpdateDownload::Done(path),
                        Err(e) => UpdateDownload::Failed(e),
                    });
                }
            }
        }
        if went_offline {
            self.play(SoundEvent::Notification);
        }
    }

    /// A server's log has not arrived within [`LOG_WAIT`] after Get Log: check the local
    /// firewall (off the UI thread), then explain what to do.
    fn check_log_arrival(&mut self) {
        let Some(port) = self.log_port() else { return };
        for s in &mut self.servers {
            if s.log_waiting.is_some_and(|t| t.elapsed() >= LOG_WAIT) {
                s.log_waiting = None;
                worker::spawn_no_log_check(&self.notifier, s.id, port, s.log_http);
            }
        }
    }

    fn report_no_log(
        &mut self,
        id: ServerId,
        port: u16,
        http: bool,
        firewall: Option<firewall::Firewall>,
    ) {
        let forwarded = matches!(&self.port_mapping,
            Some(Ok(m)) if m.port == port && (!http || m.tcp == Some(true)));
        let Some(s) = self.server_mut(id) else { return };
        // A line may have arrived while the firewall was checked.
        if s.log_target.is_none() || s.log_waiting.is_some() || s.log_http != http {
            return;
        }
        let internet = s.log_target.is_some_and(|(_, internet)| internet);
        let mut text = if http {
            tr!(
                "No server log (HTTP, Counter-Strike 2) arrived on TCP port {port} within {secs} s.",
                port = port,
                secs = LOG_WAIT.as_secs()
            )
        } else {
            tr!(
                "No server log arrived on UDP port {port} within {secs} s.",
                port = port,
                secs = LOG_WAIT.as_secs()
            )
        };
        if internet && !forwarded {
            text.push(' ');
            text.push_str(&if http {
                tr!(
                    "Check that the router forwards TCP port {port} to this computer.",
                    port = port
                )
            } else {
                tr!(
                    "Check that the router forwards UDP port {port} to this computer.",
                    port = port
                )
            });
        }
        match firewall {
            Some(firewall::Firewall::Ufw) => {
                text.push(' ');
                text.push_str(&if http {
                    tr!(
                        "ufw is on and may block it: sudo ufw allow {port}/tcp",
                        port = port
                    )
                } else {
                    tr!(
                        "ufw is on and may block it: sudo ufw allow {port}/udp",
                        port = port
                    )
                });
            }
            Some(firewall::Firewall::FirewalldClosed) => {
                text.push(' ');
                text.push_str(&if http {
                    tr!(
                        "firewalld blocks it: sudo firewall-cmd --permanent --add-port={port}/tcp && sudo firewall-cmd --reload",
                        port = port
                    )
                } else {
                    tr!(
                        "firewalld blocks it: sudo firewall-cmd --permanent --add-port={port}/udp && sudo firewall-cmd --reload",
                        port = port
                    )
                });
            }
            None if cfg!(windows) => {
                text.push(' ');
                text.push_str(tr!(
                    "Windows Firewall: allow openHLSW for incoming connections."
                ));
            }
            None => {}
        }
        s.append_console(&format!("*** {text}"));
        self.status_message = text;
    }

    fn tick(&mut self, ctx: &egui::Context) {
        self.check_log_arrival();
        self.update_mcp();
        if let Some(rx) = &self.lan_search
            && let Ok(result) = rx.try_recv()
        {
            self.lan_search = None;
            match result {
                Ok(found) => {
                    let saved: Vec<SavedServer> = found
                        .iter()
                        .map(|a| SavedServer {
                            address: a.to_string(),
                            ..Default::default()
                        })
                        .collect();
                    let added = self.add_saved_servers(&saved, false);
                    self.status_message = tr!(
                        "LAN search: {count} servers found, {added} added",
                        count = found.len(),
                        added = added
                    );
                    if added > 0 {
                        self.last_list_refresh = None;
                        self.save_config();
                    }
                }
                Err(e) => self.status_message = tr!("LAN search failed: {e}", e = e),
            }
        }
        if self.iddb_dirty && self.iddb_saved.elapsed() >= Duration::from_secs(10) {
            self.save_iddb();
        }
        if self.paused_for_game {
            if ctx.input(|i| i.viewport().minimized) == Some(true) {
                return; // OnConnect::MinimizeNoTraffic
            }
            self.paused_for_game = false;
        }
        let interval = Duration::from_secs_f32(self.settings.refresh_interval);
        let due = match self.last_list_refresh {
            None => true,
            Some(t) => t.elapsed() >= interval,
        };
        if due {
            if self.last_list_refresh.is_none() || self.settings.auto_refresh {
                self.refresh_all(false);
            } else if let Some(id) = self.selected
                && self.server(id).is_some_and(|s| s.auto_update_status)
            {
                self.refresh(id, false);
                self.last_list_refresh = Some(Instant::now());
            }
        }

        self.lookup_locations();
        self.poll_player_status(ctx);

        // "Connecting...": join as soon as the full server has a free slot.
        if let Some((id, _)) = self.waiting {
            match self.server(id) {
                None => self.waiting = None,
                Some(s) => {
                    let free = s
                        .info
                        .as_ref()
                        .is_some_and(|i| i.max_players == 0 || s.humans() < i.max_players);
                    if free && !s.is_offline() {
                        self.waiting = None;
                        self.play(SoundEvent::Notification);
                        self.connect(id, ctx);
                    } else if due && !self.settings.auto_refresh {
                        self.refresh(id, false);
                    }
                }
            }
        }

        let elapsed = self.traffic.at.elapsed();
        if elapsed >= Duration::from_secs(1) {
            let now = openhlsw::stats::totals();
            let secs = elapsed.as_secs_f64();
            self.traffic.rate = (
                ((now.0 - self.traffic.last.0) as f64 / secs) as u64,
                ((now.1 - self.traffic.last.1) as f64 / secs) as u64,
            );
            self.traffic.last = now;
            self.traffic.at = Instant::now();
        }
    }

    /// Remembers position and normal size of the main window (not maximized, fullscreen
    /// or minimized) and whether it is maximized, for "Restore" and the next start; saved
    /// once it has not changed for a second.
    fn track_main_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        // Without the text size zoom: `main` divides by it again (eframe applies the zoom
        // it remembers to the start size), so changing the text size keeps the window size.
        let zoom = ctx.zoom_factor();
        let ppp = ctx.pixels_per_point();
        let (size, pos, scale, maximized, fullscreen, time) = ctx.input(|i| {
            let v = i.viewport();
            (
                i.viewport_rect().size() * zoom,
                // Physical pixels; none while minimized and on Wayland.
                v.outer_rect.map(|r| r.min * ppp),
                v.native_pixels_per_point,
                v.maximized,
                v.fullscreen == Some(true),
                i.time,
            )
        });
        if let Some(maximized) = maximized {
            self.layout_maximized = maximized;
        }
        // X11 window managers ignore the maximize request of the still hidden window at
        // the start, so ask again once it is shown.
        if self.maximize_at_start && ctx.cumulative_frame_nr() >= 2 {
            self.maximize_at_start = false;
            if self.settings.view.window_maximized && maximized == Some(false) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
            }
        }
        // Right after the start some systems maximize the window a few frames late.
        let Some(maximized) = maximized.filter(|_| !fullscreen && time > 2.0) else {
            return;
        };
        let view = &mut self.settings.view;
        let mut changed = view.window_maximized != maximized;
        view.window_maximized = maximized;
        let [min_w, min_h] = crate::settings::MIN_WINDOW_SIZE;
        if !maximized && size.x >= min_w - 1.0 && size.y >= min_h - 1.0 {
            let size = [size.x.round(), size.y.round()];
            changed |= view.window_size != size;
            view.window_size = size;
            if let (Some(pos), Some(scale)) = (pos, scale) {
                let pos = Some([pos.x.round(), pos.y.round()]);
                changed |= view.window_pos != pos || view.window_scale != scale;
                view.window_pos = pos;
                view.window_scale = scale;
            }
        }
        if changed {
            self.window_changed_at = Some(Instant::now());
        }
        if let Some(at) = self.window_changed_at {
            if at.elapsed() >= Duration::from_secs(1) {
                self.window_changed_at = None;
                actions.push(Action::SaveConfig);
            } else {
                ctx.request_repaint_after(Duration::from_millis(1100));
            }
        }
    }

    fn list_state(&self) -> config::ListState {
        let tab = TABS.iter().find(|t| t.1 == Some(self.tab)).map(|t| t.0);
        config::ListState {
            server_sort: Some((col_key(self.sort.0).into(), self.sort.1)),
            player_sort: Some((self.player_sort.0.into(), self.player_sort.1)),
            rule_sort: Some(self.rule_sort),
            tab: tab.map(Into::into),
            column_widths: merge_column_widths(
                &self.saved_list_state.column_widths,
                &self.column_widths,
            ),
        }
    }

    fn save_config(&mut self) {
        let config = Config {
            servers: Self::saved_servers(&self.servers),
            list_name: self.list_name.clone(),
            other_lists: self.other_lists.clone(),
            connect_log: self.connect_log.clone(),
            console_history: config::history_to_save(&self.history),
            selected: self
                .selected
                .and_then(|id| self.server(id))
                .map(|s| s.address.to_string()),
            list_state: self.list_state(),
            hide_rcon_password: self.legacy_hide_password,
            auto_update_status: self.legacy_auto_update_status,
            settings: self.settings.clone(),
        };
        self.saved_list_state = config.list_state.clone();
        if let Err(e) = config::save(&config) {
            self.status_message = tr!("Could not save settings: {e}", e = e);
        }
    }

    fn apply(&mut self, action: Action, ctx: &egui::Context) {
        let action_name = match &action {
            Action::MoveToList(..) => "move",
            _ => "",
        };
        match action {
            Action::Select(id) => {
                if self.editable_draft().is_some_and(|d| d != id) {
                    self.address_edit = None;
                    self.drop_editable_draft();
                }
                if let Some(s) = self.server(id) {
                    if let Some(g) = s.game {
                        self.add_game = Some(g);
                    } else if let Some(info) = &s.info {
                        self.add_game = add_game_of(info);
                    }
                }
                if self.selected != Some(id) {
                    self.selected = Some(id);
                    self.console_io.history_pos = None;
                    self.refresh(id, true);
                    self.save_config();
                }
            }
            Action::AddressEdited => {
                // A new entry starts at "Auto detect", unless the game was picked by hand.
                if self.editable_draft().is_none()
                    && same_game(self.add_game, self.add_game_detected)
                {
                    self.add_game = None;
                }
                self.address_edit = Some(Instant::now());
                ctx.request_repaint_after(ADDRESS_PAUSE);
            }
            Action::Add => {
                self.address_edit = None;
                let input = self.address_input.trim().to_string();
                if input.is_empty() {
                    self.status_message =
                        tr!("Enter the address of the server (IP:port or host:port)").into();
                    return;
                }
                // Problems are shown in a message box (the status bar is easy to miss).
                let Some(address) = self.typed_address(&input) else {
                    let text = tr!("Invalid address: {input}", input = input);
                    self.status_message = text.clone();
                    self.dialog = Some(Dialog::Message(tr!("Add").into(), text));
                    return;
                };
                // Typed on after the entry was made (Enter before the pause): no stale entry.
                if self
                    .editable_draft()
                    .and_then(|id| self.server(id))
                    .is_some_and(|s| s.address != address)
                {
                    self.drop_editable_draft();
                }
                // Each server list has its own servers: the same server can be in several lists.
                if let Some(existing) = self.servers.iter_mut().find(|s| s.address == address) {
                    let id = existing.id;
                    if existing.draft {
                        // The entry made while typing is kept from now on.
                        existing.draft = false;
                        self.draft_id = None;
                        self.status_message = tr!("Added {address}", address = address);
                    } else {
                        self.status_message =
                            tr!("{address} is already in the list", address = address);
                    }
                    self.apply(Action::Select(id), ctx);
                    self.save_config();
                } else {
                    self.status_message = tr!("Added {address}", address = address);
                    let id = self.new_server(address);
                    self.apply(Action::Select(id), ctx);
                    self.save_config();
                }
                // Show the (new or existing) server: scroll the list to it. The address field
                // and the game show that server (see `sync_address_input`, `Select`).
                self.scroll_to_selected = true;
            }
            Action::AddFromWizard(draft) => {
                let count = self.servers.len();
                self.address_input = draft.address_input();
                self.add_game = draft.game;
                self.apply(Action::Add, ctx);
                // Only a new server takes the wizard's settings; an existing one is just selected.
                if self.servers.len() > count
                    && let Some(id) = self.selected
                    && let Some(s) = self.server_mut(id)
                {
                    s.comment = draft.comment.trim().to_string();
                    s.params = draft.params.trim().to_string();
                    if s.supports_rcon() {
                        s.rcon_password = draft.rcon_password;
                        s.save_password = draft.save_password;
                        s.hide_password = draft.hide_password;
                        s.auto_update_status = draft.auto_update_status;
                        s.status_interval = draft.status_interval;
                        // Typing alone never logs in; like the Rcon Config field.
                    }
                    self.save_config();
                }
            }
            Action::Refresh(id) => self.refresh(id, true),
            Action::RefreshAll => self.refresh_all(true),
            Action::Remove(id) => {
                if self.server(id).is_some() {
                    self.dialog = Some(Dialog::Confirm(Confirm::DeleteServer(id)));
                }
            }
            Action::RemoveConfirmed(id) => {
                let Some(idx) = self.index_of(id) else { return };
                let removed = self.servers.remove(idx);
                self.status_message = tr!("Removed {address}", address = removed.address);
                if self.selected == Some(id) {
                    self.selected = self
                        .servers
                        .get(idx.min(self.servers.len().saturating_sub(1)))
                        .map(|s| s.id);
                }
                // The game choice belonged to the removed server: back to "Auto detect".
                self.add_game = None;
                self.save_config();
            }
            Action::Connect(id) => self.request_connect(id, false, ctx),
            Action::ConnectAnyway(id) => self.request_connect(id, true, ctx),
            Action::ConnectNow(id) => {
                self.waiting = None;
                self.connect(id, ctx);
            }
            Action::CancelWait => self.waiting = None,
            Action::FindNext => {
                let results = self.find_results();
                if let Some(find) = &mut self.find
                    && !results.is_empty()
                {
                    let next = find.pos.map_or(0, |p| (p + 1) % results.len());
                    find.pos = Some(next);
                    let (id, _) = results[next];
                    match find.kind {
                        FindKind::Player => self.player_filter = find.text.clone(),
                        FindKind::Rule => self.rules_filter = find.text.clone(),
                    }
                    self.apply(Action::Select(id), ctx);
                }
            }
            Action::CopyText(text) => {
                let lines = text.lines().count();
                self.status_message = if lines > 1 {
                    tr!("Copied {lines} lines", lines = lines)
                } else {
                    tr!("Copied {text}", text = text)
                };
                ctx.copy_text(text);
            }
            Action::OpenUrl(url) => {
                self.status_message = match open_url(&url) {
                    Ok(()) => tr!("Opened {url}", url = url),
                    Err(e) => tr!("Could not open {url}: {e}", url = url, e = e),
                };
            }
            Action::NewList(name) => {
                let name = name.trim().to_string();
                if name.is_empty() || self.list_names().contains(&name) {
                    self.status_message =
                        tr!("A server list named \"{name}\" already exists", name = name);
                    return;
                }
                let current = SavedList {
                    name: std::mem::replace(&mut self.list_name, name),
                    servers: Self::saved_servers(&self.servers),
                };
                self.other_lists.push(current);
                self.servers.clear();
                self.selected = None;
                self.list_order.clear();
                self.status_message = tr!(
                    "Created server list {list_name}",
                    list_name = self.list_name
                );
                self.save_config();
            }
            Action::OpenList(name) => self.switch_list(&name, true),
            Action::DeleteList => {
                let next = self.list_names().into_iter().find(|n| *n != self.list_name);
                match next {
                    Some(next) => {
                        let old = self.list_name.clone();
                        self.switch_list(&next, false);
                        self.status_message = tr!("Deleted server list {old}", old = old);
                    }
                    None => {
                        self.status_message = tr!("The last server list cannot be deleted").into()
                    }
                }
            }
            Action::RenameList(name) => {
                let name = name.trim().to_string();
                if !name.is_empty() && !self.other_lists.iter().any(|l| l.name == name) {
                    self.list_name = name;
                    self.save_config();
                }
            }
            Action::ClearGeoCache => {
                self.geo.clear();
                self.geo_pending.clear();
                geo::save_cache(&self.geo);
                self.status_message = tr!("Location and provider cache cleared").into();
            }
            Action::ResetAllPings => {
                for s in &mut self.servers {
                    s.ping_history.clear();
                }
            }
            Action::ImportSteamFavorites => {
                let mut files = discover::steam_history_files();
                if files.is_empty() {
                    let Some(path) = rfd::FileDialog::new()
                        .set_title(tr!("Import Steam Favorites"))
                        .set_file_name("serverbrowser_hist.vdf")
                        .add_filter("serverbrowser_hist.vdf", &["vdf"])
                        .pick_file()
                    else {
                        return;
                    };
                    files.push(path);
                }
                let mut servers = Vec::new();
                for f in &files {
                    match discover::read_server_browser(f) {
                        Ok(list) => servers.extend(list.into_iter().filter(|s| s.favorite)),
                        Err(e) => {
                            self.status_message =
                                tr!("Could not read {path}: {e}", path = f.display(), e = e);
                            return;
                        }
                    }
                }
                let saved: Vec<SavedServer> = servers
                    .iter()
                    .map(|s| SavedServer {
                        address: s.address.clone(),
                        comment: s.name.clone(),
                        ..Default::default()
                    })
                    .collect();
                let added = self.add_saved_servers(&saved, false);
                self.status_message = tr!(
                    "Imported {added} of {count} Steam favorites",
                    added = added,
                    count = saved.len()
                );
                if added > 0 {
                    self.last_list_refresh = None;
                    self.save_config();
                }
            }
            Action::LanSearch => {
                if self.lan_search.is_some() {
                    return;
                }
                let (tx, rx) = std::sync::mpsc::channel();
                let ctx = ctx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(discover::lan_search(Duration::from_millis(1500)));
                    ctx.request_repaint();
                });
                self.lan_search = Some(rx);
                self.status_message = tr!("Searching the LAN for servers…").into();
            }
            Action::PickImportFile => {
                let mut draft = ImportDraft::default();
                if let Some(path) = rfd::FileDialog::new()
                    .set_title(tr!("Import server list"))
                    .add_filter(tr!("Server list"), &["json", "csv", "txt", "cfg"])
                    .add_filter(tr!("All files"), &["*"])
                    .pick_file()
                {
                    let csv = path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("csv"));
                    match read_import_file(&path).and_then(|text| server_io::import(&text, csv)) {
                        Ok(data) => {
                            draft.file = Some(ImportFile {
                                path: path.display().to_string(),
                                fields: data.fields.iter().map(|f| (*f, true)).collect(),
                                as_lists: false,
                                overwrite: false,
                                data,
                            })
                        }
                        Err(e) => {
                            draft.error = Some(tr!(
                                "Could not read {path}: {e}",
                                path = path.display(),
                                e = e
                            ))
                        }
                    }
                }
                self.dialog = Some(Dialog::ImportServers(Box::new(draft)));
            }
            Action::ImportServers(file) => {
                let fields = chosen(&file.fields);
                let (mut added, mut updated) = (0, 0);
                for (name, servers) in file.data.filtered(&fields) {
                    let target = name.filter(|n| file.as_lists && *n != self.list_name);
                    let (a, u) = match target {
                        Some(name) => {
                            let pos = match self.other_lists.iter().position(|l| l.name == name) {
                                Some(pos) => pos,
                                None => {
                                    self.other_lists.push(SavedList {
                                        name,
                                        servers: Vec::new(),
                                    });
                                    self.other_lists.len() - 1
                                }
                            };
                            server_io::merge_into(
                                &mut self.other_lists[pos].servers,
                                &servers,
                                file.overwrite,
                            )
                        }
                        None => {
                            let u = if file.overwrite {
                                self.update_servers(&servers)
                            } else {
                                0
                            };
                            (self.add_saved_servers(&servers, false), u)
                        }
                    };
                    added += a;
                    updated += u;
                }
                let mut text = tr!(
                    "{added} servers added, {updated} updated.",
                    added = added,
                    updated = updated
                );
                let skipped = file.data.server_count().saturating_sub(added + updated);
                if skipped > 0 {
                    text += "\n";
                    text += &tr!(
                        "{n} servers were already in the list and left unchanged.",
                        n = skipped
                    );
                }
                if !file.data.skipped.is_empty() {
                    text += "\n";
                    text += &tr!(
                        "{n} entries of the file could not be read.",
                        n = file.data.skipped.len()
                    );
                }
                self.dialog = Some(Dialog::Message(tr!("Import").into(), text));
                self.last_list_refresh = None;
                self.save_config();
            }
            Action::ExportServers(draft) => {
                let fields = chosen(&draft.fields);
                let mut lists = vec![SavedList {
                    name: self.list_name.clone(),
                    servers: Self::saved_servers(&self.servers),
                }];
                {
                    // Entries of an old config take the old global RCON options.
                    let (hide, auto) = rcon_fallback(
                        true,
                        self.legacy_hide_password,
                        self.legacy_auto_update_status,
                    );
                    lists.extend(self.other_lists.iter().map(|l| {
                        SavedList {
                            name: l.name.clone(),
                            servers: l
                                .servers
                                .iter()
                                .map(|s| {
                                    let (h, a, i) = rcon_options(s, hide, auto);
                                    SavedServer {
                                        hide_rcon_password: Some(h),
                                        auto_update_status: Some(a),
                                        status_interval: Some(i),
                                        ..s.clone()
                                    }
                                })
                                .collect(),
                        }
                    }));
                }
                if let Some(name) = &draft.list {
                    lists.retain(|l| l.name == *name);
                }
                let (ext, filter) = if draft.csv {
                    ("csv", tr!("CSV (semicolon separated)"))
                } else {
                    ("json", tr!("openHLSW JSON"))
                };
                let name = draft.list.clone().unwrap_or_else(|| "openHLSW".into());
                let Some(path) = rfd::FileDialog::new()
                    .set_title(tr!("Export server list"))
                    .set_file_name(format!("{name}.{ext}"))
                    .add_filter(filter, &[ext])
                    .save_file()
                else {
                    // Back to the wizard.
                    self.dialog = Some(Dialog::ExportServers(draft));
                    return;
                };
                let content = if draft.csv {
                    server_io::export_csv(&lists, &fields)
                } else {
                    server_io::export_json(&lists, &fields)
                };
                let count: usize = lists.iter().map(|l| l.servers.len()).sum();
                self.status_message =
                    match write_export(&path, &content, fields.contains(&Field::RconPassword)) {
                        Ok(()) => tr!(
                            "Exported {count} servers to {path}",
                            count = count,
                            path = path.display()
                        ),
                        Err(e) => {
                            tr!("Could not write {path}: {e}", path = path.display(), e = e)
                        }
                    };
            }
            Action::MultiInsert(text) => {
                let saved = parse_server_list_file(&text);
                let added = self.add_saved_servers(&saved, false);
                self.status_message = tr!("Added {added} servers", added = added);
                self.last_list_refresh = None;
                self.save_config();
            }
            Action::MoveToList(id, target) | Action::CopyToList(id, target) => {
                let moving = matches!(action_name, "move");
                let Some(s) = self.server(id) else { return };
                let saved = Self::saved_server(s);
                let Some(list) = self.other_lists.iter_mut().find(|l| l.name == target) else {
                    return;
                };
                if !list.servers.iter().any(|x| x.address == saved.address) {
                    list.servers.push(saved);
                }
                if moving {
                    self.servers.retain(|s| s.id != id);
                    if self.selected == Some(id) {
                        self.selected = self.servers.first().map(|s| s.id);
                    }
                    self.status_message = tr!("Moved server to {target}", target = target);
                } else {
                    self.status_message = tr!("Copied server to {target}", target = target);
                }
                self.save_config();
            }
            Action::FocusSearch => {
                self.settings.view.filter = true;
                if let Some(search) = self.search_id {
                    ctx.memory_mut(|m| m.request_focus(search));
                }
            }
            Action::OpenDialog(dialog) => self.dialog = Some(dialog),
            Action::ApplyServerProps(id, draft) => {
                let address = ServerAddress::parse(&draft.address);
                if let Some(s) = self.server_mut(id) {
                    s.comment = draft.comment.trim().to_string();
                    s.params = draft.params.trim().to_string();
                    s.save_password = draft.save_password;
                    if s.rcon_password != draft.rcon_password {
                        s.rcon_password = draft.rcon_password;
                        s.rcon_status = RconStatus::Unknown;
                        s.use_typed_rcon_password();
                    }
                    if let Some(address) = address
                        && address != s.address
                    {
                        s.address = address;
                        s.info = None;
                        s.resolved = None;
                        s.last_ip = None;
                        s.challenge = None;
                        s.ping_history.clear();
                        s.state = QueryState::Unknown;
                        s.use_typed_rcon_password();
                    }
                }
                self.refresh(id, true);
                self.save_config();
            }
            Action::ResetPing(id) => {
                if let Some(s) = self.server_mut(id) {
                    s.ping_history.clear();
                    if let Some(p) = s.ping {
                        s.ping_history.push_back(Some(p));
                    }
                }
            }
            Action::RconStatus(id) => {
                if let Some(s) = self.server_mut(id) {
                    s.use_typed_rcon_password();
                    s.rcon_send("status", RconTag::Console);
                }
                self.tab = Tab::Console;
                self.settings.view.rcon_section = true;
            }
            Action::TraceRoute(id) => {
                if let Some(s) = self.server(id) {
                    let host = s
                        .resolved
                        .map(|a| a.ip().to_string())
                        .unwrap_or_else(|| s.address.host.clone());
                    let mut t = crate::trace::TraceRoute::new(host);
                    t.start(ctx);
                    self.trace = Some(t);
                }
            }
            Action::Minimize { no_traffic } => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                self.paused_for_game = no_traffic;
            }
            Action::OpenAppData => {
                if let Some(dir) = config::path().and_then(|p| p.parent().map(|d| d.to_path_buf()))
                {
                    let _ = std::fs::create_dir_all(&dir);
                    if let Err(e) = open_url(&dir.display().to_string()) {
                        self.status_message =
                            tr!("Could not open {dir}: {e}", dir = dir.display(), e = e);
                    }
                }
            }
            Action::EditComment(id) => {
                if let Some(s) = self.server(id) {
                    self.editing_comment = Some((id, s.comment.clone()));
                }
            }
            Action::RconTest(id) => {
                if let Some(s) = self.server_mut(id) {
                    s.use_typed_rcon_password();
                    s.rcon.send(RconRequest::Test);
                    // Fetch the player details as soon as the login works. Not on every
                    // login: a command that logs in itself (the periodic `status`) would
                    // otherwise be followed by a second `status` right away.
                    s.last_status = None;
                }
            }
            Action::RconDisconnect(id) => {
                if let Some(s) = self.server(id) {
                    s.rcon.send(RconRequest::Disconnect);
                }
            }
            Action::SendConsole(id) => {
                let command = self.console_io.console_input.trim().to_string();
                if command.is_empty() {
                    return;
                }
                if self.history.last() != Some(&command) {
                    self.history.push(command.clone());
                    // Commands that may carry a secret stay in this session's history only.
                    if !config::is_secret_command(&command) {
                        self.save_config();
                    }
                }
                self.console_io.history_pos = None;
                self.console_io.console_input.clear();
                if let Some(s) = self.server_mut(id) {
                    s.use_typed_rcon_password();
                    s.rcon_send(command, RconTag::Console);
                }
            }
            Action::ClearConsole(id) => {
                if let Some(s) = self.server_mut(id) {
                    s.console.clear();
                }
            }
            Action::ClearChat(id) => {
                if let Some(s) = self.server_mut(id) {
                    s.chat.clear();
                }
            }
            Action::ToggleConsoleWindow => self.console_window = !self.console_window,
            Action::SwitchTab(tab) => {
                self.tab = tab;
                // Load ban list / map list the first time the tab is opened.
                if let Some(s) = self.selected.and_then(|id| self.server(id))
                    && !s.rcon_password.is_empty()
                {
                    match tab {
                        Tab::BanList if s.bans.is_empty() => {
                            self.apply(Action::FetchBans(s.id), ctx)
                        }
                        Tab::ChangeLevel if s.maps.is_empty() && !s.maps_loading => {
                            self.apply(Action::FetchMaps(s.id), ctx)
                        }
                        _ => {}
                    }
                }
            }
            Action::BanCommand(id, cmd) => {
                if let Some(s) = self.server_mut(id) {
                    s.use_typed_rcon_password();
                    for c in cmd.split(';') {
                        s.rcon_send(c, RconTag::Console);
                    }
                }
                self.apply(Action::FetchBans(id), ctx);
            }
            Action::FetchBans(id) => {
                // Shown in the console like in HLSW, so the raw server answer can be checked.
                if let Some(s) = self.server_mut(id) {
                    s.use_typed_rcon_password();
                    s.rcon_send("listid", RconTag::BanIds);
                    s.rcon_send("listip", RconTag::BanIps);
                }
            }
            Action::FetchMaps(id) => {
                if let Some(s) = self.server_mut(id) {
                    if s.rcon_password.is_empty() {
                        s.maps_status = tr!("No RCON password set (Rcon Config tab).").into();
                        return;
                    }
                    s.maps.clear();
                    s.maps_loading = true;
                    s.maps_status = tr!("Loading maps…").into();
                    s.use_typed_rcon_password();
                    s.rcon_send("maps *", RconTag::Maps);
                    s.rcon_send("listmaps", RconTag::MapCycle);
                }
            }
            Action::Unban(id) => {
                if let Some(s) = self.server_mut(id)
                    && let Some(ban) = s.ban_selected.and_then(|i| s.bans.get(i)).cloned()
                {
                    let (remove, write) = if ban.is_ip {
                        ("removeip", "writeip")
                    } else {
                        ("removeid", "writeid")
                    };
                    s.use_typed_rcon_password();
                    s.rcon_send(format!("{remove} {}", ban.ident), RconTag::Console);
                    s.rcon_send(write, RconTag::Silent);
                    self.apply(Action::FetchBans(id), ctx);
                }
            }
            Action::OpenIdDb(id) => {
                let ed = self.iddb_editor.get_or_insert_with(IdDbEditor::default);
                if let Some(id) = id {
                    ed.select(&self.iddb, &id);
                }
            }
            Action::IdDbSetKind { id, name, kind } => {
                let Some(key) = iddb::normalize(&id) else {
                    return;
                };
                let e = self.iddb.entries.entry(key.clone()).or_default();
                e.auto = false;
                if !e.names.contains(&name) && !name.trim().is_empty() {
                    e.names.push(name);
                }
                match kind {
                    Some(k) => e.kind = k,
                    None => self.apply(Action::OpenIdDb(Some(key)), ctx),
                }
                self.save_iddb();
            }
            Action::IdDbImport => {
                let Some(path) = rfd::FileDialog::new()
                    .set_title(tr!("Import banned.cfg"))
                    .add_filter("banned.cfg", &["cfg", "txt"])
                    .add_filter(tr!("All files"), &["*"])
                    .pick_file()
                else {
                    return;
                };
                let msg = match std::fs::read_to_string(&path) {
                    Ok(text) => {
                        let n = self.iddb.import_banned_cfg(&text);
                        self.save_iddb();
                        tr!("Imported {count} banned IDs", count = n)
                    }
                    Err(e) => tr!("Could not read {path}: {e}", path = path.display(), e = e),
                };
                if let Some(ed) = &mut self.iddb_editor {
                    ed.message = msg.clone();
                }
                self.status_message = msg;
            }
            Action::IdDbExport => {
                let Some(path) = rfd::FileDialog::new()
                    .set_title(tr!("Export banned.cfg"))
                    .set_file_name("banned.cfg")
                    .add_filter("banned.cfg", &["cfg"])
                    .save_file()
                else {
                    return;
                };
                let msg = match std::fs::write(&path, self.iddb.export_banned_cfg()) {
                    Ok(()) => tr!(
                        "Exported {count} banned IDs to {path}",
                        count = self.iddb.banned().count(),
                        path = path.display()
                    ),
                    Err(e) => tr!("Could not write {path}: {e}", path = path.display(), e = e),
                };
                if let Some(ed) = &mut self.iddb_editor {
                    ed.message = msg.clone();
                }
                self.status_message = msg;
            }
            Action::BansToIdDb(id) => {
                let Some(s) = self.servers.iter().find(|s| s.id == id) else {
                    return;
                };
                let mut count = 0;
                for b in s.bans.iter().filter(|b| !b.is_ip) {
                    if let Some(key) = iddb::normalize(&b.ident) {
                        let e = self.iddb.entries.entry(key).or_default();
                        if !e.banned {
                            e.banned = true;
                            count += 1;
                        }
                    }
                }
                self.save_iddb();
                self.status_message = tr!(
                    "Added {count} bans to the Global ID Database",
                    count = count
                );
            }
            Action::BansFromIdDb(id) => {
                let ids: Vec<String> = self.iddb.banned().map(str::to_string).collect();
                if let Some(s) = self.server_mut(id) {
                    s.use_typed_rcon_password();
                    for i in &ids {
                        s.rcon_send(format!("banid 0 {i}"), RconTag::Silent);
                    }
                    s.rcon_send("writeid", RconTag::Silent);
                    self.status_message = tr!(
                        "Banned {count} IDs from the Global ID Database",
                        count = ids.len()
                    );
                    self.apply(Action::FetchBans(id), ctx);
                }
            }
            Action::AddBan { id, ip } => {
                let ident = self.ban_input.trim().to_string();
                if ident.is_empty() {
                    return;
                }
                let minutes = self.ban_minutes;
                if let Some(s) = self.server_mut(id) {
                    let (add, write) = if ip {
                        ("addip", "writeip")
                    } else {
                        ("banid", "writeid")
                    };
                    s.use_typed_rcon_password();
                    s.rcon_send(format!("{add} {minutes} {ident}"), RconTag::Console);
                    s.rcon_send(write, RconTag::Silent);
                    self.ban_input.clear();
                    self.apply(Action::FetchBans(id), ctx);
                }
            }
            Action::ChangeLevel(id, map) => {
                self.dialog = Some(Dialog::Confirm(Confirm::ChangeLevel(id, map)));
            }
            Action::ChangeLevelConfirmed(id, map) => {
                let kick_all = self.settings.kick_all_on_map_change;
                let with_admin_plugin = self.settings.change_level_with_admin_plugin;
                if let Some(s) = self.server_mut(id) {
                    if s.rcon_password.is_empty() {
                        s.maps_status = tr!("No RCON password set (Rcon Config tab).").into();
                        return;
                    }
                    s.use_typed_rcon_password();
                    if kick_all {
                        // Kick everybody (userids from `status`), then change the level.
                        s.pending_change = Some(map.clone());
                        s.rcon_send("status", RconTag::KickAllStatus);
                    } else {
                        let cmd = s.change_level_cmd(with_admin_plugin, &map);
                        s.rcon_send(cmd, RconTag::Console);
                    }
                    s.maps_status = tr!("Changing level to {map}…", map = map);
                    self.status_message = tr!("Changing level to {map}", map = map);
                }
            }
            Action::Say(id) => {
                let text = self.console_io.chat_input.trim().replace('"', "'");
                if text.is_empty() {
                    return;
                }
                self.console_io.chat_input.clear();
                if let Some(s) = self.server_mut(id) {
                    // Show the message right away: the server log may not reach us (no Get
                    // Log, firewall, NAT). If it does, its echo only confirms this line.
                    s.chat.push(ChatLine {
                        time: jiff::ZonedDateTime::now().datetime(),
                        name: "Console".into(),
                        team: String::new(),
                        team_only: false,
                        text: text.clone(),
                        own: true,
                    });
                    if s.chat.len() > CHAT_MAX_LINES {
                        s.chat.remove(0);
                    }
                    s.use_typed_rcon_password();
                    s.rcon_send(format!("say {text}"), RconTag::Silent);
                }
                self.play(SoundEvent::SendingMessage);
            }
            Action::StartLog { id, internet } => {
                let port = match self.ensure_log_listener() {
                    Ok(port) => port,
                    Err(e) => {
                        self.status_message = e;
                        return;
                    }
                };
                // Asks the router again if the last forwarding failed (e.g. UPnP was off).
                self.update_port_mapping();
                let public_ip = self.public_ip();
                let cs2 = self.server(id).is_some_and(Server::is_cs2);
                let http_path = match self.log_http_path(id, cs2) {
                    Ok(path) => path,
                    Err(e) => {
                        if let Some(s) = self.server_mut(id) {
                            s.append_console(&format!("*** {e}"));
                        }
                        self.status_message = e;
                        return;
                    }
                };
                if let Some(s) = self.server_mut(id) {
                    s.log_target = Some((SocketAddr::from(([0, 0, 0, 0], port)), internet));
                    s.log_http = http_path.is_some();
                    s.use_typed_rcon_password();
                    s.rcon.send(RconRequest::StartLog {
                        internet,
                        port,
                        public_ip,
                        http_path,
                    });
                    self.status_message = tr!("Requesting log of {address}…", address = s.address);
                }
            }
            Action::KickPlayer(id, userid) => {
                if let Some(s) = self.server_mut(id) {
                    let cmd = s.kick_cmd(userid, tr!("Kicked by admin"));
                    s.use_typed_rcon_password();
                    s.rcon_send(cmd, RconTag::Console);
                    s.last_status = None;
                }
            }
            Action::KickAndConnect(id, userid) => {
                self.apply(Action::KickPlayer(id, userid), ctx);
                self.apply(Action::Connect(id), ctx);
            }
            Action::BanPlayer {
                id,
                userid,
                target,
                ip,
                kick,
                minutes,
            } => {
                if let Some(s) = self.server_mut(id) {
                    s.use_typed_rcon_password();
                    let mut cmds = Vec::new();
                    if ip {
                        cmds.push(format!("addip {minutes} {target}"));
                        if kick {
                            cmds.push(s.kick_cmd(userid, tr!("Banned by admin")));
                        }
                    } else {
                        // banid with the Steam ID keeps working after the player left.
                        let target = if target.starts_with("STEAM_") || target.starts_with("[U:") {
                            target
                        } else {
                            userid.to_string()
                        };
                        cmds.push(if kick {
                            format!("banid {minutes} {target} kick")
                        } else {
                            format!("banid {minutes} {target}")
                        });
                    }
                    for cmd in cmds {
                        s.rcon_send(cmd, RconTag::Console);
                    }
                    s.rcon_send(if ip { "writeip" } else { "writeid" }, RconTag::Silent);
                    s.last_status = None;
                    s.bans.clear(); // reload the ban list next time
                }
            }
            Action::MoveServer(id, delta) => {
                if let Some(i) = self.index_of(id) {
                    let j =
                        (i as i64 + delta as i64).clamp(0, self.servers.len() as i64 - 1) as usize;
                    if i != j {
                        let s = self.servers.remove(i);
                        self.servers.insert(j, s);
                        self.save_config();
                    }
                }
            }
            Action::SetServerId(id, n) => {
                if let Some(i) = self.index_of(id) {
                    let j = n.clamp(1, self.servers.len()) - 1;
                    let s = self.servers.remove(i);
                    self.servers.insert(j, s);
                    self.save_config();
                }
            }
            Action::RenumberServers => {
                let order = self.list_order.clone();
                self.servers.sort_by_key(|s| {
                    order
                        .iter()
                        .position(|id| *id == s.id)
                        .unwrap_or(usize::MAX)
                });
                self.save_config();
                self.status_message = tr!("Server IDs set to the current sequence").into();
            }
            Action::ToggleColumn { players, title } => {
                let v = &mut self.settings.view;
                if !players && title == "Comment" {
                    v.comment = !v.comment;
                } else {
                    // Server list: list of hidden columns; players: list of shown columns.
                    let list = if players {
                        &mut v.player_columns
                    } else {
                        &mut v.hidden_server_columns
                    };
                    if let Some(i) = list.iter().position(|h| *h == title) {
                        list.remove(i);
                    } else {
                        list.push(title);
                    }
                }
                self.save_config();
            }
            Action::SetCvar(id, key, value) => {
                if let Some(s) = self.server_mut(id) {
                    let cmd = format!("{key} \"{}\"", value.replace('"', "'"));
                    s.use_typed_rcon_password();
                    s.rcon_send(cmd, RconTag::Console);
                    s.last_rules = None; // show the new value soon
                }
            }
            Action::SetTheme(theme) => {
                if self.settings.theme != theme {
                    self.settings.theme = theme;
                    theme::apply(ctx, theme);
                    self.save_config();
                }
            }
            Action::OpenSettings(tab) => {
                self.settings_dialog = Some(SettingsDialog::new(&self.settings, tab))
            }
            Action::ApplySettings(new) => {
                let mut new = *new;
                new.refresh_interval =
                    sanitize_interval(new.refresh_interval, new.max_queries_per_sec);
                if new.theme != self.settings.theme {
                    theme::apply(ctx, new.theme);
                }
                if new.text_size != self.settings.text_size {
                    ctx.set_zoom_factor(new.text_size.zoom());
                }
                if new.font != self.settings.font {
                    theme::install_fonts(ctx, &new.font);
                }
                if new.text_smoothing != self.settings.text_smoothing {
                    theme::update_text_smoothing(ctx, new.text_smoothing, &new.font);
                }
                if new.language != self.settings.language {
                    crate::i18n::set_language(new.language);
                }
                let port_changed = new.fixed_log_port != self.settings.fixed_log_port
                    || new.fixed_log_port && new.log_port != self.settings.log_port;
                let upnp_changed = new.upnp != self.settings.upnp;
                if (new.mcp_enabled, new.mcp_port, &new.mcp_token)
                    != (
                        self.settings.mcp_enabled,
                        self.settings.mcp_port,
                        &self.settings.mcp_token,
                    )
                {
                    self.mcp = None; // stopped; update_mcp starts it again if still on
                }
                self.settings = new;
                if let Some(dialog) = &mut self.settings_dialog {
                    dialog.draft = self.settings.clone();
                }
                if port_changed && self.log_listener.is_some() {
                    self.status_message = match self.ensure_log_listener() {
                        Ok(port) => {
                            tr!("Listening for server logs on UDP port {port}", port = port)
                        }
                        Err(e) => e,
                    };
                }
                if upnp_changed {
                    self.update_port_mapping();
                }
                let cache = self.settings.console_cache;
                for s in &mut self.servers {
                    s.trim_console(cache);
                }
                self.save_config();
            }
            Action::ToggleView(icon) => {
                use crate::toolbar_icons::ToolIcon;
                let v = &mut self.settings.view;
                match icon {
                    ToolIcon::Rcon => v.rcon_section = !v.rcon_section,
                    ToolIcon::ServerList => v.server_list = !v.server_list,
                    ToolIcon::Rules => v.rules = !v.rules,
                    _ => {}
                }
                self.save_config();
            }
            Action::ShowAbout => self.show_about = true,
            Action::ToggleAutoRefresh => {
                self.settings.auto_refresh = !self.settings.auto_refresh;
                self.save_config();
            }
            Action::SaveConfig => self.save_config(),
            Action::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }
}

/// The app behind a lock, so that the big console window – a viewport that is redrawn on its
/// own, see `console_window` – can draw from the same state as the main window.
pub struct AppHandle(std::sync::Arc<std::sync::Mutex<OpenHlswApp>>);

impl AppHandle {
    pub fn new(app: OpenHlswApp) -> Self {
        let app = std::sync::Arc::new(std::sync::Mutex::new(app));
        lock_app(&app).this = std::sync::Arc::downgrade(&app);
        Self(app)
    }
}

fn lock_app(app: &std::sync::Mutex<OpenHlswApp>) -> std::sync::MutexGuard<'_, OpenHlswApp> {
    app.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl eframe::App for AppHandle {
    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        lock_app(&self.0).on_exit(gl);
    }

    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        lock_app(&self.0).logic(ctx, frame);
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        lock_app(&self.0).ui(ui, frame);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        lock_app(&self.0).save(storage);
    }

    fn auto_save_interval(&self) -> Duration {
        lock_app(&self.0).auto_save_interval()
    }
}

/// Location of a server from the geo cache: `Some(None)` = private/LAN address.
fn location_in<'a>(geo: &'a HashMap<IpAddr, GeoInfo>, s: &Server) -> Option<Option<&'a GeoInfo>> {
    let ip = s.display_ip()?;
    if !geo::is_public(ip) {
        return Some(None);
    }
    geo.get(&ip).map(Some)
}

impl eframe::App for OpenHlswApp {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if self.iddb_dirty {
            self.save_iddb();
        }
        // Always: the last known info, ping and last seen time of every server are shown at
        // the next start.
        self.window_changed_at = None;
        self.save_config();
        // Remove the forwarding in the router again.
        self.port_mapper.shutdown(Duration::from_secs(3));
    }

    /// The egui memory (layout) and the rest of eframe's state are saved now and then;
    /// right after a drag sooner (`layout_save_at`).
    fn auto_save_interval(&self) -> Duration {
        match self.layout_save_at {
            Some(at) if Instant::now() >= at => Duration::ZERO,
            _ => Duration::from_secs(30),
        }
    }

    fn save(&mut self, _storage: &mut dyn eframe::Storage) {
        self.layout_save_at = None;
        // Column widths (and sorting) also after a drag, not only on exit.
        if self.list_state() != self.saved_list_state {
            self.save_config();
        }
    }

    /// Also runs while the main window is hidden or covered (no `ui` then).
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        #[cfg(windows)]
        crate::win_focus::restore_keyboard_focus();
        self.process_events();
        self.update_draft(ctx);
        if let Some(tab) = self.restore_tab.take() {
            self.apply(Action::SwitchTab(tab), ctx);
        }
        self.tick(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        theme::snap_text_sizes(ui.ctx());
        theme::close_popups_on_click_away(ui.ctx());
        theme::update_text_smoothing(ui.ctx(), self.settings.text_smoothing, &self.settings.font);
        // While minimized the window has (almost) no size: laying out the panels now would
        // shrink them and that size would be remembered. Draw nothing until it is restored.
        if ui.ctx().input(|i| i.viewport().minimized) == Some(true) {
            // The big console window stays open meanwhile.
            let ctx = ui.ctx().clone();
            let mut actions = Vec::new();
            self.console_window(&ctx, &mut actions);
            for action in actions {
                self.apply(action, &ctx);
            }
            return;
        }

        // A panel border or column was dragged: have eframe save the layout soon, not
        // only every 30 seconds and on exit (a crash or a shutdown would lose it).
        if ui.ctx().drag_stopped_id().is_some() {
            self.layout_save_at = Some(Instant::now() + Duration::from_millis(500));
            ui.ctx().request_repaint_after(Duration::from_millis(600));
        }
        self.column_widths = current_column_widths(ui.ctx());
        // In the very first frame egui does not know the window size yet: panels laid out
        // now would remember sizes made for a huge window.
        if ui.ctx().cumulative_frame_nr() == 0 {
            ui.ctx().request_repaint();
            return;
        }

        let p = self.settings.theme.palette();
        let mut actions = Vec::new();
        self.track_main_window(ui.ctx(), &mut actions);
        // Start sizes of the panels, as shares of the window (each layout only uses them
        // until the user drags a panel border).
        let window = ui.ctx().content_rect().size();
        self.shortcuts(ui, &mut actions);

        let chrome = Frame::new()
            .fill(p.window)
            .inner_margin(Margin::symmetric(6, 3));
        // A little more room above the menu, so it does not stick to the window edge.
        let menu_frame = Frame::new().fill(p.window).inner_margin(Margin {
            left: 6,
            right: 6,
            top: 5,
            bottom: 3,
        });
        egui::Panel::top("menu")
            .frame(menu_frame)
            .show(ui, |ui| self.menu_bar(ui, &mut actions));
        egui::Panel::top("toolbar")
            .frame(chrome)
            .show_separator_line(false)
            .show(ui, |ui| self.toolbar(ui, &p, &mut actions));
        let view = self.settings.view.clone();
        if view.status_bar {
            egui::Panel::bottom("statusbar")
                .frame(chrome)
                .show(ui, |ui| self.status_bar(ui, &p));
        }
        if view.rcon_section {
            // Maximized and normal window each keep their own panel sizes, so a smaller
            // window does not squeeze the maximized layout (and the other way round).
            egui::Panel::bottom(("tools", self.layout_maximized))
                .frame(chrome)
                .resizable(true)
                .default_size((window.y * 0.2).clamp(150.0, 220.0))
                .min_size(110.0)
                .show(ui, |ui| self.tools_panel(ui, &p, &mut actions));
        }
        if view.server_list {
            // Like HLSW: the server list takes about a third of the window, the details
            // (info, players, rules) get the rest above the Rcon section.
            let list_height = (window.y * 0.33).clamp(150.0, 400.0);
            egui::Panel::top(("server_list", self.layout_maximized))
                .frame(chrome)
                .resizable(true)
                .default_size(list_height)
                .min_size(80.0)
                .show(ui, |ui| {
                    let needle = self.search.trim().to_lowercase();
                    list_frame(ui, &p, |ui| {
                        let locations: Vec<(String, String)> = self
                            .servers
                            .iter()
                            .map(|s| match self.location_of(s) {
                                Some(Some(g)) => (g.country_code.clone(), g.provider().to_string()),
                                Some(None) => (String::new(), tr!("LAN").into()),
                                None => (String::new(), String::new()),
                            })
                            .collect();
                        let other_lists: Vec<String> = self
                            .list_names()
                            .into_iter()
                            .filter(|n| *n != self.list_name)
                            .collect();
                        let opts = ListOptions {
                            game_icons: self.game_icons.as_ref(),
                            other_lists: &other_lists,
                            show_comment: self.settings.view.comment,
                            hidden: &self.settings.view.hidden_server_columns,
                            flags: self.flags.as_ref(),
                            locations: &locations,
                            needle: &needle,
                            filter: &self.settings.filter,
                            selected: self.selected,
                            connect_on_double_click: self.settings.connect_on_double_click,
                            keep_order_on_hover: self.settings.keep_order_on_hover,
                            scroll_to_selected: std::mem::take(&mut self.scroll_to_selected),
                        };
                        server_table(
                            ui,
                            &p,
                            &self.servers,
                            &opts,
                            &mut self.list_order,
                            &mut self.sort,
                            &mut actions,
                        );
                    });
                });
        }
        egui::CentralPanel::default()
            .frame(chrome)
            .show(ui, |ui| self.details(ui, &p, &mut actions));

        let ctx = ui.ctx().clone();
        self.dialogs(&ctx, &mut actions);

        for action in actions {
            self.apply(action, &ctx);
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }
}

// --------------------------------------------------------------------------
// UI pieces
// --------------------------------------------------------------------------

impl OpenHlswApp {
    fn shortcuts(&mut self, ui: &Ui, actions: &mut Vec<Action>) {
        use egui::{KeyboardShortcut, Modifiers};
        let typing = ui.ctx().memory(|m| m.focused().is_some());
        let selected = self.selected;
        let ctrl = |key| KeyboardShortcut::new(Modifiers::COMMAND, key);
        ui.ctx().input_mut(|i| {
            if i.key_pressed(Key::F5) {
                actions.push(Action::RefreshAll);
            }
            if i.key_pressed(Key::F3) {
                if self.find.is_some() {
                    actions.push(Action::FindNext);
                } else if let Some(f) = &mut self.console_io.console_find {
                    f.pos += 1;
                    f.scroll = true;
                }
            }
            if i.consume_shortcut(&KeyboardShortcut::new(
                Modifiers::COMMAND | Modifiers::SHIFT,
                Key::F,
            )) {
                self.tab = Tab::Console;
                self.console_io
                    .console_find
                    .get_or_insert_with(Default::default)
                    .focus = true;
            }
            if i.key_pressed(Key::F6)
                && let Some(id) = selected
            {
                actions.push(Action::Refresh(id));
            }
            // While typing in a text field, Ctrl+C/V/X/A/D/... belong to the text field.
            if typing {
                return;
            }
            if i.consume_shortcut(&ctrl(Key::I)) {
                actions.push(Action::OpenDialog(Dialog::MultiInsert(String::new())));
            }
            if i.consume_shortcut(&ctrl(Key::N)) {
                actions.push(Action::OpenDialog(Dialog::NewServer(Box::default())));
            }
            if i.consume_shortcut(&ctrl(Key::O)) {
                actions.push(Action::OpenDialog(Dialog::ListProperties(
                    self.list_name.clone(),
                )));
            }
            if i.consume_shortcut(&ctrl(Key::F)) {
                actions.push(Action::FocusSearch);
            }
            if i.consume_shortcut(&ctrl(Key::W)) {
                actions.push(Action::OpenIdDb(None));
            }
            if i.consume_shortcut(&ctrl(Key::M)) {
                actions.push(Action::Minimize { no_traffic: true });
            }
            let view = &mut self.settings.view;
            let mut toggled = false;
            for (key, flag) in [
                (Key::R, &mut view.rcon_section),
                (Key::L, &mut view.server_list),
                (Key::U, &mut view.rules),
            ] {
                if i.consume_shortcut(&ctrl(key)) {
                    *flag = !*flag;
                    toggled = true;
                }
            }
            if toggled {
                actions.push(Action::SaveConfig);
            }
            if let Some(id) = selected {
                if i.consume_shortcut(&ctrl(Key::G)) {
                    actions.push(Action::Connect(id));
                }
                if i.consume_shortcut(&ctrl(Key::D)) || i.key_pressed(Key::Delete) {
                    actions.push(Action::Remove(id));
                }
                if i.consume_shortcut(&ctrl(Key::P)) {
                    actions.push(Action::OpenDialog(self.server_props_dialog(id)));
                }
                if i.consume_shortcut(&ctrl(Key::T)) {
                    actions.push(Action::TraceRoute(id));
                }
                // Change ID
                if i.key_pressed(Key::Plus) {
                    actions.push(Action::MoveServer(id, 1));
                }
                if i.key_pressed(Key::Minus) {
                    actions.push(Action::MoveServer(id, -1));
                }
            }
        });
    }

    fn server_props_dialog(&self, id: ServerId) -> Dialog {
        let s = self.server(id);
        Dialog::ServerProperties(
            id,
            ServerPropsDraft {
                address: s.map(|s| s.address.to_string()).unwrap_or_default(),
                comment: s.map(|s| s.comment.clone()).unwrap_or_default(),
                params: s.map(|s| s.params.clone()).unwrap_or_default(),
                rcon_password: s.map(|s| s.rcon_password.clone()).unwrap_or_default(),
                save_password: s.is_some_and(|s| s.save_password),
                rcon: s.is_none_or(|s| s.supports_rcon()),
            },
        )
    }

    fn menu_bar(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let selected = self.selected;
        let other_lists: Vec<String> = self
            .list_names()
            .into_iter()
            .filter(|n| *n != self.list_name)
            .collect();
        crate::theme::menu_bar().ui(ui, |ui| {
            ui.menu_button(tr!("File"), |ui| {
                if ui
                    .button(menu_text(tr!(
                        "Global Player ID Database Editor...\tCtrl+W"
                    )))
                    .clicked()
                {
                    actions.push(Action::OpenIdDb(None));
                    ui.close();
                }
                ui.separator();
                if ui.button(tr!("View Connect Log")).clicked() {
                    actions.push(Action::OpenDialog(Dialog::ConnectLog));
                    ui.close();
                }
                if ui.button(tr!("View openHLSW AppData Directory")).clicked() {
                    actions.push(Action::OpenAppData);
                    ui.close();
                }
                ui.menu_button(tr!("Advanced"), |ui| {
                    if ui
                        .button(tr!("Clear location and provider cache"))
                        .clicked()
                    {
                        actions.push(Action::ClearGeoCache);
                        ui.close();
                    }
                    if ui.button(tr!("Reset ping graphs of all servers")).clicked() {
                        actions.push(Action::ResetAllPings);
                        ui.close();
                    }
                });
                ui.separator();
                if ui
                    .button(menu_text(tr!("Minimize (no traffic)\tCtrl+M")))
                    .clicked()
                {
                    actions.push(Action::Minimize { no_traffic: true });
                    ui.close();
                }
                if ui.button(tr!("Minimize")).clicked() {
                    actions.push(Action::Minimize { no_traffic: false });
                    ui.close();
                }
                ui.separator();
                if ui.button(tr!("Exit")).clicked() {
                    actions.push(Action::Quit);
                }
            });
            ui.menu_button(tr!("Server list"), |ui| {
                if ui.button(tr!("New...")).clicked() {
                    actions.push(Action::OpenDialog(Dialog::NewList(String::new())));
                    ui.close();
                }
                ui.add_enabled_ui(!other_lists.is_empty(), |ui| {
                    ui.menu_button(tr!("Open"), |ui| {
                        for name in &other_lists {
                            if ui.button(name).clicked() {
                                actions.push(Action::OpenList(name.clone()));
                                ui.close();
                            }
                        }
                    });
                });
                if ui
                    .add_enabled(!other_lists.is_empty(), Button::new(tr!("Delete")))
                    .clicked()
                {
                    actions.push(Action::OpenDialog(Dialog::ConfirmDeleteList));
                    ui.close();
                }
                ui.separator();
                if ui.button(tr!("Import...")).clicked() {
                    actions.push(Action::OpenDialog(Dialog::ImportServers(Box::default())));
                    ui.close();
                }
                if ui.button(tr!("Export...")).clicked() {
                    actions.push(Action::OpenDialog(Dialog::ExportServers(ExportDraft {
                        list: Some(self.list_name.clone()),
                        ..Default::default()
                    })));
                    ui.close();
                }
                ui.separator();
                if ui.button(tr!("Import Steam Favorites")).clicked() {
                    actions.push(Action::ImportSteamFavorites);
                    ui.close();
                }
                if ui
                    .add_enabled(self.lan_search.is_none(), Button::new(tr!("Search LAN")))
                    .on_hover_text(tr!(
                        "Asks for servers on ports 27015-27030 in the local network"
                    ))
                    .clicked()
                {
                    actions.push(Action::LanSearch);
                    ui.close();
                }
                ui.separator();
                if ui.button(menu_text(tr!("New server...\tCtrl+N"))).clicked() {
                    actions.push(Action::OpenDialog(Dialog::NewServer(Box::default())));
                    ui.close();
                }
                if ui
                    .button(menu_text(tr!("Multi Server Insert...\tCtrl+I")))
                    .clicked()
                {
                    actions.push(Action::OpenDialog(Dialog::MultiInsert(String::new())));
                    ui.close();
                }
                ui.separator();
                if ui.button(menu_text(tr!("Refresh\tF5"))).clicked() {
                    actions.push(Action::RefreshAll);
                    ui.close();
                }
                if ui
                    .add_enabled(
                        selected.is_some(),
                        Button::new(menu_text(tr!("Update\tF6"))),
                    )
                    .clicked()
                {
                    actions.push(Action::Refresh(selected.unwrap_or_default()));
                    ui.close();
                }
                ui.separator();
                if ui.button(menu_text(tr!("Properties...\tCtrl+O"))).clicked() {
                    actions.push(Action::OpenDialog(Dialog::ListProperties(
                        self.list_name.clone(),
                    )));
                    ui.close();
                }
            });
            ui.menu_button(tr!("Server"), |ui| {
                ui.add_enabled_ui(selected.is_some(), |ui| {
                    if let Some(s) = selected.and_then(|id| self.server(id)) {
                        server_menu_items(ui, s, &other_lists, actions);
                    }
                });
                ui.separator();
                ui.menu_button(tr!("Find"), |ui| {
                    if ui.button(menu_text(tr!("Server Name\tCtrl+F"))).clicked() {
                        actions.push(Action::FocusSearch);
                        ui.close();
                    }
                    if ui.button(tr!("Player...")).clicked() {
                        self.find = Some(Find::new(FindKind::Player));
                        ui.close();
                    }
                    if ui.button(tr!("Rule...")).clicked() {
                        self.find = Some(Find::new(FindKind::Rule));
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            self.find.is_some(),
                            Button::new(menu_text(tr!("Find Next\tF3"))),
                        )
                        .clicked()
                    {
                        actions.push(Action::FindNext);
                        ui.close();
                    }
                });
            });
            ui.menu_button(tr!("Settings"), |ui| {
                if ui.button(tr!("Settings...")).clicked() {
                    actions.push(Action::OpenSettings(SettingsTab::Misc));
                    ui.close();
                }
                ui.menu_button(tr!("Sort Server List"), |ui| {
                    for (label, col) in [
                        (tr!("Unsorted"), Col::Index),
                        (tr!("Name"), Col::Name),
                        (tr!("IP/Port"), Col::Address),
                        (tr!("Game + Name"), Col::GameName),
                        (tr!("Game + IP/Port"), Col::GameAddress),
                    ] {
                        if ui.radio(self.sort.0 == col, label).clicked() {
                            self.sort = (col, true);
                            ui.close();
                        }
                    }
                });
            });
            ui.menu_button(tr!("View"), |ui| {
                let v = &mut self.settings.view;
                let mut changed = false;
                changed |= ui
                    .checkbox(&mut v.rcon_section, menu_text(tr!("Rcon Section\tCtrl+R")))
                    .changed();
                changed |= ui
                    .checkbox(&mut v.server_list, menu_text(tr!("Server List\tCtrl+L")))
                    .changed();
                changed |= ui
                    .checkbox(&mut v.rules, menu_text(tr!("Rules\tCtrl+U")))
                    .changed();
                ui.separator();
                changed |= ui.checkbox(&mut v.password, tr!("Password")).changed();
                changed |= ui
                    .checkbox(&mut v.player_name, tr!("Player Name"))
                    .changed();
                changed |= ui.checkbox(&mut v.filter, tr!("Filter")).changed();
                changed |= ui.checkbox(&mut v.comment, tr!("Comment")).changed();
                ui.separator();
                changed |= ui.checkbox(&mut v.toolbar, tr!("Toolbar")).changed();
                changed |= ui.checkbox(&mut v.status_bar, tr!("Status Bar")).changed();
                ui.separator();
                changed |= ui.checkbox(&mut v.ping_graph, tr!("Ping Graph")).changed();
                if changed {
                    actions.push(Action::SaveConfig);
                }
                ui.separator();
                ui.menu_button(tr!("Skin"), |ui| {
                    for theme in [Theme::Light, Theme::Dark] {
                        if ui
                            .radio(self.settings.theme == theme, theme.label())
                            .clicked()
                        {
                            actions.push(Action::SetTheme(theme));
                            ui.close();
                        }
                    }
                });
            });
            // Like HLSW's "?" menu.
            ui.menu_button("?", |ui| {
                if ui.button(tr!("About openHLSW...")).clicked() {
                    self.show_about = true;
                    ui.close();
                }
                ui.separator();
                if ui.button(tr!("ReadMe")).clicked() {
                    actions.push(Action::OpenUrl(format!("{HOMEPAGE}#readme")));
                    ui.close();
                }
                if ui.button(tr!("Changelog")).clicked() {
                    actions.push(Action::OpenUrl(format!(
                        "{HOMEPAGE}/blob/main/CHANGELOG.md"
                    )));
                    ui.close();
                }
                if ui.button(tr!("Game servers: ports and RCON")).clicked() {
                    actions.push(Action::OpenUrl(GAMES_DOC.into()));
                    ui.close();
                }
                if ui.button(tr!("License...")).clicked() {
                    self.show_license = true;
                    ui.close();
                }
                ui.separator();
                if !crate::update::package_managed()
                    && ui
                        .add_enabled(
                            self.update_checking != Some(true),
                            Button::new(tr!("Check for updates...")),
                        )
                        .clicked()
                {
                    self.show_about = true;
                    self.check_updates();
                    ui.close();
                }
                if ui.button(tr!("Visit openHLSW homepage")).clicked() {
                    actions.push(Action::OpenUrl(HOMEPAGE.into()));
                    ui.close();
                }
            });
        });
    }

    /// HLSW's icon toolbar: Connect | Rcon section, server list, rules | Delete |
    /// Refresh, Update | server list and server properties | About.
    /// `interval`: the refresh interval, edited between Refresh and Update.
    fn icon_toolbar(
        &self,
        ui: &mut Ui,
        p: &Palette,
        icons: &crate::toolbar_icons::ToolbarIcons,
        interval: &mut f32,
        actions: &mut Vec<Action>,
    ) {
        use crate::toolbar_icons::ToolIcon;
        let selected = self.selected;
        let id = selected.unwrap_or_default();
        let has = selected.is_some();
        let view = &self.settings.view;
        let gap = ui.spacing().item_spacing.x;
        ui.spacing_mut().item_spacing.x = 1.0;
        if icons
            .button(ui, ToolIcon::Connect, has, false, tr!("Connect to server"))
            .clicked()
        {
            actions.push(Action::Connect(id));
        }
        toolbar_separator(ui, p);
        let toggles = [
            (
                ToolIcon::Rcon,
                view.rcon_section,
                tr!("Toggle Rcon Section"),
            ),
            (
                ToolIcon::ServerList,
                view.server_list,
                tr!("Toggle Server List"),
            ),
            (ToolIcon::Rules, view.rules, tr!("Toggle Rules")),
        ];
        for (icon, on, tip) in toggles {
            if icons.button(ui, icon, true, on, tip).clicked() {
                actions.push(Action::ToggleView(icon));
            }
        }
        // Console and chat of the selected server in the big window (closes it again).
        let big = self.console_window;
        if icons
            .button(
                ui,
                ToolIcon::ConsoleWindow,
                has || big,
                big,
                if big {
                    tr!("Back to the main window")
                } else {
                    tr!("Console and chat in a big window")
                },
            )
            .clicked()
        {
            actions.push(Action::ToggleConsoleWindow);
        }
        toolbar_separator(ui, p);
        if icons
            .button(ui, ToolIcon::Delete, has, false, tr!("Delete Server"))
            .clicked()
        {
            actions.push(Action::Remove(id));
        }
        toolbar_separator(ui, p);
        // Like HLSW: "Refresh" switches the automatic refresh on and off (the "Auto refresh
        // every" checkbox); "Update" refreshes all servers once while it is off.
        let auto = self.settings.auto_refresh;
        if icons
            .button(
                ui,
                ToolIcon::Refresh,
                true,
                auto,
                tr!("Refresh server list"),
            )
            .clicked()
        {
            actions.push(Action::ToggleAutoRefresh);
        }
        // The interval of the automatic refresh, between the two buttons.
        ui.add_space(3.0);
        let rate = self.settings.max_queries_per_sec;
        if ui
            .add_enabled_ui(auto, |ui| interval_edit(ui, interval, rate))
            .inner
        {
            actions.push(Action::SaveConfig);
        }
        ui.add_space(3.0);
        if icons
            .button(
                ui,
                ToolIcon::Update,
                !auto,
                false,
                tr!("Update server list"),
            )
            .clicked()
        {
            actions.push(Action::RefreshAll);
        }
        toolbar_separator(ui, p);
        if icons
            .button(
                ui,
                ToolIcon::ListProperties,
                true,
                false,
                tr!("Server List Properties"),
            )
            .clicked()
        {
            actions.push(Action::OpenDialog(Dialog::ListProperties(
                self.list_name.clone(),
            )));
        }
        if icons
            .button(
                ui,
                ToolIcon::ServerProperties,
                has,
                false,
                tr!("Server Properties"),
            )
            .clicked()
        {
            actions.push(Action::OpenDialog(self.server_props_dialog(id)));
        }
        toolbar_separator(ui, p);
        if icons
            .button(ui, ToolIcon::About, true, false, tr!("About"))
            .clicked()
        {
            actions.push(Action::ShowAbout);
        }
        ui.spacing_mut().item_spacing.x = gap;
    }

    /// HLSW's "Playername:" box: an editable dropdown of the names used before and a ✕
    /// that deletes the current name from it.
    fn player_name_box(&mut self, ui: &mut Ui, p: &Palette, actions: &mut Vec<Action>) {
        ui.label(tr!("Player name:"));
        let item_spacing = ui.spacing().item_spacing;
        ui.spacing_mut().item_spacing.x = 0.0;
        let edit = ui
            .add(
                TextEdit::singleline(&mut self.settings.player_name)
                    .align(egui::Align2::LEFT_CENTER)
                    .desired_width(120.0),
            )
            .with_edit_menu()
            .on_hover_text(tr!("Passed to the game on Connect (+name)"));
        // The arrow sits right on the text field, like a Windows combo box.
        let height = edit.rect.height();
        let (rect, arrow) = ui.allocate_exact_size(egui::vec2(16.0, height), Sense::click());
        let visuals = ui.style().interact(&arrow);
        ui.painter().rect(
            rect,
            0.0,
            if arrow.hovered() {
                visuals.bg_fill
            } else {
                p.list_bg
            },
            Stroke::new(1.0, ui.visuals().widgets.inactive.bg_stroke.color),
            egui::StrokeKind::Inside,
        );
        let c = rect.center();
        ui.painter().add(egui::Shape::convex_polygon(
            vec![
                c + egui::vec2(-3.5, -1.5),
                c + egui::vec2(3.5, -1.5),
                c + egui::vec2(0.0, 2.0),
            ],
            p.text,
            Stroke::NONE,
        ));
        ui.spacing_mut().item_spacing = item_spacing;
        ui.add_space(3.0);

        let mut picked = None;
        let names = &self.settings.player_names;
        // Right-aligned to the arrow and as wide as the box: the list opens under the field.
        egui::Popup::menu(&arrow)
            .style(crate::theme::menu_rows)
            .width(edit.rect.width() + rect.width())
            .align(egui::RectAlign::BOTTOM_END)
            .gap(0.0)
            .show(|ui| {
                ui.set_min_width(edit.rect.width() + rect.width() - 8.0);
                if names.is_empty() {
                    ui.label(RichText::new(tr!("(empty)")).color(ui.visuals().weak_text_color()));
                }
                for name in names {
                    if ui
                        .selectable_label(*name == self.settings.player_name, name)
                        .clicked()
                    {
                        picked = Some(name.clone());
                    }
                }
            });
        let mut changed = false;
        if let Some(name) = picked {
            self.settings.player_name = name;
            changed = true;
        }
        if edit.lost_focus() || changed {
            remember_player_name(&mut self.settings);
            actions.push(Action::SaveConfig);
        }
        let delete = match &self.toolbar_icons {
            Some(icons) => icons.button(
                ui,
                crate::toolbar_icons::ToolIcon::Delete,
                true,
                false,
                tr!("Delete"),
            ),
            None => ui.add(Button::new("✕").frame_when_inactive(false)),
        };
        if delete.clicked() {
            let name = self.settings.player_name.trim().to_string();
            self.settings.player_names.retain(|n| *n != name);
            self.settings.player_name.clear();
            actions.push(Action::SaveConfig);
        }
    }

    fn toolbar(&mut self, ui: &mut Ui, p: &Palette, actions: &mut Vec<Action>) {
        // Server list: [Favorites (12) ▼] [Half-Life 2 ▼] [address .............] [Add]
        ui.horizontal(|ui| {
            ui.label(tr!("Server list:"));
            // The list names with their server counts; the current list shows "shown/all"
            // while the filter or the search hides servers.
            let filtered = self.settings.filter.enabled || !self.search.trim().is_empty();
            let count_of = |name: &str| {
                if name == self.list_name {
                    if filtered {
                        format!("{name} ({}/{})", self.list_order.len(), self.servers.len())
                    } else {
                        format!("{name} ({})", self.servers.len())
                    }
                } else {
                    let n = self
                        .other_lists
                        .iter()
                        .find(|l| l.name == name)
                        .map_or(0, |l| l.servers.len());
                    format!("{name} ({n})")
                }
            };
            let lists: Vec<(String, String)> = self
                .list_names()
                .into_iter()
                .map(|name| {
                    let text = count_of(&name);
                    (name, text)
                })
                .collect();
            // Both dropdowns as wide as their longest entry (plus the arrow, and the icon
            // for the games), within bounds; on a narrow window they shrink so the address
            // field keeps at least `MIN_FIELD`.
            const MIN_FIELD: f32 = 140.0;
            let combo_extra = ui.spacing().icon_width + ui.spacing().button_padding.x * 2.0 + 8.0;
            let list_want = lists
                .iter()
                .map(|(_, text)| text_width(ui, text))
                .fold(0.0, f32::max)
                + combo_extra;
            let game_want = std::iter::once(text_width(ui, tr!("Auto detect")))
                .chain(games::GAMES.iter().map(|g| text_width(ui, g.name) + 20.0))
                .fold(0.0, f32::max)
                + combo_extra;
            // The server list grows with long names, up to half of the row.
            let mut list_w = list_want.clamp(100.0, (ui.available_width() / 2.0).max(100.0));
            let mut game_w = game_want.clamp(120.0, 240.0);
            let item = ui.spacing().item_spacing.x;
            let room = ui.available_width()
                - text_width(ui, tr!("Add"))
                - text_width(ui, tr!("New server..."))
                - text_width(ui, "?")
                - ui.spacing().button_padding.x * 6.0
                - 5.0 * item
                - MIN_FIELD;
            if list_w + game_w > room {
                let scale = (room / (list_w + game_w)).max(0.0);
                list_w = (list_w * scale).max(80.0);
                game_w = (game_w * scale).max(80.0);
            }
            let selected_list = count_of(&self.list_name);
            crate::theme::combo("server_list_source")
                .selected_text(selected_list)
                .width(list_w)
                .show_ui(ui, |ui| {
                    ui.set_min_width(list_w);
                    let mut find = TypeAhead::begin(ui);
                    for (name, text) in lists {
                        let r = ui.selectable_label(name == self.list_name, &text);
                        find.item(&r, &name);
                        if name == self.list_name {
                            find.current(&r);
                        }
                        if r.clicked() && name != self.list_name {
                            actions.push(Action::OpenList(name));
                        }
                    }
                    find.finish(ui);
                });
            let game_before = self.add_game;
            game_picker(
                ui,
                &mut self.add_game,
                &mut self.add_game_search,
                &mut self.add_game_list_open,
                game_w,
                true,
                self.game_icons.as_ref(),
            );
            // The game picked for the entry being typed applies to it (see `update_draft`).
            if !same_game(self.add_game, game_before) && self.editable_draft().is_some() {
                self.address_edit = Some(Instant::now() - ADDRESS_PAUSE);
            }
            self.sync_address_input();
            let hint = add_game_hint(self.add_game);
            // The "Add" button gets its place first (at the right edge), the address field the
            // rest: the field can never cover the button, whatever the font or scaling.
            let address_input = &mut self.address_input;
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .button("?")
                    .on_hover_text(tr!(
                        "How to add game servers: ports, query port, RCON and server log"
                    ))
                    .clicked()
                {
                    actions.push(Action::OpenUrl(GAMES_DOC.into()));
                }
                if ui
                    .button(tr!("New server..."))
                    .on_hover_text(tr!("Add a server step by step with all its settings"))
                    .clicked()
                {
                    actions.push(Action::OpenDialog(Dialog::NewServer(Box::default())));
                }
                if ui.button(tr!("Add")).clicked() {
                    actions.push(Action::Add);
                }
                let input = ui
                    .add(
                        TextEdit::singleline(address_input)
                            .align(egui::Align2::LEFT_CENTER)
                            .hint_text(hint)
                            .desired_width(ui.available_width()),
                    )
                    .with_edit_menu();
                if input.changed() {
                    actions.push(Action::AddressEdited);
                }
                if input.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    actions.push(Action::Add);
                }
            });
        });

        // Toolbar: buttons · Password · Search
        let view = self.settings.view.clone();
        if !view.toolbar && !view.password && !view.filter && !view.player_name {
            ui.add_space(2.0);
            return;
        }
        ui.horizontal(|ui| {
            if view.toolbar {
                let selected = self.selected;
                let id = selected.unwrap_or_default();
                if let Some(icons) = &self.toolbar_icons {
                    let mut interval = self.settings.refresh_interval;
                    self.icon_toolbar(ui, p, icons, &mut interval, actions);
                    self.settings.refresh_interval = interval;
                } else {
                    // Without the icons: flat text buttons.
                    let tool = |text: &str| Button::new(text).frame_when_inactive(false);
                    if ui
                        .add(tool(tr!("Refresh all")))
                        .on_hover_text(tr!("Shift+F5"))
                        .clicked()
                    {
                        actions.push(Action::RefreshAll);
                    }
                    if ui
                        .add_enabled(selected.is_some(), tool(tr!("Connect")))
                        .clicked()
                    {
                        actions.push(Action::Connect(id));
                    }
                    if ui
                        .add_enabled(selected.is_some(), tool(tr!("Remove")))
                        .clicked()
                    {
                        actions.push(Action::Remove(id));
                    }
                }
                toolbar_separator(ui, p);
            }
            if view.password {
                ui.label(tr!("Password:"));
                password_field(ui, &mut self.join_password, self.hide_join_password, 110.0)
                    .with_edit_menu()
                    .on_hover_text(tr!("Server password used by Connect"));
                ui.checkbox(&mut self.hide_join_password, tr!("Hide"));
                toolbar_separator(ui, p);
            }
            if view.player_name {
                self.player_name_box(ui, p, actions);
                toolbar_separator(ui, p);
            }
            if view.filter {
                ui.label(tr!("Search:"));
                let search = ui
                    .add(
                        TextEdit::singleline(&mut self.search)
                            .align(egui::Align2::LEFT_CENTER)
                            .hint_text(tr!("Name, map, address"))
                            .desired_width(160.0),
                    )
                    .with_edit_menu();
                self.search_id = Some(search.id);
                if ui
                    .checkbox(&mut self.settings.filter.enabled, tr!("Filter"))
                    .on_hover_text(tr!("Server list filter"))
                    .changed()
                {
                    actions.push(Action::SaveConfig);
                }
                if ui
                    .add(Button::new(tr!("Edit filter...")).frame_when_inactive(false))
                    .on_hover_text(tr!("Server List Filter Properties"))
                    .clicked()
                {
                    self.show_filter = true;
                    self.settings.filter.enabled = true;
                }
                if view.toolbar && self.toolbar_icons.is_none() {
                    toolbar_separator(ui, p);
                }
            }
            // Without the icons there is no Refresh button: the check box stays.
            if view.toolbar && self.toolbar_icons.is_none() {
                if ui
                    .checkbox(&mut self.settings.auto_refresh, tr!("Auto refresh every"))
                    .changed()
                {
                    actions.push(Action::SaveConfig);
                }
                let rate = self.settings.max_queries_per_sec;
                if interval_edit(ui, &mut self.settings.refresh_interval, rate) {
                    actions.push(Action::SaveConfig);
                }
            }
        });
        ui.add_space(2.0);
    }

    fn status_bar(&self, ui: &mut Ui, p: &Palette) {
        ui.horizontal(|ui| {
            ui.label(status_line(&self.status_message));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (sent, recv) = self.traffic.rate;
                ui.label(tr!(
                    "Send: {sent} Recv: {received}",
                    sent = format_rate(sent),
                    received = format_rate(recv)
                ));
                toolbar_separator(ui, p);
                let online = self
                    .servers
                    .iter()
                    .filter(|s| s.state == QueryState::Online)
                    .count();
                ui.label(tr!(
                    "{online}/{count} online",
                    online = online,
                    count = self.servers.len()
                ));
                toolbar_separator(ui, p);
            });
        });
    }

    fn details(&mut self, ui: &mut Ui, p: &Palette, actions: &mut Vec<Action>) {
        let idx = self.selected_index();
        let chrome = Frame::new().fill(p.window).inner_margin(Margin::same(4));
        // The info box starts at the same x as the server list and the Rcon box below.
        let info_chrome = chrome.inner_margin(Margin {
            left: 0,
            right: 4,
            top: 4,
            bottom: 4,
        });
        let info_width = (ui.available_width() * 0.3).clamp(280.0, 700.0);
        let players_height = (ui.available_height() * 0.5).max(100.0);
        egui::Panel::left(("server_info", self.layout_maximized))
            .frame(info_chrome)
            .resizable(true)
            .default_size(info_width)
            .min_size(220.0)
            .show(ui, |ui| {
                let location = idx
                    .and_then(|i| self.location_of(&self.servers[i]))
                    .map(|g| g.cloned());
                let flags = self.flags.as_ref();
                let game_icons = self.game_icons.as_ref();
                let server = idx.map(|i| &mut self.servers[i]);
                let graph = self.settings.view.ping_graph;
                let mut copied = None;
                if list_frame_with(ui, p, p.window, |ui| {
                    let (changed, text) =
                        info_panel(ui, p, server, location, flags, game_icons, graph);
                    copied = text;
                    changed
                }) {
                    actions.push(Action::SaveConfig);
                }
                if let Some(text) = copied {
                    actions.push(Action::CopyText(text));
                }
            });
        if self.settings.view.rules {
            egui::Panel::top(("players", self.layout_maximized))
                .frame(chrome)
                .resizable(true)
                .default_size(players_height)
                .min_size(50.0)
                .show(ui, |ui| self.players_section(ui, p, idx, actions));
            egui::CentralPanel::default().frame(chrome).show(ui, |ui| {
                let rules = idx
                    .map(|i| self.servers[i].rules.as_slice())
                    .unwrap_or_default();
                // HLSW's grey server info rows after the cvars (while the server answers).
                let info_rules = idx
                    .map(|i| &self.servers[i])
                    .filter(|s| !s.is_offline())
                    .and_then(|s| Some((s.info.as_ref()?, s.protocol() == Protocol::A2s)))
                    .map(|(info, a2s)| info.info_rules(a2s && !info.gamespy))
                    .unwrap_or_default();
                let rule_server = idx.map(|i| {
                    let s = &self.servers[i];
                    (s.id, !s.rcon_password.is_empty())
                });
                let needle = filter_bar(
                    ui,
                    p,
                    "rules_filter",
                    &mut self.rules_filter,
                    tr!("cvar or value"),
                    rules.len() + info_rules.len(),
                );
                list_frame(ui, p, |ui| {
                    rules_table(
                        ui,
                        p,
                        rules,
                        &info_rules,
                        &needle,
                        rule_server,
                        &mut self.rule_sel,
                        &mut self.rule_sort,
                        actions,
                    )
                });
            });
        } else {
            egui::CentralPanel::default()
                .frame(chrome)
                .show(ui, |ui| self.players_section(ui, p, idx, actions));
        }
    }

    fn players_section(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        idx: Option<usize>,
        actions: &mut Vec<Action>,
    ) {
        let Some(idx) = idx else {
            let needle = filter_bar(
                ui,
                p,
                "player_filter",
                &mut self.player_filter,
                tr!("player name"),
                0,
            );
            list_frame(ui, p, |ui| {
                players_table(
                    ui,
                    p,
                    &PlayerTableData::default(),
                    &needle,
                    &mut self.player_sort,
                    &mut self.player_sel,
                    actions,
                )
            });
            return;
        };
        let s = &self.servers[idx];
        if !s.channels.is_empty() {
            let needle = filter_bar(
                ui,
                p,
                "player_filter",
                &mut self.player_filter,
                tr!("player name"),
                s.players.len(),
            );
            let flags = self.flags.as_ref();
            let sort = &mut self.voice_sort;
            list_frame(ui, p, |ui| {
                channel_tree_view(ui, p, s, flags, &needle, sort)
            });
            return;
        }
        let rows: Vec<PlayerRow> = s
            .players
            .iter()
            .map(|pl| {
                let st = s.status_players.iter().find(|x| x.name == pl.name);
                let ip = st.and_then(|x| x.ip);
                let g = ip.and_then(|ip| self.geo.get(&ip));
                let lan = ip.is_some_and(|ip| !geo::is_public(ip));
                PlayerRow {
                    player: pl.clone(),
                    status: st.cloned(),
                    country: g.map(|g| g.country_code.clone()).unwrap_or_default(),
                    country_name: g.map(|g| g.country.clone()).unwrap_or_default(),
                    provider: if lan {
                        tr!("LAN").into()
                    } else {
                        g.map(|g| g.provider().to_string()).unwrap_or_default()
                    },
                    log: s.log_players.get(&pl.name).cloned(),
                    db: st.and_then(|x| self.iddb.get(&x.steam_id)).cloned(),
                }
            })
            .collect();
        let data = PlayerTableData {
            server: Some(s.id),
            shown: &self.settings.view.player_columns,
            rows,
            flags: self.flags.as_ref(),
            has_status: !s.status_players.is_empty(),
            rcon_ok: s.rcon_status == RconStatus::Ok,
        };
        let total = data.rows.len();
        let needle = filter_bar(
            ui,
            p,
            "player_filter",
            &mut self.player_filter,
            tr!("name, Steam ID or IP"),
            total,
        );
        list_frame(ui, p, |ui| {
            players_table(
                ui,
                p,
                &data,
                &needle,
                &mut self.player_sort,
                &mut self.player_sel,
                actions,
            )
        });
    }

    fn tools_panel(&mut self, ui: &mut Ui, p: &Palette, actions: &mut Vec<Action>) {
        egui::Panel::bottom("tool_tabs")
            .frame(Frame::new().fill(p.window))
            .show_separator_line(false)
            .show(ui, |ui| {
                if let Some(tab) = tab_strip(ui, p, &TABS, self.tab) {
                    actions.push(Action::SwitchTab(tab));
                }
            });

        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(p.window)
                    .stroke(Stroke::new(1.0, p.list_border))
                    .inner_margin(6),
            )
            .show(ui, |ui| {
                let Some(idx) = self.selected_index() else {
                    ui.add_enabled_ui(false, |ui| {
                        ui.label(tr!("Select a server in the list first."))
                    });
                    return;
                };
                // GameSpy games (Battlefield 2, Deer Hunter 2005, …) have no RCON that
                // openHLSW speaks: the tabs stay visible but greyed out, nothing can be typed.
                let rcon = self.servers[idx].supports_rcon();
                let quake = self.servers[idx].is_quake_rcon();
                let resp = ui.add_enabled_ui(rcon, |ui| match self.tab {
                    // Source's ban list (listid, banid) and map list (maps *) do not exist
                    // there; Console and Chat do.
                    Tab::BanList | Tab::ChangeLevel if quake => {
                        ui.add_enabled_ui(false, |ui| {
                            ui.label(tr!("Not available for this game: use the Console tab"))
                        });
                    }
                    Tab::RconConfig => self.rcon_config_tab(ui, p, idx, actions),
                    Tab::Console | Tab::Chat if self.console_window => self.console_window_note(ui),
                    Tab::Console => self.console_tab(ui, p, idx, actions),
                    Tab::Chat => self.chat_tab(ui, p, idx, actions),
                    Tab::BanList => self.ban_tab(ui, p, idx, actions),
                    Tab::ChangeLevel => self.change_level_tab(ui, p, idx, actions),
                });
                if !rcon {
                    resp.response
                        .on_disabled_hover_text(tr!("RCON is not supported for this game"));
                }
            });
    }

    fn rcon_config_tab(&mut self, ui: &mut Ui, p: &Palette, idx: usize, actions: &mut Vec<Action>) {
        let s = &mut self.servers[idx];
        let id = s.id;

        ui.horizontal_top(|ui| {
            group_box(ui, p, tr!("Rcon Password"), 200.0, |ui| {
                rcon_password_grid(ui, p, s, actions);
            });

            let log_on_map_change = &mut self.settings.log_on_map_change;
            let network_log = !s.is_quake_rcon();
            group_box(ui, p, tr!("Receive Server Log"), 120.0, |ui| {
                if !network_log {
                    // Quake engines write their log only to a file (g_log).
                    ui.disable();
                }
                let active = s.log_target.is_some();
                if ui
                    .add(Button::new(tr!("Get Log (Internet)")).min_size(egui::vec2(110.0, 18.0)))
                    .on_hover_text(
                        tr!("Server sends its log to your public IP (port must be forwarded)"),
                    )
                    .clicked()
                {
                    actions.push(Action::StartLog { id, internet: true });
                }
                if ui
                    .add(Button::new(tr!("Get Log (LAN)")).min_size(egui::vec2(110.0, 18.0)))
                    .on_hover_text(tr!("Server sends its log to your local IP"))
                    .clicked()
                {
                    actions.push(Action::StartLog {
                        id,
                        internet: false,
                    });
                }
                if ui
                    .checkbox(log_on_map_change, tr!("Retrieve log on map\nchange"))
                    .changed()
                {
                    actions.push(Action::SaveConfig);
                }
                if active && let Some((target, _)) = s.log_target {
                    ui.label(RichText::new(format!("→ {target}")).color(p.green).small());
                }
            });

            ui.vertical(|ui| {
                ui.add_space(10.0);
                if ui
                    .checkbox(&mut s.auto_update_status, tr!("Auto Update Status"))
                    .on_hover_text(
                        tr!("Regularly sends `status` (Steam IDs, IPs, ping) and sets up the server log (logaddress_add) for the Console and Chat tabs"),
                    )
                    .changed()
                {
                    actions.push(Action::SaveConfig);
                }
                ui.horizontal(|ui| {
                    ui.add_space(22.0);
                    ui.label(tr!("Interval:"));
                    let interval = ui
                        .add_enabled(
                            s.auto_update_status,
                            DragValue::new(&mut s.status_interval)
                                .range(STATUS_INTERVAL_RANGE)
                                .suffix(" s"),
                        )
                        .on_hover_text(tr!(
                            "Seconds between two automatic `status` commands to this server (after an error at least 60 s)"
                        ));
                    if interval.changed() {
                        actions.push(Action::SaveConfig);
                    }
                });
                if ui
                    .checkbox(
                        &mut self.settings.admin_notification,
                        tr!("Enable Admin Notification"),
                    )
                    .on_hover_text(tr!(
                        "Chat messages starting with @ play the notification sound and are shown in the status bar (needs the server log)"
                    ))
                    .changed()
                {
                    actions.push(Action::SaveConfig);
                }
            });
        });
        // Keep the panel height stable when switching tabs.
        ui.allocate_space(ui.available_size());
    }

    /// Tab completion of the console input ("Complete" button / Tab key).
    fn complete_console_input(&mut self, idx: usize, ctx: &egui::Context) {
        let (completed, candidates) = autocomplete(&self.console_io.console_input, &self.history);
        if let Some(text) = completed {
            self.console_io.console_input = text;
            if let Some(input_id) = self.console_io.console_input_id {
                cursor_to_end(ctx, input_id, &self.console_io.console_input);
            }
        }
        if candidates.len() > 1 {
            self.servers[idx].console_add(LineKind::Note, &candidates.join("  "), false);
        }
    }

    fn console_tab(&mut self, ui: &mut Ui, p: &Palette, idx: usize, actions: &mut Vec<Action>) {
        let id = self.servers[idx].id;
        // Tab key: must be handled before the TextEdit so it does not move the focus.
        if self.settings.autocomplete
            && let Some(input_id) = self.console_io.console_input_id
            && ui.ctx().memory(|m| m.has_focus(input_id))
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Tab))
        {
            self.complete_console_input(idx, &ui.ctx().clone());
        }

        // Switches on the left, like HLSW.
        let mut options_changed = false;
        egui::Panel::left("console_switches")
            .frame(Frame::new())
            .exact_size(20.0)
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let o = &mut self.settings.console;
                let switches: [(&str, &str, &mut bool); 6] = [
                    ("C", tr!("Translate Log"), &mut o.translate_log),
                    ("*", tr!("Hide rcon password"), &mut o.hide_rcon_password),
                    ("F", tr!("Hide rcon feedback"), &mut o.hide_feedback),
                    ("D", tr!("Show date"), &mut o.show_date),
                    ("E", tr!("Show empty lines"), &mut o.show_empty),
                    ("A", tr!("Hide automatic"), &mut o.hide_automatic),
                ];
                for (label, tip, flag) in switches {
                    if toggle_button(ui, p, label, *flag)
                        .on_hover_text(tip)
                        .clicked()
                    {
                        *flag = !*flag;
                        options_changed = true;
                    }
                }
                let finding = self.console_io.console_find.is_some();
                if toggle_button(ui, p, "/", finding)
                    .on_hover_text(tr!("Find\tCtrl+Shift+F, F3"))
                    .clicked()
                {
                    self.console_io.console_find = if finding {
                        None
                    } else {
                        Some(ConsoleFind {
                            focus: true,
                            ..Default::default()
                        })
                    };
                }
            });

        // Find bar above the console output.
        if let Some(find) = &mut self.console_io.console_find {
            let mut close = false;
            egui::Panel::top("console_find")
                .frame(Frame::new().inner_margin(Margin {
                    bottom: 4,
                    ..Default::default()
                }))
                .show_separator_line(false)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(tr!("Find:"));
                        let r = ui
                            .add(
                                TextEdit::singleline(&mut find.text)
                                    .align(egui::Align2::LEFT_CENTER)
                                    .id_salt("console_find_field")
                                    .desired_width(220.0),
                            )
                            .with_edit_menu();
                        if find.focus {
                            r.request_focus();
                            find.focus = false;
                        }
                        if r.changed() {
                            find.pos = 0;
                            find.scroll = true;
                        }
                        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                            find.pos += 1;
                            find.scroll = true;
                            find.focus = true;
                        }
                        if ui.input(|i| i.key_pressed(Key::Escape)) && r.has_focus() {
                            close = true;
                        }
                        if ui
                            .add(Button::new(tr!("Find Next\tF3")).min_size(egui::vec2(80.0, 18.0)))
                            .clicked()
                        {
                            find.pos += 1;
                            find.scroll = true;
                        }
                        if ui
                            .add(Button::new("×").min_size(egui::vec2(20.0, 18.0)))
                            .clicked()
                        {
                            close = true;
                        }
                    });
                });
            if close {
                self.console_io.console_find = None;
            }
        }
        if options_changed {
            actions.push(Action::SaveConfig);
        }

        let mut complete = false;
        let input = &mut self.console_io.console_input;
        let history = &self.history;
        let history_pos = &mut self.console_io.history_pos;
        let input_id = &mut self.console_io.console_input_id;
        let autoscroll = &mut self.console_io.console_autoscroll;
        let big_window = &mut self.console_window;
        egui::Panel::bottom("console_input")
            .frame(Frame::new().inner_margin(Margin {
                top: 4,
                ..Default::default()
            }))
            .show_separator_line(false)
            .show(ui, |ui| {
                // Right to left: the buttons take the width they need (it depends on the
                // language and the text size) and the input field the rest of the row.
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let field_id = ui.make_persistent_id("console_input_field");
                    let r = toggle_button(ui, p, "", *big_window).on_hover_text(if *big_window {
                        tr!("Back to the main window")
                    } else {
                        tr!("Console and chat in a big window")
                    });
                    window_icon(ui, p, r.rect);
                    if r.clicked() {
                        *big_window = !*big_window;
                    }
                    if toggle_button(ui, p, "X", false)
                        .on_hover_text(tr!("Clear console"))
                        .clicked()
                    {
                        actions.push(Action::ClearConsole(id));
                    }
                    if toggle_button(ui, p, "S", *autoscroll)
                        .on_hover_text(tr!("Auto scroll"))
                        .clicked()
                    {
                        *autoscroll = !*autoscroll;
                    }
                    if ui
                        .add(Button::new(tr!("Complete")).min_size(egui::vec2(60.0, 18.0)))
                        .clicked()
                    {
                        complete = true;
                        ui.memory_mut(|m| m.request_focus(field_id));
                    }
                    let send = ui
                        .add(Button::new(tr!("Send")).min_size(egui::vec2(60.0, 18.0)))
                        .clicked();
                    // History drop-down (the ▼ of HLSW's combo box).
                    let (arrow_rect, arrow) =
                        ui.allocate_exact_size(egui::vec2(16.0, 18.0), Sense::click());
                    let c = arrow_rect.center();
                    ui.painter().rect_stroke(
                        arrow_rect,
                        0.0,
                        Stroke::new(1.0, p.button_border),
                        StrokeKind::Inside,
                    );
                    ui.painter().add(egui::Shape::convex_polygon(
                        vec![
                            egui::pos2(c.x - 4.0, c.y - 2.0),
                            egui::pos2(c.x + 4.0, c.y - 2.0),
                            egui::pos2(c.x, c.y + 3.0),
                        ],
                        p.text,
                        Stroke::NONE,
                    ));
                    let width = ui.available_width().max(100.0);
                    let resp = ui
                        .add(
                            TextEdit::singleline(input)
                                .align(egui::Align2::LEFT_CENTER)
                                .id(field_id)
                                .font(TextStyle::Monospace)
                                .hint_text(tr!(
                                    "RCON command, e.g. status  (Up/Down: history, Tab: complete)"
                                ))
                                .desired_width(width),
                        )
                        .with_edit_menu();
                    *input_id = Some(resp.id);
                    egui::Popup::menu(&arrow)
                        // The history stays compact: one text line per command, like HLSW.
                        .style(|s: &mut egui::Style| {
                            crate::theme::menu_rows(s);
                            s.spacing.interact_size.y = 0.0;
                        })
                        .show(|ui| {
                            ui.set_min_width(width);
                            if history.is_empty() {
                                ui.label(tr!("No commands yet"));
                            }
                            for cmd in history.iter().rev().take(30) {
                                if ui.button(RichText::new(cmd).monospace()).clicked() {
                                    *input = cmd.clone();
                                    cursor_to_end(ui.ctx(), resp.id, input);
                                    resp.request_focus();
                                    ui.close();
                                }
                            }
                        });
                    if resp.has_focus() && !history.is_empty() {
                        let (up, down) = ui.input(|i| {
                            (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown))
                        });
                        if up {
                            let pos =
                                history_pos.map_or(history.len() - 1, |p| p.saturating_sub(1));
                            *history_pos = Some(pos);
                            *input = history[pos].clone();
                        } else if down {
                            match *history_pos {
                                Some(p) if p + 1 < history.len() => {
                                    *history_pos = Some(p + 1);
                                    *input = history[p + 1].clone();
                                }
                                _ => {
                                    *history_pos = None;
                                    input.clear();
                                }
                            }
                        }
                        // The TextEdit above has already moved the caret for the arrow key
                        // (Up: to the start); overwrite that with the end of the recalled
                        // command, which the TextEdit picks up from its state next frame.
                        if up || down {
                            cursor_to_end(ui.ctx(), resp.id, input);
                        }
                    }
                    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    if send || enter {
                        actions.push(Action::SendConsole(id));
                        resp.request_focus();
                    }
                });
            });
        if complete {
            self.complete_console_input(idx, &ui.ctx().clone());
        }

        // Lines to show, after the switches.
        let o = self.settings.console.clone();
        let s = &self.servers[idx];
        let password = (o.hide_rcon_password && s.rcon_password.len() >= 2)
            .then_some(s.rcon_password.as_str());
        let lines: Vec<(String, LineKind)> = s
            .console
            .iter()
            .filter(|l| !(o.hide_feedback && l.kind == LineKind::Response))
            .filter(|l| !(o.hide_automatic && l.automatic))
            .filter(|l| o.show_empty || !l.text.trim().is_empty())
            .map(|l| {
                let time = if o.show_date {
                    l.time.strftime("%d.%m.%Y %H:%M:%S")
                } else {
                    l.time.strftime("%H:%M:%S")
                };
                let mut text = match l.kind {
                    LineKind::Log if o.translate_log => translate_log(&l.text),
                    LineKind::Log => strip_log_stamp(&l.text, l.time).to_string(),
                    // The answer to `log on` and the like carries log lines ("L 10/29/2026 - ...").
                    LineKind::Response if l.text.starts_with("L ") => {
                        strip_log_stamp(&l.text, l.time).to_string()
                    }
                    LineKind::Note => format!("openHLSW NOTE: {}", l.text),
                    _ => l.text.clone(),
                };
                if o.hide_rcon_password {
                    text = mask_password(&text, password);
                }
                (format!("{time} {text}"), l.kind)
            })
            .collect();
        let autoscroll = self.console_io.console_autoscroll;
        // One read-only text area: scrolling, mouse selection, Ctrl+A / Ctrl+C and the
        // right-click menu work like in any text field. Lines keep their HLSW colours.
        let mut text = String::new();
        let mut job = egui::text::LayoutJob::default();
        let font = TextStyle::Monospace.resolve(ui.style());
        let needle = self
            .console_io
            .console_find
            .as_ref()
            .map(|f| f.text.clone())
            .unwrap_or_default();
        // (line, hit) of every match; the current one is drawn stronger and scrolled to.
        let mut hits: Vec<usize> = Vec::new();
        let hit_count: usize = lines
            .iter()
            .map(|(l, _)| find_ascii_ci(l, &needle).len())
            .sum();
        let current = match &mut self.console_io.console_find {
            Some(f) if hit_count > 0 => {
                f.pos %= hit_count;
                Some(f.pos)
            }
            _ => None,
        };
        let highlight = Color32::from_rgba_unmultiplied(255, 200, 0, 90);
        let highlight_current = Color32::from_rgb(255, 170, 0);
        for (i, (line, kind)) in lines.iter().enumerate() {
            let fg = match kind {
                LineKind::Command => p.console_cmd_fg,
                LineKind::Note => p.link,
                _ => p.text,
            };
            let mut piece = line.clone();
            if i + 1 < lines.len() {
                piece.push('\n');
            }
            let mut at = 0;
            for r in find_ascii_ci(line, &needle) {
                let is_current = current == Some(hits.len());
                hits.push(i);
                job.append(
                    &piece[at..r.start],
                    0.0,
                    egui::TextFormat::simple(font.clone(), fg),
                );
                let mut f = egui::TextFormat::simple(
                    font.clone(),
                    if is_current { Color32::BLACK } else { fg },
                );
                f.background = if is_current {
                    highlight_current
                } else {
                    highlight
                };
                job.append(&piece[r.clone()], 0.0, f);
                at = r.end;
            }
            job.append(
                &piece[at..],
                0.0,
                egui::TextFormat::simple(font.clone(), fg),
            );
            text.push_str(&piece);
        }
        let scroll_line = match &mut self.console_io.console_find {
            Some(f) if f.scroll => {
                f.scroll = false;
                current.and_then(|c| hits.get(c).copied())
            }
            _ => None,
        };
        // Jumping to a hit stops the auto scroll, or it would pull the view back down.
        if scroll_line.is_some() {
            self.console_io.console_autoscroll = false;
        }
        let autoscroll = autoscroll && scroll_line.is_none();
        // stick_to_bottom alone lets go of the end after a click into the text (the caret
        // scrolls into view), the mouse wheel or the scroll bar, and only takes hold again
        // exactly at the end. So with S on, a new line, switching S on, other switches or
        // another server scroll to the end in any case.
        let end_key = autoscroll.then(|| {
            use std::hash::{Hash, Hasher};
            let s = &self.servers[idx];
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (id, lines.len(), s.console.len()).hash(&mut h);
            if let Some(l) = s.console.back() {
                (l.time, &l.text).hash(&mut h);
            }
            h.finish()
        });
        let to_end = end_key.is_some() && end_key != self.console_io.console_end_key;
        self.console_io.console_end_key = end_key;
        job.wrap.max_width = f32::INFINITY;
        let job = std::sync::Arc::new(job);
        egui::CentralPanel::default()
            .frame(Frame::new())
            .show(ui, |ui| {
                list_frame(ui, p, |ui| {
                    ScrollArea::both()
                        .id_salt(("console_scroll", id))
                        .stick_to_bottom(autoscroll)
                        .auto_shrink(false)
                        .show(ui, |ui| {
                            // Row backgrounds go below the text: reserve a shape slot first.
                            let bg_slot = ui.painter().add(egui::Shape::Noop);
                            let full_width = ui.available_width();
                            let mut layouter = |ui: &Ui, _: &dyn egui::TextBuffer, _: f32| {
                                ui.fonts_mut(|f| f.layout_job((*job).clone()))
                            };
                            let mut readonly = text.as_str();
                            let output = TextEdit::multiline(&mut readonly)
                                .id_salt(("console_text", id))
                                .frame(egui::Frame::NONE)
                                .desired_width(f32::INFINITY)
                                .desired_rows(1)
                                .layouter(&mut layouter)
                                .show(ui);
                            output.response.response.clone().with_edit_menu();

                            let mut shapes = Vec::new();
                            let mut line = 0;
                            let width = full_width.max(output.galley.rect.width());
                            for row in &output.galley.rows {
                                if let Some((_, kind)) = lines.get(line) {
                                    let bg = match kind {
                                        LineKind::Command => Some(p.console_cmd_bg),
                                        LineKind::Response => Some(p.console_resp_bg),
                                        _ => None,
                                    };
                                    if let Some(bg) = bg {
                                        let r = row.rect().translate(output.galley_pos.to_vec2());
                                        shapes.push(egui::Shape::rect_filled(
                                            egui::Rect::from_min_size(
                                                egui::pos2(output.galley_pos.x, r.top()),
                                                egui::vec2(width, r.height()),
                                            ),
                                            0.0,
                                            bg,
                                        ));
                                    }
                                }
                                if row.ends_with_newline {
                                    line += 1;
                                }
                            }
                            ui.painter().set(bg_slot, egui::Shape::Vec(shapes));
                            if to_end {
                                // Only down: the horizontal range is the visible one.
                                let y = output.galley_pos.y + output.galley.rect.bottom();
                                let x = ui.clip_rect().x_range().shrink(1.0);
                                ui.scroll_to_rect_animation(
                                    egui::Rect::from_x_y_ranges(x, y..=y),
                                    None,
                                    egui::style::ScrollAnimation::none(),
                                );
                            }
                            if let Some(target) = scroll_line {
                                let mut line = 0;
                                for row in &output.galley.rows {
                                    if line == target {
                                        let r = row.rect().translate(output.galley_pos.to_vec2());
                                        ui.scroll_to_rect(r, Some(Align::Center));
                                        break;
                                    }
                                    if row.ends_with_newline {
                                        line += 1;
                                    }
                                }
                            }
                        });
                });
            });
    }

    /// HLSW's Trace Route window (own native window where supported).
    fn trace_window(&mut self, ctx: &egui::Context) {
        let Some(trace) = &mut self.trace else { return };
        trace.poll();
        let p = self.settings.theme.palette();
        let flags = self.flags.as_ref();
        let geo = &self.geo;
        let mut close = false;
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("trace_route"),
            egui::ViewportBuilder::default()
                .with_title(tr!("openHLSW Trace Route"))
                .with_inner_size([860.0, 560.0])
                .with_min_inner_size([500.0, 300.0]),
            |ui, _class| {
                if ui.input(|i| i.viewport().close_requested()) {
                    close = true;
                }
                egui::CentralPanel::default()
                    .frame(Frame::new().fill(p.window).inner_margin(Margin::same(6)))
                    .show(ui, |ui| trace_view(ui, &p, trace, flags, geo));
            },
        );
        if close {
            self.trace = None;
        }
    }

    /// Console and chat of the selected server in a big window of their own: the console
    /// above, the chat below, the divider between them can be dragged. Both share their
    /// state (input, history, find, switches) with the Console and Chat tabs, which show a
    /// note meanwhile.
    fn console_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        if !self.console_window {
            self.console_window_open = false;
            // Closed (×, window button or the note's button): remember its size.
            if let Some(size) = self.console_window_size.take() {
                self.settings.view.console_window_size = [size.x.round(), size.y.round()];
                actions.push(Action::SaveConfig);
            }
            return;
        }
        if !self.console_window_open {
            // Just opened: the tabs of last time, and the selected server in one of them.
            self.console_window_open = true;
            if self.console_tabs.is_empty() {
                self.load_console_tabs();
            }
            if let Some(id) = self.selected {
                self.show_in_console_tabs(id, false);
            }
        }
        let title = match self.console_tab_title(self.console_tab) {
            Some(name) => format!("openHLSW {} – {}", tr!("Console"), name),
            None => format!("openHLSW {}", tr!("Console")),
        };
        // The start size only: it must not follow the window while it is resized, or egui
        // sends the (one frame old) size back to the window every frame.
        let [w, h] = self.settings.view.console_window_size;
        let id = egui::ViewportId::from_hash_of("console_window");
        let builder = egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size([w.clamp(500.0, 8000.0), h.clamp(300.0, 8000.0)])
            .with_min_inner_size([500.0, 300.0]);
        if ctx.embed_viewports() {
            // No windows of our own (some Linux setups): drawn inside the main window.
            ctx.show_viewport_immediate(id, builder, |ui, _class| self.console_window_ui(ui));
            return;
        }
        // A deferred viewport, redrawn on its own. An immediate one is drawn while the main
        // window draws, and that stops on Wayland as soon as the main window is covered
        // (e.g. by this window maximized): the compositor sends it no more frame callbacks,
        // so this window froze too.
        let app = self.this.clone();
        ctx.show_viewport_deferred(id, builder, move |ui, _class| {
            let Some(app) = app.upgrade() else { return };
            // Never blocks: the main window is not drawn at the same time.
            if let Ok(mut app) = app.try_lock() {
                app.console_window_ui(ui);
            } else {
                ui.ctx().request_repaint();
            }
        });
    }

    /// Contents of the big console window, drawn in its own viewport.
    fn console_window_ui(&mut self, ui: &mut Ui) {
        // RCON answers and log lines also arrive while the main window is covered.
        self.process_events();
        let ctx = ui.ctx().clone();
        let selected = self.selected;
        if ui.input(|i| i.viewport().close_requested()) {
            self.console_window = false;
        }
        // Window size in points (`inner_rect` is unknown on Wayland); not while maximized,
        // the next start opens it at its normal size.
        let (size, maximized) = ui.input(|i| {
            (
                i.viewport_rect().size(),
                i.viewport().maximized == Some(true),
            )
        });
        if !maximized && size.x >= 1.0 && size.y >= 1.0 {
            self.console_window_size = Some(size);
        }
        let p = self.settings.theme.palette();
        let mut actions = Vec::new();
        egui::CentralPanel::default()
            .frame(Frame::new().fill(p.window).inner_margin(Margin::same(6)))
            .show(ui, |ui| {
                ui.push_id("console_window", |ui| {
                    self.console_tabs_view(ui, &p, &mut actions)
                })
            });
        for action in actions {
            self.apply(action, &ctx);
        }
        if !self.console_window && !ctx.embed_viewports() {
            // Hide it right away: the main window removes it in its next frame, which only
            // comes once this window no longer covers it (on Wayland a covered window is not
            // redrawn). Wayland cannot hide a window, only minimize it.
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        // The main window shows that state too (note, toolbar button, selection).
        if !self.console_window || self.selected != selected {
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    /// Tabs of the big console window: the tab row with the arrangements on the right,
    /// then the areas of the shown tab.
    fn console_tabs_view(&mut self, ui: &mut Ui, p: &Palette, actions: &mut Vec<Action>) {
        if self.console_tabs.is_empty() {
            self.console_tabs.push(ConsoleTab::default());
        }
        self.console_tab = self.console_tab.min(self.console_tabs.len() - 1);
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let mut close = None;
            for t in 0..self.console_tabs.len() {
                let title = self
                    .console_tab_title(t)
                    .unwrap_or_else(|| tr!("Tab {n}", n = t + 1));
                let galley = WidgetText::from(title).into_galley(
                    ui,
                    Some(TextWrapMode::Extend),
                    f32::INFINITY,
                    TextStyle::Body,
                );
                let size = galley.size() + egui::vec2(8.0 + 16.0, 4.0);
                let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
                let x_rect = egui::Rect::from_center_size(
                    egui::pos2(rect.right() - 10.0, rect.center().y),
                    egui::vec2(14.0, 14.0),
                );
                let x_resp = ui
                    .interact(
                        x_rect,
                        ui.make_persistent_id(("close_tab", t)),
                        Sense::click(),
                    )
                    .on_hover_text(tr!("Close tab"));
                let painter = ui.painter();
                if t == self.console_tab {
                    painter.rect_filled(rect, 0.0, p.list_bg);
                    painter.rect_stroke(
                        rect,
                        0.0,
                        Stroke::new(1.0, p.list_border),
                        StrokeKind::Inside,
                    );
                } else {
                    if resp.hovered() || x_resp.hovered() {
                        painter.rect_filled(rect, 0.0, p.hover_bg);
                    }
                    painter.vline(
                        rect.right() - 0.5,
                        rect.y_range().shrink(3.0),
                        Stroke::new(1.0, p.list_border),
                    );
                }
                if x_resp.hovered() {
                    painter.rect_filled(x_rect, 2.0, p.button_hover_bg);
                }
                painter.galley(rect.min + egui::vec2(4.0, 2.0), galley, p.text);
                painter.text(
                    x_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "×",
                    egui::FontId::proportional(12.0),
                    p.weak_text,
                );
                if x_resp.clicked() || resp.middle_clicked() {
                    close = Some(t);
                } else if resp.clicked() && self.console_tab != t {
                    self.console_tab = t;
                    self.console_pane = 0;
                    changed = true;
                }
            }
            if let Some(t) = close {
                self.console_tabs.remove(t);
                if self.console_tab > t || self.console_tab >= self.console_tabs.len() {
                    self.console_tab = self.console_tab.saturating_sub(1);
                }
                if self.console_tabs.is_empty() {
                    self.console_tabs.push(ConsoleTab::default());
                }
                changed = true;
            }
            ui.add_space(4.0);
            if ui
                .add(Button::new("+").min_size(egui::vec2(22.0, 18.0)))
                .on_hover_text(tr!("New tab"))
                .clicked()
            {
                self.console_tabs.push(ConsoleTab::default());
                self.console_tab = self.console_tabs.len() - 1;
                self.console_pane = 0;
                changed = true;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let tab = &mut self.console_tabs[self.console_tab];
                for layout in ConsoleLayout::ALL.into_iter().rev() {
                    if layout_button(ui, p, layout, tab.layout == layout)
                        .on_hover_text(crate::i18n::t(layout.name()))
                        .clicked()
                        && tab.layout != layout
                    {
                        tab.layout = layout;
                        changed = true;
                    }
                }
                ui.add_space(4.0);
                ui.label(tr!("Arrangement:"));
            });
        });
        ui.add_space(4.0);

        let t = self.console_tab;
        let layout = self.console_tabs[t].layout;
        let areas = layout.areas();
        self.console_pane = self.console_pane.min(areas.len() - 1);
        let rect = ui.available_rect_before_wrap();
        for (k, area) in areas.iter().enumerate() {
            let pane_rect = layout_area_rect(rect, *area, 6.0);
            changed |= self.console_pane(ui, p, k, pane_rect, areas.len() > 1);
        }
        ui.allocate_rect(rect, Sense::hover());
        if changed {
            self.store_console_tabs();
            actions.push(Action::SaveConfig);
        }
    }

    /// One area of the shown tab: the server chooser, then console and chat of that
    /// server. Returns whether another server was chosen.
    fn console_pane(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        k: usize,
        rect: egui::Rect,
        framed: bool,
    ) -> bool {
        let t = self.console_tab;
        let active = self.console_pane == k;
        if ui.input(|i| {
            i.pointer.any_pressed()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|pos| rect.contains(pos))
        }) {
            self.console_pane = k;
        }
        let ctx = ui.ctx().clone();
        let mut changed = false;
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(rect)
                .id_salt(("console_pane", t, k)),
            |ui| {
                ui.set_clip_rect(rect.intersect(ui.clip_rect()));
                let inner = if framed {
                    let stroke = if active {
                        Stroke::new(1.0, p.button_hover_border)
                    } else {
                        Stroke::new(1.0, p.list_border)
                    };
                    ui.painter()
                        .rect_stroke(rect, 0.0, stroke, StrokeKind::Inside);
                    rect.shrink(4.0)
                } else {
                    rect
                };
                ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
                    let current = self.console_tabs[t].panes[k].server;
                    let idx = current.and_then(|id| self.index_of(id));
                    let mut chosen = None;
                    ui.horizontal(|ui| {
                        ui.label(tr!("Server:"));
                        let text = idx.map_or_else(
                            || tr!("Choose a server").to_string(),
                            |i| server_label(&self.servers[i]),
                        );
                        egui::ComboBox::from_id_salt("pane_server")
                            .selected_text(text)
                            .width((ui.available_width() - 4.0).clamp(120.0, 420.0))
                            .height(400.0)
                            .show_ui(ui, |ui| {
                                for s in &self.servers {
                                    // Servers without working RCON are greyed with the reason; only
                                    // games without RCON cannot be chosen, the others get the login.
                                    let missing = console_rcon_missing(s);
                                    let mut label = RichText::new(server_label(s));
                                    if let Some(why) = missing {
                                        label =
                                            RichText::new(format!("{}  – {why}", server_label(s)))
                                                .color(p.weak_text);
                                    }
                                    let r = ui
                                        .add_enabled_ui(s.supports_rcon(), |ui| {
                                            ui.selectable_label(current == Some(s.id), label)
                                        })
                                        .inner;
                                    if r.clicked() {
                                        chosen = Some(s.id);
                                    }
                                }
                            });
                    });
                    if let Some(id) = chosen.filter(|id| current != Some(*id)) {
                        self.console_tabs[t].panes[k] = ConsolePane {
                            server: Some(id),
                            ..Default::default()
                        };
                        changed = true;
                    }
                    ui.add_space(2.0);
                    let Some(idx) = self.console_tabs[t].panes[k]
                        .server
                        .and_then(|id| self.index_of(id))
                    else {
                        ui.add_enabled_ui(false, |ui| {
                            ui.label(tr!("Choose the server for this area above."))
                        });
                        return;
                    };
                    // Log in with the saved password, so that every area works right away
                    // (the main window only does that for the selected server).
                    let s = &self.servers[idx];
                    if !self.console_tabs[t].panes[k].login_tried
                        && s.rcon_status == RconStatus::Unknown
                        && !s.rcon_password.is_empty()
                        && s.supports_rcon()
                    {
                        self.console_tabs[t].panes[k].login_tried = true;
                        let id = s.id;
                        self.apply(Action::RconTest(id), &ctx);
                    }
                    // Console and chat draw from (and their actions use) the main window's
                    // inputs: this area's are swapped in meanwhile.
                    std::mem::swap(&mut self.console_io, &mut self.console_tabs[t].panes[k].io);
                    let mut actions = Vec::new();
                    self.console_window_view(ui, p, idx, active, &mut actions);
                    for action in actions {
                        self.apply(action, &ctx);
                    }
                    if let Some(tab) = self.console_tabs.get_mut(t) {
                        std::mem::swap(&mut self.console_io, &mut tab.panes[k].io);
                    }
                });
            },
        );
        changed
    }

    /// Name of a console tab: its first server, and how many more it shows.
    fn console_tab_title(&self, t: usize) -> Option<String> {
        let tab = self.console_tabs.get(t)?;
        let names: Vec<String> = tab.panes[..tab.layout.areas().len()]
            .iter()
            .filter_map(|pane| self.server(pane.server?))
            .map(|s| {
                let name = s.info.as_ref().map_or("", |i| i.name.trim());
                let name = if name.is_empty() {
                    s.address.to_string()
                } else {
                    name.to_string()
                };
                // Long server names would push the other tabs out of the window.
                match name.char_indices().nth(32) {
                    Some((i, _)) => format!("{}…", &name[..i]),
                    None => name,
                }
            })
            .collect();
        let first = names.first()?;
        Some(match names.len() {
            1 => first.clone(),
            n => format!("{first}  +{}", n - 1),
        })
    }

    /// Show this server in the console window: the tab that already shows it, else the
    /// empty single area of the shown tab, else a new tab. `new_tab` always opens a new one.
    fn show_in_console_tabs(&mut self, id: ServerId, new_tab: bool) {
        if !new_tab {
            // The shown tab first: it stays if it already shows the server.
            let order = std::iter::once(self.console_tab)
                .chain((0..self.console_tabs.len()).filter(|t| *t != self.console_tab));
            for t in order {
                let Some(tab) = self.console_tabs.get(t) else {
                    continue;
                };
                if let Some(k) = tab.panes[..tab.layout.areas().len()]
                    .iter()
                    .position(|pane| pane.server == Some(id))
                {
                    self.console_tab = t;
                    self.console_pane = k;
                    return;
                }
            }
            if let Some(tab) = self.console_tabs.get_mut(self.console_tab)
                && let Some(k) = tab.panes[..tab.layout.areas().len()]
                    .iter()
                    .position(|pane| {
                        pane.server
                            .is_none_or(|s| self.servers.iter().all(|x| x.id != s))
                    })
            {
                tab.panes[k] = ConsolePane {
                    server: Some(id),
                    ..Default::default()
                };
                self.console_pane = k;
                self.store_console_tabs();
                return;
            }
        }
        let mut tab = ConsoleTab::default();
        tab.panes[0].server = Some(id);
        self.console_tabs.push(tab);
        self.console_tab = self.console_tabs.len() - 1;
        self.console_pane = 0;
        self.store_console_tabs();
    }

    /// The saved tabs, with the servers of this list found by their address.
    // shortcut: servers are found by address in the current list only; areas whose server
    // is in another list come back empty.
    fn load_console_tabs(&mut self) {
        let saved = self.settings.view.console_tabs.clone();
        self.console_tabs = saved
            .iter()
            .map(|c| {
                let mut tab = ConsoleTab {
                    layout: c.layout,
                    ..Default::default()
                };
                for (pane, address) in tab.panes.iter_mut().zip(&c.servers) {
                    pane.server = self
                        .servers
                        .iter()
                        .find(|s| !address.is_empty() && s.address.to_string() == *address)
                        .map(|s| s.id);
                }
                tab
            })
            .collect();
        self.console_tab = self.settings.view.console_tab;
    }

    fn store_console_tabs(&mut self) {
        self.settings.view.console_tabs = self
            .console_tabs
            .iter()
            .map(|tab| ConsoleTabConfig {
                layout: tab.layout,
                servers: tab
                    .panes
                    .iter()
                    .map(|pane| {
                        pane.server
                            .and_then(|id| self.server(id))
                            .map(|s| s.address.to_string())
                            .unwrap_or_default()
                    })
                    .collect(),
            })
            .collect();
        self.settings.view.console_tab = self.console_tab;
    }

    fn console_window_view(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        idx: usize,
        active: bool,
        actions: &mut Vec<Action>,
    ) {
        if !self.servers[idx].supports_rcon() {
            ui.add_enabled_ui(false, |ui| {
                ui.label(tr!("RCON is not supported for this game"))
            });
            return;
        }
        // Console and chat need RCON: the login of Rcon Config (same server state) right here
        // until it works, then only a line with the status.
        let s = &mut self.servers[idx];
        if s.rcon_status == RconStatus::Ok {
            ui.horizontal(|ui| {
                ui.label(tr!("Status:"));
                ui.label(rcon_status_text(&s.rcon_status, p));
                if ui
                    .add(Button::new(tr!("Disconnect")).min_size(egui::vec2(75.0, 18.0)))
                    .clicked()
                {
                    actions.push(Action::RconDisconnect(s.id));
                }
            });
        } else {
            // Console and chat cannot work yet: only the login, in the middle of the area.
            rcon_login_card(ui, p, s, actions);
            return;
        }
        ui.add_space(4.0);
        // The find shortcuts of the main window, for the area last clicked.
        ui.input_mut(|i| {
            if !active {
                return;
            }
            use egui::{KeyboardShortcut, Modifiers};
            if i.consume_shortcut(&KeyboardShortcut::new(
                Modifiers::COMMAND | Modifiers::SHIFT,
                Key::F,
            )) {
                self.console_io
                    .console_find
                    .get_or_insert_with(Default::default)
                    .focus = true;
            }
            if i.key_pressed(Key::F3)
                && let Some(f) = &mut self.console_io.console_find
            {
                f.pos += 1;
                f.scroll = true;
            }
        });

        let rect = ui.available_rect_before_wrap();
        let (_, divider, _) = split_console_window(rect, self.settings.view.console_window_split);
        let drag = ui.interact(divider, ui.make_persistent_id("divider"), Sense::drag());
        if let Some(pos) = drag.interact_pointer_pos().filter(|_| drag.dragged()) {
            self.settings.view.console_window_split = split_from_pointer(rect, pos.y);
        }
        if drag.drag_stopped() {
            actions.push(Action::SaveConfig);
        }
        let drag = drag.on_hover_cursor(egui::CursorIcon::ResizeVertical);
        let (console_rect, divider, chat_rect) =
            split_console_window(rect, self.settings.view.console_window_split);
        if drag.hovered() || drag.dragged() {
            ui.painter().hline(
                rect.x_range(),
                divider.center().y,
                Stroke::new(2.0, p.button_hover_border),
            );
        }

        let frame = Frame::new()
            .fill(p.window)
            .stroke(Stroke::new(1.0, p.list_border))
            .inner_margin(6);
        ui.scope_builder(egui::UiBuilder::new().max_rect(console_rect), |ui| {
            egui::CentralPanel::default()
                .frame(frame)
                .show(ui, |ui| self.console_tab(ui, p, idx, actions));
        });
        ui.scope_builder(egui::UiBuilder::new().max_rect(chat_rect), |ui| {
            egui::CentralPanel::default()
                .frame(frame)
                .show(ui, |ui| self.chat_tab(ui, p, idx, actions));
        });
        ui.allocate_rect(rect, Sense::hover());
    }

    /// Console and Chat tab while they are shown in the big window.
    fn console_window_note(&mut self, ui: &mut Ui) {
        ui.add_space(4.0);
        ui.label(tr!("Console and chat are open in their own window."));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if let Some(id) = self.selected
                && ui
                    .add(Button::new(tr!("Show there")).min_size(egui::vec2(80.0, 18.0)))
                    .on_hover_text(tr!("Show the selected server in the console window"))
                    .clicked()
            {
                self.show_in_console_tabs(id, false);
                self.store_console_tabs();
                let console = egui::ViewportId::from_hash_of("console_window");
                ui.ctx()
                    .send_viewport_cmd_to(console, egui::ViewportCommand::Focus);
                ui.ctx().request_repaint_of(console);
            }
            if ui
                .add(Button::new(tr!("Back to the main window")).min_size(egui::vec2(80.0, 18.0)))
                .clicked()
            {
                self.console_window = false;
            }
        });
        // Keep the panel height stable when switching tabs.
        ui.allocate_space(ui.available_size());
    }

    /// The small windows opened from the menus.
    fn menu_dialog(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let mut open = true;
        let mut close = false;
        let title = match &dialog {
            Dialog::NewList(_) => tr!("New server list"),
            Dialog::ListProperties(_) => tr!("Server list properties"),
            Dialog::MultiInsert(_) => tr!("Multi Server Insert"),
            Dialog::ServerProperties(..) => tr!("Server properties"),
            Dialog::NewServer(_) => tr!("New server"),
            Dialog::ConfirmDeleteList => tr!("Delete server list"),
            Dialog::ConnectLog => tr!("Connect Log"),
            Dialog::ChangeRule(..) => tr!("Change Value"),
            Dialog::SetId(..) => tr!("Change ID"),
            Dialog::Confirm(Confirm::DeleteServer(_)) => tr!("Delete"),
            Dialog::Confirm(Confirm::ChangeLevel(..)) => tr!("Change Level"),
            Dialog::Confirm(Confirm::ConnectNoPassword(_)) => tr!("Password"),
            Dialog::Message(title, _) => title.as_str(),
            Dialog::ExportServers(_) => tr!("Export server list"),
            Dialog::ImportServers(_) => tr!("Import server list"),
        };
        let confirm_text = match &dialog {
            Dialog::Confirm(Confirm::DeleteServer(id)) => {
                let s = self.server(*id);
                let addr = s.map(|s| s.address.to_string()).unwrap_or_default();
                let name = s
                    .and_then(|s| s.info.as_ref())
                    .map(|i| i.name.clone())
                    .unwrap_or_default();
                tr!("Delete {address} {name}?", address = addr, name = name)
            }
            Dialog::Confirm(Confirm::ChangeLevel(id, map)) => {
                let with_admin_plugin = self.settings.change_level_with_admin_plugin;
                let command = self.server(*id).map_or_else(
                    || format!("changelevel {map}"),
                    |s| s.change_level_cmd(with_admin_plugin, map),
                );
                tr!(
                    "Change level to '{map}'?\n\nRcon Command: '{command}'",
                    map = map,
                    command = command
                )
            }
            Dialog::Confirm(Confirm::ConnectNoPassword(_)) => {
                tr!("The server is password protected and none is specified.\n\nContinue?")
                    .to_string()
            }
            _ => String::new(),
        };
        let list_name = self.list_name.clone();
        // Server lists for the export wizard: name and number of servers.
        let export_lists: Vec<(String, usize)> = self
            .list_names()
            .into_iter()
            .map(|name| {
                let count = if name == self.list_name {
                    self.servers.len()
                } else {
                    self.other_lists
                        .iter()
                        .find(|l| l.name == name)
                        .map_or(0, |l| l.servers.len())
                };
                (name, count)
            })
            .collect();
        let connect_log = &self.connect_log;
        let game_icons = self.game_icons.as_ref();
        let window = NativeWindow::new(("menu_dialog", title), title)
            .open(&mut open)
            .collapsible(false)
            .resizable(matches!(
                dialog,
                Dialog::MultiInsert(_) | Dialog::ConnectLog | Dialog::ImportServers(_)
            ));
        // "New server" keeps its size whatever game is chosen or searched for.
        let window = if matches!(dialog, Dialog::NewServer(_)) {
            window.fixed_size(NEW_SERVER_SIZE)
        } else {
            window.default_width(380.0)
        };
        window
            // Message boxes draw their own white area and button band, edge to edge.
            .margin(
                if matches!(
                    dialog,
                    Dialog::Confirm(_) | Dialog::ConfirmDeleteList | Dialog::Message(..)
                ) {
                    0
                } else {
                    8
                },
            )
            .show(ctx, |ui| {
                let ok_cancel = |ui: &mut Ui| -> (bool, bool) {
                    ui.add_space(6.0);
                    let mut r = (false, false);
                    ui.horizontal(|ui| {
                        r.0 = ui
                            .add(Button::new(tr!("OK")).min_size(egui::vec2(75.0, 22.0)))
                            .clicked();
                        r.1 = ui
                            .add(Button::new(tr!("Cancel")).min_size(egui::vec2(75.0, 22.0)))
                            .clicked();
                    });
                    r
                };
                match &mut dialog {
                    Dialog::NewList(name) | Dialog::ListProperties(name) => {
                        ui.label(tr!("Name:"));
                        let r = ui
                            .add(
                                TextEdit::singleline(name)
                                    .align(egui::Align2::LEFT_CENTER)
                                    .desired_width(340.0),
                            )
                            .with_edit_menu();
                        // Check Enter before re-requesting focus (request_focus resets lost_focus).
                        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        if !enter {
                            r.request_focus();
                        }
                        let (ok, cancel) = ok_cancel(ui);
                        if ok || enter {
                            let n = name.clone();
                            actions.push(if matches!(dialog, Dialog::NewList(_)) {
                                Action::NewList(n)
                            } else {
                                Action::RenameList(n)
                            });
                            close = true;
                        }
                        close |= cancel;
                    }
                    Dialog::MultiInsert(text) => {
                        ui.label(tr!(
                            "Paste server addresses (one per line, or separated by commas):"
                        ));
                        ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                            ui.add(
                                TextEdit::multiline(text)
                                    .hint_text(tr!("1.2.3.4:27015\nexample.org:27016 my comment"))
                                    .desired_rows(12)
                                    .desired_width(f32::INFINITY),
                            )
                            .with_edit_menu();
                        });
                        let (ok, cancel) = ok_cancel(ui);
                        if ok {
                            actions.push(Action::MultiInsert(text.clone()));
                            close = true;
                        }
                        close |= cancel;
                    }
                    Dialog::NewServer(draft) => {
                        // The form scrolls in the fixed window; below it the error line and
                        // the buttons.
                        let footer = 4.0 * ui.spacing().item_spacing.y
                            + 6.0
                            + 22.0
                            + 6.0
                            + ui.text_style_height(&TextStyle::Body);
                        ScrollArea::vertical()
                            .id_salt("new_server_scroll")
                            .max_height(ui.available_height() - footer)
                            .auto_shrink([false, false])
                            .show(ui, |ui| new_server_form(ui, draft, game_icons));
                        let error = draft.error();
                        ui.add_space(6.0);
                        // The line stays when there is no error, so the buttons do not move.
                        ui.colored_label(
                            Color32::from_rgb(220, 60, 60),
                            error.as_deref().unwrap_or(" "),
                        );
                        let (ok, cancel) = ok_cancel(ui);
                        if ok && error.is_none() {
                            actions.push(Action::AddFromWizard(draft.clone()));
                            close = true;
                        }
                        close |= cancel;
                    }
                    Dialog::ServerProperties(id, draft) => {
                        egui::Grid::new("server_props")
                            .num_columns(2)
                            .spacing([8.0, 6.0])
                            .show(ui, |ui| {
                                ui.label(tr!("IP/Port:"));
                                ui.add(
                                    TextEdit::singleline(&mut draft.address)
                                        .align(egui::Align2::LEFT_CENTER)
                                        .desired_width(260.0),
                                )
                                .with_edit_menu();
                                ui.end_row();
                                ui.label(tr!("Comment:"));
                                ui.add(
                                    TextEdit::singleline(&mut draft.comment)
                                        .align(egui::Align2::LEFT_CENTER)
                                        .desired_width(260.0),
                                )
                                .with_edit_menu();
                                ui.end_row();
                                ui.label(tr!("Additional parameters:"));
                                ui.add(
                                    TextEdit::singleline(&mut draft.params)
                                        .align(egui::Align2::LEFT_CENTER)
                                        .hint_text(tr!("start parameters of the game"))
                                        .desired_width(260.0),
                                )
                                .with_edit_menu();
                                ui.end_row();
                                let rcon = draft.rcon;
                                let no_rcon = tr!("RCON is not supported for this game");
                                ui.label(tr!("Rcon password:"));
                                ui.add_enabled_ui(rcon, |ui| {
                                    password_field(ui, &mut draft.rcon_password, true, 260.0)
                                })
                                .inner
                                .on_disabled_hover_text(no_rcon)
                                .with_edit_menu();
                                ui.end_row();
                                ui.label("");
                                ui.add_enabled(
                                    rcon,
                                    egui::Checkbox::new(
                                        &mut draft.save_password,
                                        tr!("Save Rcon password"),
                                    ),
                                )
                                .on_disabled_hover_text(no_rcon);
                                ui.end_row();
                            });
                        draft.address.retain(|c| !c.is_whitespace());
                        let valid = ServerAddress::parse(&draft.address).is_some();
                        if !valid {
                            ui.colored_label(
                                Color32::from_rgb(220, 60, 60),
                                tr!("Invalid address"),
                            );
                        }
                        let (ok, cancel) = ok_cancel(ui);
                        if ok && valid {
                            actions.push(Action::ApplyServerProps(*id, draft.clone()));
                            close = true;
                        }
                        close |= cancel;
                    }
                    Dialog::SetId(id, text) => {
                        ui.label(tr!("New ID (position in the server list):"));
                        let r = ui
                            .add(
                                TextEdit::singleline(text)
                                    .align(egui::Align2::LEFT_CENTER)
                                    .desired_width(120.0),
                            )
                            .with_edit_menu();
                        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        if !enter {
                            r.request_focus();
                        }
                        let (ok, cancel) = ok_cancel(ui);
                        if ok || enter {
                            if let Ok(n) = text.trim().parse::<usize>() {
                                actions.push(Action::SetServerId(*id, n));
                            }
                            close = true;
                        }
                        close |= cancel;
                    }
                    Dialog::ChangeRule(id, key, value) => {
                        ui.label(tr!("New value of {key}:", key = key));
                        let r = ui
                            .add(
                                TextEdit::singleline(value)
                                    .align(egui::Align2::LEFT_CENTER)
                                    .desired_width(340.0),
                            )
                            .with_edit_menu();
                        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        if !enter {
                            r.request_focus();
                        }
                        let (ok, cancel) = ok_cancel(ui);
                        if ok || enter {
                            actions.push(Action::SetCvar(*id, key.clone(), value.clone()));
                            close = true;
                        }
                        close |= cancel;
                    }
                    Dialog::Confirm(confirm) => {
                        let (ok, cancel) = message_box(ui, BoxIcon::Question, &confirm_text, true);
                        if ok {
                            actions.push(match confirm.clone() {
                                Confirm::DeleteServer(id) => Action::RemoveConfirmed(id),
                                Confirm::ChangeLevel(id, map) => {
                                    Action::ChangeLevelConfirmed(id, map)
                                }
                                Confirm::ConnectNoPassword(id) => Action::ConnectAnyway(id),
                            });
                            close = true;
                        }
                        close |= cancel;
                    }
                    Dialog::Message(_, text) => {
                        let (ok, _) = message_box(ui, BoxIcon::Information, text, false);
                        close |= ok;
                    }
                    Dialog::ConfirmDeleteList => {
                        let text = tr!(
                            "Delete the server list \"{list_name}\" and all its servers?",
                            list_name = list_name
                        );
                        let (ok, cancel) = message_box(ui, BoxIcon::Question, &text, true);
                        if ok {
                            actions.push(Action::DeleteList);
                            close = true;
                        }
                        close |= cancel;
                    }
                    Dialog::ExportServers(draft) => {
                        let (export, cancel) = export_wizard(ui, draft, &export_lists);
                        if export {
                            actions.push(Action::ExportServers(draft.clone()));
                            close = true;
                        }
                        close |= cancel;
                    }
                    Dialog::ImportServers(draft) => match import_wizard(ui, draft, &list_name) {
                        ImportStep::Stay => {}
                        ImportStep::PickFile => {
                            actions.push(Action::PickImportFile);
                            close = true;
                        }
                        ImportStep::Import(file) => {
                            actions.push(Action::ImportServers(file));
                            close = true;
                        }
                        ImportStep::Cancel => close = true,
                    },
                    Dialog::ConnectLog => {
                        ScrollArea::vertical()
                            .max_height(300.0)
                            .stick_to_bottom(true)
                            .show(ui, |ui| {
                                if connect_log.is_empty() {
                                    ui.label(tr!("No connections yet."));
                                }
                                for line in connect_log {
                                    ui.label(RichText::new(line).monospace());
                                }
                            });
                        ui.add_space(4.0);
                        if ui
                            .add(Button::new(tr!("Close")).min_size(egui::vec2(75.0, 22.0)))
                            .clicked()
                        {
                            close = true;
                        }
                    }
                }
            });
        if open && !close {
            self.dialog = Some(dialog);
        }
    }

    fn chat_tab(&mut self, ui: &mut Ui, p: &Palette, idx: usize, actions: &mut Vec<Action>) {
        let id = self.servers[idx].id;
        // Switches on the left, like the console's.
        egui::Panel::left("chat_switches")
            .frame(Frame::new())
            .exact_size(20.0)
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let show_date = &mut self.settings.chat.show_date;
                if toggle_button(ui, p, "D", *show_date)
                    .on_hover_text(tr!("Show date"))
                    .clicked()
                {
                    *show_date = !*show_date;
                    actions.push(Action::SaveConfig);
                }
            });

        let input = &mut self.console_io.chat_input;
        let autoscroll = &mut self.console_io.chat_autoscroll;
        let big_window = &mut self.console_window;
        egui::Panel::bottom("chat_input")
            .frame(Frame::new().inner_margin(Margin {
                top: 4,
                ..Default::default()
            }))
            .show_separator_line(false)
            .show(ui, |ui| {
                // Right to left: the buttons take the width they need (it depends on the
                // language and the text size) and the input field the rest of the row.
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let r = toggle_button(ui, p, "", *big_window).on_hover_text(if *big_window {
                        tr!("Back to the main window")
                    } else {
                        tr!("Console and chat in a big window")
                    });
                    window_icon(ui, p, r.rect);
                    if r.clicked() {
                        *big_window = !*big_window;
                    }
                    if toggle_button(ui, p, "X", false)
                        .on_hover_text(tr!("Clear chat"))
                        .clicked()
                    {
                        actions.push(Action::ClearChat(id));
                    }
                    if toggle_button(ui, p, "S", *autoscroll)
                        .on_hover_text(tr!("Auto scroll"))
                        .clicked()
                    {
                        *autoscroll = !*autoscroll;
                    }
                    let say = ui
                        .add(Button::new(tr!("Say")).min_size(egui::vec2(50.0, 18.0)))
                        .clicked();
                    let resp = ui
                        .add(
                            TextEdit::singleline(input)
                                .align(egui::Align2::LEFT_CENTER)
                                .id_salt("chat_input_field")
                                .hint_text(tr!("Message to all players (rcon say)"))
                                .desired_width(ui.available_width().max(100.0)),
                        )
                        .with_edit_menu();
                    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    if say || enter {
                        actions.push(Action::Say(id));
                        resp.request_focus();
                    }
                });
            });

        let s = &self.servers[idx];
        let show_date = self.settings.chat.show_date;
        let autoscroll = self.console_io.chat_autoscroll;
        // stick_to_bottom alone lets go of the end after scrolling up and only takes hold
        // again exactly at the end. So with S on, a new line, switching S on or another
        // server scroll to the end in any case (like the console).
        let end_key = autoscroll.then(|| {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (id, s.chat.len(), show_date).hash(&mut h);
            if let Some(c) = s.chat.last() {
                (c.time, &c.text).hash(&mut h);
            }
            h.finish()
        });
        let to_end = end_key.is_some() && end_key != self.console_io.chat_end_key;
        self.console_io.chat_end_key = end_key;
        egui::CentralPanel::default().frame(Frame::new()).show(ui, |ui| {
            list_frame(ui, p, |ui| {
                if s.log_target.is_none() && s.chat.is_empty() {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(tr!("Chat is read from the server log. Click \"Get Log\" in Rcon Config to start receiving it."))
                                .color(p.weak_text),
                        );
                    });
                    return;
                }
                // Own id with the date, so the time column starts wide enough for it.
                let mut table = styled_table(ui, if show_date { "chat_dated" } else { "chat" })
                    .stick_to_bottom(autoscroll)
                    .column(Column::initial(if show_date { 125.0 } else { 60.0 }).at_least(40.0))
                    .column(Column::initial(160.0).at_least(60.0).clip(true))
                    .column(Column::remainder().clip(true));
                if to_end && !s.chat.is_empty() {
                    table = table.scroll_to_row(s.chat.len() - 1, Some(Align::BOTTOM));
                }
                table
                    .header(HEADER_HEIGHT, |mut h| {
                        h.col(|ui| { plain_header(ui, p, tr!("Time")); });
                        h.col(|ui| { plain_header(ui, p, tr!("Name")); });
                        h.col(|ui| { plain_header(ui, p, tr!("Message")); });
                    })
                    .body(|body| {
                        body.rows(ROW_HEIGHT, s.chat.len(), |mut row| {
                            let c = &s.chat[row.index()];
                            let team_color = match c.team.as_str() {
                                "CT" | "Blue" => Some(Color32::from_rgb(60, 110, 230)),
                                "TERRORIST" | "Red" => Some(p.red),
                                _ => None,
                            };
                            row.col(|ui| {
                                ui.label(
                                    c.time
                                        .strftime(if show_date {
                                            "%d.%m.%Y %H:%M:%S"
                                        } else {
                                            "%H:%M:%S"
                                        })
                                        .to_string(),
                                );
                            });
                            row.col(|ui| {
                                let mut name = RichText::new(&c.name);
                                if let Some(col) = team_color {
                                    name = name.color(col);
                                }
                                ui.add(Label::new(name).wrap_mode(fit(ui)));
                            });
                            row.col(|ui| {
                                let prefix = if c.team_only { tr!("(Team) ") } else { "" };
                                ui.add(Label::new(format!("{prefix}{}", c.text)).wrap_mode(fit(ui)));
                            });
                        });
                    });
            });
        });
    }

    fn ban_tab(&mut self, ui: &mut Ui, p: &Palette, idx: usize, actions: &mut Vec<Action>) {
        let ban_input = &mut self.ban_input;
        let ban_minutes = &mut self.ban_minutes;
        let s = &mut self.servers[idx];
        let id = s.id;

        egui::Panel::right("ban_controls")
            .frame(Frame::new().inner_margin(Margin {
                left: 8,
                ..Default::default()
            }))
            .show_separator_line(false)
            .exact_size(250.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .add(Button::new(tr!("Refresh")).min_size(egui::vec2(80.0, 18.0)))
                        .clicked()
                    {
                        actions.push(Action::FetchBans(id));
                    }
                    if ui
                        .add_enabled(
                            s.ban_selected.is_some(),
                            Button::new(tr!("Unban")).min_size(egui::vec2(80.0, 18.0)),
                        )
                        .clicked()
                    {
                        actions.push(Action::Unban(id));
                    }
                });
                ui.horizontal(|ui| {
                    if ui
                        .add(Button::new(tr!("Write")).min_size(egui::vec2(80.0, 18.0)))
                        .on_hover_text(tr!("Save the ban lists on the server (writeid / writeip)"))
                        .clicked()
                    {
                        actions.push(Action::BanCommand(id, "writeid;writeip"));
                    }
                    if ui
                        .add(Button::new(tr!("Reload")).min_size(egui::vec2(80.0, 18.0)))
                        .on_hover_text(tr!("Reload banned.cfg / listip.cfg on the server"))
                        .clicked()
                    {
                        actions.push(Action::BanCommand(id, "exec banned.cfg;exec listip.cfg"));
                    }
                });
                ui.horizontal(|ui| {
                    if ui
                        .add(Button::new(tr!("To ID Database")).min_size(egui::vec2(80.0, 18.0)))
                        .on_hover_text(tr!("Add the banned IDs to the Global ID Database"))
                        .clicked()
                    {
                        actions.push(Action::BansToIdDb(id));
                    }
                    if ui
                        .add(Button::new(tr!("From ID Database")).min_size(egui::vec2(80.0, 18.0)))
                        .on_hover_text(tr!("Add all bans from Global ID Database"))
                        .clicked()
                    {
                        actions.push(Action::BansFromIdDb(id));
                    }
                });
                ui.add_space(6.0);
                ui.label(tr!("Filter:"));
                ui.add(
                    TextEdit::singleline(&mut s.ban_filter)
                        .align(egui::Align2::LEFT_CENTER)
                        .desired_width(230.0),
                )
                .with_edit_menu();
                ui.add_space(6.0);
                ui.label(tr!("Steam ID or IP:"));
                ui.add(
                    TextEdit::singleline(ban_input)
                        .align(egui::Align2::LEFT_CENTER)
                        .hint_text(tr!("STEAM_1:0:123 / 1.2.3.4"))
                        .desired_width(230.0),
                )
                .with_edit_menu();
                ui.horizontal(|ui| {
                    ui.label(tr!("Minutes:"));
                    ui.add(DragValue::new(ban_minutes).range(0..=525_600));
                    ui.label(RichText::new(tr!("0 = permanent")).color(p.weak_text));
                });
                ui.horizontal(|ui| {
                    if ui
                        .add(Button::new(tr!("Ban ID")).min_size(egui::vec2(80.0, 18.0)))
                        .clicked()
                    {
                        actions.push(Action::AddBan { id, ip: false });
                    }
                    if ui
                        .add(Button::new(tr!("Ban IP")).min_size(egui::vec2(80.0, 18.0)))
                        .clicked()
                    {
                        actions.push(Action::AddBan { id, ip: true });
                    }
                });
            });

        egui::CentralPanel::default()
            .frame(Frame::new())
            .show(ui, |ui| {
                list_frame(ui, p, |ui| {
                    let selected = s.ban_selected;
                    let mut clicked = None;
                    let needle = s.ban_filter.trim().to_lowercase();
                    let shown: Vec<usize> = (0..s.bans.len())
                        .filter(|&i| {
                            needle.is_empty() || s.bans[i].ident.to_lowercase().contains(&needle)
                        })
                        .collect();
                    styled_table(ui, "bans")
                        .sense(Sense::click())
                        .column(Column::exact(20.0))
                        .column(Column::initial(40.0))
                        .column(Column::initial(200.0).at_least(80.0).clip(true))
                        .column(Column::remainder().clip(true))
                        .header(HEADER_HEIGHT, |mut h| {
                            h.col(|ui| {
                                plain_header(ui, p, "#");
                            });
                            h.col(|ui| {
                                plain_header(ui, p, tr!("Type"));
                            });
                            h.col(|ui| {
                                plain_header(ui, p, tr!("Steam ID / IP"));
                            });
                            h.col(|ui| {
                                plain_header(ui, p, tr!("Duration"));
                            });
                        })
                        .body(|body| {
                            body.rows(ROW_HEIGHT, shown.len(), |mut row| {
                                let i = shown[row.index()];
                                let b = &s.bans[i];
                                row.set_selected(selected == Some(i));
                                row.col(|ui| {
                                    ui.label(format!("{:02}", i + 1));
                                });
                                row.col(|ui| {
                                    ui.label(if b.is_ip { tr!("IP") } else { "ID" });
                                });
                                row.col(|ui| {
                                    ui.add(
                                        Label::new(&b.ident).wrap_mode(fit(ui)).selectable(false),
                                    );
                                });
                                row.col(|ui| {
                                    ui.label(&b.duration);
                                });
                                if row.response().clicked() {
                                    clicked = Some(i);
                                }
                            });
                        });
                    if clicked.is_some() {
                        s.ban_selected = clicked;
                    }
                });
            });
    }

    fn change_level_tab(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        idx: usize,
        actions: &mut Vec<Action>,
    ) {
        // An open dialog (the "Change level to …?" question) keeps the keys.
        let keys = self.dialog.is_none();
        let kick_all = &mut self.settings.kick_all_on_map_change;
        let with_admin_plugin = &mut self.settings.change_level_with_admin_plugin;
        let s = &mut self.servers[idx];
        let id = s.id;
        let current = s.info.as_ref().map(|i| i.map.clone()).unwrap_or_default();

        // HLSW layout: search and map grid left, Update / Change Level / Kick all on the right.
        egui::Panel::right("map_controls")
            .frame(Frame::new().inner_margin(Margin {
                left: 8,
                ..Default::default()
            }))
            .show_separator_line(false)
            .exact_size(170.0)
            .show(ui, |ui| {
                if ui
                    .add(Button::new(tr!("Update")).min_size(egui::vec2(150.0, 20.0)))
                    .clicked()
                {
                    actions.push(Action::FetchMaps(id));
                }
                ui.add_space(4.0);
                let target = s.map_selected.clone();
                if ui
                    .add_enabled(
                        target.is_some(),
                        Button::new(tr!("Change Level")).min_size(egui::vec2(150.0, 20.0)),
                    )
                    .clicked()
                    && let Some(map) = target
                {
                    actions.push(Action::ChangeLevel(id, map));
                }
                if ui
                    .checkbox(kick_all, tr!("Kick all on map\nchange"))
                    .changed()
                {
                    actions.push(Action::SaveConfig);
                }
                if let Some(cmd) = s.admin_map_cmd()
                    && ui
                        .checkbox(with_admin_plugin, tr!("Change with {command}", command = cmd))
                        .on_hover_text(tr!(
                            "The admin plugin announces the change to the players, logs it and changes the level a few seconds later."
                        ))
                        .changed()
                {
                    actions.push(Action::SaveConfig);
                }
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(tr!("Current:")).color(p.weak_text));
                    ui.label(RichText::new(&current).color(p.red));
                });
                if !s.maps_status.is_empty() {
                    ui.add(Label::new(RichText::new(&s.maps_status).color(p.weak_text)).wrap());
                }
            });

        egui::CentralPanel::default()
            .frame(Frame::new())
            .show(ui, |ui| {
                let ctx = ui.ctx().clone();
                let mut search_enter = false;
                let mut shown: Vec<usize> = Vec::new();
                ui.horizontal(|ui| {
                    ui.label(tr!("Search:"));
                    let field = ui
                        .add(
                            TextEdit::singleline(&mut s.map_search)
                                .align(egui::Align2::LEFT_CENTER)
                                .hint_text(tr!("Map name, * and ? allowed"))
                                .desired_width(200.0),
                        )
                        .with_edit_menu();
                    search_enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    if !s.map_search.is_empty() && ui.button(tr!("Clear")).clicked() {
                        s.map_search.clear();
                    }
                    shown = (0..s.maps.len())
                        .filter(|&i| map_matches(&s.map_search, &s.maps[i]))
                        .collect();
                    if !s.map_search.trim().is_empty() {
                        ui.label(
                            RichText::new(tr!(
                                "{shown} of {count} maps",
                                shown = shown.len(),
                                count = s.maps.len()
                            ))
                            .color(p.weak_text),
                        );
                    }
                });
                ui.add_space(4.0);

                let selected_pos = |s: &Server| {
                    s.map_selected
                        .as_ref()
                        .and_then(|m| shown.iter().position(|&i| s.maps[i] == *m))
                };
                // Enter in the search field picks the first hit, then the arrow keys and
                // Enter work in the grid.
                if search_enter && !shown.is_empty() {
                    if selected_pos(s).is_none() {
                        s.map_selected = Some(s.maps[shown[0]].clone());
                    }
                    set_active_list(&ctx, "maps");
                }

                list_frame(ui, p, |ui| {
                    if shown.is_empty() {
                        if !s.maps.is_empty() {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(tr!("No map matches the search.")).color(p.weak_text),
                            );
                        }
                        return;
                    }
                    let font = egui::TextStyle::Body.resolve(ui.style());
                    let widest = ctx.fonts_mut(|f| {
                        shown
                            .iter()
                            .map(|&i| {
                                f.layout_no_wrap(s.maps[i].clone(), font.clone(), p.text)
                                    .size()
                                    .x
                            })
                            .fold(0.0, f32::max)
                    });
                    // As many columns as fit; the scroll bar keeps its place at the right.
                    let width =
                        (ui.available_width() - ui.spacing().scroll.bar_width - 2.0).max(1.0);
                    let cols = ((width / (widest + 16.0).max(60.0)) as usize).max(1);
                    let cell_w = width / cols as f32;
                    let rows = shown.len().div_ceil(cols);
                    // Column by column: top to bottom, then the next column to the right.
                    let at_cell = |r: usize, c: usize| c * rows + r;

                    // Arrow keys move in the grid, Home / End jump, Enter changes the level (not the
                    // Enter that just left the search field).
                    let mut moved = None;
                    if keys
                        && !search_enter
                        && active_list(&ctx) == "maps"
                        && !ctx.text_edit_focused()
                    {
                        let last = shown.len() - 1;
                        let pos = selected_pos(s);
                        let (step, enter) = ctx.input(|i| {
                            if i.modifiers.command || i.modifiers.alt {
                                return (None, false);
                            }
                            let at = pos.unwrap_or(0);
                            let step = if pos.is_none()
                                && [
                                    Key::ArrowLeft,
                                    Key::ArrowRight,
                                    Key::ArrowUp,
                                    Key::ArrowDown,
                                ]
                                .iter()
                                .any(|&k| i.key_pressed(k))
                            {
                                Some(0)
                            } else if i.key_pressed(Key::ArrowDown) {
                                Some((at + 1).min(last))
                            } else if i.key_pressed(Key::ArrowUp) {
                                Some(at.saturating_sub(1))
                            } else if i.key_pressed(Key::ArrowRight) {
                                Some(if at + rows <= last { at + rows } else { at })
                            } else if i.key_pressed(Key::ArrowLeft) {
                                Some(at.checked_sub(rows).unwrap_or(at))
                            } else if i.key_pressed(Key::Home) {
                                Some(0)
                            } else if i.key_pressed(Key::End) {
                                Some(last)
                            } else {
                                None
                            };
                            (step, i.key_pressed(Key::Enter))
                        });
                        if let Some(to) = step {
                            s.map_selected = Some(s.maps[shown[to]].clone());
                            moved = Some(to);
                        }
                        if enter && let Some(m) = s.map_selected.clone() {
                            actions.push(Action::ChangeLevel(id, m));
                        }
                    }

                    let selected = s.map_selected.clone();
                    let mut clicked = None;
                    // Rows of exactly ROW_HEIGHT, so `show_rows` knows where each one is.
                    ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                    egui::ScrollArea::vertical()
                        .id_salt("maps_grid")
                        .auto_shrink(false)
                        .show_rows(ui, ROW_HEIGHT, rows, |ui, range| {
                            let left = ui.max_rect().left();
                            let top = ui.max_rect().top() - range.start as f32 * ROW_HEIGHT;
                            if let Some(to) = moved {
                                let rect = egui::Rect::from_min_size(
                                    egui::pos2(left, top + (to % rows) as f32 * ROW_HEIGHT),
                                    egui::vec2(cell_w, ROW_HEIGHT),
                                );
                                ui.scroll_to_rect(rect, None);
                            }
                            for r in range {
                                let (row, _) = ui.allocate_exact_size(
                                    egui::vec2(width, ROW_HEIGHT),
                                    Sense::hover(),
                                );
                                for (c, &i) in (0..cols)
                                    .filter_map(|c| shown.get(at_cell(r, c)).map(|i| (c, i)))
                                {
                                    let m = &s.maps[i];
                                    let is_selected = selected.as_deref() == Some(m.as_str());
                                    let rect = egui::Rect::from_min_size(
                                        row.min + egui::vec2(c as f32 * cell_w, 0.0),
                                        egui::vec2(cell_w, ROW_HEIGHT),
                                    );
                                    let resp = ui.interact(
                                        rect,
                                        ui.scope_id().with(("map", m)),
                                        Sense::click(),
                                    );
                                    resp.widget_info(|| {
                                        egui::WidgetInfo::selected(
                                            egui::Role::ListBoxOption,
                                            true,
                                            is_selected,
                                            m,
                                        )
                                    });
                                    let painter = ui.painter_at(rect);
                                    let color = if is_selected {
                                        painter.rect_filled(rect, 0.0, p.selection_bg);
                                        p.selection_text
                                    } else {
                                        if resp.hovered() {
                                            painter.rect_filled(rect, 0.0, p.hover_bg);
                                        }
                                        if *m == current {
                                            ui.visuals().strong_text_color()
                                        } else {
                                            p.text
                                        }
                                    };
                                    painter.text(
                                        egui::pos2(rect.left() + 4.0, rect.center().y),
                                        egui::Align2::LEFT_CENTER,
                                        m,
                                        font.clone(),
                                        color,
                                    );
                                    if resp.clicked() {
                                        clicked = Some(m.clone());
                                    }
                                    if resp.double_clicked() {
                                        actions.push(Action::ChangeLevel(id, m.clone()));
                                    }
                                }
                            }
                        });
                    if clicked.is_some() {
                        s.map_selected = clicked;
                        set_active_list(&ctx, "maps");
                    }
                });
            });
    }

    /// Results of the Find window: server and a description of the hit.
    fn find_results(&self) -> Vec<(ServerId, String)> {
        let Some(find) = &self.find else {
            return Vec::new();
        };
        let needle = find.text.trim().to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for s in &self.servers {
            let server = s
                .info
                .as_ref()
                .map(|i| i.name.clone())
                .unwrap_or_else(|| s.address.to_string());
            match find.kind {
                FindKind::Player => {
                    for p in s
                        .players
                        .iter()
                        .filter(|p| p.name.to_lowercase().contains(&needle))
                    {
                        out.push((s.id, format!("{}  —  {server}", p.name)));
                    }
                }
                FindKind::Rule => {
                    for r in s.rules.iter().filter(|r| {
                        r.key.to_lowercase().contains(&needle)
                            || r.value.to_lowercase().contains(&needle)
                    }) {
                        out.push((s.id, format!("{} = {}  —  {server}", r.key, r.value)));
                    }
                }
            }
        }
        out
    }

    fn save_iddb(&mut self) {
        self.iddb_dirty = false;
        self.iddb_saved = Instant::now();
        if let Err(e) = self.iddb.save() {
            self.status_message = tr!("Could not save the Global ID Database: {e}", e = e);
        }
    }

    /// "Global Player ID Database Editor" (File menu, Ctrl+W).
    fn iddb_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(ed) = &mut self.iddb_editor else {
            return;
        };
        let db = &mut self.iddb;
        let p = self.settings.theme.palette();
        let mut open = true;
        let mut changed = false;
        NativeWindow::new("iddb", tr!("Global Player ID Database Editor"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([680.0, 440.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui.button(tr!("Import banned.cfg...")).clicked() {
                        actions.push(Action::IdDbImport);
                    }
                    if ui.button(tr!("Export banned.cfg...")).clicked() {
                        actions.push(Action::IdDbExport);
                    }
                    if ui
                        .add_enabled(ed.selected.is_some(), Button::new(tr!("Delete")))
                        .clicked()
                        && let Some(id) = ed.selected.take()
                    {
                        db.entries.remove(&id);
                        changed = true;
                    }
                    ui.checkbox(&mut ed.hide_auto, tr!("Hide Auto Added"));
                });
                ui.horizontal(|ui| {
                    ui.label(tr!("Filter:"));
                    ui.add(
                        TextEdit::singleline(&mut ed.filter)
                            .align(egui::Align2::LEFT_CENTER)
                            .hint_text(tr!("ID, name or comment"))
                            .desired_width(240.0),
                    )
                    .with_edit_menu();
                    ui.label(
                        RichText::new(tr!("{count} entries", count = db.entries.len()))
                            .color(ui.visuals().weak_text_color()),
                    );
                });
                ui.add_space(4.0);

                // Edit form at the bottom, the list fills the rest.
                egui::Panel::bottom("iddb_form")
                    .show_separator_line(false)
                    .show(ui, |ui| {
                        ui.add_space(6.0);
                        egui::Grid::new("iddb_form_grid")
                            .num_columns(2)
                            .spacing([8.0, 4.0])
                            .show(ui, |ui| {
                                ui.label(tr!("Global ID:"));
                                ui.horizontal(|ui| {
                                    ui.add(
                                        TextEdit::singleline(&mut ed.id)
                                            .align(egui::Align2::LEFT_CENTER)
                                            .hint_text("STEAM_0:0:11101")
                                            .desired_width(200.0),
                                    )
                                    .with_edit_menu();
                                    ui.label(tr!("Type:"));
                                    crate::theme::combo("iddb_kind")
                                        .selected_text(crate::i18n::t(ed.kind.name()))
                                        .show_ui(ui, |ui| {
                                            let mut find = TypeAhead::begin(ui);
                                            for k in IdKind::ALL {
                                                let text = crate::i18n::t(k.name());
                                                let r = ui.selectable_value(&mut ed.kind, k, text);
                                                find.item(&r, text);
                                            }
                                            find.finish(ui);
                                        });
                                    ui.checkbox(&mut ed.banned, tr!("Banned"));
                                });
                                ui.end_row();
                                ui.label(tr!("Names:"));
                                ui.add(
                                    TextEdit::singleline(&mut ed.names)
                                        .align(egui::Align2::LEFT_CENTER)
                                        .hint_text(tr!("comma separated"))
                                        .desired_width(f32::INFINITY),
                                )
                                .with_edit_menu();
                                ui.end_row();
                                ui.label(tr!("Comment:"));
                                ui.add(
                                    TextEdit::singleline(&mut ed.comment)
                                        .align(egui::Align2::LEFT_CENTER)
                                        .desired_width(f32::INFINITY),
                                )
                                .with_edit_menu();
                                ui.end_row();
                            });
                        ui.horizontal(|ui| {
                            let key = iddb::normalize(&ed.id);
                            let exists = key.as_ref().is_some_and(|k| db.entries.contains_key(k));
                            let entry = |ed: &IdDbEditor| IdEntry {
                                names: ed
                                    .names
                                    .split(',')
                                    .map(|n| n.trim().to_string())
                                    .filter(|n| !n.is_empty())
                                    .collect(),
                                kind: ed.kind,
                                comment: ed.comment.trim().to_string(),
                                banned: ed.banned,
                                auto: false,
                            };
                            if ui
                                .add_enabled(
                                    key.is_some() && !exists,
                                    Button::new(tr!("Add")).min_size(egui::vec2(80.0, 18.0)),
                                )
                                .clicked()
                                && let Some(k) = key.clone()
                            {
                                db.entries.insert(k.clone(), entry(ed));
                                ed.selected = Some(k.clone());
                                ed.id = k;
                                changed = true;
                            }
                            if ui
                                .add_enabled(
                                    exists,
                                    Button::new(tr!("Apply")).min_size(egui::vec2(80.0, 18.0)),
                                )
                                .clicked()
                                && let Some(k) = key.clone()
                            {
                                db.entries.insert(k.clone(), entry(ed));
                                ed.selected = Some(k);
                                changed = true;
                            }
                            if key.is_none() && !ed.id.trim().is_empty() {
                                ui.label(
                                    RichText::new(tr!("Not a valid Steam ID"))
                                        .color(ui.visuals().warn_fg_color),
                                );
                            } else if !ed.message.is_empty() {
                                ui.label(&ed.message);
                            }
                        });
                    });

                let needle = ed.filter.trim().to_lowercase();
                let rows: Vec<(&String, &IdEntry)> = db
                    .entries
                    .iter()
                    .filter(|(_, e)| !(ed.hide_auto && e.auto))
                    .filter(|(id, e)| {
                        needle.is_empty()
                            || id.to_lowercase().contains(&needle)
                            || e.names.iter().any(|n| n.to_lowercase().contains(&needle))
                            || e.comment.to_lowercase().contains(&needle)
                    })
                    .collect();
                let mut clicked = None;
                styled_table(ui, "iddb_table")
                    .sense(Sense::click())
                    .column(Column::initial(150.0).at_least(130.0).clip(true))
                    .column(Column::initial(70.0).at_least(60.0).clip(true))
                    .column(Column::initial(200.0).at_least(160.0).clip(true))
                    .column(Column::initial(60.0).at_least(50.0))
                    .column(Column::remainder().at_least(80.0).clip(true))
                    .header(HEADER_HEIGHT, |mut h| {
                        for t in [
                            tr!("Global ID"),
                            tr!("Type"),
                            tr!("Names"),
                            tr!("Banned"),
                            tr!("Comment"),
                        ] {
                            h.col(|ui| {
                                plain_header(ui, &p, t);
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(ROW_HEIGHT, rows.len(), |mut row| {
                            let (id, e) = rows[row.index()];
                            row.set_selected(ed.selected.as_ref() == Some(id));
                            let color = e.kind.color().map(|[r, g, b]| Color32::from_rgb(r, g, b));
                            row.col(|ui| {
                                ui.add(Label::new(id.as_str()).selectable(false));
                            });
                            row.col(|ui| {
                                let t = RichText::new(crate::i18n::t(e.kind.name()));
                                ui.add(
                                    Label::new(match color {
                                        Some(c) => t.color(c),
                                        None => t,
                                    })
                                    .selectable(false),
                                );
                            });
                            row.col(|ui| {
                                ui.add(Label::new(e.names_text()).selectable(false));
                            });
                            row.col(|ui| {
                                if e.banned {
                                    ui.add(Label::new(tr!("Yes")).selectable(false));
                                }
                            });
                            row.col(|ui| {
                                ui.add(Label::new(e.comment.as_str()).selectable(false));
                            });
                            if row.response().clicked() {
                                clicked = Some(id.clone());
                            }
                        });
                    });
                if let Some(id) = clicked {
                    ed.select(db, &id);
                }
            });
        if changed {
            self.iddb_dirty = true;
            self.save_iddb();
        }
        if !open {
            self.iddb_editor = None;
        }
    }

    fn find_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let results = self.find_results();
        let Some(find) = &mut self.find else { return };
        let mut open = true;
        let title = match find.kind {
            FindKind::Player => tr!("Find player"),
            FindKind::Rule => tr!("Find rule"),
        };
        NativeWindow::new("find", title)
            .open(&mut open)
            .collapsible(false)
            .default_width(380.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(tr!("Find what:"));
                    let r = ui
                        .add(
                            TextEdit::singleline(&mut find.text)
                                .align(egui::Align2::LEFT_CENTER)
                                .desired_width(200.0),
                        )
                        .with_edit_menu();
                    if find.focus {
                        r.request_focus();
                        find.focus = false;
                    }
                    if r.changed() {
                        find.pos = None;
                    }
                    if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        actions.push(Action::FindNext);
                        find.focus = true;
                    }
                    if ui.button(tr!("Find Next\tF3")).clicked() {
                        actions.push(Action::FindNext);
                    }
                });
                ui.label(
                    RichText::new(tr!(
                        "{count} found in all servers of the list",
                        count = results.len()
                    ))
                    .color(ui.visuals().weak_text_color()),
                );
                ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                    for (n, (_, text)) in results.iter().enumerate() {
                        if ui.selectable_label(find.pos == Some(n), text).clicked() {
                            // FindNext moves on by one: start just before this hit.
                            find.pos = n.checked_sub(1);
                            actions.push(Action::FindNext);
                        }
                    }
                });
            });
        if !open {
            self.find = None;
        }
    }

    /// "Server List Filter Properties" (HLSW's Filter / Advanced Filter).
    fn filter_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        use crate::filter::{PasswordFilter, Range, ServerFilter};
        if !self.show_filter {
            return;
        }
        let mut open = true;
        let mut close = false;
        let f = &mut self.settings.filter;
        NativeWindow::new("filter", tr!("Server List Filter Properties"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(420.0)
            .show(ctx, |ui| {
                ui.checkbox(&mut f.enabled, tr!("Filter on"));
                ui.add_space(4.0);
                ui.add_enabled_ui(f.enabled, |ui| {
                    ui.checkbox(
                        &mut f.hide_timeout,
                        tr!("Hide servers that do not answer (timeout)"),
                    );
                    egui::Grid::new("filter_grid")
                        .num_columns(4)
                        .spacing([8.0, 5.0])
                        .show(ui, |ui| {
                            ui.label(tr!("Maximum ping:"));
                            ui.horizontal(|ui| {
                                ui.add(egui::DragValue::new(&mut f.max_ping).range(0..=999));
                                ui.label(tr!("ms (0 = off)"));
                            });
                            ui.end_row();
                            ui.label(tr!("Password"));
                            crate::theme::combo("filter_password")
                                .selected_text(match f.password {
                                    PasswordFilter::Any => tr!("Any"),
                                    PasswordFilter::Without => tr!("Without password"),
                                    PasswordFilter::With => tr!("With password"),
                                })
                                .show_ui(ui, |ui| {
                                    let mut find = TypeAhead::begin(ui);
                                    for (v, text) in [
                                        (PasswordFilter::Any, tr!("Any")),
                                        (PasswordFilter::Without, tr!("Without password")),
                                        (PasswordFilter::With, tr!("With password")),
                                    ] {
                                        let r = ui.selectable_value(&mut f.password, v, text);
                                        find.item(&r, text);
                                    }
                                    find.finish(ui);
                                });
                            ui.end_row();
                            for (label, value, hint) in [
                                (tr!("Game:"), &mut f.game, tr!("e.g. cstrike, CS:S, TF2")),
                                (tr!("Map:"), &mut f.map, tr!("e.g. de_, cs_office")),
                                (tr!("Country:"), &mut f.country, tr!("e.g. DE, AT, CH")),
                                (tr!("AddOns:"), &mut f.addons, tr!("e.g. AMXX, SourceMod")),
                            ] {
                                ui.label(label);
                                ui.add(
                                    TextEdit::singleline(value)
                                        .align(egui::Align2::LEFT_CENTER)
                                        .hint_text(hint)
                                        .desired_width(220.0),
                                )
                                .with_edit_menu();
                                ui.end_row();
                            }
                        });
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(tr!("Several values separated by commas; 0 = no limit."))
                            .color(ui.visuals().weak_text_color()),
                    );
                    ui.add_space(4.0);
                    egui::Grid::new("filter_ranges")
                        .num_columns(3)
                        .spacing([8.0, 5.0])
                        .show(ui, |ui| {
                            ui.label("");
                            ui.label(tr!("min"));
                            ui.label(tr!("max"));
                            ui.end_row();
                            let range = |ui: &mut Ui, label: &str, r: &mut Range| {
                                ui.label(label);
                                ui.add(egui::DragValue::new(&mut r.min).range(0..=9999));
                                ui.add(egui::DragValue::new(&mut r.max).range(0..=9999));
                                ui.end_row();
                            };
                            range(ui, tr!("Players:"), &mut f.players);
                            range(ui, tr!("Slots:"), &mut f.slots);
                            range(ui, tr!("Free Slots:"), &mut f.free_slots);
                            range(ui, tr!("Time Limit:"), &mut f.time_limit);
                            range(ui, tr!("Frag Limit:"), &mut f.frag_limit);
                            range(ui, tr!("Round Limit:"), &mut f.round_limit);
                            range(ui, tr!("Team Score:"), &mut f.team_score);
                        });
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(Button::new(tr!("Reset")).min_size(egui::vec2(75.0, 22.0)))
                        .clicked()
                    {
                        *f = ServerFilter {
                            enabled: f.enabled,
                            ..Default::default()
                        };
                    }
                    if ui
                        .add(Button::new(tr!("Close")).min_size(egui::vec2(75.0, 22.0)))
                        .clicked()
                    {
                        close = true;
                    }
                });
            });
        if !open || close {
            self.show_filter = false;
            actions.push(Action::SaveConfig);
        }
    }

    /// HLSW's "Connecting..." window while waiting for a free slot.
    fn wait_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some((id, since)) = self.waiting else {
            return;
        };
        let Some(s) = self.server(id) else { return };
        let info = s.info.as_ref();
        let name = info.map(|i| i.name.clone()).unwrap_or_default();
        let map = info.map(|i| i.map.clone()).unwrap_or_default();
        let players = s.players_text();
        let ping = s.ping.map(|p| format!("{p} ms")).unwrap_or_default();
        let waited = since.elapsed().as_secs();
        let mut open = true;
        NativeWindow::new("connecting", tr!("Connecting..."))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(320.0)
            .show(ctx, |ui| {
                egui::Grid::new("wait_for_slot")
                    .num_columns(2)
                    .spacing([10.0, 4.0])
                    .show(ui, |ui| {
                        for (label, value) in [
                            (tr!("Name:"), name),
                            (tr!("Map:"), map),
                            (tr!("Players:"), players),
                            (tr!("Ping:"), ping),
                            (
                                tr!("Time:"),
                                format!("{:02}:{:02}", waited / 60, waited % 60),
                            ),
                            (tr!("Status:"), tr!("Waiting for free slot").to_string()),
                        ] {
                            ui.label(RichText::new(label).color(ui.visuals().weak_text_color()));
                            ui.label(value);
                            ui.end_row();
                        }
                        ui.label(
                            RichText::new(tr!("Password:")).color(ui.visuals().weak_text_color()),
                        );
                        password_field(ui, &mut self.join_password, self.hide_join_password, 160.0);
                        ui.end_row();
                    });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(Button::new(tr!("Connect now")).min_size(egui::vec2(90.0, 22.0)))
                        .clicked()
                    {
                        actions.push(Action::ConnectNow(id));
                    }
                    if ui
                        .add(Button::new(tr!("Cancel")).min_size(egui::vec2(75.0, 22.0)))
                        .clicked()
                    {
                        actions.push(Action::CancelWait);
                    }
                });
            });
        if !open {
            actions.push(Action::CancelWait);
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    /// "A new version of openHLSW is available" after the check at start. The download page
    /// is opened without showing its address anywhere.
    /// "? → Check for updates..." and the link in About. A check still running from the
    /// start answers it.
    fn check_updates(&mut self) {
        self.about_update = None;
        if self.update_checking.replace(true).is_none() {
            worker::spawn_update_check(&self.notifier, HOMEPAGE);
        }
    }

    /// The package of the latest release that fits this installation (see
    /// [`crate::update::this_package`]), if the release has it.
    fn update_package(&self) -> Option<String> {
        let latest = self.latest_release.as_ref()?;
        let (a, b, c) = crate::update::parse_version(&latest.tag)?;
        crate::update::asset_for(
            crate::update::this_package(),
            &format!("{a}.{b}.{c}"),
            std::env::consts::OS,
            std::env::consts::ARCH,
            &latest.assets,
        )
    }

    /// "Download now": fetches the fitting package into the Downloads folder in the
    /// background; the About window shows the progress and the result.
    fn start_update_download(&mut self) {
        if matches!(self.update_download, Some(UpdateDownload::Running(_))) {
            return;
        }
        let (Some(latest), Some(name)) = (&self.latest_release, self.update_package()) else {
            return;
        };
        let Some(dir) = crate::update::download_dir() else {
            self.update_download = Some(UpdateDownload::Failed("no Downloads folder".into()));
            return;
        };
        worker::spawn_update_download(
            &self.notifier,
            HOMEPAGE,
            latest.tag.clone(),
            name.clone(),
            dir,
        );
        self.update_download = Some(UpdateDownload::Running(name));
    }

    fn update_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        use crate::update::Outcome;
        let has_package = self.update_package().is_some();
        let Some((outcome, skip)) = &mut self.update_offer else {
            return;
        };
        // Only the check at start comes here; the one from the menu answers in About.
        let Outcome::Offer(version) = outcome else {
            self.update_offer = None;
            return;
        };
        let version = version.clone();
        let mut open = true;
        let mut download = false;
        let mut download_now = false;
        let mut later = false;
        NativeWindow::new("update", tr!("Update available"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(380.0)
            .show(ctx, |ui| {
                ui.add(
                    Label::new(tr!(
                        "A new version of openHLSW is available (v{new}). You are using v{current}.",
                        new = version,
                        current = crate::update::CURRENT
                    ))
                    .wrap(),
                );
                ui.add_space(6.0);
                ui.checkbox(skip, tr!("Don't remind me about this version"));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if has_package {
                        download_now = ui
                            .add(Button::new(tr!("Download now")).min_size(egui::vec2(90.0, 22.0)))
                            .clicked();
                    }
                    download = ui
                        .add(
                            Button::new(tr!("Open the download page"))
                                .min_size(egui::vec2(90.0, 22.0)),
                        )
                        .clicked();
                    later = ui
                        .add(Button::new(tr!("Later")).min_size(egui::vec2(75.0, 22.0)))
                        .clicked();
                });
            });
        if !(download || download_now || later || !open) {
            return;
        }
        if *skip {
            self.settings.skipped_update = version.clone();
            if let Some(dialog) = &mut self.settings_dialog {
                dialog.draft.skipped_update = version.clone();
            }
            actions.push(Action::SaveConfig);
        }
        if download && let Err(e) = open_url(&crate::update::releases_page(HOMEPAGE)) {
            self.status_message = tr!("Could not open the download page: {e}", e = e);
        }
        if download_now {
            // About shows the progress and the buttons to open the package.
            self.show_about = true;
            self.about_update = Some(Outcome::Offer(version));
            self.start_update_download();
        }
        self.update_offer = None;
    }

    fn dialogs(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        self.iddb_window(ctx, actions);
        self.wait_window(ctx, actions);
        self.update_window(ctx, actions);
        self.filter_window(ctx, actions);
        self.find_window(ctx, actions);
        self.menu_dialog(ctx, actions);
        self.trace_window(ctx);
        self.console_window(ctx, actions);
        let upnp_status = self.port_mapping_status();
        let mcp_status = self.mcp_status();
        if let Some(dialog) = &mut self.settings_dialog {
            dialog.upnp_status = upnp_status;
            dialog.mcp_status = mcp_status;
            let p = self.settings.theme.palette();
            let addresses: Vec<String> =
                self.servers.iter().map(|s| s.address.to_string()).collect();
            match dialog.show(
                ctx,
                &p,
                &self.settings,
                &addresses,
                self.game_icons.as_ref(),
            ) {
                DialogResult::Open => {}
                DialogResult::Apply(new) => actions.push(Action::ApplySettings(Box::new(new))),
                DialogResult::Ok(new) => {
                    actions.push(Action::ApplySettings(Box::new(new)));
                    self.settings_dialog = None;
                }
                DialogResult::Cancel => self.settings_dialog = None,
            }
        }

        let mut show_about = self.show_about;
        if show_about && self.about_icon.is_none() {
            self.about_icon = Some(ctx.load_texture(
                "about_icon",
                egui::ColorImage::from_rgba_unmultiplied([64, 64], game_icons::APP_ICON_RGBA),
                egui::TextureOptions::LINEAR,
            ));
        }
        let icon = self.about_icon.clone();
        let mut close = false;
        let mut open_license = false;
        let mut update_click = None;
        let update_package = self.update_package();
        let download = DownloadView {
            package: update_package.as_deref(),
            state: self.update_download.as_ref(),
        };
        let update = match (&self.about_update, self.update_checking) {
            _ if crate::update::package_managed() => UpdateStatus::PackageManager,
            (_, Some(true)) => UpdateStatus::Checking,
            (Some(outcome), _) => UpdateStatus::Done(outcome),
            (None, _) => UpdateStatus::NotChecked,
        };
        NativeWindow::new("about", tr!("About openHLSW"))
            .open(&mut show_about)
            .collapsible(false)
            .resizable(false)
            .default_width(400.0)
            .margin(0)
            .show(ctx, |ui| {
                about_view(
                    ui,
                    icon.as_ref(),
                    &mut close,
                    &mut open_license,
                    update,
                    download,
                    &mut update_click,
                    actions,
                );
            });
        if close {
            show_about = false;
        }
        if !show_about {
            self.about_update = None;
            if !matches!(self.update_download, Some(UpdateDownload::Running(_))) {
                self.update_download = None;
            }
        }
        match update_click {
            Some(UpdateClick::Check) => self.check_updates(),
            Some(UpdateClick::DownloadPage) => {
                if let Err(e) = open_url(&crate::update::releases_page(HOMEPAGE)) {
                    self.status_message = tr!("Could not open the download page: {e}", e = e);
                }
            }
            Some(UpdateClick::DownloadNow) => self.start_update_download(),
            Some(UpdateClick::OpenFile) => {
                if let Some(UpdateDownload::Done(path)) = &self.update_download
                    && let Err(e) = open_url(&path.to_string_lossy())
                {
                    self.status_message =
                        tr!("Could not open {dir}: {e}", dir = path.display(), e = e);
                }
            }
            Some(UpdateClick::ShowFolder) => {
                if let Some(UpdateDownload::Done(path)) = &self.update_download
                    && let Some(dir) = path.parent()
                    && let Err(e) = open_url(&dir.to_string_lossy())
                {
                    self.status_message =
                        tr!("Could not open {dir}: {e}", dir = dir.display(), e = e);
                }
            }
            None => {}
        }
        if open_license {
            self.show_license = true;
        }
        self.show_about = show_about;

        let mut show_license = self.show_license;
        NativeWindow::new("license", tr!("License"))
            .open(&mut show_license)
            .collapsible(false)
            .resizable(true)
            .default_size([620.0, 520.0])
            .show(ctx, license_view);
        self.show_license = show_license;

        let mut close = false;
        if let Some((id, text)) = &mut self.editing_comment {
            let id = *id;
            let mut open = true;
            NativeWindow::new("comment", tr!("Comment"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    let r = ui
                        .add(
                            TextEdit::singleline(text)
                                .align(egui::Align2::LEFT_CENTER)
                                .desired_width(260.0),
                        )
                        .with_edit_menu();
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    if !enter {
                        r.request_focus();
                    }
                    ui.horizontal(|ui| {
                        if ui.button(tr!("OK")).clicked() || enter {
                            if let Some(s) = self.servers.iter_mut().find(|s| s.id == id) {
                                s.comment = text.trim().to_string();
                            }
                            actions.push(Action::SaveConfig);
                            close = true;
                        }
                        if ui.button(tr!("Cancel")).clicked() {
                            close = true;
                        }
                    });
                });
            if !open {
                close = true;
            }
        }
        if close {
            self.editing_comment = None;
        }
    }
}

// --------------------------------------------------------------------------
// Widgets
// --------------------------------------------------------------------------

/// White list-view area with the thin Windows border.
pub(crate) fn list_frame<R>(ui: &mut Ui, p: &Palette, add: impl FnOnce(&mut Ui) -> R) -> R {
    list_frame_with(ui, p, p.list_bg, add)
}

pub(crate) fn list_frame_with<R>(
    ui: &mut Ui,
    p: &Palette,
    fill: Color32,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, p.list_border))
        .inner_margin(1)
        .show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            // Nothing inside (header cells, row highlights) may paint over the border line.
            let inside = ui.max_rect().intersect(ui.clip_rect());
            ui.set_clip_rect(inside);
            add(ui)
        })
        .inner
}

/// Windows-style group box with the title sitting on the top border.
pub(crate) fn group_box(
    ui: &mut Ui,
    p: &Palette,
    title: &str,
    width: f32,
    add: impl FnOnce(&mut Ui),
) {
    let response = Frame::new()
        .stroke(Stroke::new(1.0, p.group_border))
        .inner_margin(Margin {
            left: 8,
            right: 8,
            top: 10,
            bottom: 6,
        })
        .outer_margin(Margin {
            top: 6,
            ..Default::default()
        })
        .show(ui, |ui| {
            ui.set_width(width);
            // Rows as close together as in HLSW's dialogs.
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.vertical(|ui| add(ui));
        })
        .response;
    let galley = WidgetText::from(title).into_galley(
        ui,
        Some(TextWrapMode::Extend),
        f32::INFINITY,
        TextStyle::Body,
    );
    let pos = egui::pos2(
        response.rect.left() + 6.0,
        response.rect.top() + 6.0 - galley.size().y / 2.0,
    );
    let bg = egui::Rect::from_min_size(
        pos - egui::vec2(2.0, 0.0),
        galley.size() + egui::vec2(4.0, 0.0),
    );
    ui.painter().rect_filled(bg, 0.0, p.window);
    ui.painter().galley(pos, galley, p.text);
}

/// Puts the current player name first in the list of names used before (at most 20).
fn remember_player_name(settings: &mut Settings) {
    let name = settings.player_name.trim().to_string();
    if name.is_empty() {
        return;
    }
    settings.player_names.retain(|n| *n != name);
    settings.player_names.insert(0, name);
    settings.player_names.truncate(20);
}

pub(crate) fn toolbar_separator(ui: &mut Ui, p: &Palette) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(6.0, 16.0), Sense::hover());
    ui.painter().vline(
        rect.center().x,
        rect.y_range(),
        Stroke::new(1.0, p.list_border),
    );
}

/// HLSW's flat bottom tabs: "Rcon Config | Console | Chat | …".
pub(crate) fn tab_strip<T: Copy + PartialEq>(
    ui: &mut Ui,
    p: &Palette,
    tabs: &[(&str, Option<T>)],
    current: T,
) -> Option<T> {
    let mut clicked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for &(title, tab) in tabs {
            let galley = WidgetText::from(crate::i18n::t(title)).into_galley(
                ui,
                Some(TextWrapMode::Extend),
                f32::INFINITY,
                TextStyle::Body,
            );
            let size = galley.size() + egui::vec2(8.0, 4.0);
            let sense = if tab.is_some() {
                Sense::click()
            } else {
                Sense::hover()
            };
            let (rect, resp) = ui.allocate_exact_size(size, sense);
            let selected = tab == Some(current);
            let painter = ui.painter();
            if selected {
                painter.rect_filled(rect, 0.0, p.list_bg);
                painter.rect_stroke(
                    rect,
                    0.0,
                    Stroke::new(1.0, p.list_border),
                    StrokeKind::Inside,
                );
            } else {
                if resp.hovered() && tab.is_some() {
                    painter.rect_filled(rect, 0.0, p.hover_bg);
                }
                painter.vline(
                    rect.right() - 0.5,
                    rect.y_range().shrink(3.0),
                    Stroke::new(1.0, p.list_border),
                );
            }
            let color = if tab.is_some() {
                p.text
            } else {
                p.disabled_text
            };
            painter.galley(rect.min + egui::vec2(4.0, 2.0), galley, color);
            if let Some(t) = tab {
                if resp.clicked() {
                    clicked = Some(t);
                }
            } else {
                resp.on_hover_text(tr!("Not implemented yet"));
            }
        }
    });
    clicked
}

/// Table with HLSW-style header (white, thin separators) and no grid lines in the body.
pub(crate) fn styled_table<'a>(ui: &'a mut Ui, id: &str) -> ListTable<'a> {
    ui.spacing_mut().item_spacing = egui::vec2(6.0, 0.0);
    ui.visuals_mut().widgets.noninteractive.bg_stroke = Stroke::NONE;
    // Selectable labels would swallow the clicks meant for the row (selection, context menu).
    ui.style_mut().interaction.selectable_labels = false;
    // The column width items of the header menu act on the table drawn right now; the
    // header cells count themselves (see [`header_cell`]).
    let (reset, fit_all, reset_column, fit_column, widths, saved) = ui.ctx().data_mut(|d| {
        d.insert_temp(egui::Id::unique("current_table"), id.to_owned());
        d.insert_temp(egui::Id::unique("table_clip"), ui.clip_rect());
        d.insert_temp(egui::Id::unique("header_column"), 0usize);
        (
            d.remove_temp::<bool>(egui::Id::unique(("reset_columns", id)))
                .unwrap_or(false),
            d.remove_temp::<bool>(egui::Id::unique(("fit_all_columns", id)))
                .unwrap_or(false),
            d.remove_temp::<usize>(egui::Id::unique(("reset_column", id))),
            // Lists that fit a column themselves have taken it already (`take_autosize`).
            d.remove_temp::<usize>(egui::Id::unique(("autosize", id))),
            d.get_temp_mut_or_default::<BTreeMap<String, Vec<f32>>>(egui::Id::unique(
                "header_widths",
            ))
            .get(id)
            .cloned()
            .unwrap_or_default(),
            // Only the first time this list is drawn in this run.
            d.get_temp_mut_or_default::<config::ColumnWidths>(egui::Id::unique(
                "saved_column_widths",
            ))
            .remove(id),
        )
    });
    let ctx = ui.ctx().clone();
    let table = TableBuilder::new(ui)
        .id_salt(id)
        .striped(false)
        .resizable(true)
        .auto_shrink(false)
        .min_scrolled_height(0.0)
        .cell_layout(Layout::left_to_right(Align::Center));
    // Resetting one column forgets all stored widths and keeps the other columns at the
    // width they have now.
    let mut saved = saved.unwrap_or_default();
    let keep = match reset_column {
        Some(col) if !reset => {
            table.reset();
            widths
                .into_iter()
                .enumerate()
                .map(|(i, w)| (i != col).then_some(w))
                .collect()
        }
        _ => Vec::new(),
    };
    if reset || reset_column.is_some() {
        saved.clear();
    } else if !saved.is_empty() {
        // The widths from the settings (see [`load_column_widths`]); other columns start
        // with their initial width.
        table.reset();
    }
    if reset {
        // Forget the stored widths: the columns start again with their initial width.
        table.reset();
    }
    ListTable {
        builder: table,
        fit_all,
        fit_column,
        keep,
        saved,
        keys: Vec::new(),
        id: id.to_owned(),
        ctx,
    }
}

/// Column widths saved in the settings: each list takes its own the first time it is drawn
/// (see [`styled_table`]).
fn load_column_widths(ctx: &egui::Context, widths: config::ColumnWidths) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("saved_column_widths"), widths));
}

/// Column widths of the lists drawn in this run, by column key (see [`ListTable::keyed_column`]).
/// The last column is left out, it takes the rest of the width.
fn current_column_widths(ctx: &egui::Context) -> config::ColumnWidths {
    ctx.data_mut(|d| {
        let keys = d
            .get_temp_mut_or_default::<BTreeMap<String, Vec<String>>>(egui::Id::unique(
                "column_keys",
            ))
            .clone();
        let widths = d.get_temp_mut_or_default::<BTreeMap<String, Vec<f32>>>(egui::Id::unique(
            "header_widths",
        ));
        keys.into_iter()
            .filter_map(|(id, keys)| {
                let w = widths.get(&id)?;
                let n = keys.len().min(w.len()).saturating_sub(1);
                Some((id, keys.into_iter().zip(w[..n].iter().copied()).collect()))
            })
            .collect()
    })
}

/// The column widths to save: those of the lists drawn in this run over the ones saved
/// before; a column not shown in this run (hidden, other game) keeps its saved width.
fn merge_column_widths(
    saved: &config::ColumnWidths,
    current: &config::ColumnWidths,
) -> config::ColumnWidths {
    let mut widths = saved.clone();
    for (id, w) in current {
        let list = widths.entry(id.clone()).or_default();
        list.extend(w.iter().map(|(k, w)| (k.clone(), *w)));
    }
    widths.retain(|_, w| !w.is_empty());
    widths
}

/// [`TableBuilder`] of a list that carries out the column width items of the header menu
/// on its columns (for one frame).
pub(crate) struct ListTable<'a> {
    builder: TableBuilder<'a>,
    /// "Fit all columns": every column as wide as its widest cell.
    fit_all: bool,
    /// "Fit column": this column as wide as its widest cell.
    fit_column: Option<usize>,
    /// "Reset column width": the width of every other column (empty: none).
    keep: Vec<Option<f32>>,
    /// Widths from the settings by column key, the first time the list is drawn.
    saved: BTreeMap<String, f32>,
    /// Key of each column so far.
    keys: Vec<String>,
    id: String,
    ctx: egui::Context,
}

impl<'a> ListTable<'a> {
    /// A column whose width is saved under its place in the list.
    pub(crate) fn column(self, column: Column) -> Self {
        let key = self.keys.len().to_string();
        self.keyed_column(key, column)
    }

    /// A column whose width is saved under `key` (untranslated), for lists whose columns
    /// can be hidden or change.
    pub(crate) fn keyed_column(mut self, key: impl Into<String>, column: Column) -> Self {
        let i = self.keys.len();
        let key = key.into();
        let column = if self.fit_all || self.fit_column == Some(i) {
            column.auto_size_this_frame(true)
        } else if let Some(Some(w)) = self.keep.get(i) {
            column.range(*w..=*w)
        } else if let Some(w) = self.saved.get(&key) {
            column.range(*w..=*w)
        } else {
            column
        };
        self.keys.push(key);
        self.builder = self.builder.column(column);
        self
    }

    pub(crate) fn sense(mut self, sense: Sense) -> Self {
        self.builder = self.builder.sense(sense);
        self
    }

    pub(crate) fn scroll_to_row(mut self, row: usize, align: Option<Align>) -> Self {
        self.builder = self.builder.scroll_to_row(row, align);
        self
    }

    pub(crate) fn stick_to_bottom(mut self, stick: bool) -> Self {
        self.builder = self.builder.stick_to_bottom(stick);
        self
    }

    pub(crate) fn header(
        self,
        height: f32,
        add_header_row: impl FnOnce(TableRow<'_, '_>),
    ) -> egui_extras::Table<'a> {
        self.ctx.data_mut(|d| {
            let keys = d.get_temp_mut_or_default::<BTreeMap<String, Vec<String>>>(
                egui::Id::unique("column_keys"),
            );
            if keys.get(&self.id) != Some(&self.keys) {
                keys.insert(self.id, self.keys);
            }
        });
        self.builder.header(height, add_header_row)
    }
}

/// Right-click menu of a list header: fit or reset the width of the column right-clicked
/// or of all columns, in the table whose header is being drawn (see [`styled_table`]);
/// takes effect on the next frame.
pub(crate) fn reset_columns_menu(ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    let Some((table, col)) = ctx.data(|d| {
        Some((
            d.get_temp::<String>(egui::Id::unique("current_table"))?,
            d.get_temp::<usize>(egui::Id::unique("menu_column"))?,
        ))
    }) else {
        return;
    };
    let request = |key: egui::Id, col: Option<usize>| {
        ctx.data_mut(|d| match col {
            Some(col) => d.insert_temp(key, col),
            None => d.insert_temp(key, true),
        });
        ctx.request_repaint();
    };
    let id = |what: &str| egui::Id::unique((what, table.as_str()));
    if ui.button(tr!("Fit column to content")).clicked() {
        request(id("autosize"), Some(col));
        ui.close();
    }
    if ui.button(tr!("Fit all columns to content")).clicked() {
        request(id("fit_all_columns"), None);
        ui.close();
    }
    if ui.button(tr!("Reset column width")).clicked() {
        request(id("reset_column"), Some(col));
        ui.close();
    }
    if ui.button(tr!("Reset all column widths")).clicked() {
        request(id("reset_columns"), None);
        ui.close();
    }
}

/// True if "Fit all columns to content" is pending for `table`: lists that measure their
/// columns over all rows themselves (not only the visible ones) do that for every column then.
fn fit_all_pending(ui: &Ui, table: &str) -> bool {
    ui.ctx().data(|d| {
        d.get_temp::<bool>(egui::Id::unique(("fit_all_columns", table)))
            .unwrap_or(false)
    })
}

/// Header cell; returns the response of the whole cell (click = sort, double click = auto-size).
pub(crate) fn header_cell(ui: &mut Ui, p: &Palette, add: impl FnOnce(&mut Ui)) -> egui::Response {
    // Cover the gaps between the cells, but never the list frame (first / last column).
    // Clipped columns clip their cell UI to the cell itself, so paint with the table's clip
    // rect: otherwise the gaps stay empty and the separator sits half a gap left of the
    // resize handle.
    let cell = ui.max_rect();
    let half_gap = ui.spacing().item_spacing.x / 2.0;
    let table_clip = ui
        .ctx()
        .data(|d| d.get_temp::<egui::Rect>(egui::Id::unique("table_clip")))
        .unwrap_or_else(|| ui.clip_rect());
    let mut painter = ui.painter().clone();
    painter.set_clip_rect(table_clip);
    let rect = cell
        .expand2(egui::vec2(half_gap, 0.0))
        .intersect(table_clip);
    let response = ui.interact(
        ui.max_rect(),
        ui.scope_id().with("header_cell"),
        Sense::click(),
    );
    // Which column this is (for the header menu) and how wide it is now, see [`styled_table`].
    let width = cell.width();
    let col = ui.ctx().data_mut(|d| {
        let col = d
            .get_temp::<usize>(egui::Id::unique("header_column"))
            .unwrap_or(0);
        d.insert_temp(egui::Id::unique("header_column"), col + 1);
        d.insert_temp(egui::Id::unique("menu_column"), col);
        if let Some(table) = d.get_temp::<String>(egui::Id::unique("current_table")) {
            let widths = d
                .get_temp_mut_or_default::<BTreeMap<String, Vec<f32>>>(egui::Id::unique(
                    "header_widths",
                ))
                .entry(table)
                .or_default();
            widths.truncate(col);
            widths.push(width);
        }
        col
    });
    painter.rect_filled(rect, 0.0, p.header_bg);
    let line = |x: f32| painter.vline(x, rect.y_range(), Stroke::new(1.0, p.header_border));
    // The separator to the previous column, exactly on its resize handle; drawn by this
    // cell because its background covers that spot.
    if col > 0 {
        line(cell.left() - half_gap);
    }
    // The last column ends at the list frame.
    if rect.right() < cell.right() + half_gap {
        line(rect.right() - 0.5);
    }
    painter.hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, p.header_border),
    );
    add(ui);
    response
}

/// Double click on the column separator to the right of this header cell (where the
/// resize cursor shows). egui_extras does not detect that itself.
fn separator_double_clicked(ui: &Ui) -> bool {
    let cell = ui.max_rect();
    let line_x = cell.right() + ui.spacing().item_spacing.x / 2.0;
    let grab = ui.style().interaction.resize_grab_radius_side + 1.0;
    ui.input(|i| {
        i.pointer
            .button_double_clicked(egui::PointerButton::Primary)
            && i.pointer.interact_pos().is_some_and(|pos| {
                (pos.x - line_x).abs() <= grab && pos.y >= cell.top() && pos.y <= cell.bottom()
            })
    })
}

/// Double click on a column header widens the column to its longest value: the
/// request is kept in egui's memory and applied to that column on the next frame.
pub(crate) fn take_autosize(ui: &Ui, table: &str) -> Option<usize> {
    ui.ctx()
        .data_mut(|d| d.remove_temp::<usize>(egui::Id::unique(("autosize", table))))
}

pub(crate) fn request_autosize(ui: &Ui, table: &str, col: usize) {
    ui.ctx()
        .data_mut(|d| d.insert_temp(egui::Id::unique(("autosize", table)), col));
    ui.ctx().request_repaint();
}

/// Sortable header cell: click sorts, double click (or a double click on the separator)
/// requests auto-size (first value). Also returns the cell's response for its context menu.
fn sort_header<C: PartialEq + Copy + Send + Sync + 'static>(
    ui: &mut Ui,
    p: &Palette,
    title: &str,
    col: C,
    sort: &mut (C, bool),
) -> (bool, egui::Response) {
    let edge = separator_double_clicked(ui);
    let resp = header_cell(ui, p, |ui| {
        ui.add(
            Label::new(crate::i18n::t(title))
                .selectable(false)
                .wrap_mode(fit(ui)),
        );
        if sort.0 == col {
            // Drawn by hand: the bundled UI fonts have no arrow glyphs.
            let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), Sense::hover());
            let c = rect.center();
            let (tip, base) = if sort.1 {
                (c.y - 2.5, c.y + 2.5)
            } else {
                (c.y + 2.5, c.y - 2.5)
            };
            let points = vec![
                egui::pos2(c.x, tip),
                egui::pos2(c.x - 3.5, base),
                egui::pos2(c.x + 3.5, base),
            ];
            ui.painter().add(egui::Shape::convex_polygon(
                points,
                p.weak_text,
                Stroke::NONE,
            ));
        }
    });
    // The second click of a double click (auto-size) does not toggle again: a double
    // click sorts like one click.
    if resp.clicked() && !resp.double_clicked() {
        *sort = if sort.0 == col {
            (col, !sort.1)
        } else {
            (col, true)
        };
    }
    (resp.double_clicked() || edge, resp)
}

/// Right-click menu of a list header like HLSW: one check box per column, then
/// "Reset column width". `columns` is (title, visible, can be hidden).
fn column_menu(
    ui: &mut Ui,
    players: bool,
    columns: &[(&str, bool, bool)],
    actions: &mut Vec<Action>,
) {
    for &(title, visible, optional) in columns {
        let mut on = visible;
        if ui
            .add_enabled(
                optional,
                egui::Checkbox::new(&mut on, crate::i18n::t(title)),
            )
            .clicked()
        {
            actions.push(Action::ToggleColumn {
                players,
                title: title.to_string(),
            });
        }
    }
    ui.separator();
    reset_columns_menu(ui);
}

/// Header without sorting; returns true on double click (auto-size).
pub(crate) fn plain_header(ui: &mut Ui, p: &Palette, title: &str) -> bool {
    let edge = separator_double_clicked(ui);
    let resp = header_cell(ui, p, |ui| {
        ui.add(Label::new(title).selectable(false).wrap_mode(fit(ui)));
    });
    resp.rows_context_menu(reset_columns_menu);
    resp.double_clicked() || edge
}

/// Width of `text` in the list font.
fn text_width(ui: &Ui, text: &str) -> f32 {
    let font = TextStyle::Body.resolve(ui.style());
    let job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, Color32::WHITE);
    ui.fonts_mut(|f| f.layout_job(job)).size().x
}

/// Auto-size width of a column: the widest of the header and *all* rows (also the ones
/// scrolled out of view). Each row gives its text plus the width of icons in front of it.
fn fit_column(ui: &Ui, header: &str, rows: impl Iterator<Item = (String, f32)>) -> f32 {
    let header = text_width(ui, header) + 14.0; // room for the sort arrow
    rows.map(|(t, extra)| text_width(ui, &t) + extra)
        .fold(header, f32::max)
        .ceil()
        + 4.0
}

/// A column forced to `width` for one frame (the table keeps it afterwards).
fn sized(column: Column, width: Option<f32>) -> Column {
    match width {
        Some(w) => column.range(w..=w),
        None => column,
    }
}

/// Text in list cells: truncated with "…", except during the auto-size pass of a column
/// (double-click on its header or separator), where the full width must be measured.
pub(crate) fn fit(ui: &Ui) -> egui::TextWrapMode {
    if ui.is_sizing_pass() {
        egui::TextWrapMode::Extend
    } else {
        egui::TextWrapMode::Truncate
    }
}

/// One list cell. Selected rows use the selection text color for everything.
fn cell(
    row: &mut TableRow<'_, '_>,
    text: String,
    color: Option<Color32>,
    bg: Option<Color32>,
    selected: bool,
) -> egui::Rect {
    colored_cell(row, text, color.filter(|_| !selected), bg)
}

/// List cell that keeps its color in a selected row too.
fn colored_cell(
    row: &mut TableRow<'_, '_>,
    text: String,
    color: Option<Color32>,
    bg: Option<Color32>,
) -> egui::Rect {
    row.col(|ui| {
        if let Some(bg) = bg {
            let rect = ui.max_rect().expand2(0.5 * egui::vec2(6.0, 0.0));
            ui.painter().rect_filled(rect, 0.0, bg);
        }
        let mut rt = RichText::new(text);
        if let Some(c) = color {
            rt = rt.color(c);
        }
        ui.add(Label::new(rt).wrap_mode(fit(ui)).selectable(false));
    })
    .0
}

struct ListOptions<'a> {
    game_icons: Option<&'a GameIcons>,
    other_lists: &'a [String],
    show_comment: bool,
    /// Columns switched off in the header's right-click menu (titles).
    hidden: &'a [String],
    flags: Option<&'a Flags>,
    /// Per server (same order as `servers`): country code, provider.
    locations: &'a [(String, String)],
    needle: &'a str,
    filter: &'a crate::filter::ServerFilter,
    selected: Option<ServerId>,
    connect_on_double_click: bool,
    keep_order_on_hover: bool,
    /// Scroll to the selected server (after Add).
    scroll_to_selected: bool,
}

fn server_table(
    ui: &mut Ui,
    p: &Palette,
    servers: &[Server],
    opts: &ListOptions<'_>,
    last_order: &mut Vec<ServerId>,
    sort: &mut (Col, bool),
    actions: &mut Vec<Action>,
) {
    let selected = opts.selected;
    let sort_before = *sort;
    let fresh: Vec<usize> = sorted_servers(servers, opts.locations, *sort)
        .into_iter()
        .filter(|&i| {
            servers[i].matches(opts.needle)
                && filter_matches(opts.filter, &servers[i], &opts.locations[i].0)
        })
        .collect();
    let hovered = ui.rect_contains_pointer(ui.max_rect());
    let order: Vec<usize> = if opts.keep_order_on_hover && hovered && !last_order.is_empty() {
        // Keep rows where they are while the mouse is over the list (new servers go to the end).
        let mut kept: Vec<usize> = last_order
            .iter()
            .filter_map(|id| fresh.iter().copied().find(|&i| servers[i].id == *id))
            .collect();
        let new: Vec<usize> = fresh
            .iter()
            .copied()
            .filter(|i| !kept.contains(i))
            .collect();
        kept.extend(new);
        // Servers that went offline still move to the end right away.
        kept.sort_by_key(|&i| servers[i].is_offline());
        kept
    } else {
        fresh
    };
    *last_order = order.iter().map(|&i| servers[i].id).collect();

    let visible = |c: Col, title: &str| match c {
        Col::Comment => opts.show_comment,
        Col::Index | Col::Name => true,
        _ => !opts.hidden.iter().any(|h| h == title),
    };
    let columns: Vec<(Col, &str, f32)> = SERVER_COLUMNS
        .iter()
        .copied()
        .filter(|&(c, t, _)| visible(c, t))
        .collect();
    let menu_items: Vec<(&str, bool, bool)> = SERVER_COLUMNS
        .iter()
        .map(|&(c, t, _)| (t, visible(c, t), !matches!(c, Col::Index | Col::Name)))
        .collect();
    let autosize = take_autosize(ui, "servers");
    let fit_all = fit_all_pending(ui, "servers");
    // One width for every number (as many digits as the highest), so the stars behind
    // them line up at 9, 10 and 100.
    let num_width = text_width(ui, &"0".repeat(servers.len().max(1).to_string().len()));
    // Double click on a header / separator: fit the column to all servers in the list;
    // "Fit all columns": every column.
    let fit_widths: Vec<Option<f32>> = columns
        .iter()
        .enumerate()
        .map(|(i, &(col, title, _))| {
            (fit_all || autosize == Some(i)).then(|| {
                let spacing = 6.0;
                fit_column(
                    ui,
                    title,
                    order.iter().map(|&idx| {
                        let s = &servers[idx];
                        let info = s.info.as_ref();
                        match col {
                            Col::Index => {
                                let star = if s.rcon_password.is_empty() {
                                    0.0
                                } else {
                                    12.0 + spacing
                                };
                                (String::new(), 16.5 + spacing + num_width + star)
                            }
                            Col::Address => (s.address.to_string(), 0.0),
                            Col::Name => (
                                info.map(|i| i.name.clone()).unwrap_or_default(),
                                16.0 + KEY_GAP + KEY_SLOT + KEY_GAP,
                            ),
                            Col::Game => (s.game_short(), 0.0),
                            Col::Map => (info.map(|i| i.map.clone()).unwrap_or_default(), 0.0),
                            Col::Players => (s.players_text(), 0.0),
                            Col::Ping => (s.ping_text(), 0.0),
                            Col::Version => (s.version_text(), 0.0),
                            Col::Location => (opts.locations[idx].1.clone(), 0.0),
                            Col::AddOn => (s.addons_short(), 0.0),
                            Col::AntiCheat => (s.anticheat(false), 0.0),
                            Col::Ranking => (s.ranking(), 0.0),
                            Col::Limits => (s.limits(), 0.0),
                            Col::Comment => (s.comment.clone(), 0.0),
                            Col::GameName | Col::GameAddress => (String::new(), 0.0),
                        }
                    }),
                )
            })
        })
        .collect();
    let arrows = arrow_keys(ui.ctx(), "servers");
    let mut table = styled_table(ui, "servers").sense(Sense::click());
    // Arrow up / down select the previous / next server.
    if let Some((down, _)) = arrows
        && !order.is_empty()
    {
        let current = order.iter().position(|&i| Some(servers[i].id) == selected);
        let new = match current {
            Some(i) if down => (i + 1).min(order.len() - 1),
            Some(i) => i.saturating_sub(1),
            None => 0,
        };
        actions.push(Action::Select(servers[order[new]].id));
        table = table.scroll_to_row(new, None);
    } else if opts.scroll_to_selected
        && let Some(row) = order.iter().position(|&i| Some(servers[i].id) == selected)
    {
        table = table.scroll_to_row(row, Some(Align::Center));
    }
    for (i, (col, _, width)) in columns.iter().enumerate() {
        let column = if i + 1 == columns.len() {
            Column::remainder().at_least(60.0)
        } else {
            sized(Column::initial(*width).at_least(20.0), fit_widths[i])
        };
        table = table.keyed_column(col_key(*col), column);
    }
    let mut autosize_request = None;

    table
        .header(HEADER_HEIGHT, |mut header| {
            for (i, &(col, title, _)) in columns.iter().enumerate() {
                header.col(|ui| {
                    let (auto, resp) = sort_header(ui, p, title, col, sort);
                    if auto {
                        autosize_request = Some(i);
                    }
                    if *sort != sort_before {
                        // A header click while hovering: show the new order, do not keep the old one.
                        last_order.clear();
                        ui.ctx().request_repaint();
                    }
                    resp.rows_context_menu(|ui| column_menu(ui, false, &menu_items, actions));
                });
            }
        })
        .body(|body| {
            body.rows(ROW_HEIGHT, order.len(), |mut row| {
                let idx = order[row.index()];
                let s = &servers[idx];
                let sel = Some(s.id) == selected;
                row.set_selected(sel);
                let offline = s.is_offline();
                let bg = (offline && !sel).then_some(p.offline_bg);
                // Offline: the whole line in red (with the last known infos).
                let red = offline.then_some(p.red);
                let info = s.info.as_ref();
                let players_color = if offline || s.is_full() {
                    Some(p.red)
                } else if s.humans() > 0 {
                    Some(p.green)
                } else {
                    None
                };

                let (country, provider) = &opts.locations[idx];
                let mut comment_rect = egui::Rect::NOTHING;
                for &(col, _, _) in &columns {
                    match col {
                        // Country flag + number (+ star when an RCON password is stored).
                        Col::Index => {
                            row.col(|ui| {
                                if let Some(bg) = bg {
                                    ui.painter().rect_filled(
                                        ui.max_rect().expand2(egui::vec2(3.0, 0.0)),
                                        0.0,
                                        bg,
                                    );
                                }
                                match opts.flags {
                                    Some(flags) if flags.has(country) => {
                                        flags
                                            .show(ui, country, 11.0)
                                            .on_hover_text(country.to_uppercase());
                                    }
                                    _ => {
                                        // Same space as a flag, so the numbers line up.
                                        ui.allocate_exact_size(
                                            egui::vec2(16.5, 11.0),
                                            Sense::hover(),
                                        );
                                    }
                                }
                                let mut num = RichText::new((idx + 1).to_string());
                                if let (Some(c), false) = (red, sel) {
                                    num = num.color(c);
                                }
                                ui.allocate_ui_with_layout(
                                    egui::vec2(num_width, ui.available_height()),
                                    egui::Layout::right_to_left(Align::Center),
                                    |ui| ui.add(Label::new(num).selectable(false)),
                                );
                                if !s.rcon_password.is_empty() {
                                    star(ui, 12.0).on_hover_text(tr!("RCON password set"));
                                }
                            });
                        }
                        Col::Address => {
                            cell(&mut row, s.address.to_string(), red, bg, sel);
                        }
                        // Name with the game icon in front, like HLSW.
                        Col::Name => {
                            row.col(|ui| {
                                if let Some(bg) = bg {
                                    ui.painter().rect_filled(
                                        ui.max_rect().expand2(egui::vec2(3.0, 0.0)),
                                        0.0,
                                        bg,
                                    );
                                }
                                ui.spacing_mut().item_spacing.x = KEY_GAP;
                                // Quake 3, Unreal, TeamSpeak …: the icon of the chosen game.
                                if let Some(icons) = opts.game_icons {
                                    icons.show(ui, s.icon_key(), 16.0);
                                }
                                // Room for a key on every row; the key shows on servers that
                                // need a password to join, like HLSW.
                                let (slot, response) = ui.allocate_exact_size(
                                    egui::vec2(KEY_SLOT, 16.0),
                                    Sense::hover(),
                                );
                                let passworded = info.is_some_and(|i| i.passworded);
                                draw_key(ui.painter(), slot, passworded);
                                response.on_hover_text(if passworded {
                                    tr!("With password")
                                } else {
                                    tr!("Without password")
                                });
                                let mut name = RichText::new(match info {
                                    Some(i) => i.name.clone(),
                                    None if s.draft => tr!("Not added yet").into(),
                                    None => String::new(),
                                });
                                if let (Some(c), false) = (red, sel) {
                                    name = name.color(c);
                                }
                                // Typed into the address field, not added yet: in italics.
                                if s.draft {
                                    name = name.italics();
                                }
                                let label =
                                    ui.add(Label::new(name).wrap_mode(fit(ui)).selectable(false));
                                if s.draft {
                                    label.on_hover_text(tr!(
                                        "Not added yet: click \"Add\" or press Enter to keep this server"
                                    ));
                                }
                            });
                        }
                        Col::Game => {
                            cell(&mut row, s.game_short(), Some(p.red), bg, sel);
                        }
                        Col::Map => {
                            let map = info.map(|i| i.map.clone()).unwrap_or_default();
                            cell(&mut row, map, Some(p.red), bg, sel);
                        }
                        Col::Players => {
                            colored_cell(&mut row, s.players_text(), players_color, bg);
                        }
                        Col::Ping => {
                            cell(&mut row, s.ping_text(), red, bg, sel);
                        }
                        Col::Version => {
                            cell(&mut row, s.version_text(), red, bg, sel);
                        }
                        Col::Location => {
                            cell(&mut row, provider.clone(), red, bg, sel);
                        }
                        Col::AddOn => {
                            cell(&mut row, s.addons_short(), red, bg, sel);
                        }
                        Col::AntiCheat => {
                            cell(&mut row, s.anticheat(false), red, bg, sel);
                        }
                        Col::Ranking => {
                            cell(&mut row, s.ranking(), red, bg, sel);
                        }
                        Col::Limits => {
                            cell(&mut row, s.limits(), red, bg, sel);
                        }
                        Col::Comment => {
                            comment_rect = cell(&mut row, s.comment.clone(), red, bg, sel);
                        }
                        Col::GameName | Col::GameAddress => {}
                    }
                }

                let response = row.response();
                let on_comment = response
                    .interact_pointer_pos()
                    .or(response.hover_pos())
                    .is_some_and(|pos| comment_rect.contains(pos));
                if response.clicked() || response.secondary_clicked() {
                    actions.push(Action::Select(s.id));
                    set_active_list(&response.ctx, "servers");
                }
                if response.double_clicked() {
                    if on_comment {
                        actions.push(Action::EditComment(s.id));
                    } else if opts.connect_on_double_click {
                        actions.push(Action::Connect(s.id));
                    }
                }
                response
                    .rows_context_menu(|ui| server_context_menu(ui, s, opts.other_lists, actions));
            });
        });
    if let Some(i) = autosize_request {
        request_autosize(ui, "servers", i);
    }
}

/// "Change ID" submenu: the # of a server is its position in the list.
fn change_id_menu(ui: &mut Ui, id: ServerId, actions: &mut Vec<Action>) {
    ui.menu_button(tr!("Change ID"), |ui| {
        if ui.button(menu_text(tr!("Increase\t+"))).clicked() {
            actions.push(Action::MoveServer(id, 1));
            ui.close();
        }
        if ui.button(menu_text(tr!("Decrease\t-"))).clicked() {
            actions.push(Action::MoveServer(id, -1));
            ui.close();
        }
        if ui.button(tr!("Set")).clicked() {
            actions.push(Action::OpenDialog(Dialog::SetId(id, String::new())));
            ui.close();
        }
        ui.separator();
        if ui
            .button(tr!("Set all server IDs to current sequence"))
            .clicked()
        {
            actions.push(Action::RenumberServers);
            ui.close();
        }
    });
}

/// Right-click menu of the server list, laid out like HLSW's.
fn server_context_menu(ui: &mut Ui, s: &Server, other_lists: &[String], actions: &mut Vec<Action>) {
    let id = s.id;
    if ui.button(tr!("Connect...")).clicked() {
        actions.push(Action::Connect(id));
        ui.close();
    }
    copy_menu(ui, s, actions);
    ui.separator();
    if ui.button(menu_text(tr!("Delete\tDel"))).clicked() {
        actions.push(Action::Remove(id));
        ui.close();
    }
    list_menus(ui, id, other_lists, actions);
    ui.separator();
    change_id_menu(ui, id, actions);
    if ui.button(tr!("Reset Average Ping")).clicked() {
        actions.push(Action::ResetPing(id));
        ui.close();
    }
    ui.separator();
    if ui.button(tr!("Properties...")).clicked() {
        actions.push(Action::OpenDialog(props_dialog(s)));
        ui.close();
    }
    if ui.button(tr!("Trace Route...")).clicked() {
        actions.push(Action::TraceRoute(id));
        ui.close();
    }
    ui.separator();
    if ui
        .add_enabled(s.supports_rcon(), Button::new(tr!("Rcon Status Command")))
        .on_disabled_hover_text(tr!("RCON is not supported for this game"))
        .clicked()
    {
        actions.push(Action::RconStatus(id));
        ui.close();
    }
}

fn copy_menu(ui: &mut Ui, s: &Server, actions: &mut Vec<Action>) {
    ui.menu_button(tr!("Copy"), |ui| {
        let name = s.info.as_ref().map(|i| i.name.clone()).unwrap_or_default();
        let items = [
            (tr!("Address"), s.address.to_string()),
            (tr!("Name"), name.clone()),
            (tr!("Address + Name"), format!("{} {name}", s.address)),
            (
                tr!("steam://connect link"),
                format!("steam://connect/{}", s.address),
            ),
        ];
        for (label, text) in items {
            if ui.button(label).clicked() {
                actions.push(Action::CopyText(text));
                ui.close();
            }
        }
    });
}

fn list_menus(ui: &mut Ui, id: ServerId, other_lists: &[String], actions: &mut Vec<Action>) {
    ui.add_enabled_ui(!other_lists.is_empty(), |ui| {
        ui.menu_button(tr!("Move to Server List"), |ui| {
            for name in other_lists {
                if ui.button(name).clicked() {
                    actions.push(Action::MoveToList(id, name.clone()));
                    ui.close();
                }
            }
        });
        ui.menu_button(tr!("Copy to Server List"), |ui| {
            for name in other_lists {
                if ui.button(name).clicked() {
                    actions.push(Action::CopyToList(id, name.clone()));
                    ui.close();
                }
            }
        });
    });
}

fn props_dialog(s: &Server) -> Dialog {
    Dialog::ServerProperties(
        s.id,
        ServerPropsDraft {
            address: s.address.to_string(),
            comment: s.comment.clone(),
            params: s.params.clone(),
            rcon_password: s.rcon_password.clone(),
            save_password: s.save_password,
            rcon: s.supports_rcon(),
        },
    )
}

/// Entries of the "Server" menu.
fn server_menu_items(ui: &mut Ui, s: &Server, other_lists: &[String], actions: &mut Vec<Action>) {
    let id = s.id;
    if ui.button(menu_text(tr!("Connect...\tCtrl+G"))).clicked() {
        actions.push(Action::Connect(id));
        ui.close();
    }
    copy_menu(ui, s, actions);
    ui.separator();
    if ui.button(menu_text(tr!("Delete\tCtrl+D"))).clicked() {
        actions.push(Action::Remove(id));
        ui.close();
    }
    list_menus(ui, id, other_lists, actions);
    ui.separator();
    if ui.button(tr!("Edit comment...")).clicked() {
        actions.push(Action::EditComment(id));
        ui.close();
    }
    change_id_menu(ui, id, actions);
    if ui.button(tr!("Reset Average Ping")).clicked() {
        actions.push(Action::ResetPing(id));
        ui.close();
    }
    if ui.button(menu_text(tr!("Properties...\tCtrl+P"))).clicked() {
        actions.push(Action::OpenDialog(props_dialog(s)));
        ui.close();
    }
    if ui
        .button(menu_text(tr!("Trace Route...\tCtrl+T")))
        .clicked()
    {
        actions.push(Action::TraceRoute(id));
        ui.close();
    }
    ui.separator();
    if ui
        .add_enabled(s.supports_rcon(), Button::new(tr!("Rcon Status Command")))
        .on_disabled_hover_text(tr!("RCON is not supported for this game"))
        .clicked()
    {
        actions.push(Action::RconStatus(id));
        ui.close();
    }
}

fn sorted_servers(
    servers: &[Server],
    locations: &[(String, String)],
    (col, ascending): (Col, bool),
) -> Vec<usize> {
    fn text(s: Option<&String>) -> &str {
        s.map_or("", |s| s.as_str())
    }
    let mut order: Vec<usize> = (0..servers.len()).collect();
    order.sort_by(|&a, &b| {
        let (x, y) = (&servers[a], &servers[b]);
        let (xi, yi) = (x.info.as_ref(), y.info.as_ref());
        let name = || natural_cmp(text(xi.map(|i| &i.name)), text(yi.map(|i| &i.name)));
        let addr = || natural_cmp(&x.address.to_string(), &y.address.to_string());
        let ord = match col {
            Col::Index => a.cmp(&b),
            Col::Address => addr(),
            Col::Name => name(),
            Col::Game => natural_cmp(&x.game_short(), &y.game_short()),
            Col::Map => natural_cmp(text(xi.map(|i| &i.map)), text(yi.map(|i| &i.map))),
            // Active (human) players, not slots or bots.
            Col::Players => xi.map(|_| x.humans()).cmp(&yi.map(|_| y.humans())),
            Col::Ping => x.ping.unwrap_or(u32::MAX).cmp(&y.ping.unwrap_or(u32::MAX)),
            Col::Version => natural_cmp(text(xi.map(|i| &i.version)), text(yi.map(|i| &i.version))),
            Col::Location => natural_cmp(&locations[a].1, &locations[b].1),
            Col::AddOn => natural_cmp(&x.addons_short(), &y.addons_short()),
            Col::AntiCheat => natural_cmp(&x.anticheat(false), &y.anticheat(false)),
            Col::Ranking => natural_cmp(&x.ranking(), &y.ranking()),
            Col::Limits => natural_cmp(&x.limits(), &y.limits()),
            Col::Comment => natural_cmp(&x.comment, &y.comment),
            Col::GameName => natural_cmp(&x.game_short(), &y.game_short()).then_with(name),
            Col::GameAddress => natural_cmp(&x.game_short(), &y.game_short()).then_with(addr),
        };
        let ord = if ascending { ord } else { ord.reverse() };
        // Offline servers always go to the end (sorted among themselves the same way) and
        // move back up as soon as they answer again.
        x.is_offline()
            .cmp(&y.is_offline())
            .then(ord)
            .then(a.cmp(&b))
    });
    order
}

/// Returns true when the comment was edited.
/// `location`: `Some(None)` = LAN address, `None` = not known (yet).
fn info_panel(
    ui: &mut Ui,
    p: &Palette,
    server_mut: Option<&mut Server>,
    location: Option<Option<GeoInfo>>,
    flags: Option<&Flags>,
    game_icons: Option<&GameIcons>,
    show_graph: bool,
) -> (bool, Option<String>) {
    let mut comment_changed = false;
    let mut copied = None;
    ScrollArea::vertical()
        .id_salt("info_scroll")
        .auto_shrink(false)
        .show(ui, |ui| {
            let mut copy = InfoCopy::default();
            let server = server_mut.as_deref();
            ui.add_space(2.0);
            // Title (the server name) and the ping graph.
            let title = server.map(|s| {
                s.info
                    .as_ref()
                    .map(|i| i.name.clone())
                    .unwrap_or_else(|| s.address.to_string())
            });
            // The name in bold, two sizes larger than the text, in the normal text colour.
            let title_size = egui::TextStyle::Body.resolve(ui.style()).size + 2.0;
            ui.horizontal(|ui| {
                ui.add_space(3.0);
                match &title {
                    Some(t) => {
                        let r = ui.add(
                            Label::new(
                                RichText::new(t)
                                    .color(p.text)
                                    .size(title_size)
                                    .family(crate::theme::bold()),
                            )
                            .wrap()
                            .selectable(false)
                            .sense(Sense::click()),
                        );
                        copy.menu(&r, tr!("Name"), t);
                    }
                    None => {
                        ui.label("");
                    }
                }
            });
            ui.add_space(2.0);
            if show_graph {
                ui.horizontal(|ui| {
                    ui.add_space(3.0);
                    // The graph grows with the panel (drag the panel border to enlarge it).
                    let width = (ui.available_width() - 6.0).max(100.0);
                    let height = (width * 0.09).clamp(36.0, 110.0);
                    let rect = ping_graph(
                        ui,
                        p,
                        egui::vec2(width, height),
                        server.map(|s| &s.ping_history),
                        PING_HISTORY,
                    );
                    // 1 px black frame around the graph.
                    ui.painter().rect_stroke(
                        rect,
                        0.0,
                        Stroke::new(1.0, Color32::BLACK),
                        egui::StrokeKind::Outside,
                    );
                });
            }
            ui.add_space(5.0);

            // The text below the graph keeps 2 px from the panel's left border.
            egui::Frame::NONE
                .inner_margin(egui::Margin {
                    left: 2,
                    ..Default::default()
                })
                .show(ui, |ui| {
                    let server = server_mut.as_deref();
                    let Some(s) = server else {
                        ui.label(RichText::new(tr!("No server selected.")).color(p.weak_text));
                        return;
                    };
                    let text =
                        |t: String| RichText::new(if t.is_empty() { "-".to_string() } else { t });

                    ui.spacing_mut().interact_size.y = 14.0;
                    egui::Grid::new("info_grid")
                        .num_columns(2)
                        .spacing([10.0, 2.0])
                        .show(ui, |ui| {
                            // Every value has a right-click menu to copy it (see `InfoCopy`).
                            let row =
                                |ui: &mut Ui, copy: &mut InfoCopy, key: &str, value: RichText| {
                                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                                        ui.label(RichText::new(key).color(p.text));
                                    });
                                    let text = value.text().to_string();
                                    let r = ui.add(Label::new(value).wrap().sense(Sense::click()));
                                    copy.menu(&r, key, &text);
                                    ui.end_row();
                                };
                            row(ui, &mut copy, tr!("Address"), text(s.address.to_string()));
                            let ping = match (&s.state, s.ping) {
                                (QueryState::Online, Some(ms)) => {
                                    let avg = s
                                        .avg_ping()
                                        .map(|a| format!(" (Ø {a:.1} ms)"))
                                        .unwrap_or_default();
                                    RichText::new(format!("{ms} ms{avg}"))
                                }
                                (QueryState::Offline(e), _) => RichText::new(e).color(p.red),
                                _ => RichText::new(tr!("querying…")).color(p.weak_text),
                            };
                            row(ui, &mut copy, tr!("Ping"), ping);
                            match &location {
                                Some(Some(g)) if !g.country.is_empty() => {
                                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                                        ui.label(RichText::new(tr!("Location")).color(p.text));
                                    });
                                    ui.horizontal(|ui| {
                                        if let Some(f) = flags.filter(|f| f.has(&g.country_code)) {
                                            f.show(ui, &g.country_code, 11.0);
                                        }
                                        let r = ui.add(Label::new(g.place()).sense(Sense::click()));
                                        copy.menu(&r, tr!("Location"), &g.place());
                                    });
                                    ui.end_row();
                                    let provider = if g.asn.is_empty() {
                                        g.provider().to_string()
                                    } else {
                                        format!("{} ({})", g.provider(), g.asn)
                                    };
                                    row(ui, &mut copy, tr!("Provider"), text(provider));
                                }
                                Some(Some(_)) => {
                                    row(ui, &mut copy, tr!("Location"), text(tr!("unknown").into()))
                                }
                                Some(None) => row(
                                    ui,
                                    &mut copy,
                                    tr!("Location"),
                                    text(tr!("Local network").into()),
                                ),
                                None => {}
                            }
                            if let Some(i) = &s.info {
                                let game = if let Some(g) = s.listed_game() {
                                    // "Unreal Tournament 2004 (Unreal 2, xDeathMatch)"
                                    let details = [g.protocol.name(), i.game.as_str()]
                                        .into_iter()
                                        .filter(|t| t.trim() != g.name)
                                        .collect::<Vec<_>>();
                                    openhlsw::with_detail(g.name, &details)
                                } else if i.gamespy {
                                    // The game type too, as the list shows it ("BF2 (gpm_cq)").
                                    let gametype = s.rule("gametype").unwrap_or_default();
                                    openhlsw::with_detail(&i.game, &[&i.folder, gametype])
                                } else {
                                    let app_id = format!("AppID {}", i.real_app_id());
                                    openhlsw::with_detail(&i.game, &[&i.folder, &app_id])
                                };
                                // The game's icon before its name, like in the server list.
                                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                                    ui.label(RichText::new(tr!("Game")).color(p.text));
                                });
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    if let Some(icons) = game_icons {
                                        icons.show(ui, s.icon_key(), 16.0);
                                    }
                                    let r = ui.add(
                                        Label::new(text(game.clone())).wrap().sense(Sense::click()),
                                    );
                                    copy.menu(&r, tr!("Game"), &game);
                                });
                                ui.end_row();
                                let mut players = format!("{} / {}", i.players, i.max_players);
                                if i.bots > 0 {
                                    players += &tr!(" ({bots} bots)", bots = i.bots);
                                }
                                let pc = if s.is_full() {
                                    p.red
                                } else if s.humans() > 0 {
                                    p.green
                                } else {
                                    p.text
                                };
                                row(
                                    ui,
                                    &mut copy,
                                    tr!("Players"),
                                    RichText::new(players).color(pc),
                                );
                                let next = s
                                    .rule("sm_nextmap")
                                    .filter(|n| !n.is_empty())
                                    .map(|n| tr!(" ({n} next)", n = n))
                                    .unwrap_or_default();
                                // The value copies only the map, without the next map.
                                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                                    ui.label(RichText::new(tr!("Map")).color(p.text));
                                });
                                let r = ui.add(
                                    Label::new(text(format!("{}{next}", i.map)))
                                        .wrap()
                                        .sense(Sense::click()),
                                );
                                copy.menu(&r, tr!("Map"), &i.map);
                                ui.end_row();
                                row(ui, &mut copy, tr!("Limits"), text(s.limits()));
                                let ff = match s
                                    .rule("mp_friendlyfire")
                                    .or(s.rule("bf2_friendlyfire"))
                                    .or(s.rule("bf2142_friendlyfire"))
                                {
                                    Some("0") => tr!("No"),
                                    Some(_) => tr!("Yes"),
                                    None => "",
                                };
                                row(ui, &mut copy, tr!("Friendly Fire"), text(ff.into()));
                                // The system's icon after its name, when it is known.
                                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                                    ui.label(RichText::new(tr!("Server Type")).color(p.text));
                                });
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    let kind = i.kind_name();
                                    let r = ui.add(
                                        Label::new(text(kind.clone())).wrap().sense(Sense::click()),
                                    );
                                    copy.menu(&r, tr!("Server Type"), &kind);
                                    if let (Some(icons), Some(icon)) = (
                                        game_icons,
                                        game_icons::icon_for_os(
                                            i.environment,
                                            ui.visuals().dark_mode,
                                        ),
                                    ) {
                                        icons.show(ui, icon, 16.0);
                                    }
                                });
                                ui.end_row();
                                row(ui, &mut copy, tr!("Version"), text(i.version.clone()));
                                row(ui, &mut copy, tr!("AddOns"), text(s.addons_short()));
                                let ranking = s.ranking();
                                if !ranking.is_empty() {
                                    row(ui, &mut copy, tr!("Ranking"), text(ranking));
                                }
                                row(ui, &mut copy, tr!("Anti-Cheat"), text(s.anticheat(true)));
                                row(
                                    ui,
                                    &mut copy,
                                    tr!("Password"),
                                    text(if i.passworded {
                                        tr!("Yes").into()
                                    } else {
                                        tr!("No").into()
                                    }),
                                );
                                if let Some(k) = &i.keywords {
                                    row(ui, &mut copy, tr!("Tags"), text(k.clone()));
                                }
                                if let Some(id) = i.steam_id {
                                    row(ui, &mut copy, tr!("Steam ID"), text(id.to_string()));
                                }
                                if let Some(port) = i.tv_port {
                                    row(
                                        ui,
                                        &mut copy,
                                        tr!("SourceTV"),
                                        text(tr!(
                                            "{name} (port {port})",
                                            name = i.tv_name.as_deref().unwrap_or(""),
                                            port = port
                                        )),
                                    );
                                }
                            }
                            if let Some(t) = &s.last_seen {
                                let ago = t
                                    .timestamp()
                                    .duration_until(jiff::Timestamp::now())
                                    .as_secs()
                                    .max(0);
                                let when = t.strftime("%Y-%m-%d %H:%M:%S");
                                row(
                                    ui,
                                    &mut copy,
                                    tr!("Last Seen"),
                                    text(format!("{when} ({})", elapsed_short(ago as u64))),
                                );
                            }
                            if let Some(c) = &s.last_connected {
                                row(ui, &mut copy, tr!("Last Connected"), text(c.clone()));
                            }
                        });
                    copied = copy.take();

                    if let Some(s) = server_mut {
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.allocate_ui_with_layout(
                                egui::vec2(80.0, 18.0),
                                Layout::right_to_left(Align::Center),
                                |ui| {
                                    ui.label(RichText::new(tr!("Comment")).color(p.text));
                                },
                            );
                            let r = ui
                                .add(
                                    TextEdit::singleline(&mut s.comment)
                                        .align(egui::Align2::LEFT_CENTER)
                                        .id_salt("info_comment")
                                        .hint_text(tr!("add a note for this server"))
                                        .desired_width(ui.available_width() - 8.0),
                                )
                                .with_edit_menu();
                            if r.lost_focus() || (r.changed() && !r.has_focus()) {
                                comment_changed = true;
                            }
                        });
                    }
                });
        });
    (comment_changed, copied)
}

/// Right-click menu of the values in the server details: copy one value, its line
/// ("Map: de_dust2") or all details. `lines` collects every line shown, so "Copy All Details"
/// is answered after the panel is drawn (`take`).
#[derive(Default)]
struct InfoCopy {
    lines: Vec<String>,
    text: Option<String>,
    all: bool,
}

impl InfoCopy {
    fn menu(&mut self, response: &egui::Response, key: &str, value: &str) {
        let line = format!("{key}: {value}");
        response.rows_context_menu(|ui| {
            if ui.button(tr!("Copy Value")).clicked() {
                self.text = Some(value.to_string());
                ui.close();
            }
            if ui.button(tr!("Copy Line")).clicked() {
                self.text = Some(line.clone());
                ui.close();
            }
            ui.separator();
            if ui.button(tr!("Copy All Details")).clicked() {
                self.all = true;
                ui.close();
            }
        });
        self.lines.push(line);
    }

    /// The text to copy, if a menu entry was clicked.
    fn take(self) -> Option<String> {
        if self.all {
            Some(self.lines.join("\n"))
        } else {
            self.text
        }
    }
}

/// Width of the key column in the server list's Name cells (room for the key on every row).
const KEY_SLOT: f32 = 18.0;
/// Gap between game icon, key and server name in the Name cells.
const KEY_GAP: f32 = 3.0;

/// HLSW's gold key of password-protected servers: the bow at the top right, the blade with
/// its teeth towards the bottom left, 18 px tall like HLSW's, centred on the cell `slot`.
/// Without a password the key stays, greyed out, so every row shows the same symbol.
fn draw_key(painter: &egui::Painter, slot: egui::Rect, passworded: bool) {
    let side = 18.0_f32.min(slot.width());
    let s = side / 16.0;
    let origin = slot.center() - egui::vec2(side, side) / 2.0;
    let at = |x: f32, y: f32| origin + egui::vec2(x * s, y * s);
    let (outline, gold, light) = if passworded {
        (
            Color32::from_rgb(0xC4, 0x7A, 0x12),
            Color32::from_rgb(0xF6, 0xC7, 0x3C),
            Color32::from_rgb(0xFF, 0xEC, 0x9A),
        )
    } else {
        // Faded, so a server without a password reads as "off" next to the gold key.
        let fade = if painter.ctx().theme() == egui::Theme::Dark {
            0.18
        } else {
            0.35
        };
        let dim = |g: u8| Color32::from_gray(g).gamma_multiply(fade);
        (dim(0x9C), dim(0xC4), dim(0xDC))
    };
    let blade = [at(8.6, 7.4), at(2.4, 13.6)];
    let teeth = [
        [at(4.4, 11.6), at(6.2, 13.4)],
        [at(2.9, 13.1), at(4.3, 14.5)],
    ];
    // Outline first, then the gold over it.
    painter.line_segment(blade, Stroke::new(4.4 * s, outline));
    for t in teeth {
        painter.line_segment(t, Stroke::new(3.4 * s, outline));
    }
    painter.circle_filled(at(10.8, 5.2), 4.9 * s, outline);
    painter.line_segment(blade, Stroke::new(2.8 * s, gold));
    for t in teeth {
        painter.line_segment(t, Stroke::new(1.9 * s, gold));
    }
    painter.circle_filled(at(10.8, 5.2), 3.9 * s, gold);
    // Shine on the bow and the hole of the key.
    painter.circle_filled(at(9.9, 4.2), 1.7 * s, light);
    painter.circle_filled(at(12.0, 4.0), 1.0 * s, outline);
}

/// The hatched ping strip from HLSW's info panel, with the ping history drawn on top.
/// Contents of the Trace Route window.
fn trace_view(
    ui: &mut Ui,
    p: &Palette,
    trace: &mut crate::trace::TraceRoute,
    flags: Option<&Flags>,
    geo: &HashMap<IpAddr, GeoInfo>,
) {
    ui.horizontal(|ui| {
        let running = trace.running();
        let r = ui
            .add(
                TextEdit::singleline(&mut trace.target)
                    .align(egui::Align2::LEFT_CENTER)
                    .hint_text(tr!("IP address or host name"))
                    .desired_width(ui.available_width() - 90.0),
            )
            .with_edit_menu();
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        let label = if running { tr!("Stop") } else { tr!("Start") };
        if ui
            .add(Button::new(label).min_size(egui::vec2(80.0, 22.0)))
            .clicked()
            || enter
        {
            if running && !enter {
                trace.stop_trace();
                trace.status = tr!("Stopped").into();
            } else {
                trace.start(ui.ctx());
            }
        }
    });
    ui.add_space(4.0);
    egui::Panel::bottom("trace_legend")
        .frame(Frame::new().fill(p.window))
        .show_separator_line(false)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                for (color, text) in [
                    (Color32::BLACK, tr!("Different Route")),
                    (Color32::from_rgb(255, 0, 0), tr!("Timeout")),
                ] {
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(32.0, 14.0), Sense::hover());
                    ui.painter().rect_filled(rect, 0.0, color);
                    ui.label(text);
                    ui.add_space(30.0);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(&trace.status).color(p.weak_text));
                });
            });
        });
    egui::CentralPanel::default()
        .frame(Frame::new().fill(p.window))
        .show(ui, |ui| {
            list_frame(ui, p, |ui| {
                let row_h = 32.0;
                let mut prev_avg: Option<f32> = None;
                let rows: Vec<_> = trace
                    .hops
                    .iter()
                    .map(|h| {
                        let avg = h.avg();
                        let diff = match (avg, prev_avg) {
                            (Some(a), Some(b)) => Some(a - b),
                            (Some(a), None) => Some(a),
                            _ => None,
                        };
                        if avg.is_some() {
                            prev_avg = avg;
                        }
                        (h, avg, diff)
                    })
                    .collect();
                let autosize = take_autosize(ui, "trace");
                let widths = [24.0, 50.0, 50.0, 44.0, 110.0, 200.0, 170.0];
                let mut table = styled_table(ui, "trace");
                for (i, w) in widths.iter().enumerate() {
                    table = table.column(
                        Column::initial(*w)
                            .at_least(20.0)
                            .clip(true)
                            .auto_size_this_frame(autosize == Some(i)),
                    );
                }
                let mut autosize_request = None;
                table
                    .column(Column::remainder().at_least(120.0))
                    .header(HEADER_HEIGHT, |mut h| {
                        for (i, title) in [
                            "#",
                            tr!("Ping"),
                            tr!("Ø Ping"),
                            tr!("Diff"),
                            tr!("IP"),
                            tr!("Reverse DNS"),
                            tr!("Provider"),
                            tr!("Ping Graph"),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            h.col(|ui| {
                                if plain_header(ui, p, title) {
                                    autosize_request = Some(i);
                                }
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(row_h, rows.len(), |mut row| {
                            let i = row.index();
                            let (h, avg, diff) = &rows[i];
                            let right = |ui: &mut Ui, text: RichText| {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(text);
                                });
                            };
                            row.col(|ui| {
                                if h.changed {
                                    ui.painter().rect_filled(
                                        ui.max_rect().expand2(egui::vec2(3.0, 0.0)),
                                        0.0,
                                        Color32::BLACK,
                                    );
                                    ui.label(
                                        RichText::new((i + 1).to_string()).color(Color32::WHITE),
                                    );
                                } else {
                                    ui.label((i + 1).to_string());
                                }
                            });
                            row.col(|ui| match h.last() {
                                Some(Some(ms)) => right(ui, RichText::new(ms.to_string())),
                                Some(None) => right(ui, RichText::new(tr!("Timeout")).color(p.red)),
                                None => {}
                            });
                            row.col(|ui| {
                                right(
                                    ui,
                                    RichText::new(
                                        avg.map(|a| format!("{a:.1}")).unwrap_or_default(),
                                    ),
                                )
                            });
                            row.col(|ui| {
                                right(
                                    ui,
                                    RichText::new(
                                        diff.map(|d| format!("{d:.1}")).unwrap_or_default(),
                                    ),
                                )
                            });
                            row.col(|ui| {
                                let text =
                                    h.ip.map(|ip| ip.to_string()).unwrap_or_else(|| "*".into());
                                right(ui, RichText::new(text));
                            });
                            row.col(|ui| {
                                ui.add(Label::new(&h.rdns).wrap_mode(fit(ui)));
                            });
                            row.col(|ui| {
                                let Some(ip) = h.ip else { return };
                                if !geo::is_public(ip) {
                                    ui.label(tr!("LAN"));
                                } else if let Some(g) = geo.get(&ip) {
                                    if let Some(f) = flags.filter(|f| f.has(&g.country_code)) {
                                        f.show(ui, &g.country_code, 11.0).on_hover_text(g.place());
                                    }
                                    ui.add(Label::new(g.provider()).wrap_mode(fit(ui)));
                                }
                            });
                            row.col(|ui| {
                                let size = egui::vec2(ui.available_width().max(60.0), row_h - 4.0);
                                ping_graph(ui, p, size, Some(&h.pings), crate::trace::HISTORY);
                            });
                        });
                    });
                if let Some(i) = autosize_request {
                    request_autosize(ui, "trace", i);
                }
            });
        });
}

/// Bar color like HLSW: green for normal ping, orange for a raised one, red for a high one.
/// A ping counts as raised/high when it is high in absolute terms (≥ 100 / 200 ms) or
/// compared to the average of the graph (spikes).
/// Ping that is drawn in the middle of the graph and turns the bars yellow; twice this is
/// red and the top of the default scale.
const PING_HIGH: f32 = 100.0;

/// Colour of the ping graph at a ping: green at 0 ms, yellow at 100 ms, red from 200 ms.
fn ping_color(ms: f32) -> Color32 {
    let green = Color32::from_rgb(30, 200, 40);
    let yellow = Color32::from_rgb(245, 215, 0);
    let red = Color32::from_rgb(230, 30, 25);
    let t = (ms / PING_HIGH).clamp(0.0, 2.0);
    if t <= 1.0 {
        green.lerp_to_gamma(yellow, t)
    } else {
        yellow.lerp_to_gamma(red, t - 1.0)
    }
}

/// HLSW ping graph: hatched gray area with one bar per query, fills from the left and
/// scrolls once full. Timeouts are full-height red bars.
fn ping_graph(
    ui: &mut Ui,
    p: &Palette,
    size: egui::Vec2,
    history: Option<&VecDeque<Option<u32>>>,
    capacity: usize,
) -> egui::Rect {
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter_at(rect);
    let empty: VecDeque<Option<u32>> = VecDeque::new();
    let history = history.unwrap_or(&empty);
    let step = rect.width() / capacity.max(2) as f32;
    let filled = rect.left() + step * history.len() as f32;

    // Hatched gray background over the whole graph, vertical gradient like HLSW.
    {
        let mut mesh = egui::Mesh::default();
        mesh.add_colored_rect(rect, p.graph_bg);
        let (top, bottom) = (p.graph_bg, p.graph_hatch);
        for (i, v) in mesh.vertices.iter_mut().enumerate() {
            v.color = if i < 2 { top } else { bottom };
        }
        painter.add(mesh);
        let mut x = rect.left() - rect.height();
        while x < rect.right() {
            painter.line_segment(
                [
                    egui::pos2(x, rect.bottom()),
                    egui::pos2(x + rect.height(), rect.top()),
                ],
                Stroke::new(1.0, p.graph_hatch),
            );
            x += 4.0;
        }
    }
    // Empty part: blue base line with tick marks.
    if filled < rect.right() {
        let y = rect.bottom() - 2.0;
        painter.hline(
            egui::Rangef::new(filled, rect.right()),
            y,
            Stroke::new(1.0, p.graph_line),
        );
        let mut tx = rect.left() + 12.0;
        while tx < rect.right() {
            if tx > filled {
                painter.vline(
                    tx,
                    egui::Rangef::new(y - 3.0, y),
                    Stroke::new(1.0, p.graph_line),
                );
            }
            tx += 12.0;
        }
    }

    // Fixed scale like a traffic light: 10 ms stays near the bottom, 100 ms reaches the
    // middle, 200 ms the top. Only servers that are slow all the time (90th percentile above
    // 200 ms) widen it, so their bars are not all cut off. Bars above the scale are clipped
    // at the top; their peak label shows the real value.
    let max = {
        let mut sorted: Vec<u32> = history.iter().flatten().copied().collect();
        sorted.sort_unstable();
        let p90 = sorted
            .get((sorted.len() * 9 / 10).min(sorted.len().saturating_sub(1)))
            .copied()
            .unwrap_or(0);
        (p90 as f32 * 1.25).max(PING_HIGH * 2.0)
    };
    let (sum, count) = history
        .iter()
        .flatten()
        .fold((0u64, 0u64), |(s, n), &p| (s + p as u64, n + 1));
    let avg = if count > 0 {
        sum as f32 / count as f32
    } else {
        0.0
    };
    let bar_w = step.max(1.0);
    // 3D look: every bar casts a soft shadow to the upper right (depth) and has a vertical
    // gradient (light top, dark foot) with a bright cap; wide bars also get lit / shaded
    // edges. Everything goes into two meshes, so long histories stay cheap.
    let depth = (rect.height() * 0.06).clamp(1.5, 3.0);
    let mut shadow = egui::Mesh::default();
    let mut bars = egui::Mesh::default();
    let shade = |c: Color32, t: f32| c.lerp_to_gamma(Color32::BLACK, t);
    let light = |c: Color32, t: f32| c.lerp_to_gamma(Color32::WHITE, t);
    let gradient = |mesh: &mut egui::Mesh, r: egui::Rect, top: Color32, bottom: Color32| {
        let start = mesh.vertices.len();
        mesh.add_colored_rect(r, top);
        for v in &mut mesh.vertices[start + 2..] {
            v.color = bottom;
        }
    };
    let y_of = |ms: f32| rect.bottom() - 1.0 - (ms / max).min(1.0) * (rect.height() - 2.0);
    for (i, sample) in history.iter().enumerate() {
        let x = rect.left() + step * i as f32;
        let (top, ms) = match sample {
            // at least 2 px, so a 0 ms answer is still visible
            Some(ping) => (y_of(*ping as f32).min(rect.bottom() - 3.0), *ping as f32),
            None => (rect.top(), f32::INFINITY),
        };
        // Timeouts are wider so a single one is visible, like in HLSW.
        let w = if sample.is_none() {
            bar_w.max(4.0)
        } else {
            bar_w
        };
        let bar = egui::Rect::from_min_max(egui::pos2(x, top), egui::pos2(x + w, rect.bottom()));
        shadow.add_colored_rect(
            bar.translate(egui::vec2(depth, -depth)).intersect(rect),
            Color32::from_black_alpha(45),
        );
        if sample.is_none() {
            let red = Color32::from_rgb(230, 30, 25);
            gradient(&mut bars, bar, light(red, 0.3), shade(red, 0.3));
        } else {
            // Colour by height: green at the foot, yellow at 100 ms, red towards 200 ms, so
            // every bar shows on its own how far up it reaches.
            let top_ms = ms.min(max);
            let mut stops = vec![0.0];
            for s in [PING_HIGH, PING_HIGH * 2.0] {
                if s < top_ms {
                    stops.push(s);
                }
            }
            stops.push(top_ms);
            for pair in stops.windows(2) {
                let (lo, hi) = (pair[0], pair[1]);
                let r = egui::Rect::from_min_max(
                    egui::pos2(x, y_of(hi).max(top)),
                    egui::pos2(x + w, if lo == 0.0 { rect.bottom() } else { y_of(lo) }),
                );
                // A slightly darker foot gives the bars depth.
                let foot = if lo == 0.0 {
                    shade(ping_color(lo), 0.25)
                } else {
                    ping_color(lo)
                };
                gradient(&mut bars, r, ping_color(hi), foot);
            }
        }
        let color = ping_color(ms.min(max));
        if bar.height() >= 3.0 {
            // bright cap on top
            bars.add_colored_rect(
                egui::Rect::from_min_size(bar.min, egui::vec2(w, 1.0)),
                light(color, 0.6),
            );
        }
        if w >= 3.0 {
            // lit left edge, shaded right edge
            bars.add_colored_rect(
                egui::Rect::from_min_size(bar.min, egui::vec2(1.0, bar.height())),
                Color32::from_white_alpha(70),
            );
            bars.add_colored_rect(
                egui::Rect::from_min_max(egui::pos2(bar.right() - 1.0, bar.top()), bar.max),
                Color32::from_black_alpha(70),
            );
        }
    }
    painter.add(shadow);
    painter.add(bars);

    // Glossy reflection over the upper half.
    let gloss = egui::Rect::from_min_max(rect.min, egui::pos2(rect.right(), rect.center().y));
    let mut mesh = egui::Mesh::default();
    gradient(
        &mut mesh,
        gloss,
        Color32::from_white_alpha(70),
        Color32::from_white_alpha(0),
    );
    painter.add(mesh);

    // Sunken frame: dark top / left, light bottom / right.
    let dark = Stroke::new(1.0, shade(p.list_border, 0.35));
    let lit = Stroke::new(1.0, Color32::from_white_alpha(200));
    let r = rect.shrink(0.5);
    painter.line_segment([r.left_bottom(), r.left_top()], dark);
    painter.line_segment([r.left_top(), r.right_top()], dark);
    painter.line_segment([r.right_top(), r.right_bottom()], lit);
    painter.line_segment([r.right_bottom(), r.left_bottom()], lit);
    let inner = rect.shrink(1.5);
    painter.line_segment(
        [inner.left_bottom(), inner.left_top()],
        Stroke::new(1.0, Color32::from_black_alpha(40)),
    );
    painter.line_segment(
        [inner.left_top(), inner.right_top()],
        Stroke::new(1.0, Color32::from_black_alpha(40)),
    );

    graph_labels(
        ui, &painter, &response, rect, history, step, max, avg, capacity,
    );
    rect
}

/// Numbers in the ping graph: scale lines, the average, labelled peaks, the current
/// value, and the value under the mouse. Small graphs (trace route rows) only get the
/// peaks and the hover value.
#[allow(clippy::too_many_arguments)]
fn graph_labels(
    ui: &Ui,
    painter: &egui::Painter,
    response: &egui::Response,
    rect: egui::Rect,
    history: &VecDeque<Option<u32>>,
    step: f32,
    max: f32,
    avg: f32,
    capacity: usize,
) {
    if history.is_empty() {
        return;
    }
    let y_of = |v: f32| rect.bottom() - 1.0 - (v / max).min(1.0) * (rect.height() - 2.0);
    let x_of = |i: usize| rect.left() + step * i as f32 + step.max(1.0) / 2.0;
    let small = egui::FontId::proportional(9.0);
    let ink = Color32::from_gray(40);
    // Where a label goes: anchored at `pos`, moved inside the graph.
    let fit = |pos: egui::Pos2, align: egui::Align2, text: &str| {
        let size = painter
            .layout_no_wrap(text.to_string(), small.clone(), ink)
            .size();
        let r = align.anchor_size(pos, size).expand2(egui::vec2(2.0, 0.0));
        let dx =
            (rect.left() + 1.0 - r.left()).max(0.0) - (r.right() - rect.right() + 1.0).max(0.0);
        let dy =
            (rect.top() + 1.0 - r.top()).max(0.0) - (r.bottom() - rect.bottom() + 1.0).max(0.0);
        r.translate(egui::vec2(dx, dy))
    };
    // Text with a light halo in the rect from `fit`.
    let draw = |r: egui::Rect, text: String, color: Color32| {
        let galley = painter.layout_no_wrap(text, small.clone(), color);
        painter.rect_filled(r, 2.0, Color32::from_white_alpha(170));
        painter.galley(r.min + egui::vec2(2.0, 0.0), galley, color);
        r
    };
    let label = |pos: egui::Pos2, align: egui::Align2, text: String, color: Color32| {
        draw(fit(pos, align, &text), text, color)
    };
    let tall = rect.height() >= 40.0;
    let mut placed: Vec<egui::Rect> = Vec::new();

    // Current value at the newest bar; placed first so the other labels keep clear of it.
    let current = if tall && let Some(last) = history.back() {
        let i = history.len() - 1;
        let (text, y, color) = match last {
            Some(v) => (format!("{v} ms"), y_of(*v as f32), ink),
            None => (
                tr!("Timeout").to_string(),
                rect.top() + 10.0,
                Color32::from_rgb(200, 0, 0),
            ),
        };
        let r = fit(
            egui::pos2(x_of(i) + 4.0, y),
            egui::Align2::LEFT_BOTTOM,
            &text,
        );
        placed.push(r.expand(1.0));
        Some((r, text, color))
    } else {
        None
    };

    if tall {
        // Scale: up to three "nice" grid lines with their value on the left.
        let target = max / 3.0;
        let magnitude = 10f32.powf(target.log10().floor());
        let nice = [1.0, 2.0, 2.5, 5.0, 10.0]
            .iter()
            .map(|m| m * magnitude)
            .find(|s| *s >= target)
            .unwrap_or(target);
        let mut v = nice;
        let mut scale = Vec::new();
        while v < max {
            let y = y_of(v);
            if y > rect.top() + 6.0 {
                painter.hline(
                    rect.x_range(),
                    y,
                    Stroke::new(1.0, Color32::from_black_alpha(25)),
                );
                let text = format!("{v}");
                let r = fit(
                    egui::pos2(rect.left() + 3.0, y),
                    egui::Align2::LEFT_CENTER,
                    &text,
                );
                if !placed.iter().any(|p| p.intersects(r)) {
                    scale.push(draw(r, text, Color32::from_gray(110)));
                }
            }
            v += nice;
        }
        placed.extend(scale);
        // Average: dashed line; its value goes right above the line, or – when the current
        // value sits there – below it, further left, or on the left side.
        if avg > 0.0 {
            let y = y_of(avg);
            painter.add(egui::Shape::dashed_line(
                &[egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
                Stroke::new(1.0, Color32::from_rgb(30, 90, 200)),
                5.0,
                3.0,
            ));
            let text = format!("Ø {avg:.0} ms");
            let right = rect.right() - 3.0;
            let left = rect.left() + 40.0;
            let candidates = [
                (egui::pos2(right, y - 1.0), egui::Align2::RIGHT_BOTTOM),
                (egui::pos2(right, y + 1.0), egui::Align2::RIGHT_TOP),
                (
                    egui::pos2(right - 70.0, y - 1.0),
                    egui::Align2::RIGHT_BOTTOM,
                ),
                (egui::pos2(right - 70.0, y + 1.0), egui::Align2::RIGHT_TOP),
                (egui::pos2(left, y - 1.0), egui::Align2::LEFT_BOTTOM),
                (egui::pos2(left, y + 1.0), egui::Align2::LEFT_TOP),
            ];
            let r = candidates
                .iter()
                .map(|&(pos, align)| fit(pos, align, &text))
                .find(|r| !placed.iter().any(|p| p.intersects(*r)));
            if let Some(r) = r {
                placed.push(draw(r, text, Color32::from_rgb(30, 70, 170)));
            }
        }
    }

    // Peaks: local maxima clearly above the average, biggest first, never overlapping.
    let window = (capacity / 25).max(4);
    let mut peaks: Vec<(usize, u32)> = history
        .iter()
        .enumerate()
        .filter_map(|(i, v)| v.map(|v| (i, v)))
        .filter(|&(i, v)| {
            (v as f32) > avg * 1.4 + 8.0
                && history
                    .range(i.saturating_sub(window)..(i + window + 1).min(history.len()))
                    .flatten()
                    .all(|&o| o <= v)
        })
        .collect();
    peaks.sort_by_key(|p| std::cmp::Reverse(p.1));
    for (i, v) in peaks.into_iter().take(if tall { 8 } else { 3 }) {
        let pos = egui::pos2(x_of(i), y_of(v as f32) - 1.0);
        let text = v.to_string();
        let r = fit(pos, egui::Align2::CENTER_BOTTOM, &text);
        if placed.iter().any(|p| p.intersects(r.expand(1.0))) {
            continue;
        }
        placed.push(label(pos, egui::Align2::CENTER_BOTTOM, text, ink));
    }

    if let Some((r, text, color)) = current {
        draw(r, text, color);
    }

    // Mouse over the graph: cursor line and the value of that query.
    if let Some(pos) = response.hover_pos() {
        let i = ((pos.x - rect.left()) / step).floor().max(0.0) as usize;
        if let Some(sample) = history.get(i) {
            let x = x_of(i);
            painter.vline(
                x,
                rect.y_range(),
                Stroke::new(1.0, Color32::from_black_alpha(120)),
            );
            let text = match sample {
                Some(v) => format!("{v} ms"),
                None => tr!("Timeout").to_string(),
            };
            label(
                egui::pos2(x + 4.0, rect.top() + 2.0),
                egui::Align2::LEFT_TOP,
                text,
                Color32::BLACK,
            );
            ui.ctx().request_repaint();
        }
    }
}

/// Search field above a list. Returns the lower-cased search text.
fn filter_bar(
    ui: &mut Ui,
    p: &Palette,
    id: &str,
    text: &mut String,
    hint: &str,
    total: usize,
) -> String {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.label(RichText::new(tr!("Filter:")).color(p.weak_text));
        ui.add(
            TextEdit::singleline(text)
                .align(egui::Align2::LEFT_CENTER)
                .id_salt(id)
                .hint_text(hint)
                .desired_width(180.0),
        )
        .with_edit_menu();
        if !text.is_empty()
            && ui
                .small_button("x")
                .on_hover_text(tr!("Clear filter"))
                .clicked()
        {
            text.clear();
        }
        ui.label(RichText::new(tr!("{total} total", total = total)).color(p.weak_text));
    });
    ui.add_space(1.0);
    text.trim().to_lowercase()
}

struct PlayerRow {
    player: Player,
    status: Option<StatusPlayer>,
    country: String,
    country_name: String,
    provider: String,
    log: Option<LogPlayer>,
    /// Entry of the Global Player ID Database.
    db: Option<IdEntry>,
}

#[derive(Default)]
struct PlayerTableData<'a> {
    server: Option<ServerId>,
    /// Visible columns (titles), see [`PLAYER_COLUMNS`].
    shown: &'a [String],
    rows: Vec<PlayerRow>,
    flags: Option<&'a Flags>,
    has_status: bool,
    rcon_ok: bool,
}

/// All columns of HLSW's players list: (title, available, initial width, minimum width).
/// Columns openHLSW has no data for are shown greyed out in the header menu, like HLSW does
/// for games that do not provide them. Kills, deaths, teams, damage and health come from the
/// server log (Get Log / Auto Update Status), ID, Global ID, ping, loss, rate, slot and
/// address from RCON `status`, country and provider from the address. The country flag is
/// drawn in front of the name: a column of its own stood empty before "#" without a flag.
const PLAYER_COLUMNS: [(&str, bool, f32, f32); 30] = [
    ("#", true, 24.0, 20.0),
    ("Name", true, 200.0, 80.0),
    ("Score", true, 40.0, 30.0),
    ("Frags", true, 40.0, 30.0),
    ("Kills", true, 36.0, 30.0),
    ("Deaths", true, 44.0, 30.0),
    ("Skill", true, 40.0, 30.0),
    ("Time", true, 62.0, 50.0),
    ("ID", true, 30.0, 20.0),
    ("Global ID", true, 150.0, 60.0),
    ("Global ID Database Names", true, 120.0, 60.0),
    ("Global ID Database Comment", true, 120.0, 60.0),
    ("Ping", true, 36.0, 30.0),
    ("Loss", true, 34.0, 30.0),
    ("Honor (AAO)", false, 50.0, 30.0),
    ("Rate", true, 56.0, 30.0),
    ("QPort", false, 50.0, 30.0),
    ("Slot", true, 34.0, 24.0),
    ("Addr", true, 140.0, 60.0),
    ("Country Name", true, 100.0, 50.0),
    ("Provider", true, 150.0, 60.0),
    ("Team", true, 70.0, 40.0),
    ("Bot", true, 34.0, 24.0),
    ("Model", false, 70.0, 40.0),
    ("Extra", false, 70.0, 40.0),
    ("Statistics (Frags,Death,Efficiency)", true, 110.0, 60.0),
    ("Statistics - Teamkills", true, 60.0, 40.0),
    ("Statistics - Suicides", true, 60.0, 40.0),
    ("Statistics - Damage (HP,Armor)", true, 90.0, 50.0),
    ("Health (HP,Armor)", true, 70.0, 40.0),
];

/// Size of the country flag in front of a player's name (3:2, see [`Flags::show`]).
const FLAG_HEIGHT: f32 = 11.0;
const FLAG_WIDTH: f32 = FLAG_HEIGHT * 1.5;

/// Columns of the players list drawn for the shown titles (saved in the settings). Titles
/// that are no column (any more, such as "Country" of older versions) are left out.
fn player_columns(shown: &[String]) -> Vec<&'static (&'static str, bool, f32, f32)> {
    PLAYER_COLUMNS
        .iter()
        .filter(|c| c.1 && (c.0 == "Name" || shown.iter().any(|h| h == c.0)))
        .collect()
}

/// Sort key of a players list cell.
#[derive(PartialEq)]
enum CellKey {
    Num(f64),
    Text(String),
}

impl PartialOrd for CellKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(match (self, other) {
            (CellKey::Num(a), CellKey::Num(b)) => a.total_cmp(b),
            (CellKey::Text(a), CellKey::Text(b)) => natural_cmp(a, b),
            (CellKey::Num(_), CellKey::Text(_)) => Ordering::Less,
            (CellKey::Text(_), CellKey::Num(_)) => Ordering::Greater,
        })
    }
}

/// Text order of all lists: case-insensitive, digit runs compared as numbers
/// ("Server 9" < "Server 10", "10.0.0.9" < "10.0.0.10", "2 / 16" < "10 / 16").
fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let run = |it: &mut std::iter::Peekable<std::str::Chars<'_>>| {
                    let mut n = String::new();
                    while let Some(c) = it.next_if(char::is_ascii_digit) {
                        n.push(c);
                    }
                    n.trim_start_matches('0').to_string()
                };
                let (m, n) = (run(&mut x), run(&mut y));
                let ord = m.len().cmp(&n.len()).then_with(|| m.cmp(&n));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(c), Some(d)) => {
                let ord = c.to_lowercase().cmp(d.to_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                x.next();
                y.next();
            }
        }
    }
}

/// Text and sort key of one players list cell.
fn player_cell(r: &PlayerRow, title: &str) -> (String, CellKey) {
    let st = r.status.as_ref();
    let log = r.log.as_ref();
    let num = |v: Option<f64>| v.map_or(CellKey::Num(-1.0), CellKey::Num);
    let text = |t: String| {
        let k = CellKey::Text(t.to_lowercase());
        (t, k)
    };
    let parsed = |t: String| {
        let k = num(t.trim().trim_end_matches('%').parse().ok());
        (t, k)
    };
    match title {
        "#" => (String::new(), CellKey::Num(r.player.index as f64)),
        "Name" => text(r.player.name.clone()),
        "Score" | "Frags" => (
            r.player.score.to_string(),
            CellKey::Num(r.player.score as f64),
        ),
        "Kills" => match log {
            Some(l) => (l.kills.to_string(), CellKey::Num(l.kills as f64)),
            None => (String::new(), num(None)),
        },
        "Deaths" => match (log, r.player.deaths) {
            (Some(l), _) => (l.deaths.to_string(), CellKey::Num(l.deaths as f64)),
            (None, Some(d)) => (d.to_string(), CellKey::Num(d as f64)),
            (None, None) => (String::new(), num(None)),
        },
        "Skill" => match r.player.skill {
            Some(v) => (v.to_string(), CellKey::Num(v as f64)),
            None => (String::new(), num(None)),
        },
        "Time" => (
            format_duration(r.player.duration),
            CellKey::Num(r.player.duration as f64),
        ),
        "ID" => parsed(st.map(|s| s.userid.to_string()).unwrap_or_default()),
        "Global ID" => text(st.map(|s| s.steam_id.clone()).unwrap_or_default()),
        "Global ID Database Names" => {
            text(r.db.as_ref().map(IdEntry::names_text).unwrap_or_default())
        }
        "Global ID Database Comment" => {
            text(r.db.as_ref().map(|e| e.comment.clone()).unwrap_or_default())
        }
        "Ping" => parsed(
            st.map(|s| s.ping.clone())
                .or_else(|| r.player.ping.map(|p| p.to_string()))
                .unwrap_or_default(),
        ),
        "Loss" => parsed(st.map(|s| s.loss.clone()).unwrap_or_default()),
        "Rate" => parsed(st.map(|s| s.rate.clone()).unwrap_or_default()),
        "Slot" => parsed(
            st.and_then(|s| s.slot)
                .map(|n| n.to_string())
                .unwrap_or_default(),
        ),
        "Addr" => {
            let addr = st
                .and_then(|s| s.ip)
                .map(|ip| match st.and_then(|s| s.port) {
                    Some(port) => SocketAddr::new(ip, port).to_string(),
                    None => ip.to_string(),
                });
            text(addr.unwrap_or_default())
        }
        "Country Name" => text(r.country_name.clone()),
        "Provider" => text(r.provider.clone()),
        "Team" => text(
            log.map(|l| l.team.clone())
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| r.player.team.clone()),
        ),
        "Bot" => {
            let bot = r.player.bot
                || st.is_some_and(|s| {
                    s.steam_id.eq_ignore_ascii_case("BOT") || s.state.eq_ignore_ascii_case("BOT")
                });
            text(if bot { "BOT".into() } else { String::new() })
        }
        "Statistics (Frags,Death,Efficiency)" => match log {
            Some(l) => {
                let eff = if l.kills + l.deaths > 0 {
                    l.kills as f64 * 100.0 / (l.kills + l.deaths) as f64
                } else {
                    0.0
                };
                (
                    format!("{} / {} / {eff:.0}%", l.kills, l.deaths),
                    CellKey::Num(eff),
                )
            }
            None => (String::new(), num(None)),
        },
        "Statistics - Teamkills" => match log {
            Some(l) => (l.teamkills.to_string(), CellKey::Num(l.teamkills as f64)),
            None => (String::new(), num(None)),
        },
        "Statistics - Suicides" => match log {
            Some(l) => (l.suicides.to_string(), CellKey::Num(l.suicides as f64)),
            None => (String::new(), num(None)),
        },
        "Statistics - Damage (HP,Armor)" => match log {
            Some(l) => (
                format!("{} / {}", l.damage_hp, l.damage_armor),
                CellKey::Num(l.damage_hp as f64),
            ),
            None => (String::new(), num(None)),
        },
        "Health (HP,Armor)" => match log.and_then(|l| l.health) {
            Some((hp, armor)) => (format!("{hp} / {armor}"), CellKey::Num(hp as f64)),
            None => (String::new(), num(None)),
        },
        _ => (String::new(), num(None)),
    }
}

/// Order of two rows of the players list, sorted by column `sort.0` (ascending when `sort.1`).
fn player_order(a: &PlayerRow, b: &PlayerRow, sort: (PlayerCol, bool)) -> Ordering {
    let human = |r: &PlayerRow| player_cell(r, "Bot").0.is_empty();
    let ord = if sort.0 == "#" {
        // Bots get the low numbers, then the players in query order; Source servers
        // send index 0 for every player, so there the longest connected comes first.
        human(a)
            .cmp(&human(b))
            .then(a.player.index.cmp(&b.player.index))
            .then(b.player.duration.total_cmp(&a.player.duration))
    } else {
        player_cell(a, sort.0)
            .1
            .partial_cmp(&player_cell(b, sort.0).1)
            .unwrap_or(Ordering::Equal)
    };
    let ord = if sort.1 { ord } else { ord.reverse() };
    // Equal keys: fixed order, so rows do not swap places on every refresh.
    ord.then_with(|| natural_cmp(&a.player.name, &b.player.name))
        .then(a.player.index.cmp(&b.player.index))
}

fn players_table(
    ui: &mut Ui,
    p: &Palette,
    data: &PlayerTableData<'_>,
    needle: &str,
    sort: &mut (PlayerCol, bool),
    sel: &mut Selection,
    actions: &mut Vec<Action>,
) {
    let mut list: Vec<&PlayerRow> = data
        .rows
        .iter()
        .filter(|r| {
            needle.is_empty()
                || r.player.name.to_lowercase().contains(needle)
                || r.status.as_ref().is_some_and(|s| {
                    s.steam_id.to_lowercase().contains(needle)
                        || s.ip.is_some_and(|ip| ip.to_string().contains(needle))
                })
        })
        .collect();
    list.sort_by(|a, b| player_order(a, b, *sort));
    // "#" belongs to the player: its place in the "#" order of all players, so it
    // stays with the player when the list is sorted by another column or filtered.
    let mut by_number: Vec<&PlayerRow> = data.rows.iter().collect();
    by_number.sort_by(|a, b| player_order(a, b, ("#", true)));
    let number = |r: &PlayerRow| {
        by_number
            .iter()
            .position(|x| std::ptr::eq(*x, r))
            .map_or(0, |i| i + 1)
    };
    let order: Vec<&str> = list.iter().map(|r| r.player.name.as_str()).collect();
    sel.retain(&order);
    let marked: Vec<&PlayerRow> = list
        .iter()
        .copied()
        .filter(|r| sel.contains(&r.player.name))
        .collect();
    // Ctrl+C / Ctrl+A while the mouse is over the list.
    if ui.rect_contains_pointer(ui.max_rect()) && !ui.ctx().text_edit_focused() {
        let (copy, all) = ui.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::COMMAND, Key::C),
                i.consume_key(egui::Modifiers::COMMAND, Key::A),
            )
        });
        if copy && !marked.is_empty() {
            actions.push(Action::CopyText(players_as_text(&marked, &number)));
        }
        if all {
            sel.keys = order.iter().map(|k| k.to_string()).collect();
        }
    }
    let mut clicked: Option<(String, egui::Modifiers)> = None;
    let scroll_to =
        arrow_keys(ui.ctx(), "players").and_then(|(down, shift)| sel.step(&order, down, shift));

    let autosize = take_autosize(ui, "players");
    let mut autosize_request = None;
    let visible = |title: &str| title == "Name" || data.shown.iter().any(|h| h == title);
    let columns = player_columns(data.shown);
    // Unavailable columns are listed greyed out, like in HLSW.
    let menu_items: Vec<(&str, bool, bool)> = PLAYER_COLUMNS
        .iter()
        .map(|c| (c.0, c.1 && visible(c.0), c.1 && c.0 != "Name"))
        .collect();
    let fit_all = fit_all_pending(ui, "players");
    // Double click on a header / separator: fit the column to all players;
    // "Fit all columns": every column.
    let fit_widths: Vec<Option<f32>> = columns
        .iter()
        .enumerate()
        .map(|(i, &&(title, ..))| {
            (fit_all || autosize == Some(i)).then(|| {
                fit_column(
                    ui,
                    title,
                    list.iter().map(|r| match title {
                        "#" => (format!("{:02}", number(r)), 0.0),
                        "Name" if data.flags.is_some_and(|f| f.has(&r.country)) => (
                            r.player.name.clone(),
                            FLAG_WIDTH + ui.spacing().item_spacing.x,
                        ),
                        _ => (player_cell(r, title).0, 0.0),
                    }),
                )
            })
        })
        .collect();
    // Registered before the rows, so they keep their clicks and only drags reach it.
    let band_area = ui.max_rect();
    let band = ui.interact(
        band_area,
        egui::Id::unique("players_band"),
        Sense::click_and_drag(),
    );
    let mut first_row: Option<(usize, egui::Rect)> = None;
    let mut table = styled_table(ui, "players").sense(Sense::click());
    if let Some(i) = scroll_to {
        table = table.scroll_to_row(i, None);
    }
    for (i, &&(title, _, w, min)) in columns.iter().enumerate() {
        table = table.keyed_column(
            title,
            sized(Column::initial(w).at_least(min).clip(true), fit_widths[i]),
        );
    }
    table
        .column(Column::remainder())
        .header(HEADER_HEIGHT, |mut h| {
            for (i, &&(title, ..)) in columns.iter().enumerate() {
                h.col(|ui| {
                    let (auto, resp) = sort_header(ui, p, title, title, sort);
                    if auto {
                        autosize_request = Some(i);
                    }
                    resp.rows_context_menu(|ui| column_menu(ui, true, &menu_items, actions));
                });
            }
            h.col(|ui| {
                let resp = header_cell(ui, p, |ui| {
                    if !data.has_status && data.server.is_some() {
                        let hint = if data.rcon_ok {
                            tr!("loading status…")
                        } else {
                            tr!("Global ID / Addr / Ping need RCON (Rcon Config → Test)")
                        };
                        ui.add(
                            Label::new(RichText::new(hint).color(p.weak_text)).wrap_mode(fit(ui)),
                        );
                    }
                });
                resp.rows_context_menu(|ui| column_menu(ui, true, &menu_items, actions));
            });
        })
        .body(|body| {
            body.rows(ROW_HEIGHT, list.len(), |mut row| {
                let r = list[row.index()];
                let n = number(r);
                row.set_selected(sel.contains(&r.player.name));
                for &&(title, ..) in &columns {
                    row.col(|ui| match title {
                        "#" => {
                            ui.label(format!("{n:02}"));
                        }
                        "Name" => {
                            // Known country: its flag in front of the name, no gap without.
                            if let Some(f) = data.flags.filter(|f| f.has(&r.country)) {
                                let tip = if r.country_name.is_empty() {
                                    r.country.to_uppercase()
                                } else {
                                    r.country_name.clone()
                                };
                                f.show(ui, &r.country, FLAG_HEIGHT).on_hover_text(tip);
                            }
                            // Global ID Database type colours the name (Friend, Lamer, …).
                            let mut text = RichText::new(&r.player.name);
                            if let Some([red, g, b]) = r.db.as_ref().and_then(|e| e.kind.color()) {
                                text = text.color(Color32::from_rgb(red, g, b));
                            }
                            let resp =
                                ui.add(Label::new(text).wrap_mode(fit(ui)).selectable(false));
                            if let Some(c) = r.db.as_ref().map(|e| &e.comment)
                                && !c.is_empty()
                            {
                                resp.on_hover_text(c);
                            }
                        }
                        _ => {
                            let text = player_cell(r, title).0;
                            ui.add(Label::new(text).wrap_mode(fit(ui)).selectable(false));
                        }
                    });
                }
                row.col(|_| {});

                let resp = row.response();
                first_row.get_or_insert((row.index(), resp.rect));
                if resp.clicked() {
                    clicked = Some((r.player.name.clone(), ui_modifiers(&resp)));
                }
                if resp.secondary_clicked() {
                    sel.right_click(&r.player.name);
                    set_active_list(&resp.ctx, "players");
                }
                let Some(server) = data.server else { return };
                // The menu acts on all marked players (or the one under the mouse).
                let targets: Vec<&PlayerRow> = if sel.contains(&r.player.name) && marked.len() > 1 {
                    marked.clone()
                } else {
                    vec![r]
                };
                resp.rows_context_menu(|ui| {
                    player_context_menu(ui, data, server, &targets, &list, &number, actions)
                });
            });
        });
    if let Some((key, mods)) = clicked {
        sel.click(&key, &order, mods);
        set_active_list(ui.ctx(), "players");
    }
    rubber_band(
        ui,
        p,
        &band,
        band_area.top() + HEADER_HEIGHT,
        first_row,
        &order,
        sel,
    );
    if let Some(i) = autosize_request {
        request_autosize(ui, "players", i);
    }
}

/// Drag selection like in HLSW: a rectangle dragged from anywhere below the header selects
/// every row it touches (with Ctrl in addition to the rows already selected); a click
/// below the last row clears the selection. `first_row` is the first row drawn and its rect.
fn rubber_band(
    ui: &Ui,
    p: &Palette,
    band: &egui::Response,
    body_top: f32,
    first_row: Option<(usize, egui::Rect)>,
    order: &[&str],
    sel: &mut Selection,
) {
    let ctrl = ui_modifiers(band).command;
    if band.clicked() && !ctrl {
        sel.keys.clear();
    }
    let Some((i, r)) = first_row else { return };
    // Row positions relative to the first row, so the rectangle stays put while scrolling.
    let stride = r.height();
    let top0 = r.top() - i as f32 * stride;
    let ctx = ui.ctx();
    if band.drag_started_by(egui::PointerButton::Primary)
        && let Some(o) = ctx.input(|i| i.pointer.press_origin())
        && o.y >= body_top
    {
        let base = if ctrl {
            sel.keys.clone()
        } else {
            HashSet::new()
        };
        ctx.data_mut(|d| d.insert_temp(band.id, (o.x, o.y - top0, base)));
        set_active_list(ctx, "players");
    }
    let Some((x0, y0, base)) = ctx.data(|d| d.get_temp::<(f32, f32, HashSet<String>)>(band.id))
    else {
        return;
    };
    let pos = ctx.pointer_latest_pos().filter(|_| band.dragged());
    let Some(pos) = pos else {
        ctx.data_mut(|d| d.remove::<(f32, f32, HashSet<String>)>(band.id));
        return;
    };
    let rows = band_rows(y0, pos.y - top0, stride, order.len());
    sel.keys = base;
    if let Some((a, b)) = rows {
        sel.keys.extend(order[a..=b].iter().map(|k| k.to_string()));
        sel.anchor = Some(order[a].to_string());
        sel.cursor = Some(order[b].to_string());
    }
    let rect = egui::Rect::from_two_pos(egui::pos2(x0, y0 + top0), pos);
    let clip = egui::Rect::from_min_max(egui::pos2(band.rect.left(), body_top), band.rect.max);
    let points = [
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
        rect.left_top(),
    ];
    ui.painter()
        .with_clip_rect(clip.intersect(ui.clip_rect()))
        .add(egui::Shape::dashed_line(
            &points,
            Stroke::new(1.0, p.text),
            1.0,
            1.0,
        ));
}

/// First and last of `len` rows (each `stride` high, row 0 at 0) between the heights `y0`
/// and `y1`; `None` if the band misses every row.
fn band_rows(y0: f32, y1: f32, stride: f32, len: usize) -> Option<(usize, usize)> {
    let (lo, hi) = (y0.min(y1), y0.max(y1));
    if len == 0 || hi < 0.0 || lo >= len as f32 * stride {
        return None;
    }
    let a = (lo.max(0.0) / stride) as usize;
    let b = ((hi / stride) as usize).min(len - 1);
    Some((a, b))
}

/// Tab separated copy of the visible player table (HLSW "Copy → Whole Table").
fn players_as_text(list: &[&PlayerRow], number: &dyn Fn(&PlayerRow) -> usize) -> String {
    let mut out = String::from("#\tName\tFrags\tTime\tPing\tLoss\tSteam ID\tIP\n");
    for r in list {
        let st = r.status.as_ref();
        let f = |g: fn(&StatusPlayer) -> String| st.map(g).unwrap_or_default();
        out.push_str(&format!(
            "{:02}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            number(r),
            r.player.name,
            r.player.score,
            format_duration(r.player.duration),
            f(|s| s.ping.clone()),
            f(|s| s.loss.clone()),
            f(|s| s.steam_id.clone()),
            f(|s| s.ip.map(|ip| ip.to_string()).unwrap_or_default()),
        ));
    }
    out
}

const BAN_DURATIONS: [(&str, u32); 6] = [
    ("Permanent", 0),
    ("5 minutes", 5),
    ("30 minutes", 30),
    ("1 hour", 60),
    ("1 day", 1440),
    ("1 week", 10080),
];

/// Right-click menu of the player list, laid out like HLSW's. Acts on all marked players
/// (`targets`); copies put one line per player.
fn player_context_menu(
    ui: &mut Ui,
    data: &PlayerTableData<'_>,
    server: ServerId,
    targets: &[&PlayerRow],
    list: &[&PlayerRow],
    number: &dyn Fn(&PlayerRow) -> usize,
    actions: &mut Vec<Action>,
) {
    let Some(&r) = targets.first() else { return };
    let single = targets.len() == 1;
    let steam_of = |r: &PlayerRow| {
        r.status
            .as_ref()
            .map(|s| s.steam_id.clone())
            .unwrap_or_default()
    };
    let addr_of = |r: &PlayerRow| {
        let st = r.status.as_ref();
        st.and_then(|s| s.ip)
            .map(|ip| match st.and_then(|s| s.port) {
                Some(port) => SocketAddr::new(ip, port).to_string(),
                None => ip.to_string(),
            })
    };
    // One line per marked player; players without that value are skipped.
    let lines = |f: &dyn Fn(&PlayerRow) -> Option<String>| {
        let v: Vec<String> = targets
            .iter()
            .filter_map(|r| f(r))
            .filter(|t| !t.is_empty())
            .collect();
        (!v.is_empty()).then(|| v.join("\n"))
    };
    let mut copy = |ui: &mut Ui, label: &str, text: Option<String>| {
        if ui
            .add_enabled(
                text.as_deref().is_some_and(|t| !t.is_empty()),
                Button::new(label),
            )
            .clicked()
        {
            actions.push(Action::CopyText(text.unwrap_or_default()));
            ui.close();
        }
    };
    let sid_of = |r: &PlayerRow| SteamId::parse(&steam_of(r));
    ui.menu_button(tr!("Copy"), |ui| {
        copy(ui, tr!("Name"), lines(&|r| Some(r.player.name.clone())));
        // Bots and LAN players have no real Steam ID: copy what the server reported.
        copy(
            ui,
            tr!("Steam ID"),
            lines(&|r| Some(sid_of(r).map(|s| s.steam2()).unwrap_or_else(|| steam_of(r)))),
        );
        copy(
            ui,
            tr!("Steam ID3"),
            lines(&|r| sid_of(r).map(|s| s.steam3())),
        );
        copy(
            ui,
            tr!("Steam ID64"),
            lines(&|r| sid_of(r).map(|s| s.steam64().to_string())),
        );
        copy(
            ui,
            tr!("Steam Profile URL"),
            lines(&|r| sid_of(r).map(|s| s.profile_url())),
        );
        copy(ui, tr!("Addr"), lines(&addr_of));
        ui.separator();
        if !single {
            copy(
                ui,
                tr!("Marked Rows"),
                Some(players_as_text(targets, number)),
            );
        }
        copy(ui, tr!("Whole Table"), Some(players_as_text(list, number)));
    });
    let profiles: Vec<String> = targets
        .iter()
        .filter_map(|r| sid_of(r).map(|s| s.profile_url()))
        .collect();
    let profile = ui
        .add_enabled(!profiles.is_empty(), Button::new(tr!("Open Steam Profile")))
        .on_disabled_hover_text(if r.status.is_none() {
            tr!("Needs the Steam ID from RCON status (Rcon Config → Test)")
        } else {
            tr!("No Steam account (bot or LAN player)")
        });
    if profile.clicked() {
        actions.extend(profiles.into_iter().map(Action::OpenUrl));
        ui.close();
    }
    let with_id: Vec<(String, String)> = targets
        .iter()
        .filter(|r| sid_of(r).is_some())
        .map(|r| (steam_of(r), r.player.name.clone()))
        .collect();
    ui.add_enabled_ui(!with_id.is_empty(), |ui| {
        ui.menu_button(tr!("Global ID Database"), |ui| {
            if ui
                .add_enabled(
                    with_id.len() == 1,
                    Button::new(tr!("Open in Global ID Database Editor...")),
                )
                .clicked()
            {
                actions.push(Action::IdDbSetKind {
                    id: with_id[0].0.clone(),
                    name: with_id[0].1.clone(),
                    kind: None,
                });
                ui.close();
            }
            ui.separator();
            for k in IdKind::ALL {
                let current = single && r.db.as_ref().is_some_and(|e| e.kind == k);
                if ui
                    .radio(
                        current,
                        tr!("Set to {type}", type = crate::i18n::t(k.name())),
                    )
                    .clicked()
                {
                    for (id, name) in &with_id {
                        actions.push(Action::IdDbSetKind {
                            id: id.clone(),
                            name: name.clone(),
                            kind: Some(k),
                        });
                    }
                    ui.close();
                }
            }
        });
    });
    ui.separator();
    if ui
        .add_enabled(data.rcon_ok, Button::new(tr!("Rcon Status Command")))
        .clicked()
    {
        actions.push(Action::RconStatus(server));
        ui.close();
    }
    ui.separator();
    // Everything below needs the userid from RCON `status`.
    let with_status: Vec<&StatusPlayer> =
        targets.iter().filter_map(|r| r.status.as_ref()).collect();
    // Several marked players: HLSW's "Multi Kick", "Multi Ban ID", … entries.
    let (kick, kick_connect, ban_id, ban_id_kick, ban_ip, ban_ip_kick) = if single {
        (
            tr!("Kick"),
            tr!("Kick & Connect"),
            tr!("Ban ID"),
            tr!("Ban ID Kick"),
            tr!("Ban IP"),
            tr!("Ban IP Kick"),
        )
    } else {
        (
            tr!("Multi Kick"),
            tr!("Multi Kick & Connect"),
            tr!("Multi Ban ID"),
            tr!("Multi Ban ID Kick"),
            tr!("Multi Ban IP"),
            tr!("Multi Ban IP Kick"),
        )
    };
    if with_status.is_empty() {
        for label in [kick, kick_connect, ban_id, ban_id_kick, ban_ip, ban_ip_kick] {
            ui.add_enabled(false, Button::new(label))
                .on_disabled_hover_text(tr!("Needs RCON (Rcon Config → Test)"));
        }
        return;
    }
    if ui.button(kick).clicked() {
        for st in &with_status {
            actions.push(Action::KickPlayer(server, st.userid));
        }
        ui.close();
    }
    // Takes over one slot: only for a single player.
    if ui
        .add_enabled(with_status.len() == 1, Button::new(kick_connect))
        .clicked()
    {
        actions.push(Action::KickAndConnect(server, with_status[0].userid));
        ui.close();
    }
    ui.separator();
    for (label, by_ip, kick) in [
        (ban_id, false, false),
        (ban_id_kick, false, true),
        (ban_ip, true, false),
        (ban_ip_kick, true, true),
    ] {
        let bans: Vec<(u32, String)> = with_status
            .iter()
            .filter_map(|st| {
                let target = if by_ip {
                    st.ip.map(|ip| ip.to_string())
                } else {
                    Some(st.steam_id.clone())
                };
                target.map(|t| (st.userid, t))
            })
            .collect();
        if bans.is_empty() {
            ui.add_enabled(false, Button::new(label));
            continue;
        }
        ui.menu_button(label, |ui| {
            for (dur, minutes) in BAN_DURATIONS {
                if ui.button(crate::i18n::t(dur)).clicked() {
                    for (userid, target) in &bans {
                        actions.push(Action::BanPlayer {
                            id: server,
                            userid: *userid,
                            target: target.clone(),
                            ip: by_ip,
                            kick,
                            minutes,
                        });
                    }
                    ui.close();
                }
            }
        });
    }
}

/// Selection key of a server info row in the rules list, so it never matches a cvar of
/// the same name (GameSpy servers have a `gamename` rule).
fn info_rule_id(key: &str) -> String {
    format!("\u{1}{key}")
}

/// The cvars, then (always at the end, on a grey background) HLSW's server info rows.
#[allow(clippy::too_many_arguments)]
fn rules_table(
    ui: &mut Ui,
    p: &Palette,
    rules: &[Rule],
    info_rules: &[Rule],
    needle: &str,
    server: Option<(ServerId, bool)>,
    sel: &mut Selection,
    sort: &mut (usize, bool),
    actions: &mut Vec<Action>,
) {
    let all: Vec<&Rule> = rules.iter().chain(info_rules).collect();
    // (rule, selection key, server info row, number); the number stays with its
    // rule when the list is sorted or filtered.
    let rows: Vec<(&Rule, String, bool, usize)> = rules
        .iter()
        .map(|r| (r, r.key.clone(), false))
        .chain(info_rules.iter().map(|r| (r, info_rule_id(&r.key), true)))
        .enumerate()
        .map(|(n, (r, id, info))| (r, id, info, n + 1))
        .filter(|(r, ..)| {
            needle.is_empty()
                || r.key.to_lowercase().contains(needle)
                || r.value.to_lowercase().contains(needle)
        })
        .collect();
    let mut rows = rows;
    match *sort {
        (0, true) => {}
        (0, false) => rows.reverse(),
        _ => rows.sort_by(|(a, ..), (b, ..)| rule_cmp(a, b, *sort)),
    }
    let autosize = take_autosize(ui, "rules");
    let mut autosize_request = None;
    let fit_all = fit_all_pending(ui, "rules");
    // Double click on a header / separator: fit the column to all (filtered) rules;
    // "Fit all columns": every column.
    let fit_width = |col: usize| {
        (fit_all || autosize == Some(col)).then(|| {
            let header = ["#", tr!("Key"), tr!("Value")][col];
            fit_column(
                ui,
                header,
                rows.iter().map(|&(r, _, _, n)| match col {
                    0 => (format!("{n:02}"), 0.0),
                    1 => (r.key.clone(), 0.0),
                    _ => (r.value.clone(), 0.0),
                }),
            )
        })
    };
    let (fit0, fit1, fit2) = (fit_width(0), fit_width(1), fit_width(2));
    let order: Vec<&str> = rows.iter().map(|(_, id, ..)| id.as_str()).collect();
    sel.retain(&order);
    let marked: Vec<&Rule> = rows
        .iter()
        .filter(|(_, id, ..)| sel.contains(id))
        .map(|(r, ..)| *r)
        .collect();
    let marked_info = rows
        .iter()
        .any(|(_, id, info, _)| *info && sel.contains(id));
    // Like HLSW only one rule is marked at a time (no Ctrl / Shift / Ctrl+A).
    // Ctrl+C while the mouse is over the list copies it.
    if ui.rect_contains_pointer(ui.max_rect()) && !ui.ctx().text_edit_focused() {
        let copy = ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::C));
        if copy && !marked.is_empty() {
            actions.push(Action::CopyText(rules_as_text(&marked)));
        }
    }
    let scroll_to =
        arrow_keys(ui.ctx(), "rules").and_then(|(down, _)| sel.step(&order, down, false));
    let mut clicked: Option<(String, egui::Modifiers)> = None;
    let mut table = styled_table(ui, "rules");
    if let Some(i) = scroll_to {
        table = table.scroll_to_row(i, None);
    }
    table
        .sense(Sense::click())
        // Own key: widths saved for the old 20 px column without "#" would cut the header.
        .keyed_column("#", sized(Column::initial(32.0).at_least(26.0), fit0))
        .column(sized(
            Column::initial(122.0).at_least(60.0).clip(true),
            fit1,
        ))
        .column(sized(
            Column::initial(240.0).at_least(60.0).clip(true),
            fit2,
        ))
        .column(Column::remainder())
        .header(HEADER_HEIGHT, |mut h| {
            for (i, title) in ["#", "Key", "Value"].into_iter().enumerate() {
                h.col(|ui| {
                    if sort_header(ui, p, title, i, sort).0 {
                        autosize_request = Some(i);
                    }
                });
            }
            h.col(|ui| {
                header_cell(ui, p, |_| {}).rows_context_menu(reset_columns_menu);
            });
        })
        .body(|body| {
            body.rows(ROW_HEIGHT, rows.len(), |mut row| {
                let (r, id, info, n) = &rows[row.index()];
                let (r, info, n) = (*r, *info, *n);
                let selected = sel.contains(id);
                row.set_selected(selected);
                let bg = (info && !selected).then_some(p.info_bg);
                let shade = |ui: &mut Ui| {
                    if let Some(bg) = bg {
                        // Also under the gaps between the cells: a clipped cell would cut
                        // the band off at its own edge.
                        let wide = |r: egui::Rect| r.expand2(egui::vec2(3.0, 0.0));
                        let mut painter = ui.painter().clone();
                        painter.set_clip_rect(wide(ui.clip_rect()));
                        painter.rect_filled(wide(ui.max_rect()), 0.0, bg);
                    }
                };
                row.col(|ui| {
                    shade(ui);
                    // One pixel away from the list frame.
                    ui.add_space(1.0);
                    ui.label(format!("{n:02}"));
                });
                row.col(|ui| {
                    shade(ui);
                    ui.add(Label::new(&r.key).wrap_mode(fit(ui)).selectable(false));
                });
                row.col(|ui| {
                    shade(ui);
                    ui.add(Label::new(&r.value).wrap_mode(fit(ui)).selectable(false));
                });
                row.col(shade);
                let resp = row.response();
                if resp.clicked() {
                    clicked = Some((id.clone(), egui::Modifiers::NONE));
                }
                if resp.secondary_clicked() {
                    sel.right_click(id);
                    set_active_list(&resp.ctx, "rules");
                }
                let (targets, cvars): (Vec<&Rule>, bool) = if selected && marked.len() > 1 {
                    (marked.clone(), !marked_info)
                } else {
                    (vec![r], !info)
                };
                resp.rows_context_menu(|ui| {
                    rule_context_menu(ui, &targets, cvars, &all, server, actions)
                });
            });
        });
    if let Some((key, mods)) = clicked {
        sel.click(&key, &order, mods);
        set_active_list(ui.ctx(), "rules");
    }
    if let Some(i) = autosize_request {
        request_autosize(ui, "rules", i);
    }
}

/// Right-click menu of the server rules (cvars), laid out like HLSW's.
/// `cvars`: no server info row among the targets (only cvars can be changed).
fn rule_context_menu(
    ui: &mut Ui,
    targets: &[&Rule],
    cvars: bool,
    all: &[&Rule],
    server: Option<(ServerId, bool)>,
    actions: &mut Vec<Action>,
) {
    let Some(&r) = targets.first() else { return };
    let join =
        |f: &dyn Fn(&Rule) -> String| targets.iter().map(|r| f(r)).collect::<Vec<_>>().join("\n");
    ui.menu_button(tr!("Copy"), |ui| {
        let items = [
            (tr!("Key"), join(&|r| r.key.clone())),
            (tr!("Value"), join(&|r| r.value.clone())),
            (tr!("Both"), join(&|r| format!("{} \"{}\"", r.key, r.value))),
        ];
        for (label, text) in items {
            if ui.button(label).clicked() {
                actions.push(Action::CopyText(text));
                ui.close();
            }
        }
        ui.separator();
        if ui.button(tr!("All Rules")).clicked() {
            let text: String = all
                .iter()
                .map(|r| format!("{} \"{}\"\n", r.key, r.value))
                .collect();
            actions.push(Action::CopyText(text));
            ui.close();
        }
        if ui.button(tr!("All Keys")).clicked() {
            let text: String = all.iter().map(|r| format!("{}\n", r.key)).collect();
            actions.push(Action::CopyText(text));
            ui.close();
        }
    });
    let rcon = server.filter(|(_, ok)| *ok);
    let mut r_btn = ui.add_enabled(
        rcon.is_some() && cvars && targets.len() == 1,
        Button::new(tr!("Change Value...")),
    );
    // Server info rows are no cvars: nothing to change there, RCON or not.
    if cvars {
        r_btn = r_btn.on_disabled_hover_text(tr!("Needs RCON (Rcon Config → Test)"));
    }
    if r_btn.clicked()
        && let Some((id, _)) = rcon
    {
        actions.push(Action::OpenDialog(Dialog::ChangeRule(
            id,
            r.key.clone(),
            r.value.clone(),
        )));
        ui.close();
    }
}

/// `key "value"` per line, like HLSW's copy of rules.
/// Rules list order by `col` 1 = key or 2 = value (numerically when both are numbers).
fn rule_cmp(a: &Rule, b: &Rule, (col, ascending): (usize, bool)) -> Ordering {
    let ord = if col == 1 {
        natural_cmp(&a.key, &b.key)
    } else {
        match (a.value.trim().parse::<f64>(), b.value.trim().parse::<f64>()) {
            (Ok(x), Ok(y)) => x.total_cmp(&y),
            _ => natural_cmp(&a.value, &b.value),
        }
    };
    let ord = if ascending { ord } else { ord.reverse() };
    ord.then_with(|| natural_cmp(&a.key, &b.key))
}

fn rules_as_text(rules: &[&Rule]) -> String {
    rules
        .iter()
        .map(|r| format!("{} \"{}\"\n", r.key, r.value))
        .collect()
}

/// The "Rcon Password" group: in Rcon Config and, while not connected, in the console window.
fn rcon_password_grid(ui: &mut Ui, p: &Palette, s: &mut Server, actions: &mut Vec<Action>) {
    let id = s.id;
    egui::Grid::new("rcon_pw_grid")
        .num_columns(2)
        .spacing([8.0, 5.0])
        .show(ui, |ui| {
            let pw =
                password_field(ui, &mut s.rcon_password, s.hide_password, 105.0).with_edit_menu();
            // Typing only edits the password: the server is asked with it when
            // Test (or Enter) is pressed, not on every key (failed RCON logins get
            // the address banned).
            if pw.changed() && s.save_password {
                actions.push(Action::SaveConfig);
            }
            if pw.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                actions.push(Action::RconTest(id));
            }
            if ui
                .add(Button::new(tr!("Test")).min_size(egui::vec2(75.0, 18.0)))
                .clicked()
            {
                actions.push(Action::RconTest(id));
            }
            ui.end_row();

            ui.horizontal(|ui| {
                ui.label(tr!("Status:"));
                ui.label(rcon_status_text(&s.rcon_status, p));
            });
            if ui
                .add(Button::new(tr!("Disconnect")).min_size(egui::vec2(75.0, 18.0)))
                .clicked()
            {
                actions.push(Action::RconDisconnect(id));
            }
            ui.end_row();

            ui.horizontal(|ui| {
                if ui.checkbox(&mut s.hide_password, tr!("Hide")).changed() {
                    actions.push(Action::SaveConfig);
                }
                ui.add_space(14.0);
                if ui
                    .checkbox(&mut s.save_password, tr!("Save"))
                    .on_hover_text(tr!(
                        "Stores the password in plain text in the settings file"
                    ))
                    .changed()
                {
                    actions.push(Action::SaveConfig);
                }
            });
            if ui
                .add(Button::new(tr!("Properties...")).min_size(egui::vec2(75.0, 18.0)))
                .clicked()
            {
                actions.push(Action::OpenDialog(props_dialog(s)));
            }
            ui.end_row();
        });
}

/// RCON login of an area of the console window, centred in what is left of it.
fn rcon_login_card(ui: &mut Ui, p: &Palette, s: &mut Server, actions: &mut Vec<Action>) {
    let avail = ui.available_rect_before_wrap();
    let width = avail.width().min(380.0);
    let top = (avail.center().y - 90.0).max(avail.top());
    let rect = egui::Rect::from_min_size(
        egui::pos2(avail.center().x - width / 2.0, top),
        egui::vec2(width, avail.bottom() - top),
    );
    let id = s.id;
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
        Frame::new()
            .fill(p.list_bg)
            .stroke(Stroke::new(1.0, p.list_border))
            .corner_radius(4.0)
            .inner_margin(Margin::same(14))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(RichText::new(tr!("Rcon Password")).strong().size(15.0));
                ui.add(
                    Label::new(
                        RichText::new(tr!(
                            "Enter the RCON password and press Test to use console and chat."
                        ))
                        .color(p.weak_text),
                    )
                    .wrap(),
                );
                ui.horizontal(|ui| {
                    let button = 75.0;
                    let field = (ui.available_width() - button - 8.0).max(80.0);
                    let pw = password_field(ui, &mut s.rcon_password, s.hide_password, field)
                        .with_edit_menu();
                    // Like Rcon Config: the server is only asked on Test or Enter.
                    if pw.changed() && s.save_password {
                        actions.push(Action::SaveConfig);
                    }
                    if pw.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        actions.push(Action::RconTest(id));
                    }
                    if ui
                        .add(Button::new(tr!("Test")).min_size(egui::vec2(button, 20.0)))
                        .clicked()
                    {
                        actions.push(Action::RconTest(id));
                    }
                });
                let status = match &s.rcon_status {
                    RconStatus::Connecting => RichText::new(tr!("Connecting…")).color(p.weak_text),
                    RconStatus::Error(e) => RichText::new(e.as_str()).color(p.red),
                    other => rcon_status_text(other, p),
                };
                if !status.is_empty() {
                    ui.label(status);
                }
                ui.horizontal(|ui| {
                    if ui.checkbox(&mut s.hide_password, tr!("Hide")).changed() {
                        actions.push(Action::SaveConfig);
                    }
                    ui.add_space(10.0);
                    if ui
                        .checkbox(&mut s.save_password, tr!("Save"))
                        .on_hover_text(tr!(
                            "Stores the password in plain text in the settings file"
                        ))
                        .changed()
                    {
                        actions.push(Action::SaveConfig);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(Button::new(tr!("Properties...")).min_size(egui::vec2(75.0, 18.0)))
                            .clicked()
                        {
                            actions.push(Action::OpenDialog(props_dialog(s)));
                        }
                    });
                });
            });
    });
}

/// Only the password verdict; connection errors stay out of the status (the console shows them).
fn rcon_status_text(status: &RconStatus, p: &Palette) -> RichText {
    match status {
        RconStatus::Ok => RichText::new(tr!("OK")).color(p.green),
        RconStatus::NoPassword => RichText::new(tr!("No password")).color(p.red),
        RconStatus::BadPassword => RichText::new(tr!("Bad password")).color(p.red),
        RconStatus::Unknown | RconStatus::Connecting | RconStatus::Error(_) => RichText::new(""),
    }
}

/// Voice servers: the channels as a tree with their users (in place of the player list),
/// one sortable column per detail the server sends.
fn channel_tree_view(
    ui: &mut Ui,
    p: &Palette,
    s: &Server,
    flags: Option<&Flags>,
    needle: &str,
    sort: &mut (PlayerCol, bool),
) {
    use openhlsw::query::{TreeRow, channel_tree};
    let columns = voice_columns(&s.players);
    let tree = voice_rows(channel_tree(&s.channels, &s.players), &s.players, *sort);
    let autosize = take_autosize(ui, "voice");
    let mut autosize_request = None;
    let fit_widths: Vec<Option<f32>> = (0..columns.len())
        .map(|i| {
            (autosize == Some(i)).then(|| {
                let title = columns[i];
                fit_column(
                    ui,
                    crate::i18n::t(title),
                    tree.iter().filter_map(|&(depth, row)| {
                        let indent = 4.0 + depth as f32 * 16.0;
                        match row {
                            TreeRow::Channel(c) if i == 0 => {
                                Some((s.channels[c].name.clone(), indent))
                            }
                            TreeRow::Channel(_) => None,
                            TreeRow::Player(u) if i == 0 => {
                                Some((s.players[u].name.clone(), indent + FLAG_WIDTH + 6.0))
                            }
                            TreeRow::Player(u) => Some((voice_cell(&s.players[u], title), 0.0)),
                        }
                    }),
                )
            })
        })
        .collect();
    let mut table = styled_table(ui, "voice");
    for (i, &title) in columns.iter().enumerate() {
        let (w, min) = if i == 0 { (220.0, 80.0) } else { (80.0, 30.0) };
        table = table.keyed_column(
            title,
            sized(Column::initial(w).at_least(min).clip(true), fit_widths[i]),
        );
    }
    table
        .column(Column::remainder())
        .header(HEADER_HEIGHT, |mut h| {
            for (i, &title) in columns.iter().enumerate() {
                h.col(|ui| {
                    if sort_header(ui, p, title, title, sort).0 {
                        autosize_request = Some(i);
                    }
                });
            }
            h.col(|ui| {
                header_cell(ui, p, |_| {});
            });
        })
        .body(|body| {
            body.rows(ROW_HEIGHT, tree.len(), |mut row| {
                let (depth, item) = tree[row.index()];
                let indent = 4.0 + depth as f32 * 16.0;
                match item {
                    TreeRow::Channel(c) => {
                        let name = &s.channels[c].name;
                        row.col(|ui| {
                            ui.add_space(indent);
                            ui.add(
                                Label::new(RichText::new(name).strong().color(p.text))
                                    .wrap_mode(fit(ui)),
                            )
                            .on_hover_text(name);
                        });
                        for _ in &columns[1..] {
                            row.col(|_| {});
                        }
                    }
                    TreeRow::Player(u) => {
                        let pl = &s.players[u];
                        let hit = needle.is_empty() || pl.name.to_lowercase().contains(needle);
                        let color = if hit { p.text } else { p.disabled_text };
                        row.col(|ui| {
                            ui.add_space(indent);
                            // Flag of the user's country (TeamSpeak 3), a gap of its size else.
                            match flags.filter(|f| f.has(&pl.country)) {
                                Some(f) => {
                                    f.show(ui, &pl.country, FLAG_HEIGHT)
                                        .on_hover_text(pl.country.to_uppercase());
                                }
                                None => ui.add_space(FLAG_WIDTH),
                            }
                            ui.add(
                                Label::new(RichText::new(&pl.name).color(color)).wrap_mode(fit(ui)),
                            );
                        });
                        for &title in &columns[1..] {
                            row.col(|ui| {
                                let text = voice_cell(pl, title);
                                ui.add(
                                    Label::new(RichText::new(&text).color(color))
                                        .wrap_mode(fit(ui)),
                                )
                                .on_hover_text(text);
                            });
                        }
                    }
                }
                row.col(|_| {});
            });
        });
    if let Some(i) = autosize_request {
        request_autosize(ui, "voice", i);
    }
}

/// Details of voice server users that can get a column, in this order (the labels the
/// queries give, see [`openhlsw::a2s::Player::details`]).
const VOICE_DETAILS: [&str; 14] = [
    "Away",
    "Idle",
    "Talking",
    "Microphone muted",
    "Sound muted",
    "No microphone",
    "No sound device",
    "Recording",
    "Channel commander",
    "Priority speaker",
    "Admin",
    "Comment",
    "Platform",
    "Version",
];

/// Columns of the channel tree: the name, then only what the server sends for any user.
fn voice_columns(players: &[Player]) -> Vec<PlayerCol> {
    let mut cols = vec!["Name"];
    if players.iter().any(|p| p.duration > 0.0) {
        cols.push("Time");
    }
    if players.iter().any(|p| p.ping.is_some()) {
        cols.push("Ping");
    }
    cols.extend(VOICE_DETAILS.iter().filter(|&&d| {
        players
            .iter()
            .any(|p| p.details.iter().any(|(l, _)| l == d))
    }));
    cols
}

/// Text of a channel tree cell; a detail without value ("Recording") shows "Yes".
fn voice_cell(pl: &Player, col: &str) -> String {
    match col {
        "Name" => pl.name.clone(),
        "Time" if pl.duration > 0.0 => format_duration(pl.duration),
        "Ping" => pl.ping.map(|ms| ms.to_string()).unwrap_or_default(),
        _ => match pl.details.iter().find(|(l, _)| l == col) {
            Some((_, v)) if v.is_empty() => tr!("Yes").to_string(),
            Some((_, v)) => v.clone(),
            None => String::new(),
        },
    }
}

/// Order of two users of one channel: by time (duration), ping (number), the rest by text
/// with numbers compared as numbers (versions, idle times); users without a value last.
fn voice_order(a: &Player, b: &Player, sort: (PlayerCol, bool)) -> Ordering {
    let ord = match sort.0 {
        "Time" => a.duration.total_cmp(&b.duration),
        "Ping" => a.ping.cmp(&b.ping),
        col => {
            let (x, y) = (voice_cell(a, col), voice_cell(b, col));
            // Empty last in both directions: they hold no information to sort by.
            match (x.is_empty(), y.is_empty()) {
                (true, false) => return Ordering::Greater,
                (false, true) => return Ordering::Less,
                _ => natural_cmp(&x.to_lowercase(), &y.to_lowercase()),
            }
        }
    };
    let ord = if sort.1 { ord } else { ord.reverse() };
    ord.then_with(|| natural_cmp(&a.name, &b.name))
}

/// The tree with the users of each channel sorted by `sort` ("" keeps the server's order);
/// the channels keep the server's order.
fn voice_rows(
    mut tree: Vec<(usize, openhlsw::query::TreeRow)>,
    players: &[Player],
    sort: (PlayerCol, bool),
) -> Vec<(usize, openhlsw::query::TreeRow)> {
    use openhlsw::query::TreeRow;
    if sort.0.is_empty() {
        return tree;
    }
    // The users of one channel follow its row without a gap.
    for run in tree.chunk_by_mut(|a, b| {
        matches!((a.1, b.1), (TreeRow::Player(_), TreeRow::Player(_))) && a.0 == b.0
    }) {
        run.sort_by(|a, b| match (a.1, b.1) {
            (TreeRow::Player(x), TreeRow::Player(y)) => voice_order(&players[x], &players[y], sort),
            _ => Ordering::Equal,
        });
    }
    tree
}

fn format_duration(seconds: f32) -> String {
    let s = seconds.max(0.0) as u64;
    format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

fn format_rate(bytes_per_sec: u64) -> String {
    if bytes_per_sec < 1024 {
        format!("{bytes_per_sec} Bytes/s")
    } else {
        format!("{:.2} KiB/s", bytes_per_sec as f64 / 1024.0)
    }
}

/// Command line that makes a game of the list join `addr` directly (empty: the game has
/// no such option, the player joins from the game's server browser).
fn connect_args(game: &games::Game, addr: &str, password: &str, nick: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |a: &str| out.push(a.to_string());
    match game.key {
        // Unreal engine: the address is the map URL, options follow with '?'.
        "UT" | "UT2003" | "UT2004" | "UT3" | "KF" | "DVS" | "Pariah" | "LOTD" | "ROO"
        | "Postal2" | "Rune" | "SWAT4" | "SWAT4X" | "TribesV" | "AAO" => {
            let mut url = addr.to_string();
            if !nick.is_empty() {
                url += &format!("?Name={nick}");
            }
            if !password.is_empty() {
                url += &format!("?Password={password}");
            }
            push(&url);
        }
        "BF1942" | "BFV" => {
            push("+restart");
            push("1");
            push("+joinServer");
            push(addr);
            if !password.is_empty() {
                push("+password");
                push(password);
            }
        }
        "Tribes2" => {
            push("-online");
            push("-connect");
            push(addr);
        }
        "OpenTTD" => {
            push("-n");
            push(addr);
        }
        "Teeworlds" => push(&format!("connect {addr}")),
        _ => match game.protocol {
            Protocol::Quake3 | Protocol::Quake | Protocol::Doom3 | Protocol::MoHAA => {
                if !nick.is_empty() {
                    push("+name");
                    push(nick);
                }
                if !password.is_empty() {
                    push("+password");
                    push(password);
                }
                push("+connect");
                push(addr);
            }
            _ => {}
        },
    }
    out
}

/// Percent-encoding for URL query values.
fn url_encode(v: &str) -> String {
    v.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn open_url(url: &str) -> std::io::Result<()> {
    use std::process::Command;
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // Not through cmd: '&' in URLs (ts3server://…&nickname=…) would split the command.
        Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg(url).spawn()?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("xdg-open").arg(url).spawn()?;
    }
    Ok(())
}

/// Shortest useful refresh interval: one query per tick must fit into the per-server
/// query budget (srcds `sv_max_queries_sec`), otherwise the extra ticks are just skipped.
fn min_interval(max_queries_per_sec: f32) -> f32 {
    (1.0 / max_queries_per_sec.max(0.1)).clamp(0.1, 10.0)
}

/// Migrates settings saved with older defaults once (see `Settings::defaults_revision`).
fn migrate_defaults(st: &mut Settings) {
    // Older configs stored the old defaults 0.2 / 0.4 s; the default is now 1 s.
    if st.defaults_revision < 1 {
        if [0.2, 0.4]
            .iter()
            .any(|d| (st.refresh_interval - d).abs() < 1e-4)
        {
            st.refresh_interval = 1.0;
        }
        st.defaults_revision = 1;
    }
    // Older configs stored the old default "A" on, which hid the automatic `status` and its
    // output, so the console looked dead.
    if st.defaults_revision < 2 {
        st.console.hide_automatic = false;
        st.defaults_revision = 2;
    }
}

/// Hide, Auto Update Status and the status interval of a saved server; values it does not
/// have (configs from before they were kept per server) come from the old global settings.
fn rcon_options(saved: &SavedServer, hide_default: bool, auto_default: bool) -> (bool, bool, u32) {
    (
        saved.hide_rcon_password.unwrap_or(hide_default),
        saved.auto_update_status.unwrap_or(auto_default),
        saved
            .status_interval
            .unwrap_or(STATUS_INTERVAL_DEFAULT)
            .clamp(*STATUS_INTERVAL_RANGE.start(), *STATUS_INTERVAL_RANGE.end()),
    )
}

/// Hide and Auto Update Status for saved entries without their own values: the old global
/// settings for entries of an old config, on for new servers (imports, LAN search …).
fn rcon_fallback(from_config: bool, legacy_hide: bool, legacy_auto: bool) -> (bool, bool) {
    if from_config {
        (legacy_hide, legacy_auto)
    } else {
        (true, true)
    }
}

/// Seconds until the next automatic `status`: the server's interval, after an error at least
/// [`STATUS_RETRY_AFTER_ERROR`].
fn status_wait(interval: u32, error: bool) -> u32 {
    if error {
        interval.max(STATUS_RETRY_AFTER_ERROR)
    } else {
        interval
    }
}

/// ip-api.com allows 15 batch requests per minute. They go out at most one per second
/// (servers answering a moment later share a batch), 14 per minute, so the flags of a
/// new list arrive within seconds instead of one batch every 5 s.
fn geo_request_allowed(sent: &mut VecDeque<Instant>, now: Instant) -> bool {
    while sent
        .front()
        .is_some_and(|&t| now.duration_since(t) >= Duration::from_secs(60))
    {
        sent.pop_front();
    }
    sent.len() < 14
        && sent
            .back()
            .is_none_or(|&t| now.duration_since(t) >= Duration::from_secs(1))
}

fn sanitize_interval(secs: f32, max_queries_per_sec: f32) -> f32 {
    let min = min_interval(max_queries_per_sec);
    if secs.is_finite() {
        secs.clamp(min, 3600.0)
    } else {
        min
    }
}

/// Refresh interval editor (seconds, min_interval … 3600). Returns true when it should be saved.
fn interval_edit(ui: &mut Ui, value: &mut f32, max_queries_per_sec: f32) -> bool {
    let min = min_interval(max_queries_per_sec);
    let r = ui
        .add(DragValue::new(value).range(min..=3600.0).speed(0.05).max_decimals(2).suffix(" s"))
        .on_hover_text(tr!("Refresh interval. srcds answers only sv_max_queries_sec queries per second per IP; \
             with the query limit of {max_queries_per_sec}/s (Settings → Misc) the minimum is {min} s.", max_queries_per_sec = format!("{:.1}", max_queries_per_sec), min = format!("{:.2}", min)));
    *value = sanitize_interval(*value, max_queries_per_sec);
    r.drag_stopped() || r.lost_focus()
}

/// The little yellow star HLSW shows for servers with an RCON password.
fn star(ui: &mut Ui, size: f32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), Sense::hover());
    let c = rect.center();
    let (outer, inner) = (size * 0.5, size * 0.21);
    let point = |i: usize, r: f32| {
        let a = -std::f32::consts::FRAC_PI_2 + (i % 10) as f32 * std::f32::consts::PI / 5.0;
        egui::pos2(c.x + r * a.cos(), c.y + r * a.sin())
    };
    let fill = Color32::from_rgb(255, 204, 0);
    let stroke = Stroke::new(1.0, Color32::from_rgb(196, 140, 0));
    // A star is not convex: draw the inner pentagon plus five tips.
    let pentagon: Vec<egui::Pos2> = (0..5).map(|k| point(2 * k + 1, inner)).collect();
    ui.painter()
        .add(egui::Shape::convex_polygon(pentagon, fill, Stroke::NONE));
    for k in 0..5 {
        let tip = vec![
            point(2 * k + 9, inner),
            point(2 * k, outer),
            point(2 * k + 1, inner),
        ];
        ui.painter()
            .add(egui::Shape::convex_polygon(tip, fill, Stroke::NONE));
    }
    let outline: Vec<egui::Pos2> = (0..10)
        .map(|i| point(i, if i % 2 == 0 { outer } else { inner }))
        .collect();
    ui.painter().add(egui::Shape::closed_line(outline, stroke));
    response
}

/// Width of the labels and fields in the "New server" wizard.
const FORM_LABEL: f32 = 150.0;
const FORM_FIELD: f32 = 330.0;
/// Size of the "New server" window, the same for every game (inner size, in points).
const NEW_SERVER_SIZE: [f32; 2] = [600.0, 780.0];

/// The "New server" wizard: the game with what it needs, then every setting of the server.
fn new_server_form(ui: &mut Ui, d: &mut NewServerDraft, icons: Option<&GameIcons>) {
    let p = if ui.visuals().dark_mode {
        Theme::Dark
    } else {
        Theme::Light
    }
    .palette();
    let weak = ui.visuals().weak_text_color();
    // Inner width of the group boxes: label, field and the "required" mark.
    let width = FORM_LABEL + FORM_FIELD + 60.0;
    // Explanation under a field, lined up with the fields.
    let note = |ui: &mut Ui, text: &str| {
        ui.horizontal_top(|ui| {
            ui.allocate_exact_size(egui::vec2(FORM_LABEL - 2.0, 1.0), Sense::hover());
            ui.vertical(|ui| {
                ui.set_max_width(FORM_FIELD + 50.0);
                ui.add(Label::new(RichText::new(text).color(weak).small()).wrap());
            });
        });
    };
    // Label, the field (`add`), and whether it must be filled in.
    let row = |ui: &mut Ui, label: &str, required: Option<bool>, add: &mut dyn FnMut(&mut Ui)| {
        ui.horizontal(|ui| {
            ui.set_min_height(22.0);
            let width = ui.label(label).rect.width() + ui.spacing().item_spacing.x;
            ui.add_space((FORM_LABEL - width).max(0.0));
            add(ui);
            if let Some(required) = required {
                let text = if required {
                    tr!("required")
                } else {
                    tr!("optional")
                };
                let color = if required {
                    ui.visuals().text_color()
                } else {
                    weak
                };
                ui.label(RichText::new(text).color(color).small());
            }
        });
    };
    let field = |ui: &mut Ui, text: &mut String, hint: &str| {
        ui.add(
            TextEdit::singleline(text)
                .align(egui::Align2::LEFT_CENTER)
                .hint_text(hint)
                .desired_width(FORM_FIELD),
        )
        .with_edit_menu()
    };

    group_box(ui, &p, tr!("1. Game"), width, |ui| {
        row(ui, tr!("Game:"), Some(true), &mut |ui| {
            game_picker(
                ui,
                &mut d.game,
                &mut d.search,
                &mut d.list_open,
                FORM_FIELD,
                false,
                icons,
            )
        });
        note(
            ui,
            tr!(
                "The game decides how openHLSW asks the server and which fields below you need. Type to search, the arrow keys switch the game."
            ),
        );
        ui.add_space(4.0);
        game_facts(ui, d.game);
    });
    group_box(ui, &p, tr!("2. Address"), width, |ui| {
        let before = d.host.chars().count();
        let mut focused = false;
        row(ui, tr!("Host or IP:"), Some(true), &mut |ui| {
            focused = field(ui, &mut d.host, "203.0.113.10").has_focus();
        });
        let typing = focused && d.host.chars().count() <= before + 1;
        note(
            ui,
            tr!("Host name or IP address of the server, e.g. 203.0.113.10 or play.example.org."),
        );
        let default_port = d
            .game
            .map(|g| g.default_port)
            .filter(|&p| p > 0)
            .unwrap_or(openhlsw::address::DEFAULT_PORT);
        row(ui, tr!("Game port:"), Some(false), &mut |ui| {
            field(ui, &mut d.port, &default_port.to_string());
        });
        note(
            ui,
            &tr!(
                "The port players connect to. Empty = {port}, the game's usual port.",
                port = default_port
            ),
        );
        let port = d.port.trim().parse().unwrap_or(default_port);
        let query = d.game.and_then(|g| g.query_port(port));
        // Only games that may answer on a port of their own.
        if d.game.is_none() || query.is_some() || d.needs_query_port() {
            let required = d.needs_query_port();
            let hint = query.map_or(String::new(), |p| p.to_string());
            row(ui, tr!("Query port:"), Some(required), &mut |ui| {
                field(ui, &mut d.query_port, &hint);
            });
            let text = match (d.game, query) {
                (None, _) => tr!("Only for servers that answer on a port of their own (GameSpy 2/3, e.g. Battlefield 2). Such servers have no RCON in openHLSW.").to_string(),
                (Some(_), Some(p)) => tr!("The port the server answers queries on. Empty = {port}, the game's usual query port.", port = p),
                (Some(_), None) => tr!("This game has no usual query port: enter the one from the server's configuration.").to_string(),
            };
            note(ui, &text);
        }
        d.tidy(typing);
    });
    group_box(ui, &p, tr!("3. RCON (remote console)"), width, |ui| {
        if d.rcon() {
            let quake = rcon_support(d.game) == RconSupport::Quake;
            let hide = d.hide_password;
            row(ui, tr!("Rcon password:"), Some(false), &mut |ui| {
                password_field(ui, &mut d.rcon_password, hide, FORM_FIELD).with_edit_menu();
            });
            note(
                ui,
                if quake {
                    tr!(
                        "The rconpassword from the server's configuration (server.cfg: set rconpassword \"…\"; Call of Duty, Quake 2 and QuakeWorld: rcon_password). With it you send commands in the Console and Chat tabs. openHLSW only logs in when you click Test in Rcon Config."
                    )
                } else {
                    tr!(
                        "The rcon_password from the server's configuration (server.cfg). With it you send commands, kick and ban players and see the server log. openHLSW only logs in when you click Test in Rcon Config: servers ban addresses after a few failed logins."
                    )
                },
            );
            if rcon_support(d.game) == RconSupport::Maybe {
                note(
                    ui,
                    tr!(
                        "This game answers like a Source server: openHLSW tries Source RCON on the game port. Whether that works depends on the game's server."
                    ),
                );
            }
            ui.horizontal(|ui| {
                ui.add_space(FORM_LABEL + ui.spacing().item_spacing.x);
                ui.vertical(|ui| {
                    ui.checkbox(&mut d.save_password, tr!("Save Rcon password"))
                        .on_hover_text(tr!("Stored in plain text in openHLSW's config file"));
                    ui.checkbox(&mut d.hide_password, tr!("Hide"));
                    ui.checkbox(&mut d.auto_update_status, tr!("Auto Update Status"))
                        .on_hover_text(tr!("Regularly sends `status` (Steam IDs, IPs, ping) and sets up the server log (logaddress_add) for the Console and Chat tabs"));
                    ui.horizontal(|ui| {
                        ui.add_space(22.0);
                        ui.label(tr!("Interval:"));
                        ui.add_enabled(
                            d.auto_update_status,
                            DragValue::new(&mut d.status_interval)
                                .range(STATUS_INTERVAL_RANGE)
                                .suffix(" s"),
                        );
                    });
                });
            });
            let log = if quake {
                tr!(
                    "This game writes its server log only to a file on the server (g_log), so Get Log, Ban List and Change Level are not available; the Console and Chat tabs are."
                )
            } else if d.game.is_some_and(|g| g.key == "CS2") {
                tr!(
                    "Server log (Console and Chat tabs): Counter-Strike 2 sends it over HTTP to openHLSW. Set a fixed port under Settings → Connections and allow it for UDP and TCP in your firewall."
                )
            } else {
                tr!(
                    "Server log (Console and Chat tabs): the server sends it over UDP to openHLSW. Set a fixed port under Settings → Connections and allow it in your firewall."
                )
            };
            note(ui, log);
        } else {
            let text = if rcon_support(d.game) == RconSupport::OwnQueryPort
                || !d.query_port.trim().is_empty()
            {
                tr!("Servers with a query port of their own have no RCON in openHLSW.")
            } else {
                tr!("RCON is not supported for this game")
            };
            note(ui, text);
        }
    });
    group_box(ui, &p, tr!("4. More"), width, |ui| {
        row(ui, tr!("Comment:"), Some(false), &mut |ui| {
            field(ui, &mut d.comment, "");
        });
        note(ui, tr!("Your own note for this server."));
        row(ui, tr!("Additional parameters:"), Some(false), &mut |ui| {
            field(ui, &mut d.params, tr!("start parameters of the game"));
        });
        note(
            ui,
            tr!("Extra start parameters of the game when you connect from openHLSW."),
        );
    });
}

/// The games that match the search text (name, any part), "Auto detect" first.
fn game_matches(search: &str) -> Vec<AddGame> {
    let search = search.trim().to_lowercase();
    let hit = |name: &str| search.is_empty() || name.to_lowercase().contains(&search);
    let auto = hit(tr!("Auto detect")).then_some(None);
    auto.into_iter()
        .chain(games::GAMES.iter().filter(|g| hit(g.name)).map(Some))
        .collect()
}

/// Both the same entry of the game list (or both "Auto detect").
fn same_game(a: AddGame, b: AddGame) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => std::ptr::eq(a, b),
        (a, b) => a.is_none() && b.is_none(),
    }
}

/// The entry `step` rows away from `game` in `list` (the first one when it is not there).
fn step_game(list: &[AddGame], game: AddGame, step: isize) -> AddGame {
    let Some(pos) = list.iter().position(|e| same_game(*e, game)) else {
        return list.first().copied().unwrap_or(game);
    };
    let next = (pos as isize + step).clamp(0, list.len() as isize - 1);
    list[next as usize]
}

/// Dropdown of the games with a search field on top. The arrow keys change the game right
/// away (also with the list closed), so the fields below follow.
fn game_picker(
    ui: &mut Ui,
    game: &mut AddGame,
    search_text: &mut String,
    list_open: &mut bool,
    width: f32,
    hlsw_sections: bool,
    icons: Option<&GameIcons>,
) {
    let name = game.map_or(tr!("Auto detect"), |g| g.name);
    let icon = egui::IdSalt::new("picker_icon");
    let mut atoms = egui::Atoms::new((
        name,
        egui::Atom::grow(),
        egui::Atom::custom(egui::IdSalt::new("picker_arrow"), egui::vec2(10.0, 10.0)),
    ));
    // The icon slot only with an icon to show: "Auto detect" starts at the left edge.
    if icons.is_some() && game.is_some() {
        atoms.push_left(egui::Atom::custom(icon, GameIcons::slot(ui)));
    }
    let button = Button::new(atoms)
        .min_size(egui::vec2(width, 22.0))
        .atom_ui(ui);
    // The down arrow of a dropdown (the system fonts may lack the glyph).
    if let Some(r) = button.rect(egui::IdSalt::new("picker_arrow")) {
        let c = r.center();
        ui.painter().add(egui::Shape::convex_polygon(
            vec![
                c + egui::vec2(-4.0, -2.0),
                c + egui::vec2(4.0, -2.0),
                c + egui::vec2(0.0, 2.5),
            ],
            ui.visuals().text_color(),
            Stroke::NONE,
        ));
    }
    if let (Some(icons), Some(g), Some(rect)) = (icons, *game, button.rect(icon)) {
        icons.paint(ui, g.icon, rect);
    }
    let button = button.response;
    let mut open = false;
    egui::Popup::from_toggle_button_response(&button)
        .style(crate::theme::popup_rows)
        .width(button.rect.width())
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            open = true;
            let opened = !*list_open;
            ui.set_min_width(button.rect.width() - 12.0);
            let (down, up, enter) = ui.input_mut(|i| {
                (
                    i.consume_key(egui::Modifiers::NONE, Key::ArrowDown),
                    i.consume_key(egui::Modifiers::NONE, Key::ArrowUp),
                    i.consume_key(egui::Modifiers::NONE, Key::Enter),
                )
            });
            if opened {
                search_text.clear();
            }
            let search = ui.add(
                TextEdit::singleline(search_text)
                    .align(egui::Align2::LEFT_CENTER)
                    .hint_text(tr!("Search game..."))
                    .desired_width(f32::INFINITY),
            );
            // Typing always goes into the search field.
            if !search.has_focus() {
                search.request_focus();
            }
            let list = game_matches(search_text);
            let mut moved = opened;
            if search.changed() {
                *game = step_game(&list, *game, 0);
                moved = true;
            }
            if down || up {
                *game = step_game(&list, *game, if down { 1 } else { -1 });
                moved = true;
            }
            ui.separator();
            let slot = GameIcons::slot(ui);
            let row_icon = egui::IdSalt::new("picker_row_icon");
            // Always the same height, however few games match the search.
            ScrollArea::vertical()
                .min_scrolled_height(320.0)
                .max_height(320.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if list.is_empty() {
                        ui.label(
                            RichText::new(tr!("No game found"))
                                .color(ui.visuals().weak_text_color()),
                        );
                    }
                    // Like HLSW without a search: Auto detect, the games that cannot be
                    // detected, then all games (Err = section title).
                    let rows: Vec<Result<AddGame, &str>> =
                        if hlsw_sections && search_text.trim().is_empty() {
                            std::iter::once(Ok(None))
                                .chain([Err(tr!("--- Not detectable games ---"))])
                                .chain(
                                    games::GAMES
                                        .iter()
                                        .filter(|g| g.not_detectable)
                                        .map(|g| Ok(Some(g))),
                                )
                                .chain([Err(tr!("--- All games ---"))])
                                .chain(games::GAMES.iter().map(|g| Ok(Some(g))))
                                .collect()
                        } else {
                            list.iter().map(|e| Ok(*e)).collect()
                        };
                    let mut scrolled = false;
                    for row in &rows {
                        let entry = match row {
                            Ok(entry) => entry,
                            Err(title) => {
                                ui.label(
                                    RichText::new(*title).color(ui.visuals().weak_text_color()),
                                );
                                continue;
                            }
                        };
                        let selected = same_game(*entry, *game);
                        let label = entry.map_or(tr!("Auto detect"), |g| g.name);
                        let r = Button::selectable(
                            selected,
                            (egui::Atom::custom(row_icon, slot), label),
                        )
                        .min_size(egui::vec2(ui.available_width(), 0.0))
                        .atom_ui(ui);
                        if let (Some(icons), Some(g), Some(rect)) = (icons, entry, r.rect(row_icon))
                        {
                            icons.paint(ui, g.icon, rect);
                        }
                        let r = match entry {
                            Some(g) => r.response.on_hover_text(game_ports_text(g)),
                            None => r.response,
                        };
                        if selected && moved && !scrolled {
                            r.scroll_to_me(Some(Align::Center));
                            scrolled = true;
                        }
                        if r.clicked() {
                            *game = *entry;
                            ui.close();
                        }
                    }
                });
            if enter {
                ui.close();
            }
        });
    // Closed list: the arrow keys on the focused button step through all games.
    if !open && button.has_focus() {
        let (down, up) = ui.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, Key::ArrowDown),
                i.consume_key(egui::Modifiers::NONE, Key::ArrowUp),
            )
        });
        if down || up {
            *game = step_game(&game_matches(""), *game, if down { 1 } else { -1 });
        }
    }
    *list_open = open;
}

/// What the chosen game needs: query, ports, transport, detection, RCON.
fn game_facts(ui: &mut Ui, game: AddGame) {
    let weak = ui.visuals().weak_text_color();
    Frame::group(ui.style())
        .fill(ui.visuals().faint_bg_color)
        .inner_margin(Margin::same(6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let Some(g) = game else {
                ui.label(tr!("Auto detect finds Source, Half-Life 1 and Counter-Strike 2 servers by itself and also tries GameSpy 1 and 2. Choose the game when it is not detected or answers on a port of its own."));
                return;
            };
            let transport = match g.protocol {
                Protocol::Cfx => "UDP + TCP",
                p if p.is_tcp() => "TCP",
                _ => "UDP",
            };
            let game_port = if g.default_port > 0 {
                g.default_port.to_string()
            } else if g.protocol == Protocol::A2s {
                openhlsw::address::DEFAULT_PORT.to_string()
            } else {
                tr!("enter it").into()
            };
            let query_port = if g.default_query_port > 0 {
                g.default_query_port.to_string()
            } else if g.port_diff != 0 {
                tr!("game port + {offset}", offset = g.port_diff)
            } else if g.protocol == Protocol::GameSpy2 {
                tr!("enter it").into()
            } else if g.protocol == Protocol::A2s {
                tr!("same as the game port").into()
            } else {
                tr!("openHLSW tries the usual ports").into()
            };
            let detected = if g.not_detectable {
                tr!("no, choose the game here")
            } else {
                tr!("yes")
            };
            let rcon = match rcon_support(game) {
                RconSupport::Yes => tr!("yes, on the game port"),
                RconSupport::Maybe => tr!("maybe (Source RCON on the game port)"),
                RconSupport::Quake => tr!("yes, Quake RCON over UDP on the game port"),
                RconSupport::No | RconSupport::OwnQueryPort => tr!("no"),
            };
            egui::Grid::new("game_facts")
                .num_columns(2)
                .spacing([16.0, 1.0])
                .show(ui, |ui| {
                    for (label, value) in [
                        (tr!("Server query:"), g.protocol.name().to_string()),
                        (tr!("Transport:"), transport.to_string()),
                        (tr!("Game port:"), game_port),
                        (tr!("Query port:"), query_port),
                        (tr!("Detected automatically:"), detected.to_string()),
                        (tr!("RCON:"), rcon.to_string()),
                    ] {
                        ui.label(RichText::new(label).color(weak));
                        ui.label(value);
                        ui.end_row();
                    }
                });
            ui.add_space(2.0);
            ui.label(
                RichText::new(tr!(
                    "The game server must allow {transport} on these ports in its firewall.",
                    transport = transport
                ))
                .color(weak),
            );
        });
}

/// Number of dots a hidden, non-empty password field shows, whatever the password's length.
const PASSWORD_DOTS: usize = 8;

/// Password field: a hidden password shows a fixed row of [`PASSWORD_DOTS`] round dots, like
/// Windows' password boxes, so the field never cuts a dot off and does not tell the length.
/// The text is laid out as invisible glyphs spread evenly over the width of the dots, so
/// cursor and selection still work (they move along the dots); the dots are painted as
/// anti-aliased circles, because a small font glyph comes out pixelated.
fn password_field(ui: &mut Ui, text: &mut String, hide: bool, width: f32) -> egui::Response {
    let font = TextStyle::Body.resolve(ui.style());
    let radius = (font.size * 0.24).max(2.5);
    let pitch = radius * 3.0;
    let span = pitch * PASSWORD_DOTS as f32;
    let mut layouter = |ui: &Ui, buf: &dyn egui::TextBuffer, _wrap: f32| {
        let chars = buf.as_str().chars().count();
        // tiny invisible glyphs, spaced so that all of them together are as wide as the dots
        let glyph_font = egui::FontId::new(1.0, font.family.clone());
        let (line_height, glyph) =
            ui.fonts_mut(|f| (f.row_height(&font), f.glyph_width(&glyph_font, '\u{25CF}')));
        let spacing = (span / chars.max(1) as f32 - glyph).max(0.0);
        let mut job = egui::text::LayoutJob::default();
        job.append(
            &"\u{25CF}".repeat(chars),
            0.0,
            egui::TextFormat {
                font_id: glyph_font,
                color: Color32::TRANSPARENT,
                extra_letter_spacing: spacing,
                line_height: Some(line_height),
                valign: Align::Center,
                ..Default::default()
            },
        );
        ui.fonts_mut(|f| f.layout_job(job))
    };
    let mut edit = TextEdit::singleline(text)
        .align(egui::Align2::LEFT_CENTER)
        .password(hide)
        .desired_width(width);
    if hide {
        edit = edit.layouter(&mut layouter);
    }
    let out = edit.show(ui);
    if hide && !out.galley.is_empty() {
        // the text rect is only as wide as the galley: clip to the whole field instead
        let painter = ui.painter_at(out.response.response.rect);
        let color = if ui.is_enabled() {
            ui.visuals().text_color()
        } else {
            ui.visuals().weak_text_color()
        };
        let row = out.galley.rows[0].rect();
        let y = out.galley_pos.y + row.center().y;
        for i in 0..PASSWORD_DOTS {
            let x = out.galley_pos.x + row.min.x + (i as f32 + 0.5) * pitch;
            painter.circle_filled(egui::pos2(x, y), radius, color);
        }
    }
    out.response.response
}

/// Icon of a [`message_box`].
#[derive(Clone, Copy)]
enum BoxIcon {
    Question,
    Information,
}

/// A Windows-style message box like HLSW's: icon and text on a white area, OK (and Cancel)
/// on the right of a gray band below. Enter = OK. Returns (ok, cancel).
fn message_box(ui: &mut Ui, icon: BoxIcon, text: &str, cancel: bool) -> (bool, bool) {
    const WIDTH: f32 = 380.0;
    let visuals = ui.visuals().clone();
    let top = if visuals.dark_mode {
        visuals.extreme_bg_color
    } else {
        Color32::WHITE
    };
    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
    Frame::new()
        .fill(top)
        .inner_margin(Margin {
            left: 20,
            right: 20,
            top: 22,
            bottom: 22,
        })
        .show(ui, |ui| {
            ui.set_width(WIDTH - 40.0);
            ui.horizontal_top(|ui| {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(32.0, 32.0), Sense::hover());
                draw_box_icon(ui.painter(), rect, icon);
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    // Centred next to the icon when it is one line.
                    let galley = ui.fonts_mut(|f| {
                        f.layout(
                            text.to_string(),
                            TextStyle::Body.resolve(ui.style()),
                            visuals.text_color(),
                            ui.available_width(),
                        )
                    });
                    ui.add_space(((32.0 - galley.size().y) / 2.0).max(0.0));
                    ui.add(Label::new(text).wrap().selectable(false));
                });
            });
        });
    let mut result = (false, false);
    Frame::new()
        .fill(visuals.panel_fill)
        .inner_margin(Margin::symmetric(12, 11))
        .show(ui, |ui| {
            ui.set_width(WIDTH - 24.0);
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 0.0);
            let row = egui::vec2(WIDTH - 24.0, 24.0);
            ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
                let size = egui::vec2(88.0, 24.0);
                if cancel {
                    result.1 = ui.add(Button::new(tr!("Cancel")).min_size(size)).clicked();
                }
                let ok = ui.add(Button::new(tr!("OK")).min_size(size));
                // The default button, like Windows': highlighted frame.
                ui.painter().rect_stroke(
                    ok.rect,
                    2.0,
                    Stroke::new(1.0, visuals.selection.stroke.color),
                    StrokeKind::Inside,
                );
                result.0 = ok.clicked();
            });
        });
    if ui.input(|i| i.key_pressed(Key::Enter)) {
        result.0 = true;
    }
    result
}

/// Blue round icon with a white "?" or "i", like Windows' message box icons.
fn draw_box_icon(painter: &egui::Painter, rect: egui::Rect, icon: BoxIcon) {
    let c = rect.center();
    let r = rect.width() / 2.0 - 1.0;
    painter.circle_filled(c, r, Color32::from_rgb(0x1C, 0x6D, 0xD0));
    painter.circle_stroke(c, r, Stroke::new(1.0, Color32::from_rgb(0x15, 0x55, 0xA8)));
    let mark = match icon {
        BoxIcon::Question => "?",
        BoxIcon::Information => "i",
    };
    painter.text(
        c + egui::vec2(0.0, 0.5),
        egui::Align2::CENTER_CENTER,
        mark,
        egui::FontId::new(r * 1.3, crate::theme::bold()),
        Color32::WHITE,
    );
}

/// Right-click menu for text fields: Cut / Copy / Paste / Select All
/// (Ctrl+X/C/V/A work everywhere anyway).
pub(crate) trait EditMenu {
    fn with_edit_menu(self) -> Self;
}

impl EditMenu for egui::Response {
    fn with_edit_menu(self) -> Self {
        // egui's TextEdit takes any button press as the start of a new selection, so the
        // right click for this menu would drop the marked text. While the right button is
        // in use on the field, put back the selection from before the press.
        let ctx = self.ctx.clone();
        let saved_id = self.id.with("selection_before_right_click");
        let right = ctx.input(|i| {
            let b = egui::PointerButton::Secondary;
            i.pointer.button_pressed(b) || i.pointer.button_down(b) || i.pointer.button_released(b)
        });
        if let Some(mut state) = egui::TextEdit::load_state(&ctx, self.id) {
            if right && (self.contains_pointer() || self.dragged()) {
                let saved = ctx.data(|d| d.get_temp::<Option<egui::text::CCursorRange>>(saved_id));
                if let Some(range) = saved
                    && state.cursor.char_range() != range
                {
                    state.cursor.set_char_range(range);
                    state.store(&ctx, self.id);
                    ctx.request_repaint();
                }
            } else {
                ctx.data_mut(|d| d.insert_temp(saved_id, state.cursor.char_range()));
            }
        }
        let field = self.clone();
        self.rows_context_menu(|ui| {
            let ctx = ui.ctx().clone();
            let mut command = None;
            if ui.button(menu_text(tr!("Cut\tCtrl+X"))).clicked() {
                command = Some(egui::ViewportCommand::RequestCut);
            }
            if ui.button(menu_text(tr!("Copy\tCtrl+C"))).clicked() {
                command = Some(egui::ViewportCommand::RequestCopy);
            }
            if ui.button(menu_text(tr!("Paste\tCtrl+V"))).clicked() {
                command = Some(egui::ViewportCommand::RequestPaste);
            }
            ui.separator();
            if ui.button(menu_text(tr!("Select All\tCtrl+A"))).clicked() {
                if let Some(mut state) = egui::TextEdit::load_state(&ctx, field.id) {
                    let all = egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(usize::MAX / 2),
                    );
                    state.cursor.set_char_range(Some(all));
                    state.store(&ctx, field.id);
                }
                field.request_focus();
                ui.close();
            }
            if let Some(command) = command {
                // The text field gets the focus back and receives the clipboard event.
                field.request_focus();
                ctx.send_viewport_cmd(command);
                ui.close();
            }
        });
        self
    }
}

/// Small square switch button (console C * F D E A, auto scroll S).
fn toggle_button(ui: &mut Ui, p: &Palette, label: &str, on: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), Sense::click());
    let (bg, border) = if on {
        (p.button_active_bg, p.button_hover_border)
    } else if response.hovered() {
        (p.button_hover_bg, p.button_hover_border)
    } else {
        (p.button_bg, p.button_border)
    };
    ui.painter().rect_filled(rect, 0.0, bg);
    ui.painter()
        .rect_stroke(rect, 0.0, Stroke::new(1.0, border), StrokeKind::Inside);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(10.0),
        p.text,
    );
    response
}

/// One area of a console tab's arrangement in `rect`, with `gap` between neighbours.
fn layout_area_rect(rect: egui::Rect, [l, t, r, b]: [f32; 4], gap: f32) -> egui::Rect {
    let x = |f: f32| rect.left() + f * rect.width();
    let y = |f: f32| rect.top() + f * rect.height();
    let half = gap / 2.0;
    egui::Rect::from_min_max(
        egui::pos2(
            x(l) + if l > 0.0 { half } else { 0.0 },
            y(t) + if t > 0.0 { half } else { 0.0 },
        ),
        egui::pos2(
            x(r) - if r < 1.0 { half } else { 0.0 },
            y(b) - if b < 1.0 { half } else { 0.0 },
        ),
    )
}

/// Button with a small picture of an arrangement of the console window.
fn layout_button(ui: &mut Ui, p: &Palette, layout: ConsoleLayout, on: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(24.0, 18.0), Sense::click());
    let (bg, border) = if on {
        (p.button_active_bg, p.button_hover_border)
    } else if response.hovered() {
        (p.button_hover_bg, p.button_hover_border)
    } else {
        (p.button_bg, p.button_border)
    };
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, bg);
    painter.rect_stroke(rect, 0.0, Stroke::new(1.0, border), StrokeKind::Inside);
    let inner = rect.shrink2(egui::vec2(4.0, 3.0));
    for area in layout.areas() {
        let r = layout_area_rect(inner, *area, 2.0);
        painter.rect_filled(r, 0.0, if on { p.text } else { p.weak_text });
    }
    response
}

/// Why the console window cannot use this server's RCON, if it cannot.
fn console_rcon_missing(s: &Server) -> Option<&'static str> {
    if !s.supports_rcon() {
        Some(tr!("RCON is not supported for this game"))
    } else if s.rcon_status == RconStatus::Ok {
        None
    } else if s.rcon_password.is_empty() {
        Some(tr!("No RCON password set (see the Rcon Config tab)"))
    } else if s.rcon_status == RconStatus::BadPassword {
        Some(tr!("Bad password"))
    } else {
        None
    }
}

/// Server name with its address, for choosing a server.
fn server_label(s: &Server) -> String {
    match s
        .info
        .as_ref()
        .map(|i| i.name.trim())
        .filter(|n| !n.is_empty())
    {
        Some(name) => format!("{name}  ({})", s.address),
        None => s.address.to_string(),
    }
}

/// Height of the draggable divider between console and chat in the big console window.
const CONSOLE_WINDOW_GAP: f32 = 7.0;

/// Console share of the big console window, 20–90 %; a hand-edited config.json may hold
/// anything.
fn clamp_console_split(split: f32) -> f32 {
    if split.is_finite() {
        split.clamp(0.2, 0.9)
    } else {
        0.75
    }
}

/// Console, divider and chat area of the big console window. Never negative or upside
/// down, however small the window gets.
fn split_console_window(rect: egui::Rect, split: f32) -> (egui::Rect, egui::Rect, egui::Rect) {
    let height = rect.height().max(0.0);
    let gap = CONSOLE_WINDOW_GAP.min(height);
    let top = rect.top() + ((height - gap) * clamp_console_split(split)).round();
    let x = rect.x_range();
    let console = egui::Rect::from_x_y_ranges(x, rect.top()..=top);
    let divider = egui::Rect::from_x_y_ranges(x, top..=top + gap);
    let chat = egui::Rect::from_x_y_ranges(x, top + gap..=(rect.top() + height).max(top + gap));
    (console, divider, chat)
}

/// Console share for the divider dragged to height `y`.
fn split_from_pointer(rect: egui::Rect, y: f32) -> f32 {
    let room = rect.height() - CONSOLE_WINDOW_GAP;
    if room < 1.0 {
        return 0.75;
    }
    clamp_console_split((y - CONSOLE_WINDOW_GAP / 2.0 - rect.top()) / room)
}

/// Window symbol on the big console window switch.
fn window_icon(ui: &Ui, p: &Palette, rect: egui::Rect) {
    let r = egui::Rect::from_center_size(rect.center(), egui::vec2(9.0, 8.0));
    let painter = ui.painter();
    painter.rect_stroke(r, 0.0, Stroke::new(1.0, p.text), StrokeKind::Inside);
    painter.rect_filled(
        egui::Rect::from_min_size(r.min, egui::vec2(r.width(), 2.5)),
        0.0,
        p.text,
    );
}

/// "C" switch: srcds log line in readable form, e.g.
/// `10/18/2026 - 20:29:31: "Bob<2><STEAM_1:0:1><CT>" say "hi"` → `Bob: hi`.
fn translate_log(line: &str) -> String {
    // drop the date/time prefix (the console shows its own time)
    let mut text = match line.split_once(": ") {
        Some((stamp, rest)) if stamp.contains(" - ") => rest.to_string(),
        _ => line.to_string(),
    };
    if let Some(chat) = parse_chat_line(line) {
        let team = if chat.team_only { "(Team) " } else { "" };
        return format!("{team}{}: {}", chat.name, chat.text);
    }
    // "Name<uid><steamid><team>" -> Name
    let mut out = String::with_capacity(text.len());
    while let Some(start) = text.find('"') {
        let Some(len) = text[start + 1..].find('"') else {
            break;
        };
        let quoted = &text[start + 1..start + 1 + len];
        out.push_str(&text[..start]);
        let mut parts = quoted.rsplitn(4, '<');
        let player = match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(_), Some(_), Some(_), Some(name)) if quoted.ends_with('>') => name.to_string(),
            _ => quoted.to_string(),
        };
        out.push_str(&player);
        text = text[start + len + 2..].to_string();
    }
    out.push_str(&text);
    out
}

/// Drops the date/time prefix of a log line when it says the same as the console's own
/// time column (within a minute), so date and time show only once. A server clock in
/// another time zone or far off keeps its prefix: that time is not shown anywhere else.
fn strip_log_stamp(line: &str, received: jiff::civil::DateTime) -> &str {
    match parse_log_stamp(line) {
        Some((time, rest)) if received.duration_until(time).as_secs().abs() <= 60 => rest,
        _ => line,
    }
}

/// "*" switch: hide the rcon password in console lines.
fn mask_password(text: &str, password: Option<&str>) -> String {
    let mut out = match password {
        Some(pw) => text.replace(pw, "********"),
        None => text.to_string(),
    };
    if let Some(pos) = out.find("rcon_password ") {
        let start = pos + "rcon_password ".len();
        let end = out[start..]
            .find(char::is_whitespace)
            .map_or(out.len(), |e| start + e);
        out.replace_range(start..end, "********");
    }
    out
}

const WIZARD_BUTTON: egui::Vec2 = egui::vec2(90.0, 22.0);

/// Server list → Export: which servers, format and fields. Returns (export, cancel).
fn export_wizard(ui: &mut Ui, draft: &mut ExportDraft, lists: &[(String, usize)]) -> (bool, bool) {
    ui.strong(tr!("Server list"));
    let all = tr!("All server lists ({count})", count = lists.len());
    let label = |list: &Option<String>| match list {
        Some(name) => {
            let count = lists.iter().find(|(n, _)| n == name).map_or(0, |(_, c)| *c);
            tr!("{name} ({count} servers)", name = name, count = count)
        }
        None => all.clone(),
    };
    crate::theme::combo("export_list")
        .width(300.0)
        .selected_text(label(&draft.list))
        .show_ui(ui, |ui| {
            for (name, _) in lists {
                let value = Some(name.clone());
                let text = label(&value);
                ui.selectable_value(&mut draft.list, value, text);
            }
            if lists.len() > 1 {
                ui.selectable_value(&mut draft.list, None, all.clone());
            }
        });
    ui.add_space(6.0);
    ui.strong(tr!("Format"));
    ui.radio_value(&mut draft.csv, false, "JSON");
    ui.radio_value(&mut draft.csv, true, tr!("CSV (semicolon separated)"));
    ui.add_space(6.0);
    ui.strong(tr!("Fields"));
    ui.add_enabled(false, egui::Checkbox::new(&mut true, tr!("Address")));
    for (field, on) in &mut draft.fields {
        ui.checkbox(on, field.label());
        if *field == Field::RconPassword && *on {
            ui.indent("rcon_password_hint", |ui| {
                ui.colored_label(
                    Color32::from_rgb(220, 120, 40),
                    tr!("The passwords are written to the file in plain text. Only servers with a saved password have one."),
                );
            });
        }
    }
    ui.add_space(8.0);
    let mut r = (false, false);
    ui.horizontal(|ui| {
        r.0 = ui
            .add(Button::new(tr!("Export...")).min_size(WIZARD_BUTTON))
            .clicked();
        r.1 = ui
            .add(Button::new(tr!("Cancel")).min_size(WIZARD_BUTTON))
            .clicked();
    });
    r
}

enum ImportStep {
    Stay,
    PickFile,
    Import(Box<ImportFile>),
    Cancel,
}

/// Server list → Import: the format guide and file choice, then what to take from the file.
fn import_wizard(ui: &mut Ui, draft: &mut ImportDraft, list_name: &str) -> ImportStep {
    let mut step = ImportStep::Stay;
    let Some(file) = &mut draft.file else {
        ui.label(tr!(
            "Adds servers from an openHLSW export (JSON), a CSV file or a text list. After choosing the file you can pick what to take over."
        ));
        ui.add_space(6.0);
        ui.strong("CSV");
        ui.label(tr!(
            "Separator: semicolon (;). The first row names the columns. Values may be in double quotes, an empty value is written as \"\", a quote inside a value is doubled."
        ));
        ui.label(tr!(
            "Columns: address (required), list, game, comment, params, rcon_password, hide_rcon_password, auto_update_status, status_interval. Order does not matter, unknown columns are ignored."
        ));
        ui.label(tr!(
            "hide_rcon_password, auto_update_status: true or false (also 1 or 0). status_interval: seconds (5 to 600). list: name of the server list."
        ));
        ui.add_space(2.0);
        ui.label(tr!("Example:"));
        let mut example = String::from(
            "\"list\";\"address\";\"comment\";\"rcon_password\";\"auto_update_status\"\n\
             \"Clan\";\"203.0.113.10:27015\";\"Public server\";\"\";\"true\"\n\
             \"Clan\";\"example.org:27016\";\"\";\"\";\"false\"",
        );
        ui.add(
            TextEdit::multiline(&mut example)
                .font(egui::TextStyle::Monospace)
                .desired_rows(3)
                .desired_width(f32::INFINITY)
                .interactive(false),
        );
        ui.add_space(6.0);
        ui.strong("JSON");
        ui.label(tr!(
            "Files from Server list → Export. The keys are the same as the CSV columns."
        ));
        ui.add_space(6.0);
        ui.strong(tr!("Text"));
        ui.label(tr!(
            "One address per line, optionally followed by a comment."
        ));
        if let Some(e) = &draft.error {
            ui.add_space(6.0);
            ui.colored_label(Color32::from_rgb(220, 60, 60), e);
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui
                .add(Button::new(tr!("Choose file...")).min_size(WIZARD_BUTTON))
                .clicked()
            {
                step = ImportStep::PickFile;
            }
            if ui
                .add(Button::new(tr!("Cancel")).min_size(WIZARD_BUTTON))
                .clicked()
            {
                step = ImportStep::Cancel;
            }
        });
        return step;
    };
    let data = &file.data;
    ui.label(tr!("File: {path}", path = file.path));
    ui.label(tr!(
        "Format: {format}, {count} servers in {lists} server lists",
        format = data.format.name(),
        count = data.server_count(),
        lists = data.lists.len()
    ));
    if !data.skipped.is_empty() {
        egui::CollapsingHeader::new(tr!("{n} entries could not be read", n = data.skipped.len()))
            .show(ui, |ui| {
                ScrollArea::vertical().max_height(120.0).show(ui, |ui| {
                    for reason in &data.skipped {
                        ui.label(reason);
                    }
                });
            });
    }
    ui.add_space(6.0);
    ui.strong(tr!("Fields"));
    ui.add_enabled(false, egui::Checkbox::new(&mut true, tr!("Address")));
    for (field, on) in &mut file.fields {
        ui.checkbox(on, field.label());
    }
    ui.add_space(6.0);
    ui.strong(tr!("Import into"));
    ui.radio_value(
        &mut file.as_lists,
        false,
        tr!("Current server list ({name})", name = list_name),
    );
    ui.add_enabled_ui(data.has_list_names(), |ui| {
        ui.radio_value(
            &mut file.as_lists,
            true,
            tr!("The server lists named in the file (new ones are created)"),
        )
        .on_disabled_hover_text(tr!("The file names no server lists"));
    });
    ui.add_space(6.0);
    ui.checkbox(
        &mut file.overwrite,
        tr!("Update servers that are already in the list"),
    )
    .on_hover_text(tr!(
        "Servers already in the list get the chosen values from the file. Otherwise they are left as they are."
    ));
    ui.add_space(8.0);
    let mut back = false;
    ui.horizontal(|ui| {
        if ui
            .add(Button::new(tr!("Import")).min_size(WIZARD_BUTTON))
            .clicked()
        {
            step = ImportStep::Import(Box::new(file.clone()));
        }
        if ui
            .add(Button::new(tr!("Back")).min_size(WIZARD_BUTTON))
            .clicked()
        {
            back = true;
        }
        if ui
            .add(Button::new(tr!("Cancel")).min_size(WIZARD_BUTTON))
            .clicked()
        {
            step = ImportStep::Cancel;
        }
    });
    if back {
        draft.file = None;
    }
    step
}

/// Pasted text (Multi Server Insert): one address per line (`host:port [comment]`; `#` /
/// `//` lines are ignored; commas and semicolons separate too), or an openHLSW export.
fn parse_server_list_file(text: &str) -> Vec<SavedServer> {
    server_io::import(text, false)
        .map(|i| i.lists.into_iter().flat_map(|(_, s)| s).collect())
        .unwrap_or_default()
}

/// Reads a file to import, refusing anything far too big for a server list.
fn read_import_file(path: &std::path::Path) -> Result<String, String> {
    const MAX: u64 = 16 * 1024 * 1024;
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > MAX {
        return Err(tr!(
            "The file is too big ({size} MB).",
            size = size / (1024 * 1024)
        ));
    }
    std::fs::read_to_string(path).map_err(|e| e.to_string())
}

/// Writes an export; with RCON passwords in it only readable by the user (Unix).
fn write_export(path: &std::path::Path, content: &str, secret: bool) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    // `mode` only applies to a new file; an overwritten one keeps its permissions.
    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = secret;
    std::io::Write::write_all(&mut file, content.as_bytes())
}

fn merge_maps(maps: &mut Vec<String>, new: Vec<String>) {
    maps.extend(new);
    maps.sort_by_key(|m| m.to_lowercase());
    maps.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
}

/// `listmaps` output: one map name per line (mapcycle), header lines are skipped.
fn parse_map_cycle(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .map(|l| l.strip_suffix(".bsp").unwrap_or(l))
        .filter(|l| {
            !l.is_empty()
                && l.len() < 64
                && l.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '$'))
                && l.chars().any(|c| c.is_ascii_alphabetic())
        })
        .map(String::from)
        .collect()
}

/// User ids from `status`: lines like `#  2 "Name" STEAM_1:0:1 ...` or `# 2 1 "Name" [U:1:2] ...`.
fn parse_status_userids(text: &str) -> Vec<u32> {
    parse_status_players(text)
        .iter()
        .map(|p| p.userid)
        .collect()
}

/// `"Name<2><STEAM_1:0:1><CT>"` at the start of `text` → (name, team, rest after it).
fn parse_log_actor(text: &str) -> Option<(String, String, &str)> {
    let text = text.trim_start().strip_prefix('"')?;
    let end = text.find(">\"")?;
    let actor = &text[..end + 1];
    let rest = &text[end + 2..];
    // name<userid><steamid><team> — the name may contain '<', so split from the right.
    let mut parts = actor.rsplitn(4, '<');
    let team = parts.next()?.trim_end_matches('>').to_string();
    parts.next()?;
    parts.next()?;
    let name = parts.next()?.to_string();
    Some((name, team, rest))
}

/// Value of a `(key "value")` property in a log line.
fn log_property<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let start = text.find(&format!("({key} \""))? + key.len() + 3;
    let end = text[start..].find('"')?;
    Some(&text[start..start + end])
}

/// Updates kills, deaths, team kills, suicides, damage, health and teams from one log line
/// (Source and GoldSrc log format). A new map starts the statistics over.
fn apply_log_stats(players: &mut HashMap<String, LogPlayer>, line: &str) {
    let Some((_, event)) = line.split_once(": ") else {
        return;
    };
    if event.starts_with("Started map") || event.starts_with("Loading map") {
        players.clear();
        return;
    }
    let Some((name, team, rest)) = parse_log_actor(event) else {
        return;
    };
    let real_team = |t: &str| !t.is_empty() && t != "Unassigned" && t != "Console";
    if real_team(&team) {
        players.entry(name.clone()).or_default().team = team.clone();
    }
    // Skip the position "[x y z]" that CS:GO / CS2 write after the actor.
    let rest = rest.trim_start();
    let rest = if rest.starts_with('[') {
        rest.split_once(']').map_or(rest, |(_, r)| r.trim_start())
    } else {
        rest
    };
    if let Some(victim) = rest.strip_prefix("killed ") {
        let Some((vname, vteam, _)) = parse_log_actor(victim) else {
            return;
        };
        let killer = players.entry(name.clone()).or_default();
        killer.kills += 1;
        if real_team(&team) && team == vteam && vname != name {
            killer.teamkills += 1;
        }
        let v = players.entry(vname).or_default();
        v.deaths += 1;
        if real_team(&vteam) {
            v.team = vteam;
        }
    } else if rest.starts_with("committed suicide") {
        let p = players.entry(name).or_default();
        p.suicides += 1;
        p.deaths += 1;
    } else if let Some(victim) = rest.strip_prefix("attacked ") {
        let Some((vname, _, props)) = parse_log_actor(victim) else {
            return;
        };
        let num = |k: &str| log_property(props, k).and_then(|v| v.parse::<i32>().ok());
        let a = players.entry(name).or_default();
        a.damage_hp += num("damage").unwrap_or(0).max(0) as u32;
        a.damage_armor += num("damage_armor").unwrap_or(0).max(0) as u32;
        if let Some(hp) = num("health") {
            players.entry(vname).or_default().health = Some((hp, num("armor").unwrap_or(0)));
        }
    } else if let Some(t) = rest.strip_prefix("joined team \"") {
        let t = t.trim_end_matches('"');
        if real_team(t) {
            players.entry(name).or_default().team = t.to_string();
        }
    } else if let Some(new) = rest.strip_prefix("changed name to \"")
        && let Some(stats) = players.remove(&name)
    {
        players.insert(new.trim_end_matches('"').to_string(), stats);
    }
}

/// Replaces every `<NAME>` and `<RULE(cvar)>` placeholder in one pass. A value put in is
/// never scanned again, so `<RCON<PASSWORD>PASSWORD>` cannot turn into `<RCONPASSWORD>`.
fn expand_placeholders(arg: &str, value: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(arg.len());
    let mut rest = arg;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let end = if rest[1..].starts_with("RULE(") {
            rest.find(")>").map(|i| i + 1)
        } else {
            rest.find('>')
        };
        match end.and_then(|end| Some((end, value(&rest[1..end])?))) {
            Some((end, v)) => {
                out.push_str(&v);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('<');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `MM/DD/YYYY` at the start of a log line → `YYYY-MM-DD`, else `log`. Digits only: the
/// line comes from the network and must not put `..`, `\\` or `C:` into the file name.
fn log_file_date(line: &str) -> String {
    let b = line.as_bytes();
    let digits =
        |r: std::ops::Range<usize>| b.get(r).is_some_and(|d| d.iter().all(u8::is_ascii_digit));
    let slash = |i: usize| b.get(i) == Some(&b'/');
    if digits(0..2) && slash(2) && digits(3..5) && slash(5) && digits(6..10) {
        format!("{}-{}-{}", &line[6..10], &line[..2], &line[3..5])
    } else {
        "log".into()
    }
}

/// Appends a log line to `<config dir>/logs/<server>/<YYYY-MM-DD>.<ext>`.
fn append_log_file(server: &str, line: &str, ext: &str) {
    use std::io::Write as _;
    let Some(base) = config::path().and_then(|p| p.parent().map(|d| d.join("logs"))) else {
        return;
    };
    let dir = base.join(server.replace([':', '[', ']', '/', '\\'], "_"));
    // Log lines start with "MM/DD/YYYY - hh:mm:ss: ".
    let date = log_file_date(line);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(format!("{date}.{ext}")))
    {
        let _ = writeln!(f, "L {line}");
    }
}

/// Plays a .wav file without blocking (PowerShell on Windows, paplay/aplay on Linux).
fn play_sound(file: &str) {
    use std::process::{Command, Stdio};
    let file = file.to_string();
    std::thread::spawn(move || {
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            let script = format!(
                "(New-Object Media.SoundPlayer '{}').PlaySync()",
                file.replace('\'', "''")
            );
            let _ = Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .creation_flags(0x0800_0000)
                .status();
        }
        #[cfg(target_os = "macos")]
        {
            let _ = Command::new("afplay").arg(&file).status();
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let ok = Command::new("paplay")
                .arg(&file)
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !ok {
                let _ = Command::new("aplay")
                    .args(["-q", &file])
                    .stderr(Stdio::null())
                    .status();
            }
        }
        let _ = Stdio::null();
    });
}

/// Starts an "Execute applications on connect" command line without a shell: split like
/// [`split_args`], then `%addr%`, `%ip%` and `%port%` replaced in each argument, so a
/// server address can never add commands or arguments.
fn run_command(template: &str, addr: &str, host: &str, port: &str) -> std::io::Result<()> {
    let args = command_args(template, addr, host, port);
    let Some((program, rest)) = args.split_first() else {
        return Ok(());
    };
    let mut command = std::process::Command::new(program);
    command.args(rest);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command.spawn().map(drop)
}

fn command_args(template: &str, addr: &str, host: &str, port: &str) -> Vec<String> {
    split_args(template)
        .into_iter()
        .map(|a| {
            a.replace("%addr%", addr)
                .replace("%ip%", host)
                .replace("%port%", port)
        })
        .collect()
}

/// Common srcds console commands and cvars for Tab completion.
/// Whether the server list filter shows this server (`country`: two-letter code).
fn filter_matches(f: &crate::filter::ServerFilter, s: &Server, country: &str) -> bool {
    if !f.enabled {
        return true;
    }
    let info = s.info.as_ref();
    let short = s.game_short();
    let game: Vec<&str> = info
        .map(|i| vec![i.game.as_str(), i.folder.as_str(), short.as_str()])
        .unwrap_or_default();
    let addons = s.addons_short();
    let rule = |key: &str| {
        s.rule(key)
            .and_then(|v| v.trim().parse::<f32>().ok())
            .map(|v| v.max(0.0) as u32)
    };
    f.matches(&crate::filter::FilterInput {
        offline: s.is_offline(),
        has_info: info.is_some(),
        ping: s.ping,
        passworded: info.is_some_and(|i| i.passworded),
        game: &game,
        map: info.map_or("", |i| i.map.as_str()),
        country,
        addons: &addons,
        humans: s.humans(),
        max_players: info.map_or(0, |i| i.max_players),
        rule: &rule,
    })
}

/// Splits a parameter line like a shell: spaces separate, "double quotes" group.
fn split_args(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            c => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Quotes a parameter that contains spaces (for steam://run).
fn quote_arg(arg: &str) -> String {
    if arg.contains(char::is_whitespace) {
        format!("\"{arg}\"")
    } else {
        arg.to_string()
    }
}

const CONSOLE_COMMANDS: &[&str] = &[
    "addip",
    "banid",
    "bot_add",
    "bot_kick",
    "bot_quota",
    "changelevel",
    "cvarlist",
    "echo",
    "exec",
    "find",
    "help",
    "hostname",
    "kick",
    "kickid",
    "listid",
    "listip",
    "log",
    "logaddress_add",
    "logaddress_del",
    "logaddress_delall",
    "logaddress_list",
    "maps",
    "meta",
    "mp_friendlyfire",
    "mp_maxrounds",
    "mp_restartgame",
    "mp_roundtime",
    "mp_timelimit",
    "mp_warmup_end",
    "mp_winlimit",
    "nextlevel",
    "plugin_print",
    "quit",
    "removeid",
    "removeip",
    "say",
    "sm",
    "sm plugins list",
    "sm_kick",
    "sm_ban",
    "sm_map",
    "sm_rcon",
    "stats",
    "status",
    "sv_alltalk",
    "sv_cheats",
    "sv_gravity",
    "sv_password",
    "sv_tags",
    "tv_record",
    "tv_stoprecord",
    "users",
    "version",
    "writeid",
    "writeip",
];

/// Puts the caret of the TextEdit `id` at the end of `text` (after replacing its content).
fn cursor_to_end(ctx: &egui::Context, id: egui::Id, text: &str) {
    let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
    let end = egui::text::CCursor::new(text.chars().count());
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::one(end)));
    state.store(ctx, id);
}

/// Completes the command word to the longest common prefix of all matches.
/// Returns the new text (if it changed) and the candidates.
fn autocomplete(input: &str, history: &[String]) -> (Option<String>, Vec<String>) {
    let prefix = input.trim_start();
    if prefix.is_empty() {
        return (None, Vec::new());
    }
    let lower = prefix.to_lowercase();
    let mut candidates: Vec<String> = CONSOLE_COMMANDS
        .iter()
        .map(|c| c.to_string())
        .chain(history.iter().rev().cloned())
        .filter(|c| c.to_lowercase().starts_with(&lower) && c.len() > prefix.len())
        .collect();
    candidates.sort();
    candidates.dedup();
    let Some(first) = candidates.first() else {
        return (None, candidates);
    };
    let mut common = first.clone();
    for c in &candidates[1..] {
        let n = common
            .chars()
            .zip(c.chars())
            .take_while(|(a, b)| a.eq_ignore_ascii_case(b))
            .count();
        common = common.chars().take(n).collect();
    }
    if candidates.len() == 1 {
        common.push(' ');
    }
    let completed = (common.len() > prefix.len()).then_some(common);
    (completed, candidates)
}

/// Longest status bar message in characters; the rest is cut off with "…".
const STATUS_MAX_CHARS: usize = 200;

/// The status bar is one line high: the first non-empty line of `message`, with "…" when
/// lines or characters were cut off (RCON replies, copied tables, …).
fn status_line(message: &str) -> String {
    let mut lines = message.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next().unwrap_or_default();
    let mut line: String = first.chars().take(STATUS_MAX_CHARS).collect();
    if lines.next().is_some() || first.chars().count() > STATUS_MAX_CHARS {
        line.push_str(" …");
    }
    line
}

#[cfg(test)]
mod tests {
    #[test]
    fn add_game_of_maps_detected_servers_to_the_game_list() {
        use super::*;
        let key = |info: ServerInfo| add_game_of(&info).map(|g| g.key);
        let gs = |folder: &str, v: u8| ServerInfo {
            gamespy: true,
            gamespy_version: v,
            folder: folder.into(),
            ..Default::default()
        };
        assert_eq!(key(gs("battlefield2", 3)), Some("BF2"));
        assert_eq!(key(gs("battlefield2/xpack", 3)), Some("BF2"));
        assert_eq!(key(gs("somegame", 2)), None);
        let a2s = |app_id: u16, folder: &str, goldsrc: bool| ServerInfo {
            app_id,
            folder: folder.into(),
            goldsrc,
            ..Default::default()
        };
        assert_eq!(key(a2s(10, "cstrike", true)), Some("CS16"));
        assert_eq!(key(a2s(70, "valve", true)), Some("HL"));
        assert_eq!(key(a2s(730, "csgo", false)), Some("CS2"));
        assert_eq!(key(a2s(4000, "garrysmod", false)), Some("GMod"));
        assert_eq!(key(a2s(0, "unknownmod", false)), Some("HL2"));
    }

    use super::*;

    #[test]
    fn rcon_status_shows_only_password_verdicts() {
        let p = Theme::default().palette();
        let text = |st: RconStatus| rcon_status_text(&st, &p).text().to_string();
        assert_eq!(text(RconStatus::Ok), "OK");
        assert_eq!(text(RconStatus::NoPassword), "No password");
        assert_eq!(text(RconStatus::BadPassword), "Bad password");
        for st in [
            RconStatus::Unknown,
            RconStatus::Connecting,
            RconStatus::Error("os error 10061".into()),
        ] {
            assert_eq!(text(st), "");
        }
    }

    #[test]
    fn sort_columns_round_trip_through_the_config() {
        let cols = [Col::GameName, Col::GameAddress]
            .into_iter()
            .chain(SERVER_COLUMNS.iter().map(|c| c.0));
        for col in cols {
            assert!(col_from_key(col_key(col)) == Some(col));
        }
        assert!(col_from_key("no such column").is_none());
    }

    #[test]
    fn players_by_number_follow_join_order() {
        let row = |name: &str, duration: f32| PlayerRow {
            player: Player {
                name: name.into(),
                duration,
                ..Default::default()
            },
            status: None,
            country: String::new(),
            country_name: String::new(),
            provider: String::new(),
            log: None,
            db: None,
        };
        let mut rows = [row("", 54.0), row("Zeref", 1557.0), row("Bad-Boy", 4519.0)];
        rows.sort_by(|a, b| player_order(a, b, ("#", true)));
        let names: Vec<_> = rows.iter().map(|r| r.player.name.as_str()).collect();
        assert_eq!(names, ["Bad-Boy", "Zeref", ""]);
        // Bots first (known from RCON `status`), then the players by query order.
        let bot = |name: &str, duration: f32| PlayerRow {
            status: Some(StatusPlayer {
                name: name.into(),
                steam_id: "BOT".into(),
                ..Default::default()
            }),
            ..row(name, duration)
        };
        let mut rows = [
            row("Miras_Veli", 150.0),
            row("", 5.0),
            bot("42", 351.0),
            row(".#roXta__^", 334.0),
        ];
        rows.sort_by(|a, b| player_order(a, b, ("#", true)));
        let names: Vec<_> = rows.iter().map(|r| r.player.name.as_str()).collect();
        assert_eq!(names, ["42", ".#roXta__^", "Miras_Veli", ""]);
    }

    #[test]
    fn game_search_and_arrows() {
        let all = game_matches("");
        assert!(all[0].is_none() && all.len() == games::GAMES.len() + 1);
        let bf = game_matches("BATTLEFIELD");
        assert!(
            bf.iter()
                .all(|g| g.is_some_and(|g| g.name.contains("Battlefield")))
        );
        // Down from "Auto detect", up stops at the top, a game not in the list → the first.
        let key = |g: AddGame| g.map(|g| g.key);
        assert_eq!(key(step_game(&all, None, 1)), Some(games::GAMES[0].key));
        assert!(step_game(&all, None, -1).is_none());
        assert_eq!(key(step_game(&bf, None, 0)), key(bf[0]));
        let last = all[all.len() - 1];
        assert_eq!(key(step_game(&all, last, 1)), key(last));
    }

    #[test]
    fn address_field_follows_selection() {
        let addr = "185.242.112.235:17710:29900";
        let (mut last, mut input) = (None, String::new());
        // Selecting a server shows its address as it would be typed.
        assert!(refill_address(
            &mut last,
            Some((1, addr.into())),
            &mut input
        ));
        assert_eq!(input, addr);
        // What the user types survives refreshes of the same selection.
        input = "185.242.112.235:17711:29900".into();
        assert!(!refill_address(
            &mut last,
            Some((1, addr.into())),
            &mut input
        ));
        assert_eq!(input, "185.242.112.235:17711:29900");
        // Another server, or the same server with a changed address, fills the field again.
        assert!(refill_address(
            &mut last,
            Some((2, "1.2.3.4:27015".into())),
            &mut input
        ));
        assert_eq!(input, "1.2.3.4:27015");
        assert!(refill_address(
            &mut last,
            Some((2, "1.2.3.4:27016".into())),
            &mut input
        ));
        assert_eq!(input, "1.2.3.4:27016");
        // No server selected: the field is empty (the hint shows).
        assert!(refill_address(&mut last, None, &mut input));
        assert!(input.is_empty());
        // The shown text parses back to the same address: Enter without a change adds no copy.
        assert_eq!(ServerAddress::parse(addr).unwrap().to_string(), addr);
    }

    #[test]
    fn new_server_address() {
        let bf2 = games::GAMES
            .iter()
            .find(|g| g.default_query_port == 29900)
            .unwrap();
        let draft = |game, host: &str, port: &str, query: &str| NewServerDraft {
            game,
            host: host.into(),
            port: port.into(),
            query_port: query.into(),
            ..Default::default()
        };
        assert_eq!(draft(None, " 1.2.3.4 ", "", "").address_input(), "1.2.3.4");
        assert_eq!(
            draft(None, "1.2.3.4", "27016", "").address_input(),
            "1.2.3.4:27016"
        );
        assert_eq!(
            draft(None, "::1", "27016", "").address_input(),
            "[::1]:27016"
        );
        assert_eq!(
            draft(None, "h", "", "27020").address_input(),
            "h:27015:27020"
        );
        assert_eq!(
            draft(Some(bf2), "h", "", "29901").address_input(),
            format!("h:{}:29901", bf2.default_port)
        );
    }

    #[test]
    fn new_server_tidies_fields() {
        let tidy = |host: &str, port: &str, query: &str, typing| {
            let mut d = NewServerDraft {
                host: host.into(),
                port: port.into(),
                query_port: query.into(),
                ..Default::default()
            };
            d.tidy(typing);
            (d.host, d.port, d.query_port)
        };
        let t = |h: &str, p: &str, q: &str| (h.to_string(), p.to_string(), q.to_string());
        assert_eq!(
            tidy(" 1.2.3.4\t\n", " 270 15 ", "x29900\n", false),
            t("1.2.3.4", "27015", "29900")
        );
        assert_eq!(
            tidy("1.2.3.4:27016", "", "", false),
            t("1.2.3.4", "27016", "")
        );
        assert_eq!(
            tidy("5.9.158.136:16467:29800", "1", "", false),
            t("5.9.158.136", "16467", "29800")
        );
        assert_eq!(
            tidy("[2001:db8::1]:27016", "", "", false),
            t("2001:db8::1", "27016", "")
        );
        assert_eq!(tidy("2001:db8::1", "", "", false), t("2001:db8::1", "", ""));
        assert_eq!(tidy("fe80::1", "", "", false), t("fe80::1", "", ""));
        assert_eq!(
            tidy("steam://connect/play.example.org:27017/", "", "", false),
            t("play.example.org", "27017", "")
        );
        assert_eq!(
            tidy("play.example.org", "27015", "", false),
            t("play.example.org", "27015", "")
        );
        // While typing, the port waits for the rest of its digits.
        assert_eq!(tidy("1.2.3.4:2", "", "", true), t("1.2.3.4:2", "", ""));
        let error = |port: &str| {
            NewServerDraft {
                host: "h".into(),
                port: port.into(),
                ..Default::default()
            }
            .error()
        };
        assert!(error("65535").is_none());
        assert!(error("0").is_some() && error("65536").is_some());
    }

    /// Typing "ip:port" in the host field keeps it there; a paste moves the port at once.
    #[test]
    fn new_server_host_paste_moves_port() {
        let ctx = egui::Context::default();
        let mut d = NewServerDraft::default();
        new_server_frame(&ctx, &mut d, vec![]);
        // Focus the host field: the first text field below the game dropdown.
        let found = (100..260).step_by(4).any(|y| {
            let pos = egui::pos2(FORM_LABEL + 60.0, y as f32);
            let click = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            new_server_frame(
                &ctx,
                &mut d,
                vec![egui::Event::PointerMoved(pos), click(true)],
            );
            new_server_frame(&ctx, &mut d, vec![click(false)]);
            new_server_frame(&ctx, &mut d, vec![egui::Event::Text("x".into())]);
            let hit = d.host == "x";
            d.list_open = false;
            hit
        });
        assert!(found, "host field not found");
        d.host.clear();
        for c in "1.2.3.4:2".chars() {
            new_server_frame(&ctx, &mut d, vec![egui::Event::Text(c.to_string())]);
        }
        assert_eq!((d.host.as_str(), d.port.as_str()), ("1.2.3.4:2", ""));
        new_server_frame(&ctx, &mut d, vec![egui::Event::Paste("7015 ".into())]);
        assert_eq!((d.host.as_str(), d.port.as_str()), ("1.2.3.4", "27015"));
    }

    #[test]
    fn voice_users_sort_inside_their_channel() {
        use openhlsw::query::{Channel, TreeRow, channel_tree};
        let user = |name: &str, channel, version: &str, secs| Player {
            name: name.into(),
            channel: Some(channel),
            duration: secs,
            details: if version.is_empty() {
                Vec::new()
            } else {
                vec![("Version".into(), version.into())]
            },
            ..Default::default()
        };
        let players = [
            user("a", 1, "3.10.1", 50.0),
            user("b", 2, "3.6.2", 10.0),
            user("c", 1, "3.9.0", 70.0),
            user("d", 1, "", 5.0),
        ];
        let ch = |id, name: &str| Channel {
            id,
            parent: 0,
            name: name.into(),
        };
        let channels = [ch(1, "One"), ch(2, "Two")];
        let names = |sort| -> Vec<String> {
            voice_rows(channel_tree(&channels, &players), &players, sort)
                .into_iter()
                .map(|(_, r)| match r {
                    TreeRow::Channel(i) => channels[i].name.clone(),
                    TreeRow::Player(i) => players[i].name.clone(),
                })
                .collect()
        };
        assert_eq!(names(("", true)), ["One", "a", "c", "d", "Two", "b"]);
        // Versions as numbers (3.9 before 3.10), users without one last either way.
        assert_eq!(names(("Version", true)), ["One", "c", "a", "d", "Two", "b"]);
        assert_eq!(
            names(("Version", false)),
            ["One", "a", "c", "d", "Two", "b"]
        );
        assert_eq!(names(("Time", false)), ["One", "c", "a", "d", "Two", "b"]);
        assert_eq!(voice_columns(&players), ["Name", "Time", "Version"]);
    }

    #[test]
    fn natural_cmp_orders_text_and_numbers() {
        use Ordering::*;
        assert_eq!(natural_cmp("alpha", "Beta"), Less);
        assert_eq!(natural_cmp("Zulu", "alpha"), Greater);
        assert_eq!(natural_cmp("Server 9", "Server 10"), Less);
        assert_eq!(natural_cmp("10.0.0.9:27015", "10.0.0.10:27015"), Less);
        assert_eq!(natural_cmp("2 / 16", "10 / 16"), Less);
        assert_eq!(natural_cmp("abc", "abcd"), Less);
        assert_eq!(natural_cmp("x", "x"), Equal);
        let mut v = ["b", "A", "c10", "c9", "a"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["A", "a", "b", "c9", "c10"]);
    }

    #[test]
    fn rule_cmp_sorts_values_numerically() {
        let r = |k: &str, v: &str| Rule {
            key: k.into(),
            value: v.into(),
        };
        let mut rules = [r("b", "10"), r("a", "1.5"), r("c", "1.25"), r("d", "x")];
        rules.sort_by(|a, b| rule_cmp(a, b, (2, true)));
        let keys: Vec<&str> = rules.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["c", "a", "b", "d"]);
        rules.sort_by(|a, b| rule_cmp(a, b, (1, false)));
        let keys: Vec<&str> = rules.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["d", "c", "b", "a"]);
    }

    #[test]
    fn band_rows_covers_the_touched_rows() {
        assert_eq!(band_rows(20.0, 5.0, 10.0, 5), Some((0, 2)));
        assert_eq!(band_rows(-30.0, 15.0, 10.0, 5), Some((0, 1)));
        assert_eq!(band_rows(35.0, 200.0, 10.0, 5), Some((3, 4)));
        assert_eq!(band_rows(55.0, 200.0, 10.0, 5), None);
        assert_eq!(band_rows(-20.0, -5.0, 10.0, 5), None);
        assert_eq!(band_rows(0.0, 5.0, 10.0, 0), None);
    }

    #[test]
    fn players_list_starts_with_number_column() {
        // An empty flag column before "#" came back before: the flag belongs to the name.
        let mut shown = crate::settings::ViewOptions::default().player_columns;
        assert_eq!(player_columns(&shown)[0].0, "#");
        // Settings of older versions still list "Country".
        shown.insert(0, "Country".into());
        assert_eq!(player_columns(&shown)[0].0, "#");
        assert!(PLAYER_COLUMNS.iter().all(|c| c.0 != "Country"));
    }

    #[test]
    fn player_cell_keys_compare_numbers_and_text() {
        assert!(CellKey::Num(2.0) < CellKey::Num(10.0));
        assert!(CellKey::Text("bob".into()) < CellKey::Text("Carl".into()));
        assert!(CellKey::Num(-1.0) < CellKey::Text(String::new()));
    }

    #[test]
    fn geo_requests_one_per_second_14_per_minute() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut sent = VecDeque::new();
        assert!(geo_request_allowed(&mut sent, t0));
        sent.push_back(t0);
        assert!(!geo_request_allowed(
            &mut sent,
            t0 + Duration::from_millis(500)
        ));
        for s in 1..14 {
            assert!(geo_request_allowed(&mut sent, at(s)));
            sent.push_back(at(s));
        }
        assert!(!geo_request_allowed(&mut sent, at(30))); // 14 in the last minute
        assert!(geo_request_allowed(&mut sent, at(60))); // the first one is a minute old
    }

    #[test]
    fn rule_values_are_not_expanded_again() {
        let rule = |k: &str| match k {
            "k" => Some("<RULE(k)>x"),
            "rate" => Some("25000"),
            _ => None,
        };
        let value = |k: &str| {
            let cvar = k.strip_prefix("RULE(")?.strip_suffix(')')?;
            Some(rule(cvar).unwrap_or_default().to_string())
        };
        let arg = expand_placeholders("+rate <RULE(rate)> <RULE(k)> <RULE(none)>", value);
        assert_eq!(arg, "+rate 25000 <RULE(k)>x ");
    }

    #[test]
    fn nested_placeholders_do_not_build_the_rcon_password() {
        let value = |k: &str| match k {
            "PASSWORD" => Some(String::new()),
            "RCONPASSWORD" => Some("secret".to_string()),
            _ => None,
        };
        let arg = expand_placeholders("+name <RCON<PASSWORD>PASSWORD> <a <RCONPASSWORD>", value);
        assert_eq!(arg, "+name <RCONPASSWORD> <a secret");
    }

    #[test]
    fn rcon_passwords_are_masked_in_log_lines() {
        assert_eq!(
            mask_rcon_password(
                r#"11/04/2026 - 05:49:02: Rcon: "rcon 1234 "s3cret" status" from "192.0.2.1:27005""#
                    .into()
            ),
            r#"11/04/2026 - 05:49:02: Rcon: "rcon 1234 "***" status" from "192.0.2.1:27005""#
        );
        let other = r#"11/04/2026 - 05:49:02: "Ann<2><STEAM_0:1:1><>" say "hi""#;
        assert_eq!(mask_rcon_password(other.into()), other);
    }

    #[test]
    fn log_file_date_takes_digits_only() {
        assert_eq!(log_file_date("11/04/2026 - 05:49:02: x"), "2026-11-04");
        for bad in [
            "AB/CD/D:\\a x",
            "11/04/..\\x",
            "11/04/\\\\h\\ x",
            "short",
            "ä1/04/2026",
        ] {
            assert_eq!(log_file_date(bad), "log", "{bad}");
        }
    }

    #[test]
    fn connect_commands_keep_the_address_in_one_argument() {
        assert_eq!(
            command_args(r#"ts3 "--server=%ip%" %port% %addr%"#, "h:1", "h;id", "1"),
            ["ts3", "--server=h;id", "1", "h:1"]
        );
    }

    #[test]
    fn status_line_without_room_for_a_name_does_not_panic() {
        assert!(parse_status_players("x '\n  '\n").is_empty());
    }

    #[test]
    fn typed_entries_are_saved_only_after_add() {
        let (notifier, _events) = Notifier::new(egui::Context::default());
        let added = Server::new(
            1,
            ServerAddress::parse("203.0.113.10:27015").unwrap(),
            &notifier,
        );
        let mut typed = Server::new(
            2,
            ServerAddress::parse("203.0.113.11:27015").unwrap(),
            &notifier,
        );
        typed.draft = true;
        assert!(!added.editable_draft());
        assert!(typed.editable_draft());
        let saved = OpenHlswApp::saved_servers(&[added, typed]);
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].address, "203.0.113.10:27015");
    }

    #[test]
    fn offline_servers_do_not_use_the_budget_of_their_address() {
        let (notifier, _events) = Notifier::new(egui::Context::default());
        let address = ServerAddress::parse("203.0.113.10:27015").unwrap();
        let mut s = Server::new(1, address, &notifier);
        // Not answered yet: shares the budget, so a long list does not start with a burst.
        assert!(s.shares_host_budget());
        s.state = QueryState::Online;
        assert!(s.shares_host_budget());
        s.state = QueryState::Offline("Port unreachable".into());
        assert!(!s.shares_host_budget());
    }

    #[test]
    fn host_budget_slows_down_after_icmp_errors() {
        let mut host = HostBudget {
            budget: 5.0,
            ..Default::default()
        };
        // Timeouts cost the retry but do not slow the address down (the server may be down).
        host.failed(false);
        assert_eq!((host.budget, host.factor), (4.0, 1.0));
        // ICMP errors halve the rate (down to 10 %) and pause until the budget recovers.
        host.failed(true);
        assert_eq!((host.budget, host.factor), (0.0, 0.5));
        for _ in 0..10 {
            host.failed(true);
        }
        assert!((host.factor - 0.1).abs() < 1e-6);
        // Answers let it recover; extra packets (challenge, retry) are charged.
        host.budget = 2.0;
        host.answered(2);
        assert_eq!(host.budget, 1.0);
        assert!((host.factor - 0.15).abs() < 1e-6);
    }

    /// What the items of the header menu (see [`reset_columns_menu`]) do.
    fn menu_request(ctx: &egui::Context, table: &str, what: &str, col: Option<usize>) {
        let key = egui::Id::unique((what, table));
        ctx.data_mut(|d| match col {
            Some(col) => d.insert_temp(key, col),
            None => d.insert_temp(key, true),
        });
    }

    /// Draws a list with two resizable columns, returns their widths.
    fn draw_table(ctx: &egui::Context, events: Vec<egui::Event>, reset: bool) -> Vec<f32> {
        let p = Theme::default().palette();
        let mut widths = Vec::new();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            styled_table(ui, "test")
                .column(Column::initial(100.0).at_least(20.0))
                .column(Column::remainder())
                .header(HEADER_HEIGHT, |mut h| {
                    for title in ["A", "B"] {
                        h.col(|ui| {
                            widths.push(ui.max_rect().width());
                            plain_header(ui, &p, title);
                            if reset {
                                // What "Reset column width" in the header menu does.
                                menu_request(ui.ctx(), "test", "reset_columns", None);
                            }
                        });
                    }
                })
                .body(|_| {});
        });
        out.textures_delta.clear();
        widths
    }

    /// The header separator of a clipped column sits on its resize handle (in the middle of
    /// the gap to the next column) and the header background covers that gap.
    #[test]
    fn header_separator_on_resize_handle() {
        let ctx = egui::Context::default();
        let p = Theme::default().palette();
        let mut edge = 0.0;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            styled_table(ui, "test_sep")
                .column(Column::initial(100.0).clip(true))
                .column(Column::remainder())
                .header(HEADER_HEIGHT, |mut h| {
                    h.col(|ui| {
                        edge = ui.max_rect().right() + ui.spacing().item_spacing.x / 2.0;
                        plain_header(ui, &p, "A");
                    });
                    h.col(|ui| {
                        plain_header(ui, &p, "B");
                    });
                })
                .body(|_| {});
        });
        out.textures_delta.clear();
        // Index of the last background covering the handle and of the separator on it.
        let (mut bg, mut sep) = (None, None);
        for (i, clipped) in out.shapes.iter().enumerate() {
            match &clipped.shape {
                egui::Shape::LineSegment { points, stroke }
                    if stroke.color == p.header_border
                        && points[0].x == edge
                        && points[1].x == edge =>
                {
                    sep = Some(i);
                }
                egui::Shape::Rect(r)
                    if r.fill == p.header_bg
                        && clipped.clip_rect.contains_rect(r.rect)
                        && r.rect.left() <= edge
                        && r.rect.right() >= edge =>
                {
                    bg = Some(i);
                }
                _ => {}
            }
        }
        let bg = bg.expect("header background leaves the gap empty");
        let sep = sep.expect("no separator on the resize handle");
        assert!(sep > bg, "separator painted over by the next header cell");
    }

    #[test]
    fn reset_column_width() {
        let ctx = egui::Context::default();
        let initial = draw_table(&ctx, vec![], false)[0];
        assert_eq!(initial, 100.0);
        drag_first_column(&ctx, initial);
        assert_eq!(draw_table(&ctx, vec![], false)[0], 180.0);

        draw_table(&ctx, vec![], true);
        assert_eq!(draw_table(&ctx, vec![], false)[0], initial);
    }

    /// Drags the separator after the first column of the "test" list 80 px to the right.
    fn drag_first_column(ctx: &egui::Context, initial: f32) {
        let mut pos = egui::pos2(ctx.content_rect().left() + initial + 3.0, 10.0);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        draw_table(ctx, vec![egui::Event::PointerMoved(pos)], false);
        draw_table(ctx, vec![button(pos, true)], false);
        for _ in 0..8 {
            pos.x += 10.0;
            draw_table(ctx, vec![egui::Event::PointerMoved(pos)], false);
        }
        draw_table(ctx, vec![button(pos, false)], false);
    }

    /// The column widths go into the settings and a new run (a fresh egui memory, as after
    /// an update) takes them from there.
    #[test]
    fn column_widths_over_a_restart() {
        let ctx = egui::Context::default();
        let initial = draw_table(&ctx, vec![], false)[0];
        drag_first_column(&ctx, initial);
        draw_table(&ctx, vec![], false);
        let current = current_column_widths(&ctx);
        let other = config::ColumnWidths::from([(
            "rules".to_owned(),
            BTreeMap::from([("0".to_owned(), 30.0)]),
        )]);
        let state = config::ListState {
            column_widths: merge_column_widths(&other, &current),
            ..Default::default()
        };
        // Lists not drawn keep their widths; the last column is not saved.
        assert_eq!(state.column_widths["rules"]["0"], 30.0);
        assert_eq!(
            state.column_widths["test"],
            BTreeMap::from([("0".to_owned(), 180.0)])
        );
        let json = serde_json::to_string(&state).unwrap();
        let state: config::ListState = serde_json::from_str(&json).unwrap();

        let ctx = egui::Context::default();
        load_column_widths(&ctx, state.column_widths);
        // Like "Reset column width", the table shows the width from the next frame on.
        draw_table(&ctx, vec![], false);
        assert_eq!(draw_table(&ctx, vec![], false)[0], 180.0);
        assert_eq!(draw_table(&ctx, vec![], false)[0], 180.0);
        // "Reset all column widths" still works.
        draw_table(&ctx, vec![], true);
        assert_eq!(draw_table(&ctx, vec![], false)[0], initial);
    }

    /// Draws the "keyed" list with the columns X (unless `hide_x`), A and B; returns the
    /// column widths.
    fn draw_keyed(ctx: &egui::Context, hide_x: bool) -> Vec<f32> {
        let p = Theme::default().palette();
        let titles: &[&str] = if hide_x {
            &["A", "B"]
        } else {
            &["X", "A", "B"]
        };
        let mut widths = Vec::new();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            let mut table = styled_table(ui, "keyed");
            for t in titles {
                let column = if *t == "B" {
                    Column::remainder()
                } else {
                    Column::initial(60.0).at_least(20.0)
                };
                table = table.keyed_column(*t, column);
            }
            table
                .header(HEADER_HEIGHT, |mut h| {
                    for t in titles {
                        h.col(|ui| {
                            widths.push(ui.max_rect().width());
                            plain_header(ui, &p, t);
                        });
                    }
                })
                .body(|_| {});
        });
        out.textures_delta.clear();
        widths
    }

    /// After a restart a column keeps its saved width when a column before it is hidden
    /// now, and the hidden column keeps its saved width too.
    #[test]
    fn column_widths_by_column_key() {
        let ctx = egui::Context::default();
        let saved = config::ColumnWidths::from([(
            "keyed".to_owned(),
            BTreeMap::from([("X".to_owned(), 70.0), ("A".to_owned(), 180.0)]),
        )]);
        load_column_widths(&ctx, saved.clone());
        draw_keyed(&ctx, true);
        assert_eq!(draw_keyed(&ctx, true)[0], 180.0);
        let current = current_column_widths(&ctx);
        assert_eq!(current["keyed"], BTreeMap::from([("A".to_owned(), 180.0)]));
        // X was not shown: it keeps its saved width.
        assert_eq!(merge_column_widths(&saved, &current), saved);
    }

    /// Draws a list with two narrow, clipped columns and one row of long texts; returns the
    /// column widths. `fit_all` does what "Fit all columns" in the header menu does.
    fn draw_long_rows(ctx: &egui::Context, fit_all: bool) -> Vec<f32> {
        if fit_all {
            menu_request(ctx, "test_fit", "fit_all_columns", None);
        }
        let p = Theme::default().palette();
        let mut widths = Vec::new();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            styled_table(ui, "test_fit")
                .column(Column::initial(40.0).at_least(20.0).clip(true))
                .column(Column::initial(40.0).at_least(20.0).clip(true))
                .column(Column::remainder())
                .header(HEADER_HEIGHT, |mut h| {
                    for title in ["A", "B", ""] {
                        h.col(|ui| {
                            widths.push(ui.max_rect().width());
                            plain_header(ui, &p, title);
                        });
                    }
                })
                .body(|body| {
                    body.rows(ROW_HEIGHT, 1, |mut row| {
                        for text in ["a rather long first value", "second"] {
                            row.col(|ui| {
                                ui.add(Label::new(text).wrap_mode(fit(ui)));
                            });
                        }
                        row.col(|_| {});
                    });
                });
        });
        out.textures_delta.clear();
        widths
    }

    #[test]
    fn fit_all_columns() {
        let ctx = egui::Context::default();
        assert_eq!(draw_long_rows(&ctx, false)[..2], [40.0, 40.0]);
        draw_long_rows(&ctx, true);
        let fitted = draw_long_rows(&ctx, false);
        let width = |text: &str| {
            ctx.fonts_mut(|f| {
                f.layout_no_wrap(
                    text.into(),
                    egui::FontId::proportional(14.0),
                    Color32::WHITE,
                )
                .size()
                .x
            })
        };
        // Every column as wide as its widest cell (here wider than its initial width).
        for (fitted, text) in fitted.iter().zip(["a rather long first value", "second"]) {
            assert!((fitted - width(text)).abs() < 2.0, "{fitted} vs {text:?}");
        }
        // The widths are kept afterwards.
        assert_eq!(draw_long_rows(&ctx, false), fitted);
    }

    #[test]
    fn fit_and_reset_one_column() {
        let ctx = egui::Context::default();
        let initial = draw_long_rows(&ctx, false);
        assert_eq!(initial[..2], [40.0, 40.0]);
        // "Fit column to content" on the second column: only that one changes.
        menu_request(&ctx, "test_fit", "autosize", Some(1));
        draw_long_rows(&ctx, false);
        let fitted = draw_long_rows(&ctx, false);
        assert_eq!(fitted[0], 40.0);
        assert!(fitted[1] > 40.0, "{fitted:?}");
        assert_eq!(draw_long_rows(&ctx, false), fitted);
        // Fit both, then "Reset column width" on the first: the second keeps its width.
        draw_long_rows(&ctx, true);
        let both = draw_long_rows(&ctx, false);
        assert!(both[0] > 40.0, "{both:?}");
        menu_request(&ctx, "test_fit", "reset_column", Some(0));
        draw_long_rows(&ctx, false);
        let reset = draw_long_rows(&ctx, false);
        assert_eq!(reset[..2], [40.0, both[1]]);
        // "Reset all column widths".
        menu_request(&ctx, "test_fit", "reset_columns", None);
        draw_long_rows(&ctx, false);
        assert_eq!(draw_long_rows(&ctx, false)[..2], initial[..2]);
    }

    #[test]
    fn status_line_is_one_line() {
        assert_eq!(status_line("Ready"), "Ready");
        assert_eq!(status_line("\nName: x\nMap: y\n"), "Name: x …");
        assert_eq!(status_line(""), "");
        let long = "a".repeat(STATUS_MAX_CHARS + 5);
        assert_eq!(status_line(&long).chars().count(), STATUS_MAX_CHARS + 2);
    }

    #[test]
    fn rcon_options_per_server() {
        // Old config: no per-server values, the old global ones are taken.
        let old: SavedServer = serde_json::from_str(r#"{"address":"203.0.113.10:27015"}"#).unwrap();
        assert_eq!(rcon_options(&old, false, false), (false, false, 30));
        assert_eq!(
            rcon_options(&old, true, true),
            (true, true, STATUS_INTERVAL_DEFAULT)
        );

        // Own values win; a hand-edited interval is clamped.
        let own: SavedServer = serde_json::from_str(
            r#"{"address":"203.0.113.10:27015","hide_rcon_password":false,"auto_update_status":true,"status_interval":1}"#,
        )
        .unwrap();
        assert_eq!(rcon_options(&own, true, false), (false, true, 5));
        let huge = SavedServer {
            status_interval: Some(u32::MAX),
            ..own
        };
        assert_eq!(rcon_options(&huge, true, false).2, 600);
    }

    #[test]
    fn change_level_uses_the_admin_plugin_only_when_asked_and_installed() {
        let (notifier, _events) = Notifier::new(egui::Context::default());
        let address = ServerAddress::parse("203.0.113.10:27015").unwrap();
        let mut s = Server::new(1, address, &notifier);
        assert_eq!(
            s.change_level_cmd(true, "dod_anzio"),
            "changelevel dod_anzio"
        );
        s.rules.push(Rule {
            key: "amxmodx_version".into(),
            value: "1.10.0".into(),
        });
        assert_eq!(
            s.change_level_cmd(false, "dod_anzio"),
            "changelevel dod_anzio"
        );
        assert_eq!(s.change_level_cmd(true, "dod_anzio"), "amx_map dod_anzio");
        s.rules[0].key = "sourcemod_version".into();
        assert_eq!(s.change_level_cmd(true, "de_dust2"), "sm_map de_dust2");
    }

    /// One frame of the "New server" form; returns the rect of the open game list.
    fn new_server_frame(
        ctx: &egui::Context,
        d: &mut NewServerDraft,
        events: Vec<egui::Event>,
    ) -> Option<egui::Rect> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 900.0),
            )),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| new_server_form(ui, d, None));
        });
        out.textures_delta.clear();
        ctx.memory(|m| {
            m.layer_ids()
                .filter(|l| l.order == egui::Order::Foreground)
                .filter_map(|l| m.area_rect(l.id))
                .next()
        })
    }

    /// Typing in the game search keeps the list open with the text, picks the first match,
    /// and the list keeps its height however few games match.
    #[test]
    fn game_search_keeps_list_and_size() {
        let ctx = egui::Context::default();
        let mut d = NewServerDraft::default();
        new_server_frame(&ctx, &mut d, vec![]);
        // Click down the column of the fields until the game dropdown (the first one) opens.
        let full = (20..120)
            .step_by(6)
            .find_map(|y| {
                let pos = egui::pos2(FORM_LABEL + 60.0, y as f32);
                let click = |pressed| egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                };
                new_server_frame(
                    &ctx,
                    &mut d,
                    vec![egui::Event::PointerMoved(pos), click(true)],
                );
                new_server_frame(&ctx, &mut d, vec![click(false)]);
                new_server_frame(&ctx, &mut d, vec![])
            })
            .expect("game list did not open");
        new_server_frame(&ctx, &mut d, vec![egui::Event::Text("bat".into())]);
        let few = new_server_frame(&ctx, &mut d, vec![]).expect("game list closed while typing");
        assert!(d.list_open);
        assert_eq!(d.search, "bat");
        assert_eq!(d.game.map(|g| g.name), Some("Battalion 1944"));
        new_server_frame(&ctx, &mut d, vec![egui::Event::Text("zzz".into())]);
        let none = new_server_frame(&ctx, &mut d, vec![]).expect("game list closed");
        assert_eq!(full.size(), few.size());
        assert_eq!(full.size(), none.size());
    }

    #[test]
    fn new_servers_hide_password_and_update_status() {
        // Added by hand: Server::new.
        let (notifier, _events) = Notifier::new(egui::Context::default());
        let address = ServerAddress::parse("203.0.113.10:27015").unwrap();
        let s = Server::new(1, address, &notifier);
        assert!(s.hide_password && s.auto_update_status && !s.save_password);
        assert_eq!(s.status_interval, STATUS_INTERVAL_DEFAULT);

        // Imported / LAN search: on even if the old global settings in the config are off.
        let new = SavedServer {
            address: "203.0.113.10:27015".into(),
            ..Default::default()
        };
        let (hide, auto) = rcon_fallback(false, false, false);
        assert_eq!(rcon_options(&new, hide, auto), (true, true, 30));

        // Loaded from an old config: the old global settings are kept.
        let (hide, auto) = rcon_fallback(true, false, false);
        assert_eq!(rcon_options(&new, hide, auto), (false, false, 30));
    }

    #[test]
    fn status_wait_defaults() {
        assert_eq!(STATUS_INTERVAL_DEFAULT, 30);
        assert_eq!(status_wait(30, false), 30);
        assert_eq!(status_wait(30, true), 60);
        assert_eq!(status_wait(120, true), 120);
    }

    #[test]
    fn migrate_defaults_shows_automatic_commands() {
        assert!(!Settings::default().console.hide_automatic);

        // Rev 0 config: old refresh default and "A" on.
        let mut st = Settings {
            defaults_revision: 0,
            refresh_interval: 0.2,
            ..Settings::default()
        };
        st.console.hide_automatic = true;
        migrate_defaults(&mut st);
        assert_eq!(st.defaults_revision, 2);
        assert_eq!(st.refresh_interval, 1.0);
        assert!(!st.console.hide_automatic);

        // Rev 1 config: only "A" is migrated.
        let mut st = Settings {
            defaults_revision: 1,
            refresh_interval: 0.4,
            ..Settings::default()
        };
        st.console.hide_automatic = true;
        migrate_defaults(&mut st);
        assert_eq!(st.refresh_interval, 0.4);
        assert!(!st.console.hide_automatic);

        // Current config: the user's choice is kept.
        let mut st = Settings::default();
        st.console.hide_automatic = true;
        migrate_defaults(&mut st);
        assert!(st.console.hide_automatic);
    }

    #[test]
    fn selection_click_ctrl_shift_arrows() {
        let order = ["a", "b", "c", "d"];
        let mut sel = Selection::default();
        let none = egui::Modifiers::NONE;
        sel.click("b", &order, none);
        sel.click("d", &order, egui::Modifiers::COMMAND);
        assert!(sel.contains("b") && sel.contains("d") && !sel.contains("c"));
        sel.click("a", &order, egui::Modifiers::SHIFT);
        assert_eq!(sel.keys.len(), 4); // range d..a
        sel.click("c", &order, none);
        assert_eq!(sel.step(&order, true, false), Some(3));
        assert!(sel.contains("d") && sel.keys.len() == 1);
        assert_eq!(sel.step(&order, false, true), Some(2));
        assert!(sel.contains("c") && sel.contains("d") && sel.keys.len() == 2);
        sel.right_click("d");
        assert_eq!(sel.keys.len(), 2); // keeps the marked group
        sel.right_click("a");
        assert!(sel.contains("a") && sel.keys.len() == 1);
    }

    #[test]
    fn right_click_keeps_the_selection() {
        use egui::text::{CCursor, CCursorRange};
        // Returns the selection after a right click into a field with "hello" marked.
        fn right_click(edit_menu: bool) -> Option<CCursorRange> {
            let ctx = egui::Context::default();
            let frame = |events: Vec<egui::Event>| {
                let mut field = None;
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400.0, 300.0),
                    )),
                    events,
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| {
                    let mut text = "hello world";
                    let r = ui.add(TextEdit::multiline(&mut text).id_salt("field"));
                    let r = if edit_menu { r.with_edit_menu() } else { r };
                    field = Some((r.id, r.rect.center()));
                });
                out.textures_delta.clear();
                field.unwrap()
            };
            let (id, pos) = frame(Vec::new());
            let hello = CCursorRange::two(CCursor::new(0), CCursor::new(5));
            let mut state = TextEdit::load_state(&ctx, id).unwrap_or_default();
            state.cursor.set_char_range(Some(hello));
            state.store(&ctx, id);
            ctx.memory_mut(|m| m.request_focus(id));
            frame(Vec::new());
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Secondary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            frame(vec![egui::Event::PointerMoved(pos), button(true)]);
            frame(vec![button(false)]);
            frame(Vec::new());
            TextEdit::load_state(&ctx, id).and_then(|s| s.cursor.char_range())
        }
        let hello = CCursorRange::two(CCursor::new(0), CCursor::new(5));
        // egui alone drops it (otherwise this test would prove nothing) ...
        assert_ne!(right_click(false), Some(hello));
        // ... the edit menu keeps it, so Copy copies the marked text.
        assert_eq!(right_click(true), Some(hello));
    }

    #[test]
    fn elapsed_counts_up() {
        let cases = [
            (0, "0s"),
            (42, "42s"),
            (60, "1m 00s"),
            (303, "5m 03s"),
            (3599, "59m 59s"),
            (3600, "1h 00m"),
            (11_220, "3h 07m"),
            (86_400, "1d 00h"),
            (374_400, "4d 08h"),
            (677 * 86_400 + 2 * 3600 + 59, "677d 02h"),
        ];
        for (secs, text) in cases {
            assert_eq!(elapsed_short(secs), text);
        }
    }

    #[test]
    fn full_counts_humans_only() {
        let (notifier, _events) = Notifier::new(egui::Context::default());
        let address = ServerAddress::parse("203.0.113.10:27015").unwrap();
        let mut s = Server::new(1, address, &notifier);
        assert!(!s.is_full());
        for (players, bots, max, full) in [(16, 0, 16, true), (16, 2, 16, false), (0, 0, 0, false)]
        {
            s.info = Some(ServerInfo {
                players,
                bots,
                max_players: max,
                ..Default::default()
            });
            assert_eq!(s.is_full(), full, "{players} ({bots} bots) / {max}");
        }
    }

    #[test]
    fn flags_and_columns_from_the_config_before_any_answer() {
        let (notifier, _events) = Notifier::new(egui::Context::default());
        // IPv6 documentation addresses: the IPv4 ones count as LAN. As written to disk by the last run: (a) IP online, (b) host name online, (c) host
        // name offline.
        let config: config::Config = serde_json::from_str(
            r#"{"servers": [
                {"address": "[2001:db8::10]:27015", "ping": 20,
                 "info": {"name": "A", "map": "de_dust2", "players": 3, "max_players": 16},
                 "rules": [{"key": "sourcemod_version", "value": "1.12"}]},
                {"address": "play.example.com:27015", "last_ip": "2001:db8::20", "ping": 30,
                 "info": {"name": "B", "map": "de_inferno", "players": 5, "max_players": 10}},
                {"address": "old.example.org:27016", "last_ip": "2001:db8::30",
                 "offline": "Timeout", "info": {"name": "C", "map": "de_nuke"}}
            ]}"#,
        )
        .unwrap();
        let raw: HashMap<String, GeoInfo> = serde_json::from_str(
            r#"{
                "2001:db8::10": {"country": "Germany", "country_code": "de", "city": "Berlin",
                    "isp": "Hoster A", "org": "", "asn": ""},
                "2001:db8::20": {"country": "France", "country_code": "fr", "city": "Paris",
                    "isp": "Hoster B", "org": "", "asn": ""},
                "2001:db8::30": {"country": "Austria", "country_code": "at", "city": "Wien",
                    "isp": "", "org": "Hoster C", "asn": ""}
            }"#,
        )
        .unwrap();
        let geo: HashMap<IpAddr, GeoInfo> = raw
            .into_iter()
            .map(|(k, v)| (k.parse().unwrap(), v))
            .collect();

        let servers: Vec<Server> = config
            .servers
            .iter()
            .enumerate()
            .map(|(i, saved)| {
                let address = ServerAddress::parse(&saved.address).unwrap();
                let mut s = Server::new(i as ServerId, address, &notifier);
                s.restore_last_known(saved);
                s
            })
            .collect();
        let shown: Vec<(String, String)> = servers
            .iter()
            .map(|s| {
                let g = location_in(&geo, s).flatten().unwrap();
                (g.country_code.clone(), g.provider().to_string())
            })
            .collect();
        assert_eq!(
            shown,
            [("de", "Hoster A"), ("fr", "Hoster B"), ("at", "Hoster C")]
                .map(|(c, p)| (c.to_string(), p.to_string()))
        );
        assert_eq!(servers[0].players_text(), "3 / 16");
        assert_eq!(servers[0].addons_short(), "SMod v1.12");
        assert_eq!(servers[1].ping_text(), "30");
        assert!(servers[2].is_offline());

        // The remembered IP is only for the display: nothing is resolved, the query budget,
        // RCON and the log still go by the host name until it resolves again.
        for s in &servers {
            assert_eq!(s.resolved, None);
        }
        assert_eq!(servers[1].host_key(), "play.example.com");
        assert_eq!(servers[2].host_key(), "old.example.org");

        // An answer replaces the remembered IP (new IP behind the host name), and it is saved.
        let mut s = Server::new(9, servers[1].address.clone(), &notifier);
        s.restore_last_known(&config.servers[1]);
        s.resolved = Some("[2001:db8::7]:27015".parse().unwrap());
        s.last_ip = s.resolved.map(|a| a.ip());
        assert!(location_in(&geo, &s).is_none()); // new IP: not in the cache yet
        assert_eq!(
            OpenHlswApp::saved_server(&s).last_ip,
            Some("2001:db8::7".parse().unwrap())
        );
        // A config without the field still loads; a server not seen yet keeps nothing.
        assert_eq!(
            OpenHlswApp::saved_server(&Server::new(10, s.address.clone(), &notifier)).last_ip,
            None
        );
    }

    #[test]
    fn last_known_info_survives_a_restart() {
        let (notifier, _events) = Notifier::new(egui::Context::default());
        let address = ServerAddress::parse("203.0.113.10:27015").unwrap();
        let mut s = Server::new(1, address.clone(), &notifier);
        s.info = Some(ServerInfo {
            name: "Test server".into(),
            map: "de_dust2".into(),
            players: 3,
            max_players: 16,
            ..Default::default()
        });
        s.state = QueryState::Offline("Timeout".into());
        s.push_ping(Some(20));
        let seen =
            jiff::Timestamp::now() - jiff::SignedDuration::from_secs(4 * 86_400 + 8 * 3600 + 5);
        s.last_seen = Some(seen.to_zoned_datetime(jiff::tz::TimeZone::system()));
        s.rules = vec![
            Rule {
                key: "sourcemod_version".into(),
                value: "1.12".into(),
            },
            Rule {
                key: "sv_cheats".into(),
                value: "0".into(),
            },
        ];
        let json = serde_json::to_string(&OpenHlswApp::saved_server(&s)).unwrap();
        let saved: SavedServer = serde_json::from_str(&json).unwrap();
        // Only the rules the columns need are kept.
        assert_eq!(saved.rules.as_ref().map(Vec::len), Some(1));

        let mut r = Server::new(2, address.clone(), &notifier);
        r.restore_last_known(&saved);
        assert_eq!(
            r.info.as_ref().map(|i| i.name.as_str()),
            Some("Test server")
        );
        assert_eq!(r.players_text(), "3 / 16");
        assert_eq!(r.addons_short(), "SMod v1.12");
        assert_eq!(r.ranking(), "None");
        assert_eq!(r.limits(), "None");
        assert_eq!(r.ping_text(), "Timeout (4d 08h)");
        assert_eq!(
            r.last_seen.as_ref().map(|t| t.timestamp().as_second()),
            Some(seen.as_second())
        );

        // Rules without any column rule still show "None" after the restart.
        s.rules = vec![Rule {
            key: "sv_cheats".into(),
            value: "0".into(),
        }];
        s.state = QueryState::Online;
        s.ping = Some(25);
        let saved = OpenHlswApp::saved_server(&s);
        let mut r = Server::new(3, address.clone(), &notifier);
        r.restore_last_known(&saved);
        assert_eq!(
            (r.addons_short(), r.state.clone(), r.ping),
            ("None".into(), QueryState::Unknown, Some(25))
        );

        // A config of an older version (no ping, offline, rules) still loads.
        let old: SavedServer = serde_json::from_str(
            r#"{"address": "203.0.113.10:27015", "last_seen": "2026-11-27T11:56:21+01:00"}"#,
        )
        .unwrap();
        let mut r = Server::new(4, address, &notifier);
        r.restore_last_known(&old);
        assert_eq!(
            (r.state.clone(), r.ping_text(), r.addons_short()),
            (QueryState::Unknown, String::new(), String::new())
        );
    }

    #[test]
    fn ranking_shows_hlstatsx_and_gamewe() {
        let (notifier, _events) = Notifier::new(egui::Context::default());
        let address = ServerAddress::parse("203.0.113.10:27015").unwrap();
        let mut s = Server::new(1, address.clone(), &notifier);
        let rule = |k: &str, v: &str| Rule {
            key: k.into(),
            value: v.into(),
        };
        s.rules = vec![rule("gamewe_plugin_version", "1.4.0")];
        assert_eq!(s.ranking(), "gameWE v1.4.0");
        s.rules.push(rule("hlxce_version", "1.7.0"));
        assert_eq!(s.ranking(), "HLstatsX:CE v1.7.0, gameWE v1.4.0");
        // The rule is saved with the server, so the column survives a restart.
        let saved = OpenHlswApp::saved_server(&s);
        let mut r = Server::new(2, address, &notifier);
        r.restore_last_known(&saved);
        assert_eq!(r.ranking(), "HLstatsX:CE v1.7.0, gameWE v1.4.0");
    }

    #[test]
    fn reads_last_seen_written_by_older_versions() {
        // Older versions saved "Last Seen" with chrono's to_rfc3339 (nanoseconds, offset).
        let t: jiff::Timestamp = "2026-11-27T11:56:21.123456789+01:00".parse().unwrap();
        let z = t.to_zoned_datetime(jiff::tz::TimeZone::fixed(jiff::tz::offset(1)));
        let saved = z.timestamp().display_with_offset(z.offset()).to_string();
        assert_eq!(saved, "2026-11-27T11:56:21.123456789+01:00");
        assert_eq!(saved.parse::<jiff::Timestamp>().unwrap(), t);
    }

    #[test]
    fn parses_chat() {
        let c = parse_chat_line(
            r#"10/18/2026 - 19:22:33: "B<o>b<2><STEAM_1:0:1><CT>" say_team "rush b""#,
        )
        .unwrap();
        assert_eq!(
            (
                c.time.strftime("%Y-%m-%d %H:%M:%S").to_string().as_str(),
                c.name.as_str(),
                c.team.as_str()
            ),
            ("2026-10-18 19:22:33", "B<o>b", "CT")
        );
        assert!(c.team_only);
        assert_eq!(c.text, "rush b");
        assert!(
            parse_chat_line(r#"10/18/2026 - 19:22:33: World triggered "Round_Start""#).is_none()
        );
        // rcon say: srcds and HLDS log it differently, both count as "Console".
        for line in [
            r#"10/18/2026 - 19:22:34: "Console<0><Console><Console>" say "hello all""#,
            r#"10/18/2026 - 19:22:34: Server say "hello all""#,
        ] {
            let c = parse_chat_line(line).unwrap();
            assert_eq!((c.name.as_str(), c.text.as_str()), ("Console", "hello all"));
        }
    }

    #[test]
    fn map_search_patterns() {
        // Plain text: part of the name, any case.
        assert!(map_matches("dust", "de_dust2"));
        assert!(map_matches("DUST", "de_dust2"));
        assert!(map_matches("", "de_dust2"));
        assert!(map_matches("  ", "de_dust2"));
        assert!(!map_matches("aztec", "de_dust2"));
        // `*` and `?`: the whole name must match.
        assert!(map_matches("de_*", "de_dust2"));
        assert!(!map_matches("de_*", "cs_office"));
        assert!(map_matches("*2", "de_dust2"));
        assert!(!map_matches("*2", "de_dust"));
        assert!(map_matches("*dust*", "de_dust2"));
        assert!(map_matches("cs_?ffice", "cs_office"));
        assert!(!map_matches("cs_?ffice", "cs_ffice"));
        assert!(map_matches("d*_d*t?", "de_dust2"));
        assert!(map_matches("*", "anything"));
        assert!(map_matches("**a**", "banana"));
        assert!(!map_matches("a*b", "aXbY"));
        assert!(map_matches("a*b*", "aXbY"));
        assert!(map_matches("*ü*", "de_Über"));
    }

    #[test]
    fn parses_bans_and_maps() {
        let bans = parse_ban_list(
            "ID filter list: 2 entries\n1 STEAM_1:0:123 : permanent\n2 STEAM_1:1:5 : 30.000 min\n",
            false,
        );
        assert_eq!(bans.len(), 2);
        assert_eq!(
            (bans[1].ident.as_str(), bans[1].duration.as_str()),
            ("STEAM_1:1:5", "30.000 min")
        );
        // HLDS pads the octets of banned IPs.
        let ips = parse_ban_list(
            "IP filter list: 2 entries\n1 203.  0.113. 52 : permanent\n2  10.  0.  0.  1 : 5.000 min\n",
            true,
        );
        assert_eq!(ips.len(), 2);
        assert_eq!(ips[0].ident, "203.0.113.52");
        assert_eq!(ips[1].ident, "10.0.0.1");
        // Current HLDS builds leave out the index.
        let ips = parse_ban_list(
            "IP filter list: 1 entries\n203.  0.113. 17 : permanent\n",
            true,
        );
        assert_eq!(ips.len(), 1);
        assert_eq!(ips[0].ident, "203.0.113.17");
        assert_eq!(ips[0].duration, "permanent");
        let maps = parse_map_list(
            "Dir:  maps/*.bsp\nPENDING:   (fs) de_dust2.bsp\nPENDING:   (fs) cs_office.bsp\n",
        );
        assert_eq!(maps, vec!["cs_office", "de_dust2"]);
    }

    #[test]
    fn parses_cycle_and_status() {
        assert_eq!(
            parse_map_cycle("Map Cycle:\nde_dust2\ncs_office\n\nUnknown command \"x\"\n"),
            vec!["de_dust2", "cs_office"]
        );
        let st = "# userid name uniqueid connected ping loss state rate adr\n#      2 \"Bob\" STEAM_1:0:1 01:00 30 0 active 80000 1.2.3.4:27005\n#  3 \"BOT Ali\" BOT active\n";
        assert_eq!(parse_status_userids(st), vec![2, 3]);
    }

    #[test]
    fn log_statistics() {
        let mut p = HashMap::new();
        let lines = [
            r#"10/18/2026 - 20:00:00: "Bob<2><STEAM_1:0:1><Unassigned>" joined team "CT""#,
            r#"10/18/2026 - 20:00:01: "Bob<2><STEAM_1:0:1><CT>" [1 2 3] attacked "Ann<3><STEAM_1:0:2><TERRORIST>" [4 5 6] with "ak47" (damage "27") (damage_armor "4") (health "73") (armor "96") (hitgroup "chest")"#,
            r#"10/18/2026 - 20:00:02: "Bob<2><STEAM_1:0:1><CT>" [1 2 3] killed "Ann<3><STEAM_1:0:2><TERRORIST>" [4 5 6] with "ak47""#,
            r#"10/18/2026 - 20:00:03: "Bob<2><STEAM_1:0:1><CT>" killed "Cid<4><STEAM_1:0:3><CT>" with "m4a1""#,
            r#"10/18/2026 - 20:00:04: "Ann<3><STEAM_1:0:2><TERRORIST>" committed suicide with "world""#,
        ];
        for l in lines {
            apply_log_stats(&mut p, l);
        }
        let bob = &p["Bob"];
        assert_eq!((bob.kills, bob.deaths, bob.teamkills), (2, 0, 1));
        assert_eq!((bob.damage_hp, bob.damage_armor), (27, 4));
        assert_eq!(bob.team, "CT");
        let ann = &p["Ann"];
        assert_eq!(
            (ann.deaths, ann.suicides, ann.health),
            (2, 1, Some((73, 96)))
        );
        apply_log_stats(
            &mut p,
            r#"10/18/2026 - 20:05:00: Started map "de_dust2" (CRC "1")"#,
        );
        assert!(p.is_empty());
    }

    #[test]
    fn parses_goldsrc_status() {
        let text = "#      name userid uniqueid frag time ping loss adr\n\
                    # 1 \"Bob\"   12 STEAM_0:1:42   7 12:34   48    0 198.51.100.10:27005\n\
                    # 2 \"bot\"   13 BOT            0 12:00    0    0\n2 users\n";
        let p = parse_status_players(text);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].userid, 12);
        assert_eq!(p[0].steam_id, "STEAM_0:1:42");
        assert_eq!(p[0].ping, "48");
        assert_eq!(p[0].port, Some(27005));
        assert_eq!(p[1].steam_id, "BOT");
        assert_eq!(parse_status_userids(text), vec![12, 13]);
    }

    #[test]
    fn parses_status_players() {
        let css = "hostname: x\n# userid name uniqueid connected ping loss state adr\n#      2 \"Bob \\\"the\\\" Builder\" STEAM_1:0:1234 05:23 45 0 active 1.2.3.4:27005\n#      3 \"BOT Ali\" BOT active\n";
        let p = parse_status_players(css);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].userid, 2);
        assert_eq!(p[0].steam_id, "STEAM_1:0:1234");
        assert_eq!(p[0].ping, "45");
        assert_eq!(p[0].ip, Some("1.2.3.4".parse().unwrap()));
        assert_eq!(p[1].steam_id, "BOT");
        let cs2 = "---------players--------\n  id     time ping loss      state   rate adr name\n65535 [NoChan]    0    0 challenging      0unknown ''\n    2    05:23   45    0     active 786432 5.6.7.8:27005 'Ann'\n";
        let p = parse_status_players(cs2);
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].name.as_str(), p[0].ping.as_str()), ("Ann", "45"));
        assert_eq!(p[0].ip, Some("5.6.7.8".parse().unwrap()));
    }

    #[test]
    fn translates_log_lines() {
        assert_eq!(
            translate_log(r#"10/18/2026 - 20:29:31: "Bob<2><STEAM_1:0:1><CT>" say "hi""#),
            "Bob: hi"
        );
        assert_eq!(
            translate_log(
                r#"10/18/2026 - 20:29:31: "Bob<2><STEAM_1:0:1><CT>" killed "Al<3><BOT><TERRORIST>" with "ak47""#
            ),
            "Bob killed Al with ak47"
        );
        assert_eq!(
            mask_password("rcon_password geheim now", None),
            "rcon_password ******** now"
        );
        assert_eq!(
            mask_password("pw is geheim", Some("geheim")),
            "pw is ********"
        );
    }

    #[test]
    fn log_stamp_parse_and_strip() {
        let at = |s: &str| jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M:%S", s).unwrap();
        let line = r#"10/29/2026 - 09:19:46: "Bob<2><STEAM_1:0:1><CT>" say "hi""#;
        let rest = r#""Bob<2><STEAM_1:0:1><CT>" say "hi""#;
        let stamp = at("2026-10-29 09:19:46");
        assert_eq!(parse_log_stamp(line), Some((stamp, rest)));
        assert_eq!(parse_log_stamp(&format!("L {line}")), Some((stamp, rest)));
        // same time (give or take a minute): the prefix goes
        assert_eq!(strip_log_stamp(line, at("2026-10-29 09:19:47")), rest);
        assert_eq!(strip_log_stamp(line, at("2026-10-29 09:20:40")), rest);
        // RCON answers carry log lines with "L " in front
        let answer = "L 10/29/2026 - 09:19:46: Log file closed.";
        assert_eq!(strip_log_stamp(answer, stamp), "Log file closed.");
        // server clock in another time zone: the prefix stays
        assert_eq!(strip_log_stamp(line, at("2026-10-29 15:19:46")), line);
        // no prefix, broken prefix, "L ..." that is no prefix: unchanged
        for other in [
            "Server cvars start",
            "13/29/2026 - 09:19:46: bad month",
            "10/29/2026 - 9:19:46: short hour",
            "10/29/2026 - 09:19:46 no colon",
            "10/29/2026 - 09:19:46:",
            "L ogging to file",
            "L 10/29/2026",
            "",
        ] {
            assert_eq!(parse_log_stamp(other), None, "{other}");
            assert_eq!(strip_log_stamp(other, stamp), other);
        }
    }

    #[test]
    fn parses_server_lists() {
        let l = parse_server_list_file(
            "# my servers\n1.2.3.4:27015 Clan server\nsteam://connect/5.6.7.8:27016\n\na:1, b:2\n",
        );
        let addrs: Vec<&str> = l.iter().map(|s| s.address.as_str()).collect();
        assert_eq!(addrs, ["1.2.3.4:27015", "5.6.7.8:27016", "a:1", "b:2"]);
        assert_eq!(l[0].comment, "Clan server");
    }

    #[test]
    fn completes_commands() {
        let (text, _) = autocomplete("chang", &[]);
        assert_eq!(text.as_deref(), Some("changelevel "));
        let (text, cands) = autocomplete("mp_w", &[]);
        assert_eq!(text, None); // mp_warmup_end / mp_winlimit share only "mp_w"
        assert!(cands.len() >= 2);
    }

    #[test]
    fn console_layouts_fill_the_window() {
        let rect = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(900.0, 600.0));
        for layout in ConsoleLayout::ALL {
            let areas = layout.areas();
            assert!((1..=4).contains(&areas.len()), "{layout:?}");
            let rects: Vec<_> = areas
                .iter()
                .map(|a| layout_area_rect(rect, *a, 0.0))
                .collect();
            // No gaps and no overlaps: the areas add up to the window.
            let sum: f32 = rects.iter().map(|r| r.area()).sum();
            assert!((sum - rect.area()).abs() < 1.0, "{layout:?}");
            for (i, a) in rects.iter().enumerate() {
                assert!(rect.expand(0.01).contains_rect(*a), "{layout:?}");
                for b in &rects[i + 1..] {
                    assert!(a.intersect(*b).area() < 0.01, "{layout:?}");
                }
            }
            // With a gap the areas stay apart.
            let gapped: Vec<_> = areas
                .iter()
                .map(|a| layout_area_rect(rect, *a, 6.0))
                .collect();
            for (i, a) in gapped.iter().enumerate() {
                for b in &gapped[i + 1..] {
                    assert!(!a.intersects(*b), "{layout:?}");
                }
            }
        }
    }

    #[test]
    fn console_window_split_stays_sane() {
        let rect = |h: f32| egui::Rect::from_min_size(egui::pos2(6.0, 6.0), egui::vec2(500.0, h));
        for h in [0.0, 1.0, 5.0, 7.0, 8.0, 50.0, 300.0, 4000.0, -20.0] {
            for split in [
                0.0,
                0.2,
                0.75,
                0.9,
                1.0,
                -3.0,
                50.0,
                f32::NAN,
                f32::INFINITY,
            ] {
                let (console, divider, chat) = split_console_window(rect(h), split);
                for r in [console, divider, chat] {
                    assert!(
                        r.min.y.is_finite() && r.max.y.is_finite(),
                        "h {h} split {split}"
                    );
                    assert!(r.height() >= 0.0, "h {h} split {split}: {r:?}");
                }
                assert_eq!(console.max.y, divider.min.y);
                assert_eq!(divider.max.y, chat.min.y);
            }
        }
        // 3/4 console by default, the divider in between.
        let (console, divider, chat) = split_console_window(rect(407.0), 0.75);
        assert_eq!(
            (console.height(), divider.height(), chat.height()),
            (300.0, 7.0, 100.0)
        );
        // Dragging is limited to 20–90 %, also beyond the window edges.
        assert_eq!(split_from_pointer(rect(407.0), -1000.0), 0.2);
        assert_eq!(split_from_pointer(rect(407.0), 1000.0), 0.9);
        assert_eq!(split_from_pointer(rect(3.0), 2.0), 0.75);
        assert_eq!(clamp_console_split(f32::NAN), 0.75);
    }

    /// "? → License" lists every crate of Cargo.lock: run
    /// `python3 tools/gen-dependency-licenses.py` after changing dependencies.
    #[test]
    fn dependency_list_is_current() {
        let lock = include_str!("../Cargo.lock");
        let mut locked: Vec<String> = lock
            .split("[[package]]")
            .skip(1)
            .filter_map(|p| {
                let field = |k: &str| {
                    p.lines()
                        .find_map(|l| l.strip_prefix(k)?.strip_prefix(" = \""))
                        .map(|v| v.trim_end_matches('"').to_string())
                };
                let (name, version) = (field("name")?, field("version")?);
                (name != "openhlsw").then(|| format!("{name} {version}"))
            })
            .collect();
        let mut listed: Vec<String> = DEPENDENCIES_TABLE
            .lines()
            .skip(1)
            .map(|l| l.split('\t').take(2).collect::<Vec<_>>().join(" "))
            .collect();
        locked.sort();
        listed.sort();
        assert_eq!(listed, locked, "run tools/gen-dependency-licenses.py");
    }
}
