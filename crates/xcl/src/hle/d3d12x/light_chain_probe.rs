use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{size_of, transmute_copy, ManuallyDrop};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Once, OnceLock, Weak};

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::depth_capture::Before;
use super::gpu_timing;

pub(super) const PER_RECORDING_CAP: usize = 16;
const PER_STAGE_CAP: usize = 12;
const PROCESS_CAP: usize = 96;
const LIVE_BYTES: u64 = 96 << 20;
const PLANE_BYTES: u64 = 32 << 20;

pub(super) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("XCL_GTA6_LIGHT_CHAIN_PROBE").is_ok_and(|s| s.trim() == "1")) && gpu_timing::enabled()
}

pub(super) fn armed() -> bool {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    static ARMED: AtomicBool = AtomicBool::new(false);
    static WAITING: Once = Once::new();
    static ON: Once = Once::new();
    if !enabled() {
        return false;
    }
    if ARMED.load(Ordering::Acquire) {
        return true;
    }
    if PATH.get_or_init(|| std::env::var_os("XCL_DEPTH_CAPTURE_ARM_FILE").map(Into::into)).as_ref().is_some_and(|path| !path.is_file()) {
        WAITING.call_once(|| crate::xlog_info!("light chain probe: waiting for arm file"));
        return false;
    }
    ARMED.store(true, Ordering::Release);
    ON.call_once(|| crate::xlog_info!("light chain probe: armed, max {PER_STAGE_CAP} samples per stage"));
    true
}

struct Source {
    resource: ID3D12Resource,
    id: usize,
}

impl Source {
    fn owned(resource: &ID3D12Resource) -> Arc<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        static OWNERS: LazyLock<Mutex<HashMap<usize, Weak<Source>>>> = LazyLock::new(Default::default);
        let raw = resource.as_raw() as usize;
        let mut owners = OWNERS.lock().unwrap();
        if let Some(owner) = owners.get(&raw).and_then(Weak::upgrade) {
            return owner;
        }
        owners.retain(|_, tag| tag.strong_count() != 0);
        let source = Arc::new(Self { resource: resource.clone(), id: NEXT.fetch_add(1, Ordering::Relaxed) });
        owners.insert(raw, Arc::downgrade(&source));
        source
    }
}

struct Diffuse {
    source: Arc<Source>,
    mip: u32,
    slice: u32,
    epoch: u64,
}

static DIFFUSE: Mutex<Option<Diffuse>> = Mutex::new(None);

pub(super) fn remember_diffuse(resource: &ID3D12Resource, mip: u32, slice: u32, epoch: u64) {
    if !armed() {
        return;
    }
    let source = Source::owned(resource);
    let previous = {
        let mut diffuse = DIFFUSE.lock().unwrap();
        if super::present::counters().1 != epoch {
            return;
        }
        diffuse.replace(Diffuse { source, mip, slice, epoch })
    };
    drop(previous);
}

pub(super) fn is_diffuse(raw: usize, mip: u32, slice: u32, epoch: u64) -> bool {
    if !armed() {
        return false;
    }
    let (matches, stale) = {
        let mut diffuse = DIFFUSE.lock().unwrap();
        let current = super::present::counters().1;
        let stale = if diffuse.as_ref().is_some_and(|d| d.epoch != current) { diffuse.take() } else { None };
        let matches =
            epoch == current && diffuse.as_ref().is_some_and(|d| d.source.resource.as_raw() as usize == raw && d.mip == mip && d.slice == slice);
        (matches, stale)
    };
    drop(stale);
    matches
}

#[derive(Default)]
struct Budget {
    bytes: u64,
    count: usize,
    stages: HashMap<&'static str, usize>,
}

static BUDGET: LazyLock<Mutex<Budget>> = LazyLock::new(|| Mutex::new(Budget::default()));

struct Reservation {
    stage: &'static str,
    bytes: u64,
    recorded: AtomicBool,
}

