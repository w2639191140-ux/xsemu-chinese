//! The console device's own methods and the PC ones whose arguments differ on the console.
//!
//! The console's ID3D12Device has the PC ID3D12Device methods at slots 0–43; from 44 on its
//! vtable holds console extensions (as observed on Fortnite): CreatePlacedResourceX #44,
//! CreateCommandQueueX #48, SetDebugFlagsX #52, CreateDerivedPipelineStateX #55, the
//! pipeline-state (de)serialisation
//! #56 / #57 / #66 / #67, CreateGraphicsPipelineStateX #60, CreateSamplerX #61,
//! CreateComputePipelineStateX #62, CreateCommandListX #73, page pools #74 / #75, the frame
//! clock #78–#81 (`frame`), CreatePipelineState #86 (streams, mesh shaders). A title call
//! of any other extension slot is logged and answered S_OK (`real::class_for`) – not run as
//! the PC method at that index.
//!
//! Console queue and list types add DMA (0x10, the copy engine); console queue priorities
//! are mapped onto PC ones.

use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicI8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D12::*;
use windows_sys::core::GUID;

use super::real;
use crate::util::{HRESULT, S_OK};

const E_INVALIDARG: HRESULT = 0x8007_0057u32 as i32;
const E_NOTIMPL: HRESULT = 0x8000_4001u32 as i32;
const E_NOINTERFACE: HRESULT = 0x8000_4002u32 as i32;
const E_ACCESSDENIED: HRESULT = 0x8007_0005u32 as i32;
const E_FAIL: HRESULT = 0x8000_4005u32 as i32;

/// D3D12_COMMAND_LIST_TYPE of the console's DMA (copy) engine
pub const XBOX_TYPE_DMA: u32 = 0x10;

/// D3D12XBOX_HARDWARE_VERSION of the two retail consoles (GDK 261000, d3d12_xs.h:17734-17743)
const XBOX_HARDWARE_VERSION_LOCKHART: u32 = 4;
const XBOX_HARDWARE_VERSION_ANACONDA: u32 = 5;

/// The retail consoles' GPU clocks in Hz (Series S 1.565 GHz, Series X 1.825 GHz: the published
/// clocks; the GDK does not give them)
const LOCKHART_GPU_CLOCK: u64 = 1_565_000_000;
const ANACONDA_GPU_CLOCK: u64 = 1_825_000_000;

/// IID of the console's DMA command list (created as a PC graphics command list)
const IID_XBOX_DMA_COMMAND_LIST: GUID = GUID::from_u128(0x30bc77b9_8379_4b25_95de_b8588c42275d);
const IID_GRAPHICS_COMMAND_LIST: GUID = GUID::from_u128(0x5b160d0f_ac1b_4185_8ba8_b3ae42a5a455);
const IID_PIPELINE_STATE: GUID = GUID::from_u128(0x765a30f3_f624_4c6f_a828_ace948622445);
/// D3D12_INDIRECT_ARGUMENT_TYPE of the console's command signatures from 100 (GDK 261000,
/// d3d12_xs.h:17220-17230): the PC's 0–10 mean the same on the console, and its own follow. What
/// each becomes in a PC signature is `pc_argument`'s.
const XBOX_ARG_PADDING: u32 = 100;
const XBOX_ARG_PRIMITIVE_TOPOLOGY: u32 = 101;
const XBOX_ARG_DESCRIPTOR_TABLE: u32 = 102;
const XBOX_ARG_PIPELINE_STATE: u32 = 103;
/// DispatchX: a PC Dispatch of the same three group counts
const XBOX_ARG_DISPATCH_X: u32 = 104;
/// DispatchL2, the same value as DispatchSingle: three group counts, its flags in the desc
const XBOX_ARG_DISPATCH_L2: u32 = 105;
const XBOX_ARG_DPBB_BREAK_BATCH: u32 = 106;
/// DispatchMeshX: a PC mesh dispatch of the group counts that begin its record
const XBOX_ARG_DISPATCH_MESH_X: u32 = 107;
const XBOX_ARG_FLUSH_PIPELINE_X: u32 = 108;
const XBOX_ARG_CS_LAUNCH_PARAMETERS_X: u32 = 109;

fn guid_bytes(g: &GUID) -> (u32, u16, u16, [u8; 8]) {
    (g.data1, g.data2, g.data3, g.data4)
}

fn once(counter: &AtomicU64, n: u64) -> bool {
    counter.fetch_add(1, Ordering::Relaxed) < n
}

/// a console list / allocator type → the PC one
pub fn pc_list_type(t: u32) -> u32 {
    if t == XBOX_TYPE_DMA {
        D3D12_COMMAND_LIST_TYPE_COPY.0 as u32
    } else {
        t
    }
}

/// D3D12_COMMAND_QUEUE_DESC { type, priority, flags, node mask } of the console → PC
pub fn pc_queue_desc(d: [u32; 4]) -> [u32; 4] {
    let priority = match d[1] {
        0 | 100 | 10000 => d[1], // NORMAL, HIGH, GLOBAL_REALTIME
        _ => 100,
    };
    // flags: the PC has only DISABLE_GPU_TIMEOUT (1); the console's others (a retail game: 2, 3 on
    // compute queues) are dropped – the PC refuses them with E_INVALIDARG
    if d[2] & !1 != 0 {
        static SEEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SEEN.swap(true, Ordering::Relaxed) {
            crate::xlog_info!("D3D12.X: command queue flags {:#x} (type {}) – the console-only bits are dropped", d[2], d[0]);
        }
    }
    [pc_list_type(d[0]), priority, d[2] & 1, if d[3] == 0 { 0 } else { 1 }]
}

/// D3D12XBOX_COMMAND_QUEUE_DESC { type, flags, engine or pipe index, queue index } of the console
/// → the PC { type, priority, flags, node mask } (GDK 261000, d3d12_xs.h:12367-12373): the
/// console has no priority (NORMAL), its flags keep the one bit the PC has
/// (DISABLE_GPU_TIMEOUT), and the indices name one of the console's queues – this device has one.
pub fn console_queue_desc(d: [u32; 4]) -> [u32; 4] {
    static SEEN: AtomicU64 = AtomicU64::new(0);
    if (d[2] != 0 || d[3] != 0) && once(&SEEN, 4) {
        crate::xlog_info!("D3D12.X: CreateCommandQueueX: console engine/pipe index {}, queue index {} – this device has one queue", d[2], d[3]);
    }
    if d[1] & !1 != 0 {
        static UNMAPPED: AtomicU64 = AtomicU64::new(0);
        let unmapped = (d[1] & !1) as u64;
        if UNMAPPED.fetch_or(unmapped, Ordering::Relaxed) & unmapped != unmapped {
            crate::xlog_warn!("D3D12.X: console command queue flags {unmapped:#x} have no Windows mapping");
        }
    }
    [pc_list_type(d[0]), D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0 as u32, d[1] & 1, 0]
}

/// device #8 CreateCommandQueue(desc, riid, queue): the PC desc { type, priority, flags, node mask }
pub(super) unsafe extern "system" fn create_command_queue_pc(this: *mut c_void, desc: *const [u32; 4], riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    let original = if desc.is_null() { [0; 4] } else { desc.read_unaligned() };
    let d = pc_queue_desc(original);
    let unmapped = original[2] & !d[2];
    static UNMAPPED: AtomicU64 = AtomicU64::new(0);
    if unmapped != 0 && UNMAPPED.fetch_or(unmapped as u64, Ordering::Relaxed) & unmapped as u64 != unmapped as u64 {
        crate::xlog_warn!("D3D12.X: command queue flags {unmapped:#x} have no Windows mapping");
    }
    create_queue(this, d, riid, ppv)
}

/// device #48 CreateCommandQueueX(console desc, riid, queue): the console's desc, not the PC's
pub(super) unsafe extern "system" fn create_command_queue_x(this: *mut c_void, desc: *const [u32; 4], riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    let original = if desc.is_null() { [0; 4] } else { desc.read_unaligned() };
    create_queue(this, console_queue_desc(original), riid, ppv)
}

/// A queue of either desc, made on the PC device.
unsafe fn create_queue(this: *mut c_void, d: [u32; 4], riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    // (`single`) every queue is made a direct one: the first runs the others' work too
    let made = [super::single::list_type(d[0] as usize) as u32, d[1], d[2], d[3]];
    let hr = real::dev_create_command_queue(this, made.as_ptr() as usize, riid, ppv);
    if hr >= 0 && !ppv.is_null() && !(*ppv).is_null() {
        super::list_x::on_queue_create(*ppv as usize, this as usize, D3D12_COMMAND_LIST_TYPE(d[0] as i32));
        if super::single::enabled() {
            super::single::adopt(*ppv as usize, d[0] as i32);
        }
    }
    hr
}

/// device #9 CreateCommandAllocator(type, riid, allocator)
pub(super) unsafe extern "system" fn create_command_allocator_x(this: *mut c_void, ty: u32, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    real::dev_create_command_allocator(this, super::single::list_type(pc_list_type(ty) as usize), riid, ppv)
}

unsafe fn create_list(this: *mut c_void, node: u32, ty: u32, alloc: usize, pso: usize, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    let dma = !riid.is_null() && guid_bytes(&*riid) == guid_bytes(&IID_XBOX_DMA_COMMAND_LIST);
    let riid = if dma { &IID_GRAPHICS_COMMAND_LIST as *const GUID } else { riid };
    let (node, ty) = (if node == 0 { 0 } else { 1 }, pc_list_type(ty) as usize);
    let hr = if super::console_list::enabled() {
        real::dev_create_command_list_x(this, node, super::single::list_type(ty), alloc, pso, riid, ppv)
    } else {
        let resolved_pso = super::pso_async::resolve_for_bind(pso);
        super::shader_code::taken_on(alloc, resolved_pso);
        if ty == D3D12_COMMAND_LIST_TYPE_BUNDLE.0 as usize {
            super::shader_code::in_bundle(resolved_pso);
        }
        let hr = real::dev_create_command_list(this, node, super::single::list_type(ty), alloc, resolved_pso, riid, ppv);
        if hr >= 0 && !ppv.is_null() && !(*ppv).is_null() {
            super::list_x::on_create(*ppv, alloc, pso, D3D12_COMMAND_LIST_TYPE(ty as i32));
        }
        hr
    };
    if dma && hr >= 0 && !ppv.is_null() {
        real::readopt(*ppv, real::Kind::DmaList);
        if std::env::var_os("XCL_WATCH_DMA").is_some() {
            crate::eh::watch_writes(*ppv as usize);
        }
    }
    // the title's inline D3D12.X code writes into the list object: it gets one of the
    // console's shape (`title_list`)
    if hr >= 0 && !ppv.is_null() && !(*ppv).is_null() && !super::console_list::enabled() {
        super::bind::reset(*ppv, alloc, pso);
        *ppv = super::title_list::wrap(*ppv);
    }
    hr
}

/// device #12 CreateCommandList(node mask, type, allocator, initial pipeline, riid, list):
/// console list types and the DMA list's IID
pub(super) unsafe extern "system" fn create_command_list_pc(this: *mut c_void, node: u32, ty: u32, alloc: usize, pso: usize, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    create_list(this, node, ty, alloc, pso, riid, ppv)
}

/// device #73 CreateCommandListX(params { type @0; node mask @8 }, allocator, initial
/// pipeline, riid, list)
pub(super) unsafe extern "system" fn create_command_list_x(this: *mut c_void, params: *const u32, alloc: usize, pso: usize, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    let (ty, node) = if params.is_null() { (0, 1) } else { (params.read_unaligned(), params.add(2).read_unaligned()) };
    create_list(this, node, ty, alloc, pso, riid, ppv)
}

/// device #60 CreateGraphicsPipelineStateX(desc, extension count, extensions, riid, pipeline):
/// the desc is a PC D3D12_GRAPHICS_PIPELINE_STATE_DESC with console shaders; the extensions
/// are not modelled
pub(super) unsafe extern "system" fn create_graphics_pso_x(this: *mut c_void, desc: *const c_void, extensions: u32, _ext: *const c_void, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    static N: AtomicU64 = AtomicU64::new(0);
    if extensions != 0 && once(&N, 1) {
        crate::xlog_info!("D3D12.X: CreateGraphicsPipelineStateX with {extensions} extension(s) – not modelled");
    }
    create_graphics_pso_pc(this, desc, riid, ppv)
}

/// device #10 CreateGraphicsPipelineState(desc, riid, pipeline): remembered as a base for
/// derived pipelines and tagged with `D3D12_PIPELINE_STATE_FLAG_DYNAMIC_DEPTH_BIAS` when supported.
pub(super) unsafe extern "system" fn create_graphics_pso_pc(this: *mut c_void, desc: *const c_void, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    checked_pso("CreateGraphicsPipelineState", create_graphics_pso_tracked(this, desc, riid, ppv), ppv)
}

/// A pipeline the title asked for and did not get: it keeps no pipeline object and skips every
/// draw that needs it (the first 16 failures are logged).
unsafe fn checked_pso(what: &str, hr: HRESULT, ppv: *mut *mut c_void) -> HRESULT {
    static FAILED: AtomicU64 = AtomicU64::new(0);
    if hr < 0 || ppv.is_null() || (*ppv).is_null() {
        let n = FAILED.fetch_add(1, Ordering::Relaxed);
        if n < 16 {
            crate::xlog_warn!("D3D12.X: {what} failed ({hr:#x}, pipeline {:?}) – failure #{}", ppv.as_ref().copied(), n + 1);
        }
    }
    hr
}

/// Cached result of `CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS16).DynamicDepthBiasSupported`:
/// -1 = not yet probed, 0 = unsupported, 1 = supported.
static DYN_DEPTH_BIAS: AtomicI8 = AtomicI8::new(-1);

/// Query `D3D12_FEATURE_D3D12_OPTIONS16` for native dynamic depth bias support and cache it.
pub(super) fn probe_dynamic_depth_bias(dev: &ID3D12Device) -> bool {
    let mut opts = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
    let supported = unsafe {
        dev.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS16,
            &mut opts as *mut _ as *mut c_void,
            std::mem::size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS16>() as u32,
        )
        .is_ok()
            && opts.DynamicDepthBiasSupported.as_bool()
    };
    DYN_DEPTH_BIAS.store(if supported { 1 } else { 0 }, Ordering::Release);
    crate::xlog_info!(
        "D3D12.X: native dynamic depth bias (OPTIONS16): {}",
        if supported { "supported (ID3D12GraphicsCommandList9::RSSetDepthBias)" } else { "unsupported (using patched-PSO fallback)" }
    );
    supported
}

/// Whether the D3D12 device supports `D3D12_PIPELINE_STATE_FLAG_DYNAMIC_DEPTH_BIAS` /
/// `ID3D12GraphicsCommandList9::RSSetDepthBias`. Lazily probes `dev` if not yet probed.
pub(super) unsafe fn dynamic_depth_bias_supported(dev: *mut c_void) -> bool {
    match DYN_DEPTH_BIAS.load(Ordering::Acquire) {
        1 => return true,
        0 => return false,
        _ => {}
    }
    if dev.is_null() {
        return false;
    }
    ID3D12Device::from_raw_borrowed(&dev).is_some_and(probe_dynamic_depth_bias)
}

/// Create a graphics PSO, enabling `D3D12_PIPELINE_STATE_FLAG_DYNAMIC_DEPTH_BIAS` when the
/// device supports it (retrying without the flag if creation fails), and record it as a base.
unsafe fn create_graphics_pso_tracked(this: *mut c_void, desc: *const c_void, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    let mut used_dynamic = false;
    let hr = if !desc.is_null() && crate::gpu::shader::readable(desc as usize, GFX_DESC) {
        let orig = GfxDesc((desc as *const [u8; GFX_DESC]).read_unaligned());
        let already_dynamic = rd32(&orig.0, PSO_FLAGS) & FLAG_DYNAMIC_DEPTH_BIAS != 0;
        let want_dynamic = !already_dynamic && rd32(&orig.0, SO_ENTRIES) == 0 && dynamic_depth_bias_supported(this);
        if want_dynamic {
            let mut dyn_desc = orig;
            enable_dynamic_depth_bias(&mut dyn_desc.0);
            let hr = real::dev_create_graphics_pso(this, dyn_desc.0.as_ptr() as *const c_void, riid, ppv);
            if hr >= 0 {
                used_dynamic = true;
                hr
            } else {
                real::dev_create_graphics_pso(this, desc, riid, ppv)
            }
        } else {
            used_dynamic = already_dynamic;
            real::dev_create_graphics_pso(this, desc, riid, ppv)
        }
    } else {
        real::dev_create_graphics_pso(this, desc, riid, ppv)
    };
    if hr >= 0 && !ppv.is_null() && !(*ppv).is_null() {
        note_base(*ppv, desc, used_dynamic);
    }
    hr
}

/// size of D3D12_GRAPHICS_PIPELINE_STATE_DESC
const GFX_DESC: usize = 0x290;
/// VS, PS, DS, HS, GS { bytecode; length } in the desc
const STAGES: [usize; 5] = [0x08, 0x18, 0x28, 0x38, 0x48];
const SO_ENTRIES: usize = 0x60;
const INPUT_LAYOUT: usize = 0x228;
const CACHED_PSO: usize = 0x278;
/// Flags field in D3D12_GRAPHICS_PIPELINE_STATE_DESC
const PSO_FLAGS: usize = 0x288;
const FLAG_DYNAMIC_DEPTH_BIAS: u32 = D3D12_PIPELINE_STATE_FLAG_DYNAMIC_DEPTH_BIAS.0 as u32;
/// RasterizerState.{DepthBias, DepthBiasClamp, SlopeScaledDepthBias} in D3D12_GRAPHICS_PIPELINE_STATE_DESC
const RASTERIZER_DEPTH_BIAS: usize = 0x1D0;
const RASTERIZER_DEPTH_BIAS_CLAMP: usize = 0x1D4;
const RASTERIZER_SLOPE_SCALED_DEPTH_BIAS: usize = 0x1D8;
/// Maximum cached depth-bias PSO variants across all base pipelines
const MAX_DEPTH_BIAS_PSOS: usize = 1024;
/// CreateDerivedPipelineStateX patch: { u32 part; payload } at this stride (the largest
/// payload is the blend state)
const PATCH: usize = 0x14C;

/// Dynamic depth-bias override from `RSSetDepthBiasX`, stored as canonical f32 bits for hashing.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub(super) struct DepthBias {
    pub bias: u32,
    pub clamp: u32,
    pub slope: u32,
}

impl DepthBias {
    pub(super) const ZERO: Self = Self { bias: 0, clamp: 0, slope: 0 };

    fn canon(v: f32) -> u32 {
        if v == 0.0 {
            0.0f32.to_bits()
        } else {
            v.to_bits()
        }
    }

    pub(super) fn new(bias: f32, clamp: f32, slope: f32) -> Self {
        Self { bias: Self::canon(bias), clamp: Self::canon(clamp), slope: Self::canon(slope) }
    }

    pub(super) fn is_zero(self) -> bool {
        self == Self::ZERO
    }

    pub(super) fn depth_bias(self) -> f32 {
        f32::from_bits(self.bias)
    }

