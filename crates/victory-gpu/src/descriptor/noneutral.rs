//! `VICTORY_NO_NEUTRAL=1` (off by default): a texture slot that shows the
//! neutral stand-in ([`super::host`]'s `neutral_for`, gray 0x80, which lit
//! surfaces turn white: grey faces, arms and shirts) while its texture waits
//! for room on the card shows a tiny copy of the right texture instead: its
//! smallest level of at most [`TINY_TEXELS`] texels a side, detiled on the
//! CPU from title memory, and copied to a texture on the card.
//! The right colors at low detail, until the texture itself is shown.
//!
//! Taken from Darner's `noneutral.rs` (their (b), the tiny copy, with its
//! format and view checks), fitted to this host:
//!
//! - Darner writes each tiny copy into a texture in CPU-written memory (a
//!   custom heap), whole as soon as it is written. Through vkd3d-proton such
//!   a texture takes 3.5-5 ms to make (a texture on the card: 1-5 us), and
//!   its bytes reach the card only by a copy at the next submission. Here a
//!   tiny copy is a texture on the card, filled by one copy list a frame on
//!   a copy queue of its own ([`Copier`]), and put in its slot only once
//!   that copy has run ([`ready`]): lists that may still run read the slot
//!   by index, and must not find a texture not filled yet.
//! - It is made a frame after the slot was given the neutral texture
//!   ([`want`]), as the texture pass looks at memory written a frame before
//!   (by when a write under way has landed): not from memory the title is
//!   still writing.
//! - Only for slots that still show the neutral texture of the same record
//!   then: a texture that comes in a frame or two later (most) is never
//!   copied. What it is for is the slots held for want of room, which wait
//!   for minutes on a full card.
//! - Their other ways (an upload before the draw, keeping what the slot
//!   showed) are this host's `KEEP_SHOWN` and texture queue already.
//!
//! Every 600 frames a line says what was done (`no neutral:`), with the CPU
//! time the copies took. They are made on a thread of their own
//! ([`worker`]), at most [`MOST_PER_FRAME`] a frame and for at most
//! [`FRAME_BUDGET`] of CPU time.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::View;

/// `VICTORY_NO_NEUTRAL=1`: on ([`self`]).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse(std::env::var("VICTORY_NO_NEUTRAL").ok().as_deref()))
}

fn parse(v: Option<&str>) -> bool {
    v.map(str::trim) == Some("1")
}

/// Why no tiny copy was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoTiny {
    NotTexture,
    Dimension,
    Layout,
    Xor,
    Format,
    Slices,
    TooBig,
    Unmapped,
    NotMade,
    /// Made, but no view of it D3D12 takes ([`stand_in_srv`]).
    View,
}

const NO_TINY: usize = 10;
const NO_TINY_NAMES: [&str; NO_TINY] = [
    "not a texture",
    "dimension",
    "layout",
    "xor",
    "format",
    "slices",
    "too big",
    "unmapped",
    "not made",
    "view",
];

/// The largest side of a tiny copy, in texels.
pub(crate) const TINY_TEXELS: u32 = 16;
/// The most array slices (cube faces) a tiny copy has.
pub(crate) const MOST_SLICES: u32 = 256;
/// The most title memory read at once for one: a single 2D texture reads
/// only the start of its memory (its smallest levels lie there), an array
/// all of it;
/// else ([`gather`]) the span a slice's level lies in.
const MOST_READ: u64 = 1 << 20;
/// The most title memory [`gather`] reads for one tiny copy.
const MOST_GATHER: u64 = 4 << 20;
/// The most tiny copies made in one frame (the rest wait for the next): a
/// bound on the CPU time a frame spends here.
pub(crate) const MOST_PER_FRAME: usize = 64;
/// The most CPU time one frame's tiny copies take ([`worker`]): the asks
/// left go back for the next frame.
const FRAME_BUDGET: std::time::Duration = std::time::Duration::from_millis(2);
/// A tiny copy that takes longer than this to read is told (at most one a
/// line), with what it read.
const SLOW_NS: u64 = 10_000_000;
/// The most slots waiting for a tiny copy at once.
const MOST_WANTED: usize = 1 << 14;
/// A tiny copy of all zeros is not shown (an all-zero BC1 block is opaque
/// black: black road markings and faces for a frame or more, where the
/// neutral texture was gray); its slot asks again this many frames later,
/// at most [`ZERO_TRIES`] times, and stays neutral meanwhile.
const ZERO_RETRY_FRAMES: u64 = 30;
const ZERO_TRIES: u8 = 8;
/// A slot that goes on showing its tiny copy when held again has the
/// texture's bytes read again at most this often, and a new tiny copy if
/// they changed (streamed in since).
const REFRESH_FRAMES: u64 = 60;
/// The most tiny copies put in their slots in one frame (the rest the next):
/// a bound on the recording thread's time here.
const MOST_SHOWN_PER_FRAME: usize = 256;

/// What was done since the start.
pub(crate) struct Counters {
    /// Slots given the neutral texture and asked a tiny copy for.
    pub(crate) wanted: AtomicU64,
    /// Asks dropped for want of room in the list.
    pub(crate) wanted_dropped: AtomicU64,
    /// Asks no longer wanted when their frame came (the texture was shown,
    /// or the slot written again).
    pub(crate) stale: AtomicU64,
    /// Tiny copies made, and found made with the same bytes.
    pub(crate) made: AtomicU64,
    pub(crate) cached: AtomicU64,
    /// Of those, all zeros (not streamed in yet, or black).
    pub(crate) zeros: AtomicU64,
    /// Put in their slot, and dropped before (the slot moved on).
    pub(crate) shown: AtomicU64,
    pub(crate) dropped: AtomicU64,
    /// Slots that went on showing their tiny copy when they were held again.
    pub(crate) kept: AtomicU64,
    /// Why none, by [`NoTiny`].
    pub(crate) no_tiny: [AtomicU64; NO_TINY],
    /// CPU time making them (and failing to), on [`worker`]; the longest
    /// one since the last line, and the most one frame's batch took.
    pub(crate) ns: AtomicU64,
    pub(crate) most_ns: AtomicU64,
    pub(crate) batch_most_ns: AtomicU64,
    /// The most the recording thread spent here in a frame since the last
    /// line (taking the asks, writing the slots).
    pub(crate) frame_most_ns: AtomicU64,
    /// Reads of one tiny copy by time: bucket `i` up to 2^(i+1) us.
    pub(crate) by_time: [AtomicU64; 24],
    /// Asks put back for the next frame, the frame's time being spent.
    pub(crate) put_back: AtomicU64,
    /// Stand-in views D3D12 would refuse, not written.
    pub(crate) refused_views: AtomicU64,
    /// Tiny copies of all zeros not shown, and the asks made again for them.
    pub(crate) zeros_held: AtomicU64,
    pub(crate) zeros_again: AtomicU64,
    /// Reads again of a tiny copy's texture, and of those the ones whose
    /// bytes had changed (a new tiny copy).
    pub(crate) refresh_checks: AtomicU64,
    pub(crate) refreshed: AtomicU64,
    /// Slots that showed a tiny copy and then the neutral texture (written
    /// again with another texture), or the texture itself.
    pub(crate) tiny_to_neutral: AtomicU64,
    pub(crate) tiny_to_texture: AtomicU64,
}

pub(crate) static COUNTS: Counters = Counters {
    wanted: AtomicU64::new(0),
    wanted_dropped: AtomicU64::new(0),
    stale: AtomicU64::new(0),
    made: AtomicU64::new(0),
    cached: AtomicU64::new(0),
    zeros: AtomicU64::new(0),
    shown: AtomicU64::new(0),
    dropped: AtomicU64::new(0),
    kept: AtomicU64::new(0),
    no_tiny: [const { AtomicU64::new(0) }; NO_TINY],
    ns: AtomicU64::new(0),
    most_ns: AtomicU64::new(0),
    batch_most_ns: AtomicU64::new(0),
    frame_most_ns: AtomicU64::new(0),
    by_time: [const { AtomicU64::new(0) }; 24],
    put_back: AtomicU64::new(0),
    refused_views: AtomicU64::new(0),
    zeros_held: AtomicU64::new(0),
    zeros_again: AtomicU64::new(0),
    refresh_checks: AtomicU64::new(0),
    refreshed: AtomicU64::new(0),
    tiny_to_neutral: AtomicU64::new(0),
    tiny_to_texture: AtomicU64::new(0),
};

/// A slot given the neutral texture, to be made a tiny copy for from frame
/// `frame + 1` on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Want {
    pub(crate) heap: usize,
    pub(crate) index: u32,
    pub(crate) handle: u64,
    pub(crate) key: u64,
    pub(crate) frame: u64,
    /// Asks made again after a tiny copy of all zeros.
    pub(crate) tries: u8,
    /// A read again of a tiny copy shown now: a new one only if its bytes
    /// changed.
    pub(crate) refresh: bool,
}

