//! RCON clients: Source (TCP), GoldSrc / Half-Life 1 (UDP) and the Quake engines (UDP).
//! <https://developer.valvesoftware.com/wiki/Source_RCON_Protocol>
//!
//! Multi-packet responses are collected with the "empty SERVERDATA_RESPONSE_VALUE"
//! trick: after every command an empty packet is sent, and srcds mirrors it once
//! all output of the command has been delivered.

use std::fmt;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

const SERVERDATA_AUTH: i32 = 3;
const SERVERDATA_AUTH_RESPONSE: i32 = 2;
const SERVERDATA_EXECCOMMAND: i32 = 2;
const SERVERDATA_RESPONSE_VALUE: i32 = 0;
const MAX_PACKET_SIZE: i32 = 1 << 20;
/// Most bytes one command may receive in all (cvarlist is a few 100 KB): the server is
/// untrusted and could otherwise stream packets for ever.
const MAX_OUTPUT: usize = 16 << 20;
/// Most packets skipped while waiting for the login answer.
const MAX_LOGIN_PACKETS: usize = 64;
/// How long the server may stay silent after sending output before we consider
/// the response complete (for servers that do not mirror the terminator packet).
const QUIET_AFTER_OUTPUT: std::time::Duration = std::time::Duration::from_millis(1500);

#[derive(Debug)]
pub enum RconError {
    Io(std::io::Error),
    Timeout,
    BadPassword,
    /// The server closed the connection (srcds does this after too many failed logins).
    Closed,
    Protocol(String),
    /// ICMP error on the UDP RCON socket (GoldSrc): closed port or a firewall rejecting us.
    Unreachable(std::io::Error),
}

impl RconError {
    /// True if the connection is gone and a reconnect may help.
    pub fn is_connection_lost(&self) -> bool {
        matches!(self, RconError::Closed)
            || matches!(self, RconError::Io(e) if matches!(e.kind(),
                ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::NotConnected))
    }
}

impl fmt::Display for RconError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RconError::Io(e) => write!(f, "{e}"),
            RconError::Timeout => write!(f, "Timeout"),
            RconError::BadPassword => write!(f, "Bad RCON password"),
            RconError::Closed => write!(f, "Connection closed by server"),
            RconError::Protocol(m) => write!(f, "{m}"),
            RconError::Unreachable(e) => write!(f, "{}", crate::a2s::unreachable_text(e)),
        }
    }
}

impl std::error::Error for RconError {}

impl From<std::io::Error> for RconError {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            ErrorKind::WouldBlock | ErrorKind::TimedOut => RconError::Timeout,
            ErrorKind::UnexpectedEof => RconError::Closed,
            _ => RconError::Io(e),
        }
    }
}

struct Packet {
    id: i32,
    kind: i32,
    body: Vec<u8>,
}

pub struct RconClient {
    stream: TcpStream,
    last_id: i32,
    /// The server has ended an answer with the mirrored terminator (srcds): its answers
    /// are then always waited for in full, however long it pauses in between.
    ends_answers: bool,
}

impl RconClient {
    /// Connects and authenticates.
    pub fn connect(addr: SocketAddr, password: &str, timeout: Duration) -> Result<Self, RconError> {
        let stream = TcpStream::connect_timeout(&addr, timeout)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;

        let mut client = Self {
            stream,
            last_id: 0,
            ends_answers: false,
        };
        let auth_id = client.next_id();
        client.send(auth_id, SERVERDATA_AUTH, password.as_bytes())?;

        for _ in 0..MAX_LOGIN_PACKETS {
            // srcds sends an empty RESPONSE_VALUE before the AUTH_RESPONSE; skip it.
            let packet = client.read_packet().map_err(|e| match e {
                RconError::Closed => RconError::Protocol(
                    "Server closed the connection during login (IP banned?)".into(),
                ),
                other => other,
            })?;
            if packet.kind != SERVERDATA_AUTH_RESPONSE {
                continue;
            }
            if packet.id == -1 {
                return Err(RconError::BadPassword);
            }
            if packet.id == auth_id {
                return Ok(client);
            }
        }
        Err(RconError::Protocol("No login answer".into()))
    }

    /// Sets how long `exec` waits for output (long commands like `cvarlist` may need more).
    pub fn set_timeout(&self, timeout: Duration) -> Result<(), RconError> {
        self.stream.set_read_timeout(Some(timeout))?;
        Ok(())
    }

