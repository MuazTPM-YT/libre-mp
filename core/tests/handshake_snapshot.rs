//! handshake bytes locked to real windows session (test.pcap); real mac swapped for fake

use std::net::Ipv4Addr;
use libremp_core::protocol::{
    auth_payload, auth_payload_old, Dialect, parse_registration_response, registration_payload, reject_reason, response_0x0108, MultiPc,
    ProjectorCaps,
};

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

const MY_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 88, 2);
const PROJ_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 88, 1);

/// Windows -> projector, cmd 0x0002 (68 bytes: 20 header + 48 payload).
const WIN_REGISTRATION: &str = "45454d5030313030c0a858020200000030000000007f0000b0f8ef5314000000000000000000000000000000000000000000000000000000000000000000000000000000";

/// Projector -> Windows, cmd 0x0003 (name + MAC) followed by cmd 0x0015.
const WIN_REGISTRATION_RESP: &str = concat!(
    "45454d5030313030c0a85802030000004a0000000100000052455345415243484c414200000000000000000000000000000000000000000001000b0000010000080000000200000000010000000000000000000000000000000000000000",
    "45454d5030313030c0a8580215000000ce000000020000000001000000000000000000000000000000000000000000b0000001040b000000020650423030000003060004000300000406020000040003055807090800000010001000200020009002a00100000000070b0800000008000800100010007002a00100000000070d0800000008000800100010009002a0010000000000000800000008000800100010009002a00100000000070a0100010c022d0000000008089f03f0d5000000000a0a002f0202320401000000000b0100000d0a000104401f0000000000000e010001",
);

/// Windows -> projector, cmd 0x0101 (264 bytes).
const WIN_AUTH: &str = "45454d5030313030c0a8580201010000f40000000101000000380f000000000000ffffff0000000000020f0b0004000320200001ff00ff00ff00000810000000010e000002000000000100000000000000000000000000000000c0a85801a600000005000000380000000200000004000000c0a858020c00000004000000000000000100000004000000500043000b00000004000000000000001c00000000000000040000003600000001000000030000002a000000020000000001c0a8580152455345415243484c41420000000000000000000000000000000000000000000f00000004000000320000000d000000040000000200000026000000080000000010000000100000";

/// Windows -> projector, cmd 0x0108 (reply to the projector's 0x010E).
const WIN_0108: &str = "45454d5030313030c0a8580208010000480100000001000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001401000005000000380000000200000004000000c0a858020c00000004000000010000000100000004000000500043000b00000004000000000000001c0000000000000007000000440000000100000005000000380000000200000004000000c0a858020c00000004000000010000000100000004000000500043000b00000004000000000000001c0000000000000008000000800000000400000005000000380000000200000004000000c0a858020c00000004000000010000000100000004000000500043000b00000004000000010100001c00000000000000000000000c000000020000000400000002000000000000000c000000020000000400000003000000000000000c000000020000000400000004000000";

const MAC: [u8; 6] = [0x02, 0x00, 0x00, 0x00, 0x00, 0x01];

/// EBC0E9E5 (older projector) -> LibreMP, cmd 0x0015 payload from a field log, real mac swapped for fake.
const EBC_CAPS: &str = "020000000001000000000000000000000000000000000000000000ac000001040b000000020650423030000003060004000300000406020000040003055807090800000010001000200020009002a00100000000070b0800000008000800100010007002a00100000000070d0800000008000800100010009002a0010000000000000800000008000800100010009002a00100000000070a0100010c00000000000008089f030051000000000a0a00030101320401000000000b0100000d0a000104401f000000000000";

// RESEARCHLAB's capabilities, as the login needs them
fn researchlab_caps() -> ProjectorCaps {
    parse_registration_response(&unhex(WIN_REGISTRATION_RESP)).caps
}

#[test]
fn registration_matches_windows_byte_for_byte() {
    assert_eq!(registration_payload(MY_IP), unhex(WIN_REGISTRATION));
}

