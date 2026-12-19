use byteorder::{LittleEndian, WriteBytesExt};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use std::os::unix::io::AsRawFd;
#[cfg(target_os = "macos")]
use std::os::unix::io::AsRawFd;
#[cfg(target_os = "windows")]
use std::os::windows::io::AsRawSocket;

#[cfg(any(target_os = "macos", target_os = "windows"))]
use std::process::Command;

use crate::hex;

// epson simple ap address, tried last
const DEFAULT_PROJECTOR_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 88, 1);
pub const PORT_CONTROL: u16 = 3620;
const PORT_VIDEO: u16 = 3621;
// bounded connect: wrong address fail in seconds, not os ~2 min
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

// eemp commands seen in windows capture
const CMD_REGISTER: u32 = 0x0002;
const CMD_REGISTER_INFO: u32 = 0x0003;
const CMD_REGISTER_MAC: u32 = 0x0015;
const CMD_AUTH_OK: u32 = 0x0102;
// login refused, payload u32 0, u32 category, u32 cause (iProjection e_cmd_reject_start_session)
const CMD_AUTH_REJECT: u32 = 0x0103;
const CMD_DISCONNECT: u32 = 0x0104;
const CMD_DISCONNECT_OK: u32 = 0x0105;
// projector terminated the session (e_cmd_terminate)
const CMD_TERMINATED: u32 = 0x0107;
const CMD_STATUS_QUERY: u32 = 0x010E;
const CMD_READY: u32 = 0x0110;
const CMD_STREAM_GO: u32 = 0x0016;
// bare-header keep-alive, seen in iProjection 4.10 CKeepAlive::Exec
const CMD_KEEPALIVE: u32 = 0x000A;
// old dialect (EasyMP 2.86 CEconProjectionClientNSC): login 0x0004, accepted 0x0005, refusals 0x0008 / 0x0009 / 0x000D
const CMD_AUTH_OLD: u32 = 0x0004;
const CMD_AUTH_OK_OLD: u32 = 0x0005;
const CMD_DISCONNECT_CLIENT: u32 = 0x0008;
const CMD_INTERRUPTED: u32 = 0x0009;
const CMD_CLIENT_ERROR: u32 = 0x000D;
const CMD_PICTURE_STOP: u32 = 0x0111;
// 2.86 CKeepAlive::StartKeepAlive: 0x000A every 5 s on the old path
const KEEPALIVE_EVERY_OLD: Duration = Duration::from_secs(5);
// iProjection runs it in mode 2 (tcp duplex) with a 15 s interval for its app kind (CKeepAlive::StartKeepAlive)
const KEEPALIVE_EVERY: Duration = Duration::from_secs(15);

// every ipv4 default gateway, route-table order. projector often is one
fn default_gateways() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    #[cfg(target_os = "linux")]
    {
        // /proc/net/route: destination 0.0.0.0 with RTF_GATEWAY (0x2); hex, little-endian.
        if let Ok(table) = std::fs::read_to_string("/proc/net/route") {
            for line in table.lines().skip(1) {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() < 4 || cols[1] != "00000000" {
                    continue;
                }
                let flags = u16::from_str_radix(cols[3], 16).unwrap_or(0);
                if let Ok(gw) = u32::from_str_radix(cols[2], 16) {
                    if gw != 0 && flags & 0x2 != 0 {
                        out.push(Ipv4Addr::from(gw.to_le_bytes()));
                    }
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        // `netstat -rn -f inet` lists every default route: "default  192.168.88.1  UGScg  en0".
        if let Ok(o) = Command::new("netstat").args(["-rn", "-f", "inet"]).output() {
            for line in String::from_utf8_lossy(&o.stdout).lines() {
                let mut cols = line.split_whitespace();
                if cols.next() == Some("default") {
                    if let Some(ip) = cols.next().and_then(|s| s.parse().ok()) {
                        out.push(ip);
                    }
                }
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        // `route print -4` rows: numeric, same in every locale
        if let Ok(o) = Command::new("route").args(["print", "-4"]).output() {
            for line in String::from_utf8_lossy(&o.stdout).lines() {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() >= 3 && cols[0] == "0.0.0.0" && cols[1] == "0.0.0.0" {
                    if let Ok(ip) = cols[2].parse() {
                        out.push(ip);
                    }
                }
            }
        }
    }
    out
}

// netmask of the local network that holds my_ip (old login sends it). linux reads the route table; else 0.0.0.0
fn local_netmask(my_ip: Ipv4Addr) -> Ipv4Addr {
    #[cfg(target_os = "linux")]
    if let Ok(table) = std::fs::read_to_string("/proc/net/route") {
        let me = u32::from_le_bytes(my_ip.octets());
        let hex = |c: &str| u32::from_str_radix(c, 16).ok();
        let best = table
            .lines()
            .skip(1)
            .filter_map(|line| {
                let cols: Vec<&str> = line.split_whitespace().collect();
                let (dest, mask) = (hex(cols.get(1)?)?, hex(cols.get(7)?)?);
                (mask != 0 && me & mask == dest).then_some(mask)
            })
            .max_by_key(|m| m.count_ones());
        if let Some(m) = best {
            return Ipv4Addr::from(m.to_le_bytes());
        }
    }
    let _ = my_ip;
    Ipv4Addr::UNSPECIFIED
}

// where to look: given ip, then gateways, then epson default
fn projector_candidates(override_ip: Option<Ipv4Addr>) -> Vec<Ipv4Addr> {
    let mut all: Vec<Ipv4Addr> = override_ip.into_iter().chain(default_gateways()).collect();
    all.push(DEFAULT_PROJECTOR_IP);
    let mut seen = std::collections::HashSet::new();
    all.retain(|ip| seen.insert(*ip));
    all
}

// how long a udp search listens for answers
pub const SEARCH_WAIT: Duration = Duration::from_secs(2);

// iProjection's udp search: bare 20-byte eemp header, cmd 1 broadcast / 2 unicast, length 0 (EMP_NMANG FUN_18000fad0)
pub fn search_packet(my_ip: Ipv4Addr, broadcast: bool) -> Vec<u8> {
    eemp_header(my_ip, if broadcast { 1 } else { 2 }, 0)
}

// 255.255.255.255, then each attached subnet's broadcast (linux route table), so every interface gets the search
pub fn broadcast_addresses() -> Vec<Ipv4Addr> {
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut out = vec![Ipv4Addr::BROADCAST];
    #[cfg(target_os = "linux")]
    if let Ok(table) = std::fs::read_to_string("/proc/net/route") {
        for line in table.lines().skip(1) {
            let c: Vec<&str> = line.split_whitespace().collect();
            if c.len() < 8 || c[1] == "00000000" || c[0] == "lo" {
                continue;
            }
            if let (Ok(dst), Ok(mask)) = (u32::from_str_radix(c[1], 16), u32::from_str_radix(c[7], 16)) {
                // kernel stores both little-endian; or-ing the inverted mask works the same
                let b = Ipv4Addr::from((dst | !mask).to_le_bytes());
                if mask != 0 && mask != u32::MAX && !out.contains(&b) {
                    out.push(b);
                }
            }
        }
    }
    out
}

// projector name from a search answer (0x0003, name at payload 4..36); none = not a projector answer
pub fn search_reply_name(datagram: &[u8]) -> Option<String> {
    eemp_messages(datagram).into_iter().find(|(cmd, _)| *cmd == CMD_REGISTER_INFO).map(|(_, p)| {
        let name: Vec<u8> = p.get(4..36).unwrap_or_default().iter().copied().take_while(|&b| b != 0).collect();
        String::from_utf8_lossy(&name).into_owned()
    })
}

// our address on the way to `dest`, for the eemp sender field
fn source_ip_for(dest: SocketAddr) -> Ipv4Addr {
    let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|s| {
        s.set_broadcast(true)?;
        s.connect(dest)?;
        s.local_addr()
    });
    match probe {
        Ok(SocketAddr::V4(a)) => *a.ip(),
        _ => Ipv4Addr::UNSPECIFIED,
    }
}

// udp search like iProjection: send from `from_port` (3620, where it also listens), collect who answers
// with projector info. ponytail: sends twice and waits `wait`; iProjection retries on its own timer
pub fn udp_search(from_port: u16, dests: &[SocketAddr], wait: Duration) -> Vec<(Ipv4Addr, String)> {
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, from_port)).or_else(|e| {
        logln!("[search] udp port {from_port} busy ({e}); searching from a random port, answers sent to {from_port} will be missed");
        UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
    });
    let sock = match sock {
        Ok(s) => s,
        Err(e) => {
            logln!("[search] no udp socket: {e}");
            return Vec::new();
        }
    };
    if let Err(e) = sock.set_broadcast(true) {
        logln!("[search] broadcast not allowed: {e}");
    }
    let start = Instant::now();
    let mut sent_twice = false;
    let send_all = |sock: &UdpSocket| {
        for d in dests {
            let pkt = search_packet(source_ip_for(*d), true);
            match sock.send_to(&pkt, d) {
                Ok(_) => logln!("[search] -> {d}: {}", crate::log::hex(&pkt)),
                Err(e) => logln!("[search] -> {d} not sent: {e} (os error {:?})", e.raw_os_error()),
            }
        }
    };
    send_all(&sock);
    let mut found: Vec<(Ipv4Addr, String)> = Vec::new();
    let mut buf = [0u8; 4096];
    while let Some(left) = wait.checked_sub(start.elapsed()).filter(|l| !l.is_zero()) {
        if !sent_twice && start.elapsed() >= wait / 2 {
            send_all(&sock);
            sent_twice = true;
        }
        let _ = sock.set_read_timeout(Some(left.min(Duration::from_millis(200))));
        let Ok((n, peer)) = sock.recv_from(&mut buf) else { continue };
        logln!("[search] <- {peer}, {n} bytes: {}", crate::log::hex(&buf[..n]));
        if let (SocketAddr::V4(p), Some(name)) = (peer, search_reply_name(&buf[..n])) {
            if !found.iter().any(|(ip, _)| ip == p.ip()) {
                logln!("[search] projector {:?} at {}", name, p.ip());
                found.push((*p.ip(), name));
            }
        }
    }
    logln!("[search] done in {} ms, found {found:?}", start.elapsed().as_millis());
    found
}

// tcp connect: no nagle, keepalive, bounded. every try logged with time + os error
fn open(ip: Ipv4Addr, port: u16) -> io::Result<TcpStream> {
    let t = Instant::now();
    let r = TcpStream::connect_timeout(&SocketAddr::from((ip, port)), CONNECT_TIMEOUT).and_then(|s| {
        s.set_nodelay(true)?;
        enable_tcp_keepalive(&s);
        Ok(s)
    });
    match &r {
        Ok(s) => logln!("[net] tcp {ip}:{port} connected in {} ms, local {:?}", t.elapsed().as_millis(), s.local_addr().ok()),
        Err(e) => logln!(
            "[net] tcp {ip}:{port} failed after {} ms: {e} (kind {:?}, os error {:?})",
            t.elapsed().as_millis(),
            e.kind(),
            e.raw_os_error()
        ),
    }
    r
}

// short name for an eemp command in logs
fn cmd_name(cmd: u32) -> &'static str {
    match cmd {
        CMD_REGISTER => "search request",
        CMD_REGISTER_INFO => "projector info",
        CMD_REGISTER_MAC => "capabilities",
        CMD_STREAM_GO => "stream go",
        CMD_KEEPALIVE => "keep-alive",
        CMD_AUTH_OLD => "old login",
        CMD_AUTH_OK_OLD => "old login reply",
        CMD_DISCONNECT_CLIENT => "disconnect client",
        CMD_INTERRUPTED => "interrupted",
        CMD_CLIENT_ERROR => "client error",
        1 => "udp search",
        0x0101 => "login",
        CMD_AUTH_OK => "login reply",
        CMD_AUTH_REJECT => "login refused",
        CMD_DISCONNECT => "goodbye",
        CMD_DISCONNECT_OK => "goodbye reply",
        0x0108 => "status reply",
        0x0109 => "status answer",
        CMD_STATUS_QUERY => "status query",
        CMD_READY => "ready to stream",
        CMD_PICTURE_STOP => "video reset",
        _ => "unknown",
    }
}

