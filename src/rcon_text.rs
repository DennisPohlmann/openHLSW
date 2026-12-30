//! Parsing of RCON answers shared by the GUI and the console tool: ban lists (`listid`,
//! `listip`), map lists (`maps *`), players (`status`), the stock maps of the common games and
//! the map search.

use std::net::{IpAddr, SocketAddr};

#[derive(Clone, Debug)]
pub struct BanEntry {
    pub is_ip: bool,
    pub ident: String,
    pub duration: String,
}

/// `listid` / `listip` output: "1 STEAM_1:0:123 : permanent" / "2 1.2.3.4 : 30.000 min",
/// current HLDS builds without the index: "203.  0.113. 17 : permanent".
pub fn parse_ban_list(text: &str, is_ip: bool) -> Vec<BanEntry> {
    text.lines()
        .filter_map(|line| {
            let (left, duration) = line.trim().split_once(" : ")?;
            let left = left.trim();
            // Older HLDS builds put an index in front, current ones do not.
            let rest = match left.split_once(char::is_whitespace) {
                Some((index, rest)) if index.parse::<u32>().is_ok() => rest,
                _ => left,
            };
            // HLDS pads each octet of an IP to three characters ("193. 24.211.152"), so the
            // address may contain spaces: join everything before " : ".
            let ident: String = rest.split_whitespace().collect();
            if ident.is_empty() {
                return None;
            }
            Some(BanEntry {
                is_ip,
                ident,
                duration: duration.trim().to_string(),
            })
        })
        .collect()
}

/// Maps that ship with the game. srcds' `maps *` skips maps packed in VPK files, so the
/// default maps would be missing from Change Level without this list.
pub fn stock_maps(app_id: u32, folder: &str) -> &'static [&'static str] {
    match (app_id, folder.to_ascii_lowercase().as_str()) {
        (240, _) => &[
            "cs_assault",
            "cs_compound",
            "cs_havana",
            "cs_italy",
            "cs_militia",
            "cs_office",
            "de_aztec",
            "de_cbble",
            "de_chateau",
            "de_dust",
            "de_dust2",
            "de_inferno",
            "de_nuke",
            "de_piranesi",
            "de_port",
            "de_prodigy",
            "de_tides",
            "de_train",
        ],
        (730, _) => &[
            "ar_baggage",
            "ar_pool_day",
            "ar_shoots",
            "cs_italy",
            "cs_office",
            "de_ancient",
            "de_anubis",
            "de_dust2",
            "de_inferno",
            "de_mirage",
            "de_nuke",
            "de_overpass",
            "de_train",
            "de_vertigo",
        ],
        (300, _) => &[
            "dod_anzio",
            "dod_argentan",
            "dod_avalanche",
            "dod_colmar",
            "dod_donner",
            "dod_flash",
            "dod_jagd",
            "dod_kalt",
            "dod_palermo",
        ],
        (320, _) => &[
            "dm_lockdown",
            "dm_overwatch",
            "dm_powerhouse",
            "dm_resistance",
            "dm_runoff",
            "dm_steamlab",
            "dm_underpass",
            "halls3",
        ],
        (440, _) => &[
            "cp_badlands",
            "cp_dustbowl",
            "cp_granary",
            "cp_gorge",
            "cp_gravelpit",
            "cp_process_final",
            "cp_well",
            "ctf_2fort",
            "ctf_doublecross",
            "ctf_turbine",
            "koth_harvest_final",
            "koth_viaduct",
            "pl_badwater",
            "pl_goldrush",
            "pl_upward",
            "plr_hightower",
        ],
        (_, "cstrike" | "czero") => &[
            "as_oilrig",
            "cs_747",
            "cs_assault",
            "cs_backalley",
            "cs_estate",
            "cs_havana",
            "cs_italy",
            "cs_militia",
            "cs_office",
            "cs_siege",
            "de_airstrip",
            "de_aztec",
            "de_cbble",
            "de_chateau",
            "de_dust",
            "de_dust2",
            "de_inferno",
            "de_nuke",
            "de_piranesi",
            "de_prodigy",
            "de_storm",
            "de_survivor",
            "de_torn",
            "de_train",
            "de_vertigo",
        ],
        _ => &[],
    }
}

