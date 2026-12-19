// fake projector on localhost: full handshake, stream, goodbye, and refusal

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use libremp_core::capture::{FrameGrabber, Layout};
use libremp_core::session::{run_with, CastEvent, CastOptions, FailKind};

const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;
const NAME: &[u8] = b"MOCKPROJ";
const MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 0x01];

// eemp message: magic, sender ip, cmd, len, payload
fn eemp(cmd: u32, payload: &[u8]) -> Vec<u8> {
    let mut m = b"EEMP0100".to_vec();
    m.extend_from_slice(&[127, 0, 0, 1]);
    m.extend_from_slice(&cmd.to_le_bytes());
    m.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    m.extend_from_slice(payload);
    m
}

// read till buffer holds eemp message with this cmd
fn wait_cmd(s: &mut TcpStream, cmd: u32) -> bool {
    let want = cmd.to_le_bytes();
    let mut seen = Vec::new();
    let mut buf = [0u8; 4096];
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    loop {
        if seen.windows(16).any(|w| &w[..8] == b"EEMP0100" && w[12..16] == want) {
            return true;
        }
        match s.read(&mut buf) {
            Ok(0) | Err(_) => return false,
            Ok(n) => seen.extend_from_slice(&buf[..n]),
        }
    }
}

// what fake projector saw
#[derive(Default)]
struct Seen {
    video: Vec<u8>,
    // pcm bytes on the aux channel
    audio: usize,
    goodbye: bool,
    keepalives: usize,
    // every control cmd from the client after login
    cmds: Vec<u32>,
    // 36-byte identifiers seen on 3621
    identifiers: usize,
    // pause test: no video while paused; video bytes at resume
    paused_quiet: Option<bool>,
    resumed_at: usize,
}

// how the fake behaves. refuse = 0x0103 (new) or 0x000D (old); keepalive = two-way keep-alive flag;
// ident = login reply asks for the 3621 identifier; old = no record 10, so the 0x0004 login (PowerLite 4650);
// pause_then_end = 0x0016 pause, resume, then 0x0008 ends the session; busy = refuse with cause 1, not 3 (keyword);
// panel = record 3 says 1280x800 (EB-536Wi)
#[derive(Default, Clone, Copy)]
struct Fake {
    panel: bool,
    refuse: bool,
    busy: bool,
    keepalive: bool,
    ident: bool,
    old: bool,
    pause_then_end: bool,
}

// 0x0015 payload: mac, zero head to 26, root record (type 0, u16 le length, 1 byte), then children:
// type 8 with 8 flag bytes (byte 0 bit 1 = META wanted, bit 2 = pause/resume, byte 3 bit 2 = long META, byte 3 bit 0
// = two-way keep-alive); type 10 (MultiPC, u16 length) on the new path only; type 3 frame size when panel
fn caps_payload(f: Fake) -> Vec<u8> {
    let mut rec = vec![8u8, 8, if f.old { 0x06 } else { 0x02 }, 0, 0, 0x04 | f.keepalive as u8, 0, 0, 0, 0];
    if f.panel {
        rec.extend_from_slice(&[3, 4, 0x00, 0x05, 0x20, 0x03]);
    }
    if !f.old {
        rec.extend_from_slice(&[10, 5, 0, 0x01, 1, 1, 0x32, 4]);
    }
    let mut p = MAC.to_vec();
    p.resize(26, 0);
    p.push(0);
    p.extend_from_slice(&(rec.len() as u16).to_le_bytes());
    p.push(0);
    p.extend_from_slice(&rec);
    p
}