// write all of one control message, log it in full
fn send(s: &mut TcpStream, what: &str, bytes: &[u8]) -> io::Result<()> {
    logln!("[eemp] -> {what}, {} bytes: {}", bytes.len(), crate::log::hex(bytes));
    s.write_all(bytes)
        .inspect_err(|e| logln!("[eemp] -> {what} not sent: {e} (kind {:?}, os error {:?})", e.kind(), e.raw_os_error()))
}

// log one read result: bytes, timeout, close or error
fn log_read(r: &io::Result<usize>, buf: &[u8], waited: Duration) {
    match r {
        Ok(0) => logln!("[eemp] <- connection closed by projector"),
        Ok(n) => logln!("[eemp] <- {n} bytes: {}", crate::log::hex(&buf[..*n])),
        Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
            logln!("[eemp] <- nothing within {} ms", waited.as_millis())
        }
        Err(e) => logln!("[eemp] <- read error: {e} (kind {:?}, os error {:?})", e.kind(), e.raw_os_error()),
    }
}

// one recv, whatever is there (max 4096)
fn recv_one(stream: &mut TcpStream, timeout: Duration) -> Vec<u8> {
    stream.set_read_timeout(Some(timeout)).ok();
    let mut buf = vec![0u8; 4096];
    let r = stream.read(&mut buf);
    log_read(&r, &buf, timeout);
    match r {
        Ok(n) => buf[..n].to_vec(),
        Err(_) => Vec::new(),
    }
}

// biggest eemp payload we hold; real ones are < 1 KB, so bigger = junk length
const MAX_EEMP_PAYLOAD: usize = 64 * 1024;

// control bytes cut into whole eemp messages. tcp splits and joins messages, so partial tail waits for next read
#[derive(Debug, Default)]
pub struct EempBuf {
    buf: Vec<u8>,
}

impl EempBuf {
    // add bytes as they came off the socket
    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    // every whole (cmd, payload) so far. junk before a magic is skipped
    pub fn take(&mut self) -> Vec<(u32, Vec<u8>)> {
        let mut out = Vec::new();
        let mut off = 0;
        loop {
            let Some(at) = self.buf[off..].windows(8).position(|w| w == b"EEMP0100") else {
                // keep last 7 bytes: a magic may be cut in half
                off = self.buf.len().saturating_sub(7).max(off);
                break;
            };
            off += at;
            if off + 20 > self.buf.len() {
                break;
            }
            let cmd = u32::from_le_bytes(self.buf[off + 12..off + 16].try_into().unwrap());
            let len = u32::from_le_bytes(self.buf[off + 16..off + 20].try_into().unwrap()) as usize;
            if len > MAX_EEMP_PAYLOAD {
                logln!("[eemp] junk length {len} for cmd 0x{cmd:04x}, looking for next message");
                off += 1; // bogus length: resync on next magic
                continue;
            }
            if off + 20 + len > self.buf.len() {
                break;
            }
            logln!("[eemp] <- 0x{cmd:04x} {}, payload {len} bytes", cmd_name(cmd));
            out.push((cmd, self.buf[off + 20..off + 20 + len].to_vec()));
            off += 20 + len;
        }
        self.buf.drain(..off);
        out
    }
}

// whole eemp messages in one complete buffer
fn eemp_messages(data: &[u8]) -> Vec<(u32, Vec<u8>)> {
    let mut b = EempBuf::default();
    b.push(data);
    b.take()
}

// one blocking read into buffer; false = timeout, closed or error
fn fill(stream: &mut TcpStream, ctl: &mut EempBuf, timeout: Duration) -> bool {
    stream.set_read_timeout(Some(timeout)).ok();
    let mut chunk = [0u8; 4096];
    let r = stream.read(&mut chunk);
    log_read(&r, &chunk, timeout);
    match r {
        Ok(n) if n > 0 => {
            ctl.push(&chunk[..n]);
            true
        }
        _ => false,
    }
}

// answer every heartbeat query (0x010E) in msgs, give back their cmds
fn answer_queries(s_auth: &mut TcpStream, my_ip: Ipv4Addr, msgs: Vec<(u32, Vec<u8>)>) -> io::Result<Vec<u32>> {
    let mut cmds = Vec::with_capacity(msgs.len());
    for (cmd, _) in msgs {
        if cmd == CMD_STATUS_QUERY {
            send(s_auth, "0x0108 status reply", &response_0x0108(my_ip))?;
        }
        cmds.push(cmd);
    }
    Ok(cmds)
}

// 20-byte eemp header: magic, sender ip, cmd, len (le)
fn eemp_header(my_ip: Ipv4Addr, cmd: u32, payload_len: u32) -> Vec<u8> {
    let mut h = Vec::with_capacity(20);
    h.extend_from_slice(b"EEMP0100");
    h.extend_from_slice(&my_ip.octets());
    h.extend_from_slice(&cmd.to_le_bytes());
    h.extend_from_slice(&payload_len.to_le_bytes());
    h
}

// mac from 12 hex digits, ':' or '-' allowed
fn mac_from_hex(s: &str) -> Option<[u8; 6]> {
    let hex: String = s.chars().filter(|c| *c != ':' && *c != '-').collect();
    if hex.len() != 12 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut mac = [0u8; 6];
    for (i, b) in mac.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(mac)
}

// ─── Protocol Payloads ───────────────────────────────────────────────────────

// registration (0x0002), byte-same as windows
pub fn registration_payload(my_ip: Ipv4Addr) -> Vec<u8> {
    let mut p = eemp_header(my_ip, CMD_REGISTER, 48);
    p.extend_from_slice(&hex::decode("007f0000b0f8ef5314000000").unwrap());
    p.extend_from_slice(&[0u8; 36]);
    p
}

// what projector says about itself
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ProjectorIdentity {
    // name (0x0003)
    pub name: Option<Vec<u8>>,
    // mac (0x0015, else 0x0003) = easymp auth key
    pub mac: Option<[u8; 6]>,
    // what it can do (0x0015)
    pub caps: ProjectorCaps,
}

// projector abilities from 0x0015. layout read from iProjection 4.10, see docs/IPROJECTION_RE.md
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ProjectorCaps {
    // frame size it reports (record 3)
    pub frame: Option<(u16, u16)>,
    // biggest jpeg tile (record 5, encoding 07/0b; windows tiles match it)
    pub max_tile: Option<(u16, u16)>,
    // function flag bytes (record 8)
    pub flags: Vec<u8>,
    // multi-pc projection record (10): sets the version field of the login
    pub multi_pc: Option<MultiPc>,
    // audio record (7): (encoding, parameter) pairs, encoding 0 skipped, first of each kept
    pub audio: Vec<(u8, u8)>,
    // client resolution record (11): byte 0 bit 0 = projector wants a resolution id in the login
    pub client_resolution: Vec<u8>,
}