/// A tiny copy made, for slot `want.index`, shown when the copy of value
/// `after` on [`Copier`]'s fence has run.
pub(crate) struct Made {
    pub(crate) want: Want,
    pub(crate) after: u64,
    pub(crate) tiny: ID3D12Resource,
    pub(crate) dimension: u32,
    pub(crate) format: u32,
    pub(crate) mapping: u32,
    /// Of the bytes it holds.
    pub(crate) digest: u64,
}

static WANTED: Mutex<Vec<Want>> = Mutex::new(Vec::new());
static MADE: Mutex<Vec<Made>> = Mutex::new(Vec::new());
/// A slot showing a tiny copy: the record it is of, the texture (its
/// address), the digest of its bytes and the frame they were last read.
#[derive(Clone, Copy)]
struct Shown {
    key: u64,
    raw: usize,
    digest: u64,
    read: u64,
}

/// Slots that show a tiny copy now, by heap and slot.
static SHOWING: Mutex<Option<std::collections::HashMap<(usize, u32), Shown>>> = Mutex::new(None);

/// Slot `index` of heap `heap` was given the neutral texture for the record
/// `key` at `handle`: a tiny copy is made of it from the next frame on.
pub(crate) fn want(heap: usize, index: u32, handle: u64, key: u64) {
    let mut wanted = WANTED.lock().unwrap_or_else(|e| e.into_inner());
    if wanted.len() >= MOST_WANTED {
        COUNTS.wanted_dropped.fetch_add(1, Relaxed);
        return;
    }
    COUNTS.wanted.fetch_add(1, Relaxed);
    let frame = crate::frame::current();
    wanted.push(Want {
        heap,
        index,
        handle,
        key,
        frame,
        tries: 0,
        refresh: false,
    });
    drop(wanted);
    trace(heap, index, "neutral, a tiny copy asked for", key);
}

/// Slot `index` of heap `heap` goes on showing its tiny copy for record
/// `key` (held again): its texture's bytes are read again if they were
/// not for [`REFRESH_FRAMES`], and a new tiny copy shown if they changed.
pub(crate) fn held_again(heap: usize, index: u32, handle: u64, key: u64) {
    COUNTS.kept.fetch_add(1, Relaxed);
    let frame = crate::frame::current();
    let due = SHOWING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|m| m.get_mut(&(heap, index)))
        .is_some_and(|s| {
            let due = s.key == key && frame.saturating_sub(s.read) >= REFRESH_FRAMES;
            if due {
                s.read = frame;
            }
            due
        });
    if !due {
        return;
    }
    let mut wanted = WANTED.lock().unwrap_or_else(|e| e.into_inner());
    if wanted.len() < MOST_WANTED {
        wanted.push(Want {
            heap,
            index,
            handle,
            key,
            frame,
            tries: 0,
            refresh: true,
        });
    }
}

/// Slot `index` of heap `heap` no longer shows its tiny copy, if it did:
/// it shows the neutral texture (`texture` false) or the texture itself.
pub(crate) fn left(heap: usize, index: u32, texture: bool) {
    let was = SHOWING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|m| m.remove(&(heap, index)));
    if let Some(s) = was {
        if texture {
            COUNTS.tiny_to_texture.fetch_add(1, Relaxed);
            trace(heap, index, "the texture itself, after its tiny copy", s.key);
        } else {
            COUNTS.tiny_to_neutral.fetch_add(1, Relaxed);
            trace(heap, index, "neutral again, after a tiny copy", s.key);
        }
    }
}

/// `VICTORY_NN_TRACE=<n>`: the log tells every change of what up to `n`
/// slots show (of those given the neutral texture, one slot in 61), from
/// the neutral texture on: the order of neutral, tiny copy and texture.
pub(crate) fn trace(heap: usize, index: u32, what: &str, key: u64) {
    static MOST: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let most = *MOST.get_or_init(|| {
        std::env::var("VICTORY_NN_TRACE")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0)
    });
    if most == 0 {
        return;
    }
    static SLOTS: Mutex<Option<std::collections::HashSet<(usize, u32)>>> = Mutex::new(None);
    static LINES: AtomicU64 = AtomicU64::new(0);
    {
        let mut slots = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        let slots = slots.get_or_insert_with(Default::default);
        if !slots.contains(&(heap, index)) {
            if slots.len() >= most || !index.is_multiple_of(61) || !what.starts_with("neutral, ") {
                return;
            }
            slots.insert((heap, index));
        }
    }
    if LINES.fetch_add(1, Relaxed) < most as u64 * 40 {
        tracing::info!(
            "no neutral trace: slot {index} frame {}: {what} (record {key:#x})",
            crate::frame::current()
        );
    }
}

/// The asks of heap `heap` from before `frame`, at most [`MOST_PER_FRAME`];
/// the rest stay.
pub(crate) fn wanted_before(heap: usize, frame: u64) -> Vec<Want> {
    let mut wanted = WANTED.lock().unwrap_or_else(|e| e.into_inner());
    let mut taken = Vec::new();
    wanted.retain(|w| {
        let take = w.heap == heap && w.frame < frame && taken.len() < MOST_PER_FRAME;
        if take {
            taken.push(*w);
        }
        !take
    });
    taken
}

/// The tiny copies of heap `heap` whose copy on the card has run.
pub(crate) fn ready(heap: usize) -> Vec<Made> {
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if made.is_empty() {
        return Vec::new();
    }
    let done = Copier::done();
    let mut ready = Vec::new();
    made.retain(|m| {
        let take = m.want.heap == heap && m.after <= done && ready.len() < MOST_SHOWN_PER_FRAME;
        if take {
            ready.push(Made {
                want: m.want,
                after: m.after,
                tiny: m.tiny.clone(),
                dimension: m.dimension,
                format: m.format,
                mapping: m.mapping,
                digest: m.digest,
            });
        }
        !take
    });
    ready
}

/// Slot `index` of heap `heap` shows `tiny`, the tiny copy for record `key`.
pub(crate) fn showing(heap: usize, index: u32, key: u64, tiny: &ID3D12Resource, digest: u64) {
    use windows::core::Interface;
    SHOWING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(Default::default)
        .insert(
            (heap, index),
            Shown {
                key,
                raw: tiny.as_raw() as usize,
                digest,
                read: crate::frame::current(),
            },
        );
}

/// The digest of the bytes of the tiny copy slot `index` of heap `heap`
/// shows for record `key`, if it shows one.
fn shown_digest(heap: usize, index: u32, key: u64) -> Option<u64> {
    SHOWING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(&(heap, index)))
        .filter(|s| s.key == key)
        .map(|s| s.digest)
}

/// Whether slot `index` of heap `heap` shows the tiny copy for record `key`,
/// `kept` being the texture the slot keeps now.
pub(crate) fn shows(heap: usize, index: u32, key: u64, kept: Option<&ID3D12Resource>) -> bool {
    use windows::core::Interface;
    let Some(kept) = kept else {
        return false;
    };
    SHOWING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(&(heap, index)))
        .is_some_and(|s| s.key == key && s.raw == kept.as_raw() as usize)
}

/// After a frame's pass: its CPU time, and the line every 600 frames.
pub(crate) fn frame_done(ns: u64) {
    COUNTS.frame_most_ns.fetch_max(ns, Relaxed);
    static LAST: AtomicU64 = AtomicU64::new(0);
    let frame = crate::frame::current();
    let last = LAST.load(Relaxed);
    if frame >= last + 600 && LAST.compare_exchange(last, frame, Relaxed, Relaxed).is_ok() {
        report();
    }
}

/// The time (us, a bucket's upper end) at or under which `share` of the
/// reads in `by_time` took.
pub(crate) fn at_share(by_time: &[u64], share: f64) -> u64 {
    let all: u64 = by_time.iter().sum();
    let mut seen = 0;
    for (i, n) in by_time.iter().enumerate() {
        seen += n;
        if all > 0 && seen as f64 >= share * all as f64 {
            return 2 << i;
        }
    }
    0
}

