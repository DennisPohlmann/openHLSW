//! SCUM: the server is looked up in the list of SCUM's master server proxy (TCP port 405),
//! as GameQ does; the game server itself has no query.
//!
//! Request `LST\0\0`. Answer: total length (u32 LE), then one record per server: IPv4
//! (reversed), game port (u16 LE), server class, `AD DE`, players, max players, flags,
//! play style, time and tick rate (f32 LE), version, the name (length byte + text) and the
//! end marker `EF BE`. Newer "long" records have 3–4 more bytes before the fields.

use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::time::{Duration, Instant};

use super::{Status, meta, rules_from};
use crate::a2s::{QueryError, QueryMeta, ServerInfo};

const MASTER: (&str, u16) = ("proxy-2.scum.masterserver.info", 405);

pub fn query(ip: IpAddr, port: u16, timeout: Duration) -> Result<(Status, QueryMeta), QueryError> {
    let IpAddr::V4(v4) = ip else {
        return Err(QueryError::Protocol(
            "SCUM: only IPv4 servers are listed".into(),
        ));
    };
    let start = Instant::now();
    let master: SocketAddr = MASTER
        .to_socket_addrs()?
        .find(SocketAddr::is_ipv4)
        .ok_or_else(|| QueryError::Protocol("SCUM: master server not found".into()))?;
    let mut stream = super::tcp_connect(master, timeout)?;
    super::tcp_send(&mut stream, b"LST\0\0")?;
    let list = super::tcp_read_until(&mut stream, &mut Vec::new(), |b| {
        let len = u32::from_le_bytes(b.get(..4)?.try_into().ok()?) as usize;
        (b.len() >= len + 4).then_some(len + 4)
    })?;
    let rtt = start.elapsed();
    let mut address = v4.octets();
    address.reverse();
    let address = [&address[..], &port.to_le_bytes()].concat();
    parse(&list, &address)
        .ok_or_else(|| QueryError::Protocol("SCUM: server is not in the server list".into()))
        .map(|s| (s, meta(rtt)))
}

/// End of the record at `pos` when its name length byte sits at `pos + name - 1`.
fn record_end(r: &[u8], pos: usize, name: usize) -> Option<usize> {
    let end = pos + name + usize::from(*r.get(pos + name - 1)?);
    if r.get(end + 1..end + 3) == Some(&[0xef, 0xbe]) {
        return Some(end + 3);
    }
    (r.get(end..end + 2) == Some(&[0xef, 0xbe])).then_some(end + 2)
}

/// Finds the server with `address` (IPv4 reversed + port LE) in the master's list.
pub fn parse(r: &[u8], address: &[u8]) -> Option<Status> {
    let mut pos = 4;
    while pos < r.len() {
        if r.get(pos + 7..pos + 9)? != [0xad, 0xde] || r.len() < pos + 30 {
            return None;
        }
        let short = record_end(r, pos, 30);
        let long = record_end(r, pos, 34);
        let extension = r.get(pos + 10..pos + 12) == Some(&[0x53, 0x01]) && r[pos + 15] == 0;
        let (is_long, end) = match (short, long) {
            (s, Some(l)) if s.is_none() || extension => (true, l),
            (Some(s), _) => (false, s),
            _ => return None,
        };
        if r.get(pos..pos + 6)? == address {
            return server(r, pos, is_long);
        }
        pos = end;
    }
    None
}

fn server(r: &[u8], pos: usize, long: bool) -> Option<Status> {
    let (f, p) = if long { (4, 3) } else { (0, 0) };
    let name_len = usize::from(*r.get(pos + 29 + f)?);
    let name = String::from_utf8_lossy(r.get(pos + 30 + f..pos + 30 + f + name_len)?)
        .trim()
        .to_string();
    let float = |at: usize| Some(f32::from_le_bytes(r.get(at..at + 4)?.try_into().ok()?));
    let time = float(pos + 13 + f)?;
    let tps = float(pos + 17 + f)?;
    let v = r.get(pos + 23 + f..pos + 29 + f)?;
    let build = u32::from(v[0]) | u32::from(v[1]) << 8 | u32::from(v[2]) << 16;
    let clock = if time.is_finite() && time >= 0.0 {
        format!("{:02}:{:02}", time as u32, (time.fract() * 60.0) as u32)
    } else {
        String::new()
    };
    Some(Status {
        info: ServerInfo {
            name,
            game: "SCUM".into(),
            folder: "scum".into(),
            version: format!("1.{}.{}.{}.{}", v[5], v[4], v[3], build >> 4),
            players: (*r.get(pos + 9 + p)?).into(),
            max_players: (*r.get(pos + 10 + p)?).into(),
            server_type: b'd',
            ..Default::default()
        },
        rules: rules_from([
            ("time".to_string(), clock),
            ("tps".to_string(), format!("{tps:.1}")),
        ]),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A short record for 192.0.2.7:7002 (documentation address).
    fn record(last: u8, name: &str) -> Vec<u8> {
        let mut r = vec![7, 2, 0, 192];
        r.extend(7002u16.to_le_bytes());
        r.push(0); // server class
        r.extend([0xad, 0xde]);
        r.extend([12, 64, 0, 1]); // players, max, flags, play style
        r.extend(18.5f32.to_le_bytes());
        r.extend(30.0f32.to_le_bytes());
        r.extend([0, 0]);
        r.extend([0x40, 0x9c, 0x02, 4, 6, 3]); // version
        r[0] = last;
        r.push(name.len() as u8);
        r.extend(name.as_bytes());
        r.extend([0xef, 0xbe]);
        r
    }

    #[test]
    fn finds_server_in_list() {
        let mut body = record(9, "Other");
        body.extend(record(7, "Island"));
        let mut list = (body.len() as u32).to_le_bytes().to_vec();
        list.extend(body);
        let address = [7, 2, 0, 192, 0x5a, 0x1b];
        let s = parse(&list, &address).unwrap();
        assert_eq!(
            (s.info.name.as_str(), s.info.players, s.info.max_players),
            ("Island", 12, 64)
        );
        assert_eq!(s.info.version, "1.3.6.4.10692");
        assert_eq!(s.rules[0].value, "18:30");
        assert!(parse(&list, &[1, 2, 3, 4, 5, 6]).is_none());
    }
}