// pcm format iProjection sends on the audio channel, from audio record 7
// (CAudioControllerWin::StartCapture "AUDIO_PROJECTOR": wFormatTag 1 = plain pcm)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFormat {
    pub rate: u32,
    pub bits: u8,
    pub channels: u8,
    // encoding 2 ("RAWEX") used; else encoding 1
    pub rawex: bool,
}

// encoding 1 rate codes, parameter bits 2..4 (PJCON FUN_18026ebd0 jump table)
const AUDIO_RATES: [u32; 8] = [11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000];

impl AudioFormat {
    pub fn bytes_per_sec(&self) -> u32 {
        self.rate * self.bits as u32 / 8 * self.channels as u32
    }

    // login byte 45 (SendEconConnect): rate code | 2 for 16-bit | 1 for stereo
    pub fn login_code(&self) -> u8 {
        let rate = if self.rawex {
            // rawex path: only its 44k/22k flags set a code, 11k leaves 0
            match self.rate {
                44100 => 0x18,
                22050 => 0x0c,
                _ => 0,
            }
        } else {
            match self.rate {
                11025 => 0x00,
                12000 => 0x04,
                16000 => 0x08,
                22050 => 0x0c,
                24000 => 0x10,
                30000 => 0x14,
                44100 => 0x18,
                48000 => 0x1c,
                // 32000 is not in iProjection's list; it falls back to 22.05k's code
                _ => 0x0c,
            }
        };
        rate | if self.bits == 16 { 2 } else { 0 } | if self.channels == 2 { 1 } else { 0 }
    }

    // silent sample byte: 8-bit wave pcm is unsigned (128 = 0), 16-bit is signed
    pub fn silence(&self) -> u8 {
        if self.bits == 8 { 0x80 } else { 0 }
    }

    // bytes for `ms` of audio, whole sample frames only
    pub fn bytes_for_ms(&self, ms: u32) -> usize {
        let frame = (self.bits as u32 / 8 * self.channels as u32).max(1);
        (self.bytes_per_sec() as u64 * ms as u64 / 1000) as usize / frame as usize * frame as usize
    }
}
// capability record 10 (iProjection's CapMultiPC): flags, then version range and limits
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MultiPc {
    // bit 0 supported, 1 moderator, 2 deliver, 3 thumbnail, 4 fcn, 5 pin code
    pub flags: u8,
    pub max_version: u8,
    pub min_version: u8,
    pub max_users: u8,
    pub max_displays: u8,
}

impl ProjectorCaps {
    // 0x0015 payload: 26-byte head, then the capability tree (see records)
    pub fn parse(p: &[u8]) -> Self {
        let mut caps = Self::default();
        for (kind, data) in Self::records(p) {
            let le = |i: usize| u16::from_le_bytes([data[i], data[i + 1]]);
            match kind {
                3 if data.len() >= 4 => caps.frame = Some((le(0), le(2))),
                // 22-byte entries: enc, sub, align, unit, min, max (u16 le pairs), throughput
                5 => {
                    caps.max_tile = data.as_chunks::<22>().0.iter().find(|e| e[..2] == [0x07, 0x0b]).map(|e| {
                        (u16::from_le_bytes([e[14], e[15]]), u16::from_le_bytes([e[16], e[17]]))
                    })
                }
                8 => caps.flags = data.to_vec(),
                11 => caps.client_resolution = data.to_vec(),
                // 2 header bytes, then (encoding, parameter) pairs (NMANG FUN_18000b290 / FUN_18000b4c0)
                7 => {
                    for pair in data.get(2..).unwrap_or_default().as_chunks::<2>().0 {
                        if pair[0] != 0 && !caps.audio.iter().any(|a| a.0 == pair[0]) {
                            caps.audio.push((pair[0], pair[1]));
                        }
                    }
                }
                10 if data.len() >= 5 => {
                    caps.multi_pc = Some(MultiPc {
                        flags: data[0],
                        max_version: data[1],
                        min_version: data[2],
                        max_users: data[3],
                        max_displays: data[4],
                    })
                }
                _ => {}
            }
        }
        caps
    }

    // raw (type, data) records of a 0x0015 payload, framed like iProjection (EMP_NMANG FUN_180003d60):
    // root record at 26 = type 0, u16 le length, 1 byte, then children. types 1..=8 have a u8 length,
    // every other type a u16 le length
    pub fn records(p: &[u8]) -> Vec<(u8, &[u8])> {
        let mut out = Vec::new();
        let Some([0, lo, hi, _]) = p.get(26..30) else { return out };
        let mut rec = p.get(30..p.len().min(30 + u16::from_le_bytes([*lo, *hi]) as usize)).unwrap_or_default();
        loop {
            let (kind, n, rest) = match rec {
                [k @ 1..=8, n, rest @ ..] => (*k, *n as usize, rest),
                [k, lo, hi, rest @ ..] => (*k, u16::from_le_bytes([*lo, *hi]) as usize, rest),
                _ => break,
            };
            if n > rest.len() {
                break;
            }
            let (data, next) = rest.split_at(n);
            out.push((kind, data));
            rec = next;
        }
        out
    }

    // every function flag, for logs. record 8 bytes 0..=3 (NMANG FUN_180003d60 case 8 + logger FUN_18000ac80);
    // bytes 4..6 are MaxRectDataSize
    pub fn named_flags(&self) -> Vec<(&'static str, bool)> {
        [
            ("InterruptConnection", 0, 0),
            ("DynamicResolutionChange", 0, 1),
            ("PauseAndResume", 0, 2),
            ("RetryConnection", 0, 3),
            ("RectWithHeader", 0, 4),
            ("RectWithoutHeader", 0, 5),
            ("RequiredSeparatedUpdateRectCommand", 0, 6),
            ("UniDirectionalTCPConnect", 0, 7),
            ("DES", 1, 0),
            ("AES", 1, 1),
            ("AES-EP-CTR", 1, 2),
            ("StretchJPEG", 2, 0),
            ("ExProtocol", 2, 1),
            ("SPRemote", 2, 2),
            ("WhiteboardSharing", 2, 3),
            ("WebRemote", 2, 4),
            ("NotSupportNP", 2, 5),
            ("DisplayKeyword", 2, 6),
            ("ConnectionIdentifier", 2, 7),
            ("BiDirectionalTCPKeepAlive", 3, 0),
            ("RectScanlined", 3, 1),
            ("InteractivePenPositionCorrection", 3, 2),
            ("ScreenType", 3, 3),
            ("MPPInterruptConnectionToNP", 3, 4),
            ("YConnectionExceptPanelSize", 3, 5),
            ("QRConnect", 3, 6),
            ("PicConAuth", 3, 7),
        ]
        .into_iter()
        .map(|(name, byte, bit)| (name, self.flag(byte, bit)))
        .collect()
    }

    // flag byte 0 bit 7. RESEARCHLAB sets it; what iProjection does without it is not traced yet
    pub fn unidirectional_tcp(&self) -> bool {
        self.flag(0, 7)
    }

    // record 8 byte 0 bit 2: projector starts paused and sends 0x0016 to resume
    pub fn pause_and_resume(&self) -> bool {
        self.flag(0, 2)
    }

    // no record 10 (MultiPC) = old login 0x0004, like EasyMP 2.86. no capabilities at all: new login, as tested
    pub fn old_dialect(&self) -> bool {
        self.multi_pc.is_none() && !self.flags.is_empty()
    }

    // frame size to send: record 3 when sane (EB-536Wi 1280x800, RESEARCHLAB 1024x768), else 1024x768.
    // bounded, since it comes off the network and sizes every frame buffer
    pub fn frame_size(&self) -> (u16, u16) {
        self.frame
            .filter(|&(w, h)| (320..=1920).contains(&w) && (200..=1200).contains(&h))
            .unwrap_or((crate::STREAM_W as u16, crate::STREAM_H as u16))
    }

    // one flag bit; missing byte = no
    fn flag(&self, byte: usize, bit: u8) -> bool {
        self.flags.get(byte).is_some_and(|b| b >> bit & 1 == 1)
    }

    // projector reports two-way tcp keep-alive (record 8 byte 3 bit 0). log only: iProjection 4.10 sends
    // 0x000A whatever this says
    pub fn two_way_keepalive(&self) -> bool {
        self.flag(3, 0)
    }

    // audio format iProjection picks: encoding 2 if listed, else encoding 1 (or its zero default when the
    // record lists neither). none = no audio record; LibreMP then keeps RESEARCHLAB's format
    pub fn audio_format(&self) -> Option<AudioFormat> {
        if self.audio.is_empty() {
            return None;
        }
        let param = |enc: u8| self.audio.iter().find(|a| a.0 == enc).map(|a| a.1);
        Some(match param(2) {
            Some(p) => AudioFormat {
                rate: if p >> 6 & 1 == 1 { 44100 } else if p >> 5 & 1 == 1 { 22050 } else { 11025 },
                bits: if p >> 3 & 1 == 1 { 16 } else { 8 },
                channels: if p >> 1 & 1 == 1 { 2 } else { 1 },
                rawex: true,
            },
            None => {
                let p = param(1).unwrap_or(0);
                AudioFormat {
                    rate: AUDIO_RATES[(p >> 2 & 7) as usize],
                    bits: if p >> 1 & 1 == 1 { 16 } else { 8 },
                    channels: if p & 1 == 1 { 2 } else { 1 },
                    rawex: false,
                }
            }
        })
    }

