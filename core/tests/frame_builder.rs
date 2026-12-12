//! eprd builder vs real windows stream capture, byte for byte

use std::net::Ipv4Addr;
use libremp_core::protocol::{build_video_frame, meta_block, ProjectorCaps, VideoTile};

// find capture file (tests run in core/)
fn capture() -> Vec<u8> {
    for p in ["../windows_perfect_stream.bin", "windows_perfect_stream.bin"] {
        if let Ok(b) = std::fs::read(p) {
            return b;
        }
    }
    panic!("windows_perfect_stream.bin not found at workspace root");
}

// tiles of capture block 1 (first whole frame): x, y, w, h, ts, jpeg
fn parse_block1_tiles(buf: &[u8]) -> Vec<(u16, u16, u16, u16, u32, Vec<u8>)> {
    // Block 0 = META (66 bytes). Block 1 JPEG payload starts at 86 (66 + 20 header).
    let ps = 86usize;
    assert_eq!(
        u32::from_be_bytes(buf[ps..ps + 4].try_into().unwrap()),
        4,
        "block 1 should be a full keyframe"
    );

    let mut tiles = Vec::new();
    let mut tp = 4usize;
    while tp + 16 <= (buf.len() - ps) {
        let d = ps + tp;
        let x = u16::from_be_bytes(buf[d..d + 2].try_into().unwrap());
        let y = u16::from_be_bytes(buf[d + 2..d + 4].try_into().unwrap());
        let w = u16::from_be_bytes(buf[d + 4..d + 6].try_into().unwrap());
        let h = u16::from_be_bytes(buf[d + 6..d + 8].try_into().unwrap());
        if w == 0 || h == 0 || w > 2000 {
            break;
        }
        let ts = u32::from_be_bytes(buf[d + 12..d + 16].try_into().unwrap());
        let jstart = d + 16;
        if buf[jstart] != 0xff || buf[jstart + 1] != 0xd8 {
            break;
        }
        let mut e = jstart;
        while !(buf[e] == 0xff && buf[e + 1] == 0xd9) {
            e += 1;
        }
        tiles.push((x, y, w, h, ts, buf[jstart..e + 2].to_vec()));
        tp = (e + 2) - ps;
        if tiles.len() == 4 {
            break; // block 1 has exactly 4 tiles
        }
    }
    tiles
}

#[test]
fn builder_reproduces_capture_first_frame_byte_for_byte() {
    let buf = capture();
    // The capture's full-frame block (block 1) spans [66, 76619).
    let expected = &buf[66..76619];

    let owned = parse_block1_tiles(&buf);
    assert_eq!(owned.len(), 4, "expected 4 tiles in block 1");

    let tiles: Vec<VideoTile> = owned
        .iter()
        .map(|(x, y, w, h, _, j)| VideoTile { jpeg: j, x: *x, y: *y, w: *w, h: *h })
        .collect();

    // Client IP in the capture's EPRD header is 192.168.88.2.
    let built = build_video_frame(Ipv4Addr::new(192, 168, 88, 2), &tiles, None);

    assert_eq!(built.len(), expected.len(), "frame length mismatch");
    assert!(built == expected, "frame is not byte-identical to the Windows capture");
}

#[test]
fn first_frame_meta_matches_capture() {
    let buf = capture();
    let dummy = [0xffu8, 0xd8, 0x00, 0xff, 0xd9];
    let tiles = [VideoTile { jpeg: &dummy, x: 0, y: 0, w: 8, h: 8 }];
    // RESEARCHLAB's record 8 bytes; windows had a 1600x900 screen, picture box (0, 96, 1024, 576)
    let caps = ProjectorCaps { flags: vec![0x9f, 0x03, 0xf0, 0xd5, 0, 0, 0, 0], ..Default::default() };
    let meta = meta_block(&caps, (1024, 768), (1600, 900), (0, 96, 1024, 576)).unwrap();
    let built = build_video_frame(Ipv4Addr::new(192, 168, 88, 2), &tiles, Some(&meta));
    // First 66 bytes = EPRD header (20) + META (46), independent of the tiles.
    assert_eq!(&built[..66], &buf[..66], "META display-config block mismatch vs capture");
}

