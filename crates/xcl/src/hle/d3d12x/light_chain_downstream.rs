use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT;

use super::{console_heap, depth_capture::Before, depth_state, dispatch_timing, light_chain_probe, list_x, material_gate_views, present, real};

const FOG_NAME: &[u8] = b"CS_ApplyCombinedDeferred";
const COMPOSITE_PS: u64 = 0x4adcdc125462510a;
static DISCOVERED_FOG: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());

fn discovery() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| light_chain_probe::enabled() && std::env::var("XCL_GTA6_HDR_DISCOVERY").is_ok_and(|v| v.trim() == "1"))
}

fn exact_fog_name(shader: &[u8]) -> bool {
    shader.split(|b| !b.is_ascii_alphanumeric() && *b != b'_').any(|word| {
        word == FOG_NAME
            || word
                .strip_prefix(FOG_NAME)
                .and_then(|s| s.strip_prefix(b"_"))
                .is_some_and(|s| s.len() == 8 && s.iter().all(u8::is_ascii_hexdigit))
    })
}

pub(super) fn discover_fog_shader(shader: &[u8]) -> bool {
    discovery() && exact_fog_name(shader)
}

pub(super) fn note_fog_discovery(hash: u64) {
    let mut hashes = DISCOVERED_FOG.lock().unwrap();
    if hashes.len() < 16 && hashes.insert(hash) {
        crate::xlog_info!("light chain discovery: CS_ApplyCombinedDeferred guest_fnv64={hash:016x}");
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Selection {
    shader: u64,
    reg: usize,
    offset: u32,
}

impl Selection {
    fn parse(value: &str) -> Option<Self> {
        let (hash, slot) = value.trim().split_once('=')?;
        let hash = hash.strip_prefix("0x").unwrap_or(hash);
        if hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let shader = u64::from_str_radix(hash, 16).ok()?;
        let (reg, offset) = slot.strip_prefix('s')?.split_once("+0x")?;
        let reg = reg.parse().ok()?;
        let offset = u32::from_str_radix(offset, 16).ok()?;
        (shader != 0 && reg < 32 && offset % console_heap::SLOT == 0).then_some(Self { shader, reg, offset })
    }
}

fn selections() -> &'static [Option<Selection>; 2] {
    static CONFIG: OnceLock<[Option<Selection>; 2]> = OnceLock::new();
    CONFIG.get_or_init(|| {
        if !light_chain_probe::enabled() || discovery() {
            return [None; 2];
        }
        ["XCL_GTA6_FOG_HDR", "XCL_GTA6_COMPOSITE_HDR"].map(|name| {
            let value = std::env::var(name).ok().as_deref().and_then(Selection::parse);
            if let Some(s) = value {
                crate::xlog_info!("light chain downstream: {name}={:016x}=s{}+{:#x}", s.shader, s.reg, s.offset);
            } else {
                crate::xlog_info!("light chain downstream: missing/invalid {name} (expected 16-digit guest FNV64=sN+0xOFFSET); stage disabled");
            }
            value
        })
    })
}

pub(super) fn fog_shader() -> Option<u64> {
    selections()[0].map(|s| s.shader)
}

pub(super) fn composite_shader() -> Option<u64> {
    if discovery() {
        Some(COMPOSITE_PS)
    } else {
        selections()[1].map(|s| s.shader)
    }
}

pub(super) fn fog_metadata_enabled() -> bool {
    discovery() || fog_shader().is_some()
}

#[derive(Clone, Copy)]
enum Role {
    Fog,
    Composite,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Self::Fog => "fog",
            Self::Composite => "composite",
        }
    }

    fn matches(self, pso: usize) -> Option<Selection> {
        let selection = selections()[self as usize]?;
        let shader = match self {
            Self::Fog => dispatch_timing::profile_shader(pso),
            Self::Composite => real::draw_gate_shaders(pso).map(|s| s[1]),
        };
        (shader == Some(selection.shader)).then_some(selection)
    }

    fn discovery_shader(self, pso: usize) -> Option<u64> {
        if !discovery() {
            return None;
        }
        match self {
            Self::Fog => dispatch_timing::profile_shader(pso).filter(|hash| DISCOVERED_FOG.lock().unwrap().contains(hash)),
            Self::Composite => real::draw_gate_shaders(pso).map(|s| s[1]).filter(|&hash| hash == COMPOSITE_PS),
        }
    }
}

