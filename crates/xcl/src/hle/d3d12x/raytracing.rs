//! Ray tracing off (`XCL_RAYTRACING`; off unless it is 1, on or a tier – the user, 2026-11-26
//! 21:43Z: "You should just turn off ray tracing for now"). Every title gets the general layer:
//! - `CheckFeatureSupport(D3D12_OPTIONS5)` reports `RaytracingTier` 0 (`Config::raytracing_tier_override`),
//!   so a title that asks takes its own non-ray-traced path;
//! - `CreateStateObject` is refused (E_NOTIMPL, as on a GPU without ray tracing);
//! - `DispatchRays`, `SetPipelineState1` and acceleration-structure builds and copies on a command list
//!   are skipped; the postbuild information a build or `EmitRaytracingAccelerationStructurePostbuildInfo`
//!   asks for is still written when the list runs (a `HEADER_BYTES` structure, no bottom levels),
//!   so a title that reads it back for compaction or serialization sizes gets sane values;
//! - the console's acceleration-structure builder (every compute pipeline whose CS lies in
//!   XboxBvhBuilder.dll's image: the DLL ships its stages' programs and passes them as they lie to
//!   CreateComputePipelineState, which every other compute pipeline goes through too; or one the
//!   DLL's own code makes – play-94 keyed
//!   the builder on the console slot, 62, and left all 2,771 compute pipelines out, FFX_FSR4's too) is one unit: off, none of its stages is built or
//!   dispatched; on, no stage dispatches until every stage is built (all or none – play-92 ran some
//!   stages while others were skipped, and the live ones wrote nodes over title objects);
//! - console compute pipelines that traverse acceleration structures (`image_bvh(64)_intersect_ray`
//!   in their native code) are never translated or built, and their dispatches are skipped like
//!   those of a failed build.
//! `XCL_RT_GATE` picks what happens to those pipelines and to the title layer's
//! (`gpu::recomp::rt_gate_miss`): "miss", the default, builds and runs them with every
//! intersection a miss (`gpu::recomp::rt_all_miss`: no structure exists, the builder being off);
//! "hold" leaves them out as described here. The builder is left out in both. "probes" is "miss"
//! with the title layer's ray activation and ray-hit resolve left out unbuilt
//! (`title_gta6::probes_gate_pass`), the selection cool_fox lights its world with on NVIDIA.
//! `XCL_RT_PASSES_WITH_AMBIENT=1`, with the stand-in for the title's indirect light on
//! (`title_gta6_ambient::wanted`) and neither `XCL_RT_GATE` nor `XCL_TITLE_RT_SKIP` set, runs as
//! "miss" with `XCL_TITLE_RT_SKIP=0` (`passes_with_ambient`): the title's ray activation and
//! ray-hit resolve build and run with every ray a miss, and the stand-in covers their output -
//! dmtr-emulator's ray passes run the same way, its builder being opt-in.
//! With no explicit gate, the ambient opt-in takes precedence over `XCL_RT_GATE_DEFAULT=probes`
//! (which otherwise leaves the two passes out when every ray misses).
//! Fences are never touched: the skipped calls are recorded work, and the queues signal as before.
//! The title layer (`title_gta6::rt_family`) adds the title's own ray passes that do not trace
//! themselves. VIctory forks' `--no-rt` (DexNom RayTime: builder, ray bins, activation, traversal
//! and resolve left out) is the same selection; GTA VI never asks for the ray-tracing tier
//! (play-92 logs no `OPTIONS5` query), so its non-RT path cannot be chosen through a capability.
//! Ray-tracing pipelines - those whose shaders traverse acceleration structures and the title's
//! ray passes, under either gate - can be built in a queue of their own, `pso_sched::RT_AT_ONCE`
//! of them at a time, after every other build (`XCL_RT_COMPILE_QUEUE=1`; off by default).
//!
//! The three acceleration-structure calls are observed in both modes (`XCL_RT_CENSUS`, on unless
//! it is 0): `rt_census` logs one line per distinct shape of build, geometry, instance-flag
//! histogram and BVH SRV descriptor, so a run says what the title asks for before anything builds
//! it. With ray tracing on the override logs and forwards the call unchanged; off, it is skipped
//! as it always was (`XCL_RT_CENSUS=0` turns the logging off).
//!
//! With `XCL_BVH_BUILD=api` and ray tracing on, those three calls are answered by the emulator
//! itself instead: `gpu::bvh` writes the console's nodes for a bottom level of indexed triangle
//! geometry and for a top level over the structures it built, a clone or compact is a byte copy of
//! a structure it recorded, and the postbuild sizes are that structure's own. What it cannot model
//! — procedural AABB geometry (the console's AABB geometry node is not in `gpu::bvh`), an instance
//! of a structure built elsewhere, a destination outside unified memory, the console's TAPU
//! pull-up — is left out, logged once and counted. Unset, the calls forward exactly as before.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D12::*;

use crate::gpu::recomp::traces_rays;

use super::rt_census;
use crate::gpu::bvh;

/// Ray tracing is off for this run (logged once).
pub fn off() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    *OFF.get_or_init(|| {
        let off = !crate::state::config().raytracing_on();
        if off {
            if crate::gpu::recomp::rt_all_miss() {
                crate::xlog_info!(
                    "D3D12.X: ray tracing off (XCL_RAYTRACING=1 restores it): no ray-tracing tier reported, state objects refused, DispatchRays and acceleration-structure builds and copies skipped, the acceleration-structure builder left out unbuilt; pipelines that traverse acceleration structures and the title's ray passes are built and run with every ray a miss (XCL_RT_GATE=hold leaves them out unbuilt instead)"
                );
            } else {
                crate::xlog_info!(
                    "D3D12.X: ray tracing off (XCL_RAYTRACING=1 restores it): no ray-tracing tier reported, state objects refused, DispatchRays and acceleration-structure builds and copies skipped, the acceleration-structure builder and pipelines that traverse acceleration structures left out unbuilt (XCL_RT_GATE=hold)"
                );
            }
        }
        off
    })
}

static PIPELINES: AtomicUsize = AtomicUsize::new(0);
static DISPATCHES: AtomicUsize = AtomicUsize::new(0);
static LIST_CALLS: AtomicUsize = AtomicUsize::new(0);

const BUILDER_DLL: &str = "xboxbvhbuilder.dll";
const BUILDER_STAGE: &str = "ray tracing off: a stage of the acceleration-structure builder (XboxBvhBuilder.dll) left out unbuilt";
const BUILDER_STAGE_SWITCH: &str = "XCL_RT_BUILDER=0: a stage of the acceleration-structure builder (XboxBvhBuilder.dll) left out unbuilt with ray tracing on";
const BUILDER_FAMILY: &str = "the acceleration-structure builder (CS in XboxBvhBuilder.dll's image)";
const TRAVERSAL: &str = "ray tracing off: a pipeline that traverses acceleration structures left out unbuilt";
const TITLE_PASS: &str = "ray tracing off: one of the title's ray passes left out unbuilt";
const PROBES_PASS: &str = "ray tracing off (probes gate): the title's ray activation or ray-hit resolve left out unbuilt";

/// `XCL_RT_GATE=probes`: every ray a miss as with "miss" (the translation is the same, so the
/// cache stays warm), but the title's ray activation and ray-hit resolve are left out unbuilt
/// (`title_gta6::probes_gate_pass`). With no explicit gate, the ambient opt-in keeps the passes;
/// otherwise `XCL_RT_GATE_DEFAULT=probes` can select the probes gate.
fn gate_probes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let gate = std::env::var("XCL_RT_GATE").ok();
        let fallback = std::env::var("XCL_RT_GATE_DEFAULT").ok();
        let on = gate_probes_as(gate.as_deref(), fallback.as_deref(), passes_with_ambient);
        if on {
            let source = if gate.is_some() { "XCL_RT_GATE=probes" } else { "XCL_RT_GATE_DEFAULT=probes" };
            crate::xlog_info!("D3D12.X: ray tracing off: {source}: every ray a miss, and the title's 2 ray-pass families (CS_ScreenProbes_ActivateRays, CS_RaytracingResolve) left out unbuilt (XCL_RT_GATE=miss runs them, XCL_TITLE_RT_SKIP=0 too)");
        }
        on
    })
}

fn gate_probes_as(gate: Option<&str>, fallback: Option<&str>, ambient: impl FnOnce() -> bool) -> bool {
    if gate.is_some() {
        return gate_is_probes(gate);
    }
    gate_is_probes(fallback) && !ambient()
}

fn gate_is_probes(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim().eq_ignore_ascii_case("probes"))
}

/// `XCL_RT_BUILDER=0`: the acceleration-structure builder's own stages are left out with ray tracing
/// on too. It exists to bisect a run: a fault seen with ray tracing on can belong to the builder's
/// stages or to everything else ray tracing on turns on, and this is the switch that separates them
/// without turning ray tracing off with it.
fn builder_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = builder_is_on(std::env::var("XCL_RT_BUILDER").ok().as_deref());
        if !on {
            crate::xlog_info!("D3D12.X: XCL_RT_BUILDER=0: the acceleration-structure builder's stages are left out with ray tracing on too (XCL_RT_BUILDER=1 builds them)");
        }
        on
    })
}

