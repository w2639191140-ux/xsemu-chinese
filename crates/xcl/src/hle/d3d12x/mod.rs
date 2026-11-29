//! d3d12_xs.dll – D3D12.X.
//!
//! Backends:
//! * `real` (default): genuine PC D3D12 objects from the GPU driver with extended
//!   vtables (PC methods go straight to the driver, console-only slots are guarded and
//!   logged), shader capture, fallback pipeline states, presentation window.
//! * `null`: stand-in objects that render nothing (`graphics = "null"` in xcl.toml or
//!   when no D3D12 device can be created).

#![allow(non_snake_case)]

pub mod bind;
mod indirect;
mod markers;
mod dispatch_timing;
mod gpu_timing;
mod gpu_timing_stats;
mod gpu_timing_waits;
mod hang;
pub mod console_heap;
pub mod console_list;
pub mod device_x;
mod castable;
pub mod dxgi_device;
mod cpu_writes;
mod depth_capture;
mod depth_capture_views;
mod depth_lineage;
mod depth_lineage_queue;
mod depth_state;
mod depth_twin_probe;
mod census;
mod dsv_trace;
mod material_gate_views;
mod material_gate_capture;
pub mod depth_uav;
mod e5_copy;
mod fence_x;
mod free_policy;
mod mem_sweep;
pub mod frame;
pub mod guard;
pub mod layout;
pub mod list_x;
pub mod null;
pub mod page_mappings;
pub mod present;
pub mod present_order;
pub(crate) mod texture_alias;
pub mod pso_async;
mod pass_chain;
pub(crate) mod fidelityfx;
mod fsr4_standin;
mod light_chain_probe;
mod light_chain_downstream;
mod light_wait;
mod upscaler;
mod pso_fail;
mod pso_canon;
mod pso_derived;
mod pso_library;
pub mod pso_manifest;
pub mod pso_sched;
mod mesh_attrib;
mod mesh_pso;
pub mod real;
pub mod residency;
mod residency_priority;
pub mod warm_children;
mod warm_peers;
mod single;
mod residency_list;
mod texture_gate;
pub mod sparse;
mod external_buffers;

/// (diagnostics) The buffers the title placed over `[va, va + len)` outside unified memory.
pub(crate) fn placed_buffers_over(va: usize, len: usize) -> Vec<String> {
    external_buffers::placed_over(va, len)
}
pub mod raytracing;
pub mod rt_census;
pub mod tex_census;
pub mod title_gta6;
mod title_gta6_ambient;
pub mod title_list;
pub mod title_textures;
mod uma_driver;
pub(crate) mod image_writeback;
pub mod vram;
mod wait_trace;
mod live_status;
pub mod console_status;
mod submit_probe;
mod submit_watch;
mod hung_skip;
mod shader_code;
pub(super) mod shader_cache;
mod target_dump;

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use crate::util::{HRESULT, E_INVALIDARG, E_NOTIMPL, S_OK};

/// D3D12_SDK_VERSION (GDK 261000, d3d12_xs.h:17727-17730): 2.4.
const D3D12_SDK_VERSION: u32 = 0x2_0004;
/// D3D12XBOX_CREATE_DEVICE_PARAMETERS.Version of a title built against another runtime
static SDK_VERSION_UNEXPECTED: AtomicU64 = AtomicU64::new(0);

/// data export: titles pass `&IID_ID3D12Device` to D3D12XboxCreateDevice / QueryInterface
static IID_ID3D12_DEVICE: windows::core::GUID = windows::core::GUID::from_u128(0x189819f1_1db6_4b57_be54_1821339b85f7);

pub fn exports() -> Vec<(&'static str, usize)> {
    let mut v = exports_fns();
    v.push(("IID_ID3D12Device", &IID_ID3D12_DEVICE as *const _ as usize));
    v
}