    /// Runs a command and returns its complete output.
    pub fn exec(&mut self, command: &str) -> Result<String, RconError> {
        let id = self.next_id();
        let terminator = self.next_id();
        self.send(id, SERVERDATA_EXECCOMMAND, command.as_bytes())?;
        self.send(terminator, SERVERDATA_RESPONSE_VALUE, b"")?;

        let mut output = Vec::new();
        let mut srcds_style = false;
        let mut received = 0usize;
        let full_timeout = self.stream.read_timeout().ok().flatten();
        let result = loop {
            let packet = match self.read_packet() {
                Ok(p) => p,
                // Some servers (e.g. CS2) do not mirror the terminator packet: once output
                // has arrived and the server stays quiet, take what we have.
                Err(RconError::Timeout) if !output.is_empty() => break Ok(()),
                Err(e) => break Err(e),
            };
            received += 10 + packet.body.len();
            if received > MAX_OUTPUT {
                break Err(RconError::Protocol("Answer too large".into()));
            }
            if packet.kind != SERVERDATA_RESPONSE_VALUE {
                continue;
            }
            // CS2 tags its output with the id of the last packet it received, i.e. the
            // terminator, so only an empty (or srcds 0x0100) body ends the answer.
            let end_marker = packet.body.is_empty() || packet.body == [0, 1];
            if packet.id == terminator && end_marker {
                // srcds: output with the command's id, then the end marker. CS2 tags its
                // output with the terminator's id and does not end every answer.
                self.ends_answers |= srcds_style;
                break Ok(());
            }
            if (packet.id == id || packet.id == terminator) && !end_marker {
                // A slow `maps *` on srcds pauses for seconds between packets: only cut the
                // answer short on servers that never sent the end marker (CS2, others).
                if output.is_empty() && !self.ends_answers {
                    let _ = self.stream.set_read_timeout(Some(QUIET_AFTER_OUTPUT));
                }
                srcds_style |= packet.id == id;
                output.extend_from_slice(&packet.body);
            }
            // Anything else (e.g. the trailing 0x00000100 packet srcds sends after
            // a mirrored terminator of an earlier command) is ignored.
        };
        let _ = self.stream.set_read_timeout(full_timeout);
        result?;
        Ok(String::from_utf8_lossy(&output).into_owned())
    }

    fn next_id(&mut self) -> i32 {
        if self.last_id >= 0x7FFF_FFF0 {
            self.last_id = 0;
        }
        self.last_id += 1;
        self.last_id
    }

    fn send(&mut self, id: i32, kind: i32, body: &[u8]) -> Result<(), RconError> {
        // size | id | type | body | \0 | \0   (size excludes itself)
        let size = body.len() as i32 + 10;
        let mut packet = Vec::with_capacity(size as usize + 4);
        packet.extend_from_slice(&size.to_le_bytes());
        packet.extend_from_slice(&id.to_le_bytes());
        packet.extend_from_slice(&kind.to_le_bytes());
        packet.extend_from_slice(body);
        packet.extend_from_slice(&[0, 0]);
        self.stream.write_all(&packet)?;
        crate::stats::add_sent(packet.len());
        Ok(())
    }

    fn read_packet(&mut self) -> Result<Packet, RconError> {
        let mut size_buf = [0u8; 4];
        self.stream.read_exact(&mut size_buf)?;
        let size = i32::from_le_bytes(size_buf);
        if !(10..=MAX_PACKET_SIZE).contains(&size) {
            return Err(RconError::Protocol(format!("Invalid packet size {size}")));
        }
        let mut data = vec![0u8; size as usize];
        self.stream.read_exact(&mut data)?;
        crate::stats::add_received(4 + data.len());

        let id = i32::from_le_bytes(data[0..4].try_into().unwrap());
        let kind = i32::from_le_bytes(data[4..8].try_into().unwrap());
        let mut body = data[8..].to_vec();
        while body.last() == Some(&0) {
            body.pop();
        }
        Ok(Packet { id, kind, body })
    }
}

/// GoldSrc (Half-Life 1) RCON over UDP:
/// `challenge rcon` → `challenge rcon <n>`, then `rcon <n> "<password>" <command>`.
/// Answers are 'l' packets (sometimes split) without an end marker, and a slow command
/// (`maps *` can take 10 s and more) answers in parts. So every command is followed by
/// `echo <marker>`: HLDS runs RCON commands in the order they arrive, and the marker's
/// answer comes only after all output of the command.
pub struct GoldSrcRcon {
    socket: std::net::UdpSocket,
    password: String,
    challenge: String,
    timeout: Duration,
    /// Number in the end marker, new for every command.
    marker: u32,
}