fn builder_is_on(value: Option<&str>) -> bool {
    value.map_or(true, |v| v.trim() != "0")
}

/// `XCL_RT_PASSES_WITH_AMBIENT=1`, with the stand-in for the title's indirect light on
/// (`title_gta6_ambient::wanted`) and neither `XCL_RT_GATE` nor `XCL_TITLE_RT_SKIP` set: the run
/// takes the gate "miss" with the title's ray passes kept (`XCL_TITLE_RT_SKIP=0`), so its ray
/// activation and ray-hit resolve build and run with every ray a miss and the stand-in covers
/// their output, as dmtr's do. An explicit setting of either switch wins. Logged once.
pub(super) fn passes_with_ambient() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let var = |name: &str| std::env::var(name).ok();
        let on = ambient_default(var("XCL_RT_GATE").as_deref(), var("XCL_TITLE_RT_SKIP").as_deref(), var("XCL_RT_PASSES_WITH_AMBIENT").as_deref(), super::title_gta6_ambient::wanted());
        if on {
            crate::xlog_info!(
                "D3D12.X: ray tracing off: XCL_RT_PASSES_WITH_AMBIENT=1 with the stand-in for the indirect light on takes XCL_RT_GATE=miss and XCL_TITLE_RT_SKIP=0, so the title's ray activation and ray-hit resolve build and run with every ray a miss (setting XCL_RT_GATE or XCL_TITLE_RT_SKIP chooses otherwise)"
            );
        }
        on
    })
}

/// `passes_with_ambient` as a decision over the three switches and whether the stand-in is on
/// (`ambient`): on only with the switch at 1 and neither `XCL_RT_GATE` nor `XCL_TITLE_RT_SKIP` set.
fn ambient_default(gate: Option<&str>, skip: Option<&str>, switch: Option<&str>, ambient: bool) -> bool {
    ambient && switch.is_some_and(|v| v.trim() == "1") && gate.is_none() && skip.is_none()
}

/// Why a console shader is left out, and its family for the log (`first_of_family`).
fn classify(container: &[u8]) -> Option<(&'static str, String)> {
    let miss = crate::gpu::recomp::rt_all_miss();
    classify_as(traces_rays(container), container, miss, miss && gate_probes())
}

/// `classify` with the gate as given: with every ray a miss (`miss`) nothing is left out, the
/// traversals and the title's ray passes are built and run (the first of each kind is logged).
#[cfg(test)]
fn classify_gated(container: &[u8], miss: bool) -> Option<(&'static str, String)> {
    classify_as(traces_rays(container), container, miss, false)
}

/// `classify_gated` of a container that traverses acceleration structures or not (`traces`).
/// `probes`: with every ray a miss, the title's ray activation and ray-hit resolve are left out
/// (`gate_probes`).
fn classify_as(traces: bool, container: &[u8], miss: bool, probes: bool) -> Option<(&'static str, String)> {
    if miss {
        if let Some(pass) = probes.then(|| super::title_gta6::probes_gate_pass(container)).flatten() {
            return Some((PROBES_PASS, format!("title ray pass {} (probes gate)", String::from_utf8_lossy(pass))));
        }
        if traces {
            first_miss("a pipeline that traverses acceleration structures", container);
        } else if let Some(pass) = super::title_gta6::ray_pass(container) {
            first_miss(&format!("title ray pass {}", String::from_utf8_lossy(pass)), container);
        }
        return None;
    }
    if traces {
        return Some((TRAVERSAL, "traversal (image_bvh*_intersect_ray in its native code)".into()));
    }
    let pass = super::title_gta6::rt_family(container)?;
    Some((TITLE_PASS, format!("title ray pass {}", String::from_utf8_lossy(pass))))
}

/// The first pipeline of each family built with every ray a miss is logged with its shader.
fn first_miss(family: &str, container: &[u8]) {
    static LOGGED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
    if LOGGED.lock().unwrap().get_or_insert_with(HashSet::new).insert(family.to_owned()) {
        crate::xlog_info!("D3D12.X: ray tracing off: {family} is built and runs with every ray a miss (first: CS {:016x}; XCL_RT_GATE=hold leaves it out)", crate::gpu::shader::fnv64(container));
    }
}

/// The first pipeline left out of each family is logged with its shader, so a false positive shows.
fn first_of_family(family: &str, shader: u64) {
    static LOGGED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
    if LOGGED.lock().unwrap().get_or_insert_with(HashSet::new).insert(family.to_owned()) {
        crate::xlog_info!("D3D12.X: ray tracing off: left out {family} (first: CS {shader:016x}; XCL_RAYTRACING=1 keeps it)");
    }
}

/// The first builder stage left out with ray tracing on (`XCL_RT_BUILDER=0`) is logged with its shader.
fn first_of_builder_switch(shader: u64) {
    static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::Relaxed) {
        crate::xlog_info!("D3D12.X: XCL_RT_BUILDER=0: left out {BUILDER_FAMILY} (first: CS {shader:016x}; XCL_RT_BUILDER=1 keeps it)");
    }
}

/// Why a pipeline of these console shaders is left out unbuilt: when ray tracing is off, and the
/// acceleration-structure builder's own stages also when `XCL_RT_BUILDER=0` leaves them out with ray
/// tracing on (`builder_on`).
/// `builder`: a stage of the acceleration-structure builder, its CS in XboxBvhBuilder.dll's image or
/// the DLL on the call stack (`building_builder`).
pub fn left_out<'a>(compute: bool, builder: bool, shaders: impl Iterator<Item = &'a [u8]>) -> Option<&'static str> {
    if !compute {
        return None;
    }
    let rt_off = off();
    if builder && (rt_off || !builder_on()) {
        PIPELINES.fetch_add(1, Ordering::Relaxed);
        let shader = shaders.map(crate::gpu::shader::fnv64).next().unwrap_or(0);
        if rt_off {
            first_of_family(BUILDER_FAMILY, shader);
        } else {
            first_of_builder_switch(shader);
        }
        return Some(if rt_off { BUILDER_STAGE } else { BUILDER_STAGE_SWITCH });
    }
    if rt_off {
        return None;
    }
    // (by shader: ~2,700 compute shaders against ~51,000 pipelines in the first 30 s)
    static SEEN: Mutex<Option<HashMap<u64, Option<&'static str>>>> = Mutex::new(None);
    let mut why = None;
    for s in shaders {
        let id = crate::gpu::shader::fnv64(s);
        let cached = SEEN.lock().unwrap().as_ref().and_then(|m| m.get(&id).copied());
        let found = cached.unwrap_or_else(|| {
            let found = classify(s).map(|(why, family)| {
                first_of_family(&family, id);
                why
            });
            SEEN.lock().unwrap().get_or_insert_with(HashMap::new).insert(id, found);
            found
        });
        why = why.or(found);
    }
    if why.is_some() {
        PIPELINES.fetch_add(1, Ordering::Relaxed);
    }
    why
}

/// A pipeline whose console compute shaders traverse acceleration structures (`traces_rays`) or
/// are one of the title's ray passes (`title_gta6::miss_ray_pass`): the ray-tracing class, whatever
/// the ray-tracing setting – built and run with every ray a miss (`miss_pass`), tracing rays with
/// ray tracing on. Its builds go in a queue of their own, `pso_sched::RT_AT_ONCE` at a time
/// (`pso_async::rt_pass_last`, `pso_sched::rt_compile_queue`).
pub(super) fn rt_pipeline<'a>(compute: bool, shaders: impl Iterator<Item = &'a [u8]>) -> bool {
    if !compute {
        return false;
    }
    static SEEN: Mutex<Option<HashMap<u64, bool>>> = Mutex::new(None);
    shaders.into_iter().any(|s| {
        let id = crate::gpu::shader::fnv64(s);
        if let Some(&found) = SEEN.lock().unwrap().as_ref().and_then(|m| m.get(&id)) {
            return found;
        }
        let found = traces_rays(s) || super::title_gta6::miss_ray_pass(s).is_some();
        SEEN.lock().unwrap().get_or_insert_with(HashMap::new).insert(id, found);
        found
    })
}

/// Ray tracing off with every ray a miss (`XCL_RT_GATE=miss`): a pipeline of these console shaders
/// traverses acceleration structures or is one of the title's ray passes (`rt_pipeline`), so it is
/// built and runs, but behind every other build (`pso_async::rt_pass_last`;
/// `XCL_RT_PASS_LAST=0`: in its place). Its output with every ray a miss is never what a world
/// pass waits for: play-101 queued ~1,070 of them (999 CS_RaytracingResolve permutations) beside
/// the pipelines the frame drew with, and play-128 built hundreds of them beside the frame
/// (`pso_sched::RT_AT_ONCE` of them at once).
pub fn miss_pass<'a>(compute: bool, shaders: impl Iterator<Item = &'a [u8]>) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| {
        let on = std::env::var("XCL_RT_PASS_LAST").map_or(true, |v| v.trim() != "0");
        if !on {
            crate::xlog_info!("D3D12.X: ray tracing off: ray passes built with every ray a miss are built in their place (XCL_RT_PASS_LAST=0)");
        }
        on
    });
    if !on || !off() || !crate::gpu::recomp::rt_all_miss() {
        return false;
    }
    let found = rt_pipeline(compute, shaders);
    if found {
        let n = MISS_PASSES.fetch_add(1, Ordering::Relaxed) + 1;
        if n == 1 || (n.is_power_of_two() && n >= 64) {
            crate::xlog_info!("D3D12.X: ray tracing off: {n} ray-pass pipelines built with every ray a miss go behind every other build (XCL_RT_PASS_LAST=0 builds them in their place)");
        }
    }
    found
}