    // login byte 23 (SendEconConnect bVar37): 1 pause/resume, 2 audio on, 8 picture-control auth.
    // no record 8 = RESEARCHLAB's 0x0b, the only value tested without one
    pub fn connect_flags(&self, audio_on: bool) -> u8 {
        if self.flags.is_empty() {
            return 0x0b;
        }
        self.flag(0, 2) as u8 | (audio_on as u8) << 1 | (self.flag(3, 7) as u8) << 3
    }

    // projector can encrypt (des, aes, aes-ep-ctr); libremp sends plain, like iprojection default
    pub fn encryption(&self) -> (bool, bool, bool) {
        (self.flag(1, 0), self.flag(1, 1), self.flag(1, 2))
    }

    // projector can show a keyword on screen
    pub fn display_keyword(&self) -> bool {
        self.flag(2, 6)
    }
}

// name + mac from registration reply, like windows client
pub fn parse_registration_response(data: &[u8]) -> ProjectorIdentity {
    let nonzero = |b: &[u8]| -> Option<[u8; 6]> {
        let m: [u8; 6] = b.try_into().ok()?;
        (m != [0; 6]).then_some(m)
    };
    let mut id = ProjectorIdentity::default();
    let mut info_mac = None;
    for (cmd, p) in eemp_messages(data) {
        if cmd == CMD_REGISTER_MAC {
            id.caps = ProjectorCaps::parse(&p);
        }
        match cmd {
            CMD_REGISTER_INFO if p.len() >= 36 => {
                let name: Vec<u8> = p[4..36].iter().copied().take_while(|&b| b != 0).collect();
                if !name.is_empty() {
                    id.name = Some(name);
                }
                if p.len() >= 54 {
                    info_mac = nonzero(&p[48..54]);
                }
            }
            CMD_REGISTER_MAC if p.len() >= 6 => id.mac = nonzero(&p[..6]).or(id.mac),
            _ => {}
        }
    }
    id.mac = id.mac.or(info_mac);
    id
}

// login (0x0101), byte-same as windows w/o keyword for RESEARCHLAB. ponytail: keyword spot from rhino pin tool,
// untested on keyword hardware. fields 0x0F/0x0D/0x26 follow the projector's record 10 like iProjection
// (CEconProjectionClientNSC10::SendEconConnect); a wrong 0x0D gets 0x0103 "mpp version" back
pub fn auth_payload(
    my_ip: Ipv4Addr,
    proj_ip: Ipv4Addr,
    mac: &[u8; 6],
    name: &[u8],
    keyword: Option<&str>,
    caps: &ProjectorCaps,
) -> Vec<u8> {
    let my = my_ip.octets();
    let proj = proj_ip.octets();
    let tlv = |tag: u32, vals: &[u32]| -> Vec<u8> {
        let mut t = tag.to_le_bytes().to_vec();
        t.extend_from_slice(&(vals.len() as u32 * 4).to_le_bytes());
        vals.iter().for_each(|v| t.extend_from_slice(&v.to_le_bytes()));
        t
    };

    // items: UserID 5 (ip, 0x0C=0, 0x01="PC", 0x0B=0, 0x1C empty; 0x0B is a fixed tag, not a length),
    // projector list (one entry: mac, ip, name), max users, mpp version, delivery flags
    let mut items: Vec<Vec<u8>> = Vec::new();
    let mut user = hex::decode("05000000380000000200000004000000").unwrap();
    user.extend_from_slice(&my);
    user.extend_from_slice(&hex::decode("0c0000000400000000000000010000000400000050004300").unwrap());
    user.extend_from_slice(&hex::decode("0b00000004000000000000001c00000000000000").unwrap());
    items.push(user);
    let mut list = hex::decode("040000003600000001000000030000002a000000").unwrap();
    list.extend_from_slice(mac);
    list.extend_from_slice(&proj);
    let mut name_buf = [0u8; 32];
    let n = name.len().min(32);
    name_buf[..n].copy_from_slice(&name[..n]);
    list.extend_from_slice(&name_buf);
    items.push(list);
    let multi = caps.multi_pc.unwrap_or_default();
    // ponytail: 50 = RESEARCHLAB's value when a projector sends no record 10; iProjection always has one
    items.push(tlv(0x0f, &[caps.multi_pc.map_or(0x32, |m| m.max_users as u32)]));
    if multi.flags & 2 != 0 {
        items.push(tlv(0x0d, &[multi.max_version.min(3) as u32]));
    }
    let bit = |b: u8| if multi.flags >> b & 1 == 1 { 0x1000 } else { 0 };
    items.push(tlv(0x26, &[bit(2), bit(3)]));

    let body: usize = items.iter().map(Vec::len).sum();
    let mut p = eemp_header(my_ip, 0x0101, (74 + 4 + body) as u32);
    // connect header (CEasyCommand::MakeReqConnect): 23 flags, 44 audio on, 45 audio format; rest as windows sent
    let mut head =
        hex::decode("0101000000380f000000000000ffffff0000000000020f0b0004000320200001ff00ff00ff00000810000000010e0000").unwrap();
    let audio = audio_format(caps);
    head[23] = caps.connect_flags(true);
    head[44] = 1;
    head[45] = audio.login_code();
    p.extend_from_slice(&head);
    p.extend_from_slice(mac);
    let mut keyword_field = [0u8; 16];
    if let Some(k) = keyword {
        let b = k.as_bytes();
        let n = b.len().min(16);
        keyword_field[..n].copy_from_slice(&b[..n]);
    }
    p.extend_from_slice(&keyword_field);
    p.extend_from_slice(&proj);
    // ext section (GetCreateExtSectionData): u32 total of the items, then the items; no item count
    p.extend_from_slice(&(body as u32).to_le_bytes());
    items.iter().for_each(|i| p.extend_from_slice(i));
    p
}

// client resolution ids (EasyMP 2.86 table 0x10004be0)
const CLIENT_RESOLUTIONS: [(u16, u16); 15] = [
    (640, 480), (800, 600), (1024, 768), (1280, 960), (1280, 1024), (1400, 1050), (1280, 768), (1280, 800),
    (1440, 900), (1600, 1200), (1920, 1200), (1920, 1080), (1280, 720), (1024, 640), (1024, 576),
];

// old login 0x0004 (2.86 MakeReqConnect 0x1008e8a0): same 48-byte head as 0x0101 with the pc netmask at 13 and
// gateway at 17, one 26-byte record (mac, keyword, projector ip), then a flat ext section (no item count) with
// the client resolution items when record 11 asks. byte-same as windows vs PowerLite 4650
pub fn auth_payload_old(
    my_ip: Ipv4Addr,
    proj_ip: Ipv4Addr,
    mac: &[u8; 6],
    keyword: Option<&str>,
    caps: &ProjectorCaps,
    netmask: Ipv4Addr,
    gateway: Ipv4Addr,
) -> Vec<u8> {
    let mut ext = Vec::new();
    if caps.client_resolution.first().is_some_and(|b| b & 1 == 1) {
        let id = CLIENT_RESOLUTIONS.iter().position(|&r| r == caps.frame_size()).unwrap_or(2) as u8;
        ext.extend_from_slice(&hex::decode("1100000000000000").unwrap());
        ext.extend_from_slice(&hex::decode("0e00000001000000").unwrap());
        ext.push(id);
    }
    // 1-byte head fields left as windows sent them (bytes 5..12 meaning unknown)
    let mut head = hex::decode("0100000000_1c00000000000000_0000000000000000_020100_0004_0003_20200001ff00ff00ff00000810_000000_010c0000".replace('_', "").as_str()).unwrap();
    head[1] = !ext.is_empty() as u8;
    head[13..17].copy_from_slice(&netmask.octets());
    head[17..21].copy_from_slice(&gateway.octets());
    // bit 0 pause/resume, bit 1 audio; old path has no PicConAuth bit
    head[23] = caps.connect_flags(true) & 3;
    // 2.86 takes the first record 7 pair; its parameter is the login code (rate bits 2..4, 16-bit, stereo)
    head[45] = caps.audio.first().map_or(0x0c, |&(_, p)| p & 0x1f);
    let total = head.len() + 26 + if ext.is_empty() { 0 } else { 4 + ext.len() };
    let mut p = eemp_header(my_ip, CMD_AUTH_OLD, total as u32);
    p.extend_from_slice(&head);
    p.extend_from_slice(mac);
    let mut keyword_field = [0u8; 16];
    if let Some(k) = keyword {
        let b = k.as_bytes();
        let n = b.len().min(16);
        keyword_field[..n].copy_from_slice(&b[..n]);
    }
    p.extend_from_slice(&keyword_field);
    p.extend_from_slice(&proj_ip.octets());
    if !ext.is_empty() {
        p.extend_from_slice(&(ext.len() as u32).to_le_bytes());
        p.extend_from_slice(&ext);
    }
    p
}

