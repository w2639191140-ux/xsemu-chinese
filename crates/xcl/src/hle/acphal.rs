//! The console's audio processor (`acphal.dll`, `xapu.dll`): memory the audio hardware
//! addresses, the processor's command / message channel, SHAPE contexts and the decoder queue.
//!
//! The processor answers as hardware with little to do: commands are acknowledged, audio frames
//! tick (one every 128 samples at 48 kHz), SHAPE context arrays exist. A title's audio engine then
//! starts and runs (XDefiant: `ApuCreateHeap` failing made it drop its whole audio setup), and
//! nothing waits forever on the processor. The SHAPE mixer is not run.
//!
//! What runs is the decoder (xapu): Opus packets a title sends are decoded (`hle::opus`: Windows'
//! Media Foundation decoder, or libopus where Windows has none – without either the decoder answers
//! silence, logged once) and the PCM is written into the title's output buffer. Nothing is played
//! from here: the title reads that output back itself, mixes it and plays its own mix through a
//! system audio endpoint (Windows Spatial Audio), as a listening test showed – with the decoder's
//! PCM played on a voice of XCL's own as well, the sound came out twice. So XCL only has to decode
//! into the buffer. The SHAPE mixer is not run. `XCL_TRACE_APU=1` logs what a title sends (acphal
//! commands, xapu commands with their structures and the start of the Opus input, the caller in the
//! title, the rate per kind of command).
//!
//! # The decoder's commands as a retail game sends them (observed with `XCL_TRACE_APU=1`)
//!
//! Every command starts with the 24-byte `XApuCommand` (`kind`, `stream`, `sequence`, `options`,
//! `context` u64); the title builds it on its stack and sets only the fields it uses (`kind` and
//! `stream`, the others are left as they were – `sequence`, `options`, `context` mean nothing to it),
//! then calls `XApuEnqueueCommand(handle, &command, &count)` and polls `XApuDequeueResult`.
//! The game drives stream 0 only (so far) and is on one thread.
//!
//! * kind 1, Activate: `u32 channels` at +24 (1: mono, 2: stereo), the output rate 48000 at +56 (the
//!   decoder is 48 kHz). Starts a stream.
//! * kind 3, Process: one Opus packet (RFC 6716, no length prefix, no container: 80 / 160 B mono
//!   CELT full band 20 ms, TOC 0xF8; 320 B stereo, TOC 0xFC) in `input` / `input_bytes`; `frames` = 960
//!   (one packet), `first_frame` = 312 on the first command of a stream (the Opus pre-skip: decoded
//!   frames to leave out), 0 after; the output is `frames × channels` float32 at `output`
//!   (3 840 B mono). The input and output buffers are the same two for every command of the stream
//!   (a ring the title refills); `ramp` is 0, the f32 "pitch" field holds 48000.0. A command every ~20 ms
//!   once the title's own prefetch (a burst of ~20 commands, 4–6 ms apart) is done.
//! * kind 2, Deactivate: nothing after the header (the 40 bytes behind are the title's stack); the
//!   title sends it when it releases the stream (`kind`, `stream`, sequence 0), then frees the
//!   stream's slot. Activate / Deactivate alternate with no Process in between for short sounds.
//! * results: `state` bits 0 (output ready) and 1 (more input wanted), `frames` / `output_bytes`
//!   the frames written (those after `first_frame`), `input` / `input_bytes` as sent.
//! * acphal: one command (`type` 2, id 0xF0F0F0F0, no data) right after `Connect`, nothing after
//!   it during menus / sound (the SHAPE contexts are written in APU memory, not through commands);
//!   the DSP (chad) gets nothing.
//! * APU memory: `ApuCreateHeap`, then `ApuAlloc` of 0x5780 (align 0x100), 0x222E00 (align 0x800,
//!   flags 2) and 0x1913AFA0 (align 0x800, flags 1); `ApuMapVirtualAddress` is not called.
//!
//! Interfaces as titles call them (observed on retail titles; another project's notes on
//! the same titles agree): `ApuAlloc(&va, &apu, size, alignment, flags)`,
//! `ApuMapVirtualAddress(va) -> apu`, `ApuMapApuAddress(apu) -> va`,
//! `AcpHalCreate(&hal)` – an object whose vtable is Connect(commands, messages), Disconnect,
//! SubmitCommand(type, id, frame, data, size), PopMessage(&message) -> BOOL,
//! GetNumMessages, Release; messages {u32 type, u32, u64 value, u64 id}: 2 audio frame,
//! 0x10 command done (id), 0x80 disconnected. `chad.dll` (XDsp, the processor's DSP) connects
//! and takes commands that do nothing: a retail game stops at a breakpoint when it cannot connect
//! (XDefiant took E_NOTIMPL, the stub database's answer before).
//! `XDspConnectWithMaximumStreamLimit(a, b, c, max streams, flags, &handle)`,
//! `XDspActivate(handle, …)`, `XDspSubmitCommand(handle, …)`, `XDspDeactivate`, `XDspDisconnect`.
//!
//! # What the GDK says these calls are (GDK 261000, `mf_x\xdspaudio.h`, `mf_x\xapu.h`)
//!
//! The three libraries are one family on one facility (0xAC8): `acphal.dll` exports the ten
//! `AcpHal*` / `Apu*` calls, `xapu.dll` the six `XApu*` calls and `chad.dll` the seven `XDsp*`
//! calls (`xbox\lib\x64\{acphal,xapu,chad}.lib`). The DSP half used to be answered without ever
//! filling the caller's pointers: `XDspActivate` returns a status block *and* a stream handle
//! through `_Outptr_` parameters, `XDspSubmitCommand` returns the stream's command sequence, and
//! `XDspDeactivate` / `XDspDisconnect` take the handle alone. The decoder half owns a command
//! state machine (Activate, Deactivate, Process, Notify, Reset with the Flush and Decoder
//! options), a per-stream command queue of 1..16 entries, and the header's nine `XAPU_E_*`
//! command answers.
//!
//! The pointer writes and the two missing `chad.dll` exports are corrections and are always on.
//! Everything that changes what a working title sees sits behind a switch that is off by default,
//! so the observed path is the path of the build before them:
//!
//! * `XCL_APU_COMMAND_STATE=1` – the documented decoder command state machine: Reset and Notify
//!   answered as such, Flush releasing a partial output block, the queue bound answering
//!   `XAPU_E_QUEUE_FULL`, the twelve `XAPU_E_*` answers in their documented cases and the residual
//!   report (`MoreOutputAvailable`, `stateData[0]`) for the convert process types. It also writes
//!   the ACP command's completion word, which is how a title learns a command finished.
//! * `XCL_APU_TOTAL_COUNTS=1` – the session totals in `XApuEnqueueCommand`'s and
//!   `XApuGetResultCount`'s out-parameter (the header's "will not go back to zero" counters)
//!   instead of the queue depth.
//! * `XCL_APU_DSP_LIMITS=1` – the DSP's documented rejections: a channel count other than 1 or 2,
//!   a stream beyond the client's limit, an impulse response on a Fourier transform, a
//!   disconnect with streams still active, and buffers outside the registered base buffer.

#![allow(non_snake_case)]

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::hle::{opus, xaudio2};
use crate::util::{HRESULT, S_OK};

const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const E_UNEXPECTED: HRESULT = 0x8000_FFFF_u32 as i32;

// ---------------------------------------------------------------------------------------
// the GDK's answers for this family (GDK 261000, mf_x\xapu.h:16-28, mf_x\xdspaudio.h:13-20)
// ---------------------------------------------------------------------------------------

/// the decoder's command queue holds `maxQueuedCommandsPerStream` commands under processing
/// (xapu.h:330), a per-stream value of 1..16 (xapu.h:103)
const XAPU_E_QUEUE_FULL: HRESULT = 0x8AC8_1000_u32 as i32;
/// `XApuDequeueResult` has no result waiting; `XApuDisconnect` still had results pending
const XAPU_E_PENDING_RESULTS: HRESULT = 0x8AC8_1001_u32 as i32;
/// the command type is `XApuCommandType::None` or not one of the five the header defines
const XAPU_E_INVALID_COMMAND: HRESULT = 0x8AC8_1002_u32 as i32;
/// the command's `streamIndex` is outside `0..maxStreamCount` (xapu.h:107-109)
const XAPU_E_INVALID_STREAM_INDEX: HRESULT = 0x8AC8_1003_u32 as i32;
/// the device has no streams left to hand this client
const XAPU_E_NO_DEVICE_RESOURCES: HRESULT = 0x8AC8_1004_u32 as i32;
/// Activate on a stream that is already active
const XAPU_E_ALREADY_ACTIVE: HRESULT = 0x8AC8_1005_u32 as i32;
/// a command's output buffer cannot hold the frames the processing must release
const XAPU_E_BUFFER_TOO_SMALL: HRESULT = 0x8AC8_1006_u32 as i32;
/// the stream has no decoder to run the command with
const XAPU_E_PROCESSING_ERROR: HRESULT = 0x8AC8_1007_u32 as i32;
/// the input is not a packet the Opus decoder accepts
const XAPU_E_BAD_OPUS_PACKET: HRESULT = 0x8AC8_1008_u32 as i32;

/// `XDspActivate` beyond the client's `maximumStreamCount` (xdspaudio.h:159-160)
const XDSP_E_NO_DEVICE_RESOURCES: HRESULT = 0x8AC8_10A2_u32 as i32;
const XDSP_E_DEVICE_FATAL_ERROR: HRESULT = 0x8AC8_10A3_u32 as i32;
/// `XDspDisconnect` with streams still activated (xdspaudio.h:183)
const XDSP_E_NOT_ALL_HANDLES_DEACTIVATED: HRESULT = 0x8AC8_10A4_u32 as i32;
/// the activation's impulse response does not fit the aggregate a connect registered
const XDSP_E_MAX_AGGREGATE_IMPULSE_RESPONSE_EXCEEDED: HRESULT = 0x8AC8_10A6_u32 as i32;
/// a Fourier transform activation carried an impulse response
const XDSP_E_INVALID_IMPULSE_RESPONSE_LENGTH: HRESULT = 0x8AC8_10A7_u32 as i32;
// The DSP's other four answers have no case in this model: a command never waits behind a server
// (XDSP_E_QUEUE_FULL 0x8AC8_10A0, XDSP_E_PENDING_RESULTS 0x8AC8_10A1), the server never fails
// (XDSP_E_DEVICE_FATAL_ERROR 0x8AC8_10A3) and one process is one client
// (XDSP_E_MAX_CLIENTS_EXCEEDED 0x8AC8_10A5). The decoder's three device answers are the same:
// XAPU_E_DEVICE_FAULT 0x8AC8_1050, XAPU_E_DEVICE_TIMEOUT 0x8AC8_1051 and
// XAPU_E_DEVICE_FATAL_ERROR 0x8AC8_1052 describe a hardware server this model does not have.

// the five command types and the three option bits (xapu.h:43-69)
const XAPU_ACTIVATE: u32 = 1;
const XAPU_DEACTIVATE: u32 = 2;
const XAPU_PROCESS: u32 = 3;
const XAPU_NOTIFY: u32 = 4;
const XAPU_RESET: u32 = 5;
const XAPU_OPTION_SIGNAL_ON_COMPLETION: u32 = 1;
const XAPU_OPTION_FLUSH: u32 = 2;
const XAPU_OPTION_DECODER: u32 = 4;

// the result's state flags (xapu.h:73-80)
const XAPU_STATE_OUTPUT_READY: u32 = 1;
const XAPU_STATE_NEED_MORE_INPUT: u32 = 2;
const XAPU_STATE_MORE_OUTPUT_AVAILABLE: u32 = 4;

// the connect's process types (xapu.h:35-40)
const XAPU_DECODE_OPUS: u32 = 1;
const XAPU_DECODE_CONVERT_OPUS: u32 = 2;
const XAPU_CONVERT_PCM: u32 = 3;

/// the streams one decoder device hands out to its clients. The header gives no number; this is
/// the model `XApuGetUtilization` already answered, made load-bearing for `XAPU_E_NO_DEVICE_RESOURCES`
const XAPU_DEVICE_STREAMS: u32 = 256;
/// streams handed out by live connections, released by `XApuDisconnect`
static XAPU_STREAMS_IN_USE: Mutex<u32> = Mutex::new(0);

const AUDIO_FRAMES_PER_SECOND: u128 = 48_000 / 128;
const MAX_CATCHUP_FRAMES: u128 = 8;

// ---------------------------------------------------------------------------------------
// the documented behaviour that changes what a working title sees is off until asked for
// ---------------------------------------------------------------------------------------

/// Which parts of the GDK contract are answered. All off by default: the sampled path stays the
/// path of the build before them, and a run A/Bs one at a time with the switches below.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Policy {
    /// `XCL_APU_COMMAND_STATE=1`: Reset / Notify / Flush, the queue bound, the nine `XAPU_E_*`
    /// answers, the residual report and the ACP command's completion word
    command_state: bool,
    /// `XCL_APU_TOTAL_COUNTS=1`: session totals in the two count out-parameters
    total_counts: bool,
    /// `XCL_APU_DSP_LIMITS=1`: the DSP's documented rejections
    dsp_limits: bool,
}

impl Policy {
    /// what the switches say, read once (a run cannot change them under the process)
    fn from_env() -> Self {
        static P: std::sync::OnceLock<Policy> = std::sync::OnceLock::new();
        *P.get_or_init(|| {
            let on = |name: &str| std::env::var(name).is_ok_and(|v| v.trim() == "1");
            let p = Policy {
                command_state: on("XCL_APU_COMMAND_STATE"),
                total_counts: on("XCL_APU_TOTAL_COUNTS"),
                dsp_limits: on("XCL_APU_DSP_LIMITS"),
            };
            crate::xlog_info!(
                "acphal: GDK contract switches – command state {}, total counts {}, DSP limits {}",
                if p.command_state { "on" } else { "off" },
                if p.total_counts { "on" } else { "off" },
                if p.dsp_limits { "on" } else { "off" }
            );
            p
        })
    }

    /// everything the GDK documents (tests drive this path directly)
    #[cfg(test)]
    const DOCUMENTED: Policy = Policy { command_state: true, total_counts: true, dsp_limits: true };
    /// the observed path (tests of it run through the exported functions, which read the env)
    #[cfg(test)]
    const OBSERVED: Policy = Policy { command_state: false, total_counts: false, dsp_limits: false };
}

// ---------------------------------------------------------------------------------------
// XCL_TRACE_APU=1: what the title sends the audio processor and the decoder
// ---------------------------------------------------------------------------------------