impl Reservation {
    fn new(stage: &'static str, bytes: u64) -> Result<Self, String> {
        let allocation = D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64;
        let bytes = bytes.next_multiple_of(allocation) + allocation;
        let mut budget = BUDGET.lock().unwrap();
        if budget.count >= PROCESS_CAP || budget.stages.get(stage).copied().unwrap_or(0) >= PER_STAGE_CAP || budget.bytes + bytes > LIVE_BYTES {
            return Err("light chain probe budget exhausted".into());
        }
        budget.count += 1;
        budget.bytes += bytes;
        *budget.stages.entry(stage).or_default() += 1;
        Ok(Self { stage, bytes, recorded: AtomicBool::new(false) })
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut budget = BUDGET.lock().unwrap();
        budget.bytes -= self.bytes;
        if !self.recorded.load(Ordering::Relaxed) {
            budget.count -= 1;
            let stage = budget.stages.get_mut(self.stage).unwrap();
            *stage -= 1;
            if *stage == 0 {
                budget.stages.remove(self.stage);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Codes {
    Color(usize),
    Depth16,
    Depth24,
    Depth32,
    Stencil8,
}

impl Codes {
    fn layout(format: DXGI_FORMAT, depth: bool, plane: u32) -> Option<(Self, DXGI_FORMAT)> {
        let code = if depth {
            let (code, footprint) = match (format, plane) {
                (DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_TYPELESS, 0) => (Self::Depth16, format),
                (DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_TYPELESS, 0) => (Self::Depth32, format),
                (DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24G8_TYPELESS, 0) => (Self::Depth24, DXGI_FORMAT_R32_TYPELESS),
                (DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R32G8X24_TYPELESS, 0) => (Self::Depth32, DXGI_FORMAT_R32_TYPELESS),
                (
                    DXGI_FORMAT_D24_UNORM_S8_UINT
                    | DXGI_FORMAT_R24G8_TYPELESS
                    | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                    | DXGI_FORMAT_R32G8X24_TYPELESS,
                    1,
                ) => (Self::Stencil8, DXGI_FORMAT_R8_TYPELESS),
                _ => return None,
            };
            return Some((code, footprint));
        } else if plane != 0 {
            return None;
        } else {
            match format {
                DXGI_FORMAT_R8_TYPELESS
                | DXGI_FORMAT_R8_UNORM
                | DXGI_FORMAT_R8_SNORM
                | DXGI_FORMAT_R8_UINT
                | DXGI_FORMAT_R8_SINT
                | DXGI_FORMAT_A8_UNORM => 1,
                DXGI_FORMAT_R16_TYPELESS
                | DXGI_FORMAT_R16_FLOAT
                | DXGI_FORMAT_R16_UNORM
                | DXGI_FORMAT_R16_SNORM
                | DXGI_FORMAT_R16_UINT
                | DXGI_FORMAT_R16_SINT
                | DXGI_FORMAT_R8G8_TYPELESS
                | DXGI_FORMAT_R8G8_UNORM
                | DXGI_FORMAT_R8G8_SNORM
                | DXGI_FORMAT_R8G8_UINT
                | DXGI_FORMAT_R8G8_SINT => 2,
                DXGI_FORMAT_R32_TYPELESS
                | DXGI_FORMAT_R32_FLOAT
                | DXGI_FORMAT_R32_UINT
                | DXGI_FORMAT_R32_SINT
                | DXGI_FORMAT_R16G16_TYPELESS
                | DXGI_FORMAT_R16G16_FLOAT
                | DXGI_FORMAT_R16G16_UNORM
                | DXGI_FORMAT_R16G16_SNORM
                | DXGI_FORMAT_R16G16_UINT
                | DXGI_FORMAT_R16G16_SINT
                | DXGI_FORMAT_R8G8B8A8_TYPELESS
                | DXGI_FORMAT_R8G8B8A8_UNORM
                | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
                | DXGI_FORMAT_R8G8B8A8_SNORM
                | DXGI_FORMAT_R8G8B8A8_UINT
                | DXGI_FORMAT_R8G8B8A8_SINT
                | DXGI_FORMAT_B8G8R8A8_TYPELESS
                | DXGI_FORMAT_B8G8R8A8_UNORM
                | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
                | DXGI_FORMAT_R10G10B10A2_TYPELESS
                | DXGI_FORMAT_R10G10B10A2_UNORM
                | DXGI_FORMAT_R10G10B10A2_UINT
                | DXGI_FORMAT_R11G11B10_FLOAT
                | DXGI_FORMAT_R9G9B9E5_SHAREDEXP => 4,
                DXGI_FORMAT_R32G32_TYPELESS
                | DXGI_FORMAT_R32G32_FLOAT
                | DXGI_FORMAT_R32G32_UINT
                | DXGI_FORMAT_R32G32_SINT
                | DXGI_FORMAT_R16G16B16A16_TYPELESS
                | DXGI_FORMAT_R16G16B16A16_FLOAT
                | DXGI_FORMAT_R16G16B16A16_UNORM
                | DXGI_FORMAT_R16G16B16A16_SNORM
                | DXGI_FORMAT_R16G16B16A16_UINT
                | DXGI_FORMAT_R16G16B16A16_SINT => 8,
                DXGI_FORMAT_R32G32B32_TYPELESS | DXGI_FORMAT_R32G32B32_FLOAT | DXGI_FORMAT_R32G32B32_UINT | DXGI_FORMAT_R32G32B32_SINT => 12,
                DXGI_FORMAT_R32G32B32A32_TYPELESS
                | DXGI_FORMAT_R32G32B32A32_FLOAT
                | DXGI_FORMAT_R32G32B32A32_UINT
                | DXGI_FORMAT_R32G32B32A32_SINT => 16,
                _ => return None,
            }
        };
        Some((Self::Color(code), format))
    }

    fn bytes(self) -> usize {
        match self {
            Self::Color(n) => n,
            Self::Depth16 => 2,
            Self::Depth24 | Self::Depth32 => 4,
            Self::Stencil8 => 1,
        }
    }

    fn raw_code(self, raw: &[u8]) -> u128 {
        let mut bytes = [0; 16];
        bytes[..raw.len()].copy_from_slice(raw);
        if self == Self::Depth24 {
            bytes[3] = 0;
        }
        u128::from_le_bytes(bytes)
    }
}

#[derive(Clone, Copy)]
struct Texel {
    x: u32,
    y: u32,
    offset: usize,
}

pub(super) const SAMPLE_QUARTERS: [(u32, u32); 5] = [(1, 1), (3, 1), (2, 2), (1, 3), (3, 3)];
pub(super) const UAV_WITNESS: u32 = 0x5843_4c54;
pub(super) const UAV_WITNESS_OFFSET: usize = SAMPLE_QUARTERS.len() * size_of::<u32>();
const UAV_SAMPLE_BYTES: usize = UAV_WITNESS_OFFSET + size_of::<u32>();

fn samples(width: u32, height: u32, pitch: u32, codes: Codes) -> Vec<Texel> {
    let mut samples: Vec<Texel> = Vec::with_capacity(5);
    for (x, y) in SAMPLE_QUARTERS {
        let (x, y) = (width * x / 4, height * y / 4);
        if samples.iter().any(|s| (s.x, s.y) == (x, y)) {
            continue;
        }
        let offset = if matches!(codes, Codes::Color(_)) {
            samples.len() * D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT as usize
        } else {
            y as usize * pitch as usize + x as usize * codes.bytes()
        };
        samples.push(Texel { x, y, offset });
    }
    samples
}

pub(super) struct Capture {
    readback: Readback,
    reservation: Reservation,
    reported: AtomicBool,
    epoch: u64,
    generation: usize,
    stage: &'static str,
    context: String,
    evidence: Evidence,
}

struct Readback {
    buffer: ID3D12Resource,
    witness: ID3D12Resource,
    tail: usize,
    cookie: u64,
}

impl Readback {
    unsafe fn new(device: &ID3D12Device, tail: usize) -> Result<Self, String> {
        static NONCE: AtomicU64 = AtomicU64::new(1);
        let cookie = 0x58434c00_00000000 | NONCE.fetch_add(1, Ordering::Relaxed);
        let buffer = make_buffer(device, tail as u64 + 8, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST)?;
        let witness = make_buffer(device, 8, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ)?;
        let mut ptr = std::ptr::null_mut();
        witness.Map(0, Some(&D3D12_RANGE::default()), Some(&mut ptr)).map_err(|e| e.to_string())?;
        if ptr.is_null() {
            witness.Unmap(0, Some(&D3D12_RANGE::default()));
            return Err("light chain witness mapping returned null".into());
        }
        ptr.cast::<u64>().write_unaligned(cookie.to_le());
        witness.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 8 }));
        Ok(Self { buffer, witness, tail, cookie })
    }

    unsafe fn stamp(&self, raw: *mut c_void) {
        type Copy = unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64);
        gpu_timing::native::<Copy>(raw, 15)(raw, self.buffer.as_raw(), self.tail as u64, self.witness.as_raw(), 0, 8);
    }
}