/// Start of the end marker; lines starting with it never reach the caller.
const GOLDSRC_MARKER: &str = "openHLSW-end-";

impl GoldSrcRcon {
    /// Gets a challenge and checks the password.
    pub fn connect(addr: SocketAddr, password: &str, timeout: Duration) -> Result<Self, RconError> {
        let socket = std::net::UdpSocket::bind(if addr.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        })?;
        socket.connect(addr)?;
        let mut client = Self {
            socket,
            password: password.to_string(),
            challenge: String::new(),
            timeout,
            marker: 0,
        };
        client.fetch_challenge()?;
        // A harmless command: HLDS answers "Bad rcon_password." if the password is wrong.
        client.exec("echo openHLSW")?;
        Ok(client)
    }

    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    fn send_raw(&self, body: &[u8]) -> Result<(), RconError> {
        let mut packet = vec![0xFF; 4];
        packet.extend_from_slice(body);
        self.socket.send(&packet).map_err(|e| {
            if crate::a2s::is_unreachable(e.kind()) {
                RconError::Unreachable(e)
            } else {
                e.into()
            }
        })?;
        crate::stats::add_sent(packet.len() + 28);
        Ok(())
    }

    fn recv(&self, buf: &mut [u8], wait: Duration) -> Result<Option<usize>, RconError> {
        self.socket
            .set_read_timeout(Some(wait.max(Duration::from_millis(1))))?;
        match self.socket.recv(buf) {
            Ok(n) => {
                crate::stats::add_received(n + 28);
                Ok(Some(n))
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => Ok(None),
            Err(e) if crate::a2s::is_unreachable(e.kind()) => Err(RconError::Unreachable(e)),
            Err(e) => Err(e.into()),
        }
    }

    fn fetch_challenge(&mut self) -> Result<(), RconError> {
        let mut buf = vec![0u8; 4096];
        for attempt in 0..2 {
            // An ICMP error (for this or an earlier packet) counts like a lost packet.
            let retry = |e: RconError| match e {
                RconError::Unreachable(_) if attempt == 0 => {
                    std::thread::sleep(crate::a2s::UNREACHABLE_PAUSE);
                    Ok(None)
                }
                e => Err(e),
            };
            if let Err(e) = self.send_raw(b"challenge rcon\n") {
                retry(e)?;
                continue;
            }
            let deadline = std::time::Instant::now() + self.timeout.min(Duration::from_secs(5));
            while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
                let Some(n) = self.recv(&mut buf, left).or_else(retry)? else {
                    break;
                };
                let text = String::from_utf8_lossy(&buf[..n]);
                if let Some(rest) = text.split("challenge rcon ").nth(1) {
                    let c: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                    if !c.is_empty() {
                        self.challenge = c;
                        return Ok(());
                    }
                }
            }
        }
        Err(RconError::Timeout)
    }

    /// Runs a command and returns its complete output.
    pub fn exec(&mut self, command: &str) -> Result<String, RconError> {
        for attempt in 0..2 {
            let out = match self.exec_once(command) {
                Ok(out) => out,
                // An ICMP error, often left over from an earlier packet (the server was
                // restarting, or a firewall rejected one packet): try once more.
                Err(RconError::Unreachable(_)) if attempt == 0 => {
                    std::thread::sleep(crate::a2s::UNREACHABLE_PAUSE);
                    continue;
                }
                Err(e) => return Err(e),
            };
            let trimmed = out.trim();
            if trimmed.starts_with("Bad rcon_password") {
                return Err(RconError::BadPassword);
            }
            if trimmed.starts_with("Bad challenge") && attempt == 0 {
                self.fetch_challenge()?; // the server restarted or changed the challenge
                continue;
            }
            if trimmed.starts_with("You have been banned") {
                return Err(RconError::Protocol(trimmed.to_string()));
            }
            return Ok(out);
        }
        Err(RconError::Protocol("Bad challenge".into()))
    }

    fn exec_once(&mut self, command: &str) -> Result<String, RconError> {
        let password = self.password.replace('"', "");
        self.marker = self.marker.wrapping_add(1);
        let marker = format!("{GOLDSRC_MARKER}{}", self.marker);
        let mut buf = vec![0u8; 65536];
        // Leftovers of an earlier command (the second "Bad challenge", a late marker).
        for _ in 0..256 {
            if self.recv(&mut buf, Duration::ZERO)?.is_none() {
                break;
            }
        }
        self.send_raw(format!("rcon {} \"{password}\" {command}\n", self.challenge).as_bytes())?;
        self.send_raw(
            format!("rcon {} \"{password}\" echo {marker}\n", self.challenge).as_bytes(),
        )?;

        let mut output = Vec::new();
        let mut splits: std::collections::HashMap<u32, Vec<(u8, u8, Vec<u8>)>> =
            std::collections::HashMap::new();
        let mut received = 0usize;
        // The line being received, kept only while it is short enough to be the marker:
        // each byte is looked at once, so a flood of output costs linear time, not quadratic.
        let max_line = marker.len() + 64;
        let mut line = Vec::new();
        let is_marker =
            |line: &[u8]| line.len() <= max_line && crate::a2s::decode_text(line).trim() == marker;
        let mut last = std::time::Instant::now();
        loop {
            // No marker (server gone, changing level): after `timeout` without a packet,
            // take what has arrived.
            let wait = self.timeout.saturating_sub(last.elapsed());
            if wait.is_zero() {
                break;
            }
            let Some(n) = self.recv(&mut buf, wait)? else {
                break;
            };
            received += n;
            if received > MAX_OUTPUT {
                return Err(RconError::Protocol("Answer too large".into()));
            }
            let data = &buf[..n];
            let payload = if data.starts_with(&[0xFF; 4]) {
                Some(data[4..].to_vec())
            } else if data.len() > 9 && data.starts_with(&(-2i32).to_le_bytes()) {
                let id = u32::from_le_bytes(data[4..8].try_into().unwrap());
                let (num, total) = (data[8] >> 4, data[8] & 0x0F);
                if splits.len() >= 64 && !splits.contains_key(&id) {
                    splits.clear(); // incomplete answers that never finish
                }
                let parts = splits.entry(id).or_default();
                parts.push((num, total, data[9..].to_vec()));
                if total > 0 && parts.len() >= total as usize {
                    let mut parts = splits.remove(&id).unwrap_or_default();
                    parts.sort_by_key(|p| p.0);
                    let full: Vec<u8> = parts.into_iter().flat_map(|p| p.2).collect();
                    full.strip_prefix(&[0xFF; 4][..]).map(<[u8]>::to_vec)
                } else {
                    None
                }
            } else {
                None
            };
            last = std::time::Instant::now();
            if let Some(p) = payload
                && let Some(text) = p.strip_prefix(b"l")
            {
                let mut done = false;
                for &b in text.iter().filter(|&&b| b != 0) {
                    output.push(b);
                    if b == b'\n' {
                        done |= is_marker(&line);
                        line.clear();
                    } else if line.len() <= max_line {
                        line.push(b);
                    }
                }
                // The marker may end the answer without a newline.
                done |= is_marker(&line);
                // Error answers come first: their start is enough.
                let head = crate::a2s::decode_text(&output[..output.len().min(256)]);
                let head = head.trim_start();
                if done
                    || head.starts_with("Bad rcon_password")
                    || head.starts_with("Bad challenge")
                    || head.starts_with("You have been banned")
                {
                    break;
                }
            }
        }
        // Drop our marker, and late markers of earlier commands that timed out.
        let text = crate::a2s::decode_text(&output);
        Ok(text
            .split_inclusive('\n')
            .filter(|l| !l.trim().starts_with(GOLDSRC_MARKER))
            .collect())
    }
}