fn report() {
    let c = &COUNTS;
    let tries = c.made.load(Relaxed)
        + c.cached.load(Relaxed)
        + c.no_tiny.iter().map(|n| n.load(Relaxed)).sum::<u64>();
    let ns = c.ns.load(Relaxed);
    let by_time: Vec<u64> = c.by_time.iter().map(|n| n.load(Relaxed)).collect();
    let why: Vec<String> = c
        .no_tiny
        .iter()
        .zip(NO_TINY_NAMES)
        .filter(|(n, _)| n.load(Relaxed) > 0)
        .map(|(n, name)| format!("{name} {}", n.load(Relaxed)))
        .collect();
    tracing::info!(
        "no neutral: {} tiny copies shown ({} dropped, {} kept when held again); {} made, {} the same bytes again, {} of zeros; asked {} ({} no longer wanted, {} not taken); none: {}; CPU on its thread {:.0} us each, p50 <= {} us, p99 <= {} us; since the last line longest {:.0} us, most a frame's batch {:.0} us, most on the recording thread in a frame {:.0} us; {} views refused; {} asks put back for the next frame; {} of zeros not shown ({} asked again), {} read again ({} changed: a new tiny copy); after a tiny copy {} neutral again, {} the texture itself",
        c.shown.load(Relaxed),
        c.dropped.load(Relaxed),
        c.kept.load(Relaxed),
        c.made.load(Relaxed),
        c.cached.load(Relaxed),
        c.zeros.load(Relaxed),
        c.wanted.load(Relaxed),
        c.stale.load(Relaxed),
        c.wanted_dropped.load(Relaxed),
        if why.is_empty() {
            "0".to_string()
        } else {
            why.join(", ")
        },
        ns as f64 / 1e3 / tries.max(1) as f64,
        at_share(&by_time, 0.5),
        at_share(&by_time, 0.99),
        c.most_ns.swap(0, Relaxed) as f64 / 1e3,
        c.batch_most_ns.swap(0, Relaxed) as f64 / 1e3,
        c.frame_most_ns.swap(0, Relaxed) as f64 / 1e3,
        c.refused_views.load(Relaxed),
        c.put_back.load(Relaxed),
        c.zeros_held.load(Relaxed),
        c.zeros_again.load(Relaxed),
        c.refresh_checks.load(Relaxed),
        c.refreshed.load(Relaxed),
        c.tiny_to_neutral.load(Relaxed),
        c.tiny_to_texture.load(Relaxed),
    );
}

/// The level of a `width` x `height` texture of `mips` levels a tiny copy is
/// made of: the largest whose sides are at most [`TINY_TEXELS`], else the
/// last.
#[cfg(test)]
pub(crate) fn tiny_level(width: u32, height: u32, mips: u32) -> u32 {
    tiny_level_of(width, height, 1, mips)
}

/// The tiny level (as `tiny_level`) of a texture `depth` deep (3D; else 1).
pub(crate) fn tiny_level_of(width: u32, height: u32, depth: u32, mips: u32) -> u32 {
    let last = mips.max(1) - 1;
    let fits = |l: u32| {
        [width, height, depth]
            .iter()
            .all(|&s| (s >> l).max(1) <= TINY_TEXELS)
    };
    (0..=last).find(|&l| fits(l)).unwrap_or(last)
}

/// Whether level `level` of a `width` x `height` texture `depth` deep (3D;
/// else 1) is at most [`TINY_TEXELS`] a side. A texture without such a
/// level (one level only, a chain cut short) has no tiny copy: its smallest
/// level is all of it (1024x1024 and screen-sized single levels took
/// 20-44 ms each to read on the street).
pub(crate) fn tiny_fits(width: u32, height: u32, depth: u32, level: u32) -> bool {
    [width, height, depth]
        .iter()
        .all(|&s| (s >> level).max(1) <= TINY_TEXELS)
}

/// SRV dimensions (the title's view words' second word).
const TEXTURE1D: u32 = 2;
const TEXTURE1D_ARRAY: u32 = 3;
const TEXTURE2D: u32 = 4;
const TEXTURE2D_ARRAY: u32 = 5;
const TEXTURE3D: u32 = 8;
const TEXTURECUBE: u32 = 9;
const TEXTURECUBE_ARRAY: u32 = 10;

/// The array slices of the texture a view of dimension `dimension` reads
/// (`first`, `count` from its words), of a texture of `slices`: the first
/// slice and how many the tiny copy holds, or why none.
pub(crate) fn tiny_slices(
    dimension: u32,
    first: u32,
    count: u32,
    slices: u32,
) -> Result<(u32, u32), NoTiny> {
    let (first, count) = match dimension {
        TEXTURE2D => (0, 1),
        TEXTURE2D_ARRAY => (first, count.min(slices.saturating_sub(first))),
        TEXTURECUBE => (0, 6),
        // (`first` a face, `count` cubes.)
        TEXTURECUBE_ARRAY => (
            first,
            count.saturating_mul(6).min(slices.saturating_sub(first)),
        ),
        _ => return Err(NoTiny::Dimension),
    };
    if count == 0 || first + count > slices {
        return Err(NoTiny::Slices);
    }
    if count > MOST_SLICES || (dimension == TEXTURECUBE_ARRAY && !count.is_multiple_of(6)) {
        return Err(NoTiny::Slices);
    }
    Ok((first, count))
}

/// Level `level` of slices `first..first + count` of a texture in `layout`
/// (3D: its depth slices, `first` 0), element by element through
/// [`victory_formats::texture::Layout::offset`]: any layout it addresses (the
/// XOR modes, arrays too large to read whole, 3D). `read(offset, bytes)`
/// fills `bytes` from the texture's memory at `offset`, false if it cannot
/// (memory not mapped). Linear rows of the level's elements, a slice after
/// the other.
pub(crate) fn gather(
    layout: &victory_formats::texture::Layout,
    level: u32,
    first: u32,
    count: u32,
    mut read: impl FnMut(u64, &mut [u8]) -> bool,
) -> Result<Vec<u8>, NoTiny> {
    let m = *layout.mips.get(level as usize).ok_or(NoTiny::Layout)?;
    let eb = layout.desc.element_bytes as usize;
    let elements = m.width as usize * m.height as usize;
    let plane = elements * eb;
    let mut out = vec![0u8; plane * count as usize];
    let mut offsets = Vec::with_capacity(elements);
    let mut span = Vec::new();
    let mut total = 0u64;
    for s in 0..count {
        offsets.clear();
        for y in 0..m.height {
            for x in 0..m.width {
                let at = layout.offset(level, x, y, first + s).map_err(|e| match e {
                    victory_formats::texture::Error::Unsupported => NoTiny::Xor,
                    _ => NoTiny::Layout,
                })?;
                offsets.push(at);
            }
        }
        let lo = offsets.iter().copied().min().ok_or(NoTiny::Layout)?;
        let hi = offsets.iter().copied().max().ok_or(NoTiny::Layout)? + eb as u64;
        total += hi - lo;
        if hi - lo > MOST_READ || total > MOST_GATHER {
            return Err(NoTiny::TooBig);
        }
        span.clear();
        span.resize((hi - lo) as usize, 0);
        if !read(lo, &mut span) {
            return Err(NoTiny::Unmapped);
        }
        let out = &mut out[s as usize * plane..(s as usize + 1) * plane];
        for (i, &at) in offsets.iter().enumerate() {
            let at = (at - lo) as usize;
            out[i * eb..(i + 1) * eb].copy_from_slice(&span[at..at + eb]);
        }
    }
    Ok(out)
}

/// The texture a texture view is of (held while it is read) and the view's
/// words (a view without a description: the resource's own). A placed view
/// only of a texture made already: looking must not make one.
fn view_words(view: &View) -> Result<(Held, [u32; 10]), NoTiny> {
    match view {
        View::Shader(r, Some(words)) if *r != 0 => Ok((Held::Title(*r), *words)),
        View::Shader(r, None) if *r != 0 => {
            let this = *r as crate::object::This;
            let words = crate::resource::own_view_words(this).ok_or(NoTiny::NotTexture)?;
            Ok((Held::Title(*r), words))
        }
        View::Placed(false, resource, desc) if resource[0] != 1 => {
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            let placed =
                crate::resource::texture_at_made(address, resource).ok_or(NoTiny::NotTexture)?;
            let words = desc[..10].try_into().map_err(|_| NoTiny::NotTexture)?;
            Ok((Held::Placed(placed), words))
        }
        _ => Err(NoTiny::NotTexture),
    }
}

/// The title texture a tiny copy is made of.
enum Held {
    /// A resource of the title's (the view holds it).
    Title(usize),
    /// A texture placed in memory, held here.
    Placed(crate::resource::Placed),
}

impl Held {
    fn this(&self) -> crate::object::This {
        match self {
            Held::Title(r) => *r as crate::object::This,
            Held::Placed(p) => p.this(),
        }
    }
}

/// A tiny copy made, by what it was made of: the title memory and its
/// description, the view's format and slices; the digest of its bytes.
type Key = (u64, [u32; 4], u32, u32, u32);
/// The texture, the digest of its bytes and the copy that fills it.
type Cache = std::collections::HashMap<Key, (ID3D12Resource, u64, u64)>;
static CACHE: Mutex<Option<Cache>> = Mutex::new(None);
static CACHE_ORDER: Mutex<std::collections::VecDeque<Key>> =
    Mutex::new(std::collections::VecDeque::new());
const CACHE_MOST: usize = 512;

/// The bytes of a tiny copy, read and detiled ([`read`]).
pub(crate) struct Bytes {
    key: Key,
    digest: u64,
    pub(crate) shape: Shape,
    /// In texels.
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// Array slices (3D: depth slices).
    pub(crate) count: u32,
    pub(crate) format: u32,
    /// Linear rows of elements (blocks), `row` bytes each, a slice
    /// `plane` bytes.
    pub(crate) linear: Vec<u8>,
    pub(crate) row: usize,
    pub(crate) plane: usize,
    /// All of them zero (not streamed in yet, or black): not shown.
    pub(crate) zeros: bool,
}

