//! TeamSpeak 2 (TCP query port 51234: `sel <port>`, `si`, `pl`, `cl`) and TeamSpeak 3
//! (ServerQuery, TCP port 10011: `use port=<port>`, `serverinfo`, `clientlist -country -times -away -voice -info`,
//! `channellist`). The channel list (`cl`, `channellist`) is only asked for when
//! `channels` is set (the details of this server are shown), in the same connection.
//! The address holds the voice port; the query port is the usual one unless the address
//! names it (`ip:voiceport:queryport`).

use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use super::{Channel, Status, count, meta, rules_from};
use crate::a2s::{Player, QueryError, QueryMeta, ServerInfo, environment_from};

// --------------------------------------------------------------------------
// TeamSpeak 2
// --------------------------------------------------------------------------

pub fn query_ts2(
    addr: SocketAddr,
    voice_port: u16,
    channels: bool,
    timeout: Duration,
) -> Result<(Status, QueryMeta), QueryError> {
    let start = Instant::now();
    let mut s = super::tcp_connect(addr, timeout)?;
    let mut buf = Vec::new();
    let sel = ts2_command(&mut s, &mut buf, &format!("sel {voice_port}"))?;
    if !sel.contains("[TS]") && !sel.trim().is_empty() {
        return Err(QueryError::Protocol("TeamSpeak 2: no [TS] greeting".into()));
    }
    let rtt = start.elapsed();
    let si = ts2_command(&mut s, &mut buf, "si")?;
    let pl = ts2_command(&mut s, &mut buf, "pl").unwrap_or_default();
    let cl = if channels {
        ts2_command(&mut s, &mut buf, "cl").unwrap_or_default()
    } else {
        String::new()
    };
    let _ = super::tcp_send(&mut s, b"quit\n");
    Ok((parse_ts2(&si, &pl, &cl), meta(rtt)))
}

/// Sends a command; the answer ends with "OK" (or "ERROR…").
fn ts2_command(s: &mut TcpStream, buf: &mut Vec<u8>, cmd: &str) -> Result<String, QueryError> {
    super::tcp_send(s, format!("{cmd}\n").as_bytes())?;
    let raw = super::tcp_read_until(s, buf, |b| {
        let text = String::from_utf8_lossy(b);
        if let Some(p) = text.find("\r\nOK\r\n") {
            return Some(p + 6);
        }
        if text.starts_with("OK\r\n") {
            return Some(4);
        }
        text.find("ERROR")
            .and_then(|p| text[p..].find("\r\n").map(|e| p + e + 2))
    })?;
    let text = super::latin1(&raw);
    if let Some(e) = text.find("ERROR") {
        return Err(QueryError::Protocol(format!(
            "TeamSpeak 2: {}",
            text[e..].trim()
        )));
    }
    Ok(text
        .trim_end_matches("\r\nOK\r\n")
        .trim_end_matches("OK\r\n")
        .to_string())
}

/// Tab separated table with a header line (`pl`, `cl`): one name → value lookup per row.
fn ts2_table(text: &str) -> Vec<Vec<(String, String)>> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let fields: Vec<&str> = lines.next().unwrap_or_default().split('\t').collect();
    lines
        .map(|l| {
            fields
                .iter()
                .zip(l.split('\t'))
                .map(|(f, v)| (f.to_string(), v.trim_matches('"').to_string()))
                .collect()
        })
        .collect()
}

fn ts2_get<'a>(row: &'a [(String, String)], name: &str) -> &'a str {
    row.iter()
        .find(|(k, _)| k == name)
        .map_or("", |(_, v)| v.as_str())
}