#[test]
fn registration_response_yields_projector_name_and_mac() {
    let id = parse_registration_response(&unhex(WIN_REGISTRATION_RESP));
    assert_eq!(id.name.as_deref(), Some(&b"RESEARCHLAB"[..]));
    assert_eq!(id.mac, Some(MAC));
}

#[test]
fn auth_matches_windows_byte_for_byte() {
    assert_eq!(auth_payload(MY_IP, PROJ_IP, &MAC, b"RESEARCHLAB", None, &researchlab_caps()), unhex(WIN_AUTH));
}

#[test]
fn auth_tag_0x0b_does_not_depend_on_name_length() {
    // 0x0B at byte 142 is tlv tag, not name length (len RESEARCHLAB = 11 hid it)
    let p = auth_payload(MY_IP, PROJ_IP, &MAC, b"EBC0E9E5", None, &researchlab_caps());
    assert_eq!(p.len(), 264);
    assert_eq!(&p[142..146], &[0x0b, 0, 0, 0]);
    assert_eq!(&p[192..200], b"EBC0E9E5");
    assert!(p[200..224].iter().all(|&b| b == 0), "name must be zero-padded to 32 bytes");
}

#[test]
fn keyword_only_fills_the_field_after_the_mac() {
    let plain = auth_payload(MY_IP, PROJ_IP, &MAC, b"RESEARCHLAB", None, &researchlab_caps());
    let keyed = auth_payload(MY_IP, PROJ_IP, &MAC, b"RESEARCHLAB", Some("2270"), &researchlab_caps());
    assert_eq!(plain.len(), keyed.len());
    assert_eq!(&keyed[74..78], b"2270");
    assert!(keyed[78..90].iter().all(|&b| b == 0), "keyword field stays zero-padded");
    // Nothing outside the 16-byte field may move.
    assert_eq!(plain[..74], keyed[..74]);
    assert_eq!(plain[90..], keyed[90..]);
}

#[test]
fn response_0x0108_matches_windows_and_rewrites_local_ip() {
    assert_eq!(response_0x0108(MY_IP), unhex(WIN_0108));
    let r = response_0x0108(Ipv4Addr::new(10, 0, 0, 5));
    assert!(!r.windows(4).any(|w| w == [192, 168, 88, 2]), "stale baked IP remains");
    assert!(r.windows(4).any(|w| w == [10, 0, 0, 5]), "new IP not written");
}

// capability record of real reply: 1024x768 frame, 624x416 jpeg tile max, flags as decoded in docs/IPROJECTION_RE.md
#[test]
fn registration_response_yields_capabilities() {
    let c = parse_registration_response(&unhex(WIN_REGISTRATION_RESP)).caps;
    assert_eq!(c.frame, Some((1024, 768)));
    assert_eq!(c.max_tile, Some((624, 416)));
    assert_eq!(c.flags, [0x9f, 0x03, 0xf0, 0xd5, 0, 0, 0, 0]);
    // flag byte 3 (0xd5) bit 0: record 8 data[3] is iProjection's second flag byte (NMANG FUN_180003d60 case 8)
    assert!(c.two_way_keepalive(), "0xd5 bit 0 = BiDirectionalTCPKeepAlive");
    assert_eq!(c.encryption(), (true, true, false));
    assert!(c.display_keyword());
    // RESEARCHLAB takes every tcp link from the pc (new iProjection path)
    assert!(c.unidirectional_tcp());
    let named = c.named_flags();
    assert!(named.contains(&("UniDirectionalTCPConnect", true)) && named.contains(&("RectWithoutHeader", false)));
    // raw records, as the log writes them: frame, encodings, flags all present
    let mut buf = libremp_core::protocol::EempBuf::default();
    buf.push(&unhex(WIN_REGISTRATION_RESP));
    let caps = buf.take().into_iter().find(|m| m.0 == 0x0015).unwrap().1;
    let types: Vec<u8> = libremp_core::protocol::ProjectorCaps::records(&caps).iter().map(|r| r.0).collect();
    assert!([3, 5, 8].iter().all(|t| types.contains(t)), "{types:?}");
}