/// Hands one frame's asks (each a slot's ask and the view it shows) to
/// [`worker`]: the thread that records the frame's lists does not wait for
/// title memory to be read and detiled.
pub(crate) fn hand(asked: Vec<(Want, View)>) {
    static TO: std::sync::OnceLock<Option<Mutex<std::sync::mpsc::Sender<Vec<(Want, View)>>>>> =
        std::sync::OnceLock::new();
    let to = TO.get_or_init(|| {
        let (to, from) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("tiny copies".into())
            .spawn(move || worker(from))
            .ok()
            .map(|_| Mutex::new(to))
    });
    let sent = to.as_ref().is_some_and(|to| {
        to.lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(asked)
            .is_ok()
    });
    if !sent {
        tracing::warn!("no neutral: no thread for tiny copies");
    }
}

/// The thread that makes the tiny copies: a frame's asks at a time
/// ([`make_all`]).
fn worker(from: std::sync::mpsc::Receiver<Vec<(Want, View)>>) {
    while let Ok(asked) = from.recv() {
        if let Some(host) = crate::host::host() {
            make_all(&host.device, asked);
        }
    }
}

/// Makes the tiny copies of `asked` (each a slot's ask and the view it
/// shows): reads them, then one copy fills those not made already
/// ([`Copier`]); each is shown when its copy has run ([`ready`]).
pub(crate) fn make_all(device: &ID3D12Device, asked: Vec<(Want, View)>) {
    let began = std::time::Instant::now();
    let mut new: Vec<(Want, [u32; 10], Bytes)> = Vec::new();
    let mut done: Vec<Made> = Vec::new();
    let mut again: Vec<Want> = Vec::new();
    let mut asked = asked.into_iter();
    while let Some((want, view)) = asked.next() {
        if began.elapsed() > FRAME_BUDGET {
            // (Their ask frames kept: they are taken first next frame.)
            let back: Vec<Want> = std::iter::once(want).chain(asked.map(|(w, _)| w)).collect();
            COUNTS.put_back.fetch_add(back.len() as u64, Relaxed);
            let mut wanted = WANTED.lock().unwrap_or_else(|e| e.into_inner());
            wanted.splice(0..0, back);
            break;
        }
        let one = std::time::Instant::now();
        match read(device, &view) {
            Ok((_, bytes)) if bytes.zeros => {
                // Not shown: the slot stays neutral, and asks again later.
                COUNTS.zeros_held.fetch_add(1, Relaxed);
                trace(want.heap, want.index, "tiny copy of zeros, not shown", want.key);
                if !want.refresh && want.tries < ZERO_TRIES {
                    COUNTS.zeros_again.fetch_add(1, Relaxed);
                    again.push(Want {
                        frame: crate::frame::current() + ZERO_RETRY_FRAMES,
                        tries: want.tries + 1,
                        ..want
                    });
                }
            }
            Ok((_, bytes))
                if want.refresh && {
                    COUNTS.refresh_checks.fetch_add(1, Relaxed);
                    shown_digest(want.heap, want.index, want.key) == Some(bytes.digest)
                } => {}
            Ok((words, bytes)) => {
                let cached = {
                    let cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
                    cache
                        .as_ref()
                        .and_then(|c| c.get(&bytes.key))
                        .filter(|(_, d, _)| *d == bytes.digest)
                        .map(|(t, _, after)| (t.clone(), *after))
                };
                match cached {
                    Some((tiny, after)) => {
                        COUNTS.cached.fetch_add(1, Relaxed);
                        done.push(Made::of(want, tiny, after, &words, bytes.digest));
                    }
                    None => new.push((want, words, bytes)),
                }
            }
            Err(why) => {
                COUNTS.no_tiny[why as usize].fetch_add(1, Relaxed);
            }
        }
        let ns = one.elapsed().as_nanos() as u64;
        let us = (ns / 1000).max(1);
        COUNTS.by_time[(63 - us.leading_zeros() as usize).min(23)].fetch_add(1, Relaxed);
        if ns > COUNTS.most_ns.fetch_max(ns, Relaxed) && ns > SLOW_NS {
            static TOLD: AtomicU64 = AtomicU64::new(u64::MAX);
            let frame = crate::frame::current();
            if TOLD.swap(frame / 600, Relaxed) != frame / 600 {
                tracing::info!(
                    "no neutral: a tiny copy took {:.1} ms to read: {}",
                    ns as f64 / 1e6,
                    about(&view)
                );
            }
        }
    }
    if !new.is_empty() {
        let bytes: Vec<&Bytes> = new.iter().map(|(_, _, b)| b).collect();
        match Copier::send(device, &bytes) {
            Some((textures, after)) => {
                let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
                let cache = cache.get_or_insert_with(Default::default);
                let mut order = CACHE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
                for ((want, words, bytes), tiny) in new.into_iter().zip(textures) {
                    let Some(tiny) = tiny else {
                        COUNTS.no_tiny[NoTiny::NotMade as usize].fetch_add(1, Relaxed);
                        continue;
                    };
                    COUNTS.made.fetch_add(1, Relaxed);
                    if cache
                        .insert(bytes.key, (tiny.clone(), bytes.digest, after))
                        .is_none()
                    {
                        order.push_back(bytes.key);
                        while order.len() > CACHE_MOST {
                            if let Some(old) = order.pop_front() {
                                // (Slots that show it keep it alive.)
                                cache.remove(&old);
                            }
                        }
                    }
                    done.push(Made::of(want, tiny, after, &words, bytes.digest));
                }
            }
            None => {
                COUNTS.no_tiny[NoTiny::NotMade as usize].fetch_add(new.len() as u64, Relaxed);
            }
        }
    }
    let ns = began.elapsed().as_nanos() as u64;
    COUNTS.ns.fetch_add(ns, Relaxed);
    COUNTS.batch_most_ns.fetch_max(ns, Relaxed);
    if !done.is_empty() {
        MADE.lock().unwrap_or_else(|e| e.into_inner()).extend(done);
    }
    if !again.is_empty() {
        let mut wanted = WANTED.lock().unwrap_or_else(|e| e.into_inner());
        let room = MOST_WANTED.saturating_sub(wanted.len());
        wanted.extend(again.into_iter().take(room));
    }
}

/// What the tiny copy of `view` reads, for the log.
fn about(view: &View) -> String {
    let Ok((held, words)) = view_words(view) else {
        return "not a texture".into();
    };
    match crate::resource::title_texture(held.this()) {
        Some((layout, memory, size)) => {
            let level = tiny_level_of(layout.desc.width, layout.desc.height, 1, layout.desc.mips);
            format!(
                "dimension {}, {}x{}x{} of {} levels, {} slices, swizzle {}, element {} bytes, level {level}, from it on {} bytes of {size}, memory {memory:#x}",
                words[1],
                layout.desc.width,
                layout.desc.height,
                layout.desc.depth,
                layout.desc.mips,
                layout.slices,
                layout.desc.swizzle.0,
                layout.desc.element_bytes,
                layout.bytes_from(level),
            )
        }
        None => format!("dimension {}, no layout", words[1]),
    }
}

impl Made {
    fn of(want: Want, tiny: ID3D12Resource, after: u64, words: &[u32; 10], digest: u64) -> Made {
        Made {
            want,
            after,
            tiny,
            dimension: words[1],
            format: crate::resource::pc_format(words[0]),
            mapping: words[2],
            digest,
        }
    }
}

