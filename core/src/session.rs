//! One cast: grab screen, talk to projector, send only changed parts, retry till told stop.

use std::io;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::capture::{self, FrameGrabber, Layout};
use crate::protocol::{self, VideoTile};

const TARGET_FPS: u64 = 24;
// silent audio slice cadence on aux channel, same as windows client
const AUDIO_SLICE: Duration = Duration::from_millis(100);
// whole picture resent this often, so any lost part heals fast
const FULL_REFRESH: Duration = Duration::from_secs(1);
// change detection grid, 16-aligned for 4:2:0 jpeg
const CELL: usize = 32;
// biggest tile windows client sends = RESEARCHLAB's reported jpeg rect max
pub const MAX_TILE: (u16, u16) = (624, 416);
// parts merged down to this many; past NOISE parts or this much area, whole picture is cheaper
const MAX_RECTS: usize = 8;
const NOISE_RECTS: usize = 64;
const MAX_PARTIAL_AREA: f32 = 0.6;

// what to cast to
#[derive(Debug, Clone, Default)]
pub struct CastOptions {
    pub ssid: String,
    pub password: String,
    pub projector_ip: Option<Ipv4Addr>,
    pub keyword: Option<String>,
    pub give_up_after: Option<u32>,
    pub full_frames_only: bool,
    // listen on tcp/udp 3620 while casting and log projector call-backs (diagnostic only)
    pub catch_callback: bool,
    pub dialect: protocol::Dialect,
    // stretch the screen over the whole picture, no bars (shape not kept)
    pub fill: bool,
}

// cast progress, told to ui
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum CastEvent {
    Sharing,
    Connecting { attempt: u32 },
    Casting { projector: String },
    Reconnecting { reason: String },
}

// why cast stopped by itself
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailKind {
    Capture,
    // refused, a keyword may fix it
    Rejected,
    // refused for another reason (busy, mode, version)
    Refused,
    Unreachable,
}

// cast failure, words fit for a person
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CastError {
    pub kind: FailKind,
    pub message: String,
}

impl std::fmt::Display for CastError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

// one screen area in stream pixels
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

// pick screen grabber, then cast till stop flag drops
pub fn run(opts: &CastOptions, running: &AtomicBool, on_event: &mut dyn FnMut(CastEvent)) -> Result<(), CastError> {
    on_event(CastEvent::Sharing);
    let mut grabber = capture::detect_grabber().map_err(|message| CastError { kind: FailKind::Capture, message })?;
    run_with(opts, grabber.as_mut(), running, on_event)
}