fn exports_fns() -> Vec<(&'static str, usize)> {
    crate::hle_exports![
        D3D12CreateDevice,
        D3D12XboxCreateDevice,
        D3D12ConfigureVirtualMemoryX,
        D3D12GetDebugInterface,
        D3D12SerializeRootSignature,
        D3D12SerializeVersionedRootSignature,
        D3D12CreateRootSignatureDeserializer,
        D3D12CreateVersionedRootSignatureDeserializer,
        D3D12EnableExperimentalFeatures,
        D3D12GetInterface,
        D3D10CreateBlob,
        D3D12XboxSetProcessDebugFlags,
    ]
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Backend {
    Real,
    Null,
}

/// Decided once: the real backend unless disabled or the driver refuses.
static BACKEND: OnceLock<Backend> = OnceLock::new();

fn backend_with_remap(allow_driver_remap: bool) -> Backend {
    *BACKEND.get_or_init(|| {
        let cfg = crate::state::config();
        if cfg.graphics.eq_ignore_ascii_case("null") {
            crate::xlog_info!("D3D12.X: backend 'null' (from the config)");
            return Backend::Null;
        }
        match real::init_with_remap(allow_driver_remap) {
            Ok(desc) => {
                crate::xlog_info!("D3D12.X: backend 'real' – {desc}");
                pso_async::defer_to_submit();
                Backend::Real
            }
            Err(e) => {
                crate::xlog_warn!("D3D12.X: could not create a D3D12 device ({e}) – switching to the fallback device");
                Backend::Null
            }
        }
    })
}

pub fn backend() -> Backend {
    backend_with_remap(false)
}

/// `backend` decided before any title code runs: only then may the coherent window become a
/// driver heap (`uma_driver`) – nothing of the title is in it and none of its threads use it.
pub(crate) fn backend_before_guest() -> Backend {
    backend_with_remap(true)
}

fn once(counter: &AtomicU64, n: u64) -> bool {
    counter.fetch_add(1, Ordering::Relaxed) < n
}

/// Call a function of the system d3d12.dll by name.
unsafe fn sys(name: &str) -> Option<usize> {
    crate::resolver::system_proc("d3d12.dll", &crate::pe::ImportName::Name { hint: 0, name: name.into() })
}

macro_rules! forward {
    ($name:literal, $ty:ty, $null:expr, ($($a:ident),*)) => {{
        if backend() == Backend::Real {
            if let Some(f) = sys($name) {
                let f: $ty = std::mem::transmute(f);
                return f($($a),*);
            }
        }
        $null($($a),*)
    }};
}

pub unsafe extern "system" fn D3D12CreateDevice(adapter: *mut c_void, fl: u32, riid: *const c_void, ppv: *mut *mut c_void) -> HRESULT {
    if backend() == Backend::Real {
        return real::create_device(riid, ppv);
    }
    null::D3D12CreateDevice(adapter, fl, riid, ppv)
}

/// D3D12XBOX_VIRTUAL_MEMORY_CONFIGURATION (GDK 261000, d3d12_xs.h:13133-13152), 32 bytes with
/// the 4 bytes of padding a D3D12_GPU_VIRTUAL_ADDRESS leaves after the inputs.
#[repr(C)]
struct VirtualMemoryConfig {
    flags: u32,
    page_table_memory_4mb_page_count: u32,
    frame_buffer_preserve_memory_size_bytes: u32,
    minimum_valid_graphics_address: u64,
    maximum_valid_graphics_address: u64,
}

/// D3D12XBOX_VIRTUAL_MEMORY_CONFIGURATION_FLAG_ENABLE_LEGACY_LOWER_BOUND (d3d12_xs.h:13125):
/// the graphics virtual addresses start at 1 GB instead of 2 GB. No other flag is defined.
const VIRTUAL_MEMORY_FLAG_LEGACY_LOWER_BOUND: u32 = 0x1;
/// D3D12XBOX_PAGE_TABLE_MEMORY_4MB_PAGE_COUNT_DEFAULT (d3d12_xs.h:13131) means 5 pages.
const PAGE_TABLE_PAGE_COUNT_DEFAULT: u32 = 0;
const PAGE_TABLE_PAGES_DEFAULT: u32 = 5;
const PAGE_TABLE_PAGES_MAX: u32 = 33;
const PAGE_TABLE_PAGE_BYTES: usize = 4 << 20;
/// FrameBufferPreserveMemorySizeBytes: 0 is none, 0xFFFF_FFFF the legacy default (about 10 MB),
/// and 64 MB the maximum (d3d12_xs.h:13142-13147).
const FRAME_BUFFER_PRESERVE_LEGACY_BYTES: u32 = u32::MAX;
const FRAME_BUFFER_PRESERVE_LEGACY_DEFAULT: u32 = 10 << 20;
const FRAME_BUFFER_PRESERVE_MAX: u32 = 64 << 20;

/// The graphics virtual address window: 4 GiB (GDK 261000, d3d12_xs.h:13124-13125 for the
/// lower bound), the last byte inclusive like every `[start, end)` range in the crate.
const GRAPHICS_ADDRESS_MIN: u64 = 0x8000_0000;
const GRAPHICS_ADDRESS_MIN_LEGACY: u64 = 0x4000_0000;
const GRAPHICS_ADDRESS_MAX: u64 = (crate::gpu::uma::WINDOW - 1) as u64;

/// The console's answer to a virtual-memory request: clamps the two counts, writes the valid
/// graphics address range, and returns the page-table reservation in bytes. The outputs are
/// written even when the flags are invalid (GDK 261000, d3d12_xs.h:13155-13172).
fn configured_virtual_memory(config: &mut VirtualMemoryConfig) -> Result<usize, HRESULT> {
    let legacy = config.flags & VIRTUAL_MEMORY_FLAG_LEGACY_LOWER_BOUND != 0;
    config.minimum_valid_graphics_address = if legacy { GRAPHICS_ADDRESS_MIN_LEGACY } else { GRAPHICS_ADDRESS_MIN };
    config.maximum_valid_graphics_address = GRAPHICS_ADDRESS_MAX;
    if config.flags & !VIRTUAL_MEMORY_FLAG_LEGACY_LOWER_BOUND != 0 {
        return Err(E_INVALIDARG);
    }
    let pages = config.page_table_memory_4mb_page_count;
    let pages = if pages == PAGE_TABLE_PAGE_COUNT_DEFAULT { PAGE_TABLE_PAGES_DEFAULT } else { pages.min(PAGE_TABLE_PAGES_MAX) };
    config.page_table_memory_4mb_page_count = pages;
    let preserve = config.frame_buffer_preserve_memory_size_bytes;
    config.frame_buffer_preserve_memory_size_bytes = if preserve == FRAME_BUFFER_PRESERVE_LEGACY_BYTES {
        FRAME_BUFFER_PRESERVE_LEGACY_DEFAULT
    } else {
        preserve.min(FRAME_BUFFER_PRESERVE_MAX)
    };
    Ok(pages as usize * PAGE_TABLE_PAGE_BYTES)
}

unsafe extern "system" fn D3D12ConfigureVirtualMemoryX(config: *mut VirtualMemoryConfig) -> HRESULT {
    if config.is_null() || !config.is_aligned() || !crate::util::memory_is_writable(config as usize, std::mem::size_of::<VirtualMemoryConfig>()) {
        return E_INVALIDARG;
    }
    if backend() != Backend::Real {
        return null::D3D12ConfigureVirtualMemoryX(config as *mut c_void);
    }
    let config = &mut *config;
    let bytes = match configured_virtual_memory(config) {
        Ok(bytes) => bytes,
        Err(hr) => return hr,
    };
    crate::xlog_info!(
        "D3D12.X: graphics virtual memory {:#x}-{:#x}: {} x 4 MiB page-table pages, {} bytes frame-buffer preserve",
        config.minimum_valid_graphics_address,
        config.maximum_valid_graphics_address,
        config.page_table_memory_4mb_page_count,
        config.frame_buffer_preserve_memory_size_bytes
    );
    match sparse::reserve_tile_table(bytes) {
        Ok(()) => crate::xlog_info!("D3D12.X: reserved {bytes} bytes of graphics page-table memory"),
        Err(E_NOTIMPL) => crate::xlog_info!("D3D12.X: no graphics tile table yet to size for {bytes} bytes of page-table memory"),
        Err(hr) => crate::xlog_warn!("D3D12.X: {bytes} bytes of page-table memory not reserved ({hr:#x}) - placed allocations do not depend on it"),
    }
    S_OK
}

pub unsafe extern "system" fn D3D12XboxCreateDevice(adapter: *mut c_void, params: *const c_void, riid: *const c_void, ppv: *mut *mut c_void) -> HRESULT {
    // D3D12XBOX_CREATE_DEVICE_PARAMETERS: the first word is the SDK version the title was
    // built with (the console's vtable layouts follow it)
    if !params.is_null() && crate::gpu::shader::readable(params as usize, 32) {
        let w: Vec<u32> = (0..8).map(|k| (params as *const u32).add(k).read_unaligned()).collect();
        let version = w[0];
        crate::xlog_info!(
            "D3D12XboxCreateDevice: parameters {w:x?} (Version {version:#x}: {}.{}, D3D12_SDK_VERSION is {D3D12_SDK_VERSION:#x})",
            version >> 16,
            version & 0xFFFF
        );
        if version != D3D12_SDK_VERSION && once(&SDK_VERSION_UNEXPECTED, 1) {
            crate::xlog_warn!(
                "D3D12XboxCreateDevice: the title was built for SDK version {version:#x}, not D3D12_SDK_VERSION {D3D12_SDK_VERSION:#x} – the device is still created, the layouts are detected at runtime"
            );
        }
    }
    if backend() == Backend::Real {
        return real::create_device(riid, ppv);
    }
    null::D3D12XboxCreateDevice(adapter, params, riid, ppv)
}

pub unsafe extern "system" fn D3D12GetDebugInterface(riid: *const c_void, ppv: *mut *mut c_void) -> HRESULT {
    forward!("D3D12GetDebugInterface", unsafe extern "system" fn(*const c_void, *mut *mut c_void) -> HRESULT, null::D3D12GetDebugInterface, (riid, ppv))
}

pub unsafe extern "system" fn D3D12SerializeRootSignature(d: *const c_void, v: u32, blob: *mut *mut c_void, err: *mut *mut c_void) -> HRESULT {
    forward!(
        "D3D12SerializeRootSignature",
        unsafe extern "system" fn(*const c_void, u32, *mut *mut c_void, *mut *mut c_void) -> HRESULT,
        null::D3D12SerializeRootSignature,
        (d, v, blob, err)
    )
}

pub unsafe extern "system" fn D3D12SerializeVersionedRootSignature(d: *const c_void, blob: *mut *mut c_void, err: *mut *mut c_void) -> HRESULT {
    let mut own_err: *mut c_void = std::ptr::null_mut();
    let e = if err.is_null() { &mut own_err as *mut _ } else { err };
    // console-only root signature flags (seen: 0x3000000 from XboxBvhBuilder.dll) – Windows
    // rejects unknown bits; the flags sit at +40 in every version of the desc (48 bytes)
    const PC_FLAGS: u32 = 0xFFF;
    let mut copy = [0u8; 48];
    let mut d = d;
    if !d.is_null() && *(d as *const u8).add(40).cast::<u32>() & !PC_FLAGS != 0 {
        std::ptr::copy_nonoverlapping(d as *const u8, copy.as_mut_ptr(), 48);
        let f = copy.as_mut_ptr().add(40).cast::<u32>();
        crate::xlog_info!("D3D12SerializeVersionedRootSignature: console flags {:#x} dropped", *f & !PC_FLAGS);
        *f &= PC_FLAGS;
        d = copy.as_ptr() as *const c_void;
    }
    type Serialize = unsafe extern "system" fn(*const c_void, *mut *mut c_void, *mut *mut c_void) -> HRESULT;
    let hr = match sys("D3D12SerializeVersionedRootSignature").filter(|_| backend() == Backend::Real) {
        Some(f) => std::mem::transmute::<_, Serialize>(f)(d, blob, e),
        None => null::D3D12SerializeVersionedRootSignature(d, blob, e),
    };
    if hr < 0 && !d.is_null() {
        // D3D12_VERSIONED_ROOT_SIGNATURE_DESC: version, then (1.1 / 1.2) parameters, samplers, flags
        let w = |o: usize| *(d as *const u8).add(o).cast::<u32>();
        let text = blob_text(*e);
        crate::xlog_warn!(
            "D3D12SerializeVersionedRootSignature: {hr:#x} (version {}, parameters {}, samplers {}, flags {:#x}): {text}",
            w(0),
            w(8),
            w(24),
            w(40)
        );
    }
    if err.is_null() && !own_err.is_null() {
        blob_release(own_err);
    }
    hr
}

/// text of an ID3DBlob (error messages)
unsafe fn blob_text(b: *mut c_void) -> String {
    if b.is_null() {
        return String::new();
    }
    let vt = *(b as *const *const usize);
    let ptr: unsafe extern "system" fn(*mut c_void) -> *const u8 = std::mem::transmute(*vt.add(3));
    let len: unsafe extern "system" fn(*mut c_void) -> usize = std::mem::transmute(*vt.add(4));
    String::from_utf8_lossy(std::slice::from_raw_parts(ptr(b), len(b))).trim_end_matches('\0').trim().to_string()
}

unsafe fn blob_release(b: *mut c_void) {
    let vt = *(b as *const *const usize);
    let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*vt.add(2));
    release(b);
}