    pub(super) fn depth_bias_clamp(self) -> f32 {
        f32::from_bits(self.clamp)
    }

    pub(super) fn slope_scaled_depth_bias(self) -> f32 {
        f32::from_bits(self.slope)
    }

    pub(super) fn from_desc(d: &[u8; GFX_DESC]) -> Self {
        let bias = i32::from_le_bytes(d[RASTERIZER_DEPTH_BIAS..RASTERIZER_DEPTH_BIAS + 4].try_into().unwrap()) as f32;
        let clamp = f32::from_le_bytes(d[RASTERIZER_DEPTH_BIAS_CLAMP..RASTERIZER_DEPTH_BIAS_CLAMP + 4].try_into().unwrap());
        let slope = f32::from_le_bytes(d[RASTERIZER_SLOPE_SCALED_DEPTH_BIAS..RASTERIZER_SLOPE_SCALED_DEPTH_BIAS + 4].try_into().unwrap());
        Self::new(bias, clamp, slope)
    }

    pub(super) fn patch_desc(self, d: &mut [u8; GFX_DESC]) {
        let bias_i32 = self.depth_bias().round() as i32;
        d[RASTERIZER_DEPTH_BIAS..RASTERIZER_DEPTH_BIAS + 4].copy_from_slice(&bias_i32.to_le_bytes());
        d[RASTERIZER_DEPTH_BIAS_CLAMP..RASTERIZER_DEPTH_BIAS_CLAMP + 4].copy_from_slice(&self.clamp.to_le_bytes());
        d[RASTERIZER_SLOPE_SCALED_DEPTH_BIAS..RASTERIZER_SLOPE_SCALED_DEPTH_BIAS + 4].copy_from_slice(&self.slope.to_le_bytes());
    }
}

fn enable_dynamic_depth_bias(d: &mut [u8; GFX_DESC]) {
    let flags = rd32(d, PSO_FLAGS) | FLAG_DYNAMIC_DEPTH_BIAS;
    d[PSO_FLAGS..PSO_FLAGS + 4].copy_from_slice(&flags.to_le_bytes());
}

fn clear_dynamic_depth_bias(d: &mut [u8; GFX_DESC]) {
    let flags = rd32(d, PSO_FLAGS) & !FLAG_DYNAMIC_DEPTH_BIAS;
    d[PSO_FLAGS..PSO_FLAGS + 4].copy_from_slice(&flags.to_le_bytes());
}

static LINEAGE_DEPTH_WRITE_PSOS: Mutex<Option<std::collections::HashSet<usize>>> = Mutex::new(None);

pub(super) fn note_lineage_depth_pso(pso: usize, enabled: bool, mask: D3D12_DEPTH_WRITE_MASK, func: D3D12_COMPARISON_FUNC) {
    super::dsv_trace::pso(pso, enabled && mask == D3D12_DEPTH_WRITE_MASK_ALL && func != D3D12_COMPARISON_FUNC_NEVER);
    super::census::pso(pso, enabled && mask == D3D12_DEPTH_WRITE_MASK_ALL && func != D3D12_COMPARISON_FUNC_NEVER);
    if super::depth_lineage::enabled() && pso != 0 && enabled
        && mask == D3D12_DEPTH_WRITE_MASK_ALL && func != D3D12_COMPARISON_FUNC_NEVER
    {
        LINEAGE_DEPTH_WRITE_PSOS.lock().unwrap().get_or_insert_with(Default::default).insert(pso);
    }
}

pub(super) fn lineage_depth_pso(pso: usize) -> bool {
    LINEAGE_DEPTH_WRITE_PSOS.lock().unwrap().as_ref().is_some_and(|psos| psos.contains(&pso))
}

/// A graphics pipeline desc as bytes, aligned like the struct for the runtime's reads.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
struct GfxDesc([u8; GFX_DESC]);

/// A title graphics pipeline's description, kept for CreateDerivedPipelineStateX and the
/// patched-PSO fallback of RSSetDepthBiasX. The input layout is copied; the shaders stay the
/// title's and are checked by hash when a pipeline is derived from it.
struct Base {
    desc: GfxDesc,
    shaders: [u64; 5],
    /// Whether this PSO was created with `D3D12_PIPELINE_STATE_FLAG_DYNAMIC_DEPTH_BIAS`.
    dynamic_depth_bias: bool,
    /// Original static `RasterizerState.{DepthBias, DepthBiasClamp, SlopeScaledDepthBias}`.
    static_bias: DepthBias,
    _elems: Vec<[u8; 32]>,
    _names: Vec<CString>,
}

// the desc points into `_elems` / `_names` and the title's shaders; nothing is mutated
unsafe impl Send for Base {}
unsafe impl Sync for Base {}

static BASES: Mutex<Option<HashMap<usize, Arc<Base>>>> = Mutex::new(None);
/// Cached derived PSOs for `RSSetDepthBiasX`: (base PSO, override) → owned derived PSO.
/// Released when the base PSO is released in `forget_base`.
static DEPTH_BIAS_PSOS: Mutex<Option<HashMap<(usize, DepthBias), usize>>> = Mutex::new(None);

fn rd32(d: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(d[o..o + 4].try_into().unwrap())
}

fn rd64(d: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(d[o..o + 8].try_into().unwrap())
}

/// hash of each stage's bytecode (0: none); None when one is not readable
unsafe fn stage_hashes(d: &[u8; GFX_DESC]) -> Option<[u64; 5]> {
    let mut h = [0; 5];
    for (k, &o) in STAGES.iter().enumerate() {
        let (p, n) = (rd64(d, o) as usize, rd64(d, o + 8) as usize);
        if p != 0 && n != 0 {
            if !crate::gpu::shader::readable(p, n) {
                return None;
            }
            h[k] = crate::gpu::shader::fnv64(std::slice::from_raw_parts(p as *const u8, n));
        }
    }
    Some(h)
}

/// Remember a title graphics pipeline's description (not with stream output).
unsafe fn note_base(pso: *mut c_void, desc: *const c_void, dynamic_depth_bias: bool) {
    if pso.is_null() || desc.is_null() || !crate::gpu::shader::readable(desc as usize, GFX_DESC) {
        return;
    }
    let mut d = GfxDesc((desc as *const [u8; GFX_DESC]).read_unaligned());
    if rd32(&d.0, SO_ENTRIES) != 0 {
        return;
    }
    let Some(shaders) = stage_hashes(&d.0) else { return };
    let static_bias = DepthBias::from_desc(&d.0);
    let (p, n) = (rd64(&d.0, INPUT_LAYOUT) as usize, rd32(&d.0, INPUT_LAYOUT + 8) as usize);
    let (mut elems, mut names) = (Vec::new(), Vec::new());
    if n > 0 {
        if p == 0 || n > 64 || !crate::gpu::shader::readable(p, 32 * n) {
            return;
        }
        for i in 0..n {
            // D3D12_INPUT_ELEMENT_DESC { SemanticName @0; … }
            let mut e = ((p + 32 * i) as *const [u8; 32]).read_unaligned();
            let s = rd64(&e, 0) as *const c_char;
            let name = if s.is_null() { CString::default() } else { CStr::from_ptr(s).to_owned() };
            e[0..8].copy_from_slice(&(name.as_ptr() as u64).to_le_bytes());
            names.push(name);
            elems.push(e);
        }
    }
    let at = if elems.is_empty() { 0 } else { elems.as_ptr() as u64 };
    d.0[INPUT_LAYOUT..INPUT_LAYOUT + 8].copy_from_slice(&at.to_le_bytes());
    d.0[CACHED_PSO..CACHED_PSO + 16].fill(0);
    let base = Arc::new(Base { desc: d, shaders, dynamic_depth_bias, static_bias, _elems: elems, _names: names });
    BASES.lock().unwrap().get_or_insert_with(HashMap::new).insert(pso as usize, base);
}

/// Depth-bias metadata for a tracked graphics PSO: `(created_with_dynamic_depth_bias, static_bias)`.
pub(super) fn base_depth_bias_info(pso: usize) -> Option<(bool, DepthBias)> {
    if pso == 0 {
        return None;
    }
    BASES.lock().unwrap().as_ref()?.get(&pso).map(|b| (b.dynamic_depth_bias, b.static_bias))
}

#[cfg(test)]
pub(super) fn depth_bias_cache_len() -> usize {
    DEPTH_BIAS_PSOS.lock().unwrap().as_ref().map_or(0, HashMap::len)
}

#[cfg(test)]
pub(super) fn register_test_base(pso: usize, dynamic_depth_bias: bool, static_bias: DepthBias) {
    let base = Arc::new(Base {
        desc: GfxDesc([0u8; GFX_DESC]),
        shaders: [0; 5],
        dynamic_depth_bias,
        static_bias,
        _elems: Vec::new(),
        _names: Vec::new(),
    });
    BASES.lock().unwrap().get_or_insert_with(HashMap::new).insert(pso, base);
}

/// A pipeline released for good is no longer a base; its cached depth-bias variants go with it.
pub(super) fn base_count() -> usize {
    BASES.lock().unwrap().as_ref().map_or(0, HashMap::len)
}

pub(super) fn forget_base(pso: usize) {
    if super::depth_lineage::enabled() {
        if let Some(psos) = LINEAGE_DEPTH_WRITE_PSOS.lock().unwrap().as_mut() {
            psos.remove(&pso);
        }
    }
    if let Some(m) = BASES.lock().unwrap().as_mut() {
        m.remove(&pso);
    }
    let gone: Vec<usize> = {
        let mut g = DEPTH_BIAS_PSOS.lock().unwrap();
        match g.as_mut() {
            Some(m) => {
                let mut out = Vec::new();
                m.retain(|&(base, _), &mut derived| {
                    if base == pso {
                        out.push(derived);
                        false
                    } else {
                        true
                    }
                });
                out
            }
            None => Vec::new(),
        }
    };
    // release outside the lock: pso_release calls forget_pso -> forget_base on each derived PSO
    for derived in gone {
        super::pso_async::release(derived);
    }
}

/// Derive (or reuse from cache) a graphics PSO from `base` with patched rasterizer depth-bias
/// fields for `RSSetDepthBiasX`. Returns `None` if `base` is unknown, its shaders are gone,
/// the cache cap is reached, or creation fails.
pub(super) unsafe fn depth_bias_pso(dev: *mut c_void, base: usize, bias: DepthBias) -> Option<usize> {
    static N: AtomicU64 = AtomicU64::new(0);
    if dev.is_null() || base == 0 {
        return None;
    }
    if let Some(&cached) = DEPTH_BIAS_PSOS.lock().unwrap().as_ref().and_then(|m| m.get(&(base, bias))) {
        return Some(cached);
    }
    let b = BASES.lock().unwrap().as_ref().and_then(|m| m.get(&base).cloned())?;
    if stage_hashes(&b.desc.0) != Some(b.shaders) {
        if once(&N, 4) {
            crate::xlog_warn!("D3D12.X: RSSetDepthBiasX – shaders of base pipeline {base:#x} are gone");
        }
        return None;
    }
    let mut d = b.desc;
    clear_dynamic_depth_bias(&mut d.0);
    bias.patch_desc(&mut d.0);
    let mut out: *mut c_void = std::ptr::null_mut();
    let hr = real::dev_create_graphics_pso(dev, d.0.as_ptr() as *const c_void, &IID_PIPELINE_STATE, &mut out);
    if hr < 0 || out.is_null() {
        if once(&N, 4) {
            crate::xlog_warn!("D3D12.X: RSSetDepthBiasX – deriving pipeline from {base:#x} failed ({hr:#x})");
        }
        return None;
    }
    let derived = out as usize;
    let mut release_extra = 0usize;
    let result = {
        // re-check base liveness so we never leak a derived PSO for a concurrently released base
        let alive = BASES.lock().unwrap().as_ref().is_some_and(|m| m.contains_key(&base));
        let mut g = DEPTH_BIAS_PSOS.lock().unwrap();
        let map = g.get_or_insert_with(HashMap::new);
        if !alive {
            release_extra = derived;
            None
        } else if let Some(&existing) = map.get(&(base, bias)) {
            release_extra = derived;
            Some(existing)
        } else if map.len() >= MAX_DEPTH_BIAS_PSOS {
            if once(&N, 1) {
                crate::xlog_warn!("D3D12.X: RSSetDepthBiasX – derived PSO cache full ({MAX_DEPTH_BIAS_PSOS})");
            }
            release_extra = derived;
            None
        } else {
            map.insert((base, bias), derived);
            Some(derived)
        }
    };
    if release_extra != 0 {
        super::pso_async::release(release_extra);
    }
    result
}

/// Apply one CreateDerivedPipelineStateX patch to a desc: part 0 = depth-stencil state, 1 =
/// rasterizer state, 2 = blend state, 3 = sample mask. Ok(false): part 5 (seen on Fortnite,
/// 0x30 bytes, meaning unknown) – not applied. Err: an unknown part.
fn apply_patch(d: &mut [u8; GFX_DESC], patch: &[u8; PATCH]) -> Result<bool, u32> {
    let (at, n) = match rd32(patch, 0) {
        0 => (0x1F0, 0x34),
        1 => (0x1C4, 0x2C),
        2 => (0x78, 0x148),
        3 => (0x1C0, 4),
        5 => return Ok(false),
        t => return Err(t),
    };
    d[at..at + n].copy_from_slice(&patch[4..4 + n]);
    Ok(true)
}

/// device #55 CreateDerivedPipelineStateX(base, patch count, patches, riid, pipeline): the
/// base pipeline's description with the patched parts, created as a new pipeline (itself a
/// base for further ones)
pub(super) unsafe extern "system" fn create_derived_pso_x(this: *mut c_void, base: *mut c_void, count: u32, patches: *const u8, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    static N: AtomicU64 = AtomicU64::new(0);
    static UNMODELLED: AtomicU64 = AtomicU64::new(0);
    if ppv.is_null() {
        return E_INVALIDARG;
    }
    *ppv = std::ptr::null_mut();
    let found = BASES.lock().unwrap().as_ref().and_then(|m| m.get(&(base as usize)).cloned());
    let Some(b) = found else {
        if once(&N, 4) {
            crate::xlog_warn!("D3D12.X: CreateDerivedPipelineStateX – base pipeline {base:?} unknown (its creation failed, or it has stream output)");
        }
        return E_FAIL;
    };
    if stage_hashes(&b.desc.0) != Some(b.shaders) {
        if once(&N, 4) {
            crate::xlog_warn!("D3D12.X: CreateDerivedPipelineStateX – the shaders of base pipeline {base:?} are gone");
        }
        return E_FAIL;
    }
    let n = count as usize;
    if n > 64 || (n > 0 && (patches.is_null() || !crate::gpu::shader::readable(patches as usize, n * PATCH))) {
        return E_INVALIDARG;
    }
    let mut d = b.desc;
    for i in 0..n {
        let patch = &*(patches.add(i * PATCH) as *const [u8; PATCH]);
        match apply_patch(&mut d.0, patch) {
            Ok(true) => {}
            Ok(false) => {
                if once(&UNMODELLED, 1) {
                    crate::xlog_info!("D3D12.X: CreateDerivedPipelineStateX – patch part 5 not modelled (ignored)");
                }
            }
            Err(t) => {
                if once(&N, 4) {
                    crate::xlog_warn!("D3D12.X: CreateDerivedPipelineStateX – unknown patch part {t}");
                }
                return E_FAIL;
            }
        }
    }
    let desc = d.0.as_ptr() as *const c_void;
    create_graphics_pso_tracked(this, desc, riid, ppv)
}

/// device #86 CreatePipelineState(stream desc, riid, pipeline)
pub(super) unsafe extern "system" fn create_pipeline_state_x(this: *mut c_void, desc: *const c_void, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    checked_pso("CreatePipelineState", real::dev_create_pipeline_state(this, desc, riid, ppv), ppv)
}

/// device #56 / #66 SerializePipelineStateX: not available in a release title
pub(super) unsafe extern "system" fn serialize_pso_x(_this: *mut c_void, _pso: *mut c_void) -> HRESULT {
    E_ACCESSDENIED
}

/// device #57 / #67 Deserialize{Graphics,Compute}PipelineStateX(state, riid, pipeline): the
/// serialised form is the console driver's; the title creates the pipeline from its desc
pub(super) unsafe extern "system" fn deserialize_pso_x(_this: *mut c_void, _state: *const u8, _riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    static N: AtomicU64 = AtomicU64::new(0);
    if once(&N, 1) {
        crate::xlog_warn!("D3D12.X: DeserializePipelineStateX – console pipeline caches are not supported");
    }
    if !ppv.is_null() {
        *ppv = std::ptr::null_mut();
    }
    E_NOTIMPL
}

/// D3D12XBOX_DEBUG_FLAGS last set by #52 (0: none, the console's default)
static DEBUG_FLAGS: AtomicU32 = AtomicU32::new(0);

/// device #52 SetDebugFlagsX(flags): the console's debug validation is not modelled; the flags
/// are remembered, and #53 gives them back
pub(super) unsafe extern "system" fn set_debug_flags_x(_this: *mut c_void, flags: u32) -> HRESULT {
    static N: AtomicU64 = AtomicU64::new(0);
    DEBUG_FLAGS.store(flags, Ordering::Relaxed);
    if flags != 0 && once(&N, 4) {
        crate::xlog_info!("D3D12.X: SetDebugFlagsX({flags:#x}) – the console's debug validation is not modelled");
    }
    S_OK
}

/// device #53 GetDebugFlagsX: the flags #52 set, by value (GDK 261000, d3d12_xs.h:22338-22341)
pub(super) unsafe extern "system" fn get_debug_flags_x(_this: *mut c_void) -> u32 {
    DEBUG_FLAGS.load(Ordering::Relaxed)
}

/// Open page pools, by handle - 1 (a console HANDLE of 0 is none)
static PAGE_POOLS: Mutex<Vec<(u64, u32)>> = Mutex::new(Vec::new());

/// device #74 RegisterPagePoolX(address, pages, handle out): the console's page pool handle is a
/// HANDLE (GDK 261000, d3d12_xs.h:22460-22466), which #75 hands back
pub(super) unsafe extern "system" fn register_page_pool_x(_this: *mut c_void, va: u64, pages: u32, out: *mut usize) -> HRESULT {
    if va == 0 || pages == 0 {
        return E_INVALIDARG;
    }
    let mut p = PAGE_POOLS.lock().unwrap();
    let i = p.iter().position(|&e| e == (va, pages)).unwrap_or_else(|| {
        p.push((va, pages));
        p.len() - 1
    });
    if !out.is_null() {
        *out = i + 1;
    }
    S_OK
}

/// device #75 UnregisterPagePoolX(handle)
pub(super) unsafe extern "system" fn unregister_page_pool_x(_this: *mut c_void, handle: usize) -> HRESULT {
    match PAGE_POOLS.lock().unwrap().get_mut(handle.wrapping_sub(1)) {
        Some(e) if handle != 0 && e.1 != 0 => {
            *e = (0, 0);
            S_OK
        }
        _ => E_FAIL,
    }
}