// serve one session
fn fake_projector(f: Fake) -> Arc<Mutex<Seen>> {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let control = TcpListener::bind((LOCAL, 3620)).expect("port 3620 free");
    let video = TcpListener::bind((LOCAL, 3621)).expect("port 3621 free");
    // refusal: video listener must close, so the next fake can bind 3621
    let refused = Arc::new(AtomicBool::new(false));

    let s = seen.clone();
    let done = refused.clone();
    thread::spawn(move || {
        // registration: name + mac, then close
        let (mut reg, _) = control.accept().unwrap();
        wait_cmd(&mut reg, 0x0002);
        let mut info = vec![1, 0, 0, 0];
        info.extend_from_slice(&{
            let mut n = [0u8; 32];
            n[..NAME.len()].copy_from_slice(NAME);
            n
        });
        info.extend_from_slice(&[0u8; 12]);
        info.extend_from_slice(&MAC);
        reg.write_all(&eemp(0x0003, &info)).unwrap();
        reg.write_all(&eemp(0x0015, &caps_payload(f))).unwrap();
        drop(reg);

        let (mut auth, _) = control.accept().unwrap();
        auth.set_nodelay(true).unwrap();
        if f.old {
            // old: 0x0004, then 0x0005 (identifier flag at 0x26) or 0x000D, then 0x0016 (pause/resume flag set)
            assert!(wait_cmd(&mut auth, 0x0004), "old login 0x0004");
            if f.refuse {
                auth.write_all(&eemp(0x000D, &[])).unwrap();
                done.store(true, Ordering::Relaxed);
                return;
            }
            let mut reply = vec![0u8; 40];
            reply[0x26] = if f.ident { 0x08 } else { 0 };
            auth.write_all(&eemp(0x0005, &reply)).unwrap();
        } else {
            // new: 0x0102 or 0x0103, then status query, ready, stream go
            assert!(wait_cmd(&mut auth, 0x0101), "login 0x0101");
            if f.refuse {
                let mut refuse = vec![0u8; 12];
                refuse[4] = 4;
                refuse[8] = if f.busy { 1 } else { 3 };
                auth.write_all(&eemp(0x0103, &refuse)).unwrap();
                done.store(true, Ordering::Relaxed);
                return;
            }
            // iProjection never reads byte 30 of 0x0102, so junk there must not refuse
            let mut reply = vec![0u8; 40];
            reply[30] = 0x5a;
            reply[5] = if f.ident { 0x08 } else { 0 };
            auth.write_all(&eemp(0x0102, &reply)).unwrap();
            thread::sleep(Duration::from_millis(300));
            auth.write_all(&eemp(0x010E, &[])).unwrap();
            assert!(wait_cmd(&mut auth, 0x0108), "client answers status query");
            auth.write_all(&eemp(0x0110, &[])).unwrap();
        }
        thread::sleep(Duration::from_millis(800));
        auth.write_all(&eemp(0x0016, &[])).unwrap();
        if f.pause_then_end {
            // 0x0016: u32 @4, 1 = pause, 0 = resume; 0x0008: category @4, cause @8
            thread::sleep(Duration::from_millis(1500));
            auth.write_all(&eemp(0x0016, &[0, 0, 0, 0, 1, 0, 0, 0])).unwrap();
            thread::sleep(Duration::from_millis(300));
            let before = s.lock().unwrap().video.len();
            thread::sleep(Duration::from_millis(1000));
            let mut st = s.lock().unwrap();
            st.paused_quiet = Some(st.video.len() == before);
            st.resumed_at = st.video.len();
            drop(st);
            auth.write_all(&eemp(0x0016, &[0; 8])).unwrap();
            thread::sleep(Duration::from_millis(1000));
            auth.write_all(&eemp(0x0008, &[0, 0, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0])).unwrap();
        }
        // count 0x000A till goodbye 0x0104
        let mut seen = Vec::new();
        let mut buf = [0u8; 4096];
        auth.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        while let Ok(n @ 1..) = auth.read(&mut buf) {
            seen.extend_from_slice(&buf[..n]);
            let cmds: Vec<u32> = seen
                .windows(20)
                .filter(|w| &w[..8] == b"EEMP0100")
                .map(|w| u32::from_le_bytes(w[12..16].try_into().unwrap()))
                .collect();
            let mut st = s.lock().unwrap();
            st.keepalives = cmds.iter().filter(|&&c| c == 0x000A).count();
            st.cmds = cmds.clone();
            if cmds.contains(&0x0104) {
                st.goodbye = true;
                let _ = auth.write_all(&eemp(0x0105, &[]));
                break;
            }
        }
    });

    let s = seen.clone();
    thread::spawn(move || {
        video.set_nonblocking(true).unwrap();
        let mut accepted = 0;
        while accepted < 2 {
            let mut c = match video.accept() {
                Ok((c, _)) => c,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && !refused.load(Ordering::Relaxed) => {
                    thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(_) => return,
            };
            accepted += 1;
            c.set_nonblocking(false).unwrap();
            // identifier = EPRD head with 0xD0 at 20, channel at 28; without one, audio starts with 0xC9
            // a silent old-path aux channel sends nothing till it closes
            let mut head = [0u8; 21];
            if c.read_exact(&mut head).is_err() {
                continue;
            }
            let is_video = if head[20] == 0xd0 {
                let mut rest = [0u8; 15];
                c.read_exact(&mut rest).unwrap();
                s.lock().unwrap().identifiers += 1;
                rest[7] == 0
            } else {
                let video = head[0] != 0xc9;
                if video {
                    s.lock().unwrap().video.extend_from_slice(&head);
                } else {
                    s.lock().unwrap().audio += head.len();
                }
                video
            };
            let s = s.clone();
            thread::spawn(move || {
                let mut buf = [0u8; 65536];
                while let Ok(n) = c.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    if is_video {
                        s.lock().unwrap().video.extend_from_slice(&buf[..n]);
                    } else {
                        s.lock().unwrap().audio += n;
                    }
                }
            });
        }
    });
    seen
}