static MISS_PASSES: AtomicUsize = AtomicUsize::new(0);

/// A draw or dispatch with a pipeline left out (`left_out`) was skipped.
pub fn note_dispatch() {
    DISPATCHES.fetch_add(1, Ordering::Relaxed);
}

thread_local! {
    static CREATING_BUILDER: Cell<bool> = const { Cell::new(false) };
}

/// The pipeline of compute pipeline description `desc` is a stage of the acceleration-structure
/// builder: its CS lies in XboxBvhBuilder.dll's image, or the DLL's code makes it.
pub(super) unsafe fn builder_desc(desc: *const c_void) -> bool {
    let cs = desc as usize + 8;
    (!desc.is_null() && crate::gpu::shader::readable(cs, 8) && builder_code(*(cs as *const usize))) || called_from_builder()
}

fn builder_code(code: usize) -> bool {
    code != 0 && crate::modules::find_mapped_by_addr(code).is_some_and(|m| m.name.eq_ignore_ascii_case(BUILDER_DLL))
}

fn called_from_builder() -> bool {
    let Some(dll) = crate::modules::find_mapped_by_name(BUILDER_DLL) else { return false };
    let mut frames = [std::ptr::null_mut::<c_void>(); 32];
    let n = unsafe { windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(0, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut()) };
    frames[..n as usize].iter().any(|&f| dll.contains(f as usize))
}

/// `create` makes a pipeline, a stage of the acceleration-structure builder when `builder` (`builder_desc`).
pub(super) fn creating_builder<R>(builder: bool, create: impl FnOnce() -> R) -> R {
    CREATING_BUILDER.with(|c| c.set(builder));
    let r = create();
    CREATING_BUILDER.with(|c| c.set(false));
    r
}

/// This thread makes a stage of the acceleration-structure builder (`creating_builder`).
pub(super) fn building_builder() -> bool {
    CREATING_BUILDER.with(Cell::get)
}

#[derive(Default)]
struct Builder {
    /// each stage's pipeline as made (a stand-in while it builds in the background)
    stages: Vec<usize>,
    /// every pointer a draw or dispatch may name a stage by: as made, as the title holds it
    /// (console-shaped), and its real pipeline once built
    ids: HashSet<usize>,
}

static BUILDER: Mutex<Option<Builder>> = Mutex::new(None);
static ANY_BUILDER: AtomicBool = AtomicBool::new(false);

/// A stage of the builder was made: `made` by the device, `title` as the title holds it.
pub(super) fn note_builder_stage(made: usize, title: usize) {
    let mut b = BUILDER.lock().unwrap();
    let b = b.get_or_insert_with(Builder::default);
    b.stages.push(made);
    b.ids.extend([made, title]);
    ANY_BUILDER.store(true, Ordering::Release);
}

/// `title` is how the title holds pipeline `made` (console-shaped): one more id if `made` is a stage.
pub(super) fn note_builder_alias(made: usize, title: usize) {
    if let Some(b) = BUILDER.lock().unwrap().as_mut().filter(|b| b.ids.contains(&made)) {
        b.ids.insert(title);
    }
}

/// A stage's real pipeline (`pso_async::mark_builder`).
pub(super) fn note_builder_identity(pso: usize) {
    BUILDER.lock().unwrap().get_or_insert_with(Builder::default).ids.insert(pso);
}

/// A draw or dispatch with `pso` is held back: it is a stage of the builder, and the builder is off
/// or one of its stages is not built.
pub(super) fn builder_held(pso: usize) -> bool {
    if !ANY_BUILDER.load(Ordering::Acquire) || !gate_closed(off(), pso) {
        return false;
    }
    DISPATCHES.fetch_add(1, Ordering::Relaxed);
    true
}

/// `builder_held` with ray tracing `off` as given: on, the stages not built yet are put first.
pub(super) fn gate_closed(off: bool, pso: usize) -> bool {
    let stages = {
        let b = BUILDER.lock().unwrap();
        match b.as_ref() {
            Some(b) if b.ids.contains(&pso) => b.stages.clone(),
            _ => return false,
        }
    };
    if off {
        return true;
    }
    let waiting: Vec<usize> = stages.iter().copied().filter(|&s| !super::pso_async::ready(s)).collect();
    for &s in &waiting {
        super::pso_async::build_first(s);
    }
    let waiting = waiting.len();
    if waiting != 0 {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed) + 1;
        if n == 1 || n.is_power_of_two() {
            crate::xlog_info!("D3D12.X: acceleration-structure builder held: {waiting} of its {} stages not built – none dispatches until all are (#{n})", stages.len());
        }
    }
    waiting != 0
}

/// For the 2-second pipeline status line: what ray tracing off left out (None: on).
pub fn status() -> Option<String> {
    static LAST: AtomicUsize = AtomicUsize::new(0);
    if !off() {
        return None;
    }
    let now = DISPATCHES.load(Ordering::Relaxed);
    let since = now - LAST.swap(now, Ordering::Relaxed);
    Some(format!(
        "; ray tracing off: {} pipelines left out, {since} of their draws/dispatches skipped in the last 2 s ({now} so far), {} DXR list calls skipped",
        PIPELINES.load(Ordering::Relaxed),
        LIST_CALLS.load(Ordering::Relaxed)
    ))
}

/// What the stand-in structure reports: an empty structure (the console layout's header only).
const STAND_IN_BYTES: u32 = crate::gpu::bvh::HEADER_BYTES as u32;

/// The header a serialized structure carries on top of its nodes: the facts this package has do
/// not pin its size, so a title that allocates the serialized size gets room for the structure and
/// a 256-byte header.
const SERIAL_HEADER_BYTES: u64 = crate::gpu::bvh::HEADER_BYTES as u64;

/// The 32-bit writes (GPU address, value) that answer one postbuild query of `info_type` at `dest`
/// per structure size in `bytes`: compacted, current and visualization sizes are the structure's
/// own bytes (what this emulator writes is already the compacted form), serialization the same plus
/// a header and no bottom-level pointers. An unknown type writes nothing.
fn postbuild_writes(info_type: i32, dest: u64, bytes: &[u64]) -> Vec<(u64, u32)> {
    let width = match info_type {
        rt_census::POSTBUILD_COMPACTED_SIZE | rt_census::POSTBUILD_TOOLS_VISUALIZATION | rt_census::POSTBUILD_CURRENT_SIZE => 2,
        rt_census::POSTBUILD_SERIALIZATION => 4,
        _ => return Vec::new(),
    };
    let mut out = Vec::with_capacity(bytes.len() * width);
    let mut at = dest;
    for &n in bytes {
        let size = if info_type == rt_census::POSTBUILD_SERIALIZATION { n + SERIAL_HEADER_BYTES } else { n };
        let entry = [size as u32, (size >> 32) as u32, 0, 0];
        out.extend(entry[..width].iter().enumerate().map(|(i, &v)| (at + 4 * i as u64, v)));
        at += 4 * width as u64;
    }
    out
}

unsafe fn write_postbuild(list: *mut c_void, writes: &[(u64, u32)]) {
    if writes.is_empty() {
        return;
    }
    let Some(l) = ID3D12GraphicsCommandList2::from_raw_borrowed(&list) else { return };
    let params: Vec<_> = writes.iter().map(|&(Dest, Value)| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest, Value }).collect();
    l.WriteBufferImmediate(params.len() as u32, params.as_ptr(), None);
}

fn skipped() {
    LIST_CALLS.fetch_add(1, Ordering::Relaxed);
}

type BuildFn = unsafe extern "system" fn(*mut c_void, *const D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC, u32, *const D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC);
type EmitPostbuildFn = unsafe extern "system" fn(*mut c_void, *const D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC, u32, *const u64);
type CopyFn = unsafe extern "system" fn(*mut c_void, u64, u64, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE);

/// `p` as the title's struct, when the title's memory really holds it: a pointer the title never
/// committed is a logged skip, never a fault.
unsafe fn readable_struct<T: Copy>(p: *const T) -> Option<T> {
    (!p.is_null() && crate::gpu::shader::readable(p as usize, std::mem::size_of::<T>())).then(|| std::ptr::read_unaligned(p))
}

/// `p`'s postbuild queries, as (type, destination): a count the title's memory cannot hold (or an
/// absurd one) reads as none.
unsafe fn postbuild_queries(count: u32, p: *const D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC) -> Vec<(i32, u64)> {
    if count == 0 || p.is_null() || !crate::gpu::shader::readable(p as usize, count as usize * std::mem::size_of::<D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC>()) {
        return Vec::new();
    }
    std::slice::from_raw_parts(p, count as usize).iter().map(|i| (i.InfoType.0, i.DestBuffer)).collect()
}