unsafe fn discover(list: &ID3D12GraphicsCommandList, pso: usize, io: &[u32], role: Role) {
    let Some(hash) = role.discovery_shader(pso) else {
        return;
    };
    static SEEN: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
    let n = SEEN[role as usize].fetch_add(1, Ordering::Relaxed) + 1;
    if !matches!(n, 1 | 2 | 8 | 32 | 128 | 512) {
        return;
    }
    let (frame, epoch) = present::counters();
    let list = list.as_raw() as usize;
    crate::xlog_info!(
        "light chain discovery: role={} shader={hash:016x} pso={pso:#x} frame={frame} epoch={epoch} list={list:#x}; metadata only",
        role.name()
    );
    let mut matches = 0;
    for (reg, &base) in io.iter().take(32).enumerate().filter(|(_, b)| **b != 0) {
        for slot in 0..64 {
            let offset = slot * console_heap::SLOT;
            let Some((at, words, key)) = console_heap::material_input(base, offset) else {
                break;
            };
            let Some(key) = key else { continue };
            let Some(view) = material_gate_views::exact_view(key, &words, |_, _, _| true) else {
                continue;
            };
            let raw = view.resource.as_raw() as usize;
            let desc = view.resource.GetDesc();
            let index = words[0];
            let uav = console_heap::native_uav_details_at(at, index).filter(|u| u.resource == raw);
            if !matches!(view.view_format, 10 | 26 | 67)
                || desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
                || matches!(role, Role::Fog) && uav.is_none()
            {
                continue;
            }
            let (mip, slice, plane) = (view.mip, view.slice, view.plane);
            let mode = match view.requested {
                material_gate_views::GuestView::Srv(f) => ("srv", f),
                material_gate_views::GuestView::Uav(f) => ("uav", f),
            };
            crate::xlog_info!(
                "light chain discovery: candidate s{reg}+{offset:#x} slot={at:#x}/{index} resource={raw:#x} requested={mode:?} view_format={} resource_format={} dimensions={}x{} mip={mip} slice={slice} plane={plane} native_uav={}",
                view.view_format, desc.Format.0, desc.Width, desc.Height, uav.is_some()
            );
            matches += 1;
            if matches == 64 {
                break;
            }
        }
        if matches == 64 {
            break;
        }
    }
    crate::xlog_info!("light chain discovery: {matches} candidate views; verify the exact operand in translated shader before selecting one");
}

fn gap(role: Role, context: &str, reason: &str) {
    static GAPS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
    let n = GAPS[role as usize].fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 8 || n.is_power_of_two() {
        crate::xlog_info!("light chain downstream: stage={} gap={reason} {context} occurrences={n}", role.name());
    }
}

pub(super) struct Snapshot {
    resource: ID3D12Resource,
    state: depth_state::State,
    before: Before,
    list: usize,
    epoch: u64,
    subresource: u32,
    mip: u32,
    slice: u32,
    plane: u32,
    context: String,
}

fn compatible_state(state: depth_state::State, role: Role) -> Option<Before> {
    match state {
        depth_state::State::Legacy(state)
            if match role {
                Role::Fog => state == D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                Role::Composite => {
                    state.contains(D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE) && D3D12_RESOURCE_STATE_GENERIC_READ.contains(state)
                }
            } =>
        {
            Some(state.into())
        }
        depth_state::State::Enhanced { layout, access, sync }
            if match role {
                Role::Fog => {
                    matches!(
                        layout,
                        D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS
                            | D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_UNORDERED_ACCESS
                            | D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_UNORDERED_ACCESS
                    ) && access == D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
                }
                Role::Composite => {
                    matches!(
                        layout,
                        D3D12_BARRIER_LAYOUT_SHADER_RESOURCE
                            | D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_SHADER_RESOURCE
                            | D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ
                            | D3D12_BARRIER_LAYOUT_GENERIC_READ
                    ) && access.contains(D3D12_BARRIER_ACCESS_SHADER_RESOURCE)
                        && (D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_COPY_SOURCE).contains(access)
                }
            } =>
        {
            Some(Before::Enhanced { layout: layout.0, access: access.0 as u32, sync: sync.0 as u32 })
        }
        _ => None,
    }
}