// gray screen with small square that moves each grab
struct MovingSquare(usize);

impl FrameGrabber for MovingSquare {
    fn grab(&mut self, layout: Layout) -> Option<Vec<u8>> {
        let (w, h) = (layout.w as usize, layout.h as usize);
        let mut rgb = vec![90u8; w * h * 3];
        let x0 = (self.0 * 40) % (w - 20);
        for y in 300..320 {
            for x in x0..x0 + 20 {
                rgb[(y * w + x) * 3] = 250;
            }
        }
        self.0 += 1;
        Some(rgb)
    }
    fn name(&self) -> &'static str {
        "moving square"
    }
}

// eprd blocks as (has meta, tile count, area covered)
fn blocks(stream: &[u8]) -> Vec<(bool, u32, u32)> {
    let mut out = Vec::new();
    let mut at = 0;
    let mut meta = false;
    while at + 20 <= stream.len() {
        assert_eq!(&stream[at..at + 8], b"EPRD0600");
        if matches!(stream[at + 20], 0xc8 | 0xcc) {
            meta = true;
            at += 20 + u32::from_le_bytes(stream[at + 16..at + 20].try_into().unwrap()) as usize;
            continue;
        }
        let size = u32::from_be_bytes(stream[at + 16..at + 20].try_into().unwrap()) as usize;
        if at + 20 + size > stream.len() {
            break;
        }
        let p = &stream[at + 20..at + 20 + size];
        let count = u32::from_be_bytes(p[..4].try_into().unwrap());
        // walk descriptors: jpeg ends at ffd9 followed by next ffd8 or end
        let (mut i, mut area) = (4usize, 0u32);
        for _ in 0..count {
            let w = u16::from_be_bytes(p[i + 4..i + 6].try_into().unwrap()) as u32;
            let h = u16::from_be_bytes(p[i + 6..i + 8].try_into().unwrap()) as u32;
            area += w * h;
            assert_eq!(&p[i + 16..i + 18], [0xff, 0xd8], "tile holds jpeg");
            let mut e = i + 18;
            loop {
                e += p[e..].windows(2).position(|x| x == [0xff, 0xd9]).unwrap() + 2;
                if e == p.len() || p[e + 16..e + 18] == [0xff, 0xd8] {
                    break;
                }
            }
            i = e;
        }
        assert_eq!(i, p.len(), "tiles fill block exactly");
        out.push((meta, count, area));
        meta = false;
        at += 20 + size;
    }
    out
}