/// The structure addresses `n` (`p`) name, when the title's memory holds them.
unsafe fn postbuild_sources(n: u32, p: *const u64) -> Vec<u64> {
    if n == 0 || p.is_null() || !crate::gpu::shader::readable(p as usize, n as usize * 8) {
        return Vec::new();
    }
    std::slice::from_raw_parts(p, n as usize).to_vec()
}

/// The build `desc` describes, with its descriptor arrays read out of the title's memory: what the
/// census logs and what the builder builds. `None` for a desc the title never committed (logged
/// once).
unsafe fn read_call(desc: *const D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC, count: u32, infos: *const D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC) -> Option<rt_census::Build> {
    let Some(d) = readable_struct(desc) else {
        static N: AtomicUsize = AtomicUsize::new(0);
        if N.fetch_add(1, Ordering::Relaxed) < 4 {
            crate::xlog_warn!("D3D12.X: BuildRaytracingAccelerationStructure's desc at {desc:p} is not readable");
        }
        return None;
    };
    let types: Vec<i32> = postbuild_queries(count, infos).iter().map(|q| q.0).collect();
    Some(rt_census::read_build(&d, &types, &rt_census::Title))
}

// ---------------------------------------------------------------------------------------
// the builder (XCL_BVH_BUILD=api)
// ---------------------------------------------------------------------------------------

/// `XCL_BVH_BUILD=api`: with ray tracing on, the emulator builds each acceleration structure
/// itself, in the console's own node format (`gpu::bvh`), instead of forwarding the build to the PC
/// list: the PC's BVH is not the console's. Unset: the forward, exactly as before.
pub(super) fn build_api() -> bool {
    static API: OnceLock<bool> = OnceLock::new();
    *API.get_or_init(|| {
        let api = std::env::var("XCL_BVH_BUILD").is_ok_and(|v| v.trim().eq_ignore_ascii_case("api"));
        if api && off() {
            crate::xlog_info!("D3D12.X: XCL_BVH_BUILD=api does nothing while ray tracing is off: every build is skipped, as it always was (XCL_RAYTRACING=1 turns the builder on)");
        } else if api {
            crate::xlog_info!(
                "D3D12.X: bvh build on (XCL_BVH_BUILD=api): acceleration structures are built by the emulator in the console's node format – a bottom level from indexed triangle geometry, a top level over the structures it built – and written at the title's destination in unified memory; procedural AABB geometry, instances of structures built elsewhere and destinations outside unified memory are left out and counted"
            );
        }
        api
    })
}

/// What the builder has done so far, for the summary every 64 structures.
#[derive(Default)]
struct BuildStats {
    structures: u64,
    bottom: u64,
    top: u64,
    triangles: u64,
    instances: u64,
    bytes: u64,
    geometries_left_out: u64,
    instances_left_out: u64,
    /// instances whose flags ask for a TAPU pull-up (GDK 261000, d3d12_xs.h: mask 0xC0), which this
    /// emulator does not model
    tapu: u64,
    /// builds whose destination is not unified memory, or whose type is not a console level
    refused: u64,
}

static BUILD_STATS: Mutex<Option<BuildStats>> = Mutex::new(None);

fn stat<T>(f: impl FnOnce(&mut BuildStats) -> T) -> T {
    let mut g = BUILD_STATS.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(BuildStats::default))
}

/// The builder's line every 64 structures: what was built, and what it could not build.
fn build_summary(s: &BuildStats) -> String {
    format!(
        "D3D12.X: bvh build: {} structures ({} bottom level, {} triangles; {} top level, {} instances), {} MB written; left out {} geometries and {} instances, {} of the instances asking for a TAPU pull-up; {} refused",
        s.structures, s.bottom, s.triangles, s.top, s.instances, s.bytes >> 20, s.geometries_left_out, s.instances_left_out, s.tapu, s.refused
    )
}

/// Triangles one bottom level holds at most: a geometry set larger than this is left out rather
/// than built (the emulator's own node memory, not the title's).
const MAX_TRIANGLES: usize = 8 << 20;
/// Geometries and instances one build reads (the census samples them; a build that writes the
/// structure reads all of them).
const MAX_BUILT_GEOMETRIES: u32 = 4096;
const MAX_BUILT_INSTANCES: u32 = 1 << 20;

/// A geometry the builder cannot turn into nodes is left out of its bottom level: log why, once per
/// reason, and count it.
fn geometry_left_out(index: usize, g: &rt_census::Geometry, why: &'static str) {
    stat(|s| s.geometries_left_out += 1);
    static SEEN: Mutex<Option<HashSet<&'static str>>> = Mutex::new(None);
    if SEEN.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new).insert(why) {
        crate::xlog_warn!("D3D12.X: bvh build: geometry {index} left out of its bottom level: {why} (type {}, {} indices at {:#x})", g.ty, g.index_count, g.index_buffer);
    }
}

/// The triangles of `g`, read through `mem`: its index buffer through its vertex buffer, each vertex
/// through the geometry's 3×4 transform when it has one (`Transform3x4`, row-major). `Err` is why
/// the geometry is not read at all.
fn triangles(index: usize, g: &rt_census::Geometry, mem: &dyn rt_census::Memory) -> Result<Vec<bvh::Tri>, &'static str> {
    const R32G32B32_FLOAT: u32 = 6;
    const R32_UINT: u32 = 42;
    const R16_UINT: u32 = 57;
    if g.ty == rt_census::GEOMETRY_AABBS {
        return Err("procedural AABB geometry: the console's AABB geometry node is not built here");
    }
    if g.ty != rt_census::GEOMETRY_TRIANGLES {
        return Err("a geometry type the console does not have");
    }
    if g.vertex_format != R32G32B32_FLOAT {
        return Err("a vertex format that is not three 32-bit floats");
    }
    let index_bytes = match g.index_format {
        R16_UINT => 2,
        R32_UINT => 4,
        _ => return Err("an index format that is not 16- or 32-bit"),
    };
    if g.index_count % 3 != 0 {
        return Err("an index count that is not whole triangles");
    }
    if (g.stride as usize) < 12 {
        return Err("a vertex stride under 12 bytes");
    }
    let transform = match g.transform {
        0 => None,
        at => {
            let Some(m) = mem.read(at, 48) else { return Err("an unreadable transform") };
            let f = |k: usize| f32::from_le_bytes(m[4 * k..4 * k + 4].try_into().unwrap());
            Some([0, 1, 2].map(|r| [0, 1, 2, 3].map(|c| f(4 * r + c))))
        }
    };
    let vertices = g.vertex_count as usize;
    let count = g.index_count as usize;
    let Some(ibytes) = mem.read(g.index_buffer, count * index_bytes) else { return Err("an unreadable index buffer") };
    let at = |k: usize| if index_bytes == 2 { u16::from_le_bytes(ibytes[2 * k..2 * k + 2].try_into().unwrap()) as usize } else { u32::from_le_bytes(ibytes[4 * k..4 * k + 4].try_into().unwrap()) as usize };
    // only the vertices the indices reach are read, and an index past the vertex count is a triangle
    // the title never had: it is left out and counted
    let (mut top, mut bad) = (0usize, 0u64);
    for k in 0..count {
        let i = at(k);
        if i >= vertices {
            bad += 1;
        } else {
            top = top.max(i + 1);
        }
    }
    if bad > 0 {
        crate::xlog_warn!("D3D12.X: bvh build: geometry {index} names {bad} of its {count} indices past its {vertices} vertices: those triangles are left out");
    }
    let Some(vbytes) = g.stride.checked_mul(top as u64).and_then(|n| mem.read(g.vertex_buffer, n as usize)) else { return Err("an unreadable vertex buffer") };
    let vertex = |i: usize| {
        let at = i * g.stride as usize;
        [0, 1, 2].map(|k| f32::from_le_bytes(vbytes[at + 4 * k..at + 4 * k + 4].try_into().unwrap()))
    };
    let mut out = Vec::with_capacity(count / 3);
    for t in 0..count / 3 {
        let (i0, i1, i2) = (at(3 * t), at(3 * t + 1), at(3 * t + 2));
        if i0 >= vertices || i1 >= vertices || i2 >= vertices {
            continue;
        }
        let v = [vertex(i0), vertex(i1), vertex(i2)];
        let v = match &transform {
            Some(m) => v.map(|p| bvh::apply(m, p)),
            None => v,
        };
        out.push(bvh::Tri { v, geometry: index as u32, primitive: t as u32 });
    }
    Ok(out)
}

/// What one level's build made: the structure, how many leaves went into it, and how many
/// descriptors it could not build.
struct Level {
    structure: bvh::Bvh,
    leaves: u64,
    left_out: u64,
}