enum Evidence {
    Texture(Texture),
    Coverage { heap: ID3D12QueryHeap, resolved: AtomicBool },
}

struct Texture {
    source: Arc<Source>,
    format: DXGI_FORMAT,
    mip: u32,
    slice: u32,
    plane: u32,
    codes: Codes,
    samples: Vec<Texel>,
    uav_scratch: Option<ID3D12Resource>,
}

impl Capture {
    fn new(readback: Readback, reservation: Reservation, epoch: u64, generation: usize, context: String, evidence: Evidence) -> Arc<Self> {
        Arc::new(Self {
            readback,
            stage: reservation.stage,
            reservation,
            reported: AtomicBool::new(false),
            epoch,
            generation,
            context: short_context(&context),
            evidence,
        })
    }

    unsafe fn attach(self: &Arc<Self>, raw: *mut c_void) -> Result<(), String> {
        if super::present::counters().1 != self.epoch {
            return Err("light chain epoch changed during capture preparation".into());
        }
        gpu_timing::attach_light(raw, self.generation, matches!(self.evidence, Evidence::Coverage { .. }), self.clone())?;
        self.reservation.recorded.store(true, Ordering::Release);
        Ok(())
    }

    fn description(&self) -> String {
        match &self.evidence {
            Evidence::Texture(Texture { source, format, mip, slice, plane, codes, .. }) => {
                format!(" resource={} fmt={} mip={mip} slice={slice} plane={plane} {codes:?}", source.id, format.0)
            }
            Evidence::Coverage { .. } => String::new(),
        }
    }

    pub(super) unsafe fn retired(&self, recording: usize, queue: usize, seq: u64, fence: Option<(usize, u64)>) {
        debug_assert_eq!(recording, self.generation);
        if self.reported.swap(true, Ordering::AcqRel) {
            return;
        }
        let head = format!("{} epoch={} recording={recording} q={queue} seq={seq}{}", self.stage, self.epoch, self.description());
        let Some((flight, value)) = fence else {
            crate::xlog_info!("light chain probe: {head} unavailable (replayed or no exact fence) {}", self.context);
            return;
        };
        let head = format!("{head} flight={flight} marker={value}");
        let begin = match &self.evidence {
            Evidence::Texture(texture) => texture.samples.iter().map(|s| s.offset).min().unwrap(),
            Evidence::Coverage { resolved, .. } if resolved.load(Ordering::Acquire) => 0,
            Evidence::Coverage { .. } => {
                crate::xlog_info!("light chain probe: {head} unavailable (coverage not resolved) {}", self.context);
                return;
            }
        };
        let Readback { buffer, tail, cookie, .. } = &self.readback;
        let range = D3D12_RANGE { Begin: begin, End: *tail + 8 };
        let mut ptr = std::ptr::null_mut();
        if buffer.Map(0, Some(&range), Some(&mut ptr)).is_err() {
            crate::xlog_info!("light chain probe: {head} unavailable (map failed) {}", self.context);
            return;
        }
        let result = if ptr.is_null() {
            "unavailable (null map)".into()
        } else if u64::from_le(ptr.cast::<u8>().add(*tail).cast::<u64>().read_unaligned()) != *cookie {
            "unavailable (GPU write witness missing)".into()
        } else {
            match &self.evidence {
                Evidence::Texture(texture) => {
                    use std::fmt::Write;
                    if texture.uav_scratch.is_some()
                        && u32::from_le(ptr.cast::<u8>().add(UAV_WITNESS_OFFSET).cast::<u32>().read_unaligned()) != UAV_WITNESS
                    {
                        "unavailable (UAV sample shader witness missing)".into()
                    } else {
                        let Texture { codes, samples, .. } = texture;
                        let bytes = codes.bytes();
                        let mut line = String::from("codes:");
                        for s in samples {
                            let raw = std::slice::from_raw_parts(ptr.cast::<u8>().add(s.offset), bytes);
                            let _ = write!(line, " ({},{})={:0width$x}", s.x, s.y, codes.raw_code(raw), width = bytes * 2);
                        }
                        line
                    }
                }
                Evidence::Coverage { .. } => {
                    let count = u64::from_le(ptr.cast::<u64>().read_unaligned());
                    format!("occlusion_samples={count}")
                }
            }
        };
        buffer.Unmap(0, Some(&D3D12_RANGE::default()));
        crate::xlog_info!("light chain probe: {head} {result} {}", self.context);
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if self.reservation.recorded.load(Ordering::Acquire) && !self.reported.load(Ordering::Relaxed) {
            crate::xlog_info!(
                "light chain probe: {} epoch={} recording={}{} unavailable (discarded without retirement) {}",
                self.stage,
                self.epoch,
                self.generation,
                self.description(),
                self.context
            );
        }
    }
}