// reply to projector heartbeat query 0x010E
pub fn response_0x0108(my_ip: Ipv4Addr) -> Vec<u8> {
    let pcap_hex = concat!(
        "45454d5030313030c0a858020801000048010000",
        "0001000000000000000000000000000000000000",
        "00000000000000000000000000000000000000000000000000000000",
        "1401000005000000380000000200000004000000",
        "c0a858020c00000004000000010000000100000004000000",
        "500043000b00000004000000000000001c00000000000000",
        "07000000440000000100000005000000380000000200000004000000",
        "c0a858020c00000004000000010000000100000004000000",
        "500043000b00000004000000000000001c00000000000000",
        "08000000800000000400000005000000380000000200000004000000",
        "c0a858020c00000004000000010000000100000004000000",
        "500043000b00000004000000010100001c00000000000000",
        "000000000c000000020000000400000002000000",
        "000000000c000000020000000400000003000000",
        "000000000c000000020000000400000004000000",
    );
    let mut raw = hex::decode(pcap_hex).unwrap();
    let old_ip: [u8; 4] = [192, 168, 88, 2];
    let new_ip = my_ip.octets();
    let mut i = 0;
    while i + 3 < raw.len() {
        if raw[i..i + 4] == old_ip {
            raw[i..i + 4].copy_from_slice(&new_ip);
            i += 4;
        } else {
            i += 1;
        }
    }
    raw
}

// video port channel init (0 = video, 1 = aux audio)
fn video_init(my_ip: Ipv4Addr, channel: u8) -> Vec<u8> {
    let o = my_ip.octets();
    let mut p = Vec::with_capacity(36);
    p.extend_from_slice(b"EPRD0600");
    p.extend_from_slice(&o);
    p.extend_from_slice(&hex::decode("0000000010000000d0000000").unwrap());
    p.extend_from_slice(&[o[3], o[2], o[1], o[0]]);
    p.push(channel);
    p.extend_from_slice(&[0u8; 7]);
    p
}

// aux header: 0xC9 + size
fn aux_header(size: u32) -> Vec<u8> {
    let mut h = Vec::with_capacity(5);
    h.push(0xC9);
    h.write_u32::<LittleEndian>(size).unwrap();
    h
}

// ─── Protocol Client ─────────────────────────────────────────────────────────

pub struct EpsonClient {
    pub my_ip: Ipv4Addr,
    pub proj_ip: Ipv4Addr,
    pub name: String,
    pub caps: ProjectorCaps,
    pub s_auth: TcpStream,
    pub s_video: TcpStream,
    pub s_aux: TcpStream,
    // pcm format of the audio channel
    pub audio: AudioFormat,
    // control bytes not yet a whole message
    ctl: EempBuf,
    // keep-alive clock: login time, then last control send once the first 0x000A went out
    keepalive_base: Instant,
    keepalive_started: bool,
    // old dialect (0x0004 login): no 0x0108 status replies, no silent audio, 0x000A every 5 s
    pub old_dialect: bool,
    // projector paused the picture (0x0016 cmd 1) till it resumes (cmd 0 or 3)
    pub paused: bool,
}