/// device #45 / #77 CreateComponentPlacedResourceX / …X1(component addresses, resource desc,
/// initial state, clear value, riid, resource): the console places a resource's components
/// (colour samples, CMask, DCC, HTile, stencil) at addresses of their own, and the block's first
/// address is the resource's own (its colour, or depth, samples) – GDK 261000,
/// d3d12_xs.h:15058-15090, 22297-22306, 22483-22492. The PC has one address for a resource: it is
/// placed at that first one, and the further components are logged (first 4) and not modelled.
pub(super) unsafe extern "system" fn create_component_placed_resource_x(this: *mut c_void, locations: *const u64, desc: *const u8, state: u32, clear: *const c_void, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    static N: AtomicU64 = AtomicU64::new(0);
    if locations.is_null() || !crate::gpu::shader::readable(locations as usize, 8) {
        if !ppv.is_null() {
            *ppv = std::ptr::null_mut();
        }
        return E_INVALIDARG;
    }
    let base = locations.read_unaligned();
    if base == 0 {
        if !ppv.is_null() {
            *ppv = std::ptr::null_mut();
        }
        return E_INVALIDARG;
    }
    if crate::gpu::shader::readable(locations as usize, 0x20) {
        let c: [u64; 4] = (locations as *const [u64; 4]).read_unaligned();
        if c[1..].iter().any(|&a| a != 0) && once(&N, 4) {
            crate::xlog_info!(
                "D3D12.X: component-placed resource at {base:#x}: its further components ({:#x}, {:#x}, {:#x}) have no PC equivalent – the resource is placed at its first address",
                c[1], c[2], c[3]
            );
        }
    }
    create_placed_resource_x(this, base, desc, state, clear, riid, ppv)
}

/// device #77 CreateComponentPlacedResourceX1: as #45, with the console resource desc (its PC
/// fields first, its DCC options after: GDK 261000, d3d12_xs.h:15121-15135)
pub(super) unsafe extern "system" fn create_component_placed_resource_x1(this: *mut c_void, locations: *const u64, desc: *const u8, state: u32, clear: *const c_void, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    create_component_placed_resource_x(this, locations, desc, state, clear, riid, ppv)
}

/// How far into its resource a console view's own address (`ResourceLocation`) lies: 0 when the
/// view names the resource's start, or its address is not known. A view of a placed
/// sub-allocation names its own address, not the resource's base.
unsafe fn view_offset(res: *mut c_void, va: u64, what: &'static str) -> u64 {
    static N: AtomicU64 = AtomicU64::new(0);
    if res.is_null() || va == 0 {
        return 0;
    }
    let Some(own) = real::title_address(res as usize) else { return 0 };
    let Some(delta) = va.checked_sub(own as u64).filter(|&d| d != 0) else { return 0 };
    if once(&N, 8) {
        crate::xlog_info!("D3D12.X: {what} names {va:#x}, {delta:#x} bytes into the resource at {own:#x}");
    }
    delta
}

/// A buffer view's element size in bytes, for `FirstElement` arithmetic: the structure stride,
/// or the element's own size for a raw (4) or a typed (its format's) view.
fn buffer_element(format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT, stride: u32, raw: bool) -> u64 {
    match (raw, stride) {
        (true, _) => 4,
        (false, 0) => crate::gpu::desc::format_bytes(crate::gpu::desc::gfx10_format(format).unwrap_or(22)) as u64,
        (false, s) => s as u64,
    }
}

/// A buffer view's first element for a view `delta` bytes into its resource.
fn first_element(first: u64, delta: u64, element: u64, what: &'static str) -> u64 {
    static N: AtomicU64 = AtomicU64::new(0);
    if delta == 0 {
        return first;
    }
    if element == 0 || delta % element != 0 {
        if once(&N, 4) {
            crate::xlog_warn!("D3D12.X: {what}: {delta:#x} bytes into the resource is not a whole number of {element}-byte elements – the resource's own first element is used");
        }
        return first;
    }
    first + delta / element
}

/// A console SRV desc's PC part and the address the view names, from its 0x40 bytes: the PC desc
/// first (0x28 bytes), then ResourceLocation, the console's image format, memory type and LOD
/// hints (GDK 261000, d3d12_xs.h:16037-16058)
fn console_srv_desc(x: &[u8; 0x40]) -> (D3D12_SHADER_RESOURCE_VIEW_DESC, u64) {
    let v = unsafe { (x.as_ptr() as *const D3D12_SHADER_RESOURCE_VIEW_DESC).read_unaligned() };
    (v, u64::from_le_bytes(x[0x28..0x30].try_into().unwrap()))
}

/// A console UAV desc's PC part, the address the view names and its counter's, from its 0x40
/// bytes: the PC desc first (0x28 bytes), then ResourceLocation, CounterResourceLocation and the
/// console's memory type (GDK 261000, d3d12_xs.h:16391-16412)
fn console_uav_desc(x: &[u8; 0x40]) -> (D3D12_UNORDERED_ACCESS_VIEW_DESC, u64, u64) {
    let v = unsafe { (x.as_ptr() as *const D3D12_UNORDERED_ACCESS_VIEW_DESC).read_unaligned() };
    (v, u64::from_le_bytes(x[0x28..0x30].try_into().unwrap()), u64::from_le_bytes(x[0x30..0x38].try_into().unwrap()))
}

/// device #46 CreatePlacedShaderResourceViewX(resource (may be null), console view desc,
/// destination): the console desc's PC part goes to #18, which keeps the console descriptor heap
/// in step
pub(super) unsafe extern "system" fn create_placed_srv_view_x(this: *mut c_void, res: *mut c_void, desc: *const u8, cpu: u64) {
    if desc.is_null() {
        return real::dev_create_srv_x(this, res, std::ptr::null(), cpu);
    }
    if !crate::gpu::shader::readable(desc as usize, 0x40) {
        return;
    }
    let (mut v, va) = console_srv_desc(&(desc as *const [u8; 0x40]).read_unaligned());
    if res.is_null() {
        static NONE: AtomicU64 = AtomicU64::new(0);
        if once(&NONE, 4) {
            crate::xlog_info!("D3D12.X: a placed SRV names {va:#x} with no resource: a PC view of no resource reads zeros");
        }
    }
    let delta = view_offset(res, va, "an SRV");
    if v.ViewDimension == D3D12_SRV_DIMENSION_BUFFER {
        let format = v.Format;
        let b = &mut v.Anonymous.Buffer;
        let raw = b.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0;
        b.FirstElement = first_element(b.FirstElement, delta, buffer_element(format, b.StructureByteStride, raw), "an SRV's buffer");
    }
    real::dev_create_srv_x(this, res, &v, cpu)
}

/// device #47 CreatePlacedUnorderedAccessViewX(resource (may be null), console view desc,
/// destination): as #46 with the UAV desc, whose counter's address is at +0x30 – a PC UAV counts
/// in a counter resource, not at an address, so no counter is bound (logged).
pub(super) unsafe extern "system" fn create_placed_uav_view_x(this: *mut c_void, res: *mut c_void, desc: *const u8, cpu: u64) {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    if desc.is_null() {
        return real::dev_create_uav_x(this, res, std::ptr::null_mut(), std::ptr::null(), cpu);
    }
    if !crate::gpu::shader::readable(desc as usize, 0x40) {
        return;
    }
    let (mut v, va, counter) = console_uav_desc(&(desc as *const [u8; 0x40]).read_unaligned());
    if res.is_null() {
        static NONE: AtomicU64 = AtomicU64::new(0);
        if once(&NONE, 4) {
            crate::xlog_info!("D3D12.X: a placed UAV names {va:#x} with no resource: a PC view of no resource reads and writes nothing");
        }
    }
    let delta = view_offset(res, va, "a UAV");
    if v.ViewDimension == D3D12_UAV_DIMENSION_BUFFER {
        let format = v.Format;
        let b = &mut v.Anonymous.Buffer;
        let raw = b.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0;
        b.FirstElement = first_element(b.FirstElement, delta, buffer_element(format, b.StructureByteStride, raw), "a UAV's buffer");
    }
    if counter != 0 && once(&COUNTER, 4) {
        crate::xlog_warn!("D3D12.X: CreatePlacedUnorderedAccessViewX: the view counts at {counter:#x} – a PC UAV counts in a counter resource, not at an address: no counter bound");
    }
    real::dev_create_uav_x(this, res, std::ptr::null_mut(), &v, cpu)
}

/// device #49 SetDriverHintX(feature, value): hints for the console's driver (VRAM spill,
/// statistics, context rolls …; GDK 261000, d3d12_xs.h:13211-13236). The PC's driver takes none
/// of them: each distinct hint is logged (first 8), and 0 is returned as before – the 261000
/// header's UINT64 return has no documented meaning.
pub(super) unsafe extern "system" fn set_driver_hint_x(_this: *mut c_void, feature: u64, value: u64) -> u64 {
    static N: AtomicU64 = AtomicU64::new(0);
    static SEEN: Mutex<Option<Vec<(u64, u64)>>> = Mutex::new(None);
    let mut g = SEEN.lock().unwrap();
    let v = g.get_or_insert_with(Vec::new);
    if !v.contains(&(feature, value)) {
        v.push((feature, value));
        if once(&N, 8) {
            crate::xlog_info!("D3D12.X: SetDriverHintX(feature {feature}, value {value}) – driver hints are the console driver's, not passed on");
        }
    }
    0
}

/// device #50 SetHangCallbacksX(begin, print, dump): the console calls them when the GPU hangs;
/// XCL's own hang detection does not call into the title (`hang`)
pub(super) unsafe extern "system" fn set_hang_callbacks_x(_this: *mut c_void, begin: usize, print: usize, dump: usize) {
    static N: AtomicU64 = AtomicU64::new(0);
    if once(&N, 1) {
        crate::xlog_info!("D3D12.X: SetHangCallbacksX(begin {begin:#x}, print {print:#x}, dump {dump:#x}) – the console's hang callbacks are not called");
    }
}

/// device #51 ReportGpuHangX(flags): the title reports a GPU hang of its own (first 4 logged)
pub(super) unsafe extern "system" fn report_gpu_hang_x(_this: *mut c_void, flags: u32) {
    static N: AtomicU64 = AtomicU64::new(0);
    if once(&N, 4) {
        crate::xlog_warn!("D3D12.X: ReportGpuHangX(flags {flags:#x}): the title reports a GPU hang");
    }
}

/// device #54 SetDebugCallbackX(callback, context): the console's debug layer calls it; the PC's
/// validation is not modelled
pub(super) unsafe extern "system" fn set_debug_callback_x(_this: *mut c_void, callback: usize, context: usize) {
    static N: AtomicU64 = AtomicU64::new(0);
    if once(&N, 4) {
        crate::xlog_info!("D3D12.X: SetDebugCallbackX(callback {callback:#x}, context {context:#x}) – the console's debug layer is not modelled");
    }
}

/// device #58 EnableManualGraphicsTLBInvalidationX(enabled): the console invalidates the graphics
/// TLB by hand after overwriting evicted tiled memory; the PC's driver does its own
pub(super) unsafe extern "system" fn enable_manual_tlb_invalidation_x(_this: *mut c_void, enabled: i32) {
    static N: AtomicU64 = AtomicU64::new(0);
    if enabled != 0 && once(&N, 4) {
        crate::xlog_info!("D3D12.X: EnableManualGraphicsTLBInvalidationX(true) – the PC driver invalidates its own TLB");
    }
}

/// The console's default MSAA parameters for a sample count: every requested sample is exposed to
/// the pixel shader (as on the PC), nothing is converted from detail to exposed samples, the mask
/// is applied before centroid determination, and the anchor, iteration, mask-export and
/// alpha-to-mask sample counts are the surface's – GDK 261000, d3d12_xs.h:12929-12963.
fn msaa_parameters(samples: u32) -> [u32; 2] {
    let log2 = samples.max(1).next_power_of_two().trailing_zeros().min(4);
    let dword0 = log2 | (log2 << 7);
    let dword1 = log2 | (log2 << 3) | (log2 << 6) | (log2 << 9);
    [dword0, dword1]
}

/// device #59 GetDefaultMSAAParametersX(sample desc, sample locations, centroid priorities, MSAA
/// parameters): the parameters come from the sample count; the console's per-quad sample pattern
/// is not modelled – the PC rasterizer's own standard pattern applies – so those are zeroed, which
/// is logged once (GDK 261000, d3d12_xs.h:22370-22376)
pub(super) unsafe extern "system" fn get_default_msaa_parameters_x(_this: *mut c_void, sample: *const [u32; 2], locations: *mut u8, centroids: *mut u8, params: *mut [u32; 2]) -> HRESULT {
    static PATTERN: AtomicU64 = AtomicU64::new(0);
    if sample.is_null() {
        return E_INVALIDARG;
    }
    let count = (sample as *const [u32; 2]).read_unaligned()[0];
    if !matches!(count, 1 | 2 | 4 | 8 | 16) {
        return E_INVALIDARG;
    }
    if !locations.is_null() {
        if once(&PATTERN, 1) {
            crate::xlog_info!("D3D12.X: GetDefaultMSAAParametersX: the console's per-quad sample pattern is not modelled – zeroed, the PC rasterizer's standard pattern applies");
        }
        std::ptr::write_bytes(locations, 0, 0x80);
    }
    if !centroids.is_null() {
        std::ptr::write_bytes(centroids, 0, 0x10);
    }
    if !params.is_null() {
        params.write_unaligned(msaa_parameters(count));
    }
    S_OK
}

/// Size of one D3D12XBOX_DERIVED_COMPUTE_STATE_DESC: the type and its shader-limits union, all
/// 4-byte fields (GDK 261000, d3d12_xs.h:14071-14078, 13984-14001)
const DERIVED_COMPUTE_STATE_DESC: usize = 28;

/// device #63 CreateDerivedComputePipelineStateX(base pipeline, count, descs, riid, pipeline): the
/// only derived compute state is the shader limits – wave, threadgroup and walk limits of the
/// console's scheduler, which the PC does not have (GDK 261000, d3d12_xs.h:14064-14078). The
/// derived pipeline is therefore the base one, handed back as a new reference; the limits are
/// logged (first 4).
pub(super) unsafe extern "system" fn create_derived_compute_pso_x(_this: *mut c_void, base: *mut c_void, count: u32, descs: *const u8, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    static N: AtomicU64 = AtomicU64::new(0);
    if ppv.is_null() {
        return E_INVALIDARG;
    }
    *ppv = std::ptr::null_mut();
    let n = count as usize;
    if n > 64 || (n != 0 && (descs.is_null() || !crate::gpu::shader::readable(descs as usize, n * DERIVED_COMPUTE_STATE_DESC))) {
        return E_INVALIDARG;
    }
    for i in 0..n {
        let ty = (descs.add(i * DERIVED_COMPUTE_STATE_DESC) as *const u32).read_unaligned();
        if ty != 0 {
            if once(&N, 4) {
                crate::xlog_warn!("D3D12.X: CreateDerivedComputePipelineStateX: derived state type {ty} is not the shader limits");
            }
            return E_INVALIDARG;
        }
    }
    if base.is_null() {
        return E_INVALIDARG;
    }
    if !riid.is_null() && guid_bytes(&riid.read_unaligned()) != guid_bytes(&IID_PIPELINE_STATE) {
        if once(&N, 4) {
            crate::xlog_warn!("D3D12.X: CreateDerivedComputePipelineStateX: IID other than ID3D12PipelineState's");
        }
        return E_NOINTERFACE;
    }
    if once(&N, 4) {
        crate::xlog_info!("D3D12.X: CreateDerivedComputePipelineStateX ({n} shader-limit set(s)): the PC has no console shader limits – the base pipeline is returned");
    }
    let (addref, _) = real::original_or_native(base, 1);
    let addref: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(addref);
    addref(base);
    *ppv = base;
    S_OK
}

/// Handles given out by `RegisterCustomFenceLocationX` (a console HANDLE of 0 is none)
static FENCE_LOCATION_HANDLES: AtomicU32 = AtomicU32::new(0);

/// device #64 RegisterCustomFenceLocationX(fence address, name): a fence the console's hang dump
/// reports on; the handle (from 1) is remembered so #65 can be answered
pub(super) unsafe extern "system" fn register_custom_fence_location_x(_this: *mut c_void, va: u64, _name: *const u16) -> u32 {
    static N: AtomicU64 = AtomicU64::new(0);
    let handle = FENCE_LOCATION_HANDLES.fetch_add(1, Ordering::Relaxed) + 1;
    if once(&N, 4) {
        crate::xlog_info!("D3D12.X: RegisterCustomFenceLocationX({va:#x}): handle {handle} – the console reports these only in its hang dump");
    }
    handle
}

/// device #65 UnregisterCustomFenceLocationX(handle)
pub(super) unsafe extern "system" fn unregister_custom_fence_location_x(_this: *mut c_void, handle: u32) {
    static N: AtomicU64 = AtomicU64::new(0);
    if (handle == 0 || handle > FENCE_LOCATION_HANDLES.load(Ordering::Relaxed)) && once(&N, 4) {
        crate::xlog_warn!("D3D12.X: UnregisterCustomFenceLocationX({handle}): not a handle this device gave out");
    }
}

/// D3D12XBOX_GPU_HARDWARE_CONFIGURATION: the GPU's clock in Hz and the hardware version, 16 bytes
/// with the GDK struct's padding named so a title reads no stack bytes (GDK 261000,
/// d3d12_xs.h:17750-17754)
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GpuHardwareConfiguration {
    pub frequency: u64,
    pub version: u32,
    pub reserved: u32,
}

/// device #68 GetGpuHardwareConfigurationX(configuration out): the console's GPU clock and
/// hardware version, from the device type this run is
pub(super) unsafe extern "system" fn get_gpu_hardware_configuration_x(_this: *mut c_void, out: *mut GpuHardwareConfiguration) {
    static N: AtomicU64 = AtomicU64::new(0);
    if out.is_null() {
        return;
    }
    let (frequency, version) = if crate::state::config().is_series_s() {
        (LOCKHART_GPU_CLOCK, XBOX_HARDWARE_VERSION_LOCKHART)
    } else {
        (ANACONDA_GPU_CLOCK, XBOX_HARDWARE_VERSION_ANACONDA)
    };
    out.write_unaligned(GpuHardwareConfiguration { frequency, version, reserved: 0 });
    if once(&N, 1) {
        crate::xlog_info!("D3D12.X: GetGpuHardwareConfigurationX: {frequency} Hz, hardware version {version}");
    }
}

/// device #69 SetDebugErrorFilterX(error identifier, filter flags): the console's debug layer's
/// per-error filtering; not modelled (first 4 logged)
pub(super) unsafe extern "system" fn set_debug_error_filter_x(_this: *mut c_void, id: u32, flags: u32) {
    static N: AtomicU64 = AtomicU64::new(0);
    if once(&N, 4) {
        crate::xlog_info!("D3D12.X: SetDebugErrorFilterX(error {id}, flags {flags:#x}) – the console's debug layer is not modelled");
    }
}

/// `SetGpuMemoryPriorityX` last set (0: not set – the console's default is 5)
static GPU_MEMORY_PRIORITY: AtomicU32 = AtomicU32::new(0);