fn short_context(context: &str) -> String {
    context.chars().map(|c| if c.is_ascii_graphic() || c == ' ' { c } else { ' ' }).take(160).collect()
}

unsafe fn make_buffer(
    device: &ID3D12Device,
    bytes: u64,
    heap_type: D3D12_HEAP_TYPE,
    state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource, String> {
    let mut resource: Option<ID3D12Resource> = None;
    super::title_textures::own_work(|| {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: heap_type, ..Default::default() },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: if state == D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
                } else {
                    D3D12_RESOURCE_FLAG_NONE
                },
                ..Default::default()
            },
            state,
            None,
            &mut resource,
        )
    })
    .map_err(|e| e.to_string())?;
    resource.ok_or_else(|| "no light chain readback resource".into())
}

pub(super) struct Ticket<'a> {
    list: &'a ID3D12GraphicsCommandList,
    generation: usize,
    capture: Arc<Capture>,
    ended: bool,
}

type Query = unsafe extern "system" fn(*mut c_void, *mut c_void, D3D12_QUERY_TYPE, u32);

impl Ticket<'_> {
    unsafe fn end(&mut self, resolve: bool) {
        let raw = self.list.as_raw();
        if self.ended || !gpu_timing::query_scope_open(raw as usize, self.generation as u64) {
            return;
        }
        let Evidence::Coverage { heap, resolved } = &self.capture.evidence else { unreachable!() };
        gpu_timing::native::<Query>(raw, 53)(raw, heap.as_raw(), D3D12_QUERY_TYPE_OCCLUSION, 0);
        self.ended = true;
        if resolve {
            type Resolve = unsafe extern "system" fn(*mut c_void, *mut c_void, D3D12_QUERY_TYPE, u32, u32, *mut c_void, u64);
            gpu_timing::native::<Resolve>(raw, 54)(
                raw,
                heap.as_raw(),
                D3D12_QUERY_TYPE_OCCLUSION,
                0,
                1,
                self.capture.readback.buffer.as_raw(),
                0,
            );
            self.capture.readback.stamp(raw);
            resolved.store(true, Ordering::Release);
        }
    }

    /// The caller must finish immediately after the bracketed native draw, on the same recording.
    pub(super) unsafe fn finish(mut self, list: &ID3D12GraphicsCommandList) {
        if list.as_raw() == self.list.as_raw() {
            self.end(true);
        }
    }
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        unsafe { self.end(false) };
    }
}

/// The caller must bracket one actual native draw without resetting, closing or changing the list.
pub(super) unsafe fn begin_coverage(list: &ID3D12GraphicsCommandList, context: String) -> Option<Ticket<'_>> {
    use super::material_gate_views::prepass;
    if !armed() {
        return None;
    }
    let raw = list.as_raw();
    let stage = "material_coverage";
    let reserve = || -> Result<Ticket<'_>, String> {
        if list.GetType() != D3D12_COMMAND_LIST_TYPE_DIRECT
            || !super::real::is_adopted(raw)
            || !super::list_x::depth_copy_unpredicated(raw as usize)
            || prepass::enabled()
        {
            return Err("query needs an adopted, unpredicated direct list without the prepass probe".into());
        }
        let generation = gpu_timing::light_capture_generation(raw, true).ok_or("no eligible open recording free of title queries")?;
        let epoch = super::present::counters().1;
        let reservation = Reservation::new(stage, 16)?;
        let mut device: Option<ID3D12Device> = None;
        list.GetDevice(&mut device).map_err(|e| e.to_string())?;
        let device = device.ok_or("no coverage device")?;
        let readback = Readback::new(&device, 8)?;
        let mut heap: Option<ID3D12QueryHeap> = None;
        device
            .CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_OCCLUSION, Count: 1, NodeMask: 0 }, &mut heap)
            .map_err(|e| e.to_string())?;
        let heap = heap.ok_or("no coverage query heap")?;
        let heap_raw = heap.as_raw();
        let capture = Capture::new(
            readback,
            reservation,
            epoch,
            generation,
            context.clone(),
            Evidence::Coverage { heap, resolved: AtomicBool::new(false) },
        );
        capture.attach(raw)?;
        gpu_timing::native::<Query>(raw, 52)(raw, heap_raw, D3D12_QUERY_TYPE_OCCLUSION, 0);
        Ok(Ticket { list, generation, capture, ended: false })
    };
    match reserve() {
        Ok(ticket) => Some(ticket),
        Err(reason) => {
            static REFUSED: AtomicUsize = AtomicUsize::new(0);
            if REFUSED.fetch_add(1, Ordering::Relaxed) < PER_STAGE_CAP {
                crate::xlog_info!(
                    "light chain probe: {stage} epoch={} unavailable: {reason} {}",
                    super::present::counters().1,
                    short_context(&context)
                );
            }
            None
        }
    }
}