// cast with given grabber. reconnect on drop, give up after n failed connects
pub fn run_with(
    opts: &CastOptions,
    grabber: &mut dyn FrameGrabber,
    running: &AtomicBool,
    on_event: &mut dyn FnMut(CastEvent),
) -> Result<(), CastError> {
    let full_only = opts.full_frames_only || std::env::var_os("LIBREMP_FULL_FRAMES").is_some_and(|v| v == "1");
    logln!(
        "[cast] start: ssid {:?}, password {} chars (redacted), projector ip {:?}, keyword {}, give up after {:?}, full frames {full_only}, grabber {}",
        opts.ssid,
        opts.password.len(),
        opts.projector_ip,
        if opts.keyword.is_some() { "given (redacted)" } else { "none" },
        opts.give_up_after,
        grabber.name()
    );
    let _catcher = opts.catch_callback.then(|| {
        let hide = [opts.password.as_str(), opts.keyword.as_deref().unwrap_or_default()];
        protocol::CallbackCatcher::start(protocol::PORT_CONTROL, hide.iter().map(|h| h.as_bytes().to_vec()).collect())
    });
    let mut failures = 0u32;
    while running.load(Ordering::Relaxed) {
        logln!("[cast] connect attempt {}", failures + 1);
        crate::log::network_snapshot(&format!("connect attempt {}", failures + 1));
        on_event(CastEvent::Connecting { attempt: failures + 1 });
        let mut client =
            match protocol::EpsonClient::connect(&opts.password, &opts.ssid, opts.projector_ip, opts.keyword.as_deref(), opts.dialect) {
                Ok(c) => c,
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                    logln!("[-] Connection refused: {e}");
                    let keyword = e.get_ref().and_then(|i| i.downcast_ref::<protocol::Refusal>()).is_none_or(|r| r.keyword);
                    return Err(CastError {
                        kind: if keyword { FailKind::Rejected } else { FailKind::Refused },
                        message: e.to_string(),
                    });
                }
                Err(e) => {
                    logln!("[-] Connection failed: {e} (kind {:?}, os error {:?})", e.kind(), e.raw_os_error());
                    failures += 1;
                    if opts.give_up_after.is_some_and(|n| failures >= n) {
                        logln!("[-] Giving up after {failures} failed attempts.");
                        return Err(CastError {
                            kind: FailKind::Unreachable,
                            message: "The projector did not answer. Check that it is on and on this network, then try again."
                                .into(),
                        });
                    }
                    logln!("[*] Retrying in 3s...");
                    nap(Duration::from_secs(3), running);
                    continue;
                }
            };
        failures = 0;
        on_event(CastEvent::Casting { projector: client.name.clone() });
        let reason = stream(&mut client, grabber, running, full_only, opts.fill);
        if !running.load(Ordering::Relaxed) {
            logln!("\n[*] Stop requested, disconnecting...");
            client.disconnect();
            break;
        }
        logln!("[-] Stream ended: {reason}");
        on_event(CastEvent::Reconnecting { reason });
        nap(Duration::from_secs(2), running);
    }
    Ok(())
}

// sleep in small steps so stop is quick
fn nap(total: Duration, running: &AtomicBool) {
    let end = Instant::now() + total;
    while running.load(Ordering::Relaxed) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
}

// what to send for one grabbed screen
enum Plan {
    Skip,
    Full,
    Partial(Vec<Rect>),
}

// tile cap: windows size, smaller if projector says so. never bigger: only windows size is proven
pub fn tile_limit(reported: Option<(u16, u16)>) -> (u16, u16) {
    let (w, h) = reported.unwrap_or(MAX_TILE);
    // 16-aligned for 4:2:0 jpeg
    ((w.min(MAX_TILE.0) & !15).max(16), (h.min(MAX_TILE.1) & !15).max(16))
}

// jpeg each tile on its own thread; whole frame encodes ~4x faster
fn encode_all(screen: &[u8], layout: Layout, rects: &[Rect]) -> Vec<Vec<u8>> {
    let one = |r: &Rect| capture::encode_tile(screen, layout, r.x, r.y, r.w, r.h);
    if rects.len() < 2 {
        return rects.iter().map(one).collect();
    }
    // ponytail: one thread per tile, fine at <= ~32 tiles; pool if tile count ever grows
    std::thread::scope(|s| {
        let jobs: Vec<_> = rects.iter().map(|r| s.spawn(move || one(r))).collect();
        jobs.into_iter().map(|j| j.join().unwrap_or_default()).collect()
    })
}