/// device #72 SetGpuMemoryPriorityX(priority): the console raises GPU memory traffic's priority
/// against CPU, audio and IO traffic (5, its default, to 10; GDK 261000, d3d12_xs.h:22448-22452).
/// The PC has no such knob: the value is kept for the log and for XCL's own reports.
pub(super) unsafe extern "system" fn set_gpu_memory_priority_x(_this: *mut c_void, priority: u32) -> HRESULT {
    static N: AtomicU64 = AtomicU64::new(0);
    if !(5..=10).contains(&priority) {
        if once(&N, 4) {
            crate::xlog_warn!("D3D12.X: SetGpuMemoryPriorityX({priority}): the console takes 5 (its default) to 10");
        }
        return E_INVALIDARG;
    }
    GPU_MEMORY_PRIORITY.store(priority, Ordering::Relaxed);
    if once(&N, 4) {
        crate::xlog_info!("D3D12.X: SetGpuMemoryPriorityX({priority}): GPU memory traffic priority is the console's memory controller's; XCL keeps none");
    }
    S_OK
}

#[cfg(test)]
pub(super) fn gpu_memory_priority() -> u32 {
    GPU_MEMORY_PRIORITY.load(Ordering::Relaxed)
}

/// device #82 CreateCounterSetX(counter set desc, riid, counter set): the console samples its GPU
/// hardware counters through the set (GDK 261000, d3d12_xs.h:11259-11300, 22518-22522); the PC
/// exposes none of those counters, and the command list's counting calls are not modelled either:
/// no object is made, and the title sees the failure (logged once)
pub(super) unsafe extern "system" fn create_counter_set_x(_this: *mut c_void, _desc: *const u8, _riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    static N: AtomicU64 = AtomicU64::new(0);
    if !ppv.is_null() {
        *ppv = std::ptr::null_mut();
    }
    if once(&N, 1) {
        crate::xlog_warn!("D3D12.X: CreateCounterSetX: the console's GPU hardware counters are not modelled – no counter set is made");
    }
    E_NOTIMPL
}

/// `XCL_ANISO_PASS=1`: the console desc's own filters and its maximum anisotropy reach the PC
/// sampler (`0`: every console sampler is the PC's anisotropic one, as before).
fn aniso_pass() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("XCL_ANISO_PASS").is_ok_and(|v| v.trim() == "1"))
}

/// device #61 CreateSamplerX(desc, destination): the title uses it for anisotropic samplers;
/// the console desc (0x6C bytes) carries the PC fields at other offsets (+0x18 address U / V /
/// W, +0x24 / +0x28 min / max LOD, +0x2C bias, +0x34 max anisotropy, +0x40 comparison); its
/// further anisotropy fields are not modelled
pub(super) unsafe extern "system" fn create_sampler_x(this: *mut c_void, x: *const u8, dest: u64) {
    if x.is_null() || !crate::gpu::shader::readable(x as usize, 0x6C) {
        return;
    }
    let u = |o: usize| (x.add(o) as *const u32).read_unaligned();
    let mut d = D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER_ANISOTROPIC,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE(u(0x18) as i32),
        AddressV: D3D12_TEXTURE_ADDRESS_MODE(u(0x1C) as i32),
        AddressW: D3D12_TEXTURE_ADDRESS_MODE(u(0x20) as i32),
        MipLODBias: f32::from_bits(u(0x2C)),
        MaxAnisotropy: u(0x34).clamp(1, 16),
        ComparisonFunc: D3D12_COMPARISON_FUNC(u(0x40) as i32),
        BorderColor: [0.0; 4],
        MinLOD: f32::from_bits(u(0x24)),
        MaxLOD: f32::from_bits(u(0x28)),
    };
    if aniso_pass() {
        // the console desc's filters: magnification at +0x04 and minification at +0x08,
        // numbered as in an S# (0 point, 1 bilinear, 2 aniso point, 3 aniso bilinear). The mip
        // filter (and the filter along Z, which the PC has no word for) stays linear, as the
        // anisotropic filter above had it.
        let (mag, min) = (u(0x04) & 3, u(0x08) & 3);
        let anisotropic = (mag == 3 || min == 3) && d.MaxAnisotropy > 1;
        d.Filter = if anisotropic { D3D12_FILTER_ANISOTROPIC } else { D3D12_FILTER((((min & 1) << 4) | ((mag & 1) << 2) | 1) as i32) };
        // the maximum anisotropy is the title's own, capped only at the host's 16; the PC reads
        // it for an anisotropic filter alone, so a sampler that did not ask for one says 1
        d.MaxAnisotropy = if anisotropic { d.MaxAnisotropy } else { 1 };
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 4 || n.is_power_of_two() {
            crate::xlog_info!(
                "D3D12.X: XCL_ANISO_PASS: console sampler #{n}: min/mag {} {}, maximum anisotropy {}; PC filter {:#x}, maximum anisotropy {}",
                min,
                mag,
                u(0x34),
                d.Filter.0,
                d.MaxAnisotropy
            );
        }
    }
    real::dev_create_sampler_x(this, &d, dest);
}

/// `XCL_DESC_CENSUS=0`: no census of the console resource descriptions the title creates.
fn desc_census() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("XCL_DESC_CENSUS").map_or(true, |v| v.trim() != "0"))
}

/// (format, console flags, console layout) of the console resource descs seen so far, with how many
static DESC_CENSUS: Mutex<Option<Vec<((u32, u32, u32), u64)>>> = Mutex::new(None);

/// What the title's console resource descs say that a PC driver is not told: their layout is the
/// console's swizzle mode and bank rotation (GDK 261000, d3d12_xs.h:14785-14830) and their flags
/// carry its DCC intent – `pc_resource_desc_for` drops both. Each distinct (format, flags, layout)
/// triple is logged as it arrives, with the counts so far, so a run says what the title asks for
/// (first 8; nothing is recorded with `XCL_DESC_CENSUS=0`).
fn note_console_desc(x: &[u8; 0x38]) {
    if !desc_census() {
        return;
    }
    let u = |o: usize| u32::from_le_bytes(x[o..o + 4].try_into().unwrap());
    let key = (u(0x20), u(0x30), u(0x2C));
    let seen = {
        let mut g = DESC_CENSUS.lock().unwrap();
        let v = g.get_or_insert_with(Vec::new);
        match v.iter().position(|e| e.0 == key) {
            Some(i) => {
                v[i].1 += 1;
                return;
            }
            None if v.len() >= 8 => return,
            None => v.push((key, 1)),
        }
        v.iter().map(|((f, flags, layout), n)| format!("({f}, {flags:#x}, {layout:#x}) x{n}")).collect::<Vec<_>>().join(", ")
    };
    crate::xlog_info!("D3D12.X: console resource descs (format, flags, layout): {seen}");
}

/// the console resource desc (0x38 bytes, D3D12_RESOURCE_DESC) as a PC one: its tile layouts
/// and console flag bits mean nothing to a PC driver
pub fn pc_resource_desc(x: &[u8; 0x38]) -> [u8; 0x38] {
    pc_resource_desc_for(x, super::castable::on())
}

/// `pc_resource_desc` with console R9G9B9E5 render targets and UAV textures made castable
/// R11G11B10_FLOAT (`castable`, `super::castable`) or R16G16B16A16_FLOAT.
pub fn pc_resource_desc_for(x: &[u8; 0x38], castable: bool) -> [u8; 0x38] {
    note_console_desc(x);
    let mut d = *x;
    let dim = u32::from_le_bytes(d[0..4].try_into().unwrap());
    let mut flags = u32::from_le_bytes(d[0x30..0x34].try_into().unwrap());
    let format = u32::from_le_bytes(d[0x20..0x24].try_into().unwrap());
    // the console's D16_UNORM_S8_UINT family (118 – 120): the PC's D24S8 one, typeless so its
    // depth and stencil views both fit
    if matches!(format, 118..=120) {
        d[0x20..0x24].copy_from_slice(&44u32.to_le_bytes());
    }
    // a depth buffer in a typed depth format: typeless, as the console's shaders read it too
    // (R32_FLOAT of a D32_FLOAT buffer – on the PC only a typeless resource has both views)
    if flags & 2 != 0 {
        if let Some(t) = depth_typeless(format) {
            d[0x20..0x24].copy_from_slice(&t.to_le_bytes());
        }
    }
    // the console's R10G10B10_7E3_A2_FLOAT / _6E4_A2_FLOAT: the PC has none – half floats hold them
    if matches!(format, 116 | 117) {
        d[0x20..0x24].copy_from_slice(&10u32.to_le_bytes());
    }
    // B5G5R5A1 / B4G4R4A4 targets: not ones a PC driver takes for rendering together with
    // unordered access (a retail game's 2560x1440 one, flags 0x5: E_INVALIDARG) – R8G8B8A8, the
    // same values with more bits; the GPU's own (nothing of the CPU's is laid out for them)
    if matches!(format, 86 | 115) && flags & 5 != 0 {
        d[0x20..0x24].copy_from_slice(&28u32.to_le_bytes());
    }
    // R9G9B9E5_SHAREDEXP targets / UAV textures: the PC renders to and writes neither (a retail
    // game's Series S 1920x1080 one, flags 0x5: E_INVALIDARG, and the title threw) –
    // R16G16B16A16_FLOAT holds the same values; the GPU's own, as above. `castable`:
    // R11G11B10_FLOAT, 4 bytes a texel as on the console, castable to the title's R32_UINT and
    // R9G9B9E5 views (`super::castable`)
    if super::castable::rgb9e5_target(format, flags) {
        d[0x20..0x24].copy_from_slice(&(if castable { 26u32 } else { 10 }).to_le_bytes());
    }
    // a depth buffer the console also lets shaders write (a retail game's: ALLOW_DEPTH_STENCIL |
    // ALLOW_UNORDERED_ACCESS): the PC refuses the pair – the depth buffer stays
    if flags & 2 != 0 {
        flags &= !4;
    }
    d[8..16].fill(0); // alignment: the driver's
    let layout = if dim == D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32 { D3D12_TEXTURE_LAYOUT_ROW_MAJOR.0 } else { D3D12_TEXTURE_LAYOUT_UNKNOWN.0 };
    d[0x2C..0x30].copy_from_slice(&(layout as u32).to_le_bytes());
    d[0x30..0x34].copy_from_slice(&(flags & 0xFF).to_le_bytes());
    d
}

/// The PC format of a view, pipeline or clear value in the console's D16_UNORM_S8_UINT family:
/// D24_UNORM_S8_UINT, R24_UNORM_X8_TYPELESS, X24_TYPELESS_G8_UINT (`pc_resource_desc` makes such
/// resources R24G8_TYPELESS).
pub fn pc_view_format(f: u32) -> u32 {
    match f {
        118 => 45,
        119 => 46,
        120 => 47,
        116 | 117 => 10,
        f => f,
    }
}

/// The typeless format of a depth format's family (None: not a depth format).
fn depth_typeless(f: u32) -> Option<u32> {
    match f {
        20 => Some(19), // D32_FLOAT_S8X24_UINT
        40 => Some(39), // D32_FLOAT
        45 => Some(44), // D24_UNORM_S8_UINT
        55 => Some(53), // D16_UNORM
        _ => None,
    }
}

/// The format of a render target / depth view or pipeline on the PC: `pc_view_format`, a
/// B5G5R5A1 / B4G4R4A4 target is R8G8B8A8 and an R9G9B9E5 one R16G16B16A16_FLOAT, or
/// R11G11B10_FLOAT when castable (`pc_resource_desc`).
pub fn pc_target_format(f: u32) -> u32 {
    pc_target_format_for(f, super::castable::on())
}

/// `pc_target_format` with R9G9B9E5 targets castable R11G11B10_FLOAT (`castable`) or not.
pub fn pc_target_format_for(f: u32, castable: bool) -> u32 {
    match f {
        86 | 115 => 28,
        67 => if castable { 26 } else { 10 },
        f => pc_view_format(f),
    }
}

/// The format a shader's view of a resource whose PC format is `resource` has on the PC (`view`
/// 0: the resource's own). The console names depth buffers' views plainly (R16_UNORM of a D16S8
/// buffer, R32_FLOAT of a D32 one, even the depth format itself); the PC wants its family's
/// readable formats and removes the device for anything else (0x887A0001).
pub fn pc_shader_view_format(resource: u32, view: u32) -> u32 {
    let view = pc_view_format(view);
    match (resource, view) {
        // R32G8X24_TYPELESS: depth 21, stencil 22
        (19..=22, 0 | 19 | 20 | 21 | 39 | 40 | 41) => 21,
        (19..=22, 22 | 61 | 62) => 22,
        // R24G8_TYPELESS: depth 46, stencil 47
        (44..=47, 0 | 41 | 44 | 45 | 46 | 53 | 54 | 55 | 56) => 46,
        (44..=47, 47 | 61 | 62) => 47,
        // R32_TYPELESS, R16_TYPELESS
        (39 | 40, 0 | 39 | 40) => 41,
        (53 | 55, 0 | 53 | 55) => 56,
        // a target made R8G8B8A8 (`pc_resource_desc`)
        (28, 86 | 115) => 28,
        // a target made R16G16B16A16_FLOAT
        (10, 67) => 10,
        (_, v) => v,
    }
}

/// The format of a render target or UAV view (`view`) of a resource whose PC format is
/// `resource`: `pc_shader_view_format`, and with castable R9G9B9E5 targets (`castable`,
/// `super::castable`) R9G9B9E5 - which the PC writes in neither way - the R11G11B10_FLOAT of
/// the resource.
pub fn pc_written_view_format(resource: u32, view: u32, castable: bool) -> u32 {
    match (resource, pc_shader_view_format(resource, view)) {
        (26, 67) if castable => 26,
        (_, v) => v,
    }
}

#[derive(Clone, Copy)]
pub(super) struct LineageUav {
    pub owner: usize,
    pub range: super::depth_state::Range,
    pub shadow: Option<usize>,
    pub requested_format: i32,
    pub native_format: i32,
    pub plane: u32,
}

pub(super) unsafe fn lineage_uav(
    owner: usize, rd: &D3D12_RESOURCE_DESC, requested: Option<&D3D12_UNORDERED_ACCESS_VIEW_DESC>,
    shadow: Option<(usize, i32)>,
) -> Option<LineageUav> {
    if !matches!(rd.Dimension, D3D12_RESOURCE_DIMENSION_TEXTURE1D | D3D12_RESOURCE_DIMENSION_TEXTURE2D)
        || !rd.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)
        || rd.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
    {
        return None;
    }
    let mips = u32::from(rd.MipLevels);
    let slices = u32::from(rd.DepthOrArraySize);
    let planes = if matches!(rd.Format.0, 19..=22 | 44..=47) { 2 } else { 1 };
    let (mip, first, count, mut plane) = match requested {
        Some(d) => match d.ViewDimension {
            D3D12_UAV_DIMENSION_TEXTURE1D if rd.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D =>
                (d.Anonymous.Texture1D.MipSlice, 0, 1, 0),
            D3D12_UAV_DIMENSION_TEXTURE1DARRAY if rd.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D => {
                let a = d.Anonymous.Texture1DArray;
                (a.MipSlice, a.FirstArraySlice, a.ArraySize, 0)
            }
            D3D12_UAV_DIMENSION_TEXTURE2D if rd.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D => {
                let a = d.Anonymous.Texture2D;
                (a.MipSlice, 0, 1, a.PlaneSlice)
            }
            D3D12_UAV_DIMENSION_TEXTURE2DARRAY if rd.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D => {
                let a = d.Anonymous.Texture2DArray;
                (a.MipSlice, a.FirstArraySlice, a.ArraySize, a.PlaneSlice)
            }
            _ => return None,
        },
        None => (0, 0, slices, 0),
    };
    let requested_format = requested.map_or(rd.Format.0, |d| d.Format.0);
    if planes == 2 && matches!(requested_format, 22 | 47 | 61 | 62) {
        plane = 1;
    }
    let range = super::depth_state::Range::texture(
        D3D12_BARRIER_SUBRESOURCE_RANGE {
            IndexOrFirstMipLevel: mip, NumMipLevels: 1,
            FirstArraySlice: first, NumArraySlices: count,
            FirstPlane: plane, NumPlanes: 1,
        },
        mips, slices, planes,
    )?;
    Some(LineageUav { owner, range, shadow: shadow.map(|s| s.0), requested_format, native_format: shadow.map_or(0, |s| s.1), plane })
}

pub(super) fn note_depth_resource_created(owner: usize, flags: D3D12_RESOURCE_FLAGS, detail: impl FnOnce() -> String) {
    if owner != 0 && flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL) && super::depth_lineage::enabled()
        && !super::depth_lineage::interested(owner)
    {
        super::depth_lineage::watch(owner);
        super::depth_lineage::note(owner, 0, super::depth_state::Range::All, "resource-created", detail);
    }
}

pub(super) fn watch_depth_first_view(owner: usize, view: &'static str) {
    if owner != 0 && super::depth_lineage::enabled() && !super::depth_lineage::interested(owner) {
        super::depth_lineage::watch(owner);
        super::depth_lineage::note(owner, 0, super::depth_state::Range::All, "first-view", || format!("view={view} creation not observed"));
    }
}

/// Whether a shader view in `pc_shader_view_format`'s format reads the stencil (plane 1 on the PC).
pub fn stencil_view(resource: u32, view: u32) -> bool {
    matches!((resource, view), (19..=22, 22) | (44..=47, 47))
}

pub(super) unsafe fn pc_clear(
    clear: *const c_void,
    buf: &mut D3D12_CLEAR_VALUE,
    descs: Option<(&[u8; 0x38], &[u8; 0x38])>,
) -> *const c_void {
    if clear.is_null() || !crate::gpu::shader::readable(clear as usize, std::mem::size_of::<D3D12_CLEAR_VALUE>()) {
        return clear;
    }
    *buf = clear.cast::<D3D12_CLEAR_VALUE>().read_unaligned();
    let f = buf.Format.0 as u32;
    let target = pc_target_format(f);
    let format = if let Some((console, host)) = descs {
        let src = u32::from_le_bytes(console[0x20..0x24].try_into().unwrap());
        let dst = u32::from_le_bytes(host[0x20..0x24].try_into().unwrap());
        let flags = u32::from_le_bytes(host[0x30..0x34].try_into().unwrap());
        let mapped = if f == src && !matches!(dst, 19 | 39 | 44 | 53) { dst } else { target };
        let matching_depth = mapped == dst && flags & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0 as u32 != 0;
        match mapped {
            19 if matching_depth => 20,
            39 if matching_depth => 40,
            44 if matching_depth => 45,
            53 if matching_depth => 55,
            1 | 5 | 9 | 15 | 19 | 21 | 22 | 23 | 27 | 33 | 39 | 44 | 46 | 47 | 48 | 53 | 60 | 70
            | 73 | 76 | 79 | 82 | 90 | 92 | 94 | 97 => return std::ptr::null(),
            _ => mapped,
        }
    } else {
        target
    };
    buf.Format.0 = format as i32;
    (buf as *const D3D12_CLEAR_VALUE).cast()
}