fn known_state(before: Before, direct: bool, flags: D3D12_RESOURCE_FLAGS) -> bool {
    let depth = flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
    let target = direct && flags.contains(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
    let uav = flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    let srv = !flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE);
    match before {
        Before::Legacy(bits) => {
            let state = D3D12_RESOURCE_STATES(bits as i32);
            let mut reads = D3D12_RESOURCE_STATE_COPY_SOURCE;
            if srv {
                reads |= D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
                if direct {
                    reads |= D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
                }
            }
            if depth && direct {
                reads |= D3D12_RESOURCE_STATE_DEPTH_READ;
            }
            (bits != 0 && reads.contains(state))
                || state == D3D12_RESOURCE_STATE_COPY_DEST
                || (target && state == D3D12_RESOURCE_STATE_RENDER_TARGET)
                || (uav && state == D3D12_RESOURCE_STATE_UNORDERED_ACCESS)
                || (depth && direct && state == D3D12_RESOURCE_STATE_DEPTH_WRITE)
        }
        Before::Enhanced { layout, access, sync } => {
            let layout = D3D12_BARRIER_LAYOUT(layout);
            let access = D3D12_BARRIER_ACCESS(access as i32);
            let sync = D3D12_BARRIER_SYNC(sync as i32);
            let all = D3D12_BARRIER_SYNC_ALL;
            let mut shading = D3D12_BARRIER_SYNC_COMPUTE_SHADING | D3D12_BARRIER_SYNC_ALL_SHADING | D3D12_BARRIER_SYNC_NON_PIXEL_SHADING;
            if direct {
                shading |= D3D12_BARRIER_SYNC_VERTEX_SHADING | D3D12_BARRIER_SYNC_PIXEL_SHADING | D3D12_BARRIER_SYNC_DRAW;
            }
            let depth_sync = D3D12_BARRIER_SYNC_DEPTH_STENCIL | D3D12_BARRIER_SYNC_DRAW;
            if layout == D3D12_BARRIER_LAYOUT_GENERIC_READ
                || (direct && layout == D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ)
                || (!direct && layout == D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_GENERIC_READ)
            {
                let mut allowed = D3D12_BARRIER_ACCESS_COPY_SOURCE;
                let mut scopes = all;
                if access.contains(D3D12_BARRIER_ACCESS_COPY_SOURCE) {
                    if sync.0 & (D3D12_BARRIER_SYNC_COPY | all).0 == 0 {
                        return false;
                    }
                    scopes |= D3D12_BARRIER_SYNC_COPY;
                }
                if srv && access.contains(D3D12_BARRIER_ACCESS_SHADER_RESOURCE) {
                    if sync.0 & (shading | all).0 == 0 {
                        return false;
                    }
                    allowed |= D3D12_BARRIER_ACCESS_SHADER_RESOURCE;
                    scopes |= shading;
                }
                if depth
                    && direct
                    && layout == D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ
                    && access.contains(D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ)
                {
                    if sync.0 & (depth_sync | all).0 == 0 {
                        return false;
                    }
                    allowed |= D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ;
                    scopes |= depth_sync;
                }
                return access.0 != 0 && sync.0 != 0 && allowed.contains(access) && scopes.contains(sync);
            }
            let layout = match layout {
                D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_SHADER_RESOURCE if direct => D3D12_BARRIER_LAYOUT_SHADER_RESOURCE,
                D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_SHADER_RESOURCE if !direct => D3D12_BARRIER_LAYOUT_SHADER_RESOURCE,
                D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_UNORDERED_ACCESS if direct => D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
                D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_UNORDERED_ACCESS if !direct => D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
                D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COPY_SOURCE if direct => D3D12_BARRIER_LAYOUT_COPY_SOURCE,
                D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_COPY_SOURCE if !direct => D3D12_BARRIER_LAYOUT_COPY_SOURCE,
                D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COPY_DEST if direct => D3D12_BARRIER_LAYOUT_COPY_DEST,
                D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_COPY_DEST if !direct => D3D12_BARRIER_LAYOUT_COPY_DEST,
                _ => layout,
            };
            let (expected, scopes) = match layout {
                D3D12_BARRIER_LAYOUT_SHADER_RESOURCE if srv => (D3D12_BARRIER_ACCESS_SHADER_RESOURCE, shading),
                D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS if uav => {
                    (D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, shading | D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW)
                }
                D3D12_BARRIER_LAYOUT_RENDER_TARGET if target => {
                    (D3D12_BARRIER_ACCESS_RENDER_TARGET, D3D12_BARRIER_SYNC_RENDER_TARGET | D3D12_BARRIER_SYNC_DRAW)
                }
                D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE if depth && direct => (D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE, depth_sync),
                D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_READ if depth && direct => (D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ, depth_sync),
                D3D12_BARRIER_LAYOUT_COPY_SOURCE => (D3D12_BARRIER_ACCESS_COPY_SOURCE, D3D12_BARRIER_SYNC_COPY),
                D3D12_BARRIER_LAYOUT_COPY_DEST => (D3D12_BARRIER_ACCESS_COPY_DEST, D3D12_BARRIER_SYNC_COPY),
                _ => return false,
            };
            let scopes = scopes | all;
            access == expected && sync.0 != 0 && scopes.contains(sync)
        }
    }
}

