//! Servers that answer over HTTP with JSON: TShock (Terraria REST API, port 7878), Eco
//! (web server, game port + 1), Stationeers (public server list of the game), and over
//! HTTPS the public server lists of Factorio and BeamMP.

use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::{Status, count, meta, rules_from};
use crate::a2s::{Player, QueryError, QueryMeta, ServerInfo};

/// Plain HTTP/1.0 GET; returns the body of a 200 answer.
pub(crate) fn get(
    addr: SocketAddr,
    host: &str,
    path: &str,
    timeout: Duration,
) -> Result<Vec<u8>, QueryError> {
    let mut s = super::tcp_connect(addr, timeout)?;
    let req = format!(
        "GET {path} HTTP/1.0\r\nHost: {host}\r\nAccept: application/json, */*\r\nUser-Agent: openHLSW\r\nConnection: close\r\n\r\n"
    );
    super::tcp_send(&mut s, req.as_bytes())?;
    let deadline = Instant::now() + timeout;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16384];
    loop {
        use std::io::Read;
        if Instant::now() > deadline || buf.len() > 8 << 20 {
            break;
        }
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                crate::stats::add_received(n + 40);
                buf.extend_from_slice(&chunk[..n]);
            }
            Err(e) if buf.is_empty() => return Err(e.into()),
            Err(_) => break,
        }
    }
    let end = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| QueryError::Protocol("HTTP: no answer".into()))?;
    let head = String::from_utf8_lossy(&buf[..end]);
    let code = head.split_whitespace().nth(1).unwrap_or_default();
    if code != "200" {
        return Err(QueryError::Protocol(format!("HTTP {code}")));
    }
    Ok(buf[end + 4..].to_vec())
}

/// `curl` without a console window on Windows (openHLSW has no TLS library of its own;
/// Windows 10 and later, macOS and Linux distributions ship curl).
pub fn curl() -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new("curl");
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// HTTPS GET through `curl`; returns the body of a 2xx answer (at most `max_bytes`).
fn https_get(url: &str, timeout: Duration, max_bytes: u64) -> Result<Vec<u8>, QueryError> {
    let secs = format!("{:.1}", timeout.as_secs_f32().max(1.0));
    let out = curl()
        .args([
            "--silent",
            "--fail",
            "--proto",
            "=https",
            "--max-time",
            &secs,
            "--max-filesize",
            &max_bytes.to_string(),
            "--user-agent",
            concat!("openHLSW/", env!("CARGO_PKG_VERSION")),
            url,
        ])
        .output()
        .map_err(|e| QueryError::Protocol(format!("curl: {e}")))?;
    if !out.status.success() {
        return Err(QueryError::Protocol(format!("HTTPS: curl {}", out.status)));
    }
    crate::stats::add_received(out.stdout.len());
    Ok(out.stdout)
}