/// The bytes of the tiny copy of the texture `view` shows, and the view's
/// words; or why there is none.
fn read(device: &ID3D12Device, view: &View) -> Result<([u32; 10], Bytes), NoTiny> {
    use victory_formats::texture::Dimension;
    let (held, words) = view_words(view)?;
    let dimension = words[1];
    let volume = dimension == TEXTURE3D;
    if !volume
        && !matches!(
            dimension,
            TEXTURE2D | TEXTURE2D_ARRAY | TEXTURECUBE | TEXTURECUBE_ARRAY
        )
    {
        return Err(NoTiny::Dimension);
    }
    let (layout, memory, _) = crate::resource::title_texture(held.this()).ok_or(NoTiny::Layout)?;
    let want = if volume {
        Dimension::Tex3d
    } else {
        Dimension::Tex2d
    };
    if layout.desc.samples != 1 || layout.desc.dimension != want {
        return Err(NoTiny::Layout);
    }
    let xor = layout.desc.swizzle.xor();
    if !layout.addressable() {
        return Err(if xor { NoTiny::Xor } else { NoTiny::Layout });
    }
    let format = crate::resource::pc_format(words[0]);
    let element = (
        u64::from(layout.desc.element_bytes),
        u64::from(layout.desc.block),
    );
    if format == 0 || format > 99 || crate::resource::element(format) != Some(element) {
        return Err(NoTiny::Format);
    }
    if !stand_in_format_ok(format) {
        return Err(NoTiny::Format);
    }
    let depth = if volume { layout.desc.depth } else { 1 };
    let level = tiny_level_of(
        layout.desc.width,
        layout.desc.height,
        depth,
        layout.desc.mips,
    );
    if !tiny_fits(layout.desc.width, layout.desc.height, depth, level) {
        return Err(NoTiny::TooBig);
    }
    let m = *layout.mips.get(level as usize).ok_or(NoTiny::Layout)?;
    // The view's slices: words 4.. after format, dimension, mapping, pad:
    // a 2D array's most detailed mip, mips, first slice, size; a cube
    // array's most detailed mip, mips, first face, cubes. 3D: the level's
    // depth slices.
    let (first, count) = if volume {
        (0, m.depth)
    } else {
        tiny_slices(dimension, words[6], words[7], layout.slices)?
    };
    let shape = if volume { Shape::Volume } else { Shape::Flat };
    let width = m.width * layout.desc.block;
    let height = m.height * layout.desc.block;
    if !card_texture_ok(device, shape, width, height, format) {
        return Err(NoTiny::Format);
    }
    // (Checked before anything is read: one no view can be made of is not
    // made.)
    let desc = texture_desc(shape, width, height, count, format).ok_or(NoTiny::Slices)?;
    if stand_in_srv(device, &desc, dimension, format, words[2]).is_none() {
        COUNTS.refused_views.fetch_add(1, Relaxed);
        return Err(NoTiny::View);
    }
    let key: Key = (
        memory as u64,
        [
            layout.desc.width,
            layout.desc.height,
            layout.desc.mips,
            layout.slices,
        ],
        format,
        first,
        count,
    );
    let eb = layout.desc.element_bytes as usize;
    let row = m.width as usize * eb;
    let plane = row * m.height as usize;
    let whole = if layout.slices == 1 {
        layout.bytes_from(level)
    } else {
        layout.size
    };
    let linear = if !xor && !volume && !layout.thick && whole <= MOST_READ {
        // (A single slice: its smallest levels lie at the start.)
        let read = whole as usize;
        let from = memory as *const u8;
        if crate::texture::mapped_bytes(from, read) < read as u64 {
            return Err(NoTiny::Unmapped);
        }
        let mut tiled = vec![0u8; read];
        if !crate::host::read_into(from, &mut tiled) {
            return Err(NoTiny::Unmapped);
        }
        let mut linear = vec![0u8; plane * count as usize];
        for s in 0..count {
            let out = &mut linear[s as usize * plane..(s as usize + 1) * plane];
            layout
                .detile(&tiled, level, first + s, out, row, plane)
                .map_err(|_| NoTiny::Layout)?;
        }
        linear
    } else {
        gather(&layout, level, first, count, |offset, bytes| {
            let at = (memory as *const u8).wrapping_add(offset as usize);
            crate::texture::mapped_bytes(at, bytes.len()) >= bytes.len() as u64
                && crate::host::read_into(at, bytes)
        })?
    };
    // Not streamed in yet, or black: zeros are what the texture holds now.
    let zeros = linear.iter().all(|&b| b == 0);
    if zeros {
        COUNTS.zeros.fetch_add(1, Relaxed);
    }
    let digest = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        linear.hash(&mut h);
        h.finish()
    };
    let bytes = Bytes {
        key,
        digest,
        shape,
        width,
        height,
        count,
        format,
        linear,
        row,
        plane,
        zeros,
    };
    Ok((words, bytes))
}

/// Whether a stand-in can be made in `format`: a PC format (after
/// `pc_format`) the host knows the size of, no depth format, none of the
/// two-plane depth-stencil families.
pub(crate) fn stand_in_format_ok(format: u32) -> bool {
    format != 0
        // (The title's own formats past 115 have no PC texture.)
        && format <= 115
        && crate::resource::element(format).is_some()
        && !crate::resource::DEPTH_FORMATS.iter().any(|&(typed, _)| typed == format)
        && !matches!(format, 19..=22 | 44..=47)
}

/// D3D12 format support (`Support1`) of `format` on the host's card, asked
/// once per format.
fn format_support(device: &ID3D12Device, format: u32) -> u32 {
    const UNASKED: u32 = u32::MAX;
    static SUPPORT: [std::sync::atomic::AtomicU32; 192] =
        [const { std::sync::atomic::AtomicU32::new(UNASKED) }; 192];
    let Some(slot) = SUPPORT.get(format as usize) else {
        return 0;
    };
    let known = slot.load(Relaxed);
    if known != UNASKED {
        return known;
    }
    let mut data = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
        Format: DXGI_FORMAT(format as i32),
        ..Default::default()
    };
    // SAFETY: a plain query into a structure of its size.
    let asked = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_FORMAT_SUPPORT,
            std::ptr::from_mut(&mut data).cast(),
            std::mem::size_of::<D3D12_FEATURE_DATA_FORMAT_SUPPORT>() as u32,
        )
    };
    let support = if asked.is_ok() {
        data.Support1.0 as u32
    } else {
        0
    };
    slot.store(support, Relaxed);
    support
}

/// Whether `mapping` is a component mapping D3D12 takes: four 3-bit
/// components of at most 5 (`FORCE_VALUE_1`) and the always-set bit 12,
/// nothing above it.
pub(crate) fn mapping_ok(mapping: u32) -> bool {
    mapping >> 12 == 1 && (0..4).all(|c| (mapping >> (3 * c)) & 7 <= 5)
}

/// The view of the stand-in described by `desc` for a title view of
/// `dimension`, `format` and `mapping`, checked against every rule of
/// `CreateShaderResourceView` a stand-in can break (an invalid view removes
/// the device, Darner d35ddd0): a typed format that can be sampled in that
/// dimension, of the texture's own format or typeless family, no two-plane
/// format, the texture's dimension, one sample, square sides and whole cubes
/// for a cube, the slices it has; a component mapping D3D12 does not take is
/// the default one. `None`: no view can be made of it.
pub(crate) fn stand_in_srv(
    device: &ID3D12Device,
    desc: &D3D12_RESOURCE_DESC,
    dimension: u32,
    format: u32,
    mapping: u32,
) -> Option<D3D12_SHADER_RESOURCE_VIEW_DESC> {
    const TEX1D: u32 = 0x10;
    const TEX2D: u32 = 0x20;
    const TEX3D: u32 = 0x40;
    const CUBE: u32 = 0x80;
    const SHADER_LOAD: u32 = 0x100;
    if !stand_in_format_ok(format) {
        return None;
    }
    let own = desc.Format.0 as u32;
    if own != format && own != crate::resource::family(format) {
        return None;
    }
    if matches!(own, 19..=22 | 44..=47) || desc.SampleDesc.Count != 1 || desc.MipLevels < 1 {
        return None;
    }
    let slices = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        1
    } else {
        u32::from(desc.DepthOrArraySize)
    };
    let (needs, wants) = match dimension {
        TEXTURE1D | TEXTURE1D_ARRAY => (D3D12_RESOURCE_DIMENSION_TEXTURE1D, TEX1D),
        TEXTURE2D | TEXTURE2D_ARRAY => (D3D12_RESOURCE_DIMENSION_TEXTURE2D, TEX2D),
        TEXTURE3D => (D3D12_RESOURCE_DIMENSION_TEXTURE3D, TEX3D),
        TEXTURECUBE | TEXTURECUBE_ARRAY => (D3D12_RESOURCE_DIMENSION_TEXTURE2D, CUBE),
        _ => return None,
    };
    if desc.Dimension != needs || slices == 0 {
        return None;
    }
    if wants == CUBE
        && (desc.Width != u64::from(desc.Height) || slices < 6 || !slices.is_multiple_of(6))
    {
        return None;
    }
    if format_support(device, format) & (wants | SHADER_LOAD) != wants | SHADER_LOAD {
        return None;
    }
    let mapping = if mapping_ok(mapping) { mapping } else { 0 };
    Some(tiny_srv(dimension, format, mapping, slices))
}

/// Writes at `at` the view of the stand-in `texture` for a title view of
/// `dimension`, `format` and `mapping`, if [`stand_in_srv`] allows one;
/// false: not written (counted).
pub(crate) fn stand_in_view(
    device: &ID3D12Device,
    texture: &ID3D12Resource,
    dimension: u32,
    format: u32,
    mapping: u32,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) -> bool {
    // SAFETY: a plain query.
    let desc = unsafe { texture.GetDesc() };
    let Some(srv) = stand_in_srv(device, &desc, dimension, format, mapping) else {
        COUNTS.refused_views.fetch_add(1, Relaxed);
        return false;
    };
    // SAFETY: a slot of our heap, a live texture the view was checked
    // against.
    unsafe { device.CreateShaderResourceView(texture, Some(&srv), at) };
    true
}