fn subresource(mip: u32, slice: u32, plane: u32, mips: u32, slices: u32) -> Option<u32> {
    mips.checked_mul(slices)?.checked_mul(plane)?.checked_add(slice.checked_mul(mips)?)?.checked_add(mip)
}

/// The caller must supply the exact native state and subresource on this open recording.
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn record(
    list: &ID3D12GraphicsCommandList,
    resource: &ID3D12Resource,
    mip: u32,
    slice: u32,
    plane: u32,
    before: Before,
    stage: &'static str,
    context: String,
) -> Result<(), String> {
    if !armed() {
        return Err("light chain probe disabled or waiting for arm file".into());
    }
    let raw = list.as_raw();
    let ty = list.GetType();
    let direct = ty == D3D12_COMMAND_LIST_TYPE_DIRECT;
    if (!direct && ty != D3D12_COMMAND_LIST_TYPE_COMPUTE) || !super::list_x::depth_copy_unpredicated(raw as usize) {
        return Err("light chain copy needs a tracked unpredicated direct or compute list".into());
    }
    let generation = gpu_timing::light_capture_generation(raw, false).ok_or("no eligible open light chain recording")?;
    let epoch = super::present::counters().1;
    let desc = resource.GetDesc();
    let depth = desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.SampleDesc.Count != 1
        || desc.SampleDesc.Quality != 0
        || desc.Layout != D3D12_TEXTURE_LAYOUT_UNKNOWN
        || desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS)
        || (depth && !direct)
        || mip >= u32::from(desc.MipLevels)
        || mip >= 32
        || slice >= u32::from(desc.DepthOrArraySize)
    {
        return Err("unsupported light chain texture shape or layout".into());
    }
    if !known_state(before, direct, desc.Flags) {
        return Err(format!("unsupported light chain state {before:?} on list type {}", ty.0));
    }
    let (codes, format) =
        Codes::layout(desc.Format, depth, plane).ok_or_else(|| format!("unsupported light chain format {} plane {plane}", desc.Format.0))?;
    let width = u32::try_from((desc.Width >> mip).max(1)).map_err(|_| "invalid texture width")?;
    let height = (desc.Height >> mip).max(1);
    if width > D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION || height > D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION {
        return Err("light chain texture exceeds dimension cap".into());
    }
    let sub = subresource(mip, slice, plane, u32::from(desc.MipLevels), u32::from(desc.DepthOrArraySize))
        .ok_or("light chain subresource index overflow")?;
    let mut flags = D3D12_HEAP_FLAGS::default();
    resource.GetHeapProperties(None, Some(&mut flags)).map_err(|_| "resource heap is unproven")?;
    if flags.contains(D3D12_HEAP_FLAG_HARDWARE_PROTECTED) {
        return Err("protected resource".into());
    }
    let (mut dev, mut list_dev): (Option<ID3D12Device>, Option<ID3D12Device>) = (None, None);
    resource.GetDevice(&mut dev).map_err(|e| e.to_string())?;
    list.GetDevice(&mut list_dev).map_err(|e| e.to_string())?;
    let dev = dev.ok_or("no resource device")?;
    if list_dev.as_ref() != Some(&dev) {
        return Err("light chain resource and list devices differ".into());
    }
    let list7 = match before {
        Before::Legacy(_) => None,
        Before::Enhanced { .. } => Some(list.cast::<ID3D12GraphicsCommandList7>().map_err(|e| e.to_string())?),
    };
    let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let (mut rows, mut row_bytes, mut total) = (0, 0, 0);
    dev.GetCopyableFootprints(&desc, sub, 1, 0, Some(&mut fp), Some(&mut rows), Some(&mut row_bytes), Some(&mut total));
    let pitch = fp.Footprint.RowPitch;
    if fp.Offset != 0
        || fp.Footprint.Format != format
        || fp.Footprint.Width != width
        || fp.Footprint.Height != height
        || fp.Footprint.Depth != 1
        || rows != height
        || row_bytes != u64::from(width) * codes.bytes() as u64
        || u64::from(pitch) < row_bytes
        || pitch % D3D12_TEXTURE_DATA_PITCH_ALIGNMENT != 0
        || total == u64::MAX
        || total < u64::from(height - 1) * u64::from(pitch) + row_bytes
    {
        return Err(format!("unsupported light chain footprint format={} row={row_bytes} pitch={pitch}", fp.Footprint.Format.0));
    }
    let samples = samples(width, height, pitch, codes);
    if depth {
        if total > PLANE_BYTES {
            return Err("light chain depth/stencil plane exceeds readback cap".into());
        }
    } else {
        fp.Footprint.Width = 1;
        fp.Footprint.Height = 1;
        fp.Footprint.RowPitch = D3D12_TEXTURE_DATA_PITCH_ALIGNMENT;
        total = samples.len() as u64 * u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT);
    }
    let tail = total.next_multiple_of(8);
    let reservation = Reservation::new(stage, tail + 8)?;
    let readback = Readback::new(&dev, tail as usize)?;
    let cap = Capture::new(
        readback,
        reservation,
        epoch,
        generation,
        context,
        Evidence::Texture(Texture {
            source: Source::owned(resource), format: desc.Format, mip, slice, plane, codes, samples, uav_scratch: None,
        }),
    );
    cap.attach(raw)?;
    let Evidence::Texture(texture) = &cap.evidence else { unreachable!() };

    let barrier = |restore: bool| match before {
        Before::Legacy(bits) => {
            let state = D3D12_RESOURCE_STATES(bits as i32);
            if state.contains(D3D12_RESOURCE_STATE_COPY_SOURCE) {
                return;
            }
            let copy = D3D12_RESOURCE_STATE_COPY_SOURCE;
            let (src, dst) = if restore { (copy, state) } else { (state, copy) };
            let b = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: transmute_copy(&texture.source.resource),
                        Subresource: sub,
                        StateBefore: src,
                        StateAfter: dst,
                    }),
                },
                ..Default::default()
            };
            gpu_timing::native::<unsafe extern "system" fn(*mut c_void, u32, *const D3D12_RESOURCE_BARRIER)>(raw, 26)(raw, 1, &b);
        }
        Before::Enhanced { layout, access, sync } => {
            let list7 = list7.as_ref().unwrap().as_raw();
            let state = (D3D12_BARRIER_LAYOUT(layout), D3D12_BARRIER_ACCESS(access as i32), D3D12_BARRIER_SYNC(sync as i32));
            let copy = (D3D12_BARRIER_LAYOUT_COPY_SOURCE, D3D12_BARRIER_ACCESS_COPY_SOURCE, D3D12_BARRIER_SYNC_COPY);
            if state.0 == copy.0 {
                return;
            }
            let (a, b) = if restore { (copy, state) } else { (state, copy) };
            let transition = D3D12_TEXTURE_BARRIER {
                SyncBefore: a.2,
                SyncAfter: b.2,
                AccessBefore: a.1,
                AccessAfter: b.1,
                LayoutBefore: a.0,
                LayoutAfter: b.0,
                pResource: transmute_copy(&texture.source.resource),
                Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE {
                    IndexOrFirstMipLevel: mip,
                    NumMipLevels: 1,
                    FirstArraySlice: slice,
                    NumArraySlices: 1,
                    FirstPlane: plane,
                    NumPlanes: 1,
                },
                Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
            };
            let group = D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_TEXTURE,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: &transition },
            };
            let slot = std::mem::offset_of!(ID3D12GraphicsCommandList7_Vtbl, Barrier) / size_of::<usize>();
            gpu_timing::native::<unsafe extern "system" fn(*mut c_void, u32, *const D3D12_BARRIER_GROUP)>(list7, slot)(list7, 1, &group);
        }
    };
    let mut dst = D3D12_TEXTURE_COPY_LOCATION {
        pResource: transmute_copy(&cap.readback.buffer),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: fp },
    };
    let src = D3D12_TEXTURE_COPY_LOCATION {
        pResource: transmute_copy(&texture.source.resource),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub },
    };
    let copy = gpu_timing::native::<
        unsafe extern "system" fn(
            *mut c_void,
            *const D3D12_TEXTURE_COPY_LOCATION,
            u32,
            u32,
            u32,
            *const D3D12_TEXTURE_COPY_LOCATION,
            *const D3D12_BOX,
        ),
    >(raw, 16);
    barrier(false);
    if depth {
        copy(raw, &dst, 0, 0, 0, &src, std::ptr::null());
    } else {
        for s in &texture.samples {
            fp.Offset = s.offset as u64;
            dst.Anonymous.PlacedFootprint = fp;
            let region = D3D12_BOX { left: s.x, top: s.y, front: 0, right: s.x + 1, bottom: s.y + 1, back: 1 };
            copy(raw, &dst, 0, 0, 0, &src, &region);
        }
    }
    barrier(true);
    cap.readback.stamp(raw);
    Ok(())
}