// both scenarios share fixed ports, so run them in order
#[test]
fn fake_projector_session() {
    // accept: stream starts whole, then small parts, then goodbye
    let seen = fake_projector(Fake { ident: true, ..Fake::default() });
    let running = Arc::new(AtomicBool::new(true));
    let r = running.clone();
    let caster = thread::spawn(move || {
        let opts = CastOptions { projector_ip: Some(LOCAL), give_up_after: Some(1), ..Default::default() };
        let mut events = Vec::new();
        let result = run_with(&opts, &mut MovingSquare(0), &r, &mut |e| events.push(e));
        (result, events)
    });
    let start = Instant::now();
    while blocks(&seen.lock().unwrap().video).len() < 12 {
        assert!(start.elapsed() < Duration::from_secs(30), "no video arrived");
        thread::sleep(Duration::from_millis(50));
    }
    running.store(false, Ordering::Relaxed);
    let (result, events) = caster.join().unwrap();
    assert_eq!(result, Ok(()));
    assert!(events.contains(&CastEvent::Casting { projector: "MOCKPROJ".into() }));
    thread::sleep(Duration::from_millis(300));

    let seen = seen.lock().unwrap();
    assert!(seen.goodbye, "client sends 0x0104 on stop");
    assert_eq!(seen.keepalives, 0, "first 0x000A comes 15 s after login, like iProjection");
    assert_eq!(seen.identifiers, 2, "identifier on both 3621 channels when 0x0102 asks");
    let b = blocks(&seen.video);
    assert_eq!(b[0], (true, 4, 1024 * 768), "first frame whole, with meta");
    let partial: Vec<_> = b[1..].iter().filter(|x| x.2 < 1024 * 768).collect();
    assert!(partial.len() >= 8, "later frames send only changed parts: {b:?}");
    // square spans two 32 px cells (64x32), padded 16 px each side = 96x64; old and new spot
    assert!(partial.iter().all(|x| x.2 <= 2 * 96 * 64), "parts small: {b:?}");
    assert!(b[1..].iter().all(|x| !x.0), "META only once, the screen size never changed: {b:?}");
    drop(seen);

    // iProjection sends 0x000A 15 s after login whatever the flag says; this projector also reports the flag.
    // its 0x0102 does not ask for the identifier (EB-536Wi, PowerLite 4650). 1280x800 panel: frames at that size
    let seen = fake_projector(Fake { keepalive: true, panel: true, ..Fake::default() });
    let running = Arc::new(AtomicBool::new(true));
    let r = running.clone();
    let caster = thread::spawn(move || {
        let opts = CastOptions { projector_ip: Some(LOCAL), give_up_after: Some(1), ..Default::default() };
        run_with(&opts, &mut MovingSquare(0), &r, &mut |_| {})
    });
    let start = Instant::now();
    while seen.lock().unwrap().keepalives < 1 {
        assert!(start.elapsed() < Duration::from_secs(30), "no 0x000A keep-alive arrived");
        thread::sleep(Duration::from_millis(100));
    }
    running.store(false, Ordering::Relaxed);
    assert_eq!(caster.join().unwrap(), Ok(()));
    assert!(seen.lock().unwrap().goodbye);
    assert_eq!(seen.lock().unwrap().identifiers, 0, "no identifier unless 0x0102 asks");
    let b = blocks(&seen.lock().unwrap().video);
    assert!(b.len() > 1, "video still told apart from audio");
    assert_eq!(b[0], (true, 6, 1280 * 800), "first frame whole at the panel size: {b:?}");
    thread::sleep(Duration::from_millis(300));

    // refuse: stops at once with rejected kind
    let _seen = fake_projector(Fake { refuse: true, ident: true, ..Fake::default() });
    let running = AtomicBool::new(true);
    let opts = CastOptions { projector_ip: Some(LOCAL), give_up_after: Some(3), ..Default::default() };
    let err = run_with(&opts, &mut MovingSquare(0), &running, &mut |_| {}).unwrap_err();
    assert_eq!(err.kind, FailKind::Rejected);
    thread::sleep(Duration::from_millis(300));

    // refuse for a reason a keyword cannot fix (too many computers): own kind, so the ui offers no keyword
    let _seen = fake_projector(Fake { refuse: true, busy: true, ident: true, ..Fake::default() });
    let running = AtomicBool::new(true);
    let opts = CastOptions { projector_ip: Some(LOCAL), give_up_after: Some(3), ..Default::default() };
    let err = run_with(&opts, &mut MovingSquare(0), &running, &mut |_| {}).unwrap_err();
    assert_eq!(err.kind, FailKind::Refused);
    assert!(err.message.contains("too many computers"), "{}", err.message);
    thread::sleep(Duration::from_millis(300));

    // old dialect (no record 10, like PowerLite 4650): 0x0004 login, no identifier, no 0x0108, no audio,
    // 0x000A every 5 s (EasyMP 2.86), so three of them before the new path's first at 15 s
    let seen = fake_projector(Fake { old: true, ..Fake::default() });
    let running = Arc::new(AtomicBool::new(true));
    let r = running.clone();
    let caster = thread::spawn(move || {
        let opts = CastOptions { projector_ip: Some(LOCAL), give_up_after: Some(1), ..Default::default() };
        run_with(&opts, &mut MovingSquare(0), &r, &mut |_| {})
    });
    let start = Instant::now();
    while seen.lock().unwrap().keepalives < 3 {
        assert!(start.elapsed() < Duration::from_secs(14), "old path keep-alive is not every 5 s");
        thread::sleep(Duration::from_millis(100));
    }
    running.store(false, Ordering::Relaxed);
    assert_eq!(caster.join().unwrap(), Ok(()));
    thread::sleep(Duration::from_millis(300));
    let seen = seen.lock().unwrap();
    assert!(seen.goodbye);
    assert_eq!(seen.identifiers, 0, "0x0005 did not ask for the identifier");
    assert_eq!(seen.audio, 0, "no audio on the old path with a silent pc");
    assert!(!seen.cmds.contains(&0x0108), "no 0x0108 on the old path: {:x?}", seen.cmds);
    let b = blocks(&seen.video);
    assert!(b.len() > 3 && b[0].0, "video flows, first block has META: {b:?}");
    drop(seen);

    // projector pauses (no video), resumes (whole frame first), then ends the session with 0x0008
    let seen = fake_projector(Fake { pause_then_end: true, ..Fake::default() });
    let running = Arc::new(AtomicBool::new(true));
    let r = running.clone();
    let caster = thread::spawn(move || {
        let opts = CastOptions { projector_ip: Some(LOCAL), give_up_after: Some(1), ..Default::default() };
        let mut ended = None;
        let result = run_with(&opts, &mut MovingSquare(0), &r, &mut |e| {
            if let CastEvent::Reconnecting { reason } = e {
                ended = Some(reason);
                r.store(false, Ordering::Relaxed);
            }
        });
        (result, ended)
    });
    let (result, ended) = caster.join().unwrap();
    assert_eq!(result, Ok(()));
    assert!(ended.as_deref().is_some_and(|r| r.contains("ended the connection")), "0x0008 ends the stream: {ended:?}");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.paused_quiet, Some(true), "no video while paused");
    let after = blocks(&seen.video[seen.resumed_at..]);
    assert_eq!(after.first().map(|b| b.2), Some(1024 * 768), "whole frame first after resume: {after:?}");
    drop(seen);
    thread::sleep(Duration::from_millis(300));

    // old dialect refusal: 0x000D
    let _seen = fake_projector(Fake { old: true, refuse: true, ..Fake::default() });
    let running = AtomicBool::new(true);
    let opts = CastOptions { projector_ip: Some(LOCAL), give_up_after: Some(3), ..Default::default() };
    let err = run_with(&opts, &mut MovingSquare(0), &running, &mut |_| {}).unwrap_err();
    assert_eq!(err.kind, FailKind::Rejected);
}