// x, y, w, h, flags, ts, jpeg
type Tile = (u16, u16, u16, u16, u32, u32, Vec<u8>);

// split one jpeg block payload into tiles: count, then 16-byte descriptor + jpeg each
fn parse_tiles(p: &[u8]) -> (u32, Vec<Tile>) {
    let count = u32::from_be_bytes(p[..4].try_into().unwrap());
    let be16 = |i: usize| u16::from_be_bytes(p[i..i + 2].try_into().unwrap());
    let be32 = |i: usize| u32::from_be_bytes(p[i..i + 4].try_into().unwrap());
    let mut tiles = Vec::new();
    let mut at = 4;
    while at < p.len() {
        let j = at + 16;
        // jpeg end = ffd9 followed by payload end or next tile's ffd8
        let mut e = j + 2;
        loop {
            e += p[e..].windows(2).position(|w| w == [0xff, 0xd9]).unwrap() + 2;
            if e == p.len() || (e + 18 <= p.len() && p[e + 16..e + 18] == [0xff, 0xd8]) {
                break;
            }
        }
        tiles.push((be16(at), be16(at + 2), be16(at + 4), be16(at + 6), be32(at + 8), be32(at + 12), p[j..e].to_vec()));
        at = e;
    }
    (count, tiles)
}

// every windows frame, whole and partial, rebuilt byte for byte; count = tile count, ts = jpeg length tag
#[test]
fn builder_reproduces_every_captured_frame() {
    let buf = capture();
    let mut at = 20 + 46; // skip first META block
    let mut blocks = 0;
    let mut partial = 0;
    while at < buf.len() {
        assert_eq!(&buf[at..at + 8], b"EPRD0600");
        let size = u32::from_be_bytes(buf[at + 16..at + 20].try_into().unwrap()) as usize;
        let block = &buf[at..at + 20 + size];
        let (count, owned) = parse_tiles(&block[20..]);
        assert_eq!(count as usize, owned.len(), "count field is the tile count");
        assert!(owned.iter().all(|t| t.4 == 7), "descriptor flags always 7");
        let tiles: Vec<VideoTile> = owned
            .iter()
            .map(|(x, y, w, h, _, _, j)| VideoTile { jpeg: j, x: *x, y: *y, w: *w, h: *h })
            .collect();
        let covered: u32 = owned.iter().map(|t| t.2 as u32 * t.3 as u32).sum();
        if covered < 1024 * 768 {
            partial += 1;
        }
        assert!(build_video_frame(Ipv4Addr::new(192, 168, 88, 2), &tiles, None) == block, "block {blocks} differs");
        at += 20 + size;
        blocks += 1;
    }
    assert_eq!(blocks, 105);
    assert!(partial > 90, "windows sends mostly partial frames, got {partial}");
}

// EBC0E9E5 (record 8 byte 3 = 0x51, no bit 2) gets the short 0xC8 form, the bytes PR #5 saw on PowerLite 4650;
// no DynamicResolutionChange bit, no META at all
#[test]
fn meta_form_follows_record_8() {
    let ebc = ProjectorCaps { flags: vec![0x9f, 0x03, 0x00, 0x51, 0, 0, 0, 0], ..Default::default() };
    let short = meta_block(&ebc, (1024, 768), (1920, 1080), (0, 0, 1024, 768)).unwrap();
    assert_eq!(short, [0xc8, 0, 0, 0, 4, 0, 3, 0, 0x20, 0x20, 0, 1, 0xff, 0, 0xff, 0, 0xff, 0, 0x10, 8, 0, 0, 0, 0]);
    let none = ProjectorCaps { flags: vec![0x9d, 0x03, 0x00, 0x55], ..Default::default() };
    assert_eq!(meta_block(&none, (1024, 768), (1920, 1080), (0, 0, 1024, 768)), None);
    assert_eq!(meta_block(&ProjectorCaps::default(), (1024, 768), (1920, 1080), (0, 0, 1024, 768)), None);
}