/// Which RCON protocol a server speaks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RconKind {
    /// Source engine RCON over TCP.
    #[default]
    Source,
    /// Half-Life 1 RCON over UDP with a challenge.
    GoldSrc,
    /// Quake 2, QuakeWorld, Quake 3 and the games built on them (Enemy Territory,
    /// ET: Legacy, Return to Castle Wolfenstein, Jedi Knight, Urban Terror, Call of Duty …).
    Quake,
}

/// Quake RCON over UDP, the same since Quake 2:
/// `\xFF\xFF\xFF\xFFrcon "<password>" <command>` to the game port. The server prints the
/// output into packets `\xFF\xFF\xFF\xFFprint\n<text>` (QuakeWorld: `\xFF\xFF\xFF\xFFn<text>`)
/// of at most a few hundred bytes each, with no end marker and no answer at all for a
/// command that prints nothing. Enemy Territory and Return to Castle Wolfenstein ignore an
/// RCON packet that comes less than 500 ms after the previous one (from anyone), so
/// commands are spaced and no end-marker command is sent: the answer is complete once the
/// server has been quiet for a moment. Colour codes (`^1`) are removed from the answer.
pub struct QuakeRcon {
    socket: std::net::UdpSocket,
    password: String,
    timeout: Duration,
    last_sent: Option<std::time::Instant>,
}

