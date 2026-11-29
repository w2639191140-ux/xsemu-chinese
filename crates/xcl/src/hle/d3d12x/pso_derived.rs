//! Which of a run's pipeline creations the process already had: a line on the first ones and a
//! summary every 30 s (`XCL_PSO_CENSUS=1`; nothing at all unless set).
//!
//! A console title's derived pipelines (`CreateDerivedPipelineStateX`) cost it almost nothing
//! against a full compile, and they may change only the depth-stencil state, the rasterizer
//! state, the blend state and the sample mask; the shaders, the input layout, the render target
//! formats, the stream output and the topology type stay the compiled pipeline's (GDK 261000,
//! "Graphics PSO overview"). Here every one of them is a full `CreateGraphicsPipelineState` on
//! the title's thread – a driver compile. Each creation is therefore classed against the
//! pipelines still alive:
//!
//! * IDENTICAL: `pso_canon`'s one form of its description is byte for byte that of a live
//!   pipeline, so handing that pipeline out again (with a reference) creates nothing.
//! * SAME_COMPILE: a live pipeline has the same compile identity – its shaders', input layout's,
//!   target formats', sample count's, stream output's and topology type's bytes, and the root
//!   signature, node mask and flags the driver bakes into it – and only state differs. That is
//!   the pipeline the console derives for free.
//! * NEW: nothing alive is compiled the same way, so this one costs a compile wherever it came
//!   from.
//!
//! The summary counts the classes; which of the four state parts a derived pipeline may patch
//! differ (depth-stencil, rasterizer, blend, sample mask, and "other" for a difference outside
//! them), for the SAME_COMPILE ones and, against the nearest pipeline with the same shaders, for
//! the NEW ones; and for a NEW one that shares its shaders with a live pipeline, which part of
//! the compile identity differs. An RTV format or a sample count is a compile; a blend is a
//! patch on the console; the counters say which one a run is paying a compile for.
//!
//! The description is read in `pso_canon`'s one form here even when the tree keeps the title's
//! bytes: the question is what the console would have compiled, and that form drops the padding
//! and the state the GPU ignores. Nothing here changes what is created, in what order or when.

use std::collections::HashMap;
use std::mem::{offset_of, size_of};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, Once, OnceLock};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

use D3D12_GRAPHICS_PIPELINE_STATE_DESC as G;

/// How often the summary is written, in game time (`log::uptime`).
const SUMMARY_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// `XCL_PSO_CENSUS=1`: class every creation against the pipelines still alive (off unless set).
pub(super) fn enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = test_on() {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("XCL_PSO_CENSUS").is_ok_and(|v| v == "1"))
}

/// The first creations whose line is written (`XCL_PSO_CENSUS_LINES`, 32).
fn lines() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| std::env::var("XCL_PSO_CENSUS_LINES").ok().and_then(|v| v.parse().ok()).unwrap_or(32))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    Graphics,
    Compute,
}

fn kind_text(kind: Kind) -> &'static str {
    match kind {
        Kind::Graphics => "graphics",
        Kind::Compute => "compute",
    }
}

/// The classes, in the order the summary prints them.
const IDENTICAL: usize = 0;
const SAME_COMPILE: usize = 1;
const NEW: usize = 2;
const CLASS_NAMES: [&str; 3] = ["IDENTICAL", "SAME_COMPILE", "NEW"];

/// The parts of a graphics description a derived pipeline may patch, and "other".
const PART_NAMES: [&str; 5] = ["depth-stencil", "rasterizer", "blend", "sample mask", "other"];

/// The parts of a compile identity, in the order the summary prints them.
const SHADERS: usize = 0;
const LAYOUT: usize = 1;
const FORMATS: usize = 2;
const SAMPLE: usize = 3;
const STREAM_OUTPUT: usize = 4;
const TOPOLOGY: usize = 5;
const OTHER: usize = 6;
const ELEMENT_NAMES: [&str; 7] = ["shaders", "input layout", "RTV/DSV formats", "sample count", "stream output", "topology", "other"];

/// One creation's description, as it is classed.
#[derive(Clone, Copy)]
pub(super) struct Probe {
    kind: Kind,
    /// a hash of the description in `pso_canon`'s one form
    desc: u64,
    /// a hash of the compile identity alone
    compile: u64,
    /// each state part's own hash, then every other byte (graphics; all zero for compute)
    parts: [u64; 5],
    /// each part of the compile identity's own hash
    elems: [u64; 7],
    /// the first two stages' bytecode hashes (VS and PS; CS and 0 for compute)
    named: [u64; 2],
    class: usize,
}

const SEED: u64 = 0xcbf2_9ce4_8422_2325;
const PRIME: u64 = 0x100_0000_01b3;

fn feed(h: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *h ^= *b as u64;
        *h = h.wrapping_mul(PRIME);
    }
}

fn feed_word(h: u64, w: u64) -> u64 {
    w.to_le_bytes().iter().fold(h, |h, b| (h ^ *b as u64).wrapping_mul(PRIME))
}