/// `maps *` output: every token ending in ".bsp" (any case: srcds prints the real file
/// name, say "de_Foo.BSP"), without path and extension. Current Counter-Strike: Source
/// builds print the name without extension after the source tag:
/// `PENDING:   (fs) de_dust2`.
pub fn parse_map_list(text: &str) -> Vec<String> {
    let mut maps: Vec<String> = Vec::new();
    // Control characters too: a NUL or escape next to a name is invisible in the console
    // but would hide the map here.
    for line in text.split(|c: char| c == '\n' || (c.is_control() && c != '\t')) {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let bsp = tokens.iter().filter_map(|t| {
            let (name, ext) = t.split_at_checked(t.len().checked_sub(4)?)?;
            ext.eq_ignore_ascii_case(".bsp").then_some(name)
        });
        let before = maps.len();
        maps.extend(bsp.map(|t| t.rsplit(['/', '\\']).next().unwrap_or(t).to_string()));
        // "(fs) name": the last token after a source tag in brackets, without extension.
        if maps.len() == before
            && let [.., tag, name] = tokens[..]
            && tag.starts_with('(')
            && tag.ends_with(')')
            && !name.contains('.')
        {
            maps.push(name.rsplit(['/', '\\']).next().unwrap_or(name).to_string());
        }
    }
    maps.retain(|m| !m.is_empty() && !m.contains(['*', '?']));
    maps.sort_by_key(|m| m.to_lowercase());
    maps.dedup();
    maps
}

/// Map search of the Change Level tab, case insensitive. Plain text finds maps containing
/// it; with `*` (any number of characters) or `?` (exactly one) the whole name must match,
/// like a file pattern: `de_*`, `*_2`, `cs_?ffice`.
pub fn map_matches(pattern: &str, name: &str) -> bool {
    let pattern = pattern.trim().to_lowercase();
    let name = name.to_lowercase();
    if !pattern.contains(['*', '?']) {
        return name.contains(&pattern);
    }
    let (pat, txt): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    let (mut pi, mut ti) = (0, 0);
    // Position after the last `*` and the text position it is matched up to.
    let mut star: Option<(usize, usize)> = None;
    while ti < txt.len() {
        match pat.get(pi) {
            Some('*') => {
                star = Some((pi + 1, ti));
                pi += 1;
            }
            Some(&c) if c == '?' || c == txt[ti] => {
                pi += 1;
                ti += 1;
            }
            _ => match star {
                // Let the last `*` take one more character and try again.
                Some((after, at)) => {
                    pi = after;
                    ti = at + 1;
                    star = Some((after, at + 1));
                }
                None => return false,
            },
        }
    }
    pat[pi..].iter().all(|&c| c == '*')
}

/// One player line of RCON `status`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StatusPlayer {
    pub userid: u32,
    pub name: String,
    pub steam_id: String,
    pub connected: String,
    pub ping: String,
    pub loss: String,
    pub state: String,
    pub ip: Option<IpAddr>,
    pub port: Option<u16>,
    /// Server slot (CS:GO / HLDS `status`).
    pub slot: Option<u32>,
    /// Network rate (CS:GO / CS2 `status`).
    pub rate: String,
}

/// Players from RCON `status`. Handles the Source formats
/// `#  2 "Name" STEAM_1:0:1 01:00 30 0 active 1.2.3.4:27005`,
/// `# 2 1 "Name" [U:1:2] 01:00 30 0 active 196608 1.2.3.4:27005` (CS:GO) and
/// CS2's `  2   01:00  30  0  active 786432 1.2.3.4:27005 'Name'`.
pub fn parse_status_players(text: &str) -> Vec<StatusPlayer> {
    let parse_ip = |t: &str| -> Option<IpAddr> {
        t.parse::<SocketAddr>()
            .ok()
            .map(|a| a.ip())
            .or_else(|| t.parse().ok())
    };
    let parse_port = |t: &str| t.parse::<SocketAddr>().ok().map(|a| a.port());
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix('#') {
            // Source / CS:GO
            let (Some(first), Some(last)) = (rest.find('"'), rest.rfind('"')) else {
                continue;
            };
            if last <= first {
                continue;
            }
            let Some(userid) = rest[..first]
                .split_whitespace()
                .next()
                .and_then(|t| t.parse().ok())
            else {
                continue;
            };
            let name = rest[first + 1..last].to_string();
            let t: Vec<&str> = rest[last + 1..].split_whitespace().collect();
            // GoldSrc: # slot "name" userid uniqueid frag time ping loss adr
            if let Some(uid) = t.first().and_then(|x| x.parse::<u32>().ok())
                && t.len() >= 2
            {
                let get = |i: usize| t.get(i).copied().unwrap_or_default().to_string();
                out.push(StatusPlayer {
                    userid: uid,
                    name,
                    steam_id: get(1),
                    connected: get(3),
                    ping: get(4),
                    loss: get(5),
                    state: String::new(),
                    ip: t.get(6).and_then(|a| parse_ip(a)),
                    port: t.get(6).and_then(|a| parse_port(a)),
                    slot: rest[..first]
                        .split_whitespace()
                        .next()
                        .and_then(|x| x.parse().ok()),
                    rate: String::new(),
                });
                continue;
            }
            let steam_id = t.first().copied().unwrap_or_default().to_string();
            let mut p = StatusPlayer {
                userid,
                name,
                steam_id,
                connected: String::new(),
                ping: String::new(),
                loss: String::new(),
                state: String::new(),
                ip: None,
                port: None,
                slot: rest[..first]
                    .split_whitespace()
                    .nth(1)
                    .and_then(|t| t.parse().ok()),
                rate: String::new(),
            };
            if t.len() >= 5 {
                p.connected = t[1].to_string();
                p.ping = t[2].to_string();
                p.loss = t[3].to_string();
                p.state = t[4].to_string();
                p.ip = t.last().and_then(|a| parse_ip(a));
                p.port = t.last().and_then(|a| parse_port(a));
                if t.len() >= 7 {
                    p.rate = t[5].to_string(); // CS:GO: ... state rate adr
                }
            } else if t.len() >= 2 {
                p.state = t[t.len() - 1].to_string(); // bots: "BOT active"
            }
            out.push(p);
        } else if trimmed.ends_with('\'') && trimmed.contains(" '") {
            // CS2: id time ping loss state rate adr 'name'
            let start = trimmed.find(" '").unwrap_or(0);
            // A line like "x '" has no room for a name: skip it, never panic.
            let Some(name) = trimmed.get(start + 2..trimmed.len() - 1) else {
                continue;
            };
            let name = name.to_string();
            let t: Vec<&str> = trimmed[..start].split_whitespace().collect();
            let Some(userid) = t.first().and_then(|x| x.parse::<u32>().ok()) else {
                continue;
            };
            if userid == 65535 || t.len() < 5 {
                continue; // "[NoChan]" placeholder line
            }
            out.push(StatusPlayer {
                userid,
                name,
                steam_id: String::new(),
                connected: t[1].to_string(),
                ping: t[2].to_string(),
                loss: t[3].to_string(),
                state: t[4].to_string(),
                ip: t.last().and_then(|a| parse_ip(a)),
                port: t.last().and_then(|a| parse_port(a)),
                slot: Some(userid),
                rate: t.get(5).map(|r| r.to_string()).unwrap_or_default(),
            });
        }
    }
    out
}