pub fn parse_ts2(si: &str, pl: &str, cl: &str) -> Status {
    let pairs: Vec<(String, String)> = si
        .lines()
        .filter_map(|l| {
            let (k, v) = l.trim().split_once('=')?;
            Some((k.to_string(), v.to_string()))
        })
        .collect();
    let get = |k: &str| {
        pairs
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    let players: Vec<Player> = ts2_table(pl)
        .iter()
        .enumerate()
        .map(|(i, row)| Player {
            index: count(i),
            name: ts2_get(row, "nick").to_string(),
            ping: ts2_get(row, "ping").parse().ok(),
            duration: ts2_get(row, "logintime").parse().unwrap_or(0.0),
            channel: ts2_get(row, "c_id").parse().ok(),
            details: ts2_get(row, "idletime")
                .parse::<u64>()
                .ok()
                .filter(|&s| s >= 60)
                .map(|s| super::detail("Idle", &super::hms(s)))
                .into_iter()
                .collect(),
            ..Default::default()
        })
        .collect();
    // Top-level channels have parent -1.
    let channels = ts2_table(cl)
        .iter()
        .filter_map(|row| {
            Some(Channel {
                id: ts2_get(row, "id").parse().ok()?,
                parent: ts2_get(row, "parent").parse().unwrap_or(0),
                name: ts2_get(row, "name").to_string(),
            })
        })
        .collect();
    let info = ServerInfo {
        name: get("server_name"),
        game: "TeamSpeak 2".into(),
        players: count(
            get("server_currentusers")
                .parse::<u32>()
                .unwrap_or(players.len() as u32),
        ),
        max_players: count(get("server_maxusers").parse::<u32>().unwrap_or(0)),
        passworded: get("server_password") == "1",
        version: get("server_version"),
        environment: environment_from(&get("server_platform")),
        server_type: b'd',
        ..Default::default()
    };
    Status {
        info,
        players,
        rules: rules_from(pairs),
        channels,
    }
}

// --------------------------------------------------------------------------
// TeamSpeak 3
// --------------------------------------------------------------------------

pub fn query_ts3(
    addr: SocketAddr,
    voice_port: u16,
    channels: bool,
    timeout: Duration,
) -> Result<(Status, QueryMeta), QueryError> {
    let start = Instant::now();
    let mut s = super::tcp_connect(addr, timeout)?;
    let mut buf = Vec::new();
    // Greeting: "TS3\n\r" plus a welcome line.
    let greeting = super::tcp_read_until(&mut s, &mut buf, |b| {
        let text = String::from_utf8_lossy(b);
        let first = text.find("\n\r")?;
        if !text.starts_with("TS3") {
            return Some(first + 2);
        }
        let second = text[first + 2..].find("\n\r")?;
        Some(first + 2 + second + 2)
    })?;
    ts3_greeting(&String::from_utf8_lossy(&greeting))?;
    ts3_command(&mut s, &mut buf, &format!("use port={voice_port}"))?;
    let rtt = start.elapsed();
    let info = ts3_command(&mut s, &mut buf, "serverinfo")?;
    // More switches, not more commands: ServerQuery's flood protection counts commands.
    let clients = ts3_command(
        &mut s,
        &mut buf,
        "clientlist -country -times -away -voice -info",
    )
    .unwrap_or_default();
    let list = if channels {
        ts3_command(&mut s, &mut buf, "channellist").unwrap_or_default()
    } else {
        String::new()
    };
    let _ = super::tcp_send(&mut s, b"quit\n");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    Ok((parse_ts3(&info, &clients, &list, now), meta(rtt)))
}

/// A banned IP gets `error id=3329 msg=connection\sfailed,\syou\sare\sbanned …` instead of
/// the greeting, and the server closes the connection: say so instead of "Connection closed".
fn ts3_greeting(text: &str) -> Result<(), QueryError> {
    if text.starts_with("TS3") {
        return Ok(());
    }
    let fields = ts3_fields(text.trim());
    let field = |k: &str| {
        fields
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.clone())
    };
    let msg = match (field("msg"), field("extra_msg")) {
        (Some(m), Some(x)) => format!("{m} ({x})"),
        (Some(m), None) => m,
        _ => "no TS3 greeting".into(),
    };
    Err(QueryError::Protocol(format!("TeamSpeak 3: {msg}")))
}