/// A hash of `words` as bytes, never zero.
fn fold(words: &[u64]) -> u64 {
    words.iter().fold(SEED, |h, w| feed_word(h, *w)) | 1
}

fn readable(p: usize, len: usize) -> bool {
    p != 0 && crate::gpu::shader::readable(p, len)
}

/// A stage's bytecode hash (0: the stage is absent; 1: its bytes are not readable).
unsafe fn bytecode(b: &D3D12_SHADER_BYTECODE) -> u64 {
    let (p, n) = (b.pShaderBytecode as usize, b.BytecodeLength);
    if p == 0 || n == 0 {
        return 0;
    }
    if !readable(p, n) {
        return 1;
    }
    crate::gpu::shader::fnv64(std::slice::from_raw_parts(p as *const u8, n))
}

/// A semantic name at `p`, when it is readable.
unsafe fn name_bytes(p: windows::core::PCSTR) -> Option<&'static [u8]> {
    if !readable(p.0 as usize, 1) {
        return None;
    }
    Some(std::ffi::CStr::from_ptr(p.0 as *const i8).to_bytes())
}

/// The graphics description's parts: each state part, then every other byte.
fn part_hashes(d: &[u8], parts: &[(usize, usize); 4]) -> [u64; 5] {
    let mut out = [0u64; 5];
    for (i, &(at, n)) in parts.iter().enumerate() {
        out[i] = crate::gpu::shader::fnv64(&d[at..at + n]);
    }
    let mut sorted = *parts;
    sorted.sort_unstable_by_key(|(at, _)| *at);
    let (mut h, mut from) = (SEED, 0usize);
    for (at, n) in sorted {
        feed(&mut h, &d[from..at]);
        from = at + n;
    }
    feed(&mut h, &d[from..]);
    out[4] = h | 1;
    out
}

unsafe fn stages(stages: [&D3D12_SHADER_BYTECODE; 5]) -> ([u64; 5], u64) {
    let mut h = [0u64; 5];
    for (dst, b) in h.iter_mut().zip(stages) {
        *dst = bytecode(b);
    }
    (h, fold(&h))
}

unsafe fn layout(g: &G) -> u64 {
    let (p, n) = (g.InputLayout.pInputElementDescs as usize, g.InputLayout.NumElements as usize);
    if n == 0 {
        return 0;
    }
    if n > 64 || !readable(p, size_of::<D3D12_INPUT_ELEMENT_DESC>() * n) {
        return 1;
    }
    let mut h = feed_word(SEED, n as u64);
    for i in 0..n {
        let e = &*(g.InputLayout.pInputElementDescs.add(i));
        if let Some(name) = name_bytes(e.SemanticName) {
            feed(&mut h, name);
        }
        let raw = std::slice::from_raw_parts(e as *const D3D12_INPUT_ELEMENT_DESC as *const u8, size_of::<D3D12_INPUT_ELEMENT_DESC>());
        feed(&mut h, &raw[8..]);
    }
    h | 1
}

unsafe fn stream_output(g: &G) -> u64 {
    let so = &g.StreamOutput;
    let n = so.NumEntries as usize;
    if n == 0 {
        return 0;
    }
    if n > 64 || !readable(so.pSODeclaration as usize, size_of::<D3D12_SO_DECLARATION_ENTRY>() * n) {
        return 1;
    }
    let mut h = feed_word(feed_word(SEED, n as u64), so.RasterizedStream as u64);
    h = feed_word(h, so.NumStrides as u64);
    for i in 0..n {
        let e = &*so.pSODeclaration.add(i);
        for word in [e.Stream, e.SemanticIndex, e.StartComponent as u32, e.ComponentCount as u32, e.OutputSlot as u32] {
            h = feed_word(h, word as u64);
        }
        if let Some(name) = name_bytes(e.SemanticName) {
            feed(&mut h, name);
        }
    }
    if readable(so.pBufferStrides as usize, 4 * so.NumStrides as usize) {
        for i in 0..so.NumStrides as usize {
            h = feed_word(h, *so.pBufferStrides.add(i) as u64);
        }
    }
    h | 1
}

/// The render target and depth formats, and how many targets there are.
fn formats(d: &[u8]) -> u64 {
    crate::gpu::shader::fnv64(&d[offset_of!(G, NumRenderTargets)..offset_of!(G, DSVFormat) + 4])
}

fn sample(d: &[u8]) -> u64 {
    let at = offset_of!(G, SampleDesc);
    crate::gpu::shader::fnv64(&d[at..at + size_of::<DXGI_SAMPLE_DESC>()])
}

fn topology(d: &[u8]) -> u64 {
    let word = |at: usize| u32::from_le_bytes(d[at..at + 4].try_into().unwrap()) as u64;
    fold(&[word(offset_of!(G, IBStripCutValue)), word(offset_of!(G, PrimitiveTopologyType))])
}