/// Gap the servers need between two RCON packets (Enemy Territory, RTCW: 500 ms).
const QUAKE_SPACING: Duration = Duration::from_millis(550);
/// Longest wait for the first packet of an answer; commands that print nothing never answer.
const QUAKE_FIRST_WAIT: Duration = Duration::from_secs(2);
/// Quiet time after a packet that ends the answer.
const QUAKE_QUIET: Duration = Duration::from_millis(700);

impl QuakeRcon {
    /// Opens the socket and checks the password with a harmless command.
    pub fn connect(addr: SocketAddr, password: &str, timeout: Duration) -> Result<Self, RconError> {
        let socket = std::net::UdpSocket::bind(if addr.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        })?;
        socket.connect(addr)?;
        let mut client = Self {
            socket,
            password: password.to_string(),
            timeout,
            last_sent: None,
        };
        // Every server answers RCON, also a wrong password ("Bad rconpassword."): no answer
        // means a wrong port or a server that drops our packets.
        let (_, answered) = client.run("echo openHLSW", timeout)?;
        if !answered {
            return Err(RconError::Timeout);
        }
        Ok(client)
    }

    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    /// Runs a command and returns its output ("" when the server printed nothing).
    pub fn exec(&mut self, command: &str) -> Result<String, RconError> {
        let first_wait = self.timeout.min(QUAKE_FIRST_WAIT);
        self.run(command, first_wait).map(|(text, _)| text)
    }

    fn recv(&self, buf: &mut [u8], wait: Duration) -> Result<Option<usize>, RconError> {
        self.socket
            .set_read_timeout(Some(wait.max(Duration::from_millis(1))))?;
        match self.socket.recv(buf) {
            Ok(n) => {
                crate::stats::add_received(n + 28);
                Ok(Some(n))
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => Ok(None),
            Err(e) if crate::a2s::is_unreachable(e.kind()) => Err(RconError::Unreachable(e)),
            Err(e) => Err(e.into()),
        }
    }

    /// Sends `command`, collects the answer; the flag tells whether anything came back.
    fn run(&mut self, command: &str, first_wait: Duration) -> Result<(String, bool), RconError> {
        if command.contains(['\n', '\r', '\0']) {
            return Err(RconError::Protocol("Command must be one line".into()));
        }
        let mut buf = vec![0u8; 65536];
        let mut output = Vec::new();
        let mut received = 0usize;
        let mut answered = false;
        let mut take = |data: &[u8], output: &mut Vec<u8>| -> Result<(), RconError> {
            received += data.len();
            if received > MAX_OUTPUT {
                return Err(RconError::Protocol("Answer too large".into()));
            }
            if let Some(text) = quake_payload(data) {
                output.extend(text.iter().filter(|&&b| b != 0));
            }
            Ok(())
        };
        // Late output of the previous command (a slow map change): keep it, it belongs
        // in the console too.
        for _ in 0..256 {
            match self.recv(&mut buf, Duration::ZERO)? {
                Some(n) => take(&buf[..n], &mut output)?,
                None => break,
            }
        }
        if let Some(wait) = self
            .last_sent
            .and_then(|t| QUAKE_SPACING.checked_sub(t.elapsed()))
        {
            std::thread::sleep(wait);
        }
        // Quotes would end the password early; the servers compare it as one word.
        let password = self.password.replace('"', "");
        let packet = format!("\u{FF}\u{FF}\u{FF}\u{FF}rcon \"{password}\" {command}\n");
        // Latin-1 like the servers, not UTF-8.
        let packet: Vec<u8> = packet
            .chars()
            .map(|c| u8::try_from(c).unwrap_or(b'?'))
            .collect();
        self.socket.send(&packet).map_err(|e| {
            if crate::a2s::is_unreachable(e.kind()) {
                RconError::Unreachable(e)
            } else {
                e.into()
            }
        })?;
        self.last_sent = Some(std::time::Instant::now());
        crate::stats::add_sent(packet.len() + 28);

        let mut wait = first_wait;
        while let Some(n) = self.recv(&mut buf, wait)? {
            if quake_payload(&buf[..n]).is_some() {
                answered = true;
            }
            take(&buf[..n], &mut output)?;
            wait = QUAKE_QUIET;
        }
        let text: String = crate::a2s::decode_text(&output)
            .split_inclusive('\n')
            .map(|l| {
                let end = l.len() - l.trim_end_matches(['\r', '\n']).len();
                crate::query::strip_q3_colors(l) + &l[l.len() - end..]
            })
            .collect();
        let head = text.trim_start();
        if head.starts_with("Bad rconpassword") || head.starts_with("Bad rcon_password") {
            return Err(RconError::BadPassword);
        }
        if head.starts_with("No rconpassword set") {
            return Err(RconError::Protocol(
                head.lines().next().unwrap_or(head).into(),
            ));
        }
        Ok((text, answered))
    }
}