pub unsafe extern "system" fn D3D12CreateRootSignatureDeserializer(d: *const c_void, l: usize, r: *const c_void, ppv: *mut *mut c_void) -> HRESULT {
    forward!(
        "D3D12CreateRootSignatureDeserializer",
        unsafe extern "system" fn(*const c_void, usize, *const c_void, *mut *mut c_void) -> HRESULT,
        null::D3D12CreateRootSignatureDeserializer,
        (d, l, r, ppv)
    )
}

pub unsafe extern "system" fn D3D12CreateVersionedRootSignatureDeserializer(d: *const c_void, l: usize, r: *const c_void, ppv: *mut *mut c_void) -> HRESULT {
    forward!(
        "D3D12CreateVersionedRootSignatureDeserializer",
        unsafe extern "system" fn(*const c_void, usize, *const c_void, *mut *mut c_void) -> HRESULT,
        null::D3D12CreateVersionedRootSignatureDeserializer,
        (d, l, r, ppv)
    )
}

pub unsafe extern "system" fn D3D12EnableExperimentalFeatures(n: u32, i: *const c_void, c: *mut c_void, s: *mut u32) -> HRESULT {
    forward!(
        "D3D12EnableExperimentalFeatures",
        unsafe extern "system" fn(u32, *const c_void, *mut c_void, *mut u32) -> HRESULT,
        null::D3D12EnableExperimentalFeatures,
        (n, i, c, s)
    )
}