/// Sends a command and returns the data before the `error id=0 msg=ok` line.
fn ts3_command(s: &mut TcpStream, buf: &mut Vec<u8>, cmd: &str) -> Result<String, QueryError> {
    super::tcp_send(s, format!("{cmd}\n").as_bytes())?;
    let raw = super::tcp_read_until(s, buf, |b| {
        let text = String::from_utf8_lossy(b);
        let e = text.find("error id=")?;
        text[e..].find("\n\r").map(|end| e + end + 2)
    })?;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let e = text.find("error id=").unwrap_or(text.len());
    let error = &text[e..];
    if !error.starts_with("error id=0 ") {
        let msg = ts3_fields(error.trim())
            .into_iter()
            .find(|(k, _)| k == "msg")
            .map(|(_, v)| v)
            .unwrap_or_else(|| error.trim().to_string());
        return Err(QueryError::Protocol(format!("TeamSpeak 3: {msg}")));
    }
    Ok(text[..e].trim().to_string())
}

/// `key=value key2=value2` with ServerQuery escapes.
fn ts3_fields(text: &str) -> Vec<(String, String)> {
    text.split(' ')
        .filter(|f| !f.is_empty())
        .map(|f| {
            let (k, v) = f.split_once('=').unwrap_or((f, ""));
            (k.to_string(), ts3_unescape(v))
        })
        .collect()
}

fn ts3_unescape(v: &str) -> String {
    let mut out = String::new();
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('p') => out.push('|'),
            Some('/') => out.push('/'),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => {}
            Some(o) => out.push(o),
            None => {}
        }
    }
    out
}

