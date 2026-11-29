//! Frees by age on a free-RAM ladder, once a second from the submit path (`XCL_MEM_SWEEP=1`).
//!
//! The tree's release paths fire only when the memory is nearly gone: `real::unload_pressure`
//! asks for 1 GB available plus one compile's peak, or for that much commit headroom, and says
//! nothing otherwise. play-150's floor was 4 015 MB available, so "the memory is short" printed
//! 0 times in a run that committed past 21 GB: an upload buffer or a pipeline state nothing would
//! touch again stayed to the end, because the moment to give it back never came.
//!
//! dmtr's host does not wait for that moment. Its `sweep` (DMTR-1337/dmtr-emulator, commit
//! 47c9318, `src/render/src/host.rs` 430-530, called at :5645 before every submission) runs once
//! a second on the thread that submits, asks the machine's free physical RAM for the idle bound
//! (`ram_idle_for`, host.rs:406-425) and lets go of what nothing has used for it:
//!
//! | free physical RAM | the bound |
//! | --- | --- |
//! | 12 GiB or more, video memory not pressed | 300 s |
//! | 4 GiB or more | 10 s |
//! | 2 to 4 GiB | 5 s |
//! | under 2 GiB | 2 s |
//!
//! This module is that sweep for the classes this tree already has a release path for, and
//! nothing else:
//!
//! * a queue's upload buffer (`gpu::texture::release_idle_staging`, `XCL_UNLOAD_UNUSED`) once no
//!   batch has fed it for the bound. No submission reads one – an uploader is in its map only
//!   between batches – so there is no frame to wait out and the bound is the age alone;
//! * a pipeline state nothing has bound (`pso_async::free_idle_psos`, `XCL_PSO_FREE_IDLE`) once
//!   the bound has passed **and** [`FRAMES`] frames have been presented since its last bind
//!   (dmtr's `long_ago`, host.rs:118-135: at the 1-2 fps this emulator reaches in the world, "2 s
//!   without a bind" can be the frame being recorded now, and the frame count is the half of the
//!   test a slow frame cannot fool). Only one whose driver blob or library entry is on disk, and
//!   only through `shader_code::retire`/`through`, as before: a list that took it keeps it until
//!   it is through.
//!
//! It is not a second policy. The video-memory frees – pages, arena heaps, texture tiles, the
//! `XCL_VRAM_BUDGET` pass – keep `free_policy`'s configured bound (`XCL_FREE_AFTER_MS`, 2 s),
//! which is already short all run long; every rung of the ladder is at least that long, so giving
//! it to them would hold video memory *longer*. dmtr's ladder is a system-RAM ladder in its own
//! words – `ram_idle_ms` is for "system-RAM caches (staging buffers, loose shadows, and the
//! mapped pipeline library)" – and this port keeps that scope. The frame bound travels in the
//! same `free_policy::Wait` the rest of the tree uses, so the two bounds are one type, one
//! evaluation (`Wait::due_ms`), and one place to read them.
//!
//! Refused: the classes dmtr frees that this tree cannot prove safe, each left out rather than
//! approximated.
//!
//! * The mapped pipeline library: a shard is mapped as the driver library object's private data
//!   and unmapped at that object's last release (`pso_library::Shard`). There is no trim, and
//!   dropping the object would make every later load a miss. dmtr's `pipeline::trim_library` has
//!   no equivalent here.
//! * The driver blobs kept in RAM (`real::COMPUTE_BLOBS`): whether one is kept is decided when
//!   the build lands (`keep_blob_in_ram`: on disk and `XCL_UNLOAD_UNUSED` → the RAM copy is not
//!   made), and one that is *not* on disk would be a driver compile again. Nothing stamps when a
//!   blob was last read, so there is no age to free on.
//! * The 64 MiB in-RAM translation cache: freeing its entries is a rekey (`XCL_TRANSLATOR_SOURCE_ID`)
//!   and CHANGES-66 held it.
//! * Loose copies of title windows: this tree has no such cache (dmtr's `shadow`).
//!
//! The switch is read once. Off – the default – `tick` is one atomic load of a `OnceLock` and a
//! return; nothing is freed early, nothing is logged, and `free_policy` reads exactly what it read
//! before this module existed.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Bytes in a GiB, as the ladder counts them.
const GIB: u64 = 1 << 30;
/// The ladder's rungs in milliseconds (dmtr's `KEPT_MS`, `NORMAL_MS`, `MODERATE_MS`, `HIGH_MS`).
const KEPT_MS: u64 = 300_000;
const NORMAL_MS: u64 = 10_000;
const MODERATE_MS: u64 = 5_000;
const HIGH_MS: u64 = 2_000;
/// Presented frames a pipeline state must have gone unbound for (dmtr's `IDLE_FRAMES`, kept at 4:
/// its reasoning is this tree's too, and `free_policy`'s own doc says a time bound alone cannot
/// say "not this frame" at 1-2 fps. Four frames is about 2.7 s at 1.5 fps, so at the shortest rung
/// the frame bound is the one that decides, and at 60 fps it costs 67 ms).
const FRAMES: u64 = 4;
/// How often the sweep may run: dmtr's gate, `now >= last + 1000`.
const EVERY_MS: u64 = 1_000;
/// How often it logs while it runs.
const LOG_EVERY_MS: u64 = 10_000;