// short or junk 0x0015 payloads give empty caps, never panic
#[test]
fn capabilities_survive_bad_input() {
    use libremp_core::protocol::ProjectorCaps;
    assert_eq!(ProjectorCaps::parse(&[]), ProjectorCaps::default());
    let mut p = vec![0u8; 26];
    p.extend_from_slice(&[0xff, 0xff, 0, 0, 3, 200, 1]); // length past end, record past end
    assert_eq!(ProjectorCaps::parse(&p), ProjectorCaps::default());
}

// tcp splits and joins messages: buffer gives each whole message once, skips junk
#[test]
fn eemp_buffer_reassembles_split_messages() {
    use libremp_core::protocol::EempBuf;
    let a = unhex(WIN_0108);
    let b = unhex(WIN_REGISTRATION);
    let mut wire = b"junk".to_vec();
    wire.extend_from_slice(&a);
    wire.extend_from_slice(&b);
    let mut buf = EempBuf::default();
    let mut got = Vec::new();
    for piece in wire.chunks(7) {
        buf.push(piece);
        got.extend(buf.take());
    }
    assert_eq!(got.len(), 2);
    assert_eq!((got[0].0, got[0].1.len()), (0x0108, a.len() - 20));
    assert_eq!((got[1].0, &got[1].1[..]), (0x0002, &b[20..]));
    assert!(buf.take().is_empty());
}

// absurd length is junk: buffer resyncs on next real message
#[test]
fn eemp_buffer_skips_bogus_length() {
    use libremp_core::protocol::EempBuf;
    let mut wire = b"EEMP0100\0\0\0\0\x0e\x01\0\0\xff\xff\xff\x7f".to_vec();
    wire.extend_from_slice(&unhex(WIN_REGISTRATION));
    let mut buf = EempBuf::default();
    buf.push(&wire);
    let got = buf.take();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, 0x0002);
}

// capability records framed like iProjection: types 1..=8 u8 length, others u16; both projectors parse to the end
#[test]
fn capability_records_use_two_byte_length_past_type_8() {
    let rl = researchlab_caps();
    assert_eq!(rl.multi_pc, Some(MultiPc { flags: 0x2f, max_version: 2, min_version: 2, max_users: 0x32, max_displays: 4 }));
    let ebc = ProjectorCaps::parse(&unhex(EBC_CAPS));
    let types: Vec<u8> = ProjectorCaps::records(&unhex(EBC_CAPS)).iter().map(|r| r.0).collect();
    assert_eq!(types, [1, 2, 3, 4, 5, 7, 8, 10, 11, 13]);
    assert_eq!(ebc.multi_pc, Some(MultiPc { flags: 0x03, max_version: 1, min_version: 1, max_users: 0x32, max_displays: 4 }));
    assert_eq!(ebc.frame, Some((1024, 768)));
    assert_eq!(ebc.max_tile, Some((624, 416)));
    assert_eq!(ebc.flags, [0x9f, 0x03, 0x00, 0x51, 0, 0, 0, 0]);
}

// EBC0E9E5 refused version 2 with 0x0103 (category 4, cause 8). iProjection's rules give it version 1, no
// delivery/thumbnail bits, connect flags 0x03 (no PicConAuth) and audio 0x0c (encoding 1: 22.05 kHz 8-bit mono)
#[test]
fn login_follows_projector_multi_pc_record() {
    let ebc = auth_payload(MY_IP, PROJ_IP, &MAC, b"EBC0E9E5", None, &ProjectorCaps::parse(&unhex(EBC_CAPS)));
    let rl = auth_payload(MY_IP, PROJ_IP, &MAC, b"EBC0E9E5", None, &researchlab_caps());
    assert_eq!(ebc.len(), 264);
    // eemp header is 20 bytes, so login byte n sits at 20 + n
    assert_eq!((rl[43], rl[64], rl[65]), (0x0b, 1, 0x0e), "RESEARCHLAB: flags, audio on, audio format");
    assert_eq!((ebc[43], ebc[64], ebc[65]), (0x03, 1, 0x0c), "EBC0E9E5: flags, audio on, audio format");
    let differs: Vec<usize> = (0..236).filter(|&i| ebc[i] != rl[i]).collect();
    assert_eq!(differs, [43, 65], "nothing else in the header or items moves");
    assert_eq!(&ebc[236..248], &unhex("0d0000000400000001000000")[..], "mpp version = record 10 max version");
    assert_eq!(&ebc[248..], &unhex("26000000080000000000000000000000")[..], "deliver and thumbnail bits are 0");
}