fn json(body: &[u8]) -> Result<Value, QueryError> {
    serde_json::from_slice(body).map_err(|e| QueryError::Protocol(format!("JSON: {e}")))
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn num(v: &Value) -> u32 {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .unwrap_or(0) as u32
}

/// Removes `<color=…>` style markup (Eco descriptions).
fn strip_tags(s: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in s.chars() {
        match c {
            '<' => depth += 1,
            '>' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out.trim().to_string()
}

// --- TShock -----------------------------------------------------------------

pub fn query_tshock(
    addr: SocketAddr,
    host: &str,
    timeout: Duration,
) -> Result<(Status, QueryMeta), QueryError> {
    let start = Instant::now();
    let body = get(
        addr,
        host,
        "/v2/server/status?players=true&rules=true",
        timeout,
    )?;
    parse_tshock(&json(&body)?).map(|s| (s, meta(start.elapsed())))
}

pub fn parse_tshock(v: &Value) -> Result<Status, QueryError> {
    if text(&v["status"]) != "200" {
        return Err(QueryError::Protocol(format!(
            "TShock: status {}",
            text(&v["status"])
        )));
    }
    let players = v["players"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(i, p)| Player {
            index: count(i),
            name: text(&p["nickname"]),
            team: text(&p["team"]),
            ..Default::default()
        })
        .collect::<Vec<_>>();
    let rules = v["rules"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), text(v)))
        .collect::<Vec<_>>();
    Ok(Status {
        info: ServerInfo {
            name: text(&v["name"]),
            map: text(&v["world"]),
            game: "Terraria".into(),
            folder: "terraria".into(),
            version: text(&v["serverversion"]),
            players: count(num(&v["playercount"])),
            max_players: count(num(&v["maxplayers"])),
            passworded: v["serverpassword"].as_bool().unwrap_or(false),
            game_port: v["port"].as_u64().and_then(|p| u16::try_from(p).ok()),
            server_type: b'd',
            ..Default::default()
        },
        players,
        rules: rules_from(rules),
        ..Default::default()
    })
}

// --- Eco ----------------------------------------------------------------------

pub fn query_eco(
    addr: SocketAddr,
    host: &str,
    timeout: Duration,
) -> Result<(Status, QueryMeta), QueryError> {
    let start = Instant::now();
    let body = match get(addr, host, "/info", timeout) {
        Ok(b) => b,
        Err(_) => get(addr, host, "/frontpage", timeout)?,
    };
    let v = json(&body)?;
    parse_eco(&v).map(|s| (s, meta(start.elapsed())))
}

pub fn parse_eco(v: &Value) -> Result<Status, QueryError> {
    // `/frontpage` wraps the info in "Info".
    let i = if v.get("Info").is_some() {
        &v["Info"]
    } else {
        v
    };
    if !i.is_object() {
        return Err(QueryError::Protocol("Eco: bad answer".into()));
    }
    let name = strip_tags(&text(&i["Description"]));
    let rules = i
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, v)| !v.is_array() && !v.is_object())
        .map(|(k, v)| (k.to_ascii_lowercase(), text(v)))
        .collect::<Vec<_>>();
    Ok(Status {
        info: ServerInfo {
            name,
            game: "Eco".into(),
            folder: "eco".into(),
            version: text(&i["Version"]),
            players: count(num(&i["OnlinePlayers"])),
            max_players: count(num(&i["TotalPlayers"])),
            passworded: i["HasPassword"].as_bool().unwrap_or(false),
            game_port: i["GamePort"].as_u64().and_then(|p| u16::try_from(p).ok()),
            server_type: b'd',
            ..Default::default()
        },
        players: Vec::new(),
        rules: rules_from(rules),
        ..Default::default()
    })
}

// --- Stationeers ----------------------------------------------------------------

/// Server list of the game ("meta server"), as used by GameQ.
const STATIONEERS_LIST: (&str, u16) = ("40.82.200.175", 8081);

pub fn query_stationeers(
    ip: std::net::IpAddr,
    port: u16,
    timeout: Duration,
) -> Result<(Status, QueryMeta), QueryError> {
    let start = Instant::now();
    let list = STATIONEERS_LIST
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| QueryError::Protocol("Stationeers: no server list".into()))?;
    let body = get(list, STATIONEERS_LIST.0, "/list", timeout)?;
    parse_stationeers(&json(&body)?, &ip.to_string(), port).map(|s| (s, meta(start.elapsed())))
}