/// A bottom level from `b`'s geometries, read through `mem`: one triangle node per triangle, the
/// console's box32 nodes above them (`gpu::bvh`). Every geometry that cannot be read is left out of
/// the structure, logged once per reason and counted.
fn bottom_level(b: &rt_census::Build, mem: &dyn rt_census::Memory) -> Level {
    let (geometries, unread) = rt_census::read_geometries(b.descs, b.num_descs, b.layout, mem, MAX_BUILT_GEOMETRIES);
    if let Some((why, n)) = unread {
        crate::xlog_warn!("D3D12.X: bvh build: {n} of {} geometries not read: {why}", b.num_descs);
    }
    let mut tris: Vec<bvh::Tri> = Vec::new();
    let mut left_out = b.num_descs.saturating_sub(geometries.len() as u32) as u64;
    for (i, g) in geometries.iter().enumerate() {
        if tris.len() >= MAX_TRIANGLES {
            geometry_left_out(i, g, "more triangles than one build of this emulator holds");
            left_out += 1;
            continue;
        }
        match triangles(i, g, mem) {
            Ok(mut t) => tris.append(&mut t),
            Err(why) => {
                geometry_left_out(i, g, why);
                left_out += 1;
            }
        }
    }
    let leaves = tris.len() as u64;
    Level { structure: bvh::build_tris(&tris), leaves, left_out }
}

/// A top level from `b`'s instances, each naming the bottom level this emulator built at its
/// address (`bvh::recorded`): the instance node carries that structure's root and its bounds. An
/// instance of a structure built elsewhere is left out, logged once and counted. The console's TAPU
/// pull-up is not modelled: its two bits are dropped from the flags byte (mask `0xC0`) and the
/// instances that ask for it are counted, which is the evidence for whether it is needed.
fn top_level(b: &rt_census::Build, mem: &dyn rt_census::Memory) -> Level {
    let (descs, unread) = rt_census::read_instances(b.descs, b.num_descs, b.layout, mem, MAX_BUILT_INSTANCES);
    if let Some((why, n)) = unread {
        crate::xlog_warn!("D3D12.X: bvh build: {n} of {} instances not read: {why}", b.num_descs);
    }
    let mut instances = Vec::with_capacity(descs.len());
    let (mut left_out, mut tapu) = (b.num_descs.saturating_sub(descs.len() as u32) as u64, 0u64);
    for d in &descs {
        if u32::from(d.flags) & rt_census::INSTANCE_TAPU != 0 {
            tapu += 1;
        }
        let Some(blas) = bvh::recorded(d.address) else {
            left_out += 1;
            continue;
        };
        instances.push(bvh::Instance {
            transform: d.transform,
            id: d.id,
            mask: d.mask,
            contribution: d.contribution,
            flags: d.flags & !(rt_census::INSTANCE_TAPU as u8),
            blas_address: d.address,
            blas_root: blas.root,
            blas_bounds: blas.bounds,
        });
    }
    if left_out > 0 {
        static N: AtomicUsize = AtomicUsize::new(0);
        stat(|s| s.instances_left_out += left_out);
        if N.fetch_add(1, Ordering::Relaxed) < 8 {
            let first = descs.iter().find(|d| bvh::recorded(d.address).is_none()).map_or(0, |d| d.address);
            crate::xlog_warn!("D3D12.X: bvh build: {left_out} of {} instances name a structure this emulator did not build (first: {first:#x}): left out of the top level", b.num_descs);
        }
    }
    if tapu > 0 {
        // the console's builder would pull the bottom level's first (0x40) or second (0xC0) level up
        // into the top level, one instance node per subtree; here the bits are dropped
        stat(|s| s.tapu += tapu);
        static N: AtomicUsize = AtomicUsize::new(0);
        if N.fetch_add(1, Ordering::Relaxed) < 8 {
            crate::xlog_warn!(
                "D3D12.X: bvh build: {tapu} of {} instances ask for a TAPU pull-up (instance flags 0x40/0xC0), which this emulator does not model: the bits are left out of the instance node",
                b.num_descs
            );
        }
    }
    let leaves = instances.len() as u64;
    Level { structure: bvh::build_top(&instances), leaves, left_out }
}

/// The destination's bytes, when the memory there really holds all of them: the title's shaders
/// read the nodes through that console address, and our structure must fit what is mapped.
///
/// It may not: the title sizes the destination from `GetRaytracingAccelerationStructurePrebuildInfo`,
/// which this tree only has as the PC's own method (forwarded), so the answer came from the PC
/// driver, not from the console builder's formula — it can be smaller than the console's nodes for
/// the same geometry need. A short extent is named once (needed against what the window holds),
/// counted, and nothing is built: never a partial structure over a title's neighbouring allocation.
unsafe fn destination(dest: u64, len: usize) -> Option<&'static mut [u8]> {
    let Some(u) = crate::gpu::uma::get() else {
        static N: AtomicUsize = AtomicUsize::new(0);
        stat(|s| s.refused += 1);
        if N.fetch_add(1, Ordering::Relaxed) < 4 {
            crate::xlog_warn!("D3D12.X: bvh build: a {len}-byte write at {dest:#x} with no unified memory at all: nothing written there");
        }
        return None;
    };
    let fits = len != 0 && u.in_committed_window(dest as usize, len) && crate::gpu::shader::readable(dest as usize, len);
    if !fits {
        let available = u.window_of(dest as usize).map_or(0, |k| {
            let (start, bytes) = u.window(k);
            (start + bytes).saturating_sub(dest as usize)
        });
        static N: AtomicUsize = AtomicUsize::new(0);
        stat(|s| s.refused += 1);
        if N.fetch_add(1, Ordering::Relaxed) < 4 {
            crate::xlog_warn!(
                "D3D12.X: bvh build: a {len}-byte write does not fit at {dest:#x}: {available} bytes are mapped there; nothing written (the title sized the buffer from the PC's prebuild answer – the console's prebuild query is not answered by this tree yet)"
            );
        }
        return None;
    }
    Some(std::slice::from_raw_parts_mut(dest as *mut u8, len))
}

/// Write `structure` into `out` (the destination's bytes) and record it at `address`: the length
/// must be whole nodes, and what is recorded is what a copy, an instance and a descriptor read.
fn place(address: u64, structure: &bvh::Bvh, top_level: bool, out: &mut [u8]) -> Option<bvh::Built> {
    let data = &structure.data;
    if out.len() < data.len() || data.len() % bvh::NODE_BYTES as usize != 0 {
        return None;
    }
    out[..data.len()].copy_from_slice(data);
    // an empty structure has no bounds to speak of: a zero box, whose instance node names no root
    // and so returns no hit
    let bounds = if structure.root == bvh::INVALID { ([0.0; 3], [0.0; 3]) } else { structure.bounds() };
    let built = bvh::Built { root: structure.root, bytes: data.len() as u64, bounds, top_level };
    bvh::record(address, built);
    Some(built)
}

/// Build `b`'s structure and write it at `b.dest`: `None` when nothing could be built (a type that
/// is not a console level, a destination outside unified memory).
unsafe fn build_structure(b: &rt_census::Build) -> Option<bvh::Built> {
    let level = match b.level {
        rt_census::TOP_LEVEL => top_level(b, &rt_census::Title),
        rt_census::BOTTOM_LEVEL => bottom_level(b, &rt_census::Title),
        other => {
            stat(|s| s.refused += 1);
            static N: AtomicUsize = AtomicUsize::new(0);
            if N.fetch_add(1, Ordering::Relaxed) < 4 {
                crate::xlog_warn!("D3D12.X: bvh build: a build of type {other} is not a level the console has (0 top level, 1 bottom level): nothing built");
            }
            return None;
        }
    };
    let out = destination(b.dest, level.structure.data.len())?;
    let built = place(b.dest, &level.structure, matches!(b.level, rt_census::TOP_LEVEL), out)?;
    note_built(b, &built, &level);
    Some(built)
}

/// A structure was built: count it, name the first of each level, and log the summary every 64th.
fn note_built(b: &rt_census::Build, built: &bvh::Built, level: &Level) {
    static FIRST_BOTTOM: AtomicBool = AtomicBool::new(false);
    static FIRST_TOP: AtomicBool = AtomicBool::new(false);
    stat(|s| {
        s.structures += 1;
        s.bytes += built.bytes;
        if built.top_level {
            s.top += 1;
            s.instances += level.leaves;
        } else {
            s.bottom += 1;
            s.triangles += level.leaves;
        }
    });
    let first = if built.top_level { !FIRST_TOP.swap(true, Ordering::Relaxed) } else { !FIRST_BOTTOM.swap(true, Ordering::Relaxed) };
    if first {
        let leaves = if built.top_level { format!("{} instances", level.leaves) } else { format!("{} triangles", level.leaves) };
        let left_out = if level.left_out > 0 { format!(", {} descriptors left out", level.left_out) } else { String::new() };
        crate::xlog_info!(
            "D3D12.X: bvh build: first {}: {leaves}{left_out}, {} bytes ({} nodes) at {:#x}, root node {}",
            if built.top_level { "top level" } else { "bottom level" },
            built.bytes,
            built.bytes / bvh::NODE_BYTES,
            b.dest,
            built.root
        );
    }
    let summary = stat(|s| (s.structures % 64 == 0).then(|| build_summary(s)));
    if let Some(line) = summary {
        crate::xlog_info!("{line}");
    }
}