// no moderator bit (or no record 10): iProjection leaves 0x0D out, so the lengths shrink. the ext section
// has no item count: the u32 after its length is the UserID tag 5, whatever the item count
#[test]
fn login_without_moderator_bit_drops_version_field() {
    let caps = ProjectorCaps { multi_pc: Some(MultiPc { flags: 0x01, max_version: 5, ..Default::default() }), ..Default::default() };
    let p = auth_payload(MY_IP, PROJ_IP, &MAC, b"X", None, &caps);
    assert_eq!(p.len(), 252);
    assert_eq!(&p[16..20], &232u32.to_le_bytes(), "eemp length");
    assert_eq!(&p[94..102], &[154, 0, 0, 0, 5, 0, 0, 0], "ext length and UserID tag");
    assert!(!p.windows(8).any(|w| w == [0x0d, 0, 0, 0, 4, 0, 0, 0]));
}

// 0x0103 reasons come from iProjection's table; version mismatch is cause 8
#[test]
fn reject_reasons_match_iprojection() {
    assert!(reject_reason(4, 8).contains("protocol version"));
    assert!(reject_reason(4, 3).contains("Keyword"));
    assert!(reject_reason(9, 9).contains("category 9, cause 9"));
}

// audio record 7 and iProjection's format choice: encoding 2 (rawex) wins, else encoding 1
#[test]
fn audio_format_follows_record_7() {
    use libremp_core::protocol::{audio_packet, AudioFormat};
    let rl = researchlab_caps();
    assert_eq!(rl.audio, [(1, 0x0c), (2, 0x2d)]);
    let a = rl.audio_format().unwrap();
    assert_eq!(a, AudioFormat { rate: 22050, bits: 16, channels: 1, rawex: true });
    assert_eq!((a.login_code(), a.bytes_per_sec(), a.silence()), (0x0e, 44100, 0));
    // windows' packet sizes come out exactly
    assert_eq!([a.bytes_for_ms(165), a.bytes_for_ms(60), a.bytes_for_ms(40)], [7276, 2646, 1764]);

    let ebc = ProjectorCaps::parse(&unhex(EBC_CAPS));
    assert_eq!(ebc.audio, [(1, 0x0c)]);
    let e = ebc.audio_format().unwrap();
    assert_eq!(e, AudioFormat { rate: 22050, bits: 8, channels: 1, rawex: false });
    assert_eq!((e.login_code(), e.bytes_per_sec(), e.silence()), (0x0c, 22050, 0x80));
    assert_eq!([e.bytes_for_ms(165), e.bytes_for_ms(60), e.bytes_for_ms(40)], [3638, 1323, 882]);
    let pkt = audio_packet(&e, 882);
    assert_eq!(pkt[..5], [0xc9, 0x72, 0x03, 0, 0]);
    assert!(pkt.len() == 887 && pkt[5..].iter().all(|&b| b == 0x80), "8-bit pcm silence is 0x80");

    // other parameters: encoding 1 rate table, bit 1 = 16-bit, bit 0 = stereo; rawex bits 6/5/3/1
    let fmt = |audio: Vec<(u8, u8)>| ProjectorCaps { audio, ..Default::default() }.audio_format().unwrap();
    assert_eq!(fmt(vec![(1, 0x1f)]), AudioFormat { rate: 48000, bits: 16, channels: 2, rawex: false });
    assert_eq!(fmt(vec![(1, 0x1f)]).login_code(), 0x1f);
    assert_eq!(fmt(vec![(1, 0x14)]).rate, 32000);
    assert_eq!(fmt(vec![(1, 0x14)]).login_code(), 0x0c, "32 kHz is not in iProjection's code list");
    assert_eq!(fmt(vec![(1, 0x0c), (2, 0x4a)]), AudioFormat { rate: 44100, bits: 16, channels: 2, rawex: true });
    assert_eq!(fmt(vec![(2, 0x00)]).login_code(), 0x00, "rawex 11 kHz 8-bit mono");
    assert_eq!(ProjectorCaps::default().audio_format(), None);
}