/// `XCL_TRACE_APU` set (not "0"): log the commands, their structures and buffers
fn trace_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("XCL_TRACE_APU").is_ok_and(|v| !v.is_empty() && v != "0"))
}

/// Per kind of command: how many came, when the first and the last did (for the call frequency),
/// and how many were logged in full.
#[derive(Default)]
struct TraceKind {
    count: u64,
    logged: u32,
    first: Option<Instant>,
    last_report: Option<Instant>,
    since_report: u64,
}

/// the first commands of each kind are logged in full, then one line per second and kind
struct Tracer {
    kinds: Vec<(&'static str, u32, TraceKind)>,
}

static TRACER: Mutex<Tracer> = Mutex::new(Tracer { kinds: Vec::new() });
/// commands of one kind logged in full
const TRACE_FULL: u32 = 24;

/// true: log this command in full; false: tracing is off, or the command is only counted (a rate line
/// is logged here when due)
fn trace_command(origin: &'static str, kind: u32) -> bool {
    if !trace_on() {
        return false;
    }
    let now = Instant::now();
    let mut t = TRACER.lock().unwrap();
    let i = match t.kinds.iter().position(|k| k.0 == origin && k.1 == kind) {
        Some(i) => i,
        None => {
            t.kinds.push((origin, kind, TraceKind::default()));
            t.kinds.len() - 1
        }
    };
    let k = &mut t.kinds[i].2;
    k.count += 1;
    k.since_report += 1;
    k.first.get_or_insert(now);
    if k.logged < TRACE_FULL {
        k.logged += 1;
        return true;
    }
    match k.last_report {
        None => k.last_report = Some(now),
        Some(r) if now.duration_since(r) >= Duration::from_secs(5) => {
            let rate = k.since_report as f64 / now.duration_since(r).as_secs_f64();
            crate::xlog_info!("apu-trace: {origin} command {kind:#x}: {} so far, {rate:.1}/s", k.count);
            k.last_report = Some(now);
            k.since_report = 0;
        }
        _ => {}
    }
    false
}

/// the return addresses of the call into the decoder's queue (`module+offset`), for the first
/// commands of a kind: where in the title's code it comes from
unsafe fn trace_callers(kind: u32) {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    static LOGGED: Mutex<Vec<u32>> = Mutex::new(Vec::new());
    {
        let mut l = LOGGED.lock().unwrap();
        if l.iter().filter(|&&k| k == kind).count() >= 2 {
            return;
        }
        l.push(kind);
    }
    let mut frames = [std::ptr::null_mut::<c_void>(); 8];
    let n = RtlCaptureStackBackTrace(1, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut());
    let list: Vec<String> = frames[..n as usize].iter().map(|&f| crate::modules::describe_address(f as usize)).collect();
    crate::xlog_info!("apu-trace:   command {kind:#x} called from {}", list.join(" < "));
}

/// the bytes of an xapu command as the title sends them: its own structure, not a fixed size (a
/// command is 24 B for most kinds; reading more would run into whatever the title has behind it)
fn command_len(kind: u32) -> usize {
    match kind {
        XAPU_ACTIVATE => std::mem::size_of::<XApuActivate>(),
        XAPU_PROCESS => std::mem::size_of::<XApuProcess>(),
        _ => std::mem::size_of::<XApuCommand>(),
    }
}

/// up to `n` bytes at `p`, in hex (null: "null", unmapped: "unreadable")
unsafe fn hex(p: *const c_void, n: usize) -> String {
    if p.is_null() {
        return "null".into();
    }
    if !crate::gpu::shader::readable(p as usize, n) {
        return "unreadable".into();
    }
    let b = std::slice::from_raw_parts(p as *const u8, n);
    b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join("")
}

// ---------------------------------------------------------------------------------------
// memory the audio processor addresses (32-bit APU addresses)
// ---------------------------------------------------------------------------------------

struct Region {
    va: usize,
    size: u32,
    apu: u32,
    /// allocated here (ApuAlloc), released by ApuFree
    owned: bool,
}

struct Apu {
    regions: Vec<Region>,
    next: u32,
}

static APU: Mutex<Apu> = Mutex::new(Apu { regions: Vec::new(), next: 0x1000_0000 });

const APU_BASE: u64 = 0x1000_0000;
const APU_LIMIT: u64 = (u32::MAX as u64) + 1;

impl Apu {
    fn region_end(r: &Region) -> u64 {
        let len = (r.size.max(1) as u64 + 0xFFF) & !0xFFF;
        (r.apu as u64).saturating_add(len)
    }

    fn overlaps(&self, start: u64, end: u64) -> Option<u64> {
        self.regions
            .iter()
            .filter(|r| {
                let rs = r.apu as u64;
                let re = Self::region_end(r);
                start < re && rs < end
            })
            .map(Self::region_end)
            .max()
    }

    fn find_free_range(&self, step: u64, alignment: u32) -> Option<u32> {
        if step == 0 || step > APU_LIMIT - APU_BASE {
            return None;
        }
        let align_mask = u64::from(alignment.max(0x1000)).next_power_of_two() - 1;
        let align_up = |address: u64| (address + align_mask) & !align_mask;
        // Fast path from `self.next`, then wrap once to `APU_BASE` to reclaim freed ranges.
        for start_hint in [self.next as u64, APU_BASE] {
            let mut cand = align_up(start_hint.max(APU_BASE));
            while let Some(end) = cand.checked_add(step).filter(|&e| e <= APU_LIMIT) {
                match self.overlaps(cand, end) {
                    None => return Some(cand as u32),
                    Some(skip_to) => {
                        let next = align_up(skip_to);
                        if next <= cand {
                            break;
                        }
                        cand = next;
                    }
                }
            }
        }
        None
    }

    fn lookup(&self, va: usize, size: u32) -> Option<u32> {
        self.regions.iter().find_map(|r| {
            let offset = va.checked_sub(r.va)?;
            let last = offset.checked_add(size.max(1) as usize)?;
            (last <= r.size.max(1) as usize).then(|| r.apu + offset as u32)
        })
    }

    /// The APU address of `va` – in a known region (for non-owned mappings covering the full span),
    /// or a new non-overlapping 32-bit APU range of `size` bytes.
    fn address(&mut self, va: usize, size: u32, owned: bool, alignment: u32) -> Option<u32> {
        if !owned {
            if let Some(apu) = self.lookup(va, size) {
                return Some(apu);
            }
        }
        let step = (size.max(1) as u64 + 0xFFF) & !0xFFF;
        let apu = self.find_free_range(step, alignment)?;
        let next = (apu as u64) + step;
        self.next = if next < APU_LIMIT { next as u32 } else { APU_BASE as u32 };
        self.regions.push(Region { va, size, apu, owned });
        Some(apu)
    }
}

/// `size` bytes aligned to `align` (zeroed; the allocation's base is `va` rounded down to
/// 64 KiB – VirtualAlloc's granularity – so MEM_RELEASE of it frees all)
unsafe fn alloc_aligned(size: usize, align: usize) -> Option<usize> {
    use windows_sys::Win32::System::Memory::{VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE};
    let align = align.max(1).checked_next_power_of_two()?;
    if align <= 0x1_0000 {
        let p = VirtualAlloc(std::ptr::null(), size.max(1), MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as usize;
        return (p != 0).then_some(p);
    }
    let reserve = size.checked_add(align)?;
    // reserve enough to find an aligned start, then reserve exactly there
    for _ in 0..8 {
        let p = VirtualAlloc(std::ptr::null(), reserve, MEM_RESERVE, PAGE_READWRITE) as usize;
        if p == 0 {
            return None;
        }
        VirtualFree(p as *mut c_void, 0, MEM_RELEASE);
        let a = p.checked_add(align - 1)? & !(align - 1);
        let q = VirtualAlloc(a as *const c_void, size.max(1), MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as usize;
        if q == a {
            return Some(q);
        }
        if q != 0 {
            VirtualFree(q as *mut c_void, 0, MEM_RELEASE);
        }
    }
    None
}

/// ApuCreateHeap(size, flags): the heap ApuAlloc takes from – the process's memory here.
pub unsafe extern "system" fn ApuCreateHeap(size: u32, flags: u32) -> HRESULT {
    crate::xlog_info!("acphal: ApuCreateHeap({size:#x}, {flags:#x}) – the audio processor's memory is the process's");
    S_OK
}

/// ApuAlloc(&va, &apu, size, alignment, flags)
pub unsafe extern "system" fn ApuAlloc(va: *mut *mut c_void, apu: *mut u32, size: u32, alignment: u32, _flags: u32) -> HRESULT {
    use windows_sys::Win32::System::Memory::{VirtualFree, MEM_RELEASE};
    if va.is_null() {
        return E_INVALIDARG;
    }
    let Some(p) = alloc_aligned(size as usize, alignment as usize) else {
        *va = std::ptr::null_mut();
        return E_OUTOFMEMORY;
    };
    let Some(a) = APU.lock().unwrap().address(p, size, true, alignment) else {
        VirtualFree(p as *mut c_void, 0, MEM_RELEASE);
        *va = std::ptr::null_mut();
        return E_OUTOFMEMORY;
    };
    *va = p as *mut c_void;
    if !apu.is_null() {
        *apu = a;
    }
    if trace_command("ApuAlloc", 0) {
        crate::xlog_info!("apu-trace: ApuAlloc({size:#x}, align {alignment:#x}, flags {_flags:#x}) -> va {p:#x} apu {a:#x}");
    }
    S_OK
}

/// ApuFree(va)
pub unsafe extern "system" fn ApuFree(va: *mut c_void) -> HRESULT {
    use windows_sys::Win32::System::Memory::{VirtualFree, MEM_RELEASE};
    if va.is_null() {
        return E_INVALIDARG;
    }
    let owned = {
        let mut g = APU.lock().unwrap();
        let i = g
            .regions
            .iter()
            .position(|r| r.va == va as usize && r.owned)
            .or_else(|| g.regions.iter().position(|r| r.va == va as usize));
        i.map(|i| g.regions.swap_remove(i).owned).unwrap_or(false)
    };
    if owned {
        VirtualFree(va, 0, MEM_RELEASE);
    }
    S_OK
}

pub extern "system" fn ApuMapVirtualAddress(va: *const c_void) -> u32 {
    APU.lock().unwrap().lookup(va as usize, 1).unwrap_or(0)
}

/// ApuMapApuAddress(apu) -> the memory an APU address stands for (null: none)
pub unsafe extern "system" fn ApuMapApuAddress(apu: u32) -> *mut c_void {
    let g = APU.lock().unwrap();
    g.regions
        .iter()
        .find(|r| apu >= r.apu && apu - r.apu < r.size.max(1))
        .map_or(std::ptr::null_mut(), |r| (r.va + (apu - r.apu) as usize) as *mut c_void)
}

pub extern "system" fn ApuIsVirtualAddressValid(va: *const c_void, alignment: u32) -> i32 {
    let address = ApuMapVirtualAddress(va);
    i32::from(address != 0 && (alignment == 0 || address % alignment == 0))
}

/// ApuHeapGetState(&state, flags): free bytes, bytes in use, bytes lost, the largest free
/// block, blocks – there is always room
pub unsafe extern "system" fn ApuHeapGetState(state: *mut u32, _flags: u32) -> HRESULT {
    if state.is_null() {
        return E_INVALIDARG;
    }
    let g = APU.lock().unwrap();
    let used: u32 = g.regions.iter().filter(|r| r.owned).map(|r| r.size).fold(0, u32::wrapping_add);
    let s = std::slice::from_raw_parts_mut(state, 5);
    s.copy_from_slice(&[256 << 20, used, 0, 64 << 20, g.regions.len() as u32]);
    S_OK
}

// ---------------------------------------------------------------------------------------
// SHAPE contexts
// ---------------------------------------------------------------------------------------

/// AcpHalAllocateShapeContexts' argument: counts of the five kinds, then an array of each
#[repr(C)]
pub struct ShapeContexts {
    counts: [u32; 5],
    reserved: u32,
    contexts: [*mut c_void; 5],
}

/// bytes of a context entry (the largest seen)
const CONTEXT_BYTES: u32 = 64;
static SHAPE: Mutex<[usize; 5]> = Mutex::new([0; 5]);

unsafe fn allocate_shape_contexts_with<F>(c: *mut ShapeContexts, mut alloc_fn: F) -> HRESULT
where
    F: FnMut(usize, u32) -> Result<*mut c_void, HRESULT>,
{
    if c.is_null() {
        return E_INVALIDARG;
    }
    let c = &mut *c;
    let mut sizes = [0u32; 5];
    for i in 0..5 {
        if c.counts[i] != 0 {
            let Some(bytes) = c.counts[i].checked_mul(CONTEXT_BYTES) else {
                c.contexts = [std::ptr::null_mut(); 5];
                return E_OUTOFMEMORY;
            };
            sizes[i] = bytes;
        }
    }
    let mut new_arrays = [0usize; 5];
    let mut new_ptrs = [std::ptr::null_mut(); 5];
    for i in 0..5 {
        if sizes[i] == 0 {
            continue;
        }
        match alloc_fn(i, sizes[i]) {
            Ok(va) => {
                new_arrays[i] = va as usize;
                new_ptrs[i] = va;
            }
            Err(hr) => {
                for &a in &new_arrays[..i] {
                    if a != 0 {
                        ApuFree(a as *mut c_void);
                    }
                }
                c.contexts = [std::ptr::null_mut(); 5];
                return hr;
            }
        }
    }
    let old_arrays = {
        let mut arrays = SHAPE.lock().unwrap();
        let old = std::mem::replace(&mut *arrays, new_arrays);
        c.contexts = new_ptrs;
        old
    };
    for a in old_arrays.into_iter().filter(|&a| a != 0) {
        ApuFree(a as *mut c_void);
    }
    crate::xlog_info!("acphal: SHAPE contexts {:?} (they do not run: no audio from the console's mixer)", c.counts);
    S_OK
}

/// AcpHalAllocateShapeContexts(&contexts): an array of each kind in APU memory (none run)
pub unsafe extern "system" fn AcpHalAllocateShapeContexts(c: *mut ShapeContexts) -> HRESULT {
    allocate_shape_contexts_with(c, |_, bytes| {
        let mut va = std::ptr::null_mut();
        let hr = ApuAlloc(&mut va, std::ptr::null_mut(), bytes, 256, 0);
        if hr < 0 { Err(hr) } else { Ok(va) }
    })
}

/// AcpHalReleaseShapeContexts()
pub unsafe extern "system" fn AcpHalReleaseShapeContexts() -> HRESULT {
    let arrays = std::mem::take(&mut *SHAPE.lock().unwrap());
    for a in arrays.into_iter().filter(|&a| a != 0) {
        ApuFree(a as *mut c_void);
    }
    S_OK
}

// ---------------------------------------------------------------------------------------
// the processor's command / message channel (AcpHalCreate)
// ---------------------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Message {
    pub kind: u32,
    pub reserved: u32,
    pub value: u64,
    pub id: u64,
}

pub const MSG_AUDIO_FRAME: u32 = 2;
pub const MSG_COMMAND_DONE: u32 = 0x10;
pub const MSG_DISCONNECTED: u32 = 0x80;

/// What the channel holds: queued messages and when the next audio frame is due.
#[derive(Default)]
pub struct Channel {
    messages: VecDeque<Message>,
    epoch: Option<Instant>,
    next_frame: u128,
}

impl Channel {
    pub fn connect(&mut self, now: Instant) {
        self.messages.clear();
        self.epoch = Some(now);
        self.next_frame = 1;
    }

    pub fn disconnect(&mut self) {
        self.epoch = None;
        self.messages.push_back(Message { kind: MSG_DISCONNECTED, ..Default::default() });
    }

    /// A command: done at once (a message for it unless its id is 0 – nobody waits).
    pub fn submit(&mut self, id: u64) -> bool {
        if self.epoch.is_none() {
            return false;
        }
        if id != 0 {
            self.messages.push_back(Message { kind: MSG_COMMAND_DONE, id, ..Default::default() });
        }
        true
    }

    fn last_due_frame(&self, now: Instant) -> Option<u128> {
        let elapsed = now.checked_duration_since(self.epoch?)?.as_nanos();
        let last = ((elapsed + 1) * AUDIO_FRAMES_PER_SECOND - 1) / 1_000_000_000;
        (last >= self.next_frame).then_some(last)
    }

    /// The next message: queued ones first, else an audio frame when one is due (a frame
    /// late by more than 8 is not made up for).
    pub fn pop(&mut self, now: Instant) -> Option<Message> {
        if let Some(m) = self.messages.pop_front() {
            return Some(m);
        }
        if let Some(last) = self.last_due_frame(now) {
            self.next_frame = self.next_frame.max(last.saturating_sub(MAX_CATCHUP_FRAMES - 1)) + 1;
            return Some(Message { kind: MSG_AUDIO_FRAME, ..Default::default() });
        }
        None
    }

    pub fn count(&self, now: Instant) -> u32 {
        self.messages.len() as u32 + self.last_due_frame(now).is_some() as u32
    }
}

#[repr(C)]
struct Hal {
    vtable: *const usize,
    channel: Mutex<Channel>,
}

unsafe extern "system" fn hal_connect(h: *mut Hal, commands: u32, messages: u32) -> HRESULT {
    hal_connect_with(h, commands, messages, Policy::from_env())
}

unsafe fn hal_connect_with(h: *mut Hal, commands: u32, messages: u32, p: Policy) -> HRESULT {
    // "E_INVALIDARG numCommands is 0" (GDK 261000, acphal.h, IAcpHal::Connect)
    if p.command_state && commands == 0 {
        return E_INVALIDARG;
    }
    (*h).channel.lock().unwrap().connect(Instant::now());
    crate::xlog_info!("acphal: audio processor connected ({commands} commands, {messages} messages) – commands are acknowledged, nothing runs");
    S_OK
}

unsafe extern "system" fn hal_disconnect(h: *mut Hal) -> HRESULT {
    (*h).channel.lock().unwrap().disconnect();
    S_OK
}

unsafe extern "system" fn hal_submit(h: *mut Hal, kind: u32, id: u64, frame: u32, data: *const c_void, notification: u32) -> HRESULT {
    hal_submit_with(h, kind, id, frame, data, notification, Policy::from_env())
}

unsafe fn hal_submit_with(h: *mut Hal, kind: u32, id: u64, frame: u32, data: *const c_void, notification: u32, p: Policy) -> HRESULT {
    // the fifth argument is the completion word's APU address, not a size (GDK 261000,
    // acphal.h, IAcpHal::SubmitCommand)
    if trace_command("acphal", kind) {
        let dump = if data.is_null() { "none".to_string() } else { hex(data, 96) };
        crate::xlog_info!("apu-trace: acphal command {kind:#x} id {id:#x} frame {frame} data {data:p} notification {notification:#x}: {dump}");
    }
    static SEEN: Mutex<Vec<u32>> = Mutex::new(Vec::new());
    {
        let mut s = SEEN.lock().unwrap();
        if !s.contains(&kind) && s.len() < 64 {
            s.push(kind);
            crate::xlog_info!("acphal: audio processor command {kind:#x} first seen");
        }
    }
    if !(*h).channel.lock().unwrap().submit(id) {
        return E_UNEXPECTED;
    }
    if p.command_state && notification != 0 {
        // "set to a non-zero value when the command completes": the word the title polls
        let word = ApuMapApuAddress(notification);
        if !word.is_null() {
            (word as *mut u32).write_volatile(1);
        }
    }
    S_OK
}

unsafe extern "system" fn hal_pop(h: *mut Hal, m: *mut Message) -> i32 {
    if m.is_null() {
        return 0;
    }
    match (*h).channel.lock().unwrap().pop(Instant::now()) {
        Some(x) => {
            if trace_command("acphal-pop", x.kind) {
                let (kind, value, id) = (x.kind, x.value, x.id);
                crate::xlog_info!("apu-trace: acphal PopMessage -> kind {kind:#x} value {value:#x} id {id:#x}");
            }
            *m = x;
            1
        }
        None => {
            trace_command("acphal-pop", 0xFFFF_FFFF);
            0
        }
    }
}

unsafe extern "system" fn hal_count(h: *mut Hal) -> u32 {
    trace_command("acphal-count", 0);
    (*h).channel.lock().unwrap().count(Instant::now())
}

unsafe extern "system" fn hal_release(h: *mut Hal) {
    drop(Box::from_raw(h));
}

/// the channel object's vtable (made once; function addresses are not constants)
fn hal_vtable() -> *const usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let v: Box<[usize; 6]> = Box::new([hal_connect as usize, hal_disconnect as usize, hal_submit as usize, hal_pop as usize, hal_count as usize, hal_release as usize]);
        Box::leak(v).as_ptr() as usize
    }) as *const usize
}

