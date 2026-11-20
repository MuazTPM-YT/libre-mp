//! handshake bytes locked to real windows session (test.pcap); real mac swapped for fake

use std::net::Ipv4Addr;
use libremp_core::protocol::{
    auth_payload, parse_registration_response, registration_payload, reject_reason, response_0x0108, MultiPc,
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
    assert!(!c.two_way_keepalive(), "8-byte flag record has no keep-alive byte");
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

// EBC0E9E5 refused version 2 with 0x0103 (category 4, cause 8). iProjection's rules give it version 1 and
// no delivery/thumbnail bits; everything else stays as for RESEARCHLAB
#[test]
fn login_follows_projector_multi_pc_record() {
    let ebc = auth_payload(MY_IP, PROJ_IP, &MAC, b"EBC0E9E5", None, &ProjectorCaps::parse(&unhex(EBC_CAPS)));
    let rl = auth_payload(MY_IP, PROJ_IP, &MAC, b"EBC0E9E5", None, &researchlab_caps());
    assert_eq!(ebc.len(), 264);
    assert_eq!(ebc[..236], rl[..236], "only the 0x0D value and 0x26 values differ");
    assert_eq!(&ebc[236..248], &unhex("0d0000000400000001000000")[..], "mpp version = record 10 max version");
    assert_eq!(&ebc[248..], &unhex("26000000080000000000000000000000")[..], "deliver and thumbnail bits are 0");
}

// no moderator bit (or no record 10): iProjection leaves 0x0D out, so the count and lengths shrink
#[test]
fn login_without_moderator_bit_drops_version_field() {
    let caps = ProjectorCaps { multi_pc: Some(MultiPc { flags: 0x01, max_version: 5, ..Default::default() }), ..Default::default() };
    let p = auth_payload(MY_IP, PROJ_IP, &MAC, b"X", None, &caps);
    assert_eq!(p.len(), 252);
    assert_eq!(&p[16..20], &232u32.to_le_bytes(), "eemp length");
    assert_eq!(&p[94..102], &[154, 0, 0, 0, 4, 0, 0, 0], "list length and item count");
    assert!(!p.windows(8).any(|w| w == [0x0d, 0, 0, 0, 4, 0, 0, 0]));
}

// 0x0103 reasons come from iProjection's table; version mismatch is cause 8
#[test]
fn reject_reasons_match_iprojection() {
    assert!(reject_reason(4, 8).contains("protocol version"));
    assert!(reject_reason(4, 3).contains("Keyword"));
    assert!(reject_reason(9, 9).contains("category 9, cause 9"));
}