// login byte 23: pause/resume (record 8 byte 0 bit 2), audio, PicConAuth (byte 3 bit 7)
#[test]
fn connect_flags_follow_record_8() {
    assert_eq!(researchlab_caps().connect_flags(true), 0x0b);
    assert_eq!(ProjectorCaps::parse(&unhex(EBC_CAPS)).connect_flags(true), 0x03);
    assert_eq!(ProjectorCaps::parse(&unhex(EBC_CAPS)).connect_flags(false), 0x01);
    assert_eq!(ProjectorCaps::default().connect_flags(true), 0x0b, "no record 8: RESEARCHLAB's value");
}

// ── old dialect: windows EasyMP vs Epson PowerLite 4650 (PR #5 capture, not in repo) ──

const OLD_IP: Ipv4Addr = Ipv4Addr::new(10, 240, 62, 181);
const OLD_PROJ: Ipv4Addr = Ipv4Addr::new(10, 240, 61, 255);
const OLD_MAC: [u8; 6] = [0xb0, 0xe8, 0x92, 0xfd, 0xaf, 0xd4];

/// PowerLite 4650 -> client, cmd 0x0015: platform 9, record 8 0x9f 03 00 08, record 11 01 02 0d 0e, no record 10.
const OLD_CAPS: &str = "45454d50303130300af03eb515000000b9000000b0e892fdafd40000000000000000000000000000000000000000009b0000010409000000020650423030000003060004000300000406020000040003055807090800000010001000200020009002a00100000000070b0800000008000800100010009002a00100000000070d0800000008000800100010009002a0010000000000000800000008000800100010009002a00100000000060400000000070a0100010c00000000000008089f030008000000000b040001020d0e";

/// Client -> PowerLite 4650, the old login 0x0004 (20 header + 95 payload). PC netmask 255.255.0.0, gateway 10.240.1.1.
const OLD_AUTH: &str = "45454d50303130300af03eb5040000005f00000001010000001c00000000000000ffff00000af001010201030004000320200001ff00ff00ff00000810000000010c0000b0e892fdafd4000000000000000000000000000000000af03dff1100000011000000000000000e0000000100000002";

fn old_caps() -> ProjectorCaps {
    parse_registration_response(&unhex(OLD_CAPS)).caps
}

// no record 10 = old dialect (EasyMP 2.86 path); RESEARCHLAB and EBC0E9E5 send record 10
#[test]
fn dialect_follows_record_10() {
    assert!(old_caps().old_dialect());
    assert!(!researchlab_caps().old_dialect());
    assert!(!ProjectorCaps::parse(&unhex(EBC_CAPS)).old_dialect());
    assert!(!ProjectorCaps::default().old_dialect(), "no capabilities at all: keep the tested new login");
}

// settings override beats record 10; auto follows it
#[test]
fn dialect_override() {
    assert!(Dialect::Auto.old(&old_caps()));
    assert!(!Dialect::Auto.old(&researchlab_caps()));
    assert!(Dialect::Old.old(&researchlab_caps()));
    assert!(!Dialect::New.old(&old_caps()));
    assert_eq!(["auto", "new", "old"].map(Dialect::parse), [Some(Dialect::Auto), Some(Dialect::New), Some(Dialect::Old)]);
    assert_eq!(Dialect::parse("v9"), None);
}

#[test]
fn old_login_matches_capture_byte_for_byte() {
    let mask = Ipv4Addr::new(255, 255, 0, 0);
    let gw = Ipv4Addr::new(10, 240, 1, 1);
    assert_eq!(auth_payload_old(OLD_IP, OLD_PROJ, &OLD_MAC, None, &old_caps(), mask, gw), unhex(OLD_AUTH));
    let keyed = auth_payload_old(OLD_IP, OLD_PROJ, &OLD_MAC, Some("2270"), &old_caps(), mask, gw);
    assert_eq!(&keyed[74..78], b"2270", "keyword after the mac");
}