/// The root signature, node mask and flags: the driver bakes them into the pipeline, so two
/// descriptions that differ only there are two compiles.
fn other(d: &[u8], root_signature: usize, node_mask: usize, flags: usize) -> u64 {
    let mut h = SEED;
    feed(&mut h, &d[root_signature..root_signature + 8]);
    feed(&mut h, &d[node_mask..node_mask + 4]);
    feed(&mut h, &d[flags..flags + 4]);
    h | 1
}

/// The probe of a `D3D12_GRAPHICS_PIPELINE_STATE_DESC` about to be created (None: the census is
/// off, or the description is not readable).
unsafe fn graphics_probe(desc: *const std::ffi::c_void) -> Option<Probe> {
    if !enabled() || desc.is_null() || !readable(desc as usize, size_of::<G>()) {
        return None;
    }
    let mut d = [0u8; size_of::<G>()];
    std::ptr::copy_nonoverlapping(desc as *const u8, d.as_mut_ptr(), d.len());
    if super::pso_canon::enabled() {
        super::pso_canon::graphics(&mut d);
    }
    let g = &*(desc as *const G);
    let parts = part_hashes(&d, &[
        (offset_of!(G, DepthStencilState), size_of::<D3D12_DEPTH_STENCIL_DESC>()),
        (offset_of!(G, RasterizerState), size_of::<D3D12_RASTERIZER_DESC>()),
        (offset_of!(G, BlendState), size_of::<D3D12_BLEND_DESC>()),
        (offset_of!(G, SampleMask), size_of::<u32>()),
    ]);
    let (hashes, shaders) = stages([&g.VS, &g.PS, &g.DS, &g.HS, &g.GS]);
    let mut elems = [0u64; 7];
    elems[SHADERS] = shaders;
    elems[LAYOUT] = layout(g);
    elems[FORMATS] = formats(&d);
    elems[SAMPLE] = sample(&d);
    elems[STREAM_OUTPUT] = stream_output(g);
    elems[TOPOLOGY] = topology(&d);
    elems[OTHER] = other(&d, offset_of!(G, pRootSignature), offset_of!(G, NodeMask), offset_of!(G, Flags));
    Some(Probe { kind: Kind::Graphics, desc: crate::gpu::shader::fnv64(&d), compile: fold(&elems), parts, elems, named: [hashes[0], hashes[1]], class: NEW })
}

/// The probe of a `D3D12_COMPUTE_PIPELINE_STATE_DESC` about to be created.
unsafe fn compute_probe(desc: *const std::ffi::c_void) -> Option<Probe> {
    use D3D12_COMPUTE_PIPELINE_STATE_DESC as C;
    if !enabled() || desc.is_null() || !readable(desc as usize, size_of::<C>()) {
        return None;
    }
    let mut d = [0u8; size_of::<C>()];
    std::ptr::copy_nonoverlapping(desc as *const u8, d.as_mut_ptr(), d.len());
    if super::pso_canon::enabled() {
        super::pso_canon::compute(&mut d);
    }
    let c = &*(desc as *const C);
    let cs = bytecode(&c.CS);
    let mut elems = [0u64; 7];
    elems[SHADERS] = cs;
    elems[OTHER] = other(&d, offset_of!(C, pRootSignature), offset_of!(C, NodeMask), offset_of!(C, Flags));
    Some(Probe { kind: Kind::Compute, desc: crate::gpu::shader::fnv64(&d), compile: fold(&elems), parts: [0, 0, 0, 0, other(&d, offset_of!(C, CS), offset_of!(C, NodeMask), offset_of!(C, Flags))], elems, named: [cs, 0], class: NEW })
}

/// A graphics description about to be created, classed and counted.
pub(super) unsafe fn graphics(desc: *const std::ffi::c_void) -> Option<Probe> {
    graphics_probe(desc).map(note)
}

/// A compute description about to be created, classed and counted.
pub(super) unsafe fn compute(desc: *const std::ffi::c_void) -> Option<Probe> {
    compute_probe(desc).map(note)
}

/// `pso` (0: none) was made from `probe`: the pipelines from now on are classed against it.
pub(super) fn made(probe: Option<Probe>, pso: usize, ok: bool) {
    let Some(p) = probe else { return };
    if !ok || pso == 0 {
        return;
    }
    MADE.fetch_add(1, Ordering::Relaxed);
    let mut g = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let reg = g.get_or_insert_with(Registry::default);
    reg.by_ptr.insert(pso, p.desc);
    if let Some(e) = reg.by_desc.get_mut(&p.desc) {
        e.live += 1;
        return;
    }
    reg.by_desc.insert(p.desc, Live { compile: p.compile, parts: p.parts, elems: p.elems, live: 1 });
    reg.by_compile.entry(p.compile).or_default().push(p.desc);
    reg.by_shaders.entry(p.elems[SHADERS]).or_default().push(p.desc);
}