/// Text of a Quake RCON answer packet: `print\n…` (Quake 2/3) or `n…` (QuakeWorld).
fn quake_payload(data: &[u8]) -> Option<&[u8]> {
    let rest = data.strip_prefix(&[0xFF; 4][..])?;
    rest.strip_prefix(b"print\n")
        .or_else(|| rest.strip_prefix(b"n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::UdpSocket;

    /// Built at run time: a literal here is flagged by code scanning as a hard-coded password.
    fn test_password() -> String {
        format!("t{}", std::process::id())
    }

    fn source_packet(id: i32, kind: i32, body: &[u8]) -> Vec<u8> {
        let mut p = ((body.len() + 10) as i32).to_le_bytes().to_vec();
        p.extend(id.to_le_bytes());
        p.extend(kind.to_le_bytes());
        p.extend(body);
        p.extend([0, 0]);
        p
    }

    #[test]
    fn source_output_is_bounded() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut c, _) = listener.accept().unwrap();
            let _ = c.write_all(&source_packet(1, SERVERDATA_AUTH_RESPONSE, b""));
            // Output for the command (id 2) for ever, never the terminator.
            let chunk = source_packet(2, SERVERDATA_RESPONSE_VALUE, &[b'x'; 1 << 19]);
            while c.write_all(&chunk).is_ok() {}
        });
        let mut client =
            RconClient::connect(addr, &test_password(), Duration::from_secs(2)).unwrap();
        assert!(
            matches!(client.exec("cvarlist"), Err(RconError::Protocol(m)) if m == "Answer too large")
        );
    }

    #[test]
    fn cs2_output_tagged_with_terminator_id() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut c, _) = listener.accept().unwrap();
            let _ = c.write_all(&source_packet(1, SERVERDATA_AUTH_RESPONSE, b""));
            let mut buf = [0u8; 256];
            let _ = c.read(&mut buf);
            // Command id 2, terminator id 3: CS2 answers both with id 3.
            let _ = c.write_all(&source_packet(
                3,
                SERVERDATA_RESPONSE_VALUE,
                b"hostname: cs2\n",
            ));
            let _ = c.write_all(&source_packet(3, SERVERDATA_RESPONSE_VALUE, b""));
            std::thread::sleep(Duration::from_secs(1));
        });
        let mut client =
            RconClient::connect(addr, &test_password(), Duration::from_secs(2)).unwrap();
        assert_eq!(client.exec("hostname").unwrap(), "hostname: cs2\n");
    }

    #[test]
    fn source_slow_answer_is_complete() {
        // srcds answers `maps *` in parts with a pause longer than QUIET_AFTER_OUTPUT,
        // then mirrors the terminator.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut c, _) = listener.accept().unwrap();
            let _ = c.write_all(&source_packet(1, SERVERDATA_AUTH_RESPONSE, b""));
            let mut buf = [0u8; 256];
            // Command ids 2 and 4, terminators 3 and 5 (sent together, read in one go).
            let _ = c.read(&mut buf);
            let _ = c.write_all(&source_packet(
                2,
                SERVERDATA_RESPONSE_VALUE,
                b"hostname: x\n",
            ));
            let _ = c.write_all(&source_packet(3, SERVERDATA_RESPONSE_VALUE, b""));
            let _ = c.read(&mut buf);
            let _ = c.write_all(&source_packet(
                4,
                SERVERDATA_RESPONSE_VALUE,
                b"(fs) a.bsp\n",
            ));
            std::thread::sleep(QUIET_AFTER_OUTPUT + Duration::from_millis(500));
            let _ = c.write_all(&source_packet(
                4,
                SERVERDATA_RESPONSE_VALUE,
                b"(fs) b.bsp\n",
            ));
            let _ = c.write_all(&source_packet(5, SERVERDATA_RESPONSE_VALUE, b""));
            std::thread::sleep(Duration::from_secs(1));
        });
        let mut client =
            RconClient::connect(addr, &test_password(), Duration::from_secs(5)).unwrap();
        assert_eq!(client.exec("status").unwrap(), "hostname: x\n");
        assert_eq!(client.exec("maps *").unwrap(), "(fs) a.bsp\n(fs) b.bsp\n");
    }

    #[test]
    fn source_login_does_not_wait_for_ever() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut c, _) = listener.accept().unwrap();
            let junk = source_packet(9, SERVERDATA_RESPONSE_VALUE, b"");
            while c.write_all(&junk).is_ok() {}
        });
        assert!(RconClient::connect(addr, &test_password(), Duration::from_secs(2)).is_err());
    }

    #[test]
    fn goldsrc_login_survives_one_icmp_error() {
        // Closed for the first packet (ICMP error), open when the client sends again.
        let addr = UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let password = test_password();
        let expected = format!("rcon 12345 \"{password}\" echo");
        let server = std::thread::spawn(move || {
            std::thread::sleep(crate::a2s::UNREACHABLE_PAUSE / 3);
            let socket = UdpSocket::bind(addr).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut buf = [0u8; 1400];
            for _ in 0..3 {
                let (n, from) = socket.recv_from(&mut buf).unwrap();
                let text = String::from_utf8_lossy(&buf[4..n]).to_string();
                let answer = if text.starts_with("challenge rcon") {
                    "challenge rcon 12345\n".to_string()
                } else {
                    assert!(text.starts_with(&expected), "{text}");
                    // `echo openHLSW` and the end marker: answer with the echoed word.
                    format!("l{}\n", text.trim_end().rsplit(' ').next().unwrap())
                };
                let mut packet = vec![0xFF; 4];
                packet.extend(answer.bytes());
                packet.push(0);
                socket.send_to(&packet, from).unwrap();
            }
        });
        let client = GoldSrcRcon::connect(addr, &password, Duration::from_secs(2));
        assert!(client.is_ok(), "{:?}", client.err());
        server.join().unwrap();
    }

    #[test]
    fn goldsrc_slow_answer_is_complete() {
        // `maps *` on a slow HLDS: the answer comes in parts with long pauses, then the
        // answer to the end marker.
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = socket.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut buf = [0u8; 1400];
            let reply = |from, text: &str| {
                let mut p = vec![0xFF; 4];
                p.extend(text.bytes());
                p.push(0);
                socket.send_to(&p, from).unwrap();
            };
            for _ in 0..5 {
                let (n, from) = socket.recv_from(&mut buf).unwrap();
                let text = String::from_utf8_lossy(&buf[4..n]).trim_end().to_string();
                let last = text.rsplit(' ').next().unwrap().to_string();
                if text.starts_with("challenge rcon") {
                    reply(from, "challenge rcon 12345\n");
                } else if text.ends_with("maps *") {
                    reply(from, "lDir:  maps/*.bsp\ncrossfire.bsp\n");
                    std::thread::sleep(Duration::from_millis(900));
                    reply(from, "ldod_anzio.bsp\n");
                    std::thread::sleep(Duration::from_millis(900));
                    reply(from, "ldod_avalanche.bsp\n");
                } else {
                    // echo
                    reply(from, &format!("l{last}\n"));
                }
            }
        });
        let mut client =
            GoldSrcRcon::connect(addr, &test_password(), Duration::from_secs(3)).expect("connect");
        assert_eq!(
            client.exec("maps *").unwrap(),
            "Dir:  maps/*.bsp\ncrossfire.bsp\ndod_anzio.bsp\ndod_avalanche.bsp\n"
        );
        server.join().unwrap();
    }

    #[test]
    fn goldsrc_marker_split_over_packets() {
        // The end marker arrives in two packets, cut in the middle of the line.
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = socket.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut buf = [0u8; 1400];
            let reply = |from, text: &str| {
                let mut p = vec![0xFF; 4];
                p.extend(text.bytes());
                p.push(0);
                socket.send_to(&p, from).unwrap();
            };
            for _ in 0..5 {
                let (n, from) = socket.recv_from(&mut buf).unwrap();
                let text = String::from_utf8_lossy(&buf[4..n]).trim_end().to_string();
                let last = text.rsplit(' ').next().unwrap().to_string();
                if text.starts_with("challenge rcon") {
                    reply(from, "challenge rcon 12345\n");
                } else if text.ends_with(" status") {
                    reply(from, "lhostname: test\n");
                } else if last.starts_with(GOLDSRC_MARKER) {
                    let (a, b) = last.split_at(GOLDSRC_MARKER.len() - 3);
                    reply(from, &format!("lmap: crossfire\n{a}"));
                    reply(from, &format!("l{b}\n"));
                } else {
                    reply(from, &format!("l{last}\n"));
                }
            }
        });
        // Long timeout: without finding the marker the test would wait 30 s.
        let mut client =
            GoldSrcRcon::connect(addr, &test_password(), Duration::from_secs(30)).expect("connect");
        let start = std::time::Instant::now();
        assert_eq!(
            client.exec("status").unwrap(),
            "hostname: test\nmap: crossfire\n"
        );
        assert!(start.elapsed() < Duration::from_secs(5));
        server.join().unwrap();
    }

    #[test]
    fn goldsrc_closed_port_is_unreachable() {
        let addr = UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let e = GoldSrcRcon::connect(addr, &test_password(), Duration::from_secs(2))
            .err()
            .unwrap();
        assert!(matches!(e, RconError::Unreachable(_)), "{e:?}");
        assert_eq!(e.to_string(), "Port unreachable");
    }
    /// Fake Quake 3 server: answers every RCON packet with `answer(command)` split into
    /// packets, and records the commands.
    fn quake_server(
        password: String,
        packets: usize,
        answer: fn(&str) -> Vec<Vec<u8>>,
    ) -> (SocketAddr, std::thread::JoinHandle<Vec<String>>) {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let mut commands = Vec::new();
            let mut buf = [0u8; 2048];
            for _ in 0..packets {
                let (n, from) = server.recv_from(&mut buf).unwrap();
                let text = String::from_utf8_lossy(&buf[4..n]).to_string();
                let rest = text.strip_prefix("rcon ").unwrap().trim_end();
                let (pass, command) = rest.split_once(' ').unwrap();
                let reply = if pass.trim_matches('"') == password {
                    answer(command)
                } else {
                    vec![b"\xFF\xFF\xFF\xFFprint\nBad rconpassword.\n".to_vec()]
                };
                for r in reply {
                    server.send_to(&r, from).unwrap();
                }
                commands.push(command.to_string());
            }
            commands
        });
        (addr, handle)
    }

    #[test]
    fn quake_collects_all_print_packets() {
        let pw = test_password();
        let (addr, server) = quake_server(pw.clone(), 3, |cmd| {
            if let Some(text) = cmd.strip_prefix("echo ") {
                vec![[&b"\xFF\xFF\xFF\xFFprint\n"[..], text.as_bytes(), b"\n"].concat()]
            } else if cmd == "status" {
                vec![
                    b"\xFF\xFF\xFF\xFFprint\nmap: ^1oasis\n".to_vec(),
                    b"\xFF\xFF\xFF\xFFprint\nnum score ping name\n".to_vec(),
                ]
            } else {
                Vec::new() // `set g_gravity 800` prints nothing
            }
        });
        let start = std::time::Instant::now();
        let mut client = QuakeRcon::connect(addr, &pw, Duration::from_secs(5)).expect("connect");
        assert_eq!(
            client.exec("status").unwrap(),
            "map: oasis\nnum score ping name\n"
        );
        assert_eq!(client.exec("set g_gravity 800").unwrap(), "");
        let commands = server.join().unwrap();
        assert!(commands[0].starts_with("echo "));
        assert_eq!(commands[1..], ["status", "set g_gravity 800"]);
        // Spaced for Enemy Territory's 500 ms limit, and no long wait for a silent command.
        assert!(start.elapsed() >= QUAKE_SPACING * 2);
        assert!(start.elapsed() < Duration::from_secs(6));
    }

    #[test]
    fn quake_bad_password() {
        let (addr, server) = quake_server(test_password(), 1, |_| Vec::new());
        let wrong = format!("{}x", test_password());
        let e = QuakeRcon::connect(addr, &wrong, Duration::from_secs(5))
            .err()
            .unwrap();
        assert!(matches!(e, RconError::BadPassword), "{e:?}");
        server.join().unwrap();
    }

    #[test]
    fn quake_payloads() {
        assert_eq!(
            quake_payload(b"\xFF\xFF\xFF\xFFprint\nhi"),
            Some(&b"hi"[..])
        );
        assert_eq!(
            quake_payload(b"\xFF\xFF\xFF\xFFnBad rcon_password.\n"),
            Some(&b"Bad rcon_password.\n"[..])
        );
        assert_eq!(quake_payload(b"\xFF\xFF\xFF\xFFstatusResponse\n"), None);
        assert_eq!(quake_payload(b"print\nhi"), None);
    }
}