/// `XCL_MEM_SWEEP=1`: the sweep runs. Unset, or any value but `1`, is off – the tree's convention
/// for a switch that is off in code (`XCL_TEX_EVICT`, `XCL_VRAM_BUDGET`), so a typo leaves the
/// shipped behaviour alone.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("XCL_MEM_SWEEP").is_ok_and(|v| v.trim() == "1");
        if on {
            crate::xlog_info!(
                "D3D12.X: memory sweep on: every {} s from the submit path, upload buffers and pipeline states nothing has used for the free-RAM ladder's bound go back – {} s with {} GiB free, {} s from {} GiB, {} s from {} GiB, {} s below – a pipeline state only after {FRAMES} presented frames and only with its driver blob or library entry on disk; a free needs no memory pressure (XCL_MEM_SWEEP=1)",
                EVERY_MS / 1000,
                KEPT_MS / 1000, 12,
                NORMAL_MS / 1000, 4,
                MODERATE_MS / 1000, 2,
                HIGH_MS / 1000,
            );
        }
        on
    })
}

/// Milliseconds since this module's first look, the clock every stamp here is in.
fn now_ms() -> u64 {
    static T: OnceLock<Instant> = OnceLock::new();
    T.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// When the sweep last ran, and the last time it logged (0: never).
static LAST: AtomicU64 = AtomicU64::new(0);
static LAST_LOG: AtomicU64 = AtomicU64::new(0);
/// What it has freed since the switch went on: (buffers, their bytes, pipeline states, pipeline
/// states kept for want of a disk copy).
static BUFFERS: AtomicU64 = AtomicU64::new(0);
static BUFFER_BYTES: AtomicU64 = AtomicU64::new(0);
static PSOS: AtomicU64 = AtomicU64::new(0);
static PSOS_KEPT: AtomicU64 = AtomicU64::new(0);

/// What one class gave back: buffers and their bytes, pipeline states, and the pipeline states
/// kept because nothing of them is on disk.
#[derive(Clone, Copy, Default)]
struct Freed {
    buffers: u64,
    bytes: u64,
    psos: u64,
    kept: u64,
}

impl Freed {
    fn of(staging: (usize, u64), psos: (usize, usize)) -> Freed {
        Freed { buffers: staging.0 as u64, bytes: staging.1, psos: psos.0 as u64, kept: psos.1 as u64 }
    }
}

/// Everything freed since the switch went on.
fn totals() -> Freed {
    Freed {
        buffers: BUFFERS.load(Ordering::Relaxed),
        bytes: BUFFER_BYTES.load(Ordering::Relaxed),
        psos: PSOS.load(Ordering::Relaxed),
        kept: PSOS_KEPT.load(Ordering::Relaxed),
    }
}

/// One look at the submit path: at most one sweep a second for the whole process, on whichever
/// queue's thread gets to it first (dmtr's `compare_exchange` gate). The not-due path is a
/// timestamp read and one `OnceLock` read; it takes no lock and calls nothing.
pub(super) fn tick() {
    // (a test's device has no driver to free through, and the pipelines it would look at belong
    // to the test that made them)
    if cfg!(test) {
        return;
    }
    if !on() {
        return;
    }
    let now = now_ms();
    let last = LAST.load(Ordering::Relaxed);
    if now < last.saturating_add(EVERY_MS) || LAST.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    sweep(now);
}

/// The sweep: the ladder, then the two release paths the tree has for what nothing uses, then the
/// line every `LOG_EVERY_MS`. No VRAM or page lock is taken here, and none is held across a fence
/// wait: `release_idle_staging` takes the uploader map for a moment, `free_idle_psos` walks the
/// pipeline table and hands each release to `shader_code`, which gives it back only once every
/// list that took it is through.
fn sweep(now: u64) {
    let before = super::real::available_physical();
    let pressured = super::residency::pressured();
    let idle_ms = ram_idle_for(available(before), true, pressured);
    let wait = super::free_policy::Wait { frames: FRAMES, idle: Duration::from_millis(idle_ms) };
    let mut staging = (0usize, 0u64);
    if super::real::unload_unused() {
        staging = crate::gpu::texture::release_idle_staging(wait.idle);
    }
    let mut psos = (0usize, 0usize);
    if super::real::pso_free_idle() {
        psos = super::pso_async::free_idle_psos(wait);
    }
    let after = super::real::available_physical();
    let freed = Freed::of(staging, psos);
    BUFFERS.fetch_add(freed.buffers, Ordering::Relaxed);
    BUFFER_BYTES.fetch_add(freed.bytes, Ordering::Relaxed);
    PSOS.fetch_add(freed.psos, Ordering::Relaxed);
    PSOS_KEPT.fetch_add(freed.kept, Ordering::Relaxed);
    let last = LAST_LOG.load(Ordering::Relaxed);
    if last != 0 && now < last.saturating_add(LOG_EVERY_MS) {
        return;
    }
    LAST_LOG.store(now, Ordering::Relaxed);
    crate::xlog_info!("{}", line(idle_ms, available(before), (before, after), freed, totals(), super::free_policy::frame()));
}

/// `available_physical` as the ladder takes it: `None` when the system does not say (it answers 0
/// then), which is dmtr's `None` – the 10 s rung and never the 2 s one, so a machine that will not
/// answer is not mistaken for one that is out of memory.
fn available(phys: u64) -> Option<u64> {
    (phys != 0).then_some(phys)
}

/// The idle bound in milliseconds for `avail` bytes of free physical RAM: dmtr's `ram_idle_for`.
/// `keep`: the five-minute rung is in play at all (here always: the switch is on). `pressured`:
/// the adapter's local memory is over its high-water mark (`residency::pressured`), which takes
/// the five-minute rung away however much RAM is free – keeping system-RAM caches while the card
/// is short of memory is the one pairing that helps nothing.
// dmtr: DMTR-1337/dmtr-emulator 47c9318, src/render/src/host.rs:406-425 (`ram_idle_for`)
fn ram_idle_for(avail: Option<u64>, keep: bool, pressured: bool) -> u64 {
    if keep && !pressured && avail.is_some_and(|avail| avail >= 12 * GIB) {
        return KEPT_MS;
    }
    let Some(avail) = avail else {
        return NORMAL_MS;
    };
    if avail < 2 * GIB {
        HIGH_MS
    } else if avail < 4 * GIB {
        MODERATE_MS
    } else {
        NORMAL_MS
    }
}

/// The bound as the log and the note name it: whole seconds when it is one.
fn rung(ms: u64) -> String {
    if ms % 1000 == 0 {
        format!("{} s", ms / 1000)
    } else {
        format!("{ms} ms")
    }
}

/// One line every `LOG_EVERY_MS` while the sweep runs: the rung, what the ladder saw, what the two
/// classes gave back, the free RAM around them, and the totals since the switch went on. Kept a
/// pure function of its inputs so the shape is a test.
fn line(idle_ms: u64, avail: Option<u64>, (before, after): (u64, u64), freed: Freed, totals: Freed, frames: u64) -> String {
    let free = avail.map_or_else(|| "free RAM unknown".to_string(), |a| format!("{} MB free", a >> 20));
    format!(
        "D3D12.X: mem sweep: {} bound ({free}), {frames} frames presented; freed {} upload buffers ({} MB) and {} pipeline states; {} MB free -> {} MB; {} MB in {} buffers and {} pipeline states in all, {} kept (no driver blob or library entry of them on disk); XCL_MEM_SWEEP=0 turns this off",
        rung(idle_ms),
        freed.buffers,
        freed.bytes >> 20,
        freed.psos,
        before >> 20,
        after >> 20,
        totals.bytes >> 20,
        totals.buffers,
        totals.psos,
        totals.kept,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    #[test]
    fn the_ladder_is_dmtrs_four_rungs() {
        let (gib, keep) = (GIB, true);
        assert_eq!(ram_idle_for(Some(12 * gib), keep, false), KEPT_MS);
        assert_eq!(ram_idle_for(Some(12 * gib + 1), keep, false), KEPT_MS);
        assert_eq!(ram_idle_for(Some(12 * gib - 1), keep, false), NORMAL_MS);
        assert_eq!(ram_idle_for(Some(4 * gib), keep, false), NORMAL_MS);
        assert_eq!(ram_idle_for(Some(4 * gib - 1), keep, false), MODERATE_MS);
        assert_eq!(ram_idle_for(Some(2 * gib), keep, false), MODERATE_MS);
        assert_eq!(ram_idle_for(Some(2 * gib - 1), keep, false), HIGH_MS);
        assert_eq!(ram_idle_for(Some(200 * MIB), keep, false), HIGH_MS);
    }

    #[test]
    fn video_memory_pressure_takes_the_five_minute_rung_away() {
        // the same free RAM, the card over its high-water mark: 10 s, not 300
        assert_eq!(ram_idle_for(Some(24 * GIB), true, true), NORMAL_MS);
        // and the lower rungs do not move: pressure is what the 300 s rung needed, not a second ladder
        assert_eq!(ram_idle_for(Some(3 * GIB), true, true), MODERATE_MS);
        assert_eq!(ram_idle_for(Some(GIB), true, true), HIGH_MS);
    }

    #[test]
    fn with_the_sweep_off_the_five_minute_rung_is_not_in_play() {
        assert_eq!(ram_idle_for(Some(32 * GIB), false, false), NORMAL_MS);
    }

    #[test]
    fn an_unknown_free_ram_is_the_ten_second_rung_not_the_two_second_one() {
        assert_eq!(available(0), None);
        assert_eq!(available(1), Some(1));
        assert_eq!(ram_idle_for(available(0), true, false), NORMAL_MS);
        // (a machine that will not answer is not one that is out of memory)
        assert_ne!(ram_idle_for(available(0), true, false), HIGH_MS);
    }

    #[test]
    fn the_rung_reads_in_seconds() {
        assert_eq!(rung(KEPT_MS), "300 s");
        assert_eq!(rung(NORMAL_MS), "10 s");
        assert_eq!(rung(1500), "1500 ms");
    }

    #[test]
    fn the_line_names_the_rung_the_free_ram_and_what_went() {
        let freed = Freed { buffers: 2, bytes: 64 * MIB, psos: 9, kept: 3 };
        let totals = Freed { buffers: 36, bytes: 1204 * MIB, psos: 271, kept: 12 };
        let at = line(NORMAL_MS, Some(5 * GIB), (5 * GIB, 5 * GIB + 64 * MIB), freed, totals, 41);
        for want in [
            "10 s bound", "5120 MB free", "41 frames presented", "2 upload buffers (64 MB)", "9 pipeline states",
            "5120 MB free -> 5184 MB", "1204 MB in 36 buffers and 271 pipeline states in all", "12 kept", "XCL_MEM_SWEEP=0",
        ] {
            assert!(at.contains(want), "{want:?} not in {at:?}");
        }
        let unknown = line(HIGH_MS, None, (0, 0), Freed::default(), Freed::default(), 0);
        assert!(unknown.contains("2 s bound (free RAM unknown)"), "{unknown:?}");
        assert!(unknown.contains("0 MB free -> 0 MB"), "{unknown:?}");
    }
}
