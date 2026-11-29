//! Created compute pipelines by the key their descriptor already gives (`real::compute_blob_key`:
//! the DXIL, the root signature, the flags, the node mask), so a title that makes the same pipeline
//! again gets the object it already has, with a reference, instead of another
//! `CreateComputePipelineState`.
//!
//! play-134 made 121,306 driver pipelines in 1,201 thread-seconds while DXC compiled 84 programs:
//! the creations are repeats of shaders already translated, and each repeat pays the driver ~9.9 ms
//! in the run's average. This is the cache that makes those repeats a lookup. `XCL_PSO_REUSE=1`
//! turns it on (off by default), `XCL_PSO_CACHE_MB` caps what it may keep (default 256, least
//! recently used goes first), and it counts what it saved at every power of two.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12PipelineState;

/// The key `real::compute_blob_key` makes: the DXIL's hash, the root signature's address, the flags
/// and the node mask - every field of a compute pipeline state's description that changes what the
/// driver builds.
pub(super) type Key = (u64, usize, i32, u32);

struct Entry {
    pso: ID3D12PipelineState,
    bytes: usize,
    used: u64,
}

#[derive(Default)]
struct Cache {
    map: HashMap<Key, Entry>,
    lru: VecDeque<Key>,
    bytes: usize,
    hits: u64,
    kept: u64,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);
static CLOCK: AtomicU64 = AtomicU64::new(0);

/// Whether a repeat creation reuses the pipeline already made (`XCL_PSO_REUSE`, default 0: the
/// driver is asked as before).
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("XCL_PSO_REUSE").is_ok_and(|v| v.trim() != "0" && !v.trim().is_empty()))
}

/// What the cache may hold, in bytes of DXIL (`XCL_PSO_CACHE_MB`, default 256): the driver's code
/// for a pipeline is proportional to its DXIL, and the shader-code budget already guards the code
/// heap, so this one is held to the RAM the pipeline descriptions take.
fn cap() -> usize {
    static CAP: OnceLock<usize> = OnceLock::new();
    let mb = std::env::var("XCL_PSO_CACHE_MB").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(256);
    *CAP.get_or_init(|| mb.saturating_mul(1 << 20))
}

/// The pipeline `key` was made as, with a reference for the caller (`ppv`'s), or none.
pub(super) fn get(key: Key) -> Option<ID3D12PipelineState> {
    if !on() {
        return None;
    }
    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let cache = g.as_mut()?;
    let now = CLOCK.fetch_add(1, Ordering::Relaxed);
    let entry = cache.map.get_mut(&key)?;
    entry.used = now;
    let taken = entry.pso.clone();
    cache.hits += 1;
    let hits = cache.hits;
    if hits.is_power_of_two() {
        crate::xlog_info!(
            "D3D12.X: pipeline reuse: {hits} repeat creations took the pipeline already made ({} kept, {} KB of DXIL)",
            cache.kept,
            cache.bytes >> 10
        );
    }
    Some(taken)
}

/// `pso`, made for `key` and `dxil_len` bytes of DXIL, is kept for the repeat creations of the same
/// description; the least recently used go first while the cap is passed.
pub(super) fn keep(key: Key, pso: &ID3D12PipelineState, dxil_len: usize) {
    if !on() || dxil_len > cap() {
        return;
    }
    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let cache = g.get_or_insert_with(Cache::default);
    if cache.map.contains_key(&key) {
        return;
    }
    let now = CLOCK.fetch_add(1, Ordering::Relaxed);
    cache.map.insert(key, Entry { pso: pso.clone(), bytes: dxil_len, used: now });
    cache.lru.push_back(key);
    cache.bytes += dxil_len;
    cache.kept += 1;
    // the oldest go until the cap holds; a key whose entry a newer `keep` replaced is left alone
    while cache.bytes > cap() {
        let Some(oldest) = cache.lru.pop_front() else { break };
        if let Some(e) = cache.map.remove(&oldest) {
            cache.bytes = cache.bytes.saturating_sub(e.bytes);
            // `e` drops here: our reference to that pipeline goes, the title's (if any) stays
        }
    }
}