/// device #25 GetResourceAllocationInfo(visible mask, count, descs) → {size, alignment},
/// returned through a hidden pointer. Called the C way – (return buffer, device, …), XDefiant –
/// or the C++ way – (device, return buffer, …): whichever argument is the device is `this`.
/// Textures get the console's size (XG: what the title then places them in); buffers and
/// what XG does not model the PC's.
pub(super) unsafe extern "system" fn get_resource_allocation_info_x(a: *mut c_void, b: *mut c_void, mask: u32, n: u32, descs: *const [u8; 0x38]) -> *mut [u64; 2] {
    let (this, ret) = if real::this_first(a, b) { (a, b as *mut [u64; 2]) } else { (b, a as *mut [u64; 2]) };
    let info = resource_allocation_info(this, mask, n, descs, std::ptr::null_mut());
    if !ret.is_null() {
        *ret = info;
    }
    ret
}

unsafe fn resource_allocation_info<const STRIDE: usize>(
    this: *mut c_void, mask: u32, n: u32, descs: *const [u8; STRIDE], infos: *mut [u64; 3],
) -> [u64; 2] {
    const { assert!(STRIDE >= 0x38) };
    type F = unsafe extern "system" fn(*mut c_void, *mut [u64; 2], u32, u32, *const [u8; 0x38]) -> *mut [u64; 2];
    let pc: F = std::mem::transmute(real::orig_fn(this, 25));
    let (mut size, mut align) = (0u64, 0u64);
    for k in 0..n as usize {
        let x = if descs.is_null() { [0u8; 0x38] } else { descs.add(k).cast::<[u8; 0x38]>().read_unaligned() };
        let (s, a) = match crate::hle::xg::Texture::new(&x).ok().filter(|_| u32::from_le_bytes(x[0..4].try_into().unwrap()) != D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32) {
            Some(t) => (t.size(), t.alignment()),
            None => {
                let d = pc_resource_desc(&x);
                let mut r = [0u64; 2];
                pc(this, &mut r, mask, 1, &d);
                (r[0], r[1])
            }
        };
        if s == u64::MAX || a == 0 {
            return [u64::MAX, align];
        }
        let Some(offset) = size.checked_next_multiple_of(a) else { return [u64::MAX, align] };
        let Some(end) = offset.checked_add(s) else { return [u64::MAX, align] };
        if !infos.is_null() {
            *infos.add(k) = [offset, a, s];
        }
        size = end;
        align = align.max(a);
    }
    if n > 1 {
        size = size.checked_next_multiple_of(align).unwrap_or(u64::MAX);
    }
    [size, align]
}

/// device #108 (a retail game) GetResourceAllocationInfo2(visible mask, count, D3D12_RESOURCE_DESC1s,
/// D3D12_RESOURCE_ALLOCATION_INFO1* each) -> {size, alignment} of them all, returned like #25's;
/// each resource's {offset, alignment, size} goes to the last argument when there is one.
pub(super) unsafe extern "system" fn get_resource_allocation_info2_x(a: *mut c_void, b: *mut c_void, mask: u32, n: u32, descs: *const [u8; 0x48], infos: *mut [u64; 3]) -> *mut [u64; 2] {
    real::note_newer_device_method(108);
    let (this, ret) = if real::this_first(a, b) { (a, b as *mut [u64; 2]) } else { (b, a as *mut [u64; 2]) };
    let info = resource_allocation_info(this, mask, n, descs, infos);
    if !ret.is_null() {
        *ret = info;
    }
    ret
}

/// device #26 GetCustomHeapProperties(node mask, heap type) -> D3D12_HEAP_PROPERTIES (20 bytes),
/// returned through a hidden pointer - like #25 called the C way (a retail game: return buffer, device,
/// ...) or the C++ way.
pub(super) unsafe extern "system" fn get_custom_heap_properties_x(a: *mut c_void, b: *mut c_void, mask: u32, ty: u32) -> *mut [u32; 5] {
    let (this, ret) = if real::this_first(a, b) { (a, b as *mut [u32; 5]) } else { (b, a as *mut [u32; 5]) };
    type F = unsafe extern "system" fn(*mut c_void, *mut [u32; 5], u32, u32) -> *mut [u32; 5];
    let pc: F = std::mem::transmute(real::orig_fn(this, 26));
    let mut r = [0u32; 5];
    pc(this, &mut r, mask, ty);
    if !ret.is_null() {
        *ret = r;
    }
    ret
}

/// device #133 (a retail game): CreatePlacedResourceX with a barrier layout (D3D12_BARRIER_LAYOUT) in
/// the initial state's place. GPU-owned textures created UNDEFINED are placed with that layout
/// (enhanced barriers); buffers at addresses outside unified memory go to `external_buffers`.
pub(super) unsafe extern "system" fn create_placed_resource_layout_x(
    this: *mut c_void, va: u64, desc: *const u8, layout: D3D12_BARRIER_LAYOUT,
    clear: *const c_void, riid: *const GUID, ppv: *mut *mut c_void,
) -> HRESULT {
    real::note_newer_device_method(133);
    static N: AtomicU64 = AtomicU64::new(0);
    static TEXTURE_DIMENSIONS_LOGGED: AtomicU64 = AtomicU64::new(0);
    static UNDEFINED_KINDS_LOGGED: AtomicU64 = AtomicU64::new(0);
    if ppv.is_null() {
        return E_INVALIDARG;
    }
    *ppv = std::ptr::null_mut();
    if va == 0 || !crate::gpu::shader::readable(desc as usize, 0x38)
        || !crate::gpu::shader::readable(riid as usize, std::mem::size_of::<GUID>())
        || (!clear.is_null() && !crate::gpu::shader::readable(clear as usize, std::mem::size_of::<D3D12_CLEAR_VALUE>()))
    {
        return E_INVALIDARG;
    }
    if guid_bytes(&riid.read_unaligned()) != guid_bytes(&GUID::from_u128(ID3D12Resource::IID.to_u128())) {
        return E_NOTIMPL;
    }
    let x = desc.cast::<[u8; 0x38]>().read_unaligned();
    let _castable = super::castable::Scope::enter(Some(&x));
    let d = pc_resource_desc(&x);
    let pc = d.as_ptr().cast::<D3D12_RESOURCE_DESC>().read_unaligned();
    if matches!(pc.Dimension, D3D12_RESOURCE_DIMENSION_TEXTURE1D | D3D12_RESOURCE_DIMENSION_TEXTURE2D | D3D12_RESOURCE_DIMENSION_TEXTURE3D) {
        let state = layout_state(layout);
        let native_undefined = layout == D3D12_BARRIER_LAYOUT_UNDEFINED && super::vram::gpu_owned(pc.Flags.0 as u32);
        if state.is_none() && !native_undefined {
            static UNSUPPORTED: AtomicU64 = AtomicU64::new(0);
            if once(&UNSUPPORTED, 8) {
                crate::xlog_warn!("D3D12.X: placed texture slot 133: unsupported initial layout {} (dimension {}, format {}, flags {:#x})", layout.0, pc.Dimension.0, pc.Format.0, pc.Flags.0);
            }
            return E_NOTIMPL;
        }
        let hr = if let Some(state) = state {
            create_placed_resource_x(this, va, x.as_ptr(), state.0 as u32, clear, riid, ppv)
        } else {
            note_alias(va as usize, &x);
            let mut clear_buf = D3D12_CLEAR_VALUE::default();
            let clear = pc_clear(clear, &mut clear_buf, Some((&x, &d)));
            let hr = super::vram::place(this, va as usize, &pc, super::vram::TextureInitial::Undefined, clear, None, riid, ppv).unwrap_or(E_NOTIMPL);
            if hr >= 0 {
                super::tex_census::note(&x, &d, None);
                super::texture_alias::placed(this as usize, *ppv as usize, va as usize, &pc);
                note_depth_resource_created(*ppv as usize, pc.Flags, || format!(
                    "route=console_placed_layout_vram host_layout={} title_address={va:#x} format={}", layout.0, pc.Format.0,
                ));
            }
            hr
        };
        if hr >= 0 {
            super::title_textures::tag_created(ppv, va, x, [1, layout.0 as u32]);
        }
        let dimension = 1 << pc.Dimension.0;
        let first = TEXTURE_DIMENSIONS_LOGGED.fetch_or(dimension, Ordering::Relaxed) & dimension == 0;
        let kind = 1 << (pc.Flags.0 & 7);
        let first_undefined = layout == D3D12_BARRIER_LAYOUT_UNDEFINED && hr >= 0
            && UNDEFINED_KINDS_LOGGED.fetch_or(kind, Ordering::Relaxed) & kind == 0;
        if hr < 0 || first || first_undefined || once(&N, 8) {
            crate::xlog_info!(
                "D3D12.X: placed texture slot 133: dimension {} {}x{}x{}, format {}, {} samples, flags {:#x}, initial layout {} → {hr:#x}",
                pc.Dimension.0, pc.Width, pc.Height, pc.DepthOrArraySize, pc.Format.0, pc.SampleDesc.Count, pc.Flags.0, layout.0
            );
        }
        return hr;
    }
    if layout != D3D12_BARRIER_LAYOUT_UNDEFINED || !clear.is_null()
        || pc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER
        || !matches!(pc.Flags, D3D12_RESOURCE_FLAG_NONE | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
    {
        return E_NOTIMPL;
    }
    if pc.Width == 0 || va.checked_add(pc.Width).is_none() {
        return E_INVALIDARG;
    }
    let state = D3D12_RESOURCE_STATE_COMMON.0 as u32;
    let result = if crate::gpu::uma::get().is_some_and(|u| u.contains(va as usize)) {
        real::place_at_title_address(this, va as usize, &d, state, clear, riid, ppv).unwrap_or(E_FAIL)
    } else {
        real::place_external_buffer(this, va as usize, &pc, state, riid, ppv)
    };
    if result < 0 || once(&N, 8) {
        crate::xlog_info!("D3D12.X: placed buffer slot 133 at {va:#x}, {:#x} bytes → {result:#x}", pc.Width);
    }
    result
}

/// Resources the title placed at an address an earlier one was placed at: on the console they
/// share that memory (aliasing – transient render targets reuse it). Logged (first 16).
fn note_alias(va: usize, x: &[u8; 0x38]) {
    static SEEN: std::sync::Mutex<Option<std::collections::HashMap<usize, String>>> = std::sync::Mutex::new(None);
    static N: AtomicU64 = AtomicU64::new(0);
    let u = |o: usize| u32::from_le_bytes(x[o..o + 4].try_into().unwrap());
    let what = format!("dimension {} {}x{} format {} flags {:#x}", u(0), u64::from_le_bytes(x[0x10..0x18].try_into().unwrap()), u(0x18), u(0x20), u(0x30));
    let mut g = SEEN.lock().unwrap();
    let m = g.get_or_insert_with(std::collections::HashMap::new);
    if let Some(prev) = m.insert(va, what.clone()) {
        if N.fetch_add(1, Ordering::Relaxed) < 16 {
            crate::xlog_info!("D3D12.X: CreatePlacedResourceX at {va:#x} ({what}) – aliases an earlier resource there ({prev})");
        }
    }
}

/// device #44 CreatePlacedResourceX(address, desc, initial state, clear value, riid, resource):
/// a resource in title memory. A buffer at a 64 KiB-aligned address in unified memory is that
/// memory (placed in its UMA heap); a texture gets a PC texture kept in step with the memory
/// (`title_textures`: detiled as the console lays it out, uploaded again after CPU writes).
pub(super) unsafe extern "system" fn create_placed_resource_x(this: *mut c_void, va: u64, desc: *const u8, state: u32, clear: *const c_void, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    static N: AtomicU64 = AtomicU64::new(0);
    if desc.is_null() || ppv.is_null() || !crate::gpu::shader::readable(desc as usize, 0x38) {
        return E_INVALIDARG;
    }
    let x: [u8; 0x38] = (desc as *const [u8; 0x38]).read_unaligned();
    let _castable = super::castable::Scope::enter(Some(&x));
    let d = pc_resource_desc(&x);
    let buffer = u32::from_le_bytes(d[0..4].try_into().unwrap()) == D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32;
    note_alias(va as usize, &x);
    // console-only state bits (Unicorn Overlord's 4K display target: 0x100000) are not the
    // PC's: the PC refused the resource (E_INVALIDARG) and the title threw
    let guest_state = state;
    let mut state = state & real::PC_RESOURCE_STATES;
    // (a depth buffer placed for unordered access – not a state the PC depth buffer has: the one
    // it is in while its shadow takes the unordered access, `depth_uav`)
    if u32::from_le_bytes(x[0x30..0x34].try_into().unwrap()) & 2 != 0 {
        state = super::depth_uav::pc_state(state);
    }
    let mut clear_buf = D3D12_CLEAR_VALUE::default();
    let clear = pc_clear(clear, &mut clear_buf, Some((&x, &d)));
    if buffer {
        if let Some(hr) = real::place_at_title_address(this, va as usize, &d, state, clear, riid, ppv) {
            return hr;
        }
    }
    // render targets, depth buffers, UAV textures: in video memory, aliased by address (`vram`);
    // sampled textures: on the same shared 64 KiB pages when tiled resources allow, else committed
    let flags = u32::from_le_bytes(d[0x30..0x34].try_into().unwrap());
    let mut placed_hr = None;
    if !buffer {
        let pc = std::ptr::read_unaligned(d.as_ptr() as *const D3D12_RESOURCE_DESC);
        let console_texture = crate::hle::xg::Texture::new(&x).ok();
        let console_bytes = console_texture.as_ref().map(|t| t.size()).filter(|&s| s != u64::MAX && s != 0);
        super::tex_census::note(&x, &d, console_bytes);
        if super::vram::gpu_owned(flags) {
            if let Some(hr) = super::vram::place(this, va as usize, &pc, super::vram::TextureInitial::Legacy(state), clear, console_bytes, riid, ppv) {
                if hr >= 0 && !(*ppv).is_null() {
                    super::title_textures::tag_created(ppv, va, x, [0, guest_state]);
                    note_depth_resource_created(*ppv as usize, pc.Flags, || format!(
                        "route=console_placed_vram guest_state={guest_state:#x} host_state={state:#x} title_address={va:#x} format={}", pc.Format.0,
                    ));
                    if let Some(bytes) = console_bytes {
                        super::title_textures::retire_overlapping(va as usize, bytes as usize, *ppv as usize);
                    }
                    // (after the retire: its log says which sampled texture gave way)
                    super::texture_alias::placed(this as usize, *ppv as usize, va as usize, &pc);
                    real::note_title_address(*ppv as usize, va as usize);
                    super::title_textures::note_cpu_color_view(this, *ppv, va as usize, x, D3D12_RESOURCE_STATES(state as i32));
                }
                return hr;
            }
        } else if !console_texture.as_ref().is_some_and(crate::hle::xg::Texture::has_packed_volume_mips) {
            placed_hr = super::vram::place_pages(this, va as usize, &pc, state, clear, console_bytes, riid, ppv);
        }
    }
    let hr = match placed_hr {
        Some(hr) => hr,
        None => {
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            real::dev_create_committed_resource(this, &heap as *const _ as usize, 0, d.as_ptr() as usize, state as usize, clear as usize, riid, ppv)
        }
    };
    if hr >= 0 && !buffer && !(*ppv).is_null() {
        super::texture_alias::placed(this as usize, *ppv as usize, va as usize, &std::ptr::read_unaligned(d.as_ptr() as *const D3D12_RESOURCE_DESC));
        super::title_textures::tag_created(ppv, va, x, [0, guest_state]);
        static M: AtomicU64 = AtomicU64::new(0);
        match super::title_textures::register(this, *ppv, va as usize, &x, D3D12_RESOURCE_STATES(state as i32)) {
            Ok(()) => {
                real::note_title_address(*ppv as usize, va as usize);
                return hr;
            }
            Err(e) if once(&M, 4) => {
                let u = |o: usize| u32::from_le_bytes(x[o..o + 4].try_into().unwrap());
                crate::xlog_warn!(
                    "D3D12.X: CreatePlacedResourceX texture at {va:#x} (dimension {} {}x{}x{}, {} mips, format {}, {} samples, layout {:#x}, flags {:#x}): not kept in step with the memory ({e})",
                    u(0), u64::from_le_bytes(x[0x10..0x18].try_into().unwrap()), u(0x18), u16::from_le_bytes(x[0x1C..0x1E].try_into().unwrap()),
                    u16::from_le_bytes(x[0x1E..0x20].try_into().unwrap()), u(0x20), u(0x24), u(0x2C), u(0x30)
                )
            }
            Err(_) => {}
        }
        super::title_textures::note_cpu_color_view(this, *ppv, va as usize, x, D3D12_RESOURCE_STATES(state as i32));
    }
    if hr >= 0 && !(*ppv).is_null() {
        real::note_title_address(*ppv as usize, va as usize);
    }
    if hr < 0 || once(&N, 4) {
        let w = |o: usize| u32::from_le_bytes(x[o..o + 4].try_into().unwrap());
        crate::xlog_info!(
            "D3D12.X: CreatePlacedResourceX at {va:#x}: dimension {} {}x{} format {} flags {:#x} – a resource of its own ({hr:#x})",
            w(0),
            u64::from_le_bytes(x[0x10..0x18].try_into().unwrap()),
            w(0x18),
            w(0x20),
            w(0x30)
        );
    }
    hr
}

/// The legacy initial state for a defined barrier layout.
pub(super) fn layout_state(layout: D3D12_BARRIER_LAYOUT) -> Option<D3D12_RESOURCE_STATES> {
    Some(match layout {
        D3D12_BARRIER_LAYOUT_COMMON | D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON
        | D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_COMMON | D3D12_BARRIER_LAYOUT_VIDEO_QUEUE_COMMON => D3D12_RESOURCE_STATE_COMMON,
        D3D12_BARRIER_LAYOUT_GENERIC_READ | D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ => D3D12_RESOURCE_STATE_GENERIC_READ,
        D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_GENERIC_READ => D3D12_RESOURCE_STATES(
            D3D12_RESOURCE_STATE_GENERIC_READ.0 & !(D3D12_RESOURCE_STATE_INDEX_BUFFER.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0),
        ),
        D3D12_BARRIER_LAYOUT_RENDER_TARGET => D3D12_RESOURCE_STATE_RENDER_TARGET,
        D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS | D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_UNORDERED_ACCESS
        | D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_UNORDERED_ACCESS => D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE => D3D12_RESOURCE_STATE_DEPTH_WRITE,
        D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_READ => D3D12_RESOURCE_STATE_DEPTH_READ,
        D3D12_BARRIER_LAYOUT_SHADER_RESOURCE | D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_SHADER_RESOURCE => D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE,
        D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_SHADER_RESOURCE => D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        D3D12_BARRIER_LAYOUT_COPY_SOURCE | D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COPY_SOURCE
        | D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_COPY_SOURCE => D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_BARRIER_LAYOUT_COPY_DEST | D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COPY_DEST
        | D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_COPY_DEST => D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_BARRIER_LAYOUT_RESOLVE_SOURCE => D3D12_RESOURCE_STATE_RESOLVE_SOURCE,
        D3D12_BARRIER_LAYOUT_RESOLVE_DEST => D3D12_RESOURCE_STATE_RESOLVE_DEST,
        D3D12_BARRIER_LAYOUT_SHADING_RATE_SOURCE => D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE,
        D3D12_BARRIER_LAYOUT_VIDEO_DECODE_READ => D3D12_RESOURCE_STATE_VIDEO_DECODE_READ,
        D3D12_BARRIER_LAYOUT_VIDEO_DECODE_WRITE => D3D12_RESOURCE_STATE_VIDEO_DECODE_WRITE,
        D3D12_BARRIER_LAYOUT_VIDEO_PROCESS_READ => D3D12_RESOURCE_STATE_VIDEO_PROCESS_READ,
        D3D12_BARRIER_LAYOUT_VIDEO_PROCESS_WRITE => D3D12_RESOURCE_STATE_VIDEO_PROCESS_WRITE,
        D3D12_BARRIER_LAYOUT_VIDEO_ENCODE_READ => D3D12_RESOURCE_STATE_VIDEO_ENCODE_READ,
        D3D12_BARRIER_LAYOUT_VIDEO_ENCODE_WRITE => D3D12_RESOURCE_STATE_VIDEO_ENCODE_WRITE,
        _ => return None,
    })
}

/// device #38 GetCopyableFootprints: a console resource desc the PC rejects (total stays
/// UINT64_MAX) is asked again as the PC desc XCL creates for it
#[allow(clippy::too_many_arguments)]
pub(super) unsafe extern "system" fn get_copyable_footprints_x(
    this: *mut c_void,
    desc: *const u8,
    first: u32,
    num: u32,
    base: u64,
    layouts: *mut c_void,
    rows: *mut u32,
    row_sizes: *mut u64,
    total: *mut u64,
) {
    type F = unsafe extern "system" fn(*mut c_void, *const u8, u32, u32, u64, *mut c_void, *mut u32, *mut u64, *mut u64);
    let f: F = std::mem::transmute(real::orig_fn(this, 38));
    if desc.is_null() || !crate::gpu::shader::readable(desc as usize, 0x38) {
        return f(this, desc, first, num, base, layouts, rows, row_sizes, total);
    }
    let x: [u8; 0x38] = (desc as *const [u8; 0x38]).read_unaligned();
    let mut probe = u64::MAX;
    let t = if total.is_null() { &mut probe as *mut u64 } else { total };
    *t = u64::MAX;
    f(this, x.as_ptr(), first, num, base, layouts, rows, row_sizes, t);
    if *t == u64::MAX {
        let d = pc_resource_desc(&x);
        f(this, d.as_ptr(), first, num, base, layouts, rows, row_sizes, total);
    }
}

/// The console's name for one of its indirect argument types from 100 (GDK 261000,
/// d3d12_xs.h:17220-17230).
fn argument_name(kind: u32) -> Option<&'static str> {
    Some(match kind {
        XBOX_ARG_PADDING => "PADDING",
        XBOX_ARG_PRIMITIVE_TOPOLOGY => "PRIMITIVE_TOPOLOGY",
        XBOX_ARG_DESCRIPTOR_TABLE => "DESCRIPTOR_TABLE",
        XBOX_ARG_PIPELINE_STATE => "PIPELINE_STATE",
        XBOX_ARG_DISPATCH_X => "DISPATCHX",
        XBOX_ARG_DISPATCH_L2 => "DISPATCH_L2",
        XBOX_ARG_DPBB_BREAK_BATCH => "DPBB_BREAK_BATCH",
        XBOX_ARG_DISPATCH_MESH_X => "DISPATCH_MESH_X",
        XBOX_ARG_FLUSH_PIPELINE_X => "FLUSH_PIPELINEX",
        XBOX_ARG_CS_LAUNCH_PARAMETERS_X => "COMPUTE_SHADER_LAUNCH_PARAMETERSX",
        _ => return None,
    })
}

