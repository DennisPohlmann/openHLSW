//! Hytale servers with the HytaleONE query plugin (UDP, game port 5520).
//!
//! Request: `HYQUERY\0` and `01` (full answer). Answer: `HYREPLY\0`, type (u8), name,
//! message of the day, players (i32), max players (i32), port (u16), version, protocol
//! version (i32), protocol hash; with type 1 then the players (i32 count; name and a
//! 16 byte UUID each). Strings are a u16 length and UTF-8. All little-endian.

use std::net::SocketAddr;
use std::time::Duration;

use super::{Packet, Status, count, meta, rules_from};
use crate::a2s::{Player, QueryError, QueryMeta, ServerInfo};

pub fn query(addr: SocketAddr, timeout: Duration) -> Result<(Status, QueryMeta), QueryError> {
    let mut status = None;
    let rtt = super::udp_exchange(addr, b"HYQUERY\0\x01", timeout, None, |p| match parse(p) {
        Some(s) => {
            status = Some(s);
            Ok(Packet::Done)
        }
        None => Ok(Packet::Ignore),
    })?;
    Ok((status.ok_or(QueryError::Timeout)?, meta(rtt)))
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let (head, rest) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = rest;
        Some(head)
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    fn i32(&mut self) -> Option<i32> {
        Some(i32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn string(&mut self) -> Option<String> {
        let n = usize::from(self.u16()?);
        Some(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
}

pub fn parse(p: &[u8]) -> Option<Status> {
    let mut r = Reader(p.strip_prefix(b"HYREPLY\0")?);
    let full = r.take(1)? == [1];
    let name = r.string()?;
    let motd = r.string()?;
    let players = r.i32()?;
    let max_players = r.i32()?;
    let port = r.u16()?;
    let version = r.string()?;
    let protocol = r.i32()?;
    r.string()?; // protocol hash
    let mut list = Vec::new();
    if full {
        // A cut player list still leaves the server info.
        for i in 0..r.i32().unwrap_or(0).clamp(0, 1000) {
            let Some(player) = r.string() else { break };
            if r.take(16).is_none() {
                break;
            }
            list.push(Player {
                index: count(i),
                name: player,
                ..Default::default()
            });
        }
    }
    Some(Status {
        info: ServerInfo {
            name,
            game: "Hytale".into(),
            folder: "hytale".into(),
            version: version.clone(),
            players: count(players.max(0)),
            max_players: count(max_players.max(0)),
            game_port: (port > 0).then_some(port),
            server_type: b'd',
            ..Default::default()
        },
        players: list,
        rules: rules_from([
            ("motd".to_string(), motd),
            ("protocol".to_string(), protocol.to_string()),
        ]),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_answer() {
        let s16 = |s: &str| [&(s.len() as u16).to_le_bytes()[..], s.as_bytes()].concat();
        let mut p = b"HYREPLY\0\x01".to_vec();
        p.extend(s16("Hytale Srv"));
        p.extend(s16("Hello"));
        p.extend(1i32.to_le_bytes());
        p.extend(100i32.to_le_bytes());
        p.extend(5520u16.to_le_bytes());
        p.extend(s16("2026.01.24"));
        p.extend(2i32.to_le_bytes());
        p.extend(s16("hash"));
        p.extend(1i32.to_le_bytes());
        p.extend(s16("Alice"));
        p.extend([0u8; 16]);
        let s = parse(&p).unwrap();
        assert_eq!(
            (s.info.name.as_str(), s.info.players, s.info.max_players),
            ("Hytale Srv", 1, 100)
        );
        assert_eq!(
            (s.info.game_port, s.players[0].name.as_str()),
            (Some(5520), "Alice")
        );
        assert!(parse(b"HYQUERY\0\x01").is_none());
    }
}