impl EpsonClient {
    // full easymp handshake. password + ssid only fallbacks; ip override tried first
    pub fn connect(
        password: &str,
        ssid: &str,
        proj_ip_override: Option<Ipv4Addr>,
        keyword: Option<&str>,
        dialect: Dialect,
    ) -> io::Result<Self> {
        // ── 1. Registration: find the projector on the first address that answers
        let mut candidates = projector_candidates(proj_ip_override);
        logln!("[*] 1. Looking for the projector on port {PORT_CONTROL}: {candidates:?}");
        logln!("[net] address given: {proj_ip_override:?}, default gateways: {:?}", default_gateways());
        let first_answer = |ips: &[Ipv4Addr]| {
            ips.iter().find_map(|ip| match open(*ip, PORT_CONTROL) {
                Ok(s) => Some((*ip, s)),
                Err(e) => {
                    logln!("[*]    {ip}: {e}");
                    None
                }
            })
        };
        let mut found = first_answer(&candidates);
        // no answer on the usual addresses: ask the network, like iProjection's udp broadcast search
        if found.is_none() {
            logln!("[*]    No answer there; searching by UDP broadcast like iProjection...");
            let dests: Vec<SocketAddr> =
                broadcast_addresses().into_iter().map(|b| SocketAddr::from((b, PORT_CONTROL))).collect();
            let hits: Vec<Ipv4Addr> = udp_search(PORT_CONTROL, &dests, SEARCH_WAIT)
                .into_iter()
                .map(|(ip, _)| ip)
                .filter(|ip| !candidates.contains(ip))
                .collect();
            found = first_answer(&hits);
            candidates.extend(hits);
        }
        let (proj_ip, mut s_reg) = found.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("no Epson projector answered on port {PORT_CONTROL} (tried {candidates:?})"),
            )
        })?;
        // our ip on interface that reach projector
        let my_ip = match s_reg.local_addr()?.ip() {
            IpAddr::V4(ip) => ip,
            IpAddr::V6(_) => return Err(io::Error::new(io::ErrorKind::Unsupported, "IPv6 is not supported")),
        };
        logln!("[*] Local IP: {my_ip}, Projector: {proj_ip}");

        send(&mut s_reg, "0x0002 search request", &registration_payload(my_ip))?;
        let mut reg = recv_one(&mut s_reg, Duration::from_secs(5));
        reg.extend(recv_one(&mut s_reg, Duration::from_secs(1)));
        logln!("[+]    Registration reply: {} bytes", reg.len());
        let id = parse_registration_response(&reg);
        log_registration(&reg, &id);
        drop(s_reg);

        let given_mac = mac_from_hex(password);
        let mac = match (id.mac, given_mac) {
            (Some(m), g) => {
                if g.is_some_and(|g| g != m) {
                    logln!("[*]    Note: password is not the projector MAC; using the MAC the projector reported.");
                }
                m
            }
            (None, Some(g)) => g,
            (None, None) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "projector did not report its MAC, and --password is not a 12-hex-digit MAC",
                ))
            }
        };
        let name = id.name.clone().unwrap_or_else(|| {
            ssid.rsplit_once('-').map_or(ssid, |(n, _)| n).as_bytes().to_vec()
        });
        logln!(
            "[+]    Projector: '{}' MAC {}",
            String::from_utf8_lossy(&name),
            mac.iter().map(|b| format!("{b:02x}")).collect::<String>()
        );
        logln!(
            "[*]    Wi-Fi password given: {} chars, is a 12-hex MAC: {}, same as projector MAC: {}",
            password.len(),
            given_mac.is_some(),
            given_mac.is_some_and(|g| g == mac)
        );
        log_caps(&id.caps);
        std::thread::sleep(Duration::from_millis(100));

        // ── 2. Authentication ────────────────────────────────────────────
        let old = dialect.old(&id.caps);
        logln!("[*]    Authenticating ({}, projector type {dialect:?})...", if old { "old login 0x0004" } else { "login 0x0101" });
        let mut s_auth = open(proj_ip, PORT_CONTROL)?;
        let mut ctl = EempBuf::default();
        let gateway = default_gateways().first().copied().unwrap_or(Ipv4Addr::UNSPECIFIED);
        let login_with = |k: Option<&str>| {
            if old {
                auth_payload_old(my_ip, proj_ip, &mac, k, &id.caps, local_netmask(my_ip), gateway)
            } else {
                auth_payload(my_ip, proj_ip, &mac, &name, k, &id.caps)
            }
        };
        let login = login_with(keyword);
        match keyword {
            // log shows keyword field as zeros; real keyword never written down
            Some(k) => {
                let shown = login_with(None);
                logln!("[eemp] -> login with keyword ({} chars, redacted), {} bytes: {}", k.len(), login.len(), crate::log::hex(&shown));
                s_auth.write_all(&login)?;
            }
            None => send(&mut s_auth, "login", &login)?,
        }
        if !fill(&mut s_auth, &mut ctl, Duration::from_secs(5)) {
            logln!("[*]    No auth reply (projector may be busy)");
        }
        let mut msgs = ctl.take();
        // login reply flag bit 3: projector wants the 36-byte identifier on 3621 (NSC10 AnalyzeEconData PJCON:0x7a14c
        // reads 0x0102 byte 5; the old path reads 0x0005 byte 0x26). no reply seen: send it, as before
        let (ok_cmd, flag_at) = if old { (CMD_AUTH_OK_OLD, 0x26) } else { (CMD_AUTH_OK, 5) };
        let identifier = msgs.iter().find(|(c, _)| *c == ok_cmd).is_none_or(|(_, p)| p.get(flag_at).is_some_and(|b| b & 8 != 0));
        // 0x0102 / 0x0005 = accepted (iProjection reads no status byte in them)
        for (cmd, p) in &msgs {
            logln!("[+]    Auth reply cmd=0x{cmd:04x}, {} bytes", p.len() + 20);
            if let Some(why) = refusal(*cmd, p) {
                logln!("[-]    Login refused (0x{cmd:04x}): {why}");
                let keyword = keyword_refusal(*cmd, p);
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, Refusal { keyword, why }));
            }
        }

        // iProjection starts its keep-alive clock when the login is accepted (e_cmd_started_session)
        let login_at = Instant::now();

        // ── 3. Post-auth handshake: answer queries till 0x0110 (new path only) ──
        logln!("[*]    Post-auth handshake...");
        let (mut ready, mut stream_go) = (false, false);
        for _ in 0..if old { 0 } else { 10 } {
            for cmd in answer_queries(&mut s_auth, my_ip, std::mem::take(&mut msgs))? {
                match cmd {
                    CMD_STATUS_QUERY => logln!("[+]    Sent 0x0108 response"),
                    CMD_READY => ready = true,
                    CMD_STREAM_GO => stream_go = true,
                    _ => {}
                }
            }
            if ready || !fill(&mut s_auth, &mut ctl, Duration::from_secs(3)) {
                break;
            }
            msgs = ctl.take();
        }
        if ready {
            logln!("[+]    Received 0x0110 'Ready to Stream'!");
        } else if !old {
            logln!("[*]    No explicit ready signal, continuing...");
        }

        // ── 4. Open video channels ───────────────────────────────────────
        logln!("[*] 2. Opening video channels on port {PORT_VIDEO}...");
        std::thread::sleep(Duration::from_millis(300));
        let mut s_video = open(proj_ip, PORT_VIDEO)?;
        let mut s_aux = open(proj_ip, PORT_VIDEO)?;
        if identifier {
            send(&mut s_video, "video channel identifier", &video_init(my_ip, 0))?;
            send(&mut s_aux, "aux channel identifier", &video_init(my_ip, 1))?;
        }
        logln!("[+]    Video and aux channels open (identifier sent: {identifier})");

        // ── 5. Wait for 0x0016 ───────────────────────────────────────────
        // old path waits only when record 8 has PauseAndResume (2.86 state 8), and keeps 0x000A going meanwhile
        let wait_go = !old || id.caps.pause_and_resume();
        logln!("[*] 3. Waiting for 0x0016 streaming signal: {wait_go}");
        let deadline = Instant::now() + Duration::from_secs(10);
        while wait_go && !stream_go {
            let left = deadline.saturating_duration_since(Instant::now());
            if old && !left.is_zero() {
                send(&mut s_auth, "0x000A keep-alive", &eemp_header(my_ip, CMD_KEEPALIVE, 0))?;
            }
            let chunk = if old { left.min(KEEPALIVE_EVERY_OLD) } else { left };
            if left.is_zero() || !fill(&mut s_auth, &mut ctl, chunk) {
                if old && Instant::now() < deadline {
                    continue;
                }
                logln!("[*]    No 0x0016 received, continuing...");
                break;
            }
            for cmd in answer_queries(&mut s_auth, my_ip, ctl.take())? {
                logln!("[+]    Received cmd=0x{cmd:04x}");
                stream_go |= cmd == CMD_STREAM_GO;
            }
        }

        // ── 6. Warmup buffers ────────────────────────────────────────────
        // windows' first audio packets: 165 ms, 60 ms, 40 ms (7276/2646/1764 bytes at 44100 B/s).
        // 2.86 sends no audio until the sound driver has data, and a silent pc has none
        let audio = audio_format(&id.caps);
        logln!("[*] 4. Sending warmup buffers ({audio:?}, {} B/s, silence byte 0x{:02x}): {}", audio.bytes_per_sec(), audio.silence(), !old);
        for ms in if old { &[][..] } else { &[165, 60, 40][..] } {
            s_aux.write_all(&audio_packet(&audio, audio.bytes_for_ms(*ms)))?;
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(500));

        logln!("\n[+] BINGO! Ready for video stream!");
        let name = String::from_utf8_lossy(&name).into_owned();
        Ok(EpsonClient {
            my_ip,
            proj_ip,
            name,
            caps: id.caps,
            s_auth,
            s_video,
            s_aux,
            audio,
            ctl,
            keepalive_base: login_at,
            keepalive_started: false,
            old_dialect: old,
            paused: false,
        })
    }

    // goodbye (0x0104) like windows. wait for 0x0105 before close: projector answers in ~1.2 s, and closing
    // first makes kernel send reset, so projector thinks link died and keeps last picture up
    pub fn disconnect(&mut self) {
        if let Err(e) = send(&mut self.s_auth, "0x0104 goodbye", &eemp_header(self.my_ip, CMD_DISCONNECT, 0)) {
            logln!("[-] Goodbye not sent: {e}");
            return;
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut seen: Vec<u32> = Vec::new();
        while !seen.contains(&CMD_DISCONNECT_OK) {
            let left = deadline.saturating_duration_since(Instant::now());
            if !fill(&mut self.s_auth, &mut self.ctl, left.max(Duration::from_millis(1))) {
                break; // timeout or closed
            }
            seen.extend(self.ctl.take().into_iter().map(|(c, _)| c));
        }
        logln!("[*] Goodbye reply: {:?}", seen.iter().map(|c| format!("0x{c:04x}")).collect::<Vec<_>>());
    }

    // control upkeep, call often: answer heartbeat queries or projector resets after ~50 s, and send
    // 0x000A keep-alive when projector wants it. nonblocking read: on windows a timed-out read breaks socket
    pub fn service_control(&mut self) -> io::Result<()> {
        let mut chunk = [0u8; 4096];
        self.s_auth.set_nonblocking(true)?;
        let read = loop {
            match self.s_auth.read(&mut chunk) {
                Ok(0) => break Err(io::Error::new(io::ErrorKind::ConnectionAborted, "projector closed the control channel")),
                Ok(n) => {
                    logln!("[eemp] <- {n} bytes: {}", crate::log::hex(&chunk[..n]));
                    self.ctl.push(&chunk[..n])
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break Ok(()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => break Err(e),
            }
        };
        self.s_auth.set_nonblocking(false)?;
        read?;
        let msgs = self.ctl.take();
        for (cmd, p) in &msgs {
            let ended = matches!(*cmd, CMD_DISCONNECT_OK | CMD_TERMINATED).then(|| "The projector ended the session.".to_string());
            if let Some(why) = refusal(*cmd, p).or(ended) {
                return Err(io::Error::new(io::ErrorKind::ConnectionAborted, why));
            }
            // 0x0016 u32 @4: 1 = pause, 0 / 3 = resume (CEconProjectionClient 0x0016 handler)
            if *cmd == CMD_STREAM_GO {
                self.paused = p.get(4..8) == Some(&[1, 0, 0, 0][..]);
                logln!("[*] Projector {} the picture", if self.paused { "paused" } else { "resumed" });
            }
        }
        if msgs.iter().any(|(c, _)| *c == CMD_STATUS_QUERY) {
            self.sent_control();
        }
        answer_queries(&mut self.s_auth, self.my_ip, msgs)?;
        let every = if self.old_dialect { KEEPALIVE_EVERY_OLD } else { KEEPALIVE_EVERY };
        if self.keepalive_base.elapsed() >= every {
            send(&mut self.s_auth, "0x000A keep-alive", &eemp_header(self.my_ip, CMD_KEEPALIVE, 0))?;
            self.keepalive_started = true;
            self.keepalive_base = Instant::now();
        }
        Ok(())
    }

    // any control send after the first keep-alive restarts its 15 s clock (CKeepAlive::UpdateSendPJKeepAliveTime)
    fn sent_control(&mut self) {
        if self.keepalive_started {
            self.keepalive_base = Instant::now();
        }
    }

    // one control message outside the query/answer flow (the 30 s status reply)
    pub fn send_control(&mut self, what: &str, bytes: &[u8]) -> io::Result<()> {
        send(&mut self.s_auth, what, bytes)?;
        self.sent_control();
        Ok(())
    }

    // 100 ms of silence on the audio channel: 60 ms + 40 ms packets, like windows (2646 + 1764 at 44100 B/s).
    // none on the old path, like 2.86 with a silent pc
    pub fn send_audio_slice(&mut self) -> io::Result<()> {
        if self.old_dialect {
            return Ok(());
        }
        for ms in [60, 40] {
            self.s_aux.write_all(&audio_packet(&self.audio, self.audio.bytes_for_ms(ms)))?;
        }
        Ok(())
    }
}

// why a control message ends the login or session, none = it does not. 0x0103 / 0x0111 (new path),
// 0x0008 / 0x0009 / 0x000D (old path, 2.86 CEconProjectionClientNSC); category u32 @4, cause u32 @8
fn refusal(cmd: u32, p: &[u8]) -> Option<String> {
    let word = |at: usize| p.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    match cmd {
        CMD_AUTH_REJECT => Some(reject_reason(word(4), word(8))),
        CMD_DISCONNECT_CLIENT | CMD_PICTURE_STOP => Some(format!(
            "The projector ended the connection (category {}, cause {}). Another device may be presenting.",
            word(4),
            word(8)
        )),
        CMD_INTERRUPTED => Some("Another computer took over the projector.".into()),
        CMD_CLIENT_ERROR => Some("The projector refused the connection. If it shows a Projector Keyword, enter it.".into()),
        _ => None,
    }
}

// login dialect. auto: record 10 decides (ProjectorCaps::old_dialect); new / old: user override in settings
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Dialect {
    #[default]
    Auto,
    New,
    Old,
}

impl Dialect {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "new" => Some(Self::New),
            "old" => Some(Self::Old),
            _ => None,
        }
    }

    // true = old login 0x0004 (EasyMP 2.86 path)
    pub fn old(self, caps: &ProjectorCaps) -> bool {
        match self {
            Self::Auto => caps.old_dialect(),
            Self::New => false,
            Self::Old => true,
        }
    }
}