// keep session alive, grab, send whole or changed parts, hold fps
fn stream(
    client: &mut protocol::EpsonClient,
    grabber: &mut dyn FrameGrabber,
    running: &AtomicBool,
    full_only: bool,
    fill: bool,
) -> String {
    let my_ip = client.my_ip;
    let tile = tile_limit(client.caps.max_tile);
    let (fw, fh) = client.caps.frame_size();
    let layout = Layout { w: fw as u32, h: fh as u32, fill };
    let fit = match (fill, layout.measured()) {
        (true, _) => "fill",
        (false, true) => "measured RESEARCHLAB fit",
        (false, false) => "square-pixel fit",
    };
    logln!("[cast] frame {fw}x{fh}, {fit}");
    let whole = split_tile(&Rect { x: 0, y: 0, w: fw, h: fh }, tile);
    let frame_budget = Duration::from_micros(1_000_000 / TARGET_FPS);
    let mut last_audio = Instant::now();
    let mut last_heartbeat = Instant::now();
    let mut last_full = Instant::now();
    let mut prev: Option<Vec<u8>> = None;
    // pc screen size the last META told the projector; none = no META yet
    let mut meta_for: Option<Option<(u32, u32)>> = None;
    let mut sent = 0u64;
    let mut bytes = 0u64;
    let started = Instant::now();

    let reason = 'cast: {
        while running.load(Ordering::Relaxed) {
            let t0 = Instant::now();

            // upkeep first, so session lives even while capture waits
            if let Err(e) = client.service_control() {
                break 'cast format!("Control channel: {e}");
            }
            // old path has no 0x010E / 0x0108 at all
            if !client.old_dialect && last_heartbeat.elapsed() > Duration::from_secs(30) {
                let _ = client.send_control("0x0108 status reply (30 s heartbeat)", &protocol::response_0x0108(my_ip));
                last_heartbeat = Instant::now();
            }
            if last_audio.elapsed() > Duration::from_secs(1) {
                last_audio = Instant::now() - AUDIO_SLICE;
            }
            while last_audio.elapsed() >= AUDIO_SLICE {
                if let Err(e) = client.send_audio_slice() {
                    break 'cast format!("Audio channel: {e}");
                }
                last_audio += AUDIO_SLICE;
            }

            // paused: keep the session, send no picture; whole frame again on resume
            if client.paused {
                prev = None;
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }

            // wrong size = grabber bug; skip it, never slice past the buffer
            let Some(screen) = grabber.grab(layout).filter(|s| s.len() == layout.bytes()) else {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            let t_capture = t0.elapsed();
            // iProjection sends META at start and on a display change only (CaptureProccess PJCON:0x481c2)
            let screen_size = grabber.screen_size();
            let new_display = meta_for != Some(screen_size);

            let plan = match &prev {
                _ if new_display => Plan::Full,
                Some(p) if !full_only && last_full.elapsed() < FULL_REFRESH => match dirty_rects(p, &screen, layout) {
                    Some(r) if r.is_empty() => Plan::Skip,
                    Some(r) => Plan::Partial(send_tiles(&r, tile, layout)),
                    None => Plan::Full,
                },
                _ => Plan::Full,
            };

            let parts = match &plan {
                Plan::Skip => None,
                Plan::Full => {
                    last_full = Instant::now();
                    Some((whole.as_slice(), new_display))
                }
                Plan::Partial(rects) => Some((rects.as_slice(), false)),
            };
            let frame = parts.map(|(rects, with_meta)| {
                let jpegs = encode_all(&screen, layout, rects);
                let tiles: Vec<VideoTile> =
                    rects.iter().zip(&jpegs).map(|(r, jpeg)| VideoTile { jpeg, x: r.x, y: r.y, w: r.w, h: r.h }).collect();
                let meta = with_meta.then(|| display_meta(&client.caps, screen_size, layout)).flatten();
                protocol::build_video_frame(my_ip, &tiles, meta.as_deref())
            });
            if frame.is_some() && new_display {
                meta_for = Some(screen_size);
            }
            let t_encode = t0.elapsed();

            if let Some(frame) = &frame {
                if let Err(e) = protocol::send_frame(&mut client.s_video, frame) {
                    break 'cast format!("{e}");
                }
                sent += 1;
                bytes += frame.len() as u64;
                if sent <= 5 || sent.is_multiple_of(100) {
                    let total_ms = t0.elapsed().as_millis().max(1);
                    logln!(
                        "  Frame {sent}: {} cap={}ms enc={}ms send={}ms ({}KB)",
                        match &plan { Plan::Partial(r) => format!("{} part(s)", r.len()), _ => "full".into() },
                        t_capture.as_millis(),
                        (t_encode - t_capture).as_millis(),
                        total_ms.saturating_sub(t_encode.as_millis()),
                        frame.len() / 1024,
                    );
                    // all black almost always = os blocked capture (bars are black anyway, so check all)
                    if screen.iter().all(|&b| b == 0) {
                        logln!("\n[!] WARNING: the captured frame is entirely black.");
                        logln!("    -> On Wayland, approve the screen-share prompt when it appears.");
                        logln!("    -> On macOS, allow Screen Recording in System Settings > Privacy.\n");
                    }
                }
            }
            prev = Some(screen);

            let elapsed = t0.elapsed();
            if elapsed < frame_budget {
                std::thread::sleep(frame_budget - elapsed);
            }
        }
        "Stopped".to_string()
    };
    logln!(
        "[cast] stream ended after {:.1} s: {sent} frames, {} KB sent, reason: {reason}",
        started.elapsed().as_secs_f32(),
        bytes / 1024
    );
    reason
}