/// AcpHalCreate(&hal)
pub unsafe extern "system" fn AcpHalCreate(out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let h = Box::new(Hal { vtable: hal_vtable(), channel: Mutex::new(Channel::default()) });
    *out = Box::into_raw(h) as *mut c_void;
    S_OK
}

// ---------------------------------------------------------------------------------------
// xapu.dll: the decoder's command queue
// ---------------------------------------------------------------------------------------

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct XApuCommand {
    pub kind: u32,
    pub stream: u32,
    pub sequence: u32,
    pub options: u32,
    pub context: *mut c_void,
}

/// `XApuDecodeConvertActivateCommand` (GDK 261000, mf_x\xapu.h:143-152): the channel count is the
/// first field behind the command id, then the (unused) initialisation pair, the start pitch and
/// the processing buffer the convert process types carve out of the connect's base data
#[repr(C, packed)]
struct XApuActivate {
    id: XApuCommand,
    channels: u32,
    initialize_data_length: u32,
    initialize_data: *mut c_void,
    start_pitch: f32,
    processing_buffer_length: u32,
    processing_buffer: *mut c_void,
}

#[repr(C, packed)]
struct XApuProcess {
    id: XApuCommand,
    ramp: f32,
    pitch: f32,
    first_frame: u32,
    frames: u32,
    input_bytes: u32,
    input: *mut c_void,
    output_bytes: u32,
    output: *mut c_void,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct XApuResult {
    pub id: XApuCommand,
    pub state: u32,
    pub state_data: u64,
    pub time: u64,
    pub error: HRESULT,
    pub frames: u32,
    pub output_bytes: u32,
    pub output: *mut c_void,
    pub pitch: f32,
    pub input_bytes: u32,
    pub input: *mut c_void,
}

#[repr(C, packed)]
pub struct XApuConnectInput {
    process: u32,
    streams: u32,
    commands_per_stream: u32,
    data_bytes: u32,
    frames_per_output: u32,
    options: u32,
}

#[repr(C, packed)]
pub struct XApuConnectOutput {
    data: *mut c_void,
    ready: *mut c_void,
}

/// What one decoder stream holds between commands.
struct XApuStream {
    /// 1 or 2 (what Activate asked for)
    channels: u32,
    /// the Opus decoder of the stream (made by the first Activate; none: no decoder in this process)
    decoder: Option<opus::Decoder>,
    /// between Activate and Deactivate; the decoder is kept across them and reset by the next Activate
    active: bool,
    /// commands submitted on this stream whose result has not been dequeued (its queue depth)
    pending: u32,
    /// converted output frames the converter holds until a full output block (convert process
    /// types only; interleaved float32)
    residual: Vec<f32>,
}

struct XApu {
    results: Mutex<VecDeque<XApuResult>>,
    channels: Mutex<Vec<XApuStream>>,
    data: usize,
    ready: usize,
    frames_per_output: u32,
    /// the connect's process type (`XApuProcessType`, xapu.h:35-40)
    process_type: u32,
    /// `maxQueuedCommandsPerStream`: the stream's queue bound, 1..16 (xapu.h:103)
    queued_per_stream: u32,
    /// commands submitted successfully since the connect (the session total)
    total_commands: AtomicU32,
    /// results produced since the connect (the session total)
    total_results: AtomicU32,
    /// device streams this connection holds (released by the disconnect)
    reserved_streams: u32,
}

unsafe fn xapu_connect_with<FA, FE>(
    input: *const XApuConnectInput,
    output: *mut XApuConnectOutput,
    handle: *mut *mut c_void,
    alloc_fn: FA,
    event_fn: FE,
    p: Policy,
) -> HRESULT
where
    FA: FnOnce(usize, usize) -> Option<usize>,
    FE: FnOnce() -> usize,
{
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Memory::{VirtualFree, MEM_RELEASE};
    if input.is_null() || output.is_null() || handle.is_null() {
        return E_INVALIDARG;
    }
    let i = std::ptr::read_unaligned(input);
    let clear_out = || {
        std::ptr::write_unaligned(output, XApuConnectOutput { data: std::ptr::null_mut(), ready: std::ptr::null_mut() });
        *handle = std::ptr::null_mut();
    };
    let mut reserved = 0;
    if p.command_state {
        // the device hands out a fixed number of streams across its clients
        let mut in_use = XAPU_STREAMS_IN_USE.lock().unwrap();
        if i.streams > XAPU_DEVICE_STREAMS.saturating_sub(*in_use) {
            clear_out();
            let asked = i.streams;
            let left = XAPU_DEVICE_STREAMS.saturating_sub(*in_use);
            crate::xlog_warn!("xapu: a connect for {asked} streams found {left} of {XAPU_DEVICE_STREAMS} left");
            return XAPU_E_NO_DEVICE_RESOURCES;
        }
        *in_use += i.streams;
        reserved = i.streams;
    }
    let data = if i.data_bytes != 0 {
        let Some(p) = alloc_fn(i.data_bytes as usize, 0x1_0000) else {
            release_device_streams(reserved);
            clear_out();
            return E_OUTOFMEMORY;
        };
        p
    } else {
        0
    };
    let ready = if i.options & 8 != 0 {
        let e = event_fn();
        if e == 0 {
            if data != 0 {
                VirtualFree(data as *mut c_void, 0, MEM_RELEASE);
            }
            release_device_streams(reserved);
            clear_out();
            return E_OUTOFMEMORY;
        }
        e
    } else {
        0
    };
    let n_streams = i.streams.max(1) as usize;
    let mut channels = Vec::new();
    if channels.try_reserve_exact(n_streams).is_err() {
        if data != 0 {
            VirtualFree(data as *mut c_void, 0, MEM_RELEASE);
        }
        if ready != 0 {
            CloseHandle(ready as _);
        }
        release_device_streams(reserved);
        clear_out();
        return E_OUTOFMEMORY;
    }
    channels.resize_with(n_streams, || XApuStream { channels: 2, decoder: None, active: false, pending: 0, residual: Vec::new() });
    let x = Box::new(XApu {
        results: Mutex::new(VecDeque::new()),
        channels: Mutex::new(channels),
        data,
        ready,
        frames_per_output: i.frames_per_output,
        process_type: i.process,
        // the queue bound the header gives is 1..16 commands per stream (xapu.h:103)
        queued_per_stream: i.commands_per_stream.clamp(1, 16),
        total_commands: AtomicU32::new(0),
        total_results: AtomicU32::new(0),
        reserved_streams: reserved,
    });
    std::ptr::write_unaligned(output, XApuConnectOutput { data: data as *mut c_void, ready: ready as *mut c_void });
    *handle = Box::into_raw(x) as *mut c_void;
    let (process, streams) = (i.process, i.streams);
    if trace_on() {
        let (data_bytes, per_stream, frames, options) = (i.data_bytes, i.commands_per_stream, i.frames_per_output, i.options);
        crate::xlog_info!("apu-trace: XApuConnect: data {data_bytes:#x} B at {data:#x}, {per_stream} commands per stream, {frames} frames per output, options {options:#x}");
    }
    crate::xlog_info!("xapu: decoder connected (process {process}, {streams} streams) – Opus packets are decoded (silence without an Opus decoder)");
    S_OK
}

/// gives a connection's reserved device streams back
fn release_device_streams(n: u32) {
    if n != 0 {
        let mut in_use = XAPU_STREAMS_IN_USE.lock().unwrap();
        *in_use = in_use.saturating_sub(n);
    }
}

/// The Opus decoder of a stream Activate (re)started. None when the process has no decoder (logged once).
fn new_decoder(stream: u32, channels: u32) -> Option<opus::Decoder> {
    static WARNED: std::sync::Once = std::sync::Once::new();
    match opus::Decoder::new(channels as u16, 48_000, &[]) {
        Ok(d) => Some(d),
        Err(e) => {
            WARNED.call_once(|| crate::xlog_warn!("xapu: no Opus decoder ({e}) – the decoder answers with silence"));
            crate::xlog_debug!("xapu: stream {stream} without decoder");
            None
        }
    }
}

/// What a Process command fed the stream: frames produced, nothing to feed, or the answer the
/// result must carry.
enum Feed {
    Frames(usize),
    Nothing,
    Failed(HRESULT),
}

/// Decodes a Process command's input (an Opus packet) into `out` (float32 samples, `channels`
/// interleaved): `first_frame` frames of what the decoder produces are skipped, the rest fills
/// `out` (what is not produced stays silent).
unsafe fn decode_into(s: &mut XApuStream, stream: u32, p: &XApuProcess, out: &mut [f32]) -> Feed {
    let (input, input_bytes, first_frame) = (p.input, p.input_bytes, p.first_frame);
    if !s.active {
        return Feed::Failed(XAPU_E_INVALID_COMMAND);
    }
    let Some(dec) = s.decoder.as_mut() else {
        // no decoder in this process: the stream cannot run the command
        return Feed::Failed(XAPU_E_PROCESSING_ERROR);
    };
    if input.is_null() || input_bytes == 0 {
        return Feed::Nothing;
    }
    let packet = std::slice::from_raw_parts(input as *const u8, input_bytes as usize);
    let mut pcm: Vec<i16> = Vec::with_capacity(960 * 2);
    let ch = s.channels as usize;
    match dec.decode_packet(packet, &mut pcm) {
        Ok(frames) if frames > 0 => {
            let skip = (first_frame as usize).min(frames);
            let produced = (frames - skip).min(out.len() / ch);
            let mut nonzero = 0u64;
            for (o, &v) in out.iter_mut().zip(pcm[skip * ch..(skip + produced) * ch].iter()) {
                *o = v as f32 / 32768.0;
                nonzero += (v != 0) as u64;
            }
            xaudio2::note_console_decode(1, 0, produced as u64, nonzero);
            Feed::Frames(produced)
        }
        other => {
            xaudio2::note_console_decode(0, 1, 0, 0);
            if trace_on() {
                crate::xlog_info!("apu-trace: stream {stream}: {input_bytes} B did not decode ({other:?})");
            }
            Feed::Failed(XAPU_E_BAD_OPUS_PACKET)
        }
    }
}

/// A ConvertPCM command's input is PCM float already (GDK 261000, mf_x\xapu.h:38): at pitch 1.0 the
/// sample-rate converter passes it through, so the frames feed the converter unchanged.
unsafe fn feed_pcm(p: &XApuProcess, channels: usize, out: &mut [f32]) -> Feed {
    if p.input.is_null() || p.input_bytes == 0 {
        return Feed::Nothing;
    }
    let samples = ((p.input_bytes as usize) / 4).min(out.len());
    let frames = samples / channels;
    if frames != 0 {
        std::ptr::copy_nonoverlapping(p.input as *const f32, out.as_mut_ptr(), frames * channels);
    }
    Feed::Frames(frames)
}

/// Every 5 s while the decoder works: what it decoded (the log is what a run that is cut short
/// leaves; report.json is written at the start).
fn report_progress() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let now = Instant::now();
    {
        let mut l = LAST.lock().unwrap();
        match *l {
            Some(t) if now.duration_since(t) < Duration::from_secs(5) => return,
            _ => *l = Some(now),
        }
    }
    let a = xaudio2::stats();
    crate::xlog_info!(
        "xapu: {} Opus packets decoded ({} errors), {} frames, {} non-zero samples",
        a.xapu_packets_decoded, a.xapu_decode_errors, a.xapu_frames, a.xapu_nonzero_samples
    );
}