/// The record bytes one console argument occupies: the PC's own field width, or a console-only
/// type's argument struct (GDK 261000, d3d12_xs.h: DispatchX 16 with its flags, 17179-17185;
/// mesh X 16, 17192-17198; break batch 4, 17187-17190; pipeline flush 4, 17200-17203; launch
/// parameters 8, 12994-13015), or padding's `SizeInBytes` (17271-17275). L2 / single group
/// dispatch is 12: its flags are in the argument desc (17276-17285), not the record. None: a
/// console type whose record the header states no size for (101, 102, 103), which no signature
/// that reaches this needs.
fn argument_bytes(d: [u32; 4]) -> Option<u32> {
    match d[0] {
        0 => Some(16),
        1 => Some(20),
        2 | 10 => Some(12),
        3 | 4 => Some(16),
        5 => d[3].checked_mul(4).filter(|&bytes| bytes > 0),
        6 | 7 | 8 => Some(8),
        XBOX_ARG_PADDING => (d[1] % 4 == 0).then_some(d[1]),
        XBOX_ARG_DISPATCH_X | XBOX_ARG_DISPATCH_MESH_X => Some(16),
        XBOX_ARG_DISPATCH_L2 => Some(12),
        XBOX_ARG_DPBB_BREAK_BATCH | XBOX_ARG_FLUSH_PIPELINE_X => Some(4),
        XBOX_ARG_CS_LAUNCH_PARAMETERS_X => Some(8),
        _ => None,
    }
}

/// What the PC command signature gets for one console argument.
enum PcArgument {
    /// the PC type that carries the same record field
    Pc(u32),
    /// console-only bytes: no PC argument reads them, and the record's stride covers them
    Skipped,
    /// no PC argument can hold the field
    Refused,
}

/// What the PC command signature gets for a console argument type (`argument_refusal` names the
/// reason for a refused one).
fn pc_argument(kind: u32) -> PcArgument {
    match kind {
        0..=8 | 10 => PcArgument::Pc(kind),
        XBOX_ARG_DISPATCH_X | XBOX_ARG_DISPATCH_L2 => PcArgument::Pc(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH.0 as u32),
        XBOX_ARG_PADDING | XBOX_ARG_DPBB_BREAK_BATCH | XBOX_ARG_FLUSH_PIPELINE_X => PcArgument::Skipped,
        _ => PcArgument::Refused,
    }
}

/// Why a console argument type cannot be in a PC command signature.
fn argument_refusal(kind: u32) -> &'static str {
    match kind {
        XBOX_ARG_PRIMITIVE_TOPOLOGY => "it sets a primitive topology for the record it is in, which a PC signature has no argument for and one ExecuteIndirect cannot set between records",
        XBOX_ARG_DESCRIPTOR_TABLE => "it sets a descriptor table for the record it is in, which a PC signature has no argument for and one ExecuteIndirect cannot set between records",
        XBOX_ARG_PIPELINE_STATE => "it sets a pipeline state for the record it is in, which a PC signature has no argument for and one ExecuteIndirect cannot set between records",
        XBOX_ARG_CS_LAUNCH_PARAMETERS_X => "it carries compute shader launch parameters – thread counts, group memory, flags (d3d12_xs.h:12994-13015) – and a PC dispatch argument is its three group counts, its thread counts its shader's",
        XBOX_ARG_DISPATCH_MESH_X => "it is one group count and a payload address in the record (d3d12_xs.h:17191-17197, ThreadGroupCountX / Reserved0 / Reserved1_And_PayloadAddr_39_36 / PayloadAddr_35_4), not the three grid counts a PC mesh dispatch argument reads",
        _ => "it has no PC argument type",
    }
}

/// `XCL_INDIRECT_CONSOLE_RECORDS=1` (off: 0): a console argument that sets state for the record it
/// is in (101–103) would become a state call before that record's own. Wired to refuse: the
/// expansion needs ExecuteIndirect to read each record and make its call before it, and
/// `d3d12x::bind` runs one PC call for all of them. On, a signature with one is still refused, by
/// name and with that reason logged.
fn console_records() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("XCL_INDIRECT_CONSOLE_RECORDS").is_ok_and(|v| v.trim() == "1"))
}

/// The log line for a console argument the PC cannot hold.
fn console_refusal(i: usize, kind: u32) -> String {
    let Some(name) = argument_name(kind) else {
        return format!("its argument {i} is indirect argument type {kind}, which XCL does not put in a PC signature");
    };
    let mut why = format!("its argument {i} is D3D12XBOX_INDIRECT_ARGUMENT_TYPE_{name} ({kind}): {}", argument_refusal(kind));
    if matches!(kind, XBOX_ARG_PRIMITIVE_TOPOLOGY | XBOX_ARG_DESCRIPTOR_TABLE | XBOX_ARG_PIPELINE_STATE) {
        if console_records() {
            why.push_str("; XCL_INDIRECT_CONSOLE_RECORDS=1 needs ExecuteIndirect to go record by record, which it does not");
        } else {
            why.push_str("; XCL_INDIRECT_CONSOLE_RECORDS=1 would set it per record, which needs ExecuteIndirect to go record by record");
        }
    }
    why
}

/// The byte offset of each of `arguments` inside a record. A console-only field's bytes count, so
/// an argument after one is read where the console put it. None: the offsets do not fit 32 bits.
fn record_offsets(arguments: &[[u32; 4]]) -> Option<Vec<u32>> {
    let mut at = 0u32;
    let mut offsets = Vec::with_capacity(arguments.len());
    for &a in arguments {
        offsets.push(at);
        at = at.checked_add(argument_bytes(a)?)?;
    }
    Some(offsets)
}

/// The PC command signature for a console one: its argument descs, or why the PC cannot run it
/// (the console type by name). `stride` is the console record's byte stride.
///
/// The PC packs a record's arguments from its first byte, in the order of the descs, so an
/// argument it keeps may not follow bytes a dropped field occupies: such a signature is refused
/// rather than read misaligned. A dropped field after every kept argument is covered by the
/// stride, and the kept arguments keep the offsets the console gave them – 104's flags word and
/// 107's payload words follow them, at 12 and 12 bytes into their records.
fn pc_signature(arguments: &[[u32; 4]], stride: u32) -> Result<Vec<[u32; 4]>, String> {
    let mut pc: Vec<[u32; 4]> = Vec::with_capacity(arguments.len());
    let mut kept: Vec<usize> = Vec::with_capacity(arguments.len());
    for (i, &a) in arguments.iter().enumerate() {
        match pc_argument(a[0]) {
            PcArgument::Pc(kind) => {
                pc.push([kind, a[1], a[2], a[3]]);
                kept.push(i);
            }
            PcArgument::Skipped => {}
            PcArgument::Refused => return Err(console_refusal(i, a[0])),
        }
    }
    let offsets = record_offsets(arguments).ok_or("its arguments do not fit one record's 32-bit byte size")?;
    let mut packed = 0u32;
    for (n, &i) in kept.iter().enumerate() {
        if offsets[i] != packed {
            return Err(format!(
                "its argument {i} sits {} bytes into the record, after bytes no PC argument reads – a PC signature reads its arguments from the record's first byte",
                offsets[i]
            ));
        }
        packed += argument_bytes(pc[n]).ok_or("its arguments do not fit one record's 32-bit byte size")?;
    }
    if packed > stride {
        return Err(format!("its arguments fill {packed} bytes of a {stride}-byte record"));
    }
    match pc.last() {
        Some(last) if matches!(last[0], 0 | 1 | 2 | 10) => Ok(pc),
        Some(last) => Err(format!("its last argument is PC argument type {}, and a PC signature's last argument is a draw, a dispatch or a mesh dispatch", last[0])),
        None => Err("it holds no argument a PC signature can end with (a draw, a dispatch or a mesh dispatch)".to_string()),
    }
}

/// device #41 CreateCommandSignature(desc, root signature, riid, signature): the console's
/// arguments from 100 (GDK 261000, d3d12_xs.h:17220-17230) become the PC's where the PC has one,
/// and a signature the PC cannot hold is refused here by name instead of at the driver's
/// E_INVALIDARG. The root signature only goes with arguments that need one (constants, CBV /
/// SRV / UAV).
///
/// - 100 PADDING is `Padding.SizeInBytes` bytes of nothing (d3d12_xs.h:17271-17275): the PC has
///   no such argument type, so it is dropped and the record's stride covers it.
/// - 101 PRIMITIVE_TOPOLOGY, 102 DESCRIPTOR_TABLE and 103 PIPELINE_STATE set state for the
///   record they are in; only 102 carries a desc field (the table's root parameter index,
///   d3d12_xs.h:17266-17270). A PC signature has no argument for them and one ExecuteIndirect
///   runs every record with one state, so they are refused by name – see `console_records`.
/// - 104 DISPATCHX is a PC Dispatch of the same three group counts; its 16-byte record adds the
///   console dispatch flags after them (d3d12_xs.h:17179-17185), which the PC does not read and
///   the stride covers. 105 DISPATCH_L2 / DISPATCH_SINGLE is the same PC Dispatch: its flags are
///   in the desc (d3d12_xs.h:17276-17285). Those flags are the console scheduler's
///   (d3d12_xs.h:12889-12902: thread dimensions instead of group counts, ordered append, wave32);
///   a PC Dispatch has no field for them, so a record or a desc that sets one runs as the plain
///   dispatch its three counts name.
/// - 107 DISPATCH_MESH_X is a PC mesh dispatch of the three group counts its record begins with
///   (d3d12_xs.h:17192-17198); the payload words after them are not part of a PC mesh argument.
/// - 106 DPBB_BREAK_BATCH and 108 FLUSH_PIPELINEX carry one console-only word each
///   (d3d12_xs.h:17187-17190, 17200-17203): the PC has neither deferred primitive batch binning
///   nor a console pipeline flush, so the word is dropped like padding.
/// - 109 COMPUTE_SHADER_LAUNCH_PARAMETERSX carries the dispatch's thread counts, group memory and
///   flags (d3d12_xs.h:12994-13015), which no PC argument holds: refused by name.
///
/// The record layout indirect.rs keeps for the signature is the PC one, with the console's stride
/// and its arguments at the console's offsets: a dropped field only comes after every argument
/// the PC keeps, so no kept argument is read at a shifted offset.
pub(super) unsafe extern "system" fn create_command_signature_x(this: *mut c_void, desc: *const u8, root: usize, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    if desc.is_null() || ppv.is_null() {
        return E_INVALIDARG;
    }
    let mut pc = [0u8; 24];
    std::ptr::copy_nonoverlapping(desc, pc.as_mut_ptr(), 24);
    let n = u32::from_le_bytes(pc[4..8].try_into().unwrap());
    let stride = u32::from_le_bytes(pc[0..4].try_into().unwrap());
    let args = u64::from_le_bytes(pc[8..16].try_into().unwrap()) as *const [u32; 4];
    static REFUSED: AtomicU64 = AtomicU64::new(0);
    let console: Vec<[u32; 4]> = if n == 0 {
        Vec::new()
    } else if args.is_null() || n > 64 {
        if once(&REFUSED, 8) {
            crate::xlog_warn!("D3D12.X: CreateCommandSignature refused: its {n} argument descs are not readable");
        }
        return E_INVALIDARG;
    } else {
        (0..n).map(|i| args.add(i as usize).read_unaligned()).collect()
    };
    let list = match pc_signature(&console, stride) {
        Ok(list) => list,
        Err(why) => {
            if once(&REFUSED, 8) {
                crate::xlog_warn!("D3D12.X: CreateCommandSignature refused ({stride}-byte records): {why}");
            }
            return E_INVALIDARG;
        }
    };
    static SEEN: AtomicU64 = AtomicU64::new(0);
    for kind in console.iter().map(|a| a[0]).filter(|&kind| kind >= XBOX_ARG_PADDING) {
        if once(&SEEN, 16) {
            let name = argument_name(kind).map_or_else(|| format!("argument type {kind}"), |name| format!("D3D12XBOX_INDIRECT_ARGUMENT_TYPE_{name} ({kind})"));
            crate::xlog_info!("D3D12.X: CreateCommandSignature: {name} is {}", match pc_argument(kind) {
                PcArgument::Pc(pc) => format!("PC argument type {pc}"),
                PcArgument::Skipped => "dropped – the record's stride covers its bytes".to_string(),
                PcArgument::Refused => "refused".to_string(),
            });
        }
    }
    let needs_root = list.iter().any(|a| matches!(a[0], 5..=8 | 11));
    pc[4..8].copy_from_slice(&(list.len() as u32).to_le_bytes());
    pc[8..16].copy_from_slice(&(if list.is_empty() { 0 } else { list.as_ptr() as u64 }).to_le_bytes());
    let hr = real::dev_create_command_signature(this, pc.as_ptr() as usize, if needs_root { root } else { 0 }, riid, ppv);
    if hr >= 0 && !ppv.is_null() && needs_root {
        super::bind::note_root_changing_signature(*ppv as usize);
    }
    if hr >= 0 && !ppv.is_null() {
        if let Some(last) = list.last() {
            super::indirect::store_record_layout(*ppv, if needs_root {root} else {0}, stride, &list);
            super::indirect::note_signature(*ppv as usize, last[0], stride, list.len() == 1);
        }
    }
    hr
}

/// The PC's `D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS`, which the console's
/// `GetRaytracingAccelerationStructurePrebuildInfoX` takes unchanged (GDK 261000,
/// d3d12_xs.h:25337-25341): the structure's type, the build flags, how many descriptions follow,
/// their layout and where they are.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct BuildInputs {
    pub ty: u32,
    pub flags: u32,
    pub descs: u32,
    pub layout: u32,
    pub address: u64,
}

/// A `D3D12_RAYTRACING_GEOMETRY_DESC` as the console's builder reads it: the type and flags, then
/// the triangles description – transform, the two formats, the two counts, the two buffer
/// addresses and the vertex stride. That is the 56-byte layout the console's own
/// `XboxBvhBuilder::GetRaytracingAccelerationStructurePrebuildInfo` takes, which
/// `tests/console_dlls_e2e.rs` calls with this shape.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct GeometryDesc {
    pub ty: u32,
    pub flags: u32,
    pub transform: u64,
    pub index_format: u32,
    pub vertex_format: u32,
    pub index_count: u32,
    pub vertex_count: u32,
    pub index_buffer: u64,
    pub vertex_buffer: u64,
    pub vertex_stride: u64,
}

/// The leaves a build's inputs name: one per triangle, one per AABB, one per instance on the top
/// level. `None` when the inputs cannot be read as the console's builder reads them, which is
/// answered with zeros rather than a size that would be wrong.
pub(super) unsafe fn acceleration_structure_leaves(inputs: *const BuildInputs) -> Option<(u64, bool)> {
    if inputs.is_null() || !crate::gpu::shader::readable(inputs as usize, std::mem::size_of::<BuildInputs>()) {
        return None;
    }
    let i = inputs.read_unaligned();
    // D3D12_ELEMENTS_LAYOUT_ARRAY; ARRAY_OF_POINTERS would have to be followed once per desc
    if i.layout != 0 {
        return None;
    }
    let top = match i.ty {
        0 => true,
        1 => false,
        _ => return None,
    };
    if top {
        return Some((i.descs as u64, true));
    }
    let stride = std::mem::size_of::<GeometryDesc>();
    if i.descs == 0 || i.address == 0 || !crate::gpu::shader::readable(i.address as usize, i.descs as usize * stride) {
        return None;
    }
    let mut leaves = 0u64;
    for k in 0..i.descs as usize {
        let g: GeometryDesc = std::ptr::read_unaligned((i.address as *const GeometryDesc).add(k));
        // D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES 0 / AABBS 1, and the AABB count sits where the
        // triangles description starts: the union's first four bytes
        leaves += match g.ty {
            0 => (if g.index_count != 0 { g.index_count } else { g.vertex_count }) as u64 / 3,
            1 => g.transform as u32 as u64,
            _ => return None,
        };
    }
    Some((leaves, false))
}