// META for this pc screen: frame size, screen size, where layout.fit put the picture
fn display_meta(caps: &protocol::ProjectorCaps, screen: Option<(u32, u32)>, layout: Layout) -> Option<Vec<u8>> {
    let (sw, sh) = screen.unwrap_or((layout.w, layout.h));
    let (x, y, w, h) = layout.fit(sw, sh);
    let u = |v: u32| v.min(u16::MAX as u32) as u16;
    protocol::meta_block(caps, (u(layout.w), u(layout.h)), (u(sw), u(sh)), (u(x), u(y), u(w), u(h)))
}

// changed areas between two rgb frames, in 32 px cells, last row/column cut at the edge (send_tiles pads and
// cuts them). empty = no change, none = send whole frame
pub fn dirty_rects(prev: &[u8], cur: &[u8], layout: Layout) -> Option<Vec<Rect>> {
    let (w, h) = (layout.w as usize, layout.h as usize);
    if prev.len() != cur.len() || cur.len() != layout.bytes() {
        return None;
    }
    let (cols, rows) = (w.div_ceil(CELL), h.div_ceil(CELL));
    let changed = |r: usize, c: usize| {
        let row_bytes = (CELL.min(w - c * CELL)) * 3;
        (r * CELL..((r + 1) * CELL).min(h)).any(|y| {
            let at = (y * w + c * CELL) * 3;
            prev[at..at + row_bytes] != cur[at..at + row_bytes]
        })
    };

    // runs per cell row, grown down while next row has same run
    let mut open: Vec<(usize, usize, usize, usize)> = Vec::new(); // c0, c1, r0, r1 (exclusive)
    let mut done: Vec<(usize, usize, usize, usize)> = Vec::new();
    for r in 0..rows {
        let mut runs = Vec::new();
        let mut c = 0;
        while c < cols {
            if changed(r, c) {
                let c0 = c;
                while c < cols && changed(r, c) {
                    c += 1;
                }
                runs.push((c0, c));
            } else {
                c += 1;
            }
        }
        let mut next = Vec::new();
        for (c0, c1) in runs {
            match open.iter().position(|o| o.0 == c0 && o.1 == c1) {
                Some(i) => {
                    let mut o = open.swap_remove(i);
                    o.3 = r + 1;
                    next.push(o);
                }
                None => next.push((c0, c1, r, r + 1)),
            }
        }
        done.append(&mut open);
        open = next;
    }
    done.append(&mut open);

    let px = |v: usize, max: usize| (v * CELL).min(max) as u16;
    let mut rects: Vec<Rect> = done
        .iter()
        .map(|&(c0, c1, r0, r1)| Rect { x: px(c0, w), y: px(r0, h), w: px(c1, w) - px(c0, w), h: px(r1, h) - px(r0, h) })
        .collect();
    if rects.len() > NOISE_RECTS {
        return None;
    }
    // ponytail: greedy o(n^3) merge, fine at <=64 parts; smarter packing if tiles ever matter more
    while rects.len() > MAX_RECTS {
        let mut best = (0, 1, u32::MAX);
        for i in 0..rects.len() {
            for j in i + 1..rects.len() {
                let waste = rect_area(&union(&rects[i], &rects[j])).saturating_sub(rect_area(&rects[i]) + rect_area(&rects[j]));
                if waste < best.2 {
                    best = (i, j, waste);
                }
            }
        }
        let merged = union(&rects[best.0], &rects[best.1]);
        rects.swap_remove(best.1);
        rects[best.0] = merged;
    }
    if rects.iter().map(rect_area).sum::<u32>() as f32 > MAX_PARTIAL_AREA * (w * h) as f32 {
        return None;
    }
    Some(rects)
}