pub fn parse_stationeers(v: &Value, ip: &str, port: u16) -> Result<Status, QueryError> {
    let entry = v["GameSessions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| text(&s["Address"]) == ip && num(&s["Port"]) == u32::from(port))
        .ok_or_else(|| {
            QueryError::Protocol("Stationeers: server is not in the server list".into())
        })?;
    Ok(Status {
        info: ServerInfo {
            name: text(&entry["Name"]),
            map: text(&entry["MapName"]),
            game: "Stationeers".into(),
            folder: "stationeers".into(),
            version: text(&entry["Version"]),
            players: count(num(&entry["Players"])),
            max_players: count(num(&entry["MaxPlayers"])),
            passworded: entry["Password"]
                .as_bool()
                .unwrap_or(num(&entry["Password"]) != 0),
            server_type: b'd',
            ..Default::default()
        },
        players: Vec::new(),
        rules: rules_from([
            ("uptime".to_string(), text(&entry["UpTime"])),
            ("type".to_string(), text(&entry["Type"])),
        ]),
        ..Default::default()
    })
}

// --- Factorio -------------------------------------------------------------------

/// Looks the server up in Factorio's public server list (matchmaking), like GameQ.
/// Servers that are not public cannot be found.
pub fn query_factorio(
    ip: IpAddr,
    port: u16,
    timeout: Duration,
) -> Result<(Status, QueryMeta), QueryError> {
    let start = Instant::now();
    let host = match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    };
    let url = format!("https://multiplayer.factorio.com/get-game-details/{host}:{port}");
    // A server missing from the list is a 404: curl fails (a missing curl stays its error).
    let body =
        https_get(&url, timeout.max(Duration::from_secs(3)), 1 << 20).map_err(|e| match e {
            QueryError::Protocol(m) if m.starts_with("HTTPS") => {
                QueryError::Protocol("Factorio: server is not in the public server list".into())
            }
            e => e,
        })?;
    parse_factorio(&json(&body)?).map(|s| (s, meta(start.elapsed())))
}

pub fn parse_factorio(v: &Value) -> Result<Status, QueryError> {
    if !v["name"].is_string() {
        return Err(QueryError::Protocol("Factorio: bad answer".into()));
    }
    let players = v["players"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(i, p)| Player {
            index: count(i),
            name: text(p),
            ..Default::default()
        })
        .collect::<Vec<_>>();
    let ver = &v["application_version"];
    let version = match (ver["game_version"].as_str(), ver["build_version"].as_u64()) {
        (Some(g), Some(b)) => format!("{g}.{b}"),
        (Some(g), None) => g.to_string(),
        _ => String::new(),
    };
    let tags = v["tags"]
        .as_array()
        .into_iter()
        .flatten()
        .map(text)
        .collect::<Vec<_>>()
        .join(", ");
    Ok(Status {
        info: ServerInfo {
            name: text(&v["name"]),
            game: "Factorio".into(),
            folder: "factorio".into(),
            version,
            players: count(players.len()),
            max_players: count(num(&v["max_players"])),
            passworded: v["has_password"].as_bool().unwrap_or(false),
            server_type: b'd',
            ..Default::default()
        },
        players,
        rules: rules_from([
            ("description".to_string(), text(&v["description"])),
            ("tags".to_string(), tags),
            (
                "game_time_elapsed".to_string(),
                text(&v["game_time_elapsed"]),
            ),
        ]),
        ..Default::default()
    })
}

// --- BeamMP -----------------------------------------------------------------------

/// The whole public server list of BeamMP (some MB): fetched at most once a minute for
/// all BeamMP servers together.
static BEAMMP_LIST: Mutex<Option<(Instant, Arc<Value>)>> = Mutex::new(None);

pub fn query_beammp(
    ip: IpAddr,
    port: u16,
    timeout: Duration,
) -> Result<(Status, QueryMeta), QueryError> {
    let start = Instant::now();
    // Held while fetching, so parallel queries wait for one download.
    let mut cached = BEAMMP_LIST.lock().unwrap_or_else(|e| e.into_inner());
    let list = match &*cached {
        Some((at, list)) if at.elapsed() < Duration::from_secs(60) => list.clone(),
        _ => {
            let body = https_get(
                "https://backend.beammp.com/servers-info",
                timeout.max(Duration::from_secs(10)),
                32 << 20,
            )?;
            let list = Arc::new(json(&body)?);
            *cached = Some((Instant::now(), list.clone()));
            list
        }
    };
    drop(cached);
    parse_beammp(&list, &ip.to_string(), port).map(|s| (s, meta(start.elapsed())))
}