/// `dispatch` must read the caller's already bound R32_UINT UAV and write the packed
/// sample words and witness to the supplied private scratch UAV.
pub(super) unsafe fn record_bound_diffuse(
    list: &ID3D12GraphicsCommandList,
    resource: &ID3D12Resource,
    context: String,
    dispatch: impl FnOnce(u64),
) -> Result<(), String> {
    let raw = list.as_raw();
    if !armed() || !matches!(list.GetType(), D3D12_COMMAND_LIST_TYPE_DIRECT | D3D12_COMMAND_LIST_TYPE_COMPUTE)
        || !super::list_x::depth_copy_unpredicated(raw as usize)
    {
        return Err("no tracked unpredicated direct or compute resolve list".into());
    }
    let generation = gpu_timing::light_capture_generation(raw, false).ok_or("no eligible open resolve recording")?;
    let epoch = super::present::counters().1;
    let desc = resource.GetDesc();
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.MipLevels != 1
        || desc.DepthOrArraySize != 1 || desc.SampleDesc.Count != 1
        || !matches!(desc.Format, DXGI_FORMAT_R32_UINT | DXGI_FORMAT_R32_TYPELESS)
    {
        return Err("diffuse resource is not a single-subresource R32 texture".into());
    }
    let width = u32::try_from(desc.Width).map_err(|_| "diffuse texture width overflows")?;
    let height = desc.Height;
    if width == 0 || height == 0 || width > D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION
        || height > D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION
    {
        return Err("invalid diffuse texture dimensions".into());
    }
    let mut dev = None;
    let mut title_dev = None;
    list.GetDevice::<ID3D12Device>(&mut dev).map_err(|e| e.to_string())?;
    resource.GetDevice::<ID3D12Device>(&mut title_dev).map_err(|e| e.to_string())?;
    let dev = dev.ok_or("resolve list device is absent")?;
    if title_dev.as_ref() != Some(&dev) {
        return Err("resolve UAV and list devices differ".into());
    }
    let reservation = Reservation::new(
        "diffuse-post-resolve",
        UAV_SAMPLE_BYTES as u64 + D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64,
    )?;
    let readback = Readback::new(&dev, UAV_SAMPLE_BYTES)?;
    let scratch = make_buffer(&dev, UAV_SAMPLE_BYTES as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
    let scratch_va = scratch.GetGPUVirtualAddress();
    if scratch_va == 0 {
        return Err("resolve sample scratch has no GPU address".into());
    }
    let samples = packed_samples(width, height);
    let cap = Capture::new(
        readback, reservation, epoch, generation, context,
        Evidence::Texture(Texture {
            source: Source::owned(resource), format: desc.Format, mip: 0, slice: 0, plane: 0, codes: Codes::Color(4),
            samples, uav_scratch: Some(scratch.clone()),
        }),
    );
    cap.attach(raw)?;
    dispatch(scratch_va);
    let scratch_raw = scratch.as_raw();
    let barrier = gpu_timing::native::<unsafe extern "system" fn(*mut c_void, u32, *const D3D12_RESOURCE_BARRIER)>(raw, 26);
    let copy = gpu_timing::native::<unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64)>(raw, 15);
    let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
    barrier(raw, 1, &super::indirect::transition(scratch_raw as usize, uav, source));
    copy(raw, cap.readback.buffer.as_raw(), 0, scratch_raw, 0, UAV_SAMPLE_BYTES as u64);
    barrier(raw, 1, &super::indirect::transition(scratch_raw as usize, source, uav));
    cap.readback.stamp(raw);
    Ok(())
}