// jpeg margin around a change (iProjection ExpandRectList PJCON:0x856e0)
const PAD: u16 = 16;

// changed areas to the tiles iProjection sends (ExpandRectList + AlignRectList): +16 px every side, start floored
// to 16, size up to 16 with a 48 minimum, inside the frame, cut at the tile limit. jpeg edges then sit on
// unchanged pixels, so no seam shows next to the change
pub fn send_tiles(rects: &[Rect], tile: (u16, u16), layout: Layout) -> Vec<Rect> {
    let (fw, fh) = (layout.w as u16, layout.h as u16);
    let grow = |at: u16, len: u16, max: u16| {
        let a = at.saturating_sub(PAD) & !15;
        let b = (at + len + PAD).min(max);
        (a, (b - a).next_multiple_of(16).max(48).min(max - a))
    };
    rects
        .iter()
        .flat_map(|r| {
            let ((x, w), (y, h)) = (grow(r.x, r.w, fw), grow(r.y, r.h, fh));
            split_tile(&Rect { x, y, w, h }, tile)
        })
        .collect()
}

// pixel count of rect
fn rect_area(r: &Rect) -> u32 {
    r.w as u32 * r.h as u32
}

// smallest rect covering both
fn union(a: &Rect, b: &Rect) -> Rect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Rect { x, y, w: (a.x + a.w).max(b.x + b.w) - x, h: (a.y + a.h).max(b.y + b.h) - y }
}