/// The view of a tiny copy of `count` slices for a title view of
/// `dimension`, `format` and component `mapping`.
pub(crate) fn tiny_srv(
    dimension: u32,
    format: u32,
    mapping: u32,
    count: u32,
) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    let (view_dimension, anonymous) = match dimension {
        TEXTURE1D => (
            D3D12_SRV_DIMENSION_TEXTURE1D,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture1D: D3D12_TEX1D_SRV {
                    MipLevels: 1,
                    ..Default::default()
                },
            },
        ),
        TEXTURE1D_ARRAY => (
            D3D12_SRV_DIMENSION_TEXTURE1DARRAY,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture1DArray: D3D12_TEX1D_ARRAY_SRV {
                    MipLevels: 1,
                    ArraySize: count,
                    ..Default::default()
                },
            },
        ),
        TEXTURE2D => (
            D3D12_SRV_DIMENSION_TEXTURE2D,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MipLevels: 1,
                    ..Default::default()
                },
            },
        ),
        TEXTURE2D_ARRAY => (
            D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2DArray: D3D12_TEX2D_ARRAY_SRV {
                    MipLevels: 1,
                    ArraySize: count,
                    ..Default::default()
                },
            },
        ),
        TEXTURE3D => (
            D3D12_SRV_DIMENSION_TEXTURE3D,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture3D: D3D12_TEX3D_SRV {
                    MipLevels: 1,
                    ..Default::default()
                },
            },
        ),
        TEXTURECUBE => (
            D3D12_SRV_DIMENSION_TEXTURECUBE,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                TextureCube: D3D12_TEXCUBE_SRV {
                    MipLevels: 1,
                    ..Default::default()
                },
            },
        ),
        _ => (
            D3D12_SRV_DIMENSION_TEXTURECUBEARRAY,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                TextureCubeArray: D3D12_TEXCUBE_ARRAY_SRV {
                    MipLevels: 1,
                    NumCubes: count / 6,
                    ..Default::default()
                },
            },
        ),
    };
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT(format as i32),
        ViewDimension: view_dimension,
        Shader4ComponentMapping: if mapping == 0 {
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING
        } else {
            mapping
        },
        Anonymous: anonymous,
    }
}

/// What a tiny copy is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    /// 2D, `count` array slices.
    Flat,
    /// 3D, `count` deep.
    Volume,
}

/// Whether the card has a texture of `shape` in `format` of `width` x
/// `height` texels: nothing the runtime refuses (96-bit formats, a format
/// in a dimension the card has no texture of, sides not whole blocks; the
/// two-texel packed formats are 2 wide), no two-plane depth-stencil family.
fn card_texture_ok(
    device: &ID3D12Device,
    shape: Shape,
    width: u32,
    height: u32,
    format: u32,
) -> bool {
    let wants = match shape {
        Shape::Flat => 0x20,
        Shape::Volume => 0x40,
    };
    let (block_width, block_height) = match format {
        68 | 69 => (2, 1),
        f => crate::resource::element(f).map_or((1, 1), |(_, b)| (b as u32, b as u32)),
    };
    !matches!(format, 5..=8 | 19..=22 | 44..=47)
        && format_support(device, format) & wants != 0
        && width.max(1).is_multiple_of(block_width)
        && height.max(1).is_multiple_of(block_height)
}

/// The description of a one-level tiny copy.
fn texture_desc(
    shape: Shape,
    width: u32,
    height: u32,
    count: u32,
    format: u32,
) -> Option<D3D12_RESOURCE_DESC> {
    Some(D3D12_RESOURCE_DESC {
        Dimension: match shape {
            Shape::Flat => D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Shape::Volume => D3D12_RESOURCE_DIMENSION_TEXTURE3D,
        },
        Width: u64::from(width.max(1)),
        Height: height.max(1),
        DepthOrArraySize: u16::try_from(count.max(1)).ok()?,
        MipLevels: 1,
        Format: DXGI_FORMAT(format as i32),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        ..Default::default()
    })
}

/// A buffer of `size` bytes in upload memory, and its mapping.
fn upload_buffer(device: &ID3D12Device, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation and mapping of a buffer of our own.
    unsafe {
        device
            .CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_UPLOAD,
                    ..Default::default()
                },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: size,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut made,
            )
            .ok()?;
        let made = made?;
        let mut data = std::ptr::null_mut();
        made.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut data))
            .ok()?;
        Some((made, data.cast()))
    }
}

/// A copy queue of its own with its fence, which fills tiny copies on the
/// card: one list a frame, from an upload buffer of its own. Lists, their
/// allocators and buffers are let go when their copy has run.
pub(crate) struct Copier {
    device: usize,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    sent: u64,
    in_flight: std::collections::VecDeque<(
        u64,
        ID3D12CommandAllocator,
        ID3D12GraphicsCommandList,
        ID3D12Resource,
    )>,
}

static COPIER: Mutex<Option<Copier>> = Mutex::new(None);
/// The newest copy that has run.
static DONE: AtomicU64 = AtomicU64::new(0);

impl Copier {
    /// The newest copy that has run (asks the fence). Never waits for
    /// [`worker`]'s batch, which holds the copier while it sends: the
    /// recording thread waited up to 20 ms here. Asked again next frame.
    pub(crate) fn done() -> u64 {
        let copier = match COPIER.try_lock() {
            Ok(c) => c,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return DONE.load(Relaxed),
        };
        if let Some(c) = copier.as_ref() {
            // SAFETY: a plain query.
            let value = unsafe { c.fence.GetCompletedValue() };
            if value != u64::MAX {
                DONE.fetch_max(value, Relaxed);
            }
        }
        DONE.load(Relaxed)
    }