// login refused. keyword = a Projector Keyword may fix it (0x0103 category 4 cause 3, or old-path 0x000D)
#[derive(Debug)]
pub struct Refusal {
    pub keyword: bool,
    pub why: String,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

impl std::error::Error for Refusal {}

fn keyword_refusal(cmd: u32, p: &[u8]) -> bool {
    let word = |at: usize| p.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    cmd == CMD_CLIENT_ERROR || (cmd == CMD_AUTH_REJECT && (word(4), word(8)) == (4, 3))
}

// words for a 0x0103 refusal; category/cause table from iProjection (PJCON FUN_1802342d0 + EMP_MPP ErrorCode)
pub fn reject_reason(category: u32, cause: u32) -> String {
    let why = match (category, cause) {
        (4, 1) => "too many computers are already connected to it",
        (4, 2) => "it is mirroring another device",
        (4, 3) => "the Projector Keyword is wrong or missing. If it shows a 4-digit keyword, enter it",
        (4, 4) => "another user is connected",
        (4, 5 | 6) => "its current projection mode does not allow this connection",
        (4, 7) => "a computer with the same user ID is already connected",
        (4, 8) => "it does not accept the protocol version LibreMP offered",
        (3, _) => "it needs a newer version of the app",
        _ => "of an error on its side",
    };
    format!("The projector refused the connection because {why} (category {category}, cause {cause}).")
}

// RESEARCHLAB's audio (encoding 2, 22.05 kHz 16-bit mono), proven on hardware; used when a projector sends no record 7
pub const RESEARCHLAB_AUDIO: AudioFormat = AudioFormat { rate: 22050, bits: 16, channels: 1, rawex: true };

// audio format for this projector, RESEARCHLAB's when it lists none
pub fn audio_format(caps: &ProjectorCaps) -> AudioFormat {
    caps.audio_format().unwrap_or(RESEARCHLAB_AUDIO)
}

// one audio packet: 0xC9 + u32 le length + pcm (PJCON FUN_18024f050)
pub fn audio_packet(fmt: &AudioFormat, len: usize) -> Vec<u8> {
    let mut p = aux_header(len as u32);
    p.resize(5 + len, fmt.silence());
    p
}

// say what projector reported, so field logs show why tiles or size differ
fn log_caps(c: &ProjectorCaps) {
    let (des, aes, ctr) = c.encryption();
    logln!(
        "[+]    Capabilities: frame {:?}, max tile {:?}, two-way keep-alive {}, encryption des={des} aes={aes} aes-ctr={ctr} (LibreMP sends plain), shows keyword {}",
        c.frame,
        c.max_tile,
        c.two_way_keepalive(),
        c.display_keyword(),
    );
    logln!(
        "[+]    Audio record (7): {:?}; audio sent as {:?} (login code 0x{:02x}{}); connect flags 0x{:02x}",
        c.audio,
        audio_format(c),
        audio_format(c).login_code(),
        if c.audio.is_empty() { ", RESEARCHLAB default" } else { "" },
        c.connect_flags(true)
    );
    logln!(
        "[+]    Multi-PC record (10): {:?}; login sends mpp version {}",
        c.multi_pc,
        c.multi_pc.filter(|m| m.flags & 2 != 0).map_or("none".into(), |m| m.max_version.min(3).to_string())
    );
    if c.frame.is_some_and(|f| f != c.frame_size()) {
        logln!("[!]    Projector frame size {:?} is out of range; LibreMP sends {:?}.", c.frame, c.frame_size());
    }
    logln!("[+]    Function flags {}: {:?}", crate::log::hex(&c.flags), c.named_flags());
    if c.flags.is_empty() {
        logln!("[!]    Projector sent no function flags (capability record 8). It may be an older model.");
    } else if !c.unidirectional_tcp() {
        logln!(
            "[!]    Projector does not report UniDirectionalTCPConnect (flag byte 0 bit 7); RESEARCHLAB does. \
             iProjection also listens on TCP {PORT_CONTROL} on the PC; the call-back catcher logs any call that arrives."
        );
    }
}

// whole registration reply, message by message, and every capability record, so field logs show new layouts
fn log_registration(reg: &[u8], id: &ProjectorIdentity) {
    logln!("[+]    Registration reply bytes: {}", crate::log::hex(reg));
    for (cmd, p) in eemp_messages(reg) {
        logln!("[+]    0x{cmd:04x} {} payload {} bytes: {}", cmd_name(cmd), p.len(), crate::log::hex(&p));
        if cmd == CMD_REGISTER_INFO {
            logln!("[+]    projector info bytes 36..48: {}", p.get(36..48).map(crate::log::hex).unwrap_or_default());
        }
        if cmd == CMD_REGISTER_MAC {
            for (kind, data) in ProjectorCaps::records(&p) {
                logln!("[+]      capability record type {kind}, {} bytes: {}", data.len(), crate::log::hex(data));
            }
        }
    }
    logln!(
        "[+]    Parsed: name {:?}, mac {:?}",
        id.name.as_ref().map(|n| String::from_utf8_lossy(n).into_owned()),
        id.mac.map(|m| crate::log::hex(&m))
    );
}

// listens on tcp while casting and logs anyone who calls in. iProjection always runs a tcp 3620
// listener on the pc too; this shows if a projector ever uses it. logs only, never answers.
// udp 3620 stays free for the search, which logs every datagram it gets
pub struct CallbackCatcher {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    seen: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    thread: Option<std::thread::JoinHandle<()>>,
    pub tcp_port: Option<u16>,
}

impl CallbackCatcher {
    // bind on all addresses; a port already taken is logged and skipped. `hide` bytes show as '*' in the log
    pub fn start(port: u16, hide: Vec<Vec<u8>>) -> Self {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};
        let tcp = std::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).and_then(|l| l.set_nonblocking(true).map(|_| l));
        let tcp = tcp.inspect_err(|e| logln!("[catch] tcp port {port} not opened: {e}")).ok();
        let tcp_port = tcp.as_ref().and_then(|l| l.local_addr().ok()).map(|a| a.port());
        logln!("[catch] listening for projector call-backs: tcp {tcp_port:?} (a firewall can still block them)");
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (s, log) = (stop.clone(), seen.clone());
        let shown = move |b: &[u8]| {
            let mut b = b.to_vec();
            for h in hide.iter().filter(|h| !h.is_empty()) {
                while let Some(at) = b.windows(h.len()).position(|w| w == h.as_slice()) {
                    b[at..at + h.len()].fill(b'*');
                }
            }
            crate::log::hex(&b)
        };
        let note = move |line: String| {
            logln!("[catch] {line}");
            log.lock().unwrap_or_else(|p| p.into_inner()).push(line);
        };
        let thread = std::thread::Builder::new()
            .name("callback-catcher".into())
            .spawn(move || {
                let mut buf = vec![0u8; 65536];
                while !s.load(Ordering::Relaxed) {
                    if let Some(Ok((mut c, peer))) = tcp.as_ref().map(|l| l.accept()) {
                        // ponytail: one caller at a time, up to 3 s each; fine for a diagnostic
                        let _ = c.set_nonblocking(false);
                        let _ = c.set_read_timeout(Some(Duration::from_secs(1)));
                        let mut got = Vec::new();
                        for _ in 0..3 {
                            match c.read(&mut buf) {
                                Ok(n) if n > 0 => got.extend_from_slice(&buf[..n]),
                                _ => break,
                            }
                        }
                        note(format!("tcp call from {peer}, sent {} bytes: {}", got.len(), shown(&got)));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            })
            .ok();
        CallbackCatcher { stop, seen, thread, tcp_port }
    }

    // one line per call caught so far
    pub fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl Drop for CallbackCatcher {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        logln!("[catch] stopped, {} call(s) caught", self.seen().len());
    }
}


// send video frame bytes
pub fn send_frame(stream: &mut TcpStream, data: &[u8]) -> io::Result<()> {
    stream.write_all(data)
}

// ─── eprd frame builder ─────────────────────────────────────────────────────

// META display config (CProjectorNetwork::ChangeConfiguration): only when record 8 byte 0 bit 1
// (DynamicResolutionChange). 46-byte 0xCC with pc size and picture box when record 8 byte 3 bit 2, else
// 24-byte 0xC8. 32 bpp, rgb 8:8:8 at shifts 16/8/0. all sizes u16 be
pub fn meta_block(caps: &ProjectorCaps, frame: (u16, u16), pc: (u16, u16), pic: (u16, u16, u16, u16)) -> Option<Vec<u8>> {
    if !caps.flag(0, 1) {
        return None;
    }
    let long = caps.flag(3, 2);
    let mut m = vec![if long { 0xcc } else { 0xc8 }, 0, 0, 0];
    m.extend_from_slice(&frame.0.to_be_bytes());
    m.extend_from_slice(&frame.1.to_be_bytes());
    m.extend_from_slice(&[0x20, 0x20, 0x00, 0x01, 0xff, 0x00, 0xff, 0x00, 0xff, 0x00, 0x10, 0x08, 0, 0, 0, 0]);
    if long {
        for v in [pc.0, pc.1, pic.0, pic.1, pic.2, pic.3] {
            m.extend_from_slice(&v.to_be_bytes());
        }
        m.extend_from_slice(&[0; 10]);
    }
    Some(m)
}

// one jpeg tile + place (16-byte descriptor on wire)
pub struct VideoTile<'a> {
    pub jpeg: &'a [u8],
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

// jpeg length as projector reads it: 0x90 + 3-byte varint. wrong length = projector drops stream
fn jpeg_len_tag(n: usize) -> [u8; 4] {
    [0x90, 0x80 | (n & 0x7f) as u8, 0x80 | (n >> 7 & 0x7f) as u8, (n >> 14 & 0x7f) as u8]
}

// eprd frame from jpeg tiles, byte-same as windows. count field = tile count. meta block first when given
pub fn build_video_frame(my_ip: Ipv4Addr, tiles: &[VideoTile], meta: Option<&[u8]>) -> Vec<u8> {
    let ip = my_ip.octets();
    let mut buf = Vec::with_capacity(16384);

    // meta size is le, unlike video blocks
    if let Some(meta) = meta {
        buf.extend_from_slice(b"EPRD0600");
        buf.extend_from_slice(&ip);
        buf.extend_from_slice(&0u32.to_le_bytes()); // msg_id
        buf.extend_from_slice(&(meta.len() as u32).to_le_bytes());
        buf.extend_from_slice(meta);
    }

    // payload: tile count + per tile 16-byte descriptor + jpeg
    let mut payload = Vec::new();
    payload.extend_from_slice(&(tiles.len() as u32).to_be_bytes());

    for t in tiles {
        payload.extend_from_slice(&t.x.to_be_bytes());
        payload.extend_from_slice(&t.y.to_be_bytes());
        payload.extend_from_slice(&t.w.to_be_bytes());
        payload.extend_from_slice(&t.h.to_be_bytes());
        payload.extend_from_slice(&0x0000_0007u32.to_be_bytes()); // flags
        payload.extend_from_slice(&jpeg_len_tag(t.jpeg.len()));
        payload.extend_from_slice(t.jpeg);
    }

    // jpeg eprd header (size be)
    buf.extend_from_slice(b"EPRD0600");
    buf.extend_from_slice(&ip);
    buf.extend_from_slice(&0u32.to_be_bytes()); // msg_id
    buf.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    buf.extend_from_slice(&payload);

    buf
}

// linux tcp keepalive
#[cfg(target_os = "linux")]
fn enable_tcp_keepalive(stream: &TcpStream) {
    use libc::{setsockopt, SOL_SOCKET, SO_KEEPALIVE, IPPROTO_TCP};
    let fd = stream.as_raw_fd();
    // SAFETY: `fd` is a valid open socket owned by `stream`, which outlives this
    // call. Each option pointer refers to a live stack `c_int` and the passed
    // length is exactly `size_of::<c_int>()`, so setsockopt reads in bounds.
    unsafe {
        let val: libc::c_int = 1;
        setsockopt(fd, SOL_SOCKET, SO_KEEPALIVE,
            &val as *const _ as *const libc::c_void, std::mem::size_of::<libc::c_int>() as u32);
        let idle: libc::c_int = 10;
        setsockopt(fd, IPPROTO_TCP, libc::TCP_KEEPIDLE,
            &idle as *const _ as *const libc::c_void, std::mem::size_of::<libc::c_int>() as u32);
        let interval: libc::c_int = 5;
        setsockopt(fd, IPPROTO_TCP, libc::TCP_KEEPINTVL,
            &interval as *const _ as *const libc::c_void, std::mem::size_of::<libc::c_int>() as u32);
        let count: libc::c_int = 3;
        setsockopt(fd, IPPROTO_TCP, libc::TCP_KEEPCNT,
            &count as *const _ as *const libc::c_void, std::mem::size_of::<libc::c_int>() as u32);
    }
}

// macos tcp keepalive (TCP_KEEPALIVE, not KEEPIDLE)
#[cfg(target_os = "macos")]
fn enable_tcp_keepalive(stream: &TcpStream) {
    use libc::{setsockopt, SOL_SOCKET, SO_KEEPALIVE, IPPROTO_TCP};
    let fd = stream.as_raw_fd();
    // SAFETY: `fd` is a valid open socket owned by `stream`, which outlives this
    // call. Each option pointer refers to a live stack `c_int` and the passed
    // length is exactly `size_of::<c_int>()`, so setsockopt reads in bounds.
    unsafe {
        let val: libc::c_int = 1;
        setsockopt(fd, SOL_SOCKET, SO_KEEPALIVE,
            &val as *const _ as *const libc::c_void, std::mem::size_of::<libc::c_int>() as u32);
        // macOS uses TCP_KEEPALIVE = 0x10 instead of TCP_KEEPIDLE
        let idle: libc::c_int = 10;
        setsockopt(fd, IPPROTO_TCP, 0x10, // TCP_KEEPALIVE
            &idle as *const _ as *const libc::c_void, std::mem::size_of::<libc::c_int>() as u32);
        let interval: libc::c_int = 5;
        setsockopt(fd, IPPROTO_TCP, libc::TCP_KEEPINTVL,
            &interval as *const _ as *const libc::c_void, std::mem::size_of::<libc::c_int>() as u32);
        let count: libc::c_int = 3;
        setsockopt(fd, IPPROTO_TCP, libc::TCP_KEEPCNT,
            &count as *const _ as *const libc::c_void, std::mem::size_of::<libc::c_int>() as u32);
    }
}

// windows tcp keepalive
#[cfg(target_os = "windows")]
fn enable_tcp_keepalive(stream: &TcpStream) {
    use winapi::um::winsock2::setsockopt;
    use winapi::shared::ws2def::{SOL_SOCKET, SO_KEEPALIVE};
    let sock = stream.as_raw_socket() as usize;
    // SAFETY: `sock` is a valid open socket owned by `stream`, which outlives this
    // call. The option pointer refers to a live stack `i32` and the passed length
    // is exactly `size_of::<i32>()`, so setsockopt reads in bounds.
    unsafe {
        let val: i32 = 1;
        setsockopt(sock, SOL_SOCKET, SO_KEEPALIVE,
            &val as *const _ as *const i8, std::mem::size_of::<i32>() as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // record 3 drives the frame; missing or silly sizes fall back to 1024x768
    #[test]
    fn frame_size_from_record_3() {
        let caps = |frame| ProjectorCaps { frame, ..Default::default() };
        assert_eq!(caps(Some((1280, 800))).frame_size(), (1280, 800));
        assert_eq!(caps(Some((1024, 768))).frame_size(), (1024, 768));
        assert_eq!(caps(None).frame_size(), (1024, 768));
        assert_eq!(caps(Some((0, 0))).frame_size(), (1024, 768));
        assert_eq!(caps(Some((65535, 65535))).frame_size(), (1024, 768));
    }

    // projector info reply (0x0003) the way a projector frames it
    fn info_reply(name: &[u8]) -> Vec<u8> {
        let mut p = vec![1, 0, 0, 0];
        let mut n = [0u8; 32];
        n[..name.len()].copy_from_slice(name);
        p.extend_from_slice(&n);
        p.resize(74, 0);
        let mut m = eemp_header(Ipv4Addr::new(192, 168, 88, 2), CMD_REGISTER_INFO, p.len() as u32);
        m.extend_from_slice(&p);
        m
    }

    // same 20 bytes iProjection sends: magic, sender ip, cmd 1 (broadcast) or 2, length 0
    #[test]
    fn search_packet_is_bare_header() {
        let ip = Ipv4Addr::new(192, 168, 88, 2);
        assert_eq!(hex::decode("45454d5030313030c0a858020100000000000000").unwrap(), search_packet(ip, true));
        assert_eq!(search_packet(ip, false)[12..16], [2, 0, 0, 0]);
    }

    // projector info gives a name; our own echoed search does not
    #[test]
    fn search_reply_names_projector_only() {
        assert_eq!(search_reply_name(&info_reply(b"RESEARCHLAB")), Some("RESEARCHLAB".into()));
        assert_eq!(search_reply_name(&search_packet(Ipv4Addr::LOCALHOST, true)), None);
        assert_eq!(search_reply_name(b"junk"), None);
        assert_eq!(broadcast_addresses()[0], Ipv4Addr::BROADCAST);
    }

    // fake projector answers a udp search; search finds it once, with its name
    #[test]
    fn udp_search_finds_answering_projector() {
        let fake = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let at = fake.local_addr().unwrap();
        let t = std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            fake.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let (n, from) = fake.recv_from(&mut buf).unwrap();
            fake.send_to(&info_reply(b"MOCKPROJ"), from).unwrap();
            fake.send_to(&info_reply(b"MOCKPROJ"), from).unwrap();
            buf[..n].to_vec()
        });
        let found = udp_search(0, &[at], Duration::from_millis(800));
        let got = t.join().unwrap();
        assert_eq!(got.len(), 20, "bare header");
        assert_eq!(got[..8], *b"EEMP0100");
        assert_eq!(got[12..20], [1, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(found, vec![(Ipv4Addr::LOCALHOST, "MOCKPROJ".to_string())]);
    }

    // tcp caller gets written down, bytes and all, secrets masked
    #[test]
    fn catcher_logs_tcp_callers() {
        let catcher = CallbackCatcher::start(0, vec![b"0100".to_vec()]);
        let tcp = catcher.tcp_port.unwrap();
        let mut c = TcpStream::connect((Ipv4Addr::LOCALHOST, tcp)).unwrap();
        c.write_all(b"EEMP0100").unwrap();
        drop(c);
        let start = Instant::now();
        while catcher.seen().is_empty() {
            assert!(start.elapsed() < Duration::from_secs(10), "caught {:?}", catcher.seen());
            std::thread::sleep(Duration::from_millis(20));
        }
        let seen = catcher.seen();
        assert!(seen.iter().any(|l| l.starts_with("tcp call from 127.0.0.1") && l.ends_with("8 bytes: 45454d502a2a2a2a")), "{seen:?}");
    }
}