pub unsafe extern "system" fn D3D12GetInterface(clsid: *const c_void, riid: *const c_void, ppv: *mut *mut c_void) -> HRESULT {
    forward!(
        "D3D12GetInterface",
        unsafe extern "system" fn(*const c_void, *const c_void, *mut *mut c_void) -> HRESULT,
        null::D3D12GetInterface,
        (clsid, riid, ppv)
    )
}

pub unsafe extern "system" fn D3D10CreateBlob(size: usize, out: *mut *mut c_void) -> HRESULT {
    null::D3D10CreateBlob(size, out)
}

pub unsafe extern "system" fn D3D12XboxSetProcessDebugFlags(_flags: u32) -> HRESULT {
    S_OK
}

mod physical_import;
mod physical_directory;

#[cfg(test)]
mod tests {
    use super::*;

    fn config(flags: u32, pages: u32, preserve: u32) -> VirtualMemoryConfig {
        VirtualMemoryConfig {
            flags,
            page_table_memory_4mb_page_count: pages,
            frame_buffer_preserve_memory_size_bytes: preserve,
            minimum_valid_graphics_address: 0,
            maximum_valid_graphics_address: 0,
        }
    }

    #[test]
    fn virtual_memory_default_configuration_is_five_pages_between_two_and_four_gib() {
        let mut c = config(0, PAGE_TABLE_PAGE_COUNT_DEFAULT, 0);
        assert_eq!(std::mem::size_of::<VirtualMemoryConfig>(), 32, "D3D12XBOX_VIRTUAL_MEMORY_CONFIGURATION");
        assert_eq!(configured_virtual_memory(&mut c), Ok(20 << 20), "5 x 4 MiB pages of page-table memory");
        assert_eq!(c.page_table_memory_4mb_page_count, 5);
        assert_eq!((c.minimum_valid_graphics_address, c.maximum_valid_graphics_address), (0x8000_0000, 0xFFFF_FFFF));
        assert_eq!(c.frame_buffer_preserve_memory_size_bytes, 0);
    }