// ---------------------------------------------------------------------------------------
// the overrides
// ---------------------------------------------------------------------------------------

unsafe extern "system" fn build(
    this: *mut c_void,
    desc: *const D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
    count: u32,
    infos: *const D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC,
) {
    let slot = std::mem::offset_of!(ID3D12GraphicsCommandList4_Vtbl, BuildRaytracingAccelerationStructure) / std::mem::size_of::<usize>();
    let (target, adopted) = super::real::original_or_native(this, slot);
    let f: BuildFn = std::mem::transmute(target);
    if !adopted {
        return f(this, desc, count, infos);
    }
    let api = !off() && build_api();
    let read = if rt_census::on() || api { read_call(desc, count, infos) } else { None };
    if let Some(b) = &read {
        rt_census::note_build(b);
    }
    if !off() {
        if api {
            // the structure is built here, so the build's own postbuild queries are answered from
            // what was written; a build that could not happen answers nothing
            if let Some(built) = read.as_ref().and_then(|b| build_structure(b)) {
                let writes: Vec<_> = postbuild_queries(count, infos).iter().flat_map(|&(ty, dest)| postbuild_writes(ty, dest, &[built.bytes])).collect();
                write_postbuild(this, &writes);
            }
            return;
        }
        return f(this, desc, count, infos);
    }
    skipped();
    if count == 0 || infos.is_null() {
        return;
    }
    let writes: Vec<_> = std::slice::from_raw_parts(infos, count as usize).iter().flat_map(|i| postbuild_writes(i.InfoType.0, i.DestBuffer, &[u64::from(STAND_IN_BYTES)])).collect();
    write_postbuild(this, &writes);
}

unsafe extern "system" fn emit_postbuild(this: *mut c_void, desc: *const D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC, sources: u32, src: *const u64) {
    let slot = std::mem::offset_of!(ID3D12GraphicsCommandList4_Vtbl, EmitRaytracingAccelerationStructurePostbuildInfo) / std::mem::size_of::<usize>();
    let (target, adopted) = super::real::original_or_native(this, slot);
    let f: EmitPostbuildFn = std::mem::transmute(target);
    if !adopted {
        return f(this, desc, sources, src);
    }
    let api = !off() && build_api();
    let addrs = if rt_census::on() || api { postbuild_sources(sources, src) } else { Vec::new() };
    if rt_census::on() {
        if let Some(d) = readable_struct(desc) {
            rt_census::note_postbuild(d.InfoType.0, d.DestBuffer, sources, &addrs[..addrs.len().min(8)]);
        }
    }
    if !off() {
        if api {
            let Some(d) = readable_struct(desc) else { return };
            // one size per structure named: a structure this emulator did not build answers the
            // stand-in size, and a sources array that is not readable leaves every size at it
            let sizes: Vec<u64> = (0..sources as usize).map(|k| addrs.get(k).and_then(|&a| bvh::recorded(a)).map_or(u64::from(STAND_IN_BYTES), |b| b.bytes)).collect();
            write_postbuild(this, &postbuild_writes(d.InfoType.0, d.DestBuffer, &sizes));
            return;
        }
        return f(this, desc, sources, src);
    }
    skipped();
    if let Some(d) = readable_struct(desc) {
        write_postbuild(this, &postbuild_writes(d.InfoType.0, d.DestBuffer, &vec![u64::from(STAND_IN_BYTES); sources as usize]));
    }
}

unsafe extern "system" fn copy(this: *mut c_void, dest: u64, src: u64, mode: i32) {
    let slot = std::mem::offset_of!(ID3D12GraphicsCommandList4_Vtbl, CopyRaytracingAccelerationStructure) / std::mem::size_of::<usize>();
    let (target, adopted) = super::real::original_or_native(this, slot);
    let f: CopyFn = std::mem::transmute(target);
    if !adopted {
        return f(this, dest, src, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE(mode));
    }
    let api = !off() && build_api();
    let recorded = bvh::recorded(src);
    if rt_census::on() || api {
        rt_census::note_copy(dest, src, mode, recorded.map(|r| r.bytes));
    }
    if !off() {
        if api {
            // clone (0) and compact (1) are a byte copy of the structure this emulator built; any
            // other mode (the tools' visualization, deserialization) is logged and forwarded
            if !matches!(mode, 0 | 1) {
                static N: AtomicUsize = AtomicUsize::new(0);
                if N.fetch_add(1, Ordering::Relaxed) < 4 {
                    crate::xlog_warn!("D3D12.X: bvh build: a copy of mode {mode} is neither clone (0) nor compact (1): logged and forwarded to the PC list");
                }
                return f(this, dest, src, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE(mode));
            }
            let Some(r) = recorded else {
                static N: AtomicUsize = AtomicUsize::new(0);
                if N.fetch_add(1, Ordering::Relaxed) < 4 {
                    crate::xlog_warn!("D3D12.X: bvh build: a copy of the structure at {src:#x} (mode {mode}) which this emulator did not build: nothing copied");
                }
                return;
            };
            let len = r.bytes as usize;
            let Some(out) = destination(dest, len) else { return };
            if !crate::gpu::shader::readable(src as usize, len) {
                return;
            }
            // both are console addresses in unified memory: the copy is a memmove of the nodes, and
            // what this emulator writes is already the compacted form
            std::ptr::copy(src as *const u8, out.as_mut_ptr(), len);
            bvh::record(dest, r);
            return;
        }
        return f(this, dest, src, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE(mode));
    }
    skipped();
}

unsafe extern "system" fn dispatch_rays(_this: *mut c_void, _desc: *const D3D12_DISPATCH_RAYS_DESC) {
    skipped();
}

unsafe extern "system" fn set_state_object(_this: *mut c_void, _state: *mut c_void) {
    skipped();
}