/// The pipeline at `pso` is gone: a later creation is not the same pipeline as it.
pub(super) fn gone(pso: usize) {
    if pso == 0 || !enabled() {
        return;
    }
    let mut g = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(reg) = g.as_mut() else { return };
    let Some(desc) = reg.by_ptr.remove(&pso) else { return };
    let Some(e) = reg.by_desc.get_mut(&desc) else { return };
    e.live = e.live.saturating_sub(1);
    if e.live > 0 {
        return;
    }
    let (compile, shaders) = (e.compile, e.elems[SHADERS]);
    reg.by_desc.remove(&desc);
    forget(&mut reg.by_compile, compile, desc);
    forget(&mut reg.by_shaders, shaders, desc);
}

fn forget(map: &mut HashMap<u64, Vec<u64>>, key: u64, desc: u64) {
    if let Some(list) = map.get_mut(&key) {
        list.retain(|d| *d != desc);
        if list.is_empty() {
            map.remove(&key);
        }
    }
}

/// A live pipeline's compile identity and state.
#[derive(Clone, Copy)]
struct Live {
    compile: u64,
    parts: [u64; 5],
    elems: [u64; 7],
    live: u32,
}

#[derive(Default)]
struct Registry {
    /// the description hash → the pipelines alive with it
    by_desc: HashMap<u64, Live>,
    /// a compile identity → the description hashes alive with it
    by_compile: HashMap<u64, Vec<u64>>,
    /// a shader set → the description hashes alive with it (a NEW one's nearest pipeline)
    by_shaders: HashMap<u64, Vec<u64>>,
    /// the pointer the title holds → its description
    by_ptr: HashMap<usize, u64>,
}

static LIVE: Mutex<Option<Registry>> = Mutex::new(None);

static CREATED: AtomicU64 = AtomicU64::new(0);
static MADE: AtomicU64 = AtomicU64::new(0);
/// each kind's creations, by class
static CLASS_COUNT: [[AtomicU64; 3]; 2] = [
    [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)],
    [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)],
];
static PART_COUNT: [[AtomicU64; 5]; 2] = [
    [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)],
    [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)],
];
static ELEMENT_COUNT: [AtomicU64; 7] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

/// A creation's class, and what differs from the pipeline it was classed against.
struct Classified {
    probe: Probe,
    /// the state parts that differ from the pipeline this one was compared with
    parts: [bool; 5],
    /// the compile identity parts that differ (NEW: what a compile is being paid for)
    elems: [bool; 7],
}

fn classify(mut p: Probe) -> Classified {
    let (mut parts, mut elems) = ([false; 5], [false; 7]);
    {
        let mut g = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        let reg = g.get_or_insert_with(Registry::default);
        if reg.by_desc.contains_key(&p.desc) {
            p.class = IDENTICAL;
        } else {
            let same = reg.by_compile.get(&p.compile).and_then(|v| v.iter().find(|d| reg.by_desc.contains_key(d))).and_then(|d| reg.by_desc.get(d));
            match same {
                Some(e) => {
                    p.class = SAME_COMPILE;
                    for (i, seen) in parts.iter_mut().enumerate() {
                        *seen = p.parts[i] != e.parts[i];
                    }
                }
                None => {
                    p.class = NEW;
                    let nearest = reg.by_shaders.get(&p.elems[SHADERS]).and_then(|v| {
                        v.iter()
                            .filter_map(|d| reg.by_desc.get(d))
                            .min_by_key(|e| (1..7).filter(|&i| p.elems[i] != e.elems[i]).count())
                    });
                    match nearest {
                        Some(e) => {
                            for i in 1..7 {
                                elems[i] = p.elems[i] != e.elems[i];
                            }
                            for (i, seen) in parts.iter_mut().enumerate() {
                                *seen = p.parts[i] != e.parts[i];
                            }
                        }
                        None => elems[SHADERS] = true,
                    }
                }
            }
        }
    }
    Classified { probe: p, parts, elems }
}