    /// Textures on the card for `tinies` (none for one that cannot be
    /// made), filled by one copy; the value of the fence after which they
    /// hold their bytes.
    pub(crate) fn send(
        device: &ID3D12Device,
        tinies: &[&Bytes],
    ) -> Option<(Vec<Option<ID3D12Resource>>, u64)> {
        use windows::core::Interface;
        let mut copier = COPIER.lock().unwrap_or_else(|e| e.into_inner());
        let on = device.as_raw() as usize;
        if copier.as_ref().is_none_or(|c| c.device != on) {
            // SAFETY: plain creation.
            unsafe {
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_COPY,
                        ..Default::default()
                    })
                    .ok()?;
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
                DONE.store(0, Relaxed);
                *copier = Some(Copier {
                    device: on,
                    queue,
                    fence,
                    sent: 0,
                    in_flight: Default::default(),
                });
            }
        }
        let c = copier.as_mut()?;
        // SAFETY: a plain query.
        let done = unsafe { c.fence.GetCompletedValue() };
        while c.in_flight.front().is_some_and(|(v, ..)| *v <= done) {
            c.in_flight.pop_front();
        }
        // Where each subresource's rows go in the upload buffer.
        struct Part {
            texture: usize,
            subresource: u32,
            layout: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
            rows: u32,
        }
        let mut textures: Vec<Option<ID3D12Resource>> = Vec::with_capacity(tinies.len());
        let mut parts: Vec<Part> = Vec::new();
        let mut total = 0u64;
        for (t, tiny) in tinies.iter().enumerate() {
            let Some(desc) =
                texture_desc(tiny.shape, tiny.width, tiny.height, tiny.count, tiny.format)
            else {
                textures.push(None);
                continue;
            };
            let subresources = if tiny.shape == Shape::Volume {
                1
            } else {
                tiny.count
            };
            let mut layouts =
                vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); subresources as usize];
            let mut rows = vec![0u32; subresources as usize];
            let mut bytes = 0u64;
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain queries and creation into arrays of the asked
            // length.
            let ok = unsafe {
                device.GetCopyableFootprints(
                    &desc,
                    0,
                    subresources,
                    total.next_multiple_of(u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT)),
                    Some(layouts.as_mut_ptr()),
                    Some(rows.as_mut_ptr()),
                    None,
                    Some(&mut bytes),
                );
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_DEFAULT,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut made,
                    )
                    .is_ok()
            };
            if !ok || made.is_none() || bytes == u64::MAX {
                textures.push(None);
                continue;
            }
            for (layout, rows) in layouts.iter().zip(&rows) {
                let f = layout.Footprint;
                total = total.max(
                    layout.Offset + u64::from(f.RowPitch) * u64::from(*rows) * u64::from(f.Depth),
                );
            }
            for (s, (layout, rows)) in layouts.into_iter().zip(rows).enumerate() {
                parts.push(Part {
                    texture: t,
                    subresource: s as u32,
                    layout,
                    rows,
                });
            }
            textures.push(made);
        }
        if parts.is_empty() {
            return Some((textures, c.sent));
        }
        let (from, data) = upload_buffer(device, total.max(256))?;
        // SAFETY: the upload buffer's mapping, `total` bytes, each part's
        // rows inside it (its footprint); plain recording on a list of our
        // own, sent on our queue; what it names is kept until its copy has
        // run.
        unsafe {
            for p in &parts {
                let tiny = tinies[p.texture];
                let row = tiny.row;
                let pitch = p.layout.Footprint.RowPitch as usize;
                let depth = p.layout.Footprint.Depth as usize;
                for z in 0..depth {
                    // (A 3D texture's depth slices, or an array's slice.)
                    let plane = (p.subresource as usize + z) * tiny.plane;
                    for r in 0..p.rows as usize {
                        let src = &tiny.linear[plane + r * row..plane + (r + 1) * row];
                        let dst =
                            data.add(p.layout.Offset as usize + (z * p.rows as usize + r) * pitch);
                        std::ptr::copy_nonoverlapping(src.as_ptr(), dst, row);
                    }
                }
            }
            let allocator: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)
                .ok()?;
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)
                .ok()?;
            for p in &parts {
                let Some(texture) = &textures[p.texture] else {
                    continue;
                };
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(texture),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: p.subresource,
                    },
                };
                let source = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&from),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: p.layout,
                    },
                };
                list.CopyTextureRegion(&to, 0, 0, 0, &source, None);
            }
            list.Close().ok()?;
            c.queue.ExecuteCommandLists(&[Some(list.cast().ok()?)]);
            c.sent += 1;
            c.queue.Signal(&c.fence, c.sent).ok()?;
            c.in_flight.push_back((c.sent, allocator, list, from));
        }
        Some((textures, c.sent))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shares_of_the_reads_by_time() {
        let mut by_time = [0u64; 24];
        assert_eq!(at_share(&by_time, 0.99), 0);
        by_time[3] = 98; // up to 16 us
        by_time[10] = 1; // up to 2 ms
        by_time[14] = 1; // up to 32 ms
        assert_eq!(at_share(&by_time, 0.5), 16);
        assert_eq!(at_share(&by_time, 0.99), 2048);
        assert_eq!(at_share(&by_time, 1.0), 32768);
    }

    #[test]
    fn the_switch_reads_one_only() {
        assert!(!parse(None));
        assert!(!parse(Some("0")));
        assert!(!parse(Some("2")));
        assert!(parse(Some("1")));
        assert!(parse(Some(" 1 ")));
    }

    #[test]
    fn the_tiny_level_is_at_most_sixteen_a_side() {
        assert_eq!(tiny_level(1024, 1024, 11), 6);
        assert_eq!(tiny_level(1024, 512, 11), 6);
        assert_eq!(tiny_level(16, 16, 5), 0);
        assert_eq!(tiny_level(2048, 64, 12), 7);
        // A chain cut short: its last level.
        assert_eq!(tiny_level(1024, 1024, 3), 2);
        assert_eq!(tiny_level(1, 1, 0), 0);
    }

    #[test]
    fn tiny_slices_by_dimension() {
        assert_eq!(tiny_slices(TEXTURE2D, 3, 7, 1), Ok((0, 1)));
        assert_eq!(tiny_slices(TEXTURE2D_ARRAY, 2, 3, 8), Ok((2, 3)));
        assert_eq!(tiny_slices(TEXTURE2D_ARRAY, 0, u32::MAX, 4), Ok((0, 4)));
        assert_eq!(tiny_slices(TEXTURE2D_ARRAY, 0, 64, 64), Ok((0, 64)));
        assert_eq!(
            tiny_slices(TEXTURE2D_ARRAY, 0, 300, 300),
            Err(NoTiny::Slices)
        );
        assert_eq!(tiny_slices(TEXTURECUBE, 0, 0, 6), Ok((0, 6)));
        assert_eq!(tiny_slices(TEXTURECUBE, 0, 0, 1), Err(NoTiny::Slices));
        assert_eq!(tiny_slices(TEXTURECUBE_ARRAY, 6, 2, 18), Ok((6, 12)));
        assert_eq!(tiny_slices(TEXTURECUBE_ARRAY, 0, 4, 24), Ok((0, 24)));
        assert_eq!(tiny_slices(TEXTURECUBE_ARRAY, 0, 2, 9), Err(NoTiny::Slices));
        assert_eq!(tiny_slices(8, 0, 1, 1), Err(NoTiny::Dimension));
    }

    /// A texture whose smallest level is larger has no tiny copy.
    #[test]
    fn only_a_level_of_sixteen_a_side_is_copied() {
        assert!(tiny_fits(1024, 1024, 1, tiny_level(1024, 1024, 11)));
        assert!(!tiny_fits(1024, 1024, 1, tiny_level(1024, 1024, 1)));
        assert!(!tiny_fits(1706, 960, 1, tiny_level(1706, 960, 1)));
        assert!(!tiny_fits(1024, 1024, 1, tiny_level(1024, 1024, 3)));
        assert!(tiny_fits(16, 8, 1, 0));
        assert!(!tiny_fits(16, 16, 128, tiny_level_of(16, 16, 128, 2)));
    }

    /// A 3D texture's tiny level is at most sixteen deep too.
    #[test]
    fn the_tiny_level_of_a_volume() {
        assert_eq!(tiny_level_of(64, 64, 64, 7), 2);
        assert_eq!(tiny_level_of(16, 16, 128, 8), 3);
        assert_eq!(tiny_level_of(16, 16, 1, 5), 0);
    }

    #[test]
    fn stand_in_mappings_and_formats() {
        assert!(mapping_ok(D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING));
        assert!(mapping_ok(0x1000 | 4 | 5 << 3));
        for bad in [0, 0x7, 0x688, 0x1fff, 0x8000_1688, u32::MAX, 0x1000 | 6] {
            assert!(!mapping_ok(bad), "{bad:#x}");
        }
        for planar in [19, 20, 21, 22, 44, 45, 46, 47] {
            assert!(!stand_in_format_ok(planar), "{planar}");
        }
        for unknown in [0, 116, 192, 500] {
            assert!(!stand_in_format_ok(unknown), "{unknown}");
        }
        assert!(stand_in_format_ok(DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32));
        assert!(stand_in_format_ok(DXGI_FORMAT_BC7_UNORM.0 as u32));
    }

    /// The asks wait a frame, at most [`MOST_PER_FRAME`] are taken a frame,
    /// and only a heap's own.
    #[test]
    fn asks_wait_a_frame_and_are_taken_by_their_heap() {
        let heap = 0x5eed_0000;
        let now = crate::frame::current();
        {
            let mut wanted = WANTED.lock().unwrap();
            for i in 0..(MOST_PER_FRAME as u32 + 3) {
                wanted.push(Want {
                    heap,
                    index: i,
                    handle: 1,
                    key: 2,
                    frame: now,
                    tries: 0,
                    refresh: false,
                });
            }
            wanted.push(Want {
                heap: heap + 1,
                index: 0,
                handle: 1,
                key: 2,
                frame: now,
                tries: 0,
                refresh: false,
            });
        }
        assert!(wanted_before(heap, now).is_empty());
        assert_eq!(wanted_before(heap, now + 1).len(), MOST_PER_FRAME);
        assert_eq!(wanted_before(heap, now + 1).len(), 3);
        assert_eq!(wanted_before(heap + 1, now + 1).len(), 1);
    }

    /// A slot held again with its tiny copy has its bytes read again only
    /// once [`REFRESH_FRAMES`] went by; leaving a tiny copy counts once.
    #[test]
    fn tiny_copies_are_read_again_when_due_and_left_once() {
        let heap = 0x7e57_0000;
        let now = crate::frame::current();
        let refreshes = || {
            WANTED
                .lock()
                .unwrap()
                .iter()
                .filter(|w| w.heap == heap && w.refresh)
                .count()
        };
        let set = |read| {
            SHOWING
                .lock()
                .unwrap()
                .get_or_insert_with(Default::default)
                .insert(
                    (heap, 7),
                    Shown {
                        key: 9,
                        raw: 1,
                        digest: 5,
                        read,
                    },
                );
        };
        set(now);
        held_again(heap, 7, 1, 9);
        assert_eq!(refreshes(), 0);
        if now >= REFRESH_FRAMES {
            set(now - REFRESH_FRAMES);
            held_again(heap, 7, 1, 8);
            assert_eq!(refreshes(), 0, "another record");
            held_again(heap, 7, 1, 9);
            assert_eq!(refreshes(), 1);
            held_again(heap, 7, 1, 9);
            assert_eq!(refreshes(), 1, "read again just now");
        }
        assert_eq!(shown_digest(heap, 7, 9), Some(5));
        let before = COUNTS.tiny_to_texture.load(Relaxed);
        left(heap, 7, true);
        left(heap, 7, true);
        assert_eq!(COUNTS.tiny_to_texture.load(Relaxed), before + 1);
        assert_eq!(shown_digest(heap, 7, 9), None);
        WANTED.lock().unwrap().retain(|w| w.heap != heap);
    }

    #[test]
    fn gather_reads_what_detile_does() {
        use victory_formats::texture::{Desc, Dimension, Layout, Pipes, Swizzle};
        let cases = [
            (Dimension::Tex2d, 256, 128, 12, 9, 4, Swizzle::SW_64KB_S, 0),
            (Dimension::Tex2d, 64, 64, 1, 7, 8, Swizzle::SW_4KB_S, 0),
            // SW_64KB_D_X with a base swizzle.
            (Dimension::Tex2d, 256, 256, 1, 9, 4, Swizzle(26), 5),
            (Dimension::Tex2d, 256, 256, 3, 9, 4, Swizzle(26), 0x13),
            (Dimension::Tex3d, 64, 64, 32, 7, 4, Swizzle::SW_64KB_S, 0),
        ];
        for (dimension, width, height, depth, mips, bytes, swizzle, xor) in cases {
            let desc = Desc {
                dimension,
                width,
                height,
                depth,
                mips,
                element_bytes: bytes,
                block: 1,
                samples: 1,
                swizzle,
            };
            let layout = Layout::for_gpu(&desc, Pipes::SERIES_X, xor).unwrap();
            assert!(layout.addressable(), "{desc:?}");
            let tiled: Vec<u8> = (0..layout.size)
                .map(|i| (i.wrapping_mul(2654435761) >> 7) as u8)
                .collect();
            let volume = dimension == Dimension::Tex3d;
            let level = tiny_level_of(width, height, if volume { depth } else { 1 }, mips);
            let m = layout.mips[level as usize];
            let (first, count) = if volume {
                (0, m.depth)
            } else {
                (depth.min(2) - 1, depth.min(2))
            };
            let row = m.width as usize * bytes as usize;
            let plane = row * m.height as usize;
            let mut want = vec![0u8; plane * count as usize];
            if volume {
                layout
                    .detile(&tiled, level, 0, &mut want, row, plane)
                    .unwrap();
            } else {
                for s in 0..count {
                    let out = &mut want[s as usize * plane..(s as usize + 1) * plane];
                    layout
                        .detile(&tiled, level, first + s, out, row, plane)
                        .unwrap();
                }
            }
            let mut asked = 0;
            let got = gather(&layout, level, first, count, |at, out| {
                asked += out.len();
                out.copy_from_slice(&tiled[at as usize..at as usize + out.len()]);
                true
            })
            .unwrap();
            assert_eq!(got, want, "{desc:?} level {level}");
            // Only the spans its elements lie in.
            assert!(asked as u64 <= MOST_GATHER, "{desc:?}: {asked}");
            // Memory that cannot be read: unmapped.
            assert_eq!(
                gather(&layout, level, first, count, |_, _| false),
                Err(NoTiny::Unmapped)
            );
        }
    }

    /// The fast path of a single 2D slice reads only the start of the
    /// texture's memory, [`Layout::bytes_from`] the tiny level (the smaller
    /// levels lie there), and finds what [`gather`] does.
    #[test]
    fn a_single_slice_reads_the_start_of_its_memory() {
        use victory_formats::texture::{Desc, Dimension, Layout, Swizzle};
        let desc = Desc {
            dimension: Dimension::Tex2d,
            width: 512,
            height: 256,
            depth: 1,
            mips: 10,
            element_bytes: 8,
            block: 4,
            samples: 1,
            swizzle: Swizzle::SW_64KB_S,
        };
        let layout = Layout::new(&desc).unwrap();
        let level = tiny_level_of(512, 256, 1, 10);
        let whole: Vec<u8> = (0..layout.size).map(|i| (i * 31 + 7) as u8).collect();
        let from = layout.bytes_from(level);
        assert!(from < layout.size, "only part of the memory is read");
        let tail = &whole[..from as usize];
        let m = layout.mips[level as usize];
        let row = m.width as usize * 8;
        let plane = row * m.height as usize;
        let mut fast = vec![0u8; plane];
        layout
            .detile(tail, level, 0, &mut fast, row, plane)
            .unwrap();
        let slow = gather(&layout, level, 0, 1, |at, out| {
            out.copy_from_slice(&whole[at as usize..at as usize + out.len()]);
            true
        })
        .unwrap();
        assert_eq!(fast, slow);
    }

    /// On this machine's card through vkd3d-proton: tiny copies sent by
    /// [`Copier`] hold their bytes once its fence says their copy has run
    /// (read back through a copy on another queue), their views are taken,
    /// and what a batch costs.
    #[test]
    fn tiny_copies_hold_their_bytes_when_their_copy_has_run() {
        use windows::core::Interface;
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain creation.
        if unsafe {
            D3D12CreateDevice(
                None,
                windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0,
                &mut device,
            )
        }
        .is_err()
        {
            eprintln!("not run: no device");
            return;
        }
        let device = device.unwrap();
        let bc1 = DXGI_FORMAT_BC1_UNORM.0 as u32;
        let rgba = DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32;
        let bytes =
            |shape, width, height, count, format, row: usize, plane: usize, seed: u8| Bytes {
                key: (u64::from(seed), [0; 4], format, 0, count),
                digest: 0,
                shape,
                width,
                height,
                count,
                format,
                linear: (0..plane * count as usize)
                    .map(|i| (i as u8).wrapping_mul(37).wrapping_add(seed))
                    .collect(),
                row,
                plane,
                zeros: false,
            };
        // 16x16 BC1 (4x4 blocks of 8 bytes), 8x8 RGBA8 of 2 slices, a 4x4x4
        // RGBA8 volume.
        let tinies = [
            bytes(Shape::Flat, 16, 16, 1, bc1, 32, 128, 1),
            bytes(Shape::Flat, 8, 8, 2, rgba, 32, 256, 2),
            bytes(Shape::Volume, 4, 4, 4, rgba, 16, 64, 3),
        ];
        let refs: Vec<&Bytes> = tinies.iter().collect();
        let began = std::time::Instant::now();
        let n = 50;
        for _ in 0..n {
            Copier::send(&device, &refs).expect("sent");
        }
        eprintln!(
            "a batch of 3 tiny copies made and sent: {:.1} us",
            began.elapsed().as_secs_f64() * 1e6 / n as f64
        );
        let (textures, after) = Copier::send(&device, &refs).expect("sent");
        let waited = std::time::Instant::now();
        while Copier::done() < after {
            assert!(waited.elapsed().as_secs() < 10, "the copy never ran");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        eprintln!("copy ran after {:?}", waited.elapsed());
        // SAFETY: plain creation and use of objects of our own; the list has
        // run (its fence waited for) before what it wrote is read.
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let alloc: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let mut back: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_READBACK,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: 64 * 1024,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut back,
                )
                .unwrap();
            let back = back.unwrap();
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .unwrap();
            // Each subresource at 4 KiB steps, as its footprint says.
            let mut reads = Vec::new();
            let mut at = 0u64;
            for (tiny, texture) in tinies.iter().zip(&textures) {
                let texture = texture.as_ref().expect("made");
                let desc = texture.GetDesc();
                let subresources = if tiny.shape == Shape::Volume {
                    1
                } else {
                    tiny.count
                };
                for s in 0..subresources {
                    let mut layout = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
                    let mut rows = 0u32;
                    device.GetCopyableFootprints(
                        &desc,
                        s,
                        1,
                        at,
                        Some(&mut layout),
                        Some(&mut rows),
                        None,
                        None,
                    );
                    let to = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&back),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: layout,
                        },
                    };
                    let from = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(texture),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            SubresourceIndex: s,
                        },
                    };
                    list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                    reads.push((tiny, s, layout, rows));
                    at += 4096;
                }
            }
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            queue.Signal(&fence, 1).unwrap();
            let waited = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                assert!(waited.elapsed().as_secs() < 10, "the read-back never ran");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            device
                .GetDeviceRemovedReason()
                .expect("the device is there");
            let mut mapped = std::ptr::null_mut();
            back.Map(
                0,
                Some(&D3D12_RANGE {
                    Begin: 0,
                    End: 64 * 1024,
                }),
                Some(&mut mapped),
            )
            .unwrap();
            let got = std::slice::from_raw_parts(mapped.cast::<u8>(), 64 * 1024);
            for (tiny, s, layout, rows) in reads {
                let pitch = layout.Footprint.RowPitch as usize;
                for z in 0..layout.Footprint.Depth as usize {
                    let plane = (s as usize + z) * tiny.plane;
                    for r in 0..rows as usize {
                        let want = &tiny.linear[plane + r * tiny.row..plane + (r + 1) * tiny.row];
                        let at = layout.Offset as usize + (z * rows as usize + r) * pitch;
                        assert_eq!(
                            &got[at..at + tiny.row],
                            want,
                            "format {} slice {s} depth {z} row {r}",
                            tiny.format
                        );
                    }
                }
            }
            back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            // And their views, as a slot is given one.
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 1,
                    ..Default::default()
                })
                .unwrap();
            let at = heap.GetCPUDescriptorHandleForHeapStart();
            for (tiny, texture, dimension) in [
                (&tinies[0], &textures[0], TEXTURE2D),
                (&tinies[1], &textures[1], TEXTURE2D_ARRAY),
                (&tinies[2], &textures[2], TEXTURE3D),
            ] {
                assert!(stand_in_view(
                    &device,
                    texture.as_ref().unwrap(),
                    dimension,
                    tiny.format,
                    0,
                    at
                ));
            }
            device
                .GetDeviceRemovedReason()
                .expect("the device is there");
        }
    }
}