/// XApuConnect(&input, &output, &handle)
pub unsafe extern "system" fn XApuConnect(input: *const XApuConnectInput, output: *mut XApuConnectOutput, handle: *mut *mut c_void) -> HRESULT {
    use windows_sys::Win32::System::Threading::CreateEventW;
    xapu_connect_with(input, output, handle, |sz, al| alloc_aligned(sz, al), || {
        CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) as usize
    }, Policy::from_env())
}

/// XApuDisconnect(handle)
pub unsafe extern "system" fn XApuDisconnect(handle: *mut c_void) -> HRESULT {
    xapu_disconnect_with(handle, Policy::from_env())
}

unsafe fn xapu_disconnect_with(handle: *mut c_void, p: Policy) -> HRESULT {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Memory::{VirtualFree, MEM_RELEASE};
    if handle.is_null() {
        return E_INVALIDARG;
    }
    let x = Box::from_raw(handle as *mut XApu);
    let pending = x.results.lock().unwrap().len() as u32;
    if x.data != 0 {
        VirtualFree(x.data as *mut c_void, 0, MEM_RELEASE);
    }
    if x.ready != 0 {
        CloseHandle(x.ready as _);
    }
    release_device_streams(x.reserved_streams);
    if p.command_state && pending != 0 {
        // the resources are released either way; the answer reports the results left unread
        // (GDK 261000, mf_x\xapu.h:315-317)
        return XAPU_E_PENDING_RESULTS;
    }
    S_OK
}

/// The header's rejections for one command, in the order it documents them: a type it does not
/// define (xapu.h:43-54), a stream index outside the connection (xapu.h:107-109), the stream's
/// queue bound (xapu.h:330), and the two commands that need the stream active / inactive.
fn command_error(ch: &[XApuStream], c: &XApuCommand, queued_per_stream: u32) -> Option<HRESULT> {
    let (kind, stream) = (c.kind, c.stream);
    if !(XAPU_ACTIVATE..=XAPU_RESET).contains(&kind) {
        return Some(XAPU_E_INVALID_COMMAND);
    }
    let Some(s) = ch.get(stream as usize) else {
        return Some(XAPU_E_INVALID_STREAM_INDEX);
    };
    if s.pending >= queued_per_stream {
        return Some(XAPU_E_QUEUE_FULL);
    }
    match kind {
        XAPU_ACTIVATE if s.active => Some(XAPU_E_ALREADY_ACTIVE),
        XAPU_RESET if !s.active => Some(XAPU_E_INVALID_COMMAND),
        _ => None,
    }
}

/// Frames the converter releases for one output block: whole blocks normally, everything held
/// when Flush is set (GDK 261000, mf_x\xapu.h:63-64).
fn convert_release(held: usize, block: usize, flush: bool) -> usize {
    let block = block.max(1);
    if flush { held } else { held / block * block }
}

/// XApuEnqueueCommand(handle, &command, &total commands): done at once – a Process command
/// decodes its Opus packet into the output buffer (silence of the length asked for where there is
/// nothing to decode)
pub unsafe extern "system" fn XApuEnqueueCommand(handle: *mut c_void, command: *const XApuCommand, count: *mut u32) -> HRESULT {
    xapu_enqueue_with(handle, command, count, Policy::from_env())
}

unsafe fn xapu_enqueue_with(handle: *mut c_void, command: *const XApuCommand, count: *mut u32, p: Policy) -> HRESULT {
    use windows_sys::Win32::System::Threading::SetEvent;
    if handle.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    let x = &*(handle as *const XApu);
    let c = std::ptr::read_unaligned(command);
    if trace_command("xapu", c.kind) {
        let (kind, stream, seq, opts, ctx) = (c.kind, c.stream, c.sequence, c.options, c.context);
        crate::xlog_info!("apu-trace: xapu command {kind:#x} stream {stream} seq {seq} options {opts:#x} context {ctx:p}: {}", hex(command as *const c_void, command_len(kind)));
        trace_callers(kind);
        if kind == XAPU_PROCESS {
            let p = std::ptr::read_unaligned(command as *const XApuProcess);
            let (ramp, pitch, first, frames, ib, input, ob, output) = (p.ramp, p.pitch, p.first_frame, p.frames, p.input_bytes, p.input, p.output_bytes, p.output);
            crate::xlog_info!(
                "apu-trace:   process ramp {ramp} pitch {pitch} first_frame {first} frames {frames} input {ib} B at {input:p} output {ob} B at {output:p}; input starts {}",
                hex(input, (ib as usize).min(512))
            );
        }
    }
    let mut r = XApuResult { id: c, state: 0, state_data: 0, time: 0, error: S_OK, frames: 0, output_bytes: 0, output: std::ptr::null_mut(), pitch: 1.0, input_bytes: 0, input: std::ptr::null_mut() };
    {
        let mut ch = x.channels.lock().unwrap();
        if p.command_state {
            if let Some(hr) = command_error(&ch, &c, x.queued_per_stream) {
                if trace_on() {
                    let kind = c.kind;
                    crate::xlog_info!("apu-trace: xapu command {kind:#x} refused with {hr:#x}");
                }
                return hr;
            }
        }
        // a stream the connection does not have: no decoder, no state; a Process answers with silence
        // of the length asked for, with the channel count of the first stream (if any; else stereo)
        let known = (c.stream as usize) < ch.len();
        if c.kind == XAPU_ACTIVATE {
            let n = std::ptr::read_unaligned(command as *const XApuActivate).channels;
            let channels = if n == 1 { 1 } else { 2 };
            if let Some(s) = ch.get_mut(c.stream as usize) {
                match s.decoder.as_mut() {
                    // the stream started again with the same layout: its decoder is reset, not
                    // rebuilt (on Windows a new decoder is a new Media Foundation transform)
                    Some(d) if s.channels == channels => d.flush(),
                    _ => s.decoder = new_decoder(c.stream, channels),
                }
                s.channels = channels;
                s.active = true;
                s.residual.clear();
            }
        } else if c.kind == XAPU_DEACTIVATE {
            if let Some(s) = ch.get_mut(c.stream as usize) {
                s.active = false;
                s.residual.clear();
            }
        } else if c.kind == XAPU_RESET {
            if p.command_state {
                if let Some(s) = ch.get_mut(c.stream as usize) {
                    // back to what Activate left it in, with the same channel count and start pitch
                    // (xapu.h:50-53). The Decoder option resets the decoder alone, which leaves the
                    // converter's held frames where they are.
                    if let Some(d) = s.decoder.as_mut() {
                        d.flush();
                    }
                    if c.options & XAPU_OPTION_DECODER == 0 {
                        s.residual.clear();
                    }
                }
            }
        } else if c.kind == XAPU_NOTIFY {
            // a result-only command (xapu.h:49): the result below is the notification, and the
            // SignalOnCompletion option signals the ready event for it as for any other command
        } else if c.kind == XAPU_PROCESS {
            let pr = std::ptr::read_unaligned(command as *const XApuProcess);
            let channels = if known { ch[c.stream as usize].channels } else { ch.first().map_or(2, |s| s.channels) };
            let frame_bytes = channels * 4;
            let ask = if pr.frames != 0 { pr.frames } else { x.frames_per_output };
            let mut frames = (if ask != 0 { ask } else { 960 }).min(pr.output_bytes / frame_bytes);
            let convert = match x.process_type {
                XAPU_DECODE_OPUS => false,
                XAPU_DECODE_CONVERT_OPUS | XAPU_CONVERT_PCM => true,
                // a type the header does not define: the decode path is what was observed
                _ => false,
            };
            if p.command_state && convert && known {
                // The converter emits whole output blocks of maxFrameCountPerOutput frames and holds
                // the rest; stateData[0] says how many it holds, MoreOutputAvailable says there are
                // some, and Flush releases a partial block (xapu.h:63-64, 255-263).
                let s = &mut ch[c.stream as usize];
                let n_ch = channels as usize;
                let before = s.residual.len();
                let mut scratch = vec![0.0f32; 1920 * n_ch];
                let fed = if x.process_type == XAPU_CONVERT_PCM {
                    feed_pcm(&pr, n_ch, &mut scratch)
                } else {
                    decode_into(s, c.stream, &pr, &mut scratch)
                };
                match fed {
                    Feed::Failed(hr) => {
                        r.error = hr;
                        r.state = XAPU_STATE_NEED_MORE_INPUT;
                    }
                    Feed::Nothing => {}
                    Feed::Frames(n) => s.residual.extend_from_slice(&scratch[..n * n_ch]),
                }
                if r.error == S_OK {
                    let block = if x.frames_per_output != 0 { x.frames_per_output as usize } else { 960 };
                    let held = s.residual.len() / n_ch;
                    let release = convert_release(held, block, c.options & XAPU_OPTION_FLUSH != 0);
                    if release * frame_bytes as usize > pr.output_bytes as usize {
                        // a whole block has to leave and the buffer cannot hold it: the command's
                        // input is not consumed and nothing is released
                        s.residual.truncate(before);
                        r.error = XAPU_E_BUFFER_TOO_SMALL;
                        r.state = XAPU_STATE_NEED_MORE_INPUT;
                    } else {
                        if release != 0 && !pr.output.is_null() {
                            std::ptr::copy_nonoverlapping(s.residual.as_ptr() as *const u8, pr.output as *mut u8, release * frame_bytes as usize);
                            s.residual.drain(..release * n_ch);
                        }
                        let stored = s.residual.len() / n_ch;
                        r.state = XAPU_STATE_NEED_MORE_INPUT
                            | if release != 0 { XAPU_STATE_OUTPUT_READY } else { 0 }
                            | if stored != 0 { XAPU_STATE_MORE_OUTPUT_AVAILABLE } else { 0 };
                        r.state_data = stored.min(u16::MAX as usize) as u64;
                        r.frames = release as u32;
                        r.output_bytes = (release * frame_bytes as usize) as u32;
                        r.output = pr.output;
                        r.pitch = pr.pitch;
                        r.input_bytes = pr.input_bytes;
                        r.input = pr.input;
                    }
                }
                report_progress();
            } else {
                if !pr.output.is_null() && frames != 0 {
                    // decoded here, then copied byte by byte: the title's buffer is not known to be 4-byte aligned
                    let mut out = vec![0.0f32; (frames * channels) as usize];
                    // decoded: the frames after first_frame; not decoded: silence of the length asked for
                    if known {
                        if let Feed::Frames(n) = decode_into(&mut ch[c.stream as usize], c.stream, &pr, &mut out) {
                            frames = n as u32;
                        }
                    }
                    std::ptr::copy_nonoverlapping(out.as_ptr() as *const u8, pr.output as *mut u8, out.len() * 4);
                }
                // output ready, more input wanted
                r.state = XAPU_STATE_OUTPUT_READY | XAPU_STATE_NEED_MORE_INPUT;
                r.frames = frames;
                r.output_bytes = frames * frame_bytes;
                r.output = pr.output;
                r.pitch = pr.pitch;
                r.input_bytes = pr.input_bytes;
                r.input = pr.input;
                report_progress();
            }
        }
        if known {
            ch[c.stream as usize].pending += 1;
        }
    }
    x.total_commands.fetch_add(1, Ordering::Relaxed);
    x.total_results.fetch_add(1, Ordering::Relaxed);
    let n = {
        let mut q = x.results.lock().unwrap();
        q.push_back(r);
        q.len() as u32
    };
    if !count.is_null() {
        *count = if p.total_counts { x.total_commands.load(Ordering::Relaxed) } else { n };
    }
    if x.ready != 0 && c.options & XAPU_OPTION_SIGNAL_ON_COMPLETION != 0 {
        SetEvent(x.ready as _);
    }
    S_OK
}