// no record 11 resolution bit: no ext items, byte 1 = 0
#[test]
fn old_login_without_client_resolution_has_no_ext() {
    let caps = ProjectorCaps { flags: vec![0x9f, 0x03, 0x00, 0x08], ..Default::default() };
    let p = auth_payload_old(OLD_IP, OLD_PROJ, &OLD_MAC, None, &caps, Ipv4Addr::UNSPECIFIED, Ipv4Addr::UNSPECIFIED);
    assert_eq!(p.len(), 20 + 48 + 26);
    assert_eq!(p[21], 0);
}

// ── never panic on what a projector, a QR code or a Wi-Fi beacon sends ──

// xorshift64*, std only; fixed seed so a failure repeats
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    // real capture with flips, cuts, inserts and length-field junk; sometimes pure noise
    fn mutate(&mut self, seed: &[u8]) -> Vec<u8> {
        if self.below(8) == 0 {
            return (0..self.below(600)).map(|_| self.next() as u8).collect();
        }
        let mut v = seed.to_vec();
        for _ in 0..1 + self.below(8) {
            let at = self.below(v.len() + 1);
            let last = at.min(v.len().saturating_sub(1));
            match self.below(5) {
                0 if !v.is_empty() => v[last] ^= 1 << self.below(8),
                1 => v.truncate(at),
                2 => v.insert(at, self.next() as u8),
                3 if at + 4 <= v.len() => v[at..at + 4].copy_from_slice(&[0xff, 0xff, 0xff, 0x7f]),
                _ if !v.is_empty() => v[last] = self.next() as u8,
                _ => {}
            }
        }
        v
    }
}

#[test]
fn parsers_never_panic() {
    use libremp_core::protocol::{search_reply_name, EempBuf};
    use libremp_core::{qr, wifi};
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let caps: Vec<Vec<u8>> = [EBC_CAPS].iter().map(|c| unhex(c)).chain([unhex(OLD_CAPS)[20..].to_vec()]).collect();
    let wire: Vec<Vec<u8>> = [WIN_REGISTRATION_RESP, WIN_0108, WIN_AUTH, OLD_CAPS].iter().map(|c| unhex(c)).collect();
    for i in 0..100_000 {
        let c = rng.mutate(&caps[i % caps.len()]);
        let _ = ProjectorCaps::parse(&c);
        let w = rng.mutate(&wire[i % wire.len()]);
        let _ = parse_registration_response(&w);
        let _ = search_reply_name(&w);
        let mut buf = EempBuf::default();
        for part in w.chunks(1 + rng.below(64)) {
            buf.push(part);
            let _ = buf.take();
        }
        let _ = qr::parse(&w);
        let _ = qr::parse_deobfuscated(&w);
    }
    // beacon names reach these through nmcli / netsh / system_profiler text
    let alphabet: Vec<char> = ":\\\n\r\t {}[]\",*-ÄSSID BSSID WPA2 0123456789abcdef".chars().collect();
    for _ in 0..20_000 {
        let s: String = (0..rng.below(200)).map(|_| alphabet[rng.below(alphabet.len())]).collect();
        let _ = wifi::parse_nmcli(&s);
        let _ = wifi::parse_netsh_networks(&s);
        let _ = wifi::parse_netsh_interfaces(&s);
        let _ = wifi::netsh_current(&s);
        let _ = wifi::parse_system_profiler(&s);
        let _ = wifi::is_projector_ssid(&s);
    }
    for _ in 0..300 {
        let (w, h) = (1 + rng.below(40), 1 + rng.below(40));
        let gray: Vec<u8> = (0..w * h).map(|_| if rng.below(2) == 0 { 0 } else { 255 }).collect();
        let _ = qr::parse_from_luma(w, h, &gray);
        let _ = qr::parse_from_rgb(w as u32, h as u32, &gray);
    }
}
