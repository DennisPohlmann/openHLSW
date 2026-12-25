//! Satisfactory lightweight query (UDP, on the game port 7777).
//!
//! Request: `D5 F6 00 01`, a cookie (8 bytes), `01`. Answer: `D5 F6 01 01`, the cookie,
//! server state (u8), version (u32), flags (8 bytes), sub-state count (u8) with id (u8) and
//! value (u16) each, the server name (u16 length + UTF-8) and `01`. All little-endian.
//! Player counts need the HTTPS API with a server token, so they are not shown.

use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{Packet, Status, meta, rules_from};
use crate::a2s::{QueryError, QueryMeta, ServerInfo};

pub fn query(addr: SocketAddr, timeout: Duration) -> Result<(Status, QueryMeta), QueryError> {
    let cookie = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64)
        .to_le_bytes();
    let mut req = vec![0xd5, 0xf6, 0x00, 0x01];
    req.extend(cookie);
    req.push(0x01);
    let mut status = None;
    let rtt = super::udp_exchange(addr, &req, timeout, None, |p| match parse(p, &cookie) {
        Some(s) => {
            status = Some(s);
            Ok(Packet::Done)
        }
        None => Ok(Packet::Ignore),
    })?;
    Ok((status.ok_or(QueryError::Timeout)?, meta(rtt)))
}

pub fn parse(p: &[u8], cookie: &[u8; 8]) -> Option<Status> {
    if p.get(..4)? != [0xd5, 0xf6, 0x01, 0x01] || p.get(4..12)? != cookie {
        return None;
    }
    let state = *p.get(12)?;
    let version = u32::from_le_bytes(p.get(13..17)?.try_into().ok()?);
    let modded = p.get(17)? & 1 != 0;
    let substates = usize::from(*p.get(25)?);
    let mut i = 26 + substates * 3;
    let len = usize::from(u16::from_le_bytes(p.get(i..i + 2)?.try_into().ok()?));
    i += 2;
    let name = String::from_utf8_lossy(p.get(i..i + len)?).into_owned();
    if p.get(i + len..)? != [0x01] {
        return None;
    }
    let state_name = match state {
        0 => "offline",
        1 => "idle",
        2 => "loading",
        3 => "playing",
        _ => "unknown",
    };
    Some(Status {
        info: ServerInfo {
            name,
            game: "Satisfactory".into(),
            folder: "satisfactory".into(),
            version: version.to_string(),
            server_type: b'd',
            ..Default::default()
        },
        rules: rules_from([
            ("state".to_string(), state_name.to_string()),
            ("modded".to_string(), modded.to_string()),
        ]),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_answer() {
        let cookie = 42u64.to_le_bytes();
        let mut p = vec![0xd5, 0xf6, 0x01, 0x01];
        p.extend(cookie);
        p.push(3);
        p.extend(523_335u32.to_le_bytes());
        p.extend([1, 0, 0, 0, 0, 0, 0, 0]);
        p.extend([1, 0, 3, 0]); // one sub-state: id 0, value 3
        p.extend(4u16.to_le_bytes());
        p.extend(b"Base");
        p.push(1);
        let s = parse(&p, &cookie).unwrap();
        assert_eq!(
            (s.info.name.as_str(), s.info.version.as_str()),
            ("Base", "523335")
        );
        assert_eq!(s.rules[0].value, "playing");
        assert_eq!(s.rules[1].value, "true");
        // Another cookie or a cut answer is not ours.
        assert!(parse(&p, &[0; 8]).is_none());
        assert!(parse(&p[..p.len() - 1], &cookie).is_none());
    }
}