unsafe fn prepare(list: &ID3D12GraphicsCommandList, pso: usize, io: &[u32], role: Role) -> Option<Snapshot> {
    let s = role.matches(pso)?;
    if !light_chain_probe::armed() {
        return None;
    }
    let (frame, epoch) = present::counters();
    let list = list.as_raw() as usize;
    let context =
        format!("frame={frame} epoch={epoch} list={list:#x} pso={pso:#x} shader={:016x} selector=s{}+{:#x}", s.shader, s.reg, s.offset);
    let resolve = || {
        use material_gate_views::GuestView;
        if !list_x::depth_copy_unpredicated(list) {
            return Err("command list has predication or unknown recording state");
        }
        let list_type = list_x::tracked_list_type(list as *mut _);
        if !(list_type == Some(D3D12_COMMAND_LIST_TYPE_DIRECT)
            || matches!(role, Role::Fog) && list_type == Some(D3D12_COMMAND_LIST_TYPE_COMPUTE))
        {
            return Err("unsupported command list type");
        }
        let base = io.get(s.reg).copied().filter(|&base| base != 0).ok_or("unset SGPR")?;
        let (at, words, key) =
            console_heap::material_input(base, s.offset).ok_or("selector is not in a live aligned texture descriptor table")?;
        let index = words[0];
        let view = material_gate_views::exact_view(key.ok_or("native descriptor provenance unavailable")?, &words, |_, _, _| true)
            .ok_or("native view is unresolved, stale, or not a single subresource")?;
        let format = DXGI_FORMAT_R16G16B16A16_FLOAT.0;
        let resource = view.resource.as_raw() as usize;
        let desc = view.resource.GetDesc();
        if view.view_format != format
            || desc.Format.0 != format
            || desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
            || desc.SampleDesc.Count != 1
            || view.plane != 0
            || view.mip >= u32::from(desc.MipLevels)
            || view.slice >= u32::from(desc.DepthOrArraySize)
        {
            return Err("native view is not a supported single-sample RGBA16F subresource");
        }
        match (role, view.requested) {
            (Role::Fog, GuestView::Uav(f)) if f == format => {
                let uav = console_heap::native_uav_details_at(at, index).ok_or("no native UAV at this descriptor")?;
                if uav.resource != resource || uav.view != (format, D3D12_UAV_DIMENSION_TEXTURE2D.0) {
                    return Err("native UAV does not match the exact companion view");
                }
            }
            (Role::Composite, GuestView::Srv(f) | GuestView::Uav(f)) if f == format => {}
            _ => return Err("native view kind does not match this shader operand"),
        }
        let subresource = view.mip + view.slice * u32::from(desc.MipLevels);
        let state = depth_state::proven(list, resource, subresource).ok_or("native subresource state not proven on this recording")?;
        let before = compatible_state(state, role).ok_or("proven native state does not match shader access")?;
        static EVENTS: AtomicU64 = AtomicU64::new(1);
        let event = EVENTS.fetch_add(1, Ordering::Relaxed);
        let title = real::title_address(resource).or_else(|| super::title_textures::address(resource));
        let (mip, slice, plane) = (view.mip, view.slice, view.plane);
        Ok(Snapshot {
            resource: view.resource, state, before, list, epoch, subresource, mip, slice, plane,
            context: format!("{context} event={event} descriptor={at:#x}/{index} resource={resource:#x} title={title:x?} mip={mip} slice={slice} plane={plane} subresource={subresource} state={state:?}"),
        })
    };
    match resolve() {
        Ok(snapshot) => Some(snapshot),
        Err(reason) => {
            gap(role, &context, reason);
            None
        }
    }
}

impl Snapshot {
    fn on_same_state(&self, list: &ID3D12GraphicsCommandList) -> bool {
        list.as_raw() as usize == self.list
            && present::counters().1 == self.epoch
            && depth_state::proven(self.list, self.resource.as_raw() as usize, self.subresource) == Some(self.state)
    }

    unsafe fn record(&self, list: &ID3D12GraphicsCommandList, stage: &'static str) -> Result<(), String> {
        light_chain_probe::record(list, &self.resource, self.mip, self.slice, self.plane, self.before, stage, self.context.clone())
    }
}