    #[test]
    fn virtual_memory_legacy_lower_bound_starts_at_one_gib() {
        let mut c = config(VIRTUAL_MEMORY_FLAG_LEGACY_LOWER_BOUND, 0, FRAME_BUFFER_PRESERVE_LEGACY_BYTES);
        assert_eq!(configured_virtual_memory(&mut c), Ok(20 << 20));
        assert_eq!((c.minimum_valid_graphics_address, c.maximum_valid_graphics_address), (0x4000_0000, 0xFFFF_FFFF));
        assert_eq!(c.frame_buffer_preserve_memory_size_bytes, 10 << 20);
    }

    #[test]
    fn virtual_memory_counts_clamp_to_the_documented_maximum() {
        let mut c = config(0, 0xFFFF, u32::MAX - 1);
        assert_eq!(configured_virtual_memory(&mut c), Ok(132 << 20));
        assert_eq!(c.page_table_memory_4mb_page_count, 33);
        assert_eq!(c.frame_buffer_preserve_memory_size_bytes, 64 << 20);
        assert_eq!((c.minimum_valid_graphics_address, c.maximum_valid_graphics_address), (0x8000_0000, 0xFFFF_FFFF));
    }

    #[test]
    fn virtual_memory_unknown_flags_are_invalid_and_the_bounds_are_still_written() {
        let mut c = config(0x2, 4, 0);
        assert_eq!(configured_virtual_memory(&mut c), Err(E_INVALIDARG));
        assert_eq!((c.minimum_valid_graphics_address, c.maximum_valid_graphics_address), (0x8000_0000, 0xFFFF_FFFF));
    }

    #[test]
    fn virtual_memory_null_configuration_is_invalid() {
        assert_eq!(unsafe { D3D12ConfigureVirtualMemoryX(std::ptr::null_mut()) }, E_INVALIDARG);
    }
}