fn packed_samples(width: u32, height: u32) -> Vec<Texel> {
    SAMPLE_QUARTERS.into_iter().enumerate().map(|(i, (x, y))| Texel {
        x: width * x / 4, y: height * y / 4, offset: i * size_of::<u32>(),
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_uav_readback_preserves_coordinates_and_witness() {
        let texels = packed_samples(1280, 720);
        assert_eq!(texels.iter().map(|s| (s.x, s.y, s.offset)).collect::<Vec<_>>(),
            [(320, 180, 0), (960, 180, 4), (640, 360, 8), (320, 540, 12), (960, 540, 16)]);
        assert_eq!((UAV_WITNESS_OFFSET, UAV_SAMPLE_BYTES), (20, 24));
    }

    #[test]
    fn planar_depth_and_stencil_use_distinct_codes_and_footprints() {
        assert_eq!(Codes::layout(DXGI_FORMAT_R24G8_TYPELESS, true, 0), Some((Codes::Depth24, DXGI_FORMAT_R32_TYPELESS)));
        assert_eq!(Codes::layout(DXGI_FORMAT_R24G8_TYPELESS, true, 1), Some((Codes::Stencil8, DXGI_FORMAT_R8_TYPELESS)));
        assert_eq!(Codes::layout(DXGI_FORMAT_D32_FLOAT_S8X24_UINT, true, 0), Some((Codes::Depth32, DXGI_FORMAT_R32_TYPELESS)));
        assert_eq!(Codes::layout(DXGI_FORMAT_D32_FLOAT_S8X24_UINT, true, 1), Some((Codes::Stencil8, DXGI_FORMAT_R8_TYPELESS)));
        assert_eq!(Codes::Depth24.raw_code(&[0x12, 0x34, 0x56, 0xff]), 0x563412);
        assert_eq!(Codes::Stencil8.raw_code(&[0xff]), 0xff);
        assert!(Codes::layout(DXGI_FORMAT_BC7_UNORM, false, 0).is_none());
        assert!(Codes::layout(DXGI_FORMAT_R11G11B10_FLOAT, false, 1).is_none());
    }

    #[test]
    fn color_uses_aligned_placements_and_depth_uses_pitched_rows() {
        let color = samples(8, 8, 256, Codes::Color(4));
        let depth = samples(8, 8, 512, Codes::Depth24);
        assert_eq!(color.len(), 5);
        assert_eq!(color[1].offset, 512);
        assert_eq!((depth[1].x, depth[1].y, depth[1].offset), (6, 2, 2 * 512 + 6 * 4));
        assert_eq!(samples(1, 1, 256, Codes::Color(4)).len(), 1);
    }

    #[test]
    fn stencil_subresource_follows_all_depth_mips_and_slices() {
        assert_eq!(subresource(2, 3, 0, 4, 8), Some(14));
        assert_eq!(subresource(2, 3, 1, 4, 8), Some(46));
        assert_eq!(subresource(2, 3, 1, u32::MAX, u32::MAX), None);
    }

    #[test]
    fn compute_rejects_graphics_states_and_unknown_layouts() {
        let flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
        assert!(known_state(D3D12_RESOURCE_STATE_UNORDERED_ACCESS.into(), false, flags));
        assert!(!known_state(D3D12_RESOURCE_STATE_RENDER_TARGET.into(), false, flags));
        assert!(!known_state(D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.into(), false, flags));
        assert!(!known_state(D3D12_RESOURCE_STATE_COMMON.into(), true, flags));
        let state = |layout: D3D12_BARRIER_LAYOUT, sync: D3D12_BARRIER_SYNC| Before::Enhanced {
            layout: layout.0,
            access: D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0 as u32,
            sync: sync.0 as u32,
        };
        assert!(known_state(state(D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_SHADER_RESOURCE, D3D12_BARRIER_SYNC_COMPUTE_SHADING), false, flags));
        assert!(!known_state(state(D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_SHADER_RESOURCE, D3D12_BARRIER_SYNC_COMPUTE_SHADING), false, flags));
        assert!(!known_state(state(D3D12_BARRIER_LAYOUT_SHADER_RESOURCE, D3D12_BARRIER_SYNC_SPLIT), true, flags));
    }
}