pub(super) unsafe fn prepare_fog(list: &ID3D12GraphicsCommandList, pso: usize, io: &[u32]) -> Option<Snapshot> {
    discover(list, pso, io, Role::Fog);
    prepare(list, pso, io, Role::Fog)
}

pub(super) unsafe fn before_fog(list: &ID3D12GraphicsCommandList, mut snapshot: Snapshot, grid: [u32; 3]) -> Option<Snapshot> {
    if grid.contains(&0) || !snapshot.on_same_state(list) {
        gap(Role::Fog, &snapshot.context, "empty dispatch or list, epoch or proven state changed before capture");
        return None;
    }
    snapshot.context.push_str(&format!(" grid={grid:?}"));
    if let Err(e) = snapshot.record(list, "scene-hdr-pre-fog") {
        gap(Role::Fog, &snapshot.context, &format!("pre-fog capture refused: {e}"));
        return None;
    }
    Some(snapshot)
}

pub(super) unsafe fn after_fog(list: &ID3D12GraphicsCommandList, snapshot: Snapshot) {
    if !snapshot.on_same_state(list) {
        return gap(Role::Fog, &snapshot.context, "list, title epoch, or proven native state changed across dispatch");
    }
    if let Err(e) = snapshot.record(list, "scene-hdr-post-fog") {
        gap(Role::Fog, &snapshot.context, &format!("post-fog capture refused: {e}"));
    }
}

pub(super) unsafe fn composite_input(list: &ID3D12GraphicsCommandList, pso: usize, io: &[u32]) {
    discover(list, pso, io, Role::Composite);
    if let Some(snapshot) = prepare(list, pso, io, Role::Composite) {
        if let Err(e) = snapshot.record(list, "composite-hdr-input") {
            gap(Role::Composite, &snapshot.context, &e);
        }
    }
}

pub(super) fn unsupported_indirect(list: usize, pso: usize, compute: bool) {
    let role = if compute { Role::Fog } else { Role::Composite };
    if let Some(shader) = role.matches(pso).map(|s| s.shader).or_else(|| role.discovery_shader(pso)) {
        let (frame, epoch) = present::counters();
        gap(
            role,
            &format!("frame={frame} epoch={epoch} list={list:#x} shader={:016x}", shader),
            "selected shader on ExecuteIndirect; effective rows and execution not captured",
        );
    }
}

#[cfg(test)]
#[test]
fn fog_discovery_does_not_include_other_apply_programs() {
    assert!(exact_fog_name(b"\0CS_ApplyCombinedDeferred_abcd1234\0"));
    assert!(exact_fog_name(b"\0CS_ApplyCombinedDeferred\0"));
    assert!(!exact_fog_name(b"\0CS_ApplyCombinedDeferredAddFogMod\0"));
    assert!(!exact_fog_name(b"\0CS_ApplyCombinedDeferred_fallback\0"));
}

#[cfg(test)]
#[test]
fn downstream_capture_refuses_unproven_promotion_and_wrong_access() {
    use depth_state::State::Legacy;
    assert!(compatible_state(Legacy(D3D12_RESOURCE_STATE_COMMON), Role::Fog).is_none());
    assert!(compatible_state(Legacy(D3D12_RESOURCE_STATE_UNORDERED_ACCESS), Role::Fog).is_some());
    assert!(compatible_state(Legacy(D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE), Role::Composite).is_none());
    assert!(compatible_state(
        Legacy(D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE),
        Role::Composite
    )
    .is_some());
}
#[cfg(test)]
#[test]
fn exact_selector_rejects_partial_hashes_and_unaligned_offsets() {
    assert_eq!(Selection::parse("4adcdc125462510a=s6+0x20"), Some(Selection { shader: 0x4adcdc125462510a, reg: 6, offset: 32 }));
    for bad in [
        "4adcdc12=s6+0x20",
        "+adcdc125462510a=s6+0x20",
        "0000000000000000=s6+0x20",
        "4adcdc125462510a=s32+0x20",
        "4adcdc125462510a=s6+0x10",
        "4adcdc125462510a=s6+0x20,s8+0x20",
    ] {
        assert_eq!(Selection::parse(bad), None, "{bad}");
    }
}