/// The three acceleration-structure calls are replaced whether ray tracing is off or on: off, the
/// override skips them (as it always has); on, it logs the census and then either calls the entry it
/// replaced or (with `XCL_BVH_BUILD=api`) builds the structure itself. DispatchRays and
/// SetPipelineState1 stay replaced only while ray tracing is off.
pub(super) fn list_overrides(v: &mut Vec<(&'static str, usize)>) {
    v.extend_from_slice(&[
        ("BuildRaytracingAccelerationStructure", build as usize),
        ("EmitRaytracingAccelerationStructurePostbuildInfo", emit_postbuild as usize),
        ("CopyRaytracingAccelerationStructure", copy as usize),
    ]);
    if off() {
        v.extend_from_slice(&[("DispatchRays", dispatch_rays as usize), ("SetPipelineState1", set_state_object as usize)]);
    }
}

/// `CreateStateObject` while ray tracing is off: refused, nothing made.
pub(super) unsafe extern "system" fn create_state_object(_this: *mut c_void, _desc: usize, _riid: *const windows::core::GUID, ppv: *mut *mut c_void) -> windows::core::HRESULT {
    if !ppv.is_null() {
        *ppv = std::ptr::null_mut();
    }
    static N: AtomicUsize = AtomicUsize::new(0);
    if N.fetch_add(1, Ordering::Relaxed) == 0 {
        crate::xlog_info!("D3D12.X: ray tracing off: CreateStateObject refused (E_NOTIMPL)");
    }
    windows::core::HRESULT(0x8000_4001u32 as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn postbuild_queries_answer_a_structure_s_own_size() {
        let empty = u64::from(STAND_IN_BYTES);
        let compacted = rt_census::POSTBUILD_COMPACTED_SIZE;
        assert_eq!(postbuild_writes(compacted, 0x1000, &[empty]), [(0x1000, 256), (0x1004, 0)]);
        assert_eq!(postbuild_writes(compacted, 0x1000, &[empty, empty]), [(0x1000, 256), (0x1004, 0), (0x1008, 256), (0x100c, 0)]);
        assert_eq!(postbuild_writes(rt_census::POSTBUILD_CURRENT_SIZE, 0x40, &[empty]), [(0x40, 256), (0x44, 0)]);
        // serialization: the structure plus a header, no bottom-level pointers
        assert_eq!(
            postbuild_writes(rt_census::POSTBUILD_SERIALIZATION, 0x2000, &[empty, 0x1000]),
            [(0x2000, 256 + 256), (0x2004, 0), (0x2008, 0), (0x200c, 0), (0x2010, 0x1000 + 256), (0x2014, 0), (0x2018, 0), (0x201c, 0)]
        );
        // a structure past 4 GiB splits across the two dwords
        assert_eq!(postbuild_writes(compacted, 0x1000, &[0x1_0000_0100]), [(0x1000, 0x100), (0x1004, 1)]);
        assert!(postbuild_writes(99, 0x2000, &[empty]).is_empty());
        assert!(postbuild_writes(compacted, 0x2000, &[]).is_empty());
    }

    /// A synthetic bottom level at 0x1000: two geometry descs (0 at 0x1000, 1 at 0x1038), room for a
    /// 3×4 transform at 0x1070, two triangles of 32-bit indices at 0x10b0 and four 12-byte vertices
    /// at 0x10d0.
    fn triangle_memory() -> (Vec<u8>, D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC) {
        let mut bytes = vec![0u8; 0x120];
        let put = |b: &mut Vec<u8>, at: usize, v: u64, n: usize| b[at..at + n].copy_from_slice(&v.to_le_bytes()[..n]);
        // D3D12_RAYTRACING_GEOMETRY_DESC: triangles, opaque, R32_UINT indices, R32G32B32_FLOAT vertices
        put(&mut bytes, 0, 0, 4);
        put(&mut bytes, 4, 1, 4);
        put(&mut bytes, 16, 42, 4);
        put(&mut bytes, 20, 6, 4);
        put(&mut bytes, 24, 6, 4);
        put(&mut bytes, 28, 4, 4);
        put(&mut bytes, 32, 0x10b0, 8);
        put(&mut bytes, 40, 0x10d0, 8);
        put(&mut bytes, 48, 12, 8);
        let (mut i, mut v) = (0xb0, 0xd0);
        for index in [0u32, 1, 2, 1, 3, 2] {
            put(&mut bytes, i, u64::from(index), 4);
            i += 4;
        }
        for vertex in [[0.0f32, 0.0, 8.0], [4.0, 0.0, 8.0], [0.0, 4.0, 8.0], [4.0, 4.0, 8.0]] {
            for x in vertex {
                put(&mut bytes, v, u64::from(x.to_bits()), 4);
                v += 4;
            }
        }
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: 0x1_0000,
            Inputs: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE(rt_census::BOTTOM_LEVEL),
                Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(0x4),
                NumDescs: 1,
                DescsLayout: D3D12_ELEMENTS_LAYOUT(rt_census::LAYOUT_ARRAY),
                Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: 0x1000 as *const _ },
            },
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: 0x1_1000,
        };
        (bytes, desc)
    }

    fn word_at(data: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
    }

    /// The console's triangle nodes, as `gpu::bvh` documents them: box32 at byte 256 (node id 37),
    /// its children (offset / 64) << 3 | type, the header's root at 0x30, `@48` geometry << 8 | 1,
    /// `@52` the primitive, `@60` & 0xFF the no-rotation opaque byte.
    #[test]
    fn a_triangle_geometry_builds_the_console_s_nodes() {
        let (bytes, desc) = triangle_memory();
        let mem = rt_census::Bytes { base: 0x1000, bytes };
        let b = rt_census::read_build(&desc, &[], &mem);
        let level = bottom_level(&b, &mem);
        assert_eq!((level.leaves, level.left_out), (2, 0));
        assert_eq!(level.structure.data.len(), 256 + 128 + 2 * 64, "header, one box node, two triangle nodes");
        let mut out = vec![0u8; level.structure.data.len()];
        let built = place(0x1_0000, &level.structure, false, &mut out).expect("placed");
        assert_eq!(built.root, 37, "the box32 node at 256: (256 / 8) | 5");
        assert_eq!(word_at(&out, 0x30), 37, "the header's root at 0x30");
        // node 0 is the box32 at byte 256: its type is in the root id, its four child ids at 256,
        // then per child min and max xyz
        assert_eq!((built.root & !7) << 3, 256, "the root node's byte offset");
        assert_eq!(built.root & 7, bvh::BOX32);
        assert_eq!(word_at(&out, 256), (384 / 64) << 3 | 0, "child 0 is the first triangle node");
        assert_eq!(word_at(&out, 260), (448 / 64) << 3 | 0, "child 1 is the second");
        assert_eq!([word_at(&out, 264), word_at(&out, 268)], [bvh::INVALID; 2]);
        let f = |at: usize| f32::from_bits(word_at(&out, at));
        assert_eq!([f(272), f(276), f(280), f(284), f(288), f(292)], [0.0, 0.0, 8.0, 4.0, 4.0, 8.0], "the box holds both triangles");
        for (node, primitive) in [(384, 0), (448, 1)] {
            assert_eq!(word_at(&out, node + 48), 0 << 8 | 1, "geometry 0, single, opaque");
            assert_eq!(word_at(&out, node + 52), primitive);
            assert_eq!(word_at(&out, node + 60) & 0xFF, 0x89, "no rotation, opaque");
        }
        assert_eq!(bvh::nodes_at(0x1_0000), Some(8), "512 bytes / 64");
    }

    /// Procedural AABB geometry is left out of the bottom level (the console's AABB geometry node is
    /// not built here) and a geometry's 3×4 transform is applied to its vertices, row-major object to
    /// world (`D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC::Transform3x4`).
    #[test]
    fn a_procedural_geometry_is_left_out_and_a_transform_moves_the_vertices() {
        let (mut bytes, mut desc) = triangle_memory();
        // the triangle geometry's transform at 0x1070: z + 2
        for (k, x) in [1.0f32, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.0].into_iter().enumerate() {
            bytes[0x70 + 4 * k..0x74 + 4 * k].copy_from_slice(&x.to_le_bytes());
        }
        bytes[8..16].copy_from_slice(&0x1070u64.to_le_bytes());
        // the second geometry, at 0x1038: procedural AABBs, 8 boxes of stride 24 at 0x1080
        bytes[0x38..0x3c].copy_from_slice(&(rt_census::GEOMETRY_AABBS as u32).to_le_bytes());
        bytes[0x40..0x48].copy_from_slice(&8u64.to_le_bytes());
        bytes[0x48..0x50].copy_from_slice(&0x1080u64.to_le_bytes());
        bytes[0x50..0x58].copy_from_slice(&24u64.to_le_bytes());
        desc.Inputs.NumDescs = 2;
        let mem = rt_census::Bytes { base: 0x1000, bytes };
        let b = rt_census::read_build(&desc, &[], &mem);
        let level = bottom_level(&b, &mem);
        assert_eq!((level.leaves, level.left_out), (2, 1), "the AABB geometry is left out, the triangles are not");
        let mut out = vec![0u8; level.structure.data.len()];
        place(0x3_0000, &level.structure, false, &mut out).expect("placed");
        let f = |at: usize| f32::from_bits(word_at(&out, at));
        assert_eq!([f(272), f(276), f(280), f(284), f(288), f(292)], [0.0, 0.0, 10.0, 4.0, 4.0, 10.0], "every vertex moved by the geometry's transform");
    }

    /// A synthetic top level over the bottom level above (instance 0) and an address nothing was
    /// built at (instance 1): instance 0's node carries the title's id, mask, contribution, flags
    /// (TAPU masked out) and the bottom level's root and address (the instance node of GDK 261000,
    /// XDXRStandaloneTraverse*.hlsli: @48 id | mask, @52 contribution | flags, @56 root, @60
    /// address >> 8).
    #[test]
    fn a_top_level_builds_the_instances_of_the_structures_it_built() {
        let (bytes, desc) = triangle_memory();
        let mem = rt_census::Bytes { base: 0x1000, bytes };
        let b = rt_census::read_build(&desc, &[], &mem);
        let level = bottom_level(&b, &mem);
        let mut blas_out = vec![0u8; level.structure.data.len()];
        let blas = place(0x1_0000, &level.structure, false, &mut blas_out).expect("the bottom level");
        assert_eq!(blas.bounds, ([0.0, 0.0, 8.0], [4.0, 4.0, 8.0]));

        let mut instance_bytes = vec![0u8; 2 * rt_census::INSTANCE_DESC_BYTES];
        let put = |b: &mut Vec<u8>, at: usize, v: u64, n: usize| b[at..at + n].copy_from_slice(&v.to_le_bytes()[..n]);
        for (k, (address, flags)) in [(0x1_0000u64, 0x41u32), (0x9_9999, 0)].into_iter().enumerate() {
            let at = k * rt_census::INSTANCE_DESC_BYTES;
            for (w, row) in [[1.0f32, 0.0, 0.0, 10.0], [0.0, 1.0, 0.0, 20.0], [0.0, 0.0, 1.0, 30.0]].into_iter().enumerate() {
                for (c, x) in row.into_iter().enumerate() {
                    put(&mut instance_bytes, at + 16 * w + 4 * c, u64::from(x.to_bits()), 4);
                }
            }
            put(&mut instance_bytes, at + 48, 0xE5 << 24 | 0x123456, 4);
            put(&mut instance_bytes, at + 52, u64::from(flags) << 24 | 0xABCDEF, 4);
            put(&mut instance_bytes, at + 56, address, 8);
        }
        let top = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: 0x2_0000,
            Inputs: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE(rt_census::TOP_LEVEL),
                Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(0x2),
                NumDescs: 2,
                DescsLayout: D3D12_ELEMENTS_LAYOUT(rt_census::LAYOUT_ARRAY),
                Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { InstanceDescs: 0x2000 },
            },
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: 0x2_1000,
        };
        let mem = rt_census::Bytes { base: 0x2000, bytes: instance_bytes };
        let b = rt_census::read_build(&top, &[], &mem);
        let level = top_level(&b, &mem);
        assert_eq!((level.leaves, level.left_out), (1, 1), "the second instance names a structure nothing was built at");
        assert_eq!(level.structure.data.len(), 256 + 128 + 128);
        let mut out = vec![0u8; level.structure.data.len()];
        let built = place(0x2_0000, &level.structure, true, &mut out).expect("placed");
        assert_eq!((built.root, built.top_level), (37, true));
        let node = 384;
        assert_eq!(word_at(&out, node + 48), 0xE512_3456, "instance id 24 bits | mask << 24");
        assert_eq!(word_at(&out, node + 52), 0x01AB_CDEF, "contribution 24 bits | flags << 24, TAPU 0x40 masked out");
        assert_eq!(word_at(&out, node + 56), 0x8000_0000 | blas.root, "the bottom level's root, transform a pure translation");
        assert_eq!(word_at(&out, node + 60), (0x1_0000u64 >> 8) as u32, "the bottom level's address >> 8");
        let w2o: Vec<f32> = (0..12).map(|k| f32::from_bits(word_at(&out, node + 64 + 4 * k))).collect();
        assert_eq!(w2o, [-10.0, -20.0, -30.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
        assert_eq!(bvh::nodes_at(0x2_0000), Some(8));
        // the box around the instance: the bottom level's bounds moved by the instance
        let f = |at: usize| f32::from_bits(word_at(&out, at));
        assert_eq!([f(272), f(276), f(280), f(284), f(288), f(292)], [10.0, 20.0, 38.0, 14.0, 24.0, 38.0]);
    }

    #[test]
    fn a_bvh_intersection_in_native_code_is_a_traversal() {
        use crate::gpu::recomp::code_traces_rays;
        use crate::gpu::rdna2::encode;
        let mimg = |op: &str| encode(op, "ENC_MIMG", &[("VDATA", 100), ("VADDR", 12), ("SRSRC", 2), ("DMASK", 15)], None).unwrap();
        let end = encode("S_ENDPGM", "ENC_SOPP", &[], None).unwrap();
        for op in ["IMAGE_BVH_INTERSECT_RAY", "IMAGE_BVH64_INTERSECT_RAY"] {
            assert!(code_traces_rays(&[mimg(op), end.clone()].concat()), "{op}");
        }
        assert!(!code_traces_rays(&[mimg("IMAGE_SAMPLE"), end.clone()].concat()));
        assert!(!code_traces_rays(&end));
        assert_eq!(classify(b"CS_Tree_BatchCull_c47eb2b0_Wrapped"), None);
    }

    #[test]
    fn with_every_ray_a_miss_no_traversal_or_ray_pass_is_left_out() {
        let traversal: &[u8] = b"CS_Tree_BatchCull_c47eb2b0_Wrapped";
        assert_eq!(classify_as(true, traversal, false, false).map(|c| c.0), Some(TRAVERSAL));
        assert_eq!(classify_as(true, traversal, true, false), None);
        assert_eq!(classify_as(true, traversal, true, true), None);
        assert_eq!(classify_gated(b"CS_RaytracingResolve_0", true), None);
        assert_eq!(classify_gated(b"CS_Tree_BatchCull_c47eb2b0_Wrapped", true), None);
        assert_eq!(classify_gated(b"CS_Tree_BatchCull_c47eb2b0_Wrapped", false), None);
    }

    #[test]
    fn the_probes_gate_is_its_own_value() {
        for probes in [Some("probes"), Some(" PROBES "), Some("Probes")] {
            assert!(gate_is_probes(probes), "{probes:?}");
        }
        for other in [None, Some(""), Some("miss"), Some("hold"), Some("probe"), Some("0")] {
            assert!(!gate_is_probes(other), "{other:?}");
        }
        assert_eq!(classify_as(false, b"CS_ScreenProbes_ActivateRays_d60186e6_Wrapped", true, false), None);
        assert_eq!(classify_as(false, b"CS_ScreenProbes_TemporalResolve_0", true, true), None);
    }

    #[test]
    fn the_probes_fallback_yields_to_ambient_and_an_explicit_gate() {
        let select = |gate, skip, switch, ambient, fallback| {
            gate_probes_as(gate, fallback, || ambient_default(gate, skip, switch, ambient))
        };
        assert!(!select(None, None, None, false, None));
        assert!(select(None, None, None, true, Some(" PROBES ")));
        assert!(select(None, None, Some("1"), false, Some("probes")));
        assert!(!select(None, None, Some("1"), true, Some("probes")));
        assert!(select(None, Some("1"), Some("1"), true, Some("probes")));
        assert!(!select(None, None, None, false, Some("miss")));
        for gate in [Some("miss"), Some("hold"), Some("")] {
            assert!(!select(gate, None, Some("1"), true, Some("probes")));
        }
        assert!(select(Some("probes"), None, Some("1"), true, Some("miss")));
        assert!(gate_probes_as(Some("probes"), None, || panic!("explicit gate must win")));
    }

    #[test]
    fn the_builder_switch_is_its_own_value() {
        for on in [None, Some(""), Some("1"), Some("on")] {
            assert!(builder_is_on(on), "{on:?}");
        }
        for off in [Some("0"), Some(" 0 ")] {
            assert!(!builder_is_on(off), "{off:?}");
        }
        assert!(BUILDER_STAGE_SWITCH.starts_with("XCL_RT_BUILDER=0: "), "the reason names the switch that caused it");
    }

    #[test]
    fn the_ambient_default_takes_the_miss_gate_with_the_ray_passes_kept() {
        assert!(ambient_default(None, None, Some("1"), true), "the switch at 1, both switches unset, the stand-in on");
        assert!(ambient_default(None, None, Some(" 1 "), true), "the switch's value is trimmed");
        assert!(!gate_is_probes(None), "the gate it takes is \"miss\"");
        for (gate, skip, switch, ambient) in [
            (None, None, Some("1"), false),
            (None, None, None, true),
            (None, None, Some(""), true),
            (None, None, Some("0"), true),
            (None, None, Some(" yes "), true),
            (Some("probes"), None, Some("1"), true),
            (Some("hold"), None, Some("1"), true),
            (Some("miss"), None, Some("1"), true),
            (None, Some("1"), Some("1"), true),
            (None, Some("0"), Some("1"), true),
        ] {
            assert!(!ambient_default(gate, skip, switch, ambient), "{gate:?} {skip:?} {switch:?} {ambient}");
        }
    }

    #[test]
    fn the_builder_is_left_out_whole_and_only_compute_pipelines_are_judged() {
        let other: &[u8] = b"CS_Tree_BatchCull";
        assert_eq!(left_out(false, true, [other].into_iter()), None);
        assert_eq!(left_out(true, true, [other].into_iter()).is_some(), off(), "every stage, whatever its shader");
        assert_eq!(left_out(true, false, [other].into_iter()), None);
        assert!(!building_builder());
        assert!(creating_builder(true, building_builder));
        assert!(!creating_builder(false, building_builder));
        assert!(!building_builder());
    }

    #[test]
    fn ffx_fsr4_pipelines_are_not_classified_as_ray_tracing() {
        use std::sync::{atomic::AtomicBool, Arc};
        let fsr4: &[u8] = b"\x00FFX_FSR4_PASS_0\x00FFX_FSR4_RCAS_PASS\x00FFX_FSR4_SPD_AUTOEXPOSURE_PASS\x00";
        assert_eq!(classify(fsr4), None);
        assert_eq!(left_out(true, false, [fsr4].into_iter()), None);
        let dll = vec![0u8; 0x1000];
        let base = dll.as_ptr() as usize;
        crate::modules::register_mapped(Arc::new(crate::modules::MappedModule {
            name: BUILDER_DLL.into(), path: BUILDER_DLL.into(), base, size: dll.len(), entry_rva: 0, is_dll: true,
            exports: Default::default(), tls_callbacks: Mutex::new(Vec::new()), no_thread_calls: AtomicBool::new(false),
            initialized: AtomicBool::new(true), stack_reserve: 0,
        }));
        let desc = |cs: usize, len: usize| [0usize, cs, len, 0, 0, 0, 0];
        let (stage, other) = (desc(base + 0x100, 0x40), desc(fsr4.as_ptr() as usize, fsr4.len()));
        let (stage_is, other_is) = unsafe { (builder_desc(stage.as_ptr().cast()), builder_desc(other.as_ptr().cast())) };
        crate::modules::unregister_mapped(base);
        assert!(stage_is, "a CS in the builder DLL's image is a builder stage");
        assert!(!other_is, "any other CS is not, whichever slot made it");
        assert!(!unsafe { builder_desc(std::ptr::null()) });
    }

    /// `XCL_RT_DUMP=<shader dump dir>`: every compute shader of a dump through the classifiers,
    /// the title's ray passes included; what would be left out is listed.
    #[test]
    #[ignore]
    fn rt_dump() {
        let dir = std::env::var("XCL_RT_DUMP").expect("XCL_RT_DUMP");
        let (mut n, mut out) = (0, Vec::new());
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_suffix("_cs.bin") else { continue };
            let blob = std::fs::read(e.path()).unwrap();
            n += 1;
            let pass = super::super::title_gta6::ray_pass(&blob).map(|p| String::from_utf8_lossy(p).into_owned());
            if traces_rays(&blob) || pass.is_some() {
                out.push(format!("{id} traversal {} pass {}", traces_rays(&blob), pass.unwrap_or_default()));
            }
        }
        out.sort();
        println!("rt_dump: {n} compute shaders, {} left out\n{}", out.len(), out.join("\n"));
    }
}