pub fn parse_beammp(v: &Value, ip: &str, port: u16) -> Result<Status, QueryError> {
    let entry = v
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| text(&s["ip"]) == ip && num(&s["port"]) == u32::from(port))
        .ok_or_else(|| QueryError::Protocol("BeamMP: server is not in the server list".into()))?;
    let players = text(&entry["playerslist"])
        .split(';')
        .filter(|n| !n.is_empty())
        .enumerate()
        .map(|(i, n)| Player {
            index: count(i),
            name: n.to_string(),
            ..Default::default()
        })
        .collect::<Vec<_>>();
    let map = text(&entry["map"]);
    // "/levels/west_coast_usa/info.json" → "west_coast_usa"
    let map = map
        .strip_prefix("/levels/")
        .and_then(|m| m.split('/').next())
        .map_or(map.clone(), str::to_string);
    Ok(Status {
        info: ServerInfo {
            name: text(&entry["sname"]),
            map,
            game: "BeamMP".into(),
            folder: "beammp".into(),
            version: text(&entry["version"]),
            players: count(num(&entry["players"]).max(players.len() as u32)),
            max_players: count(num(&entry["maxplayers"])),
            passworded: entry["password"].as_bool().unwrap_or(false),
            server_type: b'd',
            ..Default::default()
        },
        players,
        rules: rules_from([
            ("description".to_string(), text(&entry["sdesc"])),
            ("tags".to_string(), text(&entry["tags"])),
            ("location".to_string(), text(&entry["location"])),
            ("modstotal".to_string(), text(&entry["modstotal"])),
        ]),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_json_answers() {
        let v: Value = serde_json::from_str(r#"{"status":"200","name":"Terra","port":7777,"playercount":1,"maxplayers":8,"world":"Isle","serverversion":"v1.4","serverpassword":false,"players":[{"nickname":"Alice","team":0}],"rules":{"AutoSave":true}}"#).unwrap();
        let s = parse_tshock(&v).unwrap();
        assert_eq!(
            (s.info.name.as_str(), s.info.map.as_str(), s.info.players),
            ("Terra", "Isle", 1)
        );
        assert_eq!(
            (s.players[0].name.as_str(), s.rules[0].value.as_str()),
            ("Alice", "true")
        );

        let v: Value = serde_json::from_str(r#"{"Info":{"Description":"<color=green>Eco</color> Srv","OnlinePlayers":2,"TotalPlayers":30,"HasPassword":true,"Version":"0.9"}}"#).unwrap();
        let s = parse_eco(&v).unwrap();
        assert_eq!(
            (s.info.name.as_str(), s.info.players, s.info.passworded),
            ("Eco Srv", 2, true)
        );

        let v: Value = serde_json::from_str(r#"{"GameSessions":[{"Name":"Moon","Address":"192.0.2.5","Port":27500,"Players":2,"MaxPlayers":10,"MapName":"Moon","Password":false}]}"#).unwrap();
        let s = parse_stationeers(&v, "192.0.2.5", 27500).unwrap();
        assert_eq!((s.info.name.as_str(), s.info.max_players), ("Moon", 10));
        assert_eq!(strip_tags("<b>x</b> y"), "x y");

        let v: Value = serde_json::from_str(r#"{"name":"Factory","max_players":8,"has_password":false,"players":["Alice","Bob"],"application_version":{"game_version":"2.1.24","build_version":87808},"tags":["coop"]}"#).unwrap();
        let s = parse_factorio(&v).unwrap();
        assert_eq!(
            (s.info.name.as_str(), s.info.players, s.info.max_players),
            ("Factory", 2, 8)
        );
        assert_eq!(
            (s.info.version.as_str(), s.players[1].name.as_str()),
            ("2.1.24.87808", "Bob")
        );
        assert!(parse_factorio(&serde_json::json!({"message":"x"})).is_err());

        let v: Value = serde_json::from_str(r#"[{"ip":"192.0.2.9","port":"30814","sname":"Other"},{"ip":"192.0.2.9","port":30855,"sname":"Coast","map":"/levels/west_coast_usa/info.json","players":"2","maxplayers":16,"playerslist":"Alice;Bob;","password":true,"version":"3.9.3"}]"#).unwrap();
        let s = parse_beammp(&v, "192.0.2.9", 30855).unwrap();
        assert_eq!(
            (s.info.name.as_str(), s.info.map.as_str(), s.info.players),
            ("Coast", "west_coast_usa", 2)
        );
        assert!(s.info.passworded && s.players[1].name == "Bob");
        assert!(parse_beammp(&v, "192.0.2.9", 1).is_err());
    }
}