/// The player list from `status`, for servers whose A2S_PLAYER answer is empty although
/// players are on (Counter-Strike 2). `status` has no score.
pub fn players_from_status(status: &[StatusPlayer]) -> Vec<crate::a2s::Player> {
    status
        .iter()
        .enumerate()
        .map(|(i, p)| crate::a2s::Player {
            index: u32::try_from(i + 1).unwrap_or(u32::MAX),
            name: p.name.clone(),
            duration: parse_connected(&p.connected),
            ping: p.ping.parse().ok(),
            bot: p.steam_id == "BOT",
            ..Default::default()
        })
        .collect()
}

/// `status` connection time ("05:23" or "1:05:23") in seconds; 0 for anything else.
fn parse_connected(time: &str) -> f32 {
    time.split(':')
        .try_fold(0u32, |acc, part| Some(acc * 60 + part.parse::<u32>().ok()?))
        .map_or(0.0, |s| s as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_list_keeps_every_bsp() {
        // CS:S answer with a newly uploaded map whose extension is upper case.
        let text = "-------------\nDir:  maps/*.bsp\nPENDING:   (fs) de_dust2.bsp\r\n\
                    PENDING:   (fs) de_NewMap.BSP\nPENDING:   (fs) cs_office.bsp\n\
                    PENDING:   (fs) de_x.bsp.bz2\n\0PENDING:   (fs) de_late.bsp\0\x1b[0m\n";
        assert_eq!(
            parse_map_list(text),
            vec!["cs_office", "de_dust2", "de_late", "de_NewMap"]
        );
        assert!(parse_map_list("é.bs bsp .bsp").is_empty());
        // Counter-Strike: Source today: names without extension after the source tag.
        let text = "-------------\nPENDING:   (fs) de_rats_kitchen_2027_b1\n\
                    PENDING:   (fs) cs_office\r\nPENDING:   (fs) de_x.bsp.bz2\n(fs) a_rats_2021\n";
        assert_eq!(
            parse_map_list(text),
            vec!["a_rats_2021", "cs_office", "de_rats_kitchen_2027_b1"]
        );
    }

    #[test]
    fn cs2_players_from_status() {
        let text = "---------players--------\n  id     time ping loss      state   rate adr name\n65535 [NoChan]    0    0 challenging      0unknown ''\n    2    05:23   45    0     active 786432 5.6.7.8:27005 'Ann'\n    3  1:00:01   12    0     active 786432 5.6.7.9:27005 'Bob'\n";
        let p = players_from_status(&parse_status_players(text));
        assert_eq!(p.len(), 2);
        assert_eq!(
            (p[0].index, p[0].name.as_str(), p[0].ping),
            (1, "Ann", Some(45))
        );
        assert_eq!(p[0].duration, 323.0);
        assert_eq!(p[1].duration, 3601.0);
        assert_eq!(parse_connected("BOT"), 0.0);
    }
}