fn note(p: Probe) -> Probe {
    let n = CREATED.fetch_add(1, Ordering::Relaxed);
    let c = classify(p);
    let kind = match c.probe.kind {
        Kind::Graphics => 0,
        Kind::Compute => 1,
    };
    CLASS_COUNT[kind][c.probe.class].fetch_add(1, Ordering::Relaxed);
    if c.probe.class != IDENTICAL {
        // (a NEW creation's other bytes name what made it a compile, not a state part a derived
        // pipeline would have patched)
        let parts = if c.probe.class == NEW { 4 } else { 5 };
        for (i, seen) in c.parts.iter().take(parts).enumerate() {
            if *seen {
                PART_COUNT[c.probe.class - SAME_COMPILE][i].fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    if c.probe.class == NEW {
        for (i, seen) in c.elems.iter().enumerate() {
            if *seen {
                ELEMENT_COUNT[i].fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    if n < lines() {
        crate::xlog_info!("{}", line(n + 1, &c));
    }
    start_summary();
    c.probe
}

fn names(seen: &[bool], all: &[&'static str]) -> String {
    let them: Vec<&str> = all.iter().zip(seen).filter(|(_, s)| **s).map(|(n, _)| *n).collect();
    if them.is_empty() {
        "nothing".to_string()
    } else {
        them.join(", ")
    }
}

/// The line for one creation.
fn line(n: u64, c: &Classified) -> String {
    let p = &c.probe;
    let stages = if p.kind == Kind::Compute {
        format!("CS {:016x}", p.named[0])
    } else if p.named[1] != 0 {
        format!("VS {:016x} PS {:016x}", p.named[0], p.named[1])
    } else {
        format!("VS {:016x}", p.named[0])
    };
    let what = match p.class {
        IDENTICAL => "the description of a live pipeline".to_string(),
        SAME_COMPILE => format!("a live pipeline compiled the same way has {} different", names(&c.parts, &PART_NAMES)),
        _ if c.elems[SHADERS] => "no live pipeline has these shaders".to_string(),
        _ => format!("a live pipeline with these shaders has {} different", names(&c.elems, &ELEMENT_NAMES)),
    };
    format!("D3D12.X: PSO census #{n} {} {} {stages} (description {:016x}): {what}", CLASS_NAMES[p.class], kind_text(p.kind), p.desc)
}

/// One line: the classes, the state parts the SAME_COMPILE ones changed, and what the NEW ones
/// are missing.
fn summary_line(now_s: f64, attempts: u64, made: u64, classes: [[u64; 3]; 2], parts: [[u64; 5]; 2], elems: [u64; 7]) -> String {
    let list = |all: &[&'static str], counts: &[u64]| -> String {
        all.iter().zip(counts).map(|(name, n)| format!("{name} {n}")).collect::<Vec<_>>().join(", ")
    };
    let total = |c: &[u64; 3]| c.iter().sum::<u64>();
    format!(
        "D3D12.X: PSO census at {now_s:.0} s: {attempts} creations, {made} made: graphics {} ({}), compute {} ({}); SAME_COMPILE parts: {}; NEW parts: {}; NEW reasons: {}",
        total(&classes[0]),
        list(&CLASS_NAMES, &classes[0]),
        total(&classes[1]),
        list(&CLASS_NAMES, &classes[1]),
        list(&PART_NAMES, &parts[0]),
        list(&PART_NAMES, &parts[1]),
        list(&ELEMENT_NAMES, &elems)
    )
}

fn bank(all: &[AtomicU64]) -> Vec<u64> {
    all.iter().map(|a| a.load(Ordering::Relaxed)).collect()
}

fn start_summary() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("xcl-pso-census".into()).spawn(|| {
            let mut shown = 0;
            loop {
                std::thread::sleep(SUMMARY_EVERY);
                let attempts = CREATED.load(Ordering::Relaxed);
                if attempts == shown {
                    continue;
                }
                shown = attempts;
                let text = summary_line(
                    crate::log::uptime(),
                    attempts,
                    MADE.load(Ordering::Relaxed),
                    [bank(&CLASS_COUNT[0]).try_into().unwrap(), bank(&CLASS_COUNT[1]).try_into().unwrap()],
                    [bank(&PART_COUNT[0]).try_into().unwrap(), bank(&PART_COUNT[1]).try_into().unwrap()],
                    bank(&ELEMENT_COUNT).try_into().unwrap(),
                );
                crate::xlog_info!("{text}");
            }
        });
    });
}

#[cfg(test)]
use std::sync::atomic::AtomicU8;

#[cfg(test)]
static TEST_ON: AtomicU8 = AtomicU8::new(0);
#[cfg(test)]
static TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
fn test_on() -> Option<bool> {
    match TEST_ON.load(Ordering::Relaxed) {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

#[cfg(test)]
fn reset(on: bool) {
    *LIVE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    CREATED.store(0, Ordering::Relaxed);
    MADE.store(0, Ordering::Relaxed);
    for a in CLASS_COUNT.iter().flatten().chain(PART_COUNT.iter().flatten()).chain(ELEMENT_COUNT.iter()) {
        a.store(0, Ordering::Relaxed);
    }
    TEST_ON.store(if on { 1 } else { 2 }, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

    static VS: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
    static VS_COPY: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
    static VS_OTHER: [u8; 8] = [2, 2, 3, 4, 5, 6, 7, 8];
    static PS: [u8; 6] = [9, 10, 11, 12, 13, 14];
    static CS: [u8; 4] = [21, 22, 23, 24];
    static CS_COPY: [u8; 4] = [21, 22, 23, 24];
    static CS_OTHER: [u8; 4] = [21, 22, 23, 25];
    static POSITION: &[u8] = b"POSITION\0";
    static TEXCOORD: &[u8] = b"TEXCOORD\0";
    static SV_POSITION: &[u8] = b"SV_Position\0";

    fn bytecode(b: &'static [u8]) -> D3D12_SHADER_BYTECODE {
        D3D12_SHADER_BYTECODE { pShaderBytecode: b.as_ptr() as *const std::ffi::c_void, BytecodeLength: b.len() }
    }

    fn element(name: &'static [u8], format: u32) -> D3D12_INPUT_ELEMENT_DESC {
        D3D12_INPUT_ELEMENT_DESC { SemanticName: windows::core::PCSTR(name.as_ptr()), Format: DXGI_FORMAT(format as i32), ..Default::default() }
    }

    /// One input element, at one address: a title's description points at the same array each
    /// time it is made, and the description's bytes are compared as they are.
    fn position_elements() -> *const D3D12_INPUT_ELEMENT_DESC {
        static AT: OnceLock<usize> = OnceLock::new();
        *AT.get_or_init(|| Box::leak(Box::new([element(POSITION, 28)])) as *mut [D3D12_INPUT_ELEMENT_DESC] as *const D3D12_INPUT_ELEMENT_DESC as usize) as *const D3D12_INPUT_ELEMENT_DESC
    }

    /// A graphics description a title would make: two stages, one target, depth on, stencil off,
    /// one input element.
    fn desc() -> G {
        let mut d = G::default();
        d.VS = bytecode(&VS);
        d.PS = bytecode(&PS);
        d.InputLayout.pInputElementDescs = position_elements();
        d.InputLayout.NumElements = 1;
        d.NumRenderTargets = 1;
        d.RTVFormats[0] = DXGI_FORMAT(28);
        d.SampleDesc.Count = 1;
        d.SampleMask = u32::MAX;
        d.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        d.DepthStencilState.DepthEnable = true.into();
        d.DepthStencilState.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ALL;
        d.DepthStencilState.DepthFunc = D3D12_COMPARISON_FUNC_GREATER_EQUAL;
        d.RasterizerState.CullMode = D3D12_CULL_MODE_BACK;
        d.BlendState.RenderTarget[0].RenderTargetWriteMask = 15;
        d
    }

    fn compute_desc() -> D3D12_COMPUTE_PIPELINE_STATE_DESC {
        let mut c = D3D12_COMPUTE_PIPELINE_STATE_DESC::default();
        c.CS = bytecode(&CS);
        c
    }

    /// `d` classed, without counting it.
    fn classify_of(d: &G) -> Classified {
        let p = unsafe { graphics_probe(d as *const G as *const std::ffi::c_void) }.expect("the census is counting");
        classify(p)
    }

    fn compute_class_of(d: &D3D12_COMPUTE_PIPELINE_STATE_DESC) -> Classified {
        let p = unsafe { compute_probe(d as *const _ as *const std::ffi::c_void) }.expect("the census is counting");
        classify(p)
    }

    /// Make `d` as the pipeline at `pso` (classed and counted) and give its class.
    fn create(d: &G, pso: usize) -> usize {
        let p = unsafe { graphics(d as *const G as *const std::ffi::c_void) }.expect("the census is counting");
        let class = p.class;
        made(Some(p), pso, true);
        class
    }

    fn setup() -> std::sync::MutexGuard<'static, ()> {
        let guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset(true);
        guard
    }

    /// The second creation of one description is IDENTICAL while the first is alive, and neither
    /// is once both are gone: a released pipeline is never handed out again.
    #[test]
    fn a_second_identical_description_is_identical_only_while_the_first_is_alive() {
        let _g = setup();
        let d = desc();
        assert_eq!(create(&d, 0x1000), NEW);
        assert_eq!(create(&d, 0x2000), IDENTICAL);
        gone(0x1000);
        assert_eq!(create(&d, 0x3000), IDENTICAL, "0x2000 still holds it");
        gone(0x2000);
        gone(0x3000);
        assert_eq!(create(&d, 0x4000), NEW);
        assert_eq!(CLASS_COUNT[0][NEW].load(Ordering::Relaxed), 2);
        assert_eq!(CLASS_COUNT[0][IDENTICAL].load(Ordering::Relaxed), 2);
        assert_eq!(MADE.load(Ordering::Relaxed), 4);
    }

    /// Each of the four parts a derived pipeline may patch is a SAME_COMPILE difference, named
    /// as the part it is and counted there.
    #[test]
    fn each_patchable_state_part_is_a_same_compile_difference() {
        let _g = setup();
        assert_eq!(create(&desc(), 0x10), NEW);
        let changes: [(&str, usize, fn(&mut G)); 4] = [
            ("depth-stencil", 0, |d| d.DepthStencilState.DepthFunc = D3D12_COMPARISON_FUNC_LESS),
            ("rasterizer", 1, |d| d.RasterizerState.CullMode = D3D12_CULL_MODE_NONE),
            ("blend", 2, |d| d.BlendState.RenderTarget[0].BlendEnable = true.into()),
            ("sample mask", 3, |d| d.SampleMask = 0x00FF_00FF),
        ];
        for (what, part, change) in changes {
            let mut d = desc();
            change(&mut d);
            let c = classify_of(&d);
            assert_eq!(c.probe.class, SAME_COMPILE, "{what} is state: no compile");
            let expected: [bool; 5] = std::array::from_fn(|k| k == part);
            assert_eq!(c.parts, expected, "{what} is the part that differs");
            assert_eq!(c.elems, [false; 7], "{what} is not a compile identity difference");
            assert_eq!(create(&d, 0x100 + part), SAME_COMPILE);
            assert_eq!(PART_COUNT[0][part].load(Ordering::Relaxed), 1, "{what}");
        }
        assert_eq!(PART_COUNT.iter().flatten().map(|a| a.load(Ordering::Relaxed)).sum::<u64>(), 4, "nothing is counted twice");
    }

    /// A different render target format is a different compile, and the census says so.
    #[test]
    fn an_rtv_format_is_a_new_compile() {
        let _g = setup();
        assert_eq!(create(&desc(), 0x10), NEW);
        let mut d = desc();
        d.RTVFormats[0] = DXGI_FORMAT(10);
        assert_eq!(classify_of(&d).elems, [false, false, true, false, false, false, false], "the format alone differs");
        assert_eq!(create(&d, 0x11), NEW);
        assert_eq!(ELEMENT_COUNT[FORMATS].load(Ordering::Relaxed), 1);
        assert_eq!(PART_COUNT[1][2].load(Ordering::Relaxed), 0, "the blend is unchanged");
    }

    /// A creation that is a new compile and also changes state is counted as both: the state part
    /// is where the console's cheap path would have been, the compile identity is why it is not.
    #[test]
    fn a_new_compile_that_also_changes_state_is_counted_in_both() {
        let _g = setup();
        assert_eq!(create(&desc(), 0x10), NEW);
        let mut d = desc();
        d.RTVFormats[0] = DXGI_FORMAT(10);
        d.BlendState.RenderTarget[0].BlendEnable = true.into();
        let c = classify_of(&d);
        assert_eq!((c.probe.class, c.elems), (NEW, [false, false, true, false, false, false, false]), "the format makes it a compile");
        assert_eq!(c.parts[..4], [false, false, true, false], "the blend is state a derived pipeline would have patched");
        assert_eq!(create(&d, 0x11), NEW);
        assert_eq!(PART_COUNT[1][2].load(Ordering::Relaxed), 1, "a NEW creation's state part is counted too");
        assert_eq!(PART_COUNT[1][4].load(Ordering::Relaxed), 0, "the format is not a derived part");
    }

    /// Sample count, stream output, topology type and input layout are compiles too.
    #[test]
    fn every_other_part_of_the_compile_identity_is_a_new_compile() {
        let _g = setup();
        assert_eq!(create(&desc(), 0x10), NEW);
        {
            let mut d = desc();
            d.SampleDesc.Count = 4;
            assert_eq!(classify_of(&d).elems, [false, false, false, true, false, false, false], "the sample count alone differs");
            assert_eq!(create(&d, 0x11), NEW);
            assert_eq!(ELEMENT_COUNT[SAMPLE].load(Ordering::Relaxed), 1);
        }
        {
            let mut d = desc();
            d.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_LINE;
            assert_eq!(classify_of(&d).elems, [false, false, false, false, false, true, false], "the topology type alone differs");
            assert_eq!(create(&d, 0x12), NEW);
            assert_eq!(ELEMENT_COUNT[TOPOLOGY].load(Ordering::Relaxed), 1);
        }
        {
            let mut d = desc();
            let so = [D3D12_SO_DECLARATION_ENTRY { Stream: 0, SemanticName: windows::core::PCSTR(SV_POSITION.as_ptr()), SemanticIndex: 0, StartComponent: 0, ComponentCount: 4, OutputSlot: 0 }];
            d.StreamOutput.pSODeclaration = so.as_ptr();
            d.StreamOutput.NumEntries = 1;
            assert_eq!(classify_of(&d).elems, [false, false, false, false, true, false, false], "the stream output alone differs");
            assert_eq!(create(&d, 0x13), NEW);
            assert_eq!(ELEMENT_COUNT[STREAM_OUTPUT].load(Ordering::Relaxed), 1);
        }
        {
            let mut d = desc();
            let elements = [element(TEXCOORD, 28)];
            d.InputLayout.pInputElementDescs = elements.as_ptr();
            assert_eq!(classify_of(&d).elems, [false, true, false, false, false, false, false], "the input layout alone differs");
            assert_eq!(create(&d, 0x14), NEW);
            assert_eq!(ELEMENT_COUNT[LAYOUT].load(Ordering::Relaxed), 1);
        }
        assert_eq!(ELEMENT_COUNT[SHADERS].load(Ordering::Relaxed), 1, "the base alone is a new program");
    }

    /// The same shader bytes at another address are the same compile: only the description's
    /// pointers differ, which the driver resolves to the same code. Other bytes are not.
    #[test]
    fn a_shader_at_another_address_is_the_same_compile() {
        let _g = setup();
        assert_eq!(create(&desc(), 0x10), NEW);
        let mut d = desc();
        d.VS = bytecode(&VS_COPY);
        let c = classify_of(&d);
        assert_eq!(c.probe.class, SAME_COMPILE);
        assert_eq!(c.parts, [false, false, false, false, true], "the pointer is in the rest");
        let mut d = desc();
        d.VS = bytecode(&VS_OTHER);
        assert_eq!(classify_of(&d).elems, [true, false, false, false, false, false, false], "nothing alive has these shaders");
    }

    /// Compute pipelines have no state to derive: the classes are IDENTICAL and NEW.
    #[test]
    fn a_compute_creation_is_identical_or_new() {
        let _g = setup();
        let c = compute_desc();
        let p = unsafe { compute(&c as *const _ as *const std::ffi::c_void) }.expect("the census is counting");
        assert_eq!(p.class, NEW);
        made(Some(p), 0x500, true);
        let p = unsafe { compute(&c as *const _ as *const std::ffi::c_void) }.expect("the census is counting");
        assert_eq!(p.class, IDENTICAL);
        made(Some(p), 0x600, true);
        let mut same = compute_desc();
        same.CS = bytecode(&CS_COPY);
        let c2 = compute_class_of(&same);
        assert_eq!(c2.probe.class, SAME_COMPILE, "the same code at another address");
        assert_eq!(c2.parts, [false, false, false, false, true], "the pointer is the only difference");
        let mut changed = compute_desc();
        changed.CS = bytecode(&CS_OTHER);
        assert_eq!(compute_class_of(&changed).elems, [true, false, false, false, false, false, false]);
        gone(0x500);
        gone(0x600);
        let p = unsafe { compute(&c as *const _ as *const std::ffi::c_void) }.expect("the census is counting");
        assert_eq!(p.class, NEW, "both are gone");
    }

    /// The line names the class, the kind, the stages and the reason; the summary names the
    /// classes, the state parts and the compile identity parts.
    #[test]
    fn the_lines_name_what_differs() {
        let _g = setup();
        assert_eq!(create(&desc(), 0x10), NEW);
        let c = classify_of(&desc());
        assert!(line(2, &c).ends_with(": the description of a live pipeline"), "{}", line(2, &c));
        let mut d = desc();
        d.BlendState.RenderTarget[0].BlendEnable = true.into();
        let c = classify_of(&d);
        assert_eq!(
            line(3, &c),
            format!("D3D12.X: PSO census #3 SAME_COMPILE graphics VS {:016x} PS {:016x} (description {:016x}): a live pipeline compiled the same way has blend different", crate::gpu::shader::fnv64(&VS), crate::gpu::shader::fnv64(&PS), c.probe.desc)
        );
        let mut d = desc();
        d.RTVFormats[0] = DXGI_FORMAT(10);
        let c = classify_of(&d);
        assert!(line(4, &c).ends_with(": a live pipeline with these shaders has RTV/DSV formats different"), "{}", line(4, &c));
        let mut d = desc();
        d.VS = bytecode(&VS_OTHER);
        let c = classify_of(&d);
        assert!(line(5, &c).ends_with(": no live pipeline has these shaders"), "{}", line(5, &c));
        let summary = summary_line(90.4, 70, 69, [[30, 7, 1], [1, 2, 29]], [[5, 2, 9, 0, 1], [0, 1, 0, 0, 0]], [20, 1, 8, 0, 1, 1, 0]);
        assert!(summary.starts_with("D3D12.X: PSO census at 90 s: 70 creations, 69 made: graphics 38 (IDENTICAL 30, SAME_COMPILE 7, NEW 1), compute 32 (IDENTICAL 1, SAME_COMPILE 2, NEW 29); "), "{summary}");
        assert!(summary.ends_with("SAME_COMPILE parts: depth-stencil 5, rasterizer 2, blend 9, sample mask 0, other 1; NEW parts: depth-stencil 0, rasterizer 1, blend 0, sample mask 0, other 0; NEW reasons: shaders 20, input layout 1, RTV/DSV formats 8, sample count 0, stream output 1, topology 1, other 0"), "{summary}");
    }

    /// Nothing is counted, and no pipeline is registered, unless the switch is set.
    #[test]
    fn nothing_happens_when_the_census_is_off() {
        let _g = setup();
        reset(false);
        assert!(!enabled());
        assert!(unsafe { graphics(&desc() as *const G as *const std::ffi::c_void) }.is_none());
        assert!(unsafe { compute(&compute_desc() as *const _ as *const std::ffi::c_void) }.is_none());
        gone(0x1000);
        assert_eq!(CREATED.load(Ordering::Relaxed), 0);
        assert_eq!(CLASS_COUNT.iter().flatten().map(|a| a.load(Ordering::Relaxed)).sum::<u64>(), 0);
        assert!(LIVE.lock().unwrap_or_else(|e| e.into_inner()).is_none(), "nothing is kept");
    }
}