/// device #116 GetRaytracingAccelerationStructurePrebuildInfoX(inputs, stream options, info): the
/// console's second prebuild query, the one that takes the XDXR stream description (nullable, GDK
/// 261000, d3d12_xs.h:25337-25341). It answers the size of the structure this layer's builder makes
/// – `gpu::bvh::prebuild_size`, the console builder's own worst-case size – from the leaf count the
/// inputs name, and says so once in the log: the scratch and update-scratch sizes are 0 because the
/// build here is the CPU one, which needs no GPU scratch.
///
/// #102 `GetRaytracingAccelerationStructurePrebuildInfo` stays the PC-shaped query it was.
pub(super) unsafe extern "system" fn get_acceleration_structure_prebuild_info_x(
    _this: *mut c_void,
    inputs: *const BuildInputs,
    _stream: *const c_void,
    info: *mut [u64; 3],
) {
    static N: AtomicU64 = AtomicU64::new(0);
    if info.is_null() || !crate::gpu::shader::readable(info as usize, std::mem::size_of::<[u64; 3]>()) {
        return;
    }
    match acceleration_structure_leaves(inputs) {
        Some((leaves, top)) => {
            let size = crate::gpu::bvh::prebuild_size(leaves, top);
            info.write_unaligned([size, 0, 0]);
            if once(&N, 4) {
                crate::xlog_info!(
                    "D3D12.X: GetRaytracingAccelerationStructurePrebuildInfoX (#116): {} level, {leaves} leaves -> {size} B (scratch 0: the build here is the CPU one)",
                    if top { "top" } else { "bottom" }
                );
            }
        }
        None => {
            info.write_unaligned([0, 0, 0]);
            if once(&N, 4) {
                crate::xlog_warn!("D3D12.X: GetRaytracingAccelerationStructurePrebuildInfoX (#116): inputs this layer cannot read as a build – answered 0 bytes");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_layouts_map_to_legacy_initial_states() {
        let states = |first| (first..first + 6).map(|n| layout_state(D3D12_BARRIER_LAYOUT(n)).map(|s| s.0).unwrap()).collect::<Vec<_>>();
        assert_eq!(states(D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON.0), [0, 0xAC3, 0x8, 0xC0, 0x800, 0x400]);
        assert_eq!(states(D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_COMMON.0), [0, 0xA41, 0x8, 0x40, 0x800, 0x400]);
        assert_eq!(states(D3D12_BARRIER_LAYOUT_VIDEO_DECODE_READ.0), [0x1_0000, 0x2_0000, 0x4_0000, 0x8_0000, 0x20_0000, 0x80_0000]);
        assert_eq!(layout_state(D3D12_BARRIER_LAYOUT_VIDEO_QUEUE_COMMON), Some(D3D12_RESOURCE_STATE_COMMON));
        assert_eq!(layout_state(D3D12_BARRIER_LAYOUT_SHADING_RATE_SOURCE), Some(D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE));
        assert_eq!(layout_state(D3D12_BARRIER_LAYOUT_UNDEFINED), None);
    }

    #[test]
    fn console_queue_flags_create_a_native_compute_queue() {
        let compute = D3D12_COMMAND_LIST_TYPE_COMPUTE.0 as u32;
        assert_eq!(pc_queue_desc([compute, 0, 2, 0]), [compute, 0, 0, 0]);
        assert_eq!(pc_queue_desc([compute, 0, 3, 1]), [compute, 0, 1, 1]);

        assert_eq!(super::super::backend(), super::super::Backend::Real);
        unsafe {
            let iid = GUID::from_u128(0x0ec870a6_5d7e_4c22_8cfc_5baae07616ed);
            let mut queue = std::ptr::null_mut();
            let raw = real::device_raw();
            assert_eq!(create_command_queue_x(raw, &[compute, 0, 2, 0], &iid, &mut queue), S_OK);
            assert!(!queue.is_null());
            let queue = ID3D12CommandQueue::from_raw(queue);
            let desc = queue.GetDesc();
            assert_eq!(desc.Type, D3D12_COMMAND_LIST_TYPE_COMPUTE);
            assert_eq!(desc.Flags, D3D12_COMMAND_QUEUE_FLAG_NONE);

            let dev = ID3D12Device::from_raw_borrowed(&raw).expect("D3D12 device");
            let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("queue test fence");
            let event = windows::Win32::System::Threading::CreateEventW(None, false, false, None).expect("queue test event");
            queue.Signal(&fence, 1).expect("compute queue signal");
            fence.SetEventOnCompletion(1, event).expect("fence completion notification");
            let wait = windows::Win32::System::Threading::WaitForSingleObject(event, 5000);
            windows::Win32::Foundation::CloseHandle(event).expect("close queue test event");
            assert_eq!(wait, windows::Win32::Foundation::WAIT_OBJECT_0);
            assert_eq!(fence.GetCompletedValue(), 1);
        }
    }

    #[test]
    fn optimized_clear_uses_the_host_resource_or_typed_depth_format() {
        for (src, flags, expected) in [
            (67u32, 5u32, 10), (86, 5, 28), (115, 1, 28), (116, 1, 10),
            (67, 0, 67), (20, 2, 20), (40, 2, 40), (45, 2, 45), (55, 2, 55), (118, 2, 45),
        ] {
            let mut console = [0u8; 0x38];
            console[0] = 3;
            console[0x20..0x24].copy_from_slice(&src.to_le_bytes());
            console[0x30..0x34].copy_from_slice(&flags.to_le_bytes());
            let host = pc_resource_desc(&console);
            let input = D3D12_CLEAR_VALUE {
                Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(src as i32),
                Anonymous: D3D12_CLEAR_VALUE_0 { Color: [0.25, 0.5, 0.75, 1.0] },
            };
            let mut output = D3D12_CLEAR_VALUE::default();
            let ptr = unsafe { pc_clear((&input as *const D3D12_CLEAR_VALUE).cast(), &mut output, Some((&console, &host))) };
            assert_eq!(ptr, (&output as *const D3D12_CLEAR_VALUE).cast());
            assert_eq!(output.Format.0, expected);
            assert_eq!(unsafe { output.Anonymous.Color }, [0.25, 0.5, 0.75, 1.0]);
        }
    }

    #[test]
    fn optimized_clear_resolves_matching_typeless_depth_families() {
        for (resource, flags, clear, expected) in [
            (20u32, 2u32, 19u32, Some(20)),
            (40, 2, 39, Some(40)),
            (45, 2, 44, Some(45)),
            (55, 2, 53, Some(55)),
            (118, 2, 44, Some(45)),
            (118, 2, 119, None),
            (20, 2, 44, None),
            (39, 1, 39, None),
            (27, 1, 27, None),
            (27, 1, 28, Some(28)),
        ] {
            let mut console = [0u8; 0x38];
            console[0] = 3;
            console[0x20..0x24].copy_from_slice(&resource.to_le_bytes());
            console[0x30..0x34].copy_from_slice(&flags.to_le_bytes());
            let host = pc_resource_desc(&console);
            let input = D3D12_CLEAR_VALUE {
                Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(clear as i32),
                Anonymous: D3D12_CLEAR_VALUE_0 { Color: [0.25, 0.5, 0.75, 1.0] },
            };
            let mut output = D3D12_CLEAR_VALUE::default();
            let ptr = unsafe { pc_clear((&input as *const D3D12_CLEAR_VALUE).cast(), &mut output, Some((&console, &host))) };
            if let Some(format) = expected {
                assert_eq!(ptr, (&output as *const D3D12_CLEAR_VALUE).cast());
                assert_eq!(output.Format.0, format);
                assert_eq!(unsafe { output.Anonymous.Color }, [0.25, 0.5, 0.75, 1.0]);
            } else {
                assert!(ptr.is_null());
            }
        }
    }

    #[test]
    fn console_types_and_descs_become_pc_ones() {
        assert_eq!(pc_list_type(XBOX_TYPE_DMA), D3D12_COMMAND_LIST_TYPE_COPY.0 as u32);
        assert_eq!(pc_list_type(2), 2);
        assert_eq!(pc_queue_desc([XBOX_TYPE_DMA, 1, 0, 0x10]), [3, 100, 0, 1]);
        assert_eq!(pc_queue_desc([0, 10000, 1, 0]), [0, 10000, 1, 0]);
        let mut x = [0u8; 0x38];
        x[0] = 1; // buffer
        x[8] = 0x40; // alignment
        x[0x2C] = 0x22; // console layout
        x[0x30..0x34].copy_from_slice(&0x1234u32.to_le_bytes());
        let d = pc_resource_desc(&x);
        assert_eq!((d[8], u32::from_le_bytes(d[0x2C..0x30].try_into().unwrap()), u32::from_le_bytes(d[0x30..0x34].try_into().unwrap())), (0, 1, 0x34));
        x[0] = 3; // texture 2D
        assert_eq!(u32::from_le_bytes(pc_resource_desc(&x)[0x2C..0x30].try_into().unwrap()), 0);
    }

    /// Console depth buffers become PC ones a shader can view: typeless, the D16S8 family as
    /// D24S8, no UAV flag; views get the family's readable formats (stencil from plane 1).
    #[test]
    fn console_depth_buffers_and_their_views_are_the_pcs() {
        let mut x = [0u8; 0x38];
        x[0] = 3; // texture 2D
        let desc = |x: &[u8; 0x38]| {
            let d = pc_resource_desc(x);
            (u32::from_le_bytes(d[0x20..0x24].try_into().unwrap()), u32::from_le_bytes(d[0x30..0x34].try_into().unwrap()))
        };
        x[0x20] = 118; // D16_UNORM_S8_UINT, depth + UAV + console bits
        x[0x30..0x34].copy_from_slice(&0x8030_0006u32.to_le_bytes());
        assert_eq!(desc(&x), (44, 0x2));
        x[0x20] = 40; // D32_FLOAT depth buffer: typeless
        x[0x30..0x34].copy_from_slice(&0x2u32.to_le_bytes());
        assert_eq!(desc(&x), (39, 0x2));
        x[0x30..0x34].copy_from_slice(&0x0u32.to_le_bytes()); // not a depth buffer: as it is
        assert_eq!(desc(&x), (40, 0));
        x[0x20] = 86; // B5G5R5A1 target that is also a UAV
        x[0x30..0x34].copy_from_slice(&0x5u32.to_le_bytes());
        assert_eq!(desc(&x), (28, 0x5));
        // views: a D24S8 format or R16_UNORM of the D16S8 buffer read depth; stencil formats plane 1
        assert_eq!(pc_shader_view_format(44, 45), 46);
        assert_eq!(pc_shader_view_format(44, 56), 46);
        assert_eq!(pc_shader_view_format(44, 118), 46);
        assert_eq!(pc_shader_view_format(44, 120), 47);
        assert!(stencil_view(44, 47) && !stencil_view(44, 46));
        assert_eq!(pc_shader_view_format(39, 0), 41);
        assert_eq!(pc_shader_view_format(19, 62), 22);
        assert_eq!(pc_shader_view_format(28, 86), 28);
        assert_eq!(pc_shader_view_format(86, 86), 86, "a B5G5R5A1 texture that stayed one");
        assert_eq!((pc_shader_view_format(10, 67), pc_shader_view_format(67, 67), pc_target_format(67)), (10, 67, 10));
        assert_eq!((pc_target_format(86), pc_target_format(118), pc_view_format(117)), (28, 45, 10));
    }

    /// XCL_RGB9E5_CASTABLE: a console R9G9B9E5 render target or UAV texture is R11G11B10_FLOAT,
    /// 4 bytes a texel; its shader views keep the title's R32_UINT and R9G9B9E5, its render target
    /// and UAV views in R9G9B9E5 are R11G11B10_FLOAT. Off (and in tests): as before.
    #[test]
    fn castable_rgb9e5_targets_are_r11g11b10() {
        let mut x = [0u8; 0x38];
        x[0] = 3;
        x[0x20] = 67;
        let format = |x: &[u8; 0x38], castable| u32::from_le_bytes(pc_resource_desc_for(x, castable)[0x20..0x24].try_into().unwrap());
        for flags in [0x1u32, 0x4, 0x5, 0x30_0005] {
            x[0x30..0x34].copy_from_slice(&flags.to_le_bytes());
            assert_eq!((format(&x, false), format(&x, true)), (10, 26), "{flags:#x}");
            assert_eq!(pc_resource_desc(&x), pc_resource_desc_for(&x, false));
        }
        x[0x30..0x34].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!((format(&x, false), format(&x, true)), (67, 67));
        assert_eq!((pc_target_format_for(67, false), pc_target_format_for(67, true), pc_target_format_for(86, true)), (10, 26, 28));
        assert_eq!((pc_shader_view_format(26, 42), pc_shader_view_format(26, 67), pc_shader_view_format(26, 26)), (42, 67, 26));
        assert_eq!((pc_written_view_format(26, 67, true), pc_written_view_format(26, 42, true), pc_written_view_format(26, 26, true)), (26, 42, 26));
        assert_eq!((pc_written_view_format(26, 67, false), pc_written_view_format(10, 67, true), pc_written_view_format(44, 45, true)), (67, 10, 46));
    }

    #[test]
    fn derived_pipeline_patches_land_on_the_desc_parts() {
        use std::mem::{offset_of, size_of};
        type G = D3D12_GRAPHICS_PIPELINE_STATE_DESC;
        assert_eq!(size_of::<G>(), GFX_DESC);
        assert_eq!(STAGES, [offset_of!(G, VS), offset_of!(G, PS), offset_of!(G, DS), offset_of!(G, HS), offset_of!(G, GS)]);
        assert_eq!(SO_ENTRIES, offset_of!(G, StreamOutput) + offset_of!(D3D12_STREAM_OUTPUT_DESC, NumEntries));
        assert_eq!((INPUT_LAYOUT, CACHED_PSO), (offset_of!(G, InputLayout), offset_of!(G, CachedPSO)));
        let parts = [
            (0, offset_of!(G, DepthStencilState), size_of::<D3D12_DEPTH_STENCIL_DESC>()),
            (1, offset_of!(G, RasterizerState), size_of::<D3D12_RASTERIZER_DESC>()),
            (2, offset_of!(G, BlendState), size_of::<D3D12_BLEND_DESC>()),
            (3, offset_of!(G, SampleMask), 4),
        ];
        for (tag, at, n) in parts {
            let mut d = [0u8; GFX_DESC];
            let mut patch = [0xAAu8; PATCH];
            patch[0..4].copy_from_slice(&(tag as u32).to_le_bytes());
            assert_eq!(apply_patch(&mut d, &patch), Ok(true));
            assert!(d[at..at + n].iter().all(|&b| b == 0xAA), "part {tag}");
            assert_eq!(d.iter().filter(|&&b| b == 0xAA).count(), n, "part {tag} writes only its {n} bytes");
        }
        let mut d = [0u8; GFX_DESC];
        let mut patch = [0u8; PATCH];
        patch[0] = 5;
        assert_eq!(apply_patch(&mut d, &patch), Ok(false));
        patch[0] = 4;
        assert_eq!(apply_patch(&mut d, &patch), Err(4));
    }

    #[test]
    fn depth_bias_patches_rasterizer_fields() {
        use std::mem::offset_of;
        type G = D3D12_GRAPHICS_PIPELINE_STATE_DESC;
        let rast = offset_of!(G, RasterizerState);
        assert_eq!(RASTERIZER_DEPTH_BIAS, rast + offset_of!(D3D12_RASTERIZER_DESC, DepthBias));
        assert_eq!(RASTERIZER_DEPTH_BIAS_CLAMP, rast + offset_of!(D3D12_RASTERIZER_DESC, DepthBiasClamp));
        assert_eq!(RASTERIZER_SLOPE_SCALED_DEPTH_BIAS, rast + offset_of!(D3D12_RASTERIZER_DESC, SlopeScaledDepthBias));
        assert_eq!(PSO_FLAGS, offset_of!(G, Flags));
        assert_eq!(FLAG_DYNAMIC_DEPTH_BIAS, 4);

        // -0.0 canonicalizes to +0.0 so zero checks and cache keys agree
        let z = DepthBias::new(-0.0, 0.0, -0.0);
        assert!(z.is_zero());
        assert_eq!(z, DepthBias::new(0.0, 0.0, 0.0));

        let b = DepthBias::new(-125.6, 0.05, 1.5);
        assert!(!b.is_zero());
        assert_eq!(b.depth_bias(), -125.6);
        assert_eq!(b.depth_bias_clamp(), 0.05);
        assert_eq!(b.slope_scaled_depth_bias(), 1.5);
        let mut d = [0x55u8; GFX_DESC];
        b.patch_desc(&mut d);
        assert_eq!(i32::from_le_bytes(d[RASTERIZER_DEPTH_BIAS..RASTERIZER_DEPTH_BIAS + 4].try_into().unwrap()), -126);
        assert_eq!(f32::from_le_bytes(d[RASTERIZER_DEPTH_BIAS_CLAMP..RASTERIZER_DEPTH_BIAS_CLAMP + 4].try_into().unwrap()), 0.05);
        assert_eq!(f32::from_le_bytes(d[RASTERIZER_SLOPE_SCALED_DEPTH_BIAS..RASTERIZER_SLOPE_SCALED_DEPTH_BIAS + 4].try_into().unwrap()), 1.5);
        // from_desc recovers the baked rasterizer fields
        assert_eq!(DepthBias::from_desc(&d), DepthBias::new(-126.0, 0.05, 1.5));
        // untouched bytes before and after the 12-byte depth-bias slice
        assert!(d[..RASTERIZER_DEPTH_BIAS].iter().all(|&x| x == 0x55));
        assert!(d[RASTERIZER_SLOPE_SCALED_DEPTH_BIAS + 4..].iter().all(|&x| x == 0x55));

        // enable / clear D3D12_PIPELINE_STATE_FLAG_DYNAMIC_DEPTH_BIAS touches only bit 2 of Flags
        let mut f = [0u8; GFX_DESC];
        f[PSO_FLAGS..PSO_FLAGS + 4].copy_from_slice(&1u32.to_le_bytes());
        enable_dynamic_depth_bias(&mut f);
        assert_eq!(rd32(&f, PSO_FLAGS), 1 | FLAG_DYNAMIC_DEPTH_BIAS);
        clear_dynamic_depth_bias(&mut f);
        assert_eq!(rd32(&f, PSO_FLAGS), 1);
    }

    #[test]
    fn page_pools_register_once_and_unregister() {
        unsafe {
            let handle = |va: u64, pages: u32| {
                let mut h = usize::MAX;
                assert_eq!(register_page_pool_x(std::ptr::null_mut(), va, pages, &mut h), S_OK);
                h
            };
            let i = handle(0x1_0000_0000, 16);
            assert_ne!(i, 0);
            assert_ne!(i, usize::MAX);
            assert_eq!(handle(0x1_0000_0000, 16), i, "the same pool is the same handle");
            assert_ne!(handle(0x1_0000_0000, 32), i);
            let mut held = usize::MAX;
            assert_eq!(register_page_pool_x(std::ptr::null_mut(), 0, 16, &mut held), E_INVALIDARG);
            assert_eq!(held, usize::MAX);
            // a HANDLE, all 8 bytes of it: the console's #75 hands it back
            assert_eq!(unregister_page_pool_x(std::ptr::null_mut(), i), S_OK);
            assert_eq!(unregister_page_pool_x(std::ptr::null_mut(), i), E_FAIL);
            assert_eq!(unregister_page_pool_x(std::ptr::null_mut(), 0), E_FAIL);
        }
    }

    /// The console's view descs put their address fields right after the PC desc: ResourceLocation
    /// at +0x28, the counter's at +0x30 (GDK 261000, d3d12_xs.h:16037-16058, 16391-16412).
    #[test]
    fn console_view_descs_are_the_pc_desc_then_their_addresses() {
        use std::mem::size_of;
        assert_eq!(size_of::<D3D12_SHADER_RESOURCE_VIEW_DESC>(), 0x28);
        assert_eq!(size_of::<D3D12_UNORDERED_ACCESS_VIEW_DESC>(), 0x28);
        assert_eq!(0x28 + 8 + 8 + 8, 0x40, "an SRV desc is 0x40 bytes, a UAV desc too");

        let mut x = [0u8; 0x40];
        x[0..4].copy_from_slice(&10u32.to_le_bytes());
        x[4..8].copy_from_slice(&D3D12_SRV_DIMENSION_BUFFER.0.to_le_bytes());
        x[8..12].copy_from_slice(&0x1688u32.to_le_bytes());
        x[0x10..0x18].copy_from_slice(&7u64.to_le_bytes());
        x[0x18..0x1C].copy_from_slice(&9u32.to_le_bytes());
        x[0x1C..0x20].copy_from_slice(&12u32.to_le_bytes());
        x[0x28..0x30].copy_from_slice(&0x1_0000_5000u64.to_le_bytes());
        let (v, va) = console_srv_desc(&x);
        assert_eq!((v.Format.0, v.ViewDimension.0, v.Shader4ComponentMapping), (10, 1, 0x1688));
        assert_eq!(unsafe { (v.Anonymous.Buffer.FirstElement, v.Anonymous.Buffer.NumElements, v.Anonymous.Buffer.StructureByteStride) }, (7, 9, 12));
        assert_eq!(va, 0x1_0000_5000);

        let mut y = [0u8; 0x40];
        y[0..4].copy_from_slice(&28u32.to_le_bytes());
        y[4..8].copy_from_slice(&D3D12_UAV_DIMENSION_BUFFER.0.to_le_bytes());
        y[8..0x10].copy_from_slice(&3u64.to_le_bytes());
        y[0x28..0x30].copy_from_slice(&0x2_0000_0000u64.to_le_bytes());
        y[0x30..0x38].copy_from_slice(&0x2_0000_0100u64.to_le_bytes());
        let (v, va, counter) = console_uav_desc(&y);
        assert_eq!((v.Format.0, v.ViewDimension.0), (28, 1));
        assert_eq!((unsafe { v.Anonymous.Buffer.FirstElement }, va, counter), (3, 0x2_0000_0000, 0x2_0000_0100));
    }

    /// A view of a placed sub-allocation names its own address: a buffer view expresses the
    /// distance in `FirstElement`, and a distance that is not a whole number of elements leaves
    /// the resource's own first element.
    #[test]
    fn sub_allocation_views_shift_the_first_element() {
        let f = |bytes: u64, first: u64, element: u64| first_element(first, bytes, element, "a test view");
        assert_eq!((f(0, 4, 8), f(16, 4, 8), f(12, 4, 8), f(16, 4, 0)), (4, 6, 4, 4));
        let e = |format: u32, stride: u32, raw: bool| buffer_element(windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(format as i32), stride, raw);
        assert_eq!((e(41, 0, false), e(41, 0, true), e(41, 12, false)), (4, 4, 12));
        assert_eq!((e(28, 0, false), e(10, 0, false), e(0, 0, false)), (4, 8, 4));
    }

    /// The console's MSAA parameters are the documented bitfields, from the sample count
    /// (GDK 261000, d3d12_xs.h:12929-12963): the samples, exposed and not converted, for the
    /// surface and for the anchor, iteration, mask export and alpha-to-mask counts.
    #[test]
    fn msaa_parameters_come_from_the_sample_count() {
        let dword = |log2: u32| [log2 | (log2 << 7), log2 | (log2 << 3) | (log2 << 6) | (log2 << 9)];
        assert_eq!(msaa_parameters(1), dword(0));
        assert_eq!(msaa_parameters(4), dword(2));
        assert_eq!(msaa_parameters(16), dword(4));
        assert_eq!(msaa_parameters(4), [0x102, 0x492]);

        unsafe {
            let mut locations = [0xAAu8; 0x40];
            let mut centroids = [0xAAu8; 0x10];
            let mut params = [0xAAAA_AAAAu32; 2];
            assert_eq!(get_default_msaa_parameters_x(std::ptr::null_mut(), &[4, 0], locations.as_mut_ptr(), centroids.as_mut_ptr(), &mut params), S_OK);
            assert_eq!(params, dword(2));
            assert!(locations.iter().all(|&b| b == 0) && centroids.iter().all(|&b| b == 0));

            let mut params = [0xAAAA_AAAAu32; 2];
            for count in [0u32, 3, 32, 64] {
                assert_eq!(get_default_msaa_parameters_x(std::ptr::null_mut(), &[count, 0], locations.as_mut_ptr(), centroids.as_mut_ptr(), &mut params), E_INVALIDARG);
                assert_eq!(params, [0xAAAA_AAAAu32; 2]);
            }
            assert_eq!(get_default_msaa_parameters_x(std::ptr::null_mut(), std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), &mut params), E_INVALIDARG);
        }
    }

    /// GetGpuHardwareConfigurationX fills the console's whole 16 bytes: the clock in Hz and the
    /// hardware version at +8 (GDK 261000, d3d12_xs.h:17734-17754).
    #[test]
    fn gpu_hardware_configuration_is_the_consoles_16_bytes() {
        use std::mem::{offset_of, size_of};
        assert_eq!(size_of::<GpuHardwareConfiguration>(), 16);
        assert_eq!(offset_of!(GpuHardwareConfiguration, version), 8);
        assert_eq!((LOCKHART_GPU_CLOCK, XBOX_HARDWARE_VERSION_LOCKHART), (1_565_000_000, 4));
        assert_eq!((ANACONDA_GPU_CLOCK, XBOX_HARDWARE_VERSION_ANACONDA), (1_825_000_000, 5));
        let (frequency, version) = if crate::state::config().is_series_s() { (1_565_000_000, 4) } else { (1_825_000_000, 5) };
        let mut x = GpuHardwareConfiguration { frequency: u64::MAX, version: u32::MAX, reserved: u32::MAX };
        unsafe { std::ptr::write_bytes(&mut x as *mut GpuHardwareConfiguration as *mut u8, 0xAA, 16) };
        unsafe { get_gpu_hardware_configuration_x(std::ptr::null_mut(), &mut x) };
        assert_eq!((x.frequency, x.version), (frequency, version));
        let bytes = unsafe { std::slice::from_raw_parts(&x as *const GpuHardwareConfiguration as *const u8, 16) };
        assert_eq!(&bytes[..8], &frequency.to_le_bytes());
        assert_eq!(&bytes[8..12], &version.to_le_bytes());
        assert_eq!(&bytes[12..], &[0, 0, 0, 0], "the struct's padding is zeroed too");
        unsafe { get_gpu_hardware_configuration_x(std::ptr::null_mut(), std::ptr::null_mut()) };
    }

    /// #52 and #53 are one pair: the flags a title sets are the flags it reads back.
    #[test]
    fn debug_flags_round_trip() {
        unsafe {
            assert_eq!(get_debug_flags_x(std::ptr::null_mut()), 0);
            assert_eq!(set_debug_flags_x(std::ptr::null_mut(), 0x9800), S_OK);
            assert_eq!(get_debug_flags_x(std::ptr::null_mut()), 0x9800);
            assert_eq!(set_debug_flags_x(std::ptr::null_mut(), 0), S_OK);
            assert_eq!(get_debug_flags_x(std::ptr::null_mut()), 0);
        }
    }

    /// The console's queue desc is not the PC's: its second word is flags (no priority), its third
    /// and fourth the console queue's indices (GDK 261000, d3d12_xs.h:12358-12373).
    #[test]
    fn console_queue_descs_split_console_and_pc_fields() {
        let compute = D3D12_COMMAND_LIST_TYPE_COMPUTE.0 as u32;
        assert_eq!(pc_queue_desc([compute, 100, 1, 0]), [compute, 100, 1, 0], "the PC desc keeps its priority");
        assert_eq!(console_queue_desc([compute, 0, 2, 0]), [compute, 0, 0, 0]);
        assert_eq!(console_queue_desc([compute, 3, 0, 0]), [compute, 0, 1, 0]);
        assert_eq!(console_queue_desc([XBOX_TYPE_DMA, 1, 1, 2]), [3, 0, 1, 0]);
        assert_eq!(console_queue_desc([compute, 100, 0, 0]), [compute, 0, 0, 0], "no priority in the console desc");
    }

    /// A derived compute pipeline's state is a type and its shader limits, and #63 makes the base
    /// pipeline the derived one (GDK 261000, d3d12_xs.h:14071-14078).
    #[test]
    fn derived_compute_states_are_shader_limits_only() {
        #[repr(C)]
        struct DerivedComputeState {
            ty: u32,
            limits: [u32; 6],
        }
        assert_eq!(std::mem::size_of::<DerivedComputeState>(), DERIVED_COMPUTE_STATE_DESC);
        let mut states = [0u8; DERIVED_COMPUTE_STATE_DESC];
        unsafe {
            let mut pso = 0x1234_usize as *mut c_void;
            assert_eq!(create_derived_compute_pso_x(std::ptr::null_mut(), std::ptr::null_mut(), 1, states.as_ptr(), std::ptr::null(), &mut pso), E_INVALIDARG);
            assert!(pso.is_null(), "a null base gets no pipeline");
            // an unknown derived state is refused before the base is touched
            states[0..4].copy_from_slice(&1u32.to_le_bytes());
            let mut pso = 0x1234_usize as *mut c_void;
            assert_eq!(create_derived_compute_pso_x(std::ptr::null_mut(), 0x1000_usize as *mut c_void, 1, states.as_ptr(), std::ptr::null(), &mut pso), E_INVALIDARG);
            assert!(pso.is_null());
            assert_eq!(create_derived_compute_pso_x(std::ptr::null_mut(), 0x1000_usize as *mut c_void, 65, states.as_ptr(), std::ptr::null(), &mut pso), E_INVALIDARG);
            assert_eq!(create_derived_compute_pso_x(std::ptr::null_mut(), 0x1000_usize as *mut c_void, 0, std::ptr::null(), std::ptr::null(), std::ptr::null_mut()), E_INVALIDARG);
        }
    }

    /// #72 takes the console's 5 (its default) to 10 and keeps the value; anything else is
    /// refused (GDK 261000, d3d12_xs.h:22448-22452).
    #[test]
    fn gpu_memory_priority_is_five_to_ten() {
        unsafe {
            assert_eq!(set_gpu_memory_priority_x(std::ptr::null_mut(), 0), E_INVALIDARG);
            assert_eq!(set_gpu_memory_priority_x(std::ptr::null_mut(), 11), E_INVALIDARG);
            assert_eq!(gpu_memory_priority(), 0);
            assert_eq!(set_gpu_memory_priority_x(std::ptr::null_mut(), 8), S_OK);
            assert_eq!(gpu_memory_priority(), 8);
            assert_eq!(set_gpu_memory_priority_x(std::ptr::null_mut(), 5), S_OK);
            assert_eq!(gpu_memory_priority(), 5);
        }
    }

    /// The counter sets and the console-only registration calls answer without writing garbage:
    /// the out pointer is nulled, the handles come from one counter, and #46/#47's null descs are
    /// the PC's.
    #[test]
    fn console_registrations_write_their_out_parameters() {
        unsafe {
            let mut set = 0x1234_usize as *mut c_void;
            assert_eq!(create_counter_set_x(std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), &mut set), E_NOTIMPL);
            assert!(set.is_null());
            let a = register_custom_fence_location_x(std::ptr::null_mut(), 0x1_0000_2000, std::ptr::null());
            let b = register_custom_fence_location_x(std::ptr::null_mut(), 0x1_0000_3000, std::ptr::null());
            assert_ne!(a, 0);
            assert_ne!(a, b);
            unregister_custom_fence_location_x(std::ptr::null_mut(), a);
            unregister_custom_fence_location_x(std::ptr::null_mut(), 0);
            assert_eq!(set_driver_hint_x(std::ptr::null_mut(), 1, 1), 0);
        }
    }


    /// device #116 is the console's second prebuild query: the size this layer's builder makes, from
    /// the leaf count the inputs name, with scratch 0 (the build here is the CPU one). Inputs this
    /// layer cannot read as a build are answered with zeros, never with a size that would be wrong.
    #[test]
    fn prebuild_x_answers_the_console_builders_size() {
        let tris = GeometryDesc { ty: 0, vertex_count: 36, ..Default::default() };
        let aabbs = GeometryDesc { ty: 1, transform: 4, ..Default::default() };
        let geoms = [tris, aabbs];
        let blas = BuildInputs { ty: 1, flags: 0, descs: 2, layout: 0, address: geoms.as_ptr() as u64 };
        let mut info = [7u64; 3];
        unsafe { get_acceleration_structure_prebuild_info_x(std::ptr::null_mut(), &blas, std::ptr::null(), &mut info) };
        // 36 vertices = 12 triangles, plus 4 AABBs
        assert_eq!(info, [crate::gpu::bvh::prebuild_size(16, false), 0, 0]);

        let tlas = BuildInputs { ty: 0, flags: 0, descs: 10, layout: 0, address: 0 };
        unsafe { get_acceleration_structure_prebuild_info_x(std::ptr::null_mut(), &tlas, std::ptr::null(), &mut info) };
        assert_eq!(info, [crate::gpu::bvh::prebuild_size(10, true), 0, 0]);

        // ARRAY_OF_POINTERS, an unknown type, no descs and no inputs: zeros, and nothing written
        // through a null info pointer
        for bad in [
            BuildInputs { ty: 1, flags: 0, descs: 2, layout: 1, address: geoms.as_ptr() as u64 },
            BuildInputs { ty: 7, flags: 0, descs: 1, layout: 0, address: geoms.as_ptr() as u64 },
            BuildInputs { ty: 1, flags: 0, descs: 0, layout: 0, address: 0 },
            BuildInputs { ty: 1, flags: 0, descs: 2, layout: 0, address: 0 },
        ] {
            let mut bad_info = [7u64; 3];
            unsafe { get_acceleration_structure_prebuild_info_x(std::ptr::null_mut(), &bad, std::ptr::null(), &mut bad_info) };
            assert_eq!(bad_info, [0, 0, 0]);
        }
        let mut untouched = [7u64; 3];
        unsafe { get_acceleration_structure_prebuild_info_x(std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), &mut untouched) };
        assert_eq!(untouched, [0, 0, 0]);
        unsafe { get_acceleration_structure_prebuild_info_x(std::ptr::null_mut(), &blas, std::ptr::null(), std::ptr::null_mut()) };
    }

    /// The console's indirect argument types become the PC's by type (GDK 261000,
    /// d3d12_xs.h:17220-17230): 104 DispatchX is a PC dispatch of its three group counts with its
    /// flags after them, 105 the L2 / single group dispatch is the same three counts in 12 bytes,
    /// and 100 padding, 106 break batch and 108 the pipeline flush are dropped with the stride
    /// covering their bytes. 107 has no PC argument (a single count and a payload) and 101-103, 109
    /// set state a PC record cannot.
    #[test]
    fn console_indirect_arguments_become_the_pcs() {
        let arg = |kind: u32| [kind, 0, 0, 0];
        let view = [3, 2, 0, 0];
        assert_eq!((D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH.0, D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH.0), (2, 10));
        assert_eq!(pc_signature(&[view, arg(104)], 36).unwrap(), [view, [2, 0, 0, 0]]);
        assert_eq!(pc_signature(&[arg(0), [100, 8, 0, 0]], 24).unwrap(), [[0, 0, 0, 0]]);
        assert_eq!(pc_signature(&[arg(2), arg(106)], 16).unwrap(), [[2, 0, 0, 0]]);
        assert_eq!(pc_signature(&[arg(2), arg(108)], 16).unwrap(), [[2, 0, 0, 0]]);
        // 105 is the L2 / single group dispatch: a 12-byte record of exactly the three group
        // counts a PC dispatch argument reads (a title has been seen building one), so it maps
        assert_eq!(pc_signature(&[view, arg(105)], 32).unwrap(), [view, [2, 0, 0, 0]]);
        // 101-103 and 109 have no PC argument: refused by name here, not by the driver
        for kind in [101u32, 102, 103, 109, 107] {
            let why = pc_signature(&[view, arg(kind), arg(2)], 48).unwrap_err();
            assert!(why.contains(argument_name(kind).unwrap()) && why.contains(&kind.to_string()), "{why}");
        }
        // bytes the PC does not read may not come before an argument it does
        let why = pc_signature(&[[100, 8, 0, 0], view, arg(0)], 40).unwrap_err();
        assert!(why.contains("its argument 1 sits 8 bytes into the record"), "{why}");
        let why = pc_signature(&[arg(106), arg(2)], 16).unwrap_err();
        assert!(why.contains("its argument 1 sits 4 bytes into the record"), "{why}");
        // the PC's own rules: the arguments fit the stride, and the record ends with its action
        assert!(pc_signature(&[arg(0)], 8).is_err());
        assert!(pc_signature(&[view], 16).is_err());
        assert!(pc_signature(&[[100, 4, 0, 0]], 4).is_err());
        assert!(pc_signature(&[], 0).is_err());
    }

    /// A dropped console field still advances the record offset of every argument after it, so a
    /// buffer view behind 8 bytes of padding is at 8 and not at 0: the offsets the PC's own record
    /// would otherwise be read misaligned at. A PC signature packs its arguments from the record's
    /// first byte, so only a signature whose dropped bytes come after every kept argument keeps
    /// the console's offsets.
    #[test]
    fn console_record_offsets_count_dropped_fields() {
        let (padding, view, draw) = ([100u32, 8, 0, 0], [3u32, 2, 0, 0], [0u32, 0, 0, 0]);
        assert_eq!(record_offsets(&[padding, view, draw]), Some(vec![0, 8, 24]));
        assert_eq!(record_offsets(&[view, draw, padding]), Some(vec![0, 16, 32]));
        assert_eq!(record_offsets(&[[104, 0, 0, 0]]), Some(vec![0]));
        assert_eq!(pc_signature(&[view, draw, padding], 40).unwrap(), [view, draw]);
        assert!(pc_signature(&[padding, view, draw], 40).is_err());
        assert!(pc_signature(&[padding, [104, 0, 0, 0]], 32).is_err());
    }
}