// cut rect into tiles no bigger than tile limit, from its origin like windows
fn split_tile(r: &Rect, (max_w, max_h): (u16, u16)) -> Vec<Rect> {
    let mut out = Vec::new();
    let mut y = r.y;
    while y < r.y + r.h {
        let h = max_h.min(r.y + r.h - y);
        let mut x = r.x;
        while x < r.x + r.w {
            let w = max_w.min(r.x + r.w - x);
            out.push(Rect { x, y, w, h });
            x += w;
        }
        y += h;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{STREAM_H, STREAM_W};

    const L: Layout = Layout { w: STREAM_W, h: STREAM_H, fill: false };

    // speed base for perf work: 1080p bgra in, scale + diff + jpeg per frame. run:
    // cargo test -p libremp-core --release frame_cost -- --ignored --nocapture
    #[test]
    #[ignore]
    fn frame_cost() {
        let (sw, sh) = (1920u32, 1080u32);
        let mut src: Vec<u8> = (0..sw * sh * 4).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        let whole = split_tile(&Rect { x: 0, y: 0, w: STREAM_W as u16, h: STREAM_H as u16 }, MAX_TILE);
        let mut prev = capture::fit_bgra_to_rgb(&src, sw, sh, L);
        let n = 48u32;
        let (mut scale, mut diff, mut full, mut part) = (Duration::ZERO, Duration::ZERO, Duration::ZERO, Duration::ZERO);
        for f in 0..n as usize {
            // typing-sized change: one 200x40 box moves each frame
            for y in 500..540 {
                let at = (y * sw as usize + (f * 30) % 1700) * 4;
                src[at..at + 800].iter_mut().for_each(|b| *b = b.wrapping_add(97));
            }
            let t = Instant::now();
            let cur = capture::fit_bgra_to_rgb(&src, sw, sh, L);
            scale += t.elapsed();
            let t = Instant::now();
            let rects = send_tiles(&dirty_rects(&prev, &cur, L).unwrap_or_default(), MAX_TILE, L);
            diff += t.elapsed();
            let t = Instant::now();
            assert!(encode_all(&cur, L, &whole).iter().all(|j| j.len() > 1000), "jpeg came out empty");
            full += t.elapsed();
            let t = Instant::now();
            encode_all(&cur, L, &rects);
            part += t.elapsed();
            prev = cur;
        }
        let ms = |d: Duration| d.as_secs_f64() * 1000.0 / n as f64;
        let per_frame = ms(scale) + ms(diff) + ms(part);
        println!(
            "frame_cost 1920x1080: scale {:.2} ms, diff {:.2} ms, full jpeg {:.2} ms, part jpeg {:.2} ms; partial frame {:.2} ms = {:.0} fps max",
            ms(scale), ms(diff), ms(full), ms(part), per_frame, 1000.0 / per_frame
        );
    }

    fn blank() -> Vec<u8> {
        vec![0u8; (STREAM_W * STREAM_H * 3) as usize]
    }

    fn paint(buf: &mut [u8], x: usize, y: usize, w: usize, h: usize) {
        for yy in y..y + h {
            for xx in x..x + w {
                buf[(yy * STREAM_W as usize + xx) * 3] = 200;
            }
        }
    }

    // same frame, nothing to send
    #[test]
    fn no_change_is_empty() {
        assert_eq!(dirty_rects(&blank(), &blank(), L), Some(vec![]));
    }

    // small change snaps out to 32px cells
    #[test]
    fn small_change_snaps_to_cells() {
        let mut cur = blank();
        paint(&mut cur, 40, 70, 10, 3);
        assert_eq!(dirty_rects(&blank(), &cur, L), Some(vec![Rect { x: 32, y: 64, w: 32, h: 32 }]));
    }

    // two far spots stay two parts
    #[test]
    fn two_spots_two_parts() {
        let mut cur = blank();
        paint(&mut cur, 0, 0, 5, 5);
        paint(&mut cur, 1000, 680, 5, 5);
        let r = dirty_rects(&blank(), &cur, L).unwrap();
        assert_eq!(r.len(), 2);
        assert!(r.contains(&Rect { x: 992, y: 672, w: 32, h: 32 }));
    }

    // a change grows 16 px each side, aligned to 16, min 48, clamped at the frame edge, split at the tile limit
    #[test]
    fn send_tiles_pad_like_iprojection() {
        let small = send_tiles(&[Rect { x: 32, y: 64, w: 32, h: 32 }], MAX_TILE, L);
        assert_eq!(small, [Rect { x: 16, y: 48, w: 64, h: 64 }]);
        let corner = send_tiles(&[Rect { x: 992, y: 736, w: 32, h: 32 }], MAX_TILE, L);
        assert_eq!(corner, [Rect { x: 976, y: 720, w: 48, h: 48 }]);
        let tiny = send_tiles(&[Rect { x: 0, y: 0, w: 8, h: 8 }], MAX_TILE, L);
        assert_eq!(tiny, [Rect { x: 0, y: 0, w: 48, h: 48 }]);
        let wide = send_tiles(&[Rect { x: 0, y: 0, w: 640, h: 32 }], MAX_TILE, L);
        assert_eq!(wide, [Rect { x: 0, y: 0, w: 624, h: 48 }, Rect { x: 624, y: 0, w: 32, h: 48 }]);
    }

    // tall same-width runs merge into one part
    #[test]
    fn column_merges() {
        let mut cur = blank();
        paint(&mut cur, 100, 100, 50, 200);
        assert_eq!(dirty_rects(&blank(), &cur, L), Some(vec![Rect { x: 96, y: 96, w: 64, h: 224 }]));
    }

    // big change means whole frame
    #[test]
    fn big_change_is_full() {
        let mut cur = blank();
        paint(&mut cur, 0, 0, 1024, 600);
        assert_eq!(dirty_rects(&blank(), &cur, L), None);
    }

    // many spots merge down to few parts that still cover every spot
    #[test]
    fn many_spots_merge() {
        let mut cur = blank();
        for i in 0..10 {
            paint(&mut cur, i * 64, 300, 4, 4);
        }
        let r = dirty_rects(&blank(), &cur, L).unwrap();
        assert_eq!(r.len(), MAX_RECTS);
        assert!((0..10).all(|i| r.iter().any(|p| p.x as usize <= i * 64 && i * 64 < (p.x + p.w) as usize && p.y == 288)));
        assert_eq!(r.iter().map(rect_area).sum::<u32>(), 12 * 32 * 32);
    }

    // far corners stay two small parts, not one giant box
    #[test]
    fn corners_stay_small() {
        let mut cur = blank();
        for i in 0..6 {
            paint(&mut cur, 10 + i * 64, 10, 4, 4);
            paint(&mut cur, 1000 - i * 64, 740, 4, 4);
        }
        let r = dirty_rects(&blank(), &cur, L).unwrap();
        assert!(r.iter().map(rect_area).sum::<u32>() < 20 * 32 * 32, "{r:?}");
    }

    // screen full of noise sends whole frame
    #[test]
    fn noise_is_full() {
        let mut cur = blank();
        for r in 0..24 {
            for c in (0..32).step_by(2) {
                paint(&mut cur, c * 32, r * 32, 2, 2);
            }
        }
        assert_eq!(dirty_rects(&blank(), &cur, L), None);
    }

    // wide part cut at windows tile limits, all 16-aligned
    #[test]
    fn split_at_limits() {
        let parts = split_tile(&Rect { x: 0, y: 0, w: 1024, h: 480 }, MAX_TILE);
        assert_eq!(parts.len(), 4);
        assert!(parts.iter().all(|p| p.w <= 624 && p.h <= 416 && p.x % 16 == 0 && p.w % 16 == 0));
        assert_eq!(parts.iter().map(|p| p.w as u32 * p.h as u32).sum::<u32>(), 1024 * 480);
    }

    // wrong size input never panics
    #[test]
    fn bad_size_is_full() {
        assert_eq!(dirty_rects(&[0; 10], &[0; 10], L), None);
    }

    // whole frame cut at default limit = windows' four keyframe tiles, byte for byte layout
    #[test]
    fn whole_frame_matches_windows_tiles() {
        let t = |x, y, w, h| Rect { x, y, w, h };
        assert_eq!(
            split_tile(&t(0, 0, 1024, 768), MAX_TILE),
            vec![t(0, 0, 624, 416), t(624, 0, 400, 416), t(0, 416, 624, 352), t(624, 416, 400, 352)]
        );
    }

    // projector limit only shrinks tiles, stays 16-aligned; unknown = windows size
    #[test]
    fn tile_limit_obeys_projector() {
        assert_eq!(tile_limit(None), MAX_TILE);
        assert_eq!(tile_limit(Some((656, 416))), MAX_TILE);
        assert_eq!(tile_limit(Some((500, 300))), (496, 288));
        assert_eq!(tile_limit(Some((0, 0))), (16, 16));
        let parts = split_tile(&Rect { x: 0, y: 0, w: 1024, h: 768 }, tile_limit(Some((500, 300))));
        assert!(parts.iter().all(|p| p.w <= 496 && p.h <= 288));
        assert_eq!(parts.iter().map(|p| p.w as u32 * p.h as u32).sum::<u32>(), 1024 * 768);
    }

    // EB-536Wi: windows sent this META for a 1600x1200 screen (robinpecha's pcap, issue #7)
    #[test]
    fn meta_matches_windows_on_eb536wi() {
        let caps = protocol::ProjectorCaps { frame: Some((1280, 800)), flags: vec![0x02, 0, 0, 0x04], ..Default::default() };
        let (fw, fh) = caps.frame_size();
        let meta = display_meta(&caps, Some((1600, 1200)), Layout { w: fw as u32, h: fh as u32, fill: false }).unwrap();
        let windows = crate::hex::decode(
            "cc0000000500032020200001ff00ff00ff00100800000000064004b0006a0000042a032000000000000000000000",
        )
        .unwrap();
        assert_eq!(meta, windows);
    }

    // frame not a multiple of 32: change in the cut-off last cell row still found, rect stays inside
    #[test]
    fn edge_cells_count_on_odd_frames() {
        let l = Layout { w: 1920, h: 1080, fill: false };
        let mut cur = vec![0u8; l.bytes()];
        cur[(1079 * 1920 + 1919) * 3] = 9;
        assert_eq!(dirty_rects(&vec![0u8; l.bytes()], &cur, l), Some(vec![Rect { x: 1888, y: 1056, w: 32, h: 24 }]));
    }
}