/// XApuDequeueResult(handle, &result)
pub unsafe extern "system" fn XApuDequeueResult(handle: *mut c_void, result: *mut XApuResult) -> HRESULT {
    if handle.is_null() || result.is_null() {
        return E_INVALIDARG;
    }
    trace_command("xapu-dequeue", 0);
    let x = &*(handle as *const XApu);
    match x.results.lock().unwrap().pop_front() {
        Some(r) => {
            let stream = r.id.stream;
            if let Some(s) = x.channels.lock().unwrap().get_mut(stream as usize) {
                s.pending = s.pending.saturating_sub(1);
            }
            std::ptr::write_unaligned(result, r);
            S_OK
        }
        None => XAPU_E_PENDING_RESULTS,
    }
}

/// XApuGetResultCount(handle, &total results) -> results in the queue
pub unsafe extern "system" fn XApuGetResultCount(handle: *mut c_void, total: *mut u32) -> u32 {
    xapu_result_count(handle, total, Policy::from_env())
}

unsafe fn xapu_result_count(handle: *mut c_void, total: *mut u32, p: Policy) -> u32 {
    if handle.is_null() {
        return 0;
    }
    let x = &*(handle as *const XApu);
    let n = x.results.lock().unwrap().len() as u32;
    if !total.is_null() {
        *total = if p.total_counts { x.total_results.load(Ordering::Relaxed) } else { n };
    }
    n
}

/// XApuGetUtilization(process type, channels, &utilization): streams available and the most there can be
pub unsafe extern "system" fn XApuGetUtilization(process: u32, channels: u32, u: *mut u32) -> HRESULT {
    xapu_utilization_with(process, channels, u, Policy::from_env())
}

unsafe fn xapu_utilization_with(_process: u32, _channels: u32, u: *mut u32, p: Policy) -> HRESULT {
    if u.is_null() {
        return E_INVALIDARG;
    }
    let (available, maximum) = if p.command_state {
        (XAPU_DEVICE_STREAMS.saturating_sub(*XAPU_STREAMS_IN_USE.lock().unwrap()), XAPU_DEVICE_STREAMS)
    } else {
        (256, 256)
    };
    *u = available;
    *u.add(1) = maximum;
    S_OK
}

// ---------------------------------------------------------------------------------------
// the DSP (chad.dll): connected, with nothing to run
// ---------------------------------------------------------------------------------------