/// `now`: Unix time, for how long the users are online (`client_lastconnected`).
pub fn parse_ts3(serverinfo: &str, clientlist: &str, channellist: &str, now: u64) -> Status {
    let pairs = ts3_fields(serverinfo);
    let get = |k: &str| {
        pairs
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    // Query clients (client_type=1) are no players.
    let players: Vec<Player> = clientlist
        .split('|')
        .map(ts3_fields)
        .filter(|f| f.iter().any(|(k, v)| k == "client_type" && v == "0"))
        .enumerate()
        .map(|(i, f)| Player {
            index: count(i),
            name: ts3_get(&f, "client_nickname").to_string(),
            channel: ts3_get(&f, "cid").parse().ok(),
            country: country_code(ts3_get(&f, "client_country")),
            duration: ts3_get(&f, "client_lastconnected")
                .parse::<u64>()
                .ok()
                .filter(|&t| t > 0)
                .map_or(0.0, |t| now.saturating_sub(t) as f32),
            details: ts3_details(&f),
            ..Default::default()
        })
        .collect();
    let channels: Vec<Channel> = channellist
        .split('|')
        .map(ts3_fields)
        .filter_map(|f| {
            let parent = ts3_get(&f, "pid").parse().unwrap_or(0);
            let name = ts3_get(&f, "channel_name");
            // Top-level spacers: shown like in the TeamSpeak client, without their tag.
            let name = if parent == 0 {
                spacer_text(name).unwrap_or(name)
            } else {
                name
            };
            Some(Channel {
                id: ts3_get(&f, "cid").parse().ok()?,
                parent,
                name: name.to_string(),
            })
        })
        .collect();
    let num = |k: &str| get(k).parse::<u32>().unwrap_or(0);
    let platform = get("virtualserver_platform");
    let info = ServerInfo {
        name: get("virtualserver_name"),
        game: "TeamSpeak 3".into(),
        players: count(
            num("virtualserver_clientsonline")
                .saturating_sub(num("virtualserver_queryclientsonline")),
        ),
        max_players: count(num("virtualserver_maxclients")),
        passworded: get("virtualserver_flag_password") == "1",
        version: get("virtualserver_version"),
        environment: environment_from(&platform),
        server_type: b'd',
        ..Default::default()
    };
    Status {
        info,
        players,
        rules: rules_from(pairs),
        channels,
    }
}

/// The text after a TeamSpeak spacer tag (`[spacer…]`, `[cspacer…]`, `[lspacer…]`,
/// `[rspacer…]` or `[*spacer…]` at the start), `None` for other names.
fn spacer_text(name: &str) -> Option<&str> {
    let (tag, text) = name.strip_prefix('[')?.split_once(']')?;
    let tag = tag.strip_prefix(['c', 'l', 'r', '*']).unwrap_or(tag);
    tag.starts_with("spacer").then_some(text.trim_start())
}

/// What `clientlist -times -away -voice -info` tells about a user (no IP, no unique id).
fn ts3_details(f: &[(String, String)]) -> Vec<(String, String)> {
    let get = |k: &str| ts3_get(f, k);
    let on = |k: &str| get(k) == "1";
    let mut d = Vec::new();
    if on("client_away") {
        d.push(super::detail("Away", get("client_away_message")));
    }
    if let Ok(ms) = get("client_idle_time").parse::<u64>()
        && ms >= 60_000
    {
        d.push(super::detail("Idle", &super::hms(ms / 1000)));
    }
    for (key, label) in [
        ("client_flag_talking", "Talking"),
        ("client_input_muted", "Microphone muted"),
        ("client_output_muted", "Sound muted"),
        ("client_is_recording", "Recording"),
        ("client_is_channel_commander", "Channel commander"),
        ("client_is_priority_speaker", "Priority speaker"),
    ] {
        if on(key) {
            d.push(super::detail(label, ""));
        }
    }
    // Hardware off: the user has no microphone / no sound device switched on.
    if get("client_input_hardware") == "0" {
        d.push(super::detail("No microphone", ""));
    }
    if get("client_output_hardware") == "0" {
        d.push(super::detail("No sound device", ""));
    }
    let platform = get("client_platform");
    if !platform.is_empty() {
        d.push(super::detail("Platform", platform));
    }
    // "3.6.2 [Build: 1695203293]": the build number says nothing to people.
    let version = get("client_version");
    let version = version.split(" [").next().unwrap_or(version);
    if !version.is_empty() {
        d.push(super::detail("Version", version));
    }
    d
}

/// Two letters, else nothing (an empty `client_country` means the server does not know).
fn country_code(v: &str) -> String {
    if v.len() == 2 && v.bytes().all(|b| b.is_ascii_alphabetic()) {
        v.to_ascii_lowercase()
    } else {
        String::new()
    }
}

fn ts3_get<'a>(fields: &'a [(String, String)], key: &str) -> &'a str {
    fields
        .iter()
        .find(|(k, _)| k == key)
        .map_or("", |(_, v)| v.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ts2() {
        let si = "server_name=My TS2\r\nserver_platform=Linux\r\nserver_currentusers=2\r\nserver_maxusers=50\r\nserver_password=0";
        let pl = "p_id\tc_id\tping\tlogintime\tidletime\tnick\r\n1\t1\t40\t300\t90\t\"Alice\"\r\n2\t1\t55\t20\t5\t\"Bob\"";
        let cl = "id\tcodec\tparent\torder\tmaxusers\tname\tflags\tpassword\ttopic\r\n1\t1\t-1\t0\t0\t\"Lobby\"\tR\t0\t\"\"\r\n2\t1\t1\t0\t0\t\"Games\"\tR\t0\t\"\"";
        let s = parse_ts2(si, pl, cl);
        assert_eq!(s.players[1].channel, Some(1));
        assert_eq!(
            s.players[0].details,
            [("Idle".to_string(), "00:01:30".to_string())]
        );
        assert!(s.players[1].details.is_empty());
        assert_eq!(
            s.channels[1],
            Channel {
                id: 2,
                parent: 1,
                name: "Games".into()
            }
        );
        assert_eq!(s.channels[0].parent, 0);
        assert!(parse_ts2(si, pl, "").channels.is_empty());
        assert_eq!(
            (s.info.name.as_str(), s.info.players, s.info.max_players),
            ("My TS2", 2, 50)
        );
        assert_eq!(
            (s.players[1].name.as_str(), s.players[1].ping),
            ("Bob", Some(55))
        );
    }

    #[test]
    fn ts3_ban_is_reported() {
        let ban = "error id=3329 msg=connection\\sfailed,\\syou\\sare\\sbanned extra_msg=you\\smay\\sretry\\sin\\s541\\sseconds\n\r";
        let e = ts3_greeting(ban).unwrap_err().to_string();
        assert!(
            e.contains("you are banned (you may retry in 541 seconds)"),
            "{e}"
        );
        assert!(ts3_greeting("TS3\n\rWelcome").is_ok());
    }

    #[test]
    fn parses_ts3() {
        let info = "virtualserver_name=My\\sTS3 virtualserver_maxclients=32 virtualserver_clientsonline=3 virtualserver_queryclientsonline=1 virtualserver_platform=Linux virtualserver_flag_password=1";
        let cl = "clid=1 cid=1 client_database_id=1 client_nickname=Alice client_type=0 client_country=DE client_away=1 client_away_message=bin\\sgleich\\szurück client_idle_time=125000 client_lastconnected=1000 client_input_muted=1 client_output_muted=0 client_input_hardware=1 client_output_hardware=1 client_flag_talking=0 client_platform=Windows client_version=3.6.2\\s[Build:\\s1695203293]|clid=2 cid=1 client_database_id=2 client_nickname=serveradmin client_type=1|clid=3 cid=2 client_database_id=3 client_nickname=Bob\\pX client_type=0";
        let ch = "cid=1 pid=0 channel_order=0 channel_name=Default\\sChannel total_clients=2|cid=2 pid=1 channel_order=0 channel_name=AFK total_clients=1";
        let s = parse_ts3(info, cl, ch, 0);
        assert_eq!(s.players[1].channel, Some(2));
        assert_eq!(
            (s.players[0].country.as_str(), s.players[1].country.as_str()),
            ("de", "")
        );
        assert_eq!(country_code("<b>"), "");
        let alice = &parse_ts3(info, cl, ch, 1060).players[0];
        assert_eq!(alice.duration, 60.0);
        let d = |l: &str, v: &str| (l.to_string(), v.to_string());
        assert_eq!(
            alice.details,
            [
                d("Away", "bin gleich zurück"),
                d("Idle", "00:02:05"),
                d("Microphone muted", ""),
                d("Platform", "Windows"),
                d("Version", "3.6.2"),
            ]
        );
        // Bob sends none of the extra fields: no details, no time.
        assert!(s.players[1].details.is_empty());
        assert_eq!(s.players[1].duration, 0.0);
        assert_eq!(
            (s.channels[0].name.as_str(), s.channels[1].parent),
            ("Default Channel", 1)
        );
        assert!(parse_ts3(info, cl, "", 0).channels.is_empty());
        assert_eq!(
            (s.info.name.as_str(), s.info.players, s.info.max_players),
            ("My TS3", 2, 32)
        );
        assert!(s.info.passworded);
        let big = parse_ts3("virtualserver_maxclients=4096", "", "", 0);
        assert_eq!(big.info.max_players, 4096);
        assert_eq!(s.players.len(), 2);
        assert_eq!(s.players[1].name, "Bob|X");
    }

    #[test]
    fn shows_ts3_spacers_without_their_tag() {
        let info = "virtualserver_name=S";
        let cl = "clid=1 cid=4 client_nickname=Alice client_type=0";
        let ch = concat!(
            "cid=1 pid=0 channel_name=[spacer]\\s═══\\sWELCOME\\s═══",
            "|cid=2 pid=0 channel_name=[cspacer0]---",
            "|cid=3 pid=0 channel_name=[*spacer1]x|cid=6 pid=3 channel_name=Sub",
            "|cid=4 pid=0 channel_name=[rspacer]Busy",
            "|cid=5 pid=0 channel_name=Lobby",
            "|cid=7 pid=5 channel_name=[spacer]Nested"
        );
        let names: Vec<String> = parse_ts3(info, cl, ch, 0)
            .channels
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert_eq!(
            names,
            [
                "═══ WELCOME ═══",
                "---",
                "x",
                "Sub",
                "Busy",
                "Lobby",
                "[spacer]Nested"
            ]
        );
        assert_eq!(spacer_text("[Spacer Room"), None);
        assert_eq!(spacer_text("Room [spacer]"), None);
    }
}