// The GDK's activation parameters, command and status, byte for byte (GDK 261000,
// mf_x\xdspaudio.h:53-61, 87-95, 97-104). A title reads the status block the activate call
// handed it and passes the stream handle back with every command.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct XDspActivationParameters {
    /// `XDspProcessType`: 1 convolution, 2 forward transform, 3 inverse transform
    pub process_type: u32,
    /// `XDspActivationOptions`: 2 deinterleaved, 4 polar, 8 stereo impulse response
    pub options: u32,
    pub block_frames: u32,
    pub channels: u32,
    pub impulse_floats: u32,
    pub impulse: *mut f32,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct XDspCommandParams {
    pub begin_scale: f32,
    pub end_scale: f32,
    pub input: *mut f32,
    pub output: *mut f32,
    pub multiplier: *mut f32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct XDspStatus {
    /// commands this stream has taken since its activation (the sequence the submit call returned)
    pub last_submitted: u32,
    /// the last of those the engine finished (everything: nothing waits behind a server here)
    pub last_processed: u32,
    /// the sequence of the first command that failed; zero when none did
    pub first_failed: u32,
    pub result: HRESULT,
}

const XDSP_CONVOLUTION: u32 = 1;
const XDSP_FORWARD_TRANSFORM: u32 = 2;
const XDSP_INVERSE_TRANSFORM: u32 = 3;

/// a DSP connection (what the client handle points at)
struct XDsp {
    max_streams: u32,
    max_channels: u32,
    /// the aggregate impulse-response duration the caller registered, in seconds
    aggregate_ir_seconds: u32,
    base: usize,
    base_len: u32,
    /// every stream this client activated, kept until the disconnect so a status block a caller
    /// still reads stays valid; `active` is the live count's source
    streams: Mutex<Vec<Box<XDspStream>>>,
}

struct XDspStream {
    /// the client, so a deactivate can find its slot
    client: *mut XDsp,
    /// seconds this stream's impulse response costs the client's aggregate
    ir_seconds: u32,
    active: bool,
    /// commands submitted successfully since the activation (the caller's `commandSequence`)
    sequence: u32,
    status: XDspStatus,
}

impl XDsp {
    fn live(&self) -> u32 {
        self.streams.lock().unwrap().iter().filter(|s| s.active).count() as u32
    }
}

/// What `XDspConnect` uses when the caller named no stream limit: the client pool the console's
/// server hands out. The header publishes no number, so this is the model.
const XDSP_DEFAULT_STREAMS: u32 = 256;
const XDSP_DEFAULT_CHANNELS: u32 = 2;
/// the smallest base buffer a connect accepts (GDK 261000, mf_x\xdspaudio.h:127)
const XDSP_MIN_BASE_BUFFER: u32 = 64 << 10;

unsafe fn dsp_disconnect_with(handle: *mut c_void, p: Policy) -> HRESULT {
    if handle.is_null() {
        return E_INVALIDARG;
    }
    let client = &*(handle as *const XDsp);
    let live = client.live();
    if p.dsp_limits && live != 0 {
        // "All XDSP streams must be deactivated successfully before calling this function"
        // (xdspaudio.h:181-183): the client stays, the caller deactivates first
        if trace_on() {
            crate::xlog_info!("apu-trace: XDspDisconnect refused: {live} stream(s) still active");
        }
        return XDSP_E_NOT_ALL_HANDLES_DEACTIVATED;
    }
    // the streams go with the client, which is what frees every status block it handed out
    drop(Box::from_raw(handle as *mut XDsp));
    S_OK
}

unsafe fn dsp_connect_with(
    base: *mut f32,
    base_len: u32,
    aggregate_ir_seconds: u32,
    max_streams: u32,
    max_channels: u32,
    handle: *mut *mut c_void,
    p: Policy,
) -> HRESULT {
    if handle.is_null() {
        return E_INVALIDARG;
    }
    *handle = std::ptr::null_mut();
    if p.dsp_limits {
        // "maximumChannelCount: can be either 1 … or 2 … This API returns E_INVALIDARG if
        // anything else is used" (xdspaudio.h:162), and the base buffer has a documented floor
        if !(1..=2).contains(&max_channels) {
            return E_INVALIDARG;
        }
        if base.is_null() || base_len < XDSP_MIN_BASE_BUFFER {
            return E_INVALIDARG;
        }
    }
    let client = Box::new(XDsp { max_streams, max_channels, aggregate_ir_seconds, base: base as usize, base_len, streams: Mutex::new(Vec::new()) });
    *handle = Box::into_raw(client) as *mut c_void;
    S_OK
}

/// XDspConnect(&base buffer, its length, aggregate impulse response seconds, &handle)
pub unsafe extern "system" fn XDspConnect(base: *mut f32, base_len: u32, aggregate_ir_seconds: u32, handle: *mut *mut c_void) -> HRESULT {
    if trace_command("dsp", 0x5B) {
        crate::xlog_info!("apu-trace: XDspConnect({base:p}, {base_len:#x} B, aggregate impulse response {aggregate_ir_seconds} s)");
    }
    let hr = dsp_connect_with(base, base_len, aggregate_ir_seconds, XDSP_DEFAULT_STREAMS, XDSP_DEFAULT_CHANNELS, handle, Policy::from_env());
    if hr == S_OK {
        crate::xlog_info!("acphal: DSP connected ({XDSP_DEFAULT_STREAMS} streams) – its commands are taken, nothing runs");
    }
    hr
}

/// XDspConnectWithMaximumStreamLimit(&base buffer, its length, aggregate impulse response seconds,
/// maximum streams, maximum channels, &handle)
pub unsafe extern "system" fn XDspConnectWithMaximumStreamLimit(base: *mut f32, base_len: u32, aggregate_ir_seconds: u32, max_streams: u32, max_channels: u32, handle: *mut *mut c_void) -> HRESULT {
    if trace_command("dsp", 0x5A) {
        crate::xlog_info!("apu-trace: XDspConnectWithMaximumStreamLimit({base:p}, {base_len:#x} B, aggregate impulse response {aggregate_ir_seconds} s, {max_streams} streams, {max_channels} channels)");
    }
    let hr = dsp_connect_with(base, base_len, aggregate_ir_seconds, max_streams, max_channels, handle, Policy::from_env());
    if hr == S_OK {
        crate::xlog_info!("acphal: DSP connected ({max_streams} streams, {max_channels} channels) – its commands are taken, nothing runs");
    }
    hr
}

/// XDspDisconnect(client handle)
pub unsafe extern "system" fn XDspDisconnect(handle: *mut c_void) -> HRESULT {
    dsp_disconnect_with(handle, Policy::from_env())
}

unsafe fn dsp_activate_with(
    client: *mut XDsp,
    params: *const XDspActivationParameters,
    status: *mut *mut XDspStatus,
    stream: *mut *mut c_void,
    p: Policy,
) -> HRESULT {
    if !status.is_null() {
        *status = std::ptr::null_mut();
    }
    if !stream.is_null() {
        *stream = std::ptr::null_mut();
    }
    if client.is_null() || params.is_null() || status.is_null() || stream.is_null() {
        return E_INVALIDARG;
    }
    let params = std::ptr::read_unaligned(params);
    let (process_type, channels, block_frames) = (params.process_type, params.channels, params.block_frames);
    let client = &*client;
    // the impulse response is complex float pairs, so its duration is floats / 2 / 48000
    let ir_seconds = if process_type == XDSP_CONVOLUTION { (params.impulse_floats as u64 / 2).div_ceil(48_000) as u32 } else { 0 };
    if p.dsp_limits {
        // the header fixes one processing type per stream, the block sizes per type, the channel
        // counts per type and the impulse response's home (xdspaudio.h:53-61, 190-198)
        let type_ok = (XDSP_CONVOLUTION..=XDSP_INVERSE_TRANSFORM).contains(&process_type);
        if !type_ok {
            return E_INVALIDARG;
        }
        let block_ok = match process_type {
            XDSP_CONVOLUTION => matches!(block_frames, 512 | 1024),
            XDSP_FORWARD_TRANSFORM | XDSP_INVERSE_TRANSFORM => matches!(block_frames, 512 | 1024 | 2048),
            _ => false,
        };
        if !block_ok {
            return E_INVALIDARG;
        }
        let channels_ok = if process_type == XDSP_CONVOLUTION { channels == 1 || channels == 2 } else { channels == 1 };
        if !channels_ok || channels > client.max_channels {
            return E_INVALIDARG;
        }
        if process_type != XDSP_CONVOLUTION && (params.impulse_floats != 0 || !params.impulse.is_null()) {
            return XDSP_E_INVALID_IMPULSE_RESPONSE_LENGTH;
        }
        let live = client.live();
        if live >= client.max_streams {
            return XDSP_E_NO_DEVICE_RESOURCES;
        }
        let registered: u32 = client.streams.lock().unwrap().iter().filter(|s| s.active).map(|s| s.ir_seconds).sum();
        if registered + ir_seconds > client.aggregate_ir_seconds {
            return XDSP_E_MAX_AGGREGATE_IMPULSE_RESPONSE_EXCEEDED;
        }
    }
    let mut list = client.streams.lock().unwrap();
    if list.iter().filter(|s| s.active).count() as u32 >= client.max_streams {
        return XDSP_E_NO_DEVICE_RESOURCES;
    }
    let build = || XDspStream {
        client: client as *const XDsp as *mut XDsp,
        ir_seconds,
        active: true,
        sequence: 0,
        status: XDspStatus::default(),
    };
    // a deactivated slot takes the next activation, so the list stays as small as the stream
    // limit and a status block a caller still holds never moves
    let handle = match list.iter_mut().find(|s| !s.active) {
        Some(slot) => {
            **slot = build();
            &mut **slot as *mut XDspStream
        }
        None => {
            list.push(Box::new(build()));
            &mut **list.last_mut().unwrap() as *mut XDspStream
        }
    };
    *status = &mut (*handle).status as *mut XDspStatus;
    *stream = handle as *mut c_void;
    S_OK
}

/// XDspActivate(client handle, &activation parameters, &status, &stream handle)
pub unsafe extern "system" fn XDspActivate(client: *mut c_void, params: *const XDspActivationParameters, status: *mut *mut XDspStatus, stream: *mut *mut c_void) -> HRESULT {
    let hr = dsp_activate_with(client as *mut XDsp, params, status, stream, Policy::from_env());
    if trace_command("dsp", 0xA0) {
        let (process_type, channels, block) = match params.as_ref() {
            Some(a) => { let a = std::ptr::read_unaligned(a as *const XDspActivationParameters); (a.process_type, a.channels, a.block_frames) }
            None => (0, 0, 0),
        };
        crate::xlog_info!("apu-trace: XDspActivate(type {process_type}, {channels} channels, {block} frames) -> {hr:#x}, status {status:p}, stream {stream:p}");
    }
    hr
}

/// XDspDeactivate(stream handle)
pub unsafe extern "system" fn XDspDeactivate(handle: *mut c_void) -> HRESULT {
    if handle.is_null() {
        return E_INVALIDARG;
    }
    let s = &mut *(handle as *mut XDspStream);
    let client = &*s.client;
    let mut list = client.streams.lock().unwrap();
    let found = list.iter_mut().find(|x| std::ptr::eq(&***x as *const XDspStream, handle as *const XDspStream));
    match found {
        Some(x) => {
            // "This call fails if not all submitted commands are processed" (xdspaudio.h:211-214):
            // every command here is finished when the submit returns, so this cannot be pending
            x.active = false;
            S_OK
        }
        None => E_INVALIDARG,
    }
}

unsafe fn dsp_submit_with(
    handle: *mut XDspStream,
    command: *const XDspCommandParams,
    envelope: *mut f32,
    sequence: *mut u32,
    p: Policy,
) -> HRESULT {
    if handle.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    let stream = &mut *handle;
    let client = &*stream.client;
    if p.dsp_limits {
        let command = std::ptr::read_unaligned(command);
        // "All memory pointers that are passed to XDSP API must be 16-byte aligned", and a
        // command's blocks come from the buffer the connect registered (xdspaudio.h:168-170, 88-91)
        let inside = |ptr: *mut f32| {
            let address = ptr as usize;
            address % 16 == 0 && address >= client.base && address.saturating_sub(client.base) < client.base_len as usize
        };
        if !stream.active {
            return E_INVALIDARG;
        }
        if !inside(command.output) || !inside(command.input) {
            return E_INVALIDARG;
        }
        if !envelope.is_null() && !inside(envelope) {
            return E_INVALIDARG;
        }
    }
    if stream.status.first_failed != 0 {
        // a stream in a failed state takes no more commands (xdspaudio.h:226-228)
        return XDSP_E_DEVICE_FATAL_ERROR;
    }
    stream.sequence += 1;
    if !sequence.is_null() {
        *sequence = stream.sequence;
    }
    // the engine is not modelled (nothing computes), so a command is finished when it is taken,
    // and the status says exactly that
    stream.status.last_submitted = stream.sequence;
    stream.status.last_processed = stream.sequence;
    S_OK
}

/// XDspSubmitCommand(stream handle, &command, &command sequence)
pub unsafe extern "system" fn XDspSubmitCommand(handle: *mut c_void, command: *const XDspCommandParams, sequence: *mut u32) -> HRESULT {
    dsp_submit_with(handle as *mut XDspStream, command, std::ptr::null_mut(), sequence, Policy::from_env())
}

/// XDspSubmitCommandWithEnvelope(stream handle, &command, envelope buffer, &command sequence)
pub unsafe extern "system" fn XDspSubmitCommandWithEnvelope(handle: *mut c_void, command: *const XDspCommandParams, envelope: *mut f32, sequence: *mut u32) -> HRESULT {
    dsp_submit_with(handle as *mut XDspStream, command, envelope, sequence, Policy::from_env())
}

pub fn exports() -> Vec<(&'static str, usize)> {
    crate::hle_exports![
        XDspConnect,
        XDspConnectWithMaximumStreamLimit,
        XDspDisconnect,
        XDspActivate,
        XDspDeactivate,
        XDspSubmitCommand,
        XDspSubmitCommandWithEnvelope,
        ApuCreateHeap,
        ApuAlloc,
        ApuFree,
        ApuMapVirtualAddress,
        ApuMapApuAddress,
        ApuIsVirtualAddressValid,
        ApuHeapGetState,
        AcpHalCreate,
        AcpHalAllocateShapeContexts,
        AcpHalReleaseShapeContexts,
        XApuConnect,
        XApuDisconnect,
        XApuEnqueueCommand,
        XApuDequeueResult,
        XApuGetResultCount,
        XApuGetUtilization,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_family_exports_every_name_the_three_libraries_export() {
        // GDK 261000, xbox\lib\x64: chad.lib (7), xapu.lib (6) and acphal.lib (10) are the whole
        // family, and the three DLLs route to this one module
        let names: Vec<&str> = exports().iter().map(|(n, _)| *n).collect();
        for name in [
            "XDspConnect",
            "XDspConnectWithMaximumStreamLimit",
            "XDspDisconnect",
            "XDspActivate",
            "XDspDeactivate",
            "XDspSubmitCommand",
            "XDspSubmitCommandWithEnvelope",
        ] {
            assert!(names.contains(&name), "chad.dll exports {name}");
        }
        for name in ["XApuConnect", "XApuDisconnect", "XApuEnqueueCommand", "XApuDequeueResult", "XApuGetResultCount", "XApuGetUtilization"] {
            assert!(names.contains(&name), "xapu.dll exports {name}");
        }
        for name in [
            "AcpHalCreate",
            "AcpHalAllocateShapeContexts",
            "AcpHalReleaseShapeContexts",
            "ApuAlloc",
            "ApuCreateHeap",
            "ApuFree",
            "ApuHeapGetState",
            "ApuIsVirtualAddressValid",
            "ApuMapApuAddress",
            "ApuMapVirtualAddress",
        ] {
            assert!(names.contains(&name), "acphal.dll exports {name}");
        }
        assert_eq!(names.iter().filter(|n| n.starts_with("XDsp")).count(), 7, "every chad.dll export");
        assert_eq!(names.len(), 23, "the three libraries' 23 exports, none invented");
    }

    #[test]
    fn the_gdk_structs_are_the_headers_layout() {
        // mf_x\dspaudio.h:53-61, 87-95, 97-104 and mf_x\xapu.h:251-275, all packed
        assert_eq!(std::mem::size_of::<XDspStatus>(), 16);
        assert_eq!(std::mem::size_of::<XDspActivationParameters>(), 28);
        assert_eq!(std::mem::size_of::<XDspCommandParams>(), 32);
        assert_eq!(std::mem::size_of::<XApuCommand>(), 24);
        assert_eq!(std::mem::size_of::<XApuResult>(), 80);
        assert_eq!(std::mem::size_of::<XApuProcess>(), 64);
        assert_eq!(std::mem::size_of::<XApuConnectInput>(), 24);
        assert_eq!(std::mem::size_of::<XApuConnectOutput>(), 16);
        assert_eq!(std::mem::size_of::<XApuActivate>(), 56);
        let activation = XDspActivationParameters {
            process_type: 0,
            options: 0,
            block_frames: 0,
            channels: 0,
            impulse_floats: 0,
            impulse: std::ptr::null_mut(),
        };
        let base = std::ptr::addr_of!(activation) as usize;
        assert_eq!(std::ptr::addr_of!(activation.block_frames) as usize - base, 8);
        assert_eq!(std::ptr::addr_of!(activation.channels) as usize - base, 12);
        assert_eq!(std::ptr::addr_of!(activation.impulse_floats) as usize - base, 16);
        assert_eq!(std::ptr::addr_of!(activation.impulse) as usize - base, 20);
        let command = XDspCommandParams { begin_scale: 1.0, end_scale: 1.0, input: std::ptr::null_mut(), output: std::ptr::null_mut(), multiplier: std::ptr::null_mut() };
        let cbase = std::ptr::addr_of!(command) as usize;
        assert_eq!(std::ptr::addr_of!(command.input) as usize - cbase, 8);
        assert_eq!(std::ptr::addr_of!(command.output) as usize - cbase, 16);
        assert_eq!(std::ptr::addr_of!(command.multiplier) as usize - cbase, 24);
    }

    #[test]
    fn the_dsp_writes_its_out_parameters_on_every_success() {
        unsafe {
            // XDspActivate hands back the status block *and* the stream handle (xdspaudio.h:204-208)
            let mut base = vec![0f32; XDSP_MIN_BASE_BUFFER as usize / 4];
            let mut h = std::ptr::null_mut();
            assert_eq!(XDspConnect(base.as_mut_ptr(), XDSP_MIN_BASE_BUFFER, 0, &mut h), S_OK);
            assert!(!h.is_null());
            let mut status: *mut XDspStatus = 0x1 as *mut _;
            let mut stream = 0x1 as *mut c_void;
            assert_eq!(XDspActivate(h, std::ptr::null(), &mut status, &mut stream), E_INVALIDARG);
            assert!(status.is_null() && stream.is_null(), "a failed activate zeroes both out-pointers");
            let params = XDspActivationParameters { process_type: XDSP_CONVOLUTION, options: 0, block_frames: 512, channels: 1, impulse_floats: 0, impulse: std::ptr::null_mut() };
            assert_eq!(XDspActivate(h, &params, &mut status, &mut stream), S_OK);
            assert!(!status.is_null() && !stream.is_null());
            assert_eq!(*status, XDspStatus::default());
            // the sequence starts at one and counts up; the status follows it (xdspaudio.h:222-224)
            let command = XDspCommandParams { begin_scale: 1.0, end_scale: 1.0, input: base.as_mut_ptr(), output: base.as_mut_ptr().add(4096), multiplier: std::ptr::null_mut() };
            let mut seq = 0;
            assert_eq!(XDspSubmitCommand(stream, &command, &mut seq), S_OK);
            assert_eq!(seq, 1);
            assert_eq!(XDspSubmitCommand(stream, &command, &mut seq), S_OK);
            assert_eq!(seq, 2);
            assert_eq!((*status).last_submitted, 2);
            assert_eq!((*status).last_processed, 2);
            assert_eq!((*status).first_failed, 0);
            assert_eq!((*status).result, S_OK);
            // the envelope entry point is the same command with the gain buffer (xdspaudio.h:271-275)
            let mut envelope_seq = 0;
            assert_eq!(XDspSubmitCommandWithEnvelope(stream, &command, std::ptr::null_mut(), &mut envelope_seq), S_OK);
            assert_eq!(envelope_seq, 3);
            assert_eq!((*status).last_submitted, 3);
            assert_eq!(XDspDeactivate(stream), S_OK);
            assert_eq!(XDspDisconnect(h), S_OK);
            // the handles a null argument gets
            assert_eq!(XDspSubmitCommand(std::ptr::null_mut(), &command, &mut seq), E_INVALIDARG);
            assert_eq!(XDspSubmitCommand(stream, std::ptr::null(), &mut seq), E_INVALIDARG);
            assert_eq!(XDspDeactivate(std::ptr::null_mut()), E_INVALIDARG);
            assert_eq!(XDspDisconnect(std::ptr::null_mut()), E_INVALIDARG);
        }
    }

    #[test]
    fn the_dsp_answers_the_documented_rejections() {
        unsafe {
            let mut base = vec![0f32; XDSP_MIN_BASE_BUFFER as usize / 4];
            let mut h = 0x1 as *mut c_void;
            // maximumChannelCount is 1 or 2 (xdspaudio.h:162)
            assert_eq!(dsp_connect_with(base.as_mut_ptr(), XDSP_MIN_BASE_BUFFER, 2, 2, 3, &mut h, Policy::DOCUMENTED), E_INVALIDARG);
            assert!(h.is_null(), "a failed connect leaves no handle");
            // the base buffer's documented floor (xdspaudio.h:127)
            assert_eq!(dsp_connect_with(base.as_mut_ptr(), 0x100, 2, 2, 2, &mut h, Policy::DOCUMENTED), E_INVALIDARG);
            assert_eq!(dsp_connect_with(base.as_mut_ptr(), XDSP_MIN_BASE_BUFFER, 2, 1, 2, &mut h, Policy::DOCUMENTED), S_OK);
            let client = h as *mut XDsp;
            let mut status = std::ptr::null_mut();
            let mut stream = std::ptr::null_mut();
            // a transform activation carries no impulse response (xdspaudio.h:60-61)
            let fft = XDspActivationParameters { process_type: XDSP_FORWARD_TRANSFORM, options: 0, block_frames: 1024, channels: 1, impulse_floats: 2048, impulse: base.as_mut_ptr() };
            assert_eq!(dsp_activate_with(client, &fft, &mut status, &mut stream, Policy::DOCUMENTED), XDSP_E_INVALID_IMPULSE_RESPONSE_LENGTH);
            assert!(status.is_null() && stream.is_null());
            // a convolution block size the header does not list (xdspaudio.h:53-57)
            let bad_block = XDspActivationParameters { process_type: XDSP_CONVOLUTION, block_frames: 4096, channels: 2, impulse_floats: 0, impulse: std::ptr::null_mut(), options: 0 };
            assert_eq!(dsp_activate_with(client, &bad_block, &mut status, &mut stream, Policy::DOCUMENTED), E_INVALIDARG);
            // a stream past the client's maximumStreamCount (xdspaudio.h:159-160)
            let conv = XDspActivationParameters { process_type: XDSP_CONVOLUTION, options: 0, block_frames: 512, channels: 2, impulse_floats: 0, impulse: std::ptr::null_mut() };
            assert_eq!(dsp_activate_with(client, &conv, &mut status, &mut stream, Policy::DOCUMENTED), S_OK);
            let first = stream as *mut XDspStream;
            let mut status2 = std::ptr::null_mut();
            let mut stream2 = std::ptr::null_mut();
            assert_eq!(dsp_activate_with(client, &conv, &mut status2, &mut stream2, Policy::DOCUMENTED), XDSP_E_NO_DEVICE_RESOURCES);
            assert!(stream2.is_null());
            // a command's blocks come from the registered base buffer (xdspaudio.h:88-91)
            let inside = XDspCommandParams { begin_scale: 1.0, end_scale: 1.0, input: base.as_mut_ptr(), output: base.as_mut_ptr().add(1024), multiplier: std::ptr::null_mut() };
            let outside = XDspCommandParams { begin_scale: 1.0, end_scale: 1.0, input: base.as_mut_ptr(), output: 0x1000 as *mut f32, multiplier: std::ptr::null_mut() };
            let mut seq = 0;
            assert_eq!(dsp_submit_with(first, &inside, std::ptr::null_mut(), &mut seq, Policy::DOCUMENTED), S_OK);
            assert_eq!(dsp_submit_with(first, &outside, std::ptr::null_mut(), &mut seq, Policy::DOCUMENTED), E_INVALIDARG);
            // a disconnect with a live stream is refused, then accepted after the deactivate
            assert_eq!(dsp_disconnect_with(h, Policy::DOCUMENTED), XDSP_E_NOT_ALL_HANDLES_DEACTIVATED);
            assert_eq!(XDspDeactivate(first as *mut c_void), S_OK);
            assert_eq!(dsp_submit_with(first, &inside, std::ptr::null_mut(), &mut seq, Policy::DOCUMENTED), E_INVALIDARG, "a deactivated stream takes no commands");
            assert_eq!(dsp_disconnect_with(h, Policy::DOCUMENTED), S_OK);
        }
    }

    #[test]
    fn the_xapu_codes_are_the_headers_values() {
        // GDK 261000, mf_x\xapu.h:16-24 (facility 0xAC8, severity error)
        assert_eq!(XAPU_E_QUEUE_FULL, 0x8AC8_1000_u32 as i32);
        assert_eq!(XAPU_E_PENDING_RESULTS, 0x8AC8_1001_u32 as i32);
        assert_eq!(XAPU_E_INVALID_COMMAND, 0x8AC8_1002_u32 as i32);
        assert_eq!(XAPU_E_INVALID_STREAM_INDEX, 0x8AC8_1003_u32 as i32);
        assert_eq!(XAPU_E_NO_DEVICE_RESOURCES, 0x8AC8_1004_u32 as i32);
        assert_eq!(XAPU_E_ALREADY_ACTIVE, 0x8AC8_1005_u32 as i32);
        assert_eq!(XAPU_E_BUFFER_TOO_SMALL, 0x8AC8_1006_u32 as i32);
        assert_eq!(XAPU_E_PROCESSING_ERROR, 0x8AC8_1007_u32 as i32);
        assert_eq!(XAPU_E_BAD_OPUS_PACKET, 0x8AC8_1008_u32 as i32);
        // …and the command types, options and state flags they are answered against
        assert_eq!((XAPU_ACTIVATE, XAPU_DEACTIVATE, XAPU_PROCESS, XAPU_NOTIFY, XAPU_RESET), (1, 2, 3, 4, 5));
        assert_eq!((XAPU_OPTION_SIGNAL_ON_COMPLETION, XAPU_OPTION_FLUSH, XAPU_OPTION_DECODER), (1, 2, 4));
        assert_eq!((XAPU_STATE_OUTPUT_READY, XAPU_STATE_NEED_MORE_INPUT, XAPU_STATE_MORE_OUTPUT_AVAILABLE), (1, 2, 4));
    }

    #[test]
    fn the_converter_releases_whole_blocks_and_flush_releases_the_rest() {
        assert_eq!(convert_release(0, 512, false), 0);
        assert_eq!(convert_release(100, 512, false), 0);
        assert_eq!(convert_release(512, 512, false), 512);
        assert_eq!(convert_release(1000, 512, false), 512);
        assert_eq!(convert_release(100, 512, true), 100);
        assert_eq!(convert_release(0, 0, true), 0);
    }

    /// a Process command as a title builds it: `frames` frames of interleaved float32 in, the same
    /// number per channel of room out
    fn process_command(stream: u32, frames: u32, input: *mut c_void, output: *mut c_void, output_bytes: u32, flush: bool) -> XApuProcess {
        XApuProcess {
            id: XApuCommand { kind: XAPU_PROCESS, stream, sequence: 0, options: if flush { XAPU_OPTION_FLUSH } else { 0 }, context: std::ptr::null_mut() },
            ramp: 0.0,
            pitch: 1.0,
            first_frame: 0,
            frames,
            input_bytes: frames * 8,
            input,
            output_bytes,
            output,
        }
    }

    #[test]
    fn the_decoder_command_state_answers_the_documented_cases() {
        unsafe {
            let input = XApuConnectInput { process: XAPU_DECODE_OPUS, streams: 2, commands_per_stream: 8, data_bytes: 0, frames_per_output: 960, options: 0 };
            let mut out = XApuConnectOutput { data: std::ptr::null_mut(), ready: std::ptr::null_mut() };
            let mut h = std::ptr::null_mut();
            assert_eq!(xapu_connect_with(&input, &mut out, &mut h, |sz, al| alloc_aligned(sz, al), || 0, Policy::DOCUMENTED), S_OK);
            let mut n = 0;
            let none = XApuCommand { kind: 0, stream: 0, sequence: 0, options: 0, context: std::ptr::null_mut() };
            assert_eq!(xapu_enqueue_with(h, &none, &mut n, Policy::DOCUMENTED), XAPU_E_INVALID_COMMAND, "XApuCommandType::None");
            let past = XApuCommand { kind: XAPU_RESET + 1, ..none };
            assert_eq!(xapu_enqueue_with(h, &past, &mut n, Policy::DOCUMENTED), XAPU_E_INVALID_COMMAND);
            let wrong = XApuCommand { kind: XAPU_NOTIFY, stream: 2, ..none };
            assert_eq!(xapu_enqueue_with(h, &wrong, &mut n, Policy::DOCUMENTED), XAPU_E_INVALID_STREAM_INDEX);
            let activate = XApuActivate {
                id: XApuCommand { kind: XAPU_ACTIVATE, stream: 0, sequence: 0, options: 0, context: std::ptr::null_mut() },
                channels: 2,
                initialize_data_length: 0,
                initialize_data: std::ptr::null_mut(),
                start_pitch: 1.0,
                processing_buffer_length: 0,
                processing_buffer: std::ptr::null_mut(),
            };
            assert_eq!(xapu_enqueue_with(h, &activate as *const _ as *const XApuCommand, &mut n, Policy::DOCUMENTED), S_OK);
            assert_eq!(xapu_enqueue_with(h, &activate as *const _ as *const XApuCommand, &mut n, Policy::DOCUMENTED), XAPU_E_ALREADY_ACTIVE);
            // Reset puts an activated stream back; an inactive one has nothing to reset
            let reset = XApuCommand { kind: XAPU_RESET, stream: 1, sequence: 0, options: 0, context: std::ptr::null_mut() };
            assert_eq!(xapu_enqueue_with(h, &reset, &mut n, Policy::DOCUMENTED), XAPU_E_INVALID_COMMAND);
            let reset_active = XApuCommand { stream: 0, options: XAPU_OPTION_DECODER, ..reset };
            assert_eq!(xapu_enqueue_with(h, &reset_active, &mut n, Policy::DOCUMENTED), S_OK);
            // Notify is a result-only command: S_OK, no output, and the id it carried comes back
            let notify = XApuCommand { kind: XAPU_NOTIFY, stream: 0, sequence: 7, options: 0, context: std::ptr::null_mut() };
            assert_eq!(xapu_enqueue_with(h, &notify, &mut n, Policy::DOCUMENTED), S_OK);
            let mut r: XApuResult = std::mem::zeroed();
            assert_eq!(XApuDequeueResult(h, &mut r), S_OK);
            let (kind, sequence) = (r.id.kind, r.id.sequence);
            assert_eq!((kind, sequence), (XAPU_ACTIVATE, 0), "the Activate result first");
            assert_eq!(XApuDequeueResult(h, &mut r), S_OK);
            let (kind, sequence, state, frames, error) = (r.id.kind, r.id.sequence, r.state, r.frames, r.error);
            assert_eq!((kind, sequence), (XAPU_RESET, 0));
            assert_eq!((state, frames, error), (0, 0, S_OK));
            assert_eq!(XApuDequeueResult(h, &mut r), S_OK);
            let (kind, sequence, state, frames, error) = (r.id.kind, r.id.sequence, r.state, r.frames, r.error);
            assert_eq!((kind, sequence), (XAPU_NOTIFY, 7), "the Notify result is its notification");
            assert_eq!((state, frames, error), (0, 0, S_OK));
            // a disconnect with a result left in the queue reports it (xapu.h:315-317)
            assert_eq!(xapu_enqueue_with(h, &notify, &mut n, Policy::DOCUMENTED), S_OK);
            assert_eq!(xapu_disconnect_with(h, Policy::DOCUMENTED), XAPU_E_PENDING_RESULTS);
            // the device hands out 256 streams across its clients (xapu.h:16-28, XAPU_E_NO_DEVICE_RESOURCES)
            let too_many = XApuConnectInput { streams: XAPU_DEVICE_STREAMS + 1, ..input };
            let mut big_out = XApuConnectOutput { data: std::ptr::null_mut(), ready: std::ptr::null_mut() };
            let mut big = 0x1 as *mut c_void;
            assert_eq!(xapu_connect_with(&too_many, &mut big_out, &mut big, |sz, al| alloc_aligned(sz, al), || 0, Policy::DOCUMENTED), XAPU_E_NO_DEVICE_RESOURCES);
            assert!(big.is_null() && { big_out.data }.is_null() && { big_out.ready }.is_null());
        }
    }

    #[test]
    fn the_decoder_queue_bound_is_the_headers_limit() {
        unsafe {
            // maxQueuedCommandsPerStream is 1..16 (xapu.h:103) and a command past it answers
            // XAPU_E_QUEUE_FULL until a result is dequeued (xapu.h:330)
            let input = XApuConnectInput { process: XAPU_DECODE_OPUS, streams: 1, commands_per_stream: 1, data_bytes: 0, frames_per_output: 960, options: 0 };
            let mut out = XApuConnectOutput { data: std::ptr::null_mut(), ready: std::ptr::null_mut() };
            let mut h = std::ptr::null_mut();
            assert_eq!(xapu_connect_with(&input, &mut out, &mut h, |sz, al| alloc_aligned(sz, al), || 0, Policy::DOCUMENTED), S_OK);
            let mut n = 0;
            let notify = XApuCommand { kind: XAPU_NOTIFY, stream: 0, sequence: 1, options: 0, context: std::ptr::null_mut() };
            assert_eq!(xapu_enqueue_with(h, &notify, &mut n, Policy::DOCUMENTED), S_OK);
            assert_eq!(n, 1, "the session's first command");
            assert_eq!(xapu_enqueue_with(h, &notify, &mut n, Policy::DOCUMENTED), XAPU_E_QUEUE_FULL);
            let mut r: XApuResult = std::mem::zeroed();
            assert_eq!(XApuDequeueResult(h, &mut r), S_OK);
            assert_eq!(xapu_enqueue_with(h, &notify, &mut n, Policy::DOCUMENTED), S_OK);
            assert_eq!(n, 2, "the out-parameter is the session total, not the queue depth");
            let mut total = 0;
            assert_eq!(xapu_result_count(h, &mut total, Policy::DOCUMENTED), 1, "one result in the queue");
            assert_eq!(total, 2, "two results produced since the connect");
            // the queue depth is still the observed answer with the switch off
            let mut observed = 0;
            assert_eq!(xapu_result_count(h, &mut observed, Policy::OBSERVED), 1);
            assert_eq!(observed, 1);
            assert_eq!(xapu_disconnect_with(h, Policy::DOCUMENTED), XAPU_E_PENDING_RESULTS);
            // with the switch off a zero-length queue is unbounded, as it was
            let input0 = XApuConnectInput { commands_per_stream: 0, ..input };
            assert_eq!(xapu_connect_with(&input0, &mut out, &mut h, |sz, al| alloc_aligned(sz, al), || 0, Policy::OBSERVED), S_OK);
            let hal = &*(h as *const XApu);
            assert_eq!(hal.queued_per_stream, 1, "the bound is clamped into 1..16");
            assert_eq!(xapu_disconnect_with(h, Policy::OBSERVED), S_OK);
        }
    }

    #[test]
    fn the_converter_reports_its_held_frames_and_flushes_them() {
        unsafe {
            // A ConvertPCM client: its input is PCM float, so the held frames come from the input
            // alone and no Opus decoder is needed to test the residual contract (xapu.h:255-263)
            let input = XApuConnectInput { process: XAPU_CONVERT_PCM, streams: 1, commands_per_stream: 8, data_bytes: 0, frames_per_output: 512, options: 0 };
            let mut out = XApuConnectOutput { data: std::ptr::null_mut(), ready: std::ptr::null_mut() };
            let mut h = std::ptr::null_mut();
            assert_eq!(xapu_connect_with(&input, &mut out, &mut h, |sz, al| alloc_aligned(sz, al), || 0, Policy::DOCUMENTED), S_OK);
            let activate = XApuActivate {
                id: XApuCommand { kind: XAPU_ACTIVATE, stream: 0, sequence: 0, options: 0, context: std::ptr::null_mut() },
                channels: 2,
                initialize_data_length: 0,
                initialize_data: std::ptr::null_mut(),
                start_pitch: 1.0,
                processing_buffer_length: 0,
                processing_buffer: std::ptr::null_mut(),
            };
            let mut n = 0;
            assert_eq!(xapu_enqueue_with(h, &activate as *const _ as *const XApuCommand, &mut n, Policy::DOCUMENTED), S_OK);
            let mut r: XApuResult = std::mem::zeroed();
            assert_eq!(XApuDequeueResult(h, &mut r), S_OK);

            // 100 frames in, no full block: nothing leaves and the converter says it holds 100
            let mut first = vec![0.25f32; 100 * 2];
            let mut pcm_out = vec![0.0f32; 512 * 2];
            let p = process_command(0, 100, first.as_mut_ptr() as *mut c_void, pcm_out.as_mut_ptr() as *mut c_void, (512 * 8) as u32, false);
            assert_eq!(xapu_enqueue_with(h, &p as *const _ as *const XApuCommand, &mut n, Policy::DOCUMENTED), S_OK);
            assert_eq!(XApuDequeueResult(h, &mut r), S_OK);
            let (state, data, frames) = (r.state, r.state_data, r.frames);
            assert_eq!(frames, 0);
            assert_eq!(state, XAPU_STATE_NEED_MORE_INPUT | XAPU_STATE_MORE_OUTPUT_AVAILABLE);
            assert_eq!(data & 0xFFFF, 100, "stateData[0]: frames converted and stored");
            assert_eq!(pcm_out[0], 0.0, "no block released yet");

            // 412 more fill the block: 512 frames leave and nothing is held
            let mut second = vec![0.5f32; 412 * 2];
            let p = process_command(0, 412, second.as_mut_ptr() as *mut c_void, pcm_out.as_mut_ptr() as *mut c_void, (512 * 8) as u32, false);
            assert_eq!(xapu_enqueue_with(h, &p as *const _ as *const XApuCommand, &mut n, Policy::DOCUMENTED), S_OK);
            assert_eq!(XApuDequeueResult(h, &mut r), S_OK);
            let (state, data, frames) = (r.state, r.state_data, r.frames);
            assert_eq!(frames, 512);
            assert_eq!(state, XAPU_STATE_OUTPUT_READY | XAPU_STATE_NEED_MORE_INPUT);
            assert_eq!(data & 0xFFFF, 0);
            assert_eq!((pcm_out[198], pcm_out[200]), (0.25, 0.5), "100 held frames then 412 new ones");

            // a partial block the converter keeps, then Flush releasing it with no input at all
            let mut third = vec![0.75f32; 30 * 2];
            let p = process_command(0, 30, third.as_mut_ptr() as *mut c_void, pcm_out.as_mut_ptr() as *mut c_void, (512 * 8) as u32, false);
            assert_eq!(xapu_enqueue_with(h, &p as *const _ as *const XApuCommand, &mut n, Policy::DOCUMENTED), S_OK);
            assert_eq!(XApuDequeueResult(h, &mut r), S_OK);
            assert_eq!((r.frames, r.state_data & 0xFFFF), (0, 30));
            let p = process_command(0, 0, std::ptr::null_mut(), pcm_out.as_mut_ptr() as *mut c_void, (512 * 8) as u32, true);
            assert_eq!(xapu_enqueue_with(h, &p as *const _ as *const XApuCommand, &mut n, Policy::DOCUMENTED), S_OK);
            assert_eq!(XApuDequeueResult(h, &mut r), S_OK);
            let (state, data, frames) = (r.state, r.state_data, r.frames);
            assert_eq!(frames, 30, "Flush releases the partial block (xapu.h:63-64)");
            assert_eq!(state, XAPU_STATE_OUTPUT_READY | XAPU_STATE_NEED_MORE_INPUT);
            assert_eq!(data & 0xFFFF, 0);
            assert_eq!(pcm_out[0], 0.75);

            // a block that cannot fit the command's buffer is an answer, not a silent truncation
            let mut fourth = vec![1.0f32; 512 * 2];
            let p = process_command(0, 512, fourth.as_mut_ptr() as *mut c_void, pcm_out.as_mut_ptr() as *mut c_void, 64, false);
            assert_eq!(xapu_enqueue_with(h, &p as *const _ as *const XApuCommand, &mut n, Policy::DOCUMENTED), S_OK);
            assert_eq!(XApuDequeueResult(h, &mut r), S_OK);
            let (error, frames, data) = (r.error, r.frames, r.state_data);
            assert_eq!(error, XAPU_E_BUFFER_TOO_SMALL);
            assert_eq!((frames, data & 0xFFFF), (0, 0), "the input is not consumed");
            assert_eq!(xapu_disconnect_with(h, Policy::DOCUMENTED), S_OK);
        }
    }

    #[test]
    fn apu_memory_maps_both_ways() {
        unsafe {
            let map: extern "system" fn(*const c_void) -> u32 = ApuMapVirtualAddress;
            let (mut va, mut apu) = (std::ptr::null_mut(), 0u32);
            assert_eq!(ApuAlloc(&mut va, &mut apu, 0x3000, 0x2_0000, 0), S_OK);
            assert_eq!(va as usize % 0x2_0000, 0, "alignment above 64 KiB");
            assert_eq!(ApuMapApuAddress(apu + 0x10) as usize, va as usize + 0x10);
            let interior = va.cast::<u8>().add(0x20);
            interior.cast::<u32>().write(0xa5a5_a5a5);
            assert_eq!(map(interior.cast()), apu + 0x20);
            assert_eq!(interior.cast::<u32>().read(), 0xa5a5_a5a5);
            assert_eq!(ApuIsVirtualAddressValid(va, 0x2_0000), 1);
            assert_eq!(ApuIsVirtualAddressValid(interior.cast(), 0), 1);
            assert_eq!(ApuIsVirtualAddressValid(interior.cast(), 0x40), 0);
            assert_eq!(map(va.cast::<u8>().add(0x3000).cast()), 0);
            assert_eq!(ApuFree(va), S_OK);
            assert!(ApuMapApuAddress(apu).is_null());
        }
    }

    #[test]
    fn hal_pop_returns_a_full_width_bool() {
        unsafe {
            let mut raw = std::ptr::null_mut();
            assert_eq!(AcpHalCreate(&mut raw), S_OK);
            let hal = raw.cast::<Hal>();
            let vtable = (*hal).vtable;
            let disconnect: unsafe extern "system" fn(*mut Hal) -> HRESULT =
                std::mem::transmute(vtable.add(1).read());
            let pop: unsafe extern "system" fn(*mut Hal, *mut Message) -> i32 =
                std::mem::transmute(vtable.add(3).read());
            let release: unsafe extern "system" fn(*mut Hal) =
                std::mem::transmute(vtable.add(5).read());
            let mut message = Message::default();
            assert_eq!(pop(hal, &mut message), 0);
            assert_eq!(disconnect(hal), S_OK);
            assert_eq!(pop(hal, std::ptr::null_mut()), 0);
            assert_eq!(pop(hal, &mut message), 1);
            assert_eq!(message.kind, MSG_DISCONNECTED);
            assert_eq!(pop(hal, &mut message), 0);
            release(hal);
        }
    }

    #[test]
    fn the_acp_command_answers_its_completion_word() {
        unsafe {
            let mut raw = std::ptr::null_mut();
            assert_eq!(AcpHalCreate(&mut raw), S_OK);
            let hal = raw.cast::<Hal>();
            let mut va = std::ptr::null_mut();
            let mut apu = 0u32;
            assert_eq!(ApuAlloc(&mut va, &mut apu, 0x1000, 0x1000, 0), S_OK);
            // "numCommands … must be > 0": zero is E_INVALIDARG (acphal.h, IAcpHal::Connect)
            assert_eq!(hal_connect_with(hal, 0, 8, Policy::DOCUMENTED), E_INVALIDARG);
            assert_eq!(hal_connect_with(hal, 0, 8, Policy::OBSERVED), S_OK);
            assert_eq!(hal_connect_with(hal, 8, 8, Policy::DOCUMENTED), S_OK);
            let word = va as *mut u32;
            word.write(0);
            // the fifth argument is the completion word's APU address, not a size
            assert_eq!(hal_submit_with(hal, 2, 0xF0F0_F0F0, 0, std::ptr::null(), apu, Policy::OBSERVED), S_OK);
            assert_eq!(word.read(), 0, "the observed path leaves the word alone");
            assert_eq!(hal_submit_with(hal, 2, 0xF0F0_F0F0, 0, std::ptr::null(), apu, Policy::DOCUMENTED), S_OK);
            assert_eq!(word.read(), 1, "the documented path sets it when the command completes");
            assert_eq!(ApuFree(va), S_OK);
            drop(Box::from_raw(hal));
        }
    }

    #[test]
    fn channel_acknowledges_and_ticks() {
        let t0 = Instant::now();
        let mut c = Channel::default();
        assert!(!c.submit(7), "not connected yet");
        c.connect(t0);
        assert!(c.submit(7));
        assert!(c.submit(0), "id 0: no message");
        assert_eq!(c.count(t0), 1);
        assert_eq!(c.pop(t0), Some(Message { kind: MSG_COMMAND_DONE, id: 7, ..Default::default() }));
        assert_eq!(c.pop(t0), None, "no frame due yet");
        let later = t0 + std::time::Duration::from_millis(8);
        assert_eq!(c.pop(later).map(|m| m.kind), Some(MSG_AUDIO_FRAME));
        c.disconnect();
        assert_eq!(c.pop(later).map(|m| m.kind), Some(MSG_DISCONNECTED));
    }

    #[test]
    fn reconnect_clears_old_messages_and_restarts_the_frame_clock() {
        use std::time::Duration;
        let start = Instant::now();
        let mut c = Channel::default();
        c.connect(start);
        assert!(c.submit(1));
        c.disconnect();

        let again = start + Duration::from_secs(1);
        c.connect(again);
        assert_eq!(c.count(again), 0);
        assert_eq!(c.pop(again), None);
        assert_eq!(c.pop(again + Duration::from_nanos(2_666_666)).unwrap().kind, MSG_AUDIO_FRAME);
    }

    #[test]
    fn frames_follow_the_sample_clock_with_bounded_catchup() {
        use std::time::Duration;
        let start = Instant::now();
        let mut c = Channel::default();
        c.connect(start);
        for index in 1..=375 {
            let due = start + Duration::from_nanos(index * 1_000_000_000 / 375);
            assert_eq!(c.count(due - Duration::from_nanos(1)), 0);
            assert_eq!(c.pop(due).unwrap().kind, MSG_AUDIO_FRAME);
        }

        let late = start + Duration::from_secs(10);
        for _ in 0..MAX_CATCHUP_FRAMES {
            assert_eq!(c.pop(late).unwrap().kind, MSG_AUDIO_FRAME);
        }
        assert_eq!(c.pop(late), None);
        assert_eq!(c.pop(late + Duration::from_nanos(2_666_666)).unwrap().kind, MSG_AUDIO_FRAME);
    }

    #[test]
    fn decoder_returns_silence() {
        unsafe {
            let input = XApuConnectInput { process: 1, streams: 2, commands_per_stream: 4, data_bytes: 0, frames_per_output: 256, options: 0 };
            let mut out = XApuConnectOutput { data: std::ptr::null_mut(), ready: std::ptr::null_mut() };
            let mut h = std::ptr::null_mut();
            assert_eq!(XApuConnect(&input, &mut out, &mut h), S_OK);
            let mut buf = vec![0xAAu8; 4096];
            let p = XApuProcess {
                id: XApuCommand { kind: XAPU_PROCESS, stream: 1, sequence: 1, options: 0, context: std::ptr::null_mut() },
                ramp: 0.0,
                pitch: 1.0,
                first_frame: 0,
                frames: 0,
                input_bytes: 0,
                input: std::ptr::null_mut(),
                output_bytes: buf.len() as u32,
                output: buf.as_mut_ptr() as *mut c_void,
            };
            let mut n = 0;
            assert_eq!(XApuEnqueueCommand(h, &p as *const _ as *const XApuCommand, &mut n), S_OK);
            assert_eq!(n, 1);
            assert_eq!(XApuGetResultCount(h, std::ptr::null_mut()), 1);
            let mut r: XApuResult = std::mem::zeroed();
            assert_eq!(XApuDequeueResult(h, &mut r), S_OK);
            let frames = r.frames;
            assert_eq!(frames, 256, "frames_per_output, stereo floats");
            assert!(buf[..256 * 8].iter().all(|&b| b == 0) && buf[256 * 8] == 0xAA);
            assert_eq!(XApuDequeueResult(h, &mut r), XAPU_E_PENDING_RESULTS);
            assert_eq!(XApuDisconnect(h), S_OK);
        }
    }

    #[test]
    fn apu_address_prevents_overflow_overlap_and_rejects_null_va() {
        // u32::MAX cannot fit within [APU_BASE, 4 GiB) without wrapping.
        let mut apu = Apu { regions: Vec::new(), next: 0x1000_0000 };
        assert_eq!(apu.address(0x1_0000_0000, u32::MAX, false, 0x1000), None);

        // Near the 4 GiB boundary: a region that would cross u32::MAX wraps to APU_BASE without
        // overlapping an existing live region at APU_BASE.
        let first = apu.address(0x2_0000_0000, 0x2000, false, 0x1000).unwrap();
        assert_eq!(first, 0x1000_0000);
        apu.next = 0xFFFF_F000;
        let second = apu.address(0x3_0000_0000, 0x2000, false, 0x1000).unwrap();
        assert_eq!(second, 0x1000_2000, "wrapped range must skip past live region at APU_BASE");

        // Owned allocation must register its own entry even if an unowned mapping covers the VA.
        let owned = apu.address(0x2_0000_0000, 0x1000, true, 0x2_0000).unwrap();
        assert_eq!(owned, 0x1002_0000);
        assert!(apu.regions.iter().any(|r| r.apu == owned && r.owned));
        assert_eq!(ApuMapVirtualAddress(std::ptr::null()), 0);
        assert_eq!(ApuIsVirtualAddressValid(std::ptr::null(), 0), 0);
    }

    #[test]
    fn shape_contexts_overflow_and_partial_failure_roll_back() {
        unsafe {
            // Overflow on counts[1] * CONTEXT_BYTES fails cleanly without allocating slot 0.
            let mut c = ShapeContexts {
                counts: [4, u32::MAX / CONTEXT_BYTES + 1, 0, 0, 0],
                reserved: 0,
                contexts: [0x1234 as *mut c_void; 5],
            };
            assert_eq!(AcpHalAllocateShapeContexts(&mut c), E_OUTOFMEMORY);
            assert!(c.contexts.iter().all(|p| p.is_null()));

            // Partial failure after slot 0 allocated via real ApuAlloc rolls back slot 0.
            let mut first_apu = 0u32;
            let mut c2 = ShapeContexts {
                counts: [4, 4, 0, 0, 0],
                reserved: 0,
                contexts: [0x1234 as *mut c_void; 5],
            };
            let hr = allocate_shape_contexts_with(&mut c2, |idx, bytes| {
                if idx == 0 {
                    let mut va = std::ptr::null_mut();
                    let hr = ApuAlloc(&mut va, &mut first_apu, bytes, 256, 0);
                    assert_eq!(hr, S_OK);
                    Ok(va)
                } else {
                    Err(E_OUTOFMEMORY)
                }
            });
            assert_eq!(hr, E_OUTOFMEMORY);
            assert!(c2.contexts.iter().all(|p| p.is_null()));
            assert!(ApuMapApuAddress(first_apu).is_null(), "slot 0 must be freed on rollback");

            // Success followed by a failed replacement preserves the live allocation;
            // a subsequent successful replacement frees the prior allocation cleanly.
            let mut c3 = ShapeContexts { counts: [2, 0, 0, 0, 0], reserved: 0, contexts: [std::ptr::null_mut(); 5] };
            assert_eq!(AcpHalAllocateShapeContexts(&mut c3), S_OK);
            let old_va = c3.contexts[0];
            assert!(!old_va.is_null());
            let old_apu = ApuMapVirtualAddress(old_va);
            assert_ne!(old_apu, 0);
            assert_eq!(ApuMapVirtualAddress(old_va.cast::<u8>().add(127).cast()), old_apu + 127);

            let mut failed_replace = ShapeContexts { counts: [4, 0, 0, 0, 0], reserved: 0, contexts: [std::ptr::null_mut(); 5] };
            assert_eq!(allocate_shape_contexts_with(&mut failed_replace, |_, _| Err(E_OUTOFMEMORY)), E_OUTOFMEMORY);
            assert_eq!(ApuMapApuAddress(old_apu), old_va, "failed replacement must preserve prior live allocation");

            let mut c4 = ShapeContexts { counts: [3, 0, 0, 0, 0], reserved: 0, contexts: [std::ptr::null_mut(); 5] };
            assert_eq!(AcpHalAllocateShapeContexts(&mut c4), S_OK);
            assert!(!c4.contexts[0].is_null());
            assert!(ApuMapApuAddress(old_apu).is_null(), "prior SHAPE context allocation must be freed on replace");
            assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
        }
    }

    #[test]
    fn xapu_connect_returns_oom_and_cleans_up_on_failure() {
        use windows_sys::Win32::System::Memory::{VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_FREE};
        unsafe {
            let input = XApuConnectInput { process: 1, streams: 2, commands_per_stream: 4, data_bytes: 0x1000, frames_per_output: 256, options: 8 };
            let sentinel = 0x1234 as *mut c_void;

            // Data allocation failure returns E_OUTOFMEMORY and clears output + handle.
            let mut out = XApuConnectOutput { data: sentinel, ready: sentinel };
            let mut h = sentinel;
            let hr = xapu_connect_with(&input, &mut out, &mut h, |_, _| None, || unreachable!(), Policy::OBSERVED);
            assert_eq!(hr, E_OUTOFMEMORY);
            assert!(h.is_null());
            assert!({ out.data }.is_null() && { out.ready }.is_null());

            // Event creation failure frees the allocated data buffer and returns E_OUTOFMEMORY.
            let mut out2 = XApuConnectOutput { data: sentinel, ready: sentinel };
            let mut h2 = sentinel;
            let mut allocated_ptr = 0usize;
            let mut event_attempted = false;
            let hr2 = xapu_connect_with(
                &input,
                &mut out2,
                &mut h2,
                |sz, al| {
                    let p = alloc_aligned(sz, al);
                    allocated_ptr = p.unwrap_or(0);
                    p
                },
                || {
                    event_attempted = true;
                    0
                },
                Policy::OBSERVED,
            );
            assert_eq!(hr2, E_OUTOFMEMORY);
            assert!(allocated_ptr != 0 && event_attempted);
            assert!(h2.is_null());
            assert!({ out2.data }.is_null() && { out2.ready }.is_null());
            let mut mbi: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            assert_ne!(VirtualQuery(allocated_ptr as *const c_void, &mut mbi, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()), 0);
            assert_eq!(mbi.State, MEM_FREE, "data buffer must be released when event creation fails");
        }
    }
}
