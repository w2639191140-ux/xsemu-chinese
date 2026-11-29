//! What the title's acceleration-structure calls actually ask for (`XCL_RT_CENSUS`, on unless it
//! is 0).
//!
//! A title whose world is lit by rays draws a world with no rays in it when nothing fills an
//! acceleration structure: its traversal runs (the translator carries `image_bvh(64)_intersect_ray`
//! through), and the structure it walks holds no nodes. The console's builder is a shipped GDK
//! component (XboxBvhBuilder.dll at run time: LBVH plus treelet reconstruction; GDK 261000,
//! rt-bvhbuilders.md), so modelling it starts with knowing what this title asks for: levels,
//! flags, descriptor layouts, geometry formats, instance flags, and the BVH descriptors the
//! emulator writes for ray-tracing SRVs. This module is that knowledge, read from the descriptor
//! structs the calls are given and from nothing else: it builds nothing and changes no call.
//!
//! One line per distinct shape rather than per call: the build (level, flags, descriptor count
//! and layout, the array it names, destination, source and scratch, the postbuild queries it
//! asks for), every geometry of a bottom-level build (formats, counts and addresses), the
//! instance flags of top-level builds as a histogram, and every BVH SRV descriptor
//! (`gpu::desc::bvh_words`). 48 shapes of each kind carry their text, the rest are counted, and
//! every 64th build logs a summary with the totals.
//!
//! The console's `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE` is the PC's: 0 top level, 1 bottom
//! level (GDK 261000, d3d12_xs.h). Two values it adds are named here so a title that uses them is
//! not reported as unknown: the dehydrate build flag (`0x40000000`, the offline/compressed form)
//! and the offline-statistics postbuild query (`0x10`).
//!
//! A read that cannot be made (a descriptor array the title never committed, or one that runs
//! past what it committed) is logged once per build and counted, never faulted on.

use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

/// A top-level build (GDK 261000, d3d12_xs.h): instances, each naming a bottom level by address.
pub(crate) const TOP_LEVEL: i32 = 0;
/// A bottom-level build (GDK 261000, d3d12_xs.h): geometries, which the console's builder turns
/// into triangle and box nodes.
pub(crate) const BOTTOM_LEVEL: i32 = 1;

/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE` (d3d12.h).
pub(crate) const BUILD_ALLOW_UPDATE: u32 = 0x1;
/// `…_ALLOW_COMPACTION`: the build is asked for a compacted copy afterwards.
pub(crate) const BUILD_ALLOW_COMPACTION: u32 = 0x2;
/// `…_PREFER_FAST_TRACE`: spend build time to make traversal cheaper.
pub(crate) const BUILD_PREFER_FAST_TRACE: u32 = 0x4;
/// `…_PREFER_FAST_BUILD`.
pub(crate) const BUILD_PREFER_FAST_BUILD: u32 = 0x8;
/// `…_MINIMIZE_MEMORY`.
pub(crate) const BUILD_MINIMIZE_MEMORY: u32 = 0x10;
/// `…_PERFORM_UPDATE`: refit the structure the source address names.
pub(crate) const BUILD_PERFORM_UPDATE: u32 = 0x20;
/// The console's own `D3D12XBOX_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_DEHYDRATE` (GDK
/// 261000, d3d12_xs.h): the offline/compressed form of a structure, which the title rehydrates
/// before it traverses it.
pub(crate) const BUILD_DEHYDRATE: u32 = 0x4000_0000;

/// `D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE` (d3d12.h): no any-hit shader on this geometry.
pub(crate) const GEOMETRY_OPAQUE: u32 = 0x1;
/// `…_NO_DUPLICATE_ANYHIT_INVOCATION`.
pub(crate) const GEOMETRY_NO_DUPLICATE_ANYHIT: u32 = 0x2;

/// `D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES` (d3d12.h): an index buffer, a vertex buffer and an
/// optional 3×4 transform.
pub(crate) const GEOMETRY_TRIANGLES: i32 = 0;
/// `…_PROCEDURAL_PRIMITIVE_AABBS`: boxes the title's any-hit shader interprets itself.
pub(crate) const GEOMETRY_AABBS: i32 = 1;

/// `D3D12_ELEMENTS_LAYOUT_ARRAY`: the descriptors at the address, back to back.
pub(crate) const LAYOUT_ARRAY: i32 = 0;
/// `D3D12_ELEMENTS_LAYOUT_ARRAY_OF_POINTERS`: an array of addresses of the descriptors.
pub(crate) const LAYOUT_POINTERS: i32 = 1;

/// `D3D12_RAYTRACING_INSTANCE_FLAG_TRIANGLE_CULL_DISABLE` (d3d12_xs.h).
pub(crate) const INSTANCE_CULL_DISABLE: u32 = 0x1;
/// `…_TRIANGLE_FRONT_COUNTERCLOCKWISE`.
pub(crate) const INSTANCE_FRONT_COUNTERCLOCKWISE: u32 = 0x2;
/// `…_FORCE_OPAQUE`.
pub(crate) const INSTANCE_FORCE_OPAQUE: u32 = 0x4;
/// `…_FORCE_NON_OPAQUE`.
pub(crate) const INSTANCE_FORCE_NON_OPAQUE: u32 = 0x8;
/// The console's two-bit TAPU field in the instance flags (GDK 261000, d3d12_xs.h; the builders
/// document its meaning, rt-bvhbuilders.md): the builder pulls the first `0x40` or the second
/// `0xC0` level of the bottom-level hierarchy up into the top level, so a TAPU'd instance is one
/// instance per pulled-up subtree rather than one flag byte. `0x80` is the reserved middle value.
pub(crate) const INSTANCE_TAPU: u32 = 0xC0;
/// TAPU4: the first level pulled up.
pub(crate) const INSTANCE_TAPU4: u32 = 0x40;
/// TAPU16: the second level pulled up.
pub(crate) const INSTANCE_TAPU16: u32 = 0xC0;
/// The reserved middle value of the TAPU field (mask `0xC0`, neither TAPU4 nor TAPU16).
pub(crate) const INSTANCE_TAPU_RESERVED: u32 = 0x80;

/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE` (d3d12.h): where a
/// compacted copy's size goes.
pub(crate) const POSTBUILD_COMPACTED_SIZE: i32 = 0;
/// `…_TOOLS_VISUALIZATION`.
pub(crate) const POSTBUILD_TOOLS_VISUALIZATION: i32 = 1;
/// `…_SERIALIZATION`: the serialized size and how many bottom-level addresses it holds.
pub(crate) const POSTBUILD_SERIALIZATION: i32 = 2;
/// `…_CURRENT_SIZE`.
pub(crate) const POSTBUILD_CURRENT_SIZE: i32 = 3;
/// The console's own `D3D12XBOX_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_OFFLINE_STATISTICS`
/// (GDK 261000, d3d12_xs.h): the statistics the offline builder reports about a structure.
pub(crate) const POSTBUILD_OFFLINE_STATISTICS: i32 = 0x10;

/// Bytes of one `D3D12_RAYTRACING_GEOMETRY_DESC`: type and flags, then the triangle or AABB
/// record (d3d12.h; the fields are pinned against the PC struct in the tests).
pub(crate) const GEOMETRY_DESC_BYTES: usize = 56;
/// Bytes of one `D3D12_RAYTRACING_INSTANCE_DESC` (d3d12.h): object-to-world 3×4, the id and mask
/// word, the contribution and flags word, the bottom-level address.
pub(crate) const INSTANCE_DESC_BYTES: usize = 64;

/// Nothing larger than this is read out of the title's memory in one call: an array past it is a
/// wrong pointer far more often than a real descriptor array.
const MAX_READ: usize = 64 << 20;
/// Instances whose descriptors a census reads per top-level build (the histogram only needs a
/// sample; the builder asks for all of them).
pub(crate) const SAMPLE_INSTANCES: u32 = 4096;
/// Geometries read per bottom-level build.
pub(crate) const MAX_GEOMETRIES: u32 = 1024;
/// Shapes whose text is logged per kind, and shapes remembered (so a repeat is not counted twice).
const SHAPE_CAP: u64 = 48;
const SHAPE_KEEP: usize = 4096;

static ON: AtomicBool = AtomicBool::new(false);
static READY: OnceLock<()> = OnceLock::new();

/// Whether the census logs (false only with `XCL_RT_CENSUS=0`).
pub(crate) fn on() -> bool {
    READY.get_or_init(|| {
        let on = std::env::var("XCL_RT_CENSUS").map_or(true, |v| v.trim() != "0");
        ON.store(on, Ordering::Relaxed);
        if on {
            crate::xlog_info!(
                "D3D12.X: rt census on (XCL_RT_CENSUS=0 turns it off): every distinct shape of acceleration-structure build, geometry, instance-flag set and BVH SRV descriptor is logged once (48 of each), with a summary every 64 builds"
            );
        }
    });
    ON.load(Ordering::Relaxed)
}

// ---------------------------------------------------------------------------------------
// what a build names
// ---------------------------------------------------------------------------------------

/// One geometry of a bottom-level build, as the title's `D3D12_RAYTRACING_GEOMETRY_DESC` says.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Geometry {
    /// `D3D12_RAYTRACING_GEOMETRY_TYPE`: 0 triangles, 1 procedural AABBs.
    pub ty: i32,
    pub flags: u32,
    /// `Transform3x4`: a console address, or 0 for none (`D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC`).
    pub transform: u64,
    pub index_format: u32,
    pub vertex_format: u32,
    pub index_count: u32,
    pub vertex_count: u32,
    pub index_buffer: u64,
    pub vertex_buffer: u64,
    /// `VertexBuffer.StrideInBytes`.
    pub stride: u64,
    pub aabb_count: u64,
    pub aabb_address: u64,
    /// `AABBs.StrideInBytes`.
    pub aabb_stride: u64,
}

/// One `D3D12_RAYTRACING_INSTANCE_DESC` as the title wrote it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct InstanceDesc {
    /// object to world, row-major 3×4
    pub transform: [[f32; 4]; 3],
    pub id: u32,
    pub mask: u8,
    pub contribution: u32,
    pub flags: u8,
    /// the bottom-level structure, a console address
    pub address: u64,
}

/// A build, with the descriptors it names read out of the title's memory.
#[derive(Debug, Default)]
pub(crate) struct Build {
    /// the type as the title gave it: 1 top level, 2 bottom level (`TOP_LEVEL`, `BOTTOM_LEVEL`)
    pub level: i32,
    pub flags: u32,
    pub num_descs: u32,
    pub layout: i32,
    /// the array the call names: instance descriptors, or geometry descriptors
    pub descs: u64,
    pub dest: u64,
    pub source: u64,
    pub scratch: u64,
    /// the postbuild queries the call asked for, as `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_TYPE` values
    pub infos: Vec<i32>,
    pub geometries: Vec<Geometry>,
    pub instances: Vec<InstanceDesc>,
    /// what could not be read: why, and how many descriptors it left out
    pub unread: Option<(&'static str, u32)>,
}

impl Geometry {
    /// One `D3D12_RAYTRACING_GEOMETRY_DESC`: the triangle and AABB records share their bytes, so
    /// only the one the type names is kept.
    fn parse(b: &[u8]) -> Geometry {
        let u32_at = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        let u64_at = |at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
        let ty = u32_at(0) as i32;
        let (triangles, aabbs) = (ty == GEOMETRY_TRIANGLES, ty == GEOMETRY_AABBS);
        Geometry {
            ty,
            flags: u32_at(4),
            transform: if triangles { u64_at(8) } else { 0 },
            index_format: if triangles { u32_at(16) } else { 0 },
            vertex_format: if triangles { u32_at(20) } else { 0 },
            index_count: if triangles { u32_at(24) } else { 0 },
            vertex_count: if triangles { u32_at(28) } else { 0 },
            index_buffer: if triangles { u64_at(32) } else { 0 },
            vertex_buffer: if triangles { u64_at(40) } else { 0 },
            stride: if triangles { u64_at(48) } else { 0 },
            aabb_count: if aabbs { u64_at(8) } else { 0 },
            aabb_address: if aabbs { u64_at(16) } else { 0 },
            aabb_stride: if aabbs { u64_at(24) } else { 0 },
        }
    }
}

impl InstanceDesc {
    fn parse(b: &[u8]) -> InstanceDesc {
        let mut transform = [[0f32; 4]; 3];
        for (r, row) in transform.iter_mut().enumerate() {
            for (c, v) in row.iter_mut().enumerate() {
                *v = f32::from_le_bytes(b[16 * r + 4 * c..16 * r + 4 * c + 4].try_into().unwrap());
            }
        }
        let word = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        InstanceDesc {
            transform,
            id: word(48) & 0xFF_FFFF,
            mask: (word(48) >> 24) as u8,
            contribution: word(52) & 0xFF_FFFF,
            flags: (word(52) >> 24) as u8,
            address: u64::from_le_bytes(b[56..64].try_into().unwrap()),
        }
    }
}

// ---------------------------------------------------------------------------------------
// title memory
// ---------------------------------------------------------------------------------------

/// Title memory as the census and the builder read it: the bytes at a console address, or `None`
/// when the title's memory does not hold them (a bad pointer is a logged skip, never a fault).
pub(crate) trait Memory {
    fn read(&self, address: u64, len: usize) -> Option<&[u8]>;
}

/// The title's memory as this process sees it: unified memory at the console address itself
/// (which is where translated shaders read it), and the title's own committed memory otherwise.
pub(crate) struct Title;

impl Memory for Title {
    fn read(&self, address: u64, len: usize) -> Option<&[u8]> {
        read_title(address, len)
    }
}

/// `len` bytes of title memory at `address` when they are readable: unified memory first, then
/// the title's committed memory (a descriptor array in a private allocation), through
/// `shader::readable`. A pointer the title never committed, or one that runs past what it
/// committed, is `None`.
fn read_title(address: u64, len: usize) -> Option<&'static [u8]> {
    if address == 0 || len == 0 || len > MAX_READ {
        return None;
    }
    let p = address as usize;
    if !crate::gpu::shader::readable(p, len) {
        return None;
    }
    Some(unsafe { std::slice::from_raw_parts(p as *const u8, len) })
}

/// `n` geometries at `descs` in `layout` (56 bytes each: back to back, or an array of addresses of
/// them): the first `cap` of them, and what could not be read.
pub(crate) fn read_geometries(descs: u64, n: u32, layout: i32, mem: &dyn Memory, cap: u32) -> (Vec<Geometry>, Option<(&'static str, u32)>) {
    let want = n.min(cap);
    if layout == LAYOUT_POINTERS {
        let Some(ptrs) = mem.read(descs, want as usize * 8) else {
            return (Vec::new(), Some(("the geometry descriptor pointers are not readable", n)));
        };
        let mut out = Vec::with_capacity(want as usize);
        let (mut lost, mut why) = (n - want, (n > want).then_some("the geometry array is larger than this read"));
        for chunk in ptrs.chunks_exact(8) {
            let at = u64::from_le_bytes(chunk.try_into().unwrap());
            match mem.read(at, GEOMETRY_DESC_BYTES) {
                Some(b) => out.push(Geometry::parse(b)),
                None => {
                    lost += 1;
                    why = why.or(Some("a geometry descriptor is not readable"));
                }
            }
        }
        return (out, why.map(|w| (w, lost)));
    }
    if layout != LAYOUT_ARRAY {
        return (Vec::new(), Some(("the geometry layout is not one d3d12.h names", n)));
    }
    let Some(bytes) = mem.read(descs, want as usize * GEOMETRY_DESC_BYTES) else {
        return (Vec::new(), Some(("the geometry descriptors are not readable", n)));
    };
    let out = bytes.chunks_exact(GEOMETRY_DESC_BYTES).map(Geometry::parse).collect();
    (out, (n > want).then_some(("the geometry array is larger than this read", n - want)))
}

/// `n` instance descriptors at `descs` in `layout` (`LAYOUT_ARRAY`, or an array of addresses):
/// the first `cap` of them, and what could not be read.
pub(crate) fn read_instances(descs: u64, n: u32, layout: i32, mem: &dyn Memory, cap: u32) -> (Vec<InstanceDesc>, Option<(&'static str, u32)>) {
    let want = n.min(cap);
    let mut out = Vec::with_capacity(want as usize);
    let mut lost = n - want;
    let mut why = (n > want).then_some("the instance array is larger than this read");
    match layout {
        LAYOUT_ARRAY => {
            let Some(bytes) = mem.read(descs, want as usize * INSTANCE_DESC_BYTES) else {
                return (Vec::new(), Some(("the instance descriptors are not readable", n)));
            };
            out.extend(bytes.chunks_exact(INSTANCE_DESC_BYTES).map(InstanceDesc::parse));
        }
        LAYOUT_POINTERS => {
            let Some(ptrs) = mem.read(descs, want as usize * 8) else {
                return (Vec::new(), Some(("the instance descriptor pointers are not readable", n)));
            };
            for chunk in ptrs.chunks_exact(8) {
                let at = u64::from_le_bytes(chunk.try_into().unwrap());
                match mem.read(at, INSTANCE_DESC_BYTES) {
                    Some(b) => out.push(InstanceDesc::parse(b)),
                    None => {
                        lost += 1;
                        why = why.or(Some("an instance descriptor is not readable"));
                    }
                }
            }
        }
        _ => return (Vec::new(), Some(("the instance layout is not one d3d12.h names", n))),
    }
    (out, why.map(|w| (w, lost)))
}

/// The build `desc` describes, with the geometry or instance descriptors it names read from `mem`
/// (`infos`: the postbuild query types the call passed).
pub(crate) fn read_build(desc: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC, infos: &[i32], mem: &dyn Memory) -> Build {
    let inputs = &desc.Inputs;
    let mut b = Build {
        level: inputs.Type.0,
        flags: inputs.Flags.0 as u32,
        num_descs: inputs.NumDescs,
        layout: inputs.DescsLayout.0,
        dest: desc.DestAccelerationStructureData,
        source: desc.SourceAccelerationStructureData,
        scratch: desc.ScratchAccelerationStructureData,
        infos: infos.to_vec(),
        ..Default::default()
    };
    match b.level {
        TOP_LEVEL => {
            b.descs = unsafe { inputs.Anonymous.InstanceDescs };
            let (instances, unread) = read_instances(b.descs, b.num_descs, b.layout, mem, SAMPLE_INSTANCES);
            b.instances = instances;
            b.unread = unread;
        }
        BOTTOM_LEVEL => {
            b.descs = unsafe { inputs.Anonymous.pGeometryDescs } as u64;
            let (geometries, unread) = read_geometries(b.descs, b.num_descs, b.layout, mem, MAX_GEOMETRIES);
            b.geometries = geometries;
            b.unread = unread;
        }
        _ => {}
    }
    b
}

// ---------------------------------------------------------------------------------------
// the lines
// ---------------------------------------------------------------------------------------

fn build_flags(flags: u32) -> String {
    let names: Vec<&str> = [
        (BUILD_ALLOW_UPDATE, "allow-update"),
        (BUILD_ALLOW_COMPACTION, "allow-compaction"),
        (BUILD_PREFER_FAST_TRACE, "prefer-fast-trace"),
        (BUILD_PREFER_FAST_BUILD, "prefer-fast-build"),
        (BUILD_MINIMIZE_MEMORY, "minimize-memory"),
        (BUILD_PERFORM_UPDATE, "perform-update"),
        (BUILD_DEHYDRATE, "dehydrate"),
    ]
    .iter()
    .filter(|(bit, _)| flags & bit != 0)
    .map(|(_, name)| *name)
    .collect();
    if names.is_empty() {
        format!("{flags:#x}")
    } else {
        format!("{flags:#x} ({})", names.join("|"))
    }
}

fn geometry_flags(flags: u32) -> String {
    let names: Vec<&str> = [(GEOMETRY_OPAQUE, "opaque"), (GEOMETRY_NO_DUPLICATE_ANYHIT, "no-duplicate-anyhit")].iter().filter(|(bit, _)| flags & bit != 0).map(|(_, name)| *name).collect();
    if names.is_empty() {
        format!("{flags:#x}")
    } else {
        format!("{flags:#x} ({})", names.join("|"))
    }
}

fn postbuild_name(ty: i32) -> String {
    match ty {
        POSTBUILD_COMPACTED_SIZE => "compacted-size".into(),
        POSTBUILD_TOOLS_VISUALIZATION => "tools-visualization".into(),
        POSTBUILD_SERIALIZATION => "serialization".into(),
        POSTBUILD_CURRENT_SIZE => "current-size".into(),
        POSTBUILD_OFFLINE_STATISTICS => "offline-statistics".into(),
        other => format!("type {other}"),
    }
}

fn format_name(format: u32) -> String {
    match format {
        6 => "R32G32B32_FLOAT".into(),
        42 => "R32_UINT".into(),
        57 => "R16_UINT".into(),
        other => format!("format {other}"),
    }
}

fn layout_name(layout: i32) -> &'static str {
    match layout {
        LAYOUT_ARRAY => "array",
        LAYOUT_POINTERS => "array of pointers",
        _ => "an unknown layout",
    }
}

/// What one build asks for, as one line.
pub(crate) fn build_line(b: &Build) -> String {
    let level = match b.level {
        TOP_LEVEL => "top-level".to_string(),
        BOTTOM_LEVEL => "bottom-level".to_string(),
        other => format!("type {other}"),
    };
    let descs = match b.level {
        TOP_LEVEL => format!("{} instance descs at {:#x} ({})", b.num_descs, b.descs, layout_name(b.layout)),
        BOTTOM_LEVEL => format!("{} geometries at {:#x}", b.num_descs, b.descs),
        _ => format!("{} descs at {:#x} ({})", b.num_descs, b.descs, layout_name(b.layout)),
    };
    let mut line = format!("D3D12.X: rt census: {level} build: flags {}, {descs}, dest {:#x}, scratch {:#x}", build_flags(b.flags), b.dest, b.scratch);
    if b.source != 0 {
        line.push_str(&format!(", source {:#x}", b.source));
    }
    if !b.infos.is_empty() {
        let infos: Vec<String> = b.infos.iter().take(4).map(|&i| postbuild_name(i)).collect();
        let more = if b.infos.len() > infos.len() { format!(" and {} more", b.infos.len() - infos.len()) } else { String::new() };
        line.push_str(&format!(", postbuild {}{more}", infos.join("+")));
    }
    if let Some((why, n)) = b.unread {
        line.push_str(&format!(" ({n} descriptors not read: {why})"));
    }
    line
}

/// One geometry of a bottom-level build, as one line.
pub(crate) fn geometry_line(index: usize, g: &Geometry) -> String {
    match g.ty {
        GEOMETRY_TRIANGLES => format!(
            "D3D12.X: rt census: geometry {index}: triangles, flags {}, index {} x {} at {:#x}, vertex {} x {} stride {} at {:#x}, transform {:#x}",
            geometry_flags(g.flags),
            format_name(g.index_format),
            g.index_count,
            g.index_buffer,
            format_name(g.vertex_format),
            g.vertex_count,
            g.stride,
            g.vertex_buffer,
            g.transform
        ),
        GEOMETRY_AABBS => format!(
            "D3D12.X: rt census: geometry {index}: procedural AABBs, flags {}, {} boxes stride {} at {:#x}",
            geometry_flags(g.flags),
            g.aabb_count,
            g.aabb_stride,
            g.aabb_address
        ),
        other => format!("D3D12.X: rt census: geometry {index}: type {other}, flags {}", geometry_flags(g.flags)),
    }
}

/// The instance flags of every top-level build seen so far: the title's own flags histogram
/// (GDK 261000, d3d12_xs.h), so a run says whether an instance is culled, whether it forces
/// opacity, and whether it asks for a pull-up (TAPU, which this emulator does not model).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Instances {
    /// instances the builds named
    pub total: u64,
    /// instances whose descriptor was read (a sample when there are many)
    pub read: u64,
    pub cull_disable: u64,
    pub front_counterclockwise: u64,
    pub force_opaque: u64,
    pub force_non_opaque: u64,
    pub tapu4: u64,
    pub tapu16: u64,
    pub tapu_reserved: u64,
    pub mask_zero: u64,
}

impl Instances {
    /// Count `descs` (a sample of the `total` the builds named).
    fn note(&mut self, descs: &[InstanceDesc], total: u64) {
        self.total = self.total.saturating_add(total);
        for d in descs {
            let flags = u32::from(d.flags);
            self.read += 1;
            self.cull_disable += u64::from(flags & INSTANCE_CULL_DISABLE != 0);
            self.front_counterclockwise += u64::from(flags & INSTANCE_FRONT_COUNTERCLOCKWISE != 0);
            self.force_opaque += u64::from(flags & INSTANCE_FORCE_OPAQUE != 0);
            self.force_non_opaque += u64::from(flags & INSTANCE_FORCE_NON_OPAQUE != 0);
            self.tapu4 += u64::from(flags & INSTANCE_TAPU == INSTANCE_TAPU4);
            self.tapu16 += u64::from(flags & INSTANCE_TAPU == INSTANCE_TAPU16);
            self.tapu_reserved += u64::from(flags & INSTANCE_TAPU == INSTANCE_TAPU_RESERVED);
            self.mask_zero += u64::from(d.mask == 0);
        }
    }

    fn is_empty(&self) -> bool {
        self.read == 0 && self.total == 0
    }

    /// The histogram, cumulative over the top-level builds seen so far.
    pub(crate) fn line(&self) -> String {
        format!(
            "D3D12.X: rt census: instance flags over {} instances read of {}: {} cull-disable, {} front-counterclockwise, {} force-opaque, {} force-non-opaque, {} TAPU4, {} TAPU16, {} reserved TAPU value, {} mask 0",
            self.read, self.total, self.cull_disable, self.front_counterclockwise, self.force_opaque, self.force_non_opaque, self.tapu4, self.tapu16, self.tapu_reserved, self.mask_zero
        )
    }
}

/// One BVH descriptor the emulator wrote for a ray-tracing SRV (`gpu::desc::bvh_words`, called by
/// `real::dev_create_srv_x`): the structure it points at, and whether it asks for sorted boxes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Descriptor {
    /// the console address in the descriptor (`bvh_words` word 0 and word 1 bits 7:0)
    pub address: u64,
    /// `bvh_words` word 1 bit 31: sort a box node's children by distance before returning them
    pub box_sort: bool,
    /// the address was not in unified memory, so the descriptor written is all zeros
    pub zeroed: bool,
}

/// One BVH SRV descriptor, as one line.
pub(crate) fn descriptor_line(d: &Descriptor) -> String {
    let what = if d.zeroed { "zeroed: the address is not in unified memory" } else { "in unified memory" };
    format!(
        "D3D12.X: rt census: BVH SRV descriptor: address {:#x}, box sort {}, {what}",
        d.address,
        if d.box_sort { "on" } else { "off" }
    )
}

/// A copy's mode name (`D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE`, d3d12.h).
fn copy_mode(mode: i32) -> String {
    match mode {
        0 => "clone".into(),
        1 => "compact".into(),
        2 => "visualization-decode-for-tools".into(),
        4 => "deserialize".into(),
        other => format!("mode {other}"),
    }
}

/// One `CopyRaytracingAccelerationStructure`, as one line: `bytes` is what the emulator built at
/// `src` (`None` when it did not build it, so the size is the title's own).
pub(crate) fn copy_line(dest: u64, src: u64, mode: i32, bytes: Option<u64>) -> String {
    let size = match bytes {
        Some(n) => format!("{n} bytes"),
        None => "size not recorded".into(),
    };
    format!("D3D12.X: rt census: copy: {}, from {src:#x} to {dest:#x}, {size}", copy_mode(mode))
}

/// One `EmitRaytracingAccelerationStructurePostbuildInfo`, as one line: `count` structures, of
/// which `sources` are the addresses the census read.
pub(crate) fn postbuild_line(info_type: i32, dest: u64, count: u32, sources: &[u64]) -> String {
    let list: Vec<String> = sources.iter().take(4).map(|a| format!("{a:#x}")).collect();
    let more = if count as usize > list.len() { format!(" and {} more", count as usize - list.len()) } else { String::new() };
    let of = if list.is_empty() { String::new() } else { format!(" of {}{more}", list.join(", ")) };
    format!("D3D12.X: rt census: postbuild emit: {} for {count} structures{of}, dest {dest:#x}", postbuild_name(info_type))
}

/// The builds seen so far, by type, with what they named.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Summary {
    pub builds: u64,
    pub top: u64,
    pub bottom: u64,
    pub other: u64,
    pub instances: u64,
    pub geometries: u64,
    /// shapes whose text was not logged (over the 48 of each kind)
    pub hidden: u64,
    pub descriptors: u64,
}

/// The summary a run reads its totals from: builds by type, instances and geometries named, and
/// how many shapes the census had to leave as a count.
pub(crate) fn summary_line(s: &Summary) -> String {
    format!(
        "D3D12.X: rt census: {} builds: {} top level ({} instances), {} bottom level ({} geometries), {} of another type; {} BVH SRV descriptors, {} shapes not logged",
        s.builds, s.top, s.instances, s.bottom, s.geometries, s.other, s.descriptors, s.hidden
    )
}

// ---------------------------------------------------------------------------------------
// the census
// ---------------------------------------------------------------------------------------

/// One line per distinct shape of a call, then a count.
#[derive(Default)]
struct Shapes {
    seen: HashSet<u64>,
    logged: u64,
    hidden: u64,
}

impl Shapes {
    /// `line` for a shape not seen before, while the budget of 48 lasts: `None` for a shape
    /// already logged, and for one over the budget (counted).
    fn note(&mut self, key: u64, line: impl FnOnce() -> String) -> Option<String> {
        if self.logged >= SHAPE_CAP {
            if self.seen.len() < SHAPE_KEEP && !self.seen.insert(key) {
                return None;
            }
            self.hidden += 1;
            return None;
        }
        if !self.seen.insert(key) {
            return None;
        }
        self.logged += 1;
        Some(line())
    }
}

#[derive(Default)]
struct State {
    builds: Summary,
    instances: Instances,
    build_shapes: Shapes,
    geometry_shapes: Shapes,
    descriptor_shapes: Shapes,
    postbuild_shapes: Shapes,
    copy_shapes: Shapes,
    /// whether the cumulative instance histogram has been logged
    histogram_logged: bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn key(parts: &[u64]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    parts.hash(&mut h);
    h.finish()
}

fn geometry_key(index: usize, g: &Geometry) -> u64 {
    key(&[
        index as u64,
        g.ty as u32 as u64,
        u64::from(g.flags),
        g.transform,
        u64::from(g.index_format),
        u64::from(g.vertex_format),
        u64::from(g.index_count),
        u64::from(g.vertex_count),
        g.index_buffer,
        g.vertex_buffer,
        g.stride,
        g.aabb_count,
        g.aabb_address,
        g.aabb_stride,
    ])
}

fn build_key(b: &Build) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (b.level, b.flags, b.num_descs, b.layout, b.descs, b.dest, b.source, b.scratch).hash(&mut h);
    b.infos.hash(&mut h);
    for g in &b.geometries {
        h.write_u64(geometry_key(b.geometries.len(), g));
    }
    for d in &b.instances {
        (d.id, d.mask, d.contribution, d.flags, d.address).hash(&mut h);
    }
    b.unread.hash(&mut h);
    h.finish()
}

/// A build was recorded: count it, log its shape once, and log the summary every 64th build.
pub(crate) fn note_build(b: &Build) {
    if !on() {
        return;
    }
    let mut out = Vec::new();
    {
        let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let s = g.get_or_insert_with(State::default);
        s.builds.builds += 1;
        match b.level {
            TOP_LEVEL => {
                s.builds.top += 1;
                s.builds.instances += u64::from(b.num_descs);
                s.instances.note(&b.instances, u64::from(b.num_descs));
            }
            BOTTOM_LEVEL => {
                s.builds.bottom += 1;
                s.builds.geometries += u64::from(b.num_descs);
            }
            _ => s.builds.other += 1,
        }
        if let Some(line) = s.build_shapes.note(build_key(b), || build_line(b)) {
            out.push(line);
        }
        for (i, geometry) in b.geometries.iter().enumerate() {
            if let Some(line) = s.geometry_shapes.note(geometry_key(i, geometry), || geometry_line(i, geometry)) {
                out.push(line);
            }
        }
        if !s.histogram_logged && !s.instances.is_empty() {
            s.histogram_logged = true;
            out.push(s.instances.line());
        }
        if s.builds.builds % 64 == 0 {
            let mut totals = s.builds;
            totals.hidden = s.build_shapes.hidden + s.geometry_shapes.hidden + s.descriptor_shapes.hidden + s.postbuild_shapes.hidden + s.copy_shapes.hidden;
            out.push(summary_line(&totals));
            if !s.instances.is_empty() {
                out.push(s.instances.line());
            }
        }
    }
    for line in out {
        crate::xlog_info!("{line}");
    }
}

/// A BVH descriptor was written for a ray-tracing SRV (`gpu::desc::bvh_words`, which
/// `real::dev_create_srv_x` calls with the structure's address and the box-sort flag): log its
/// shape once, count every one.
pub fn note_descriptor(address: u64, box_sort: bool, zeroed: bool) {
    if !on() {
        return;
    }
    let d = Descriptor { address, box_sort, zeroed };
    let mut out = Vec::new();
    {
        let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let s = g.get_or_insert_with(State::default);
        s.builds.descriptors += 1;
        if let Some(line) = s.descriptor_shapes.note(key(&[address, u64::from(box_sort), u64::from(zeroed)]), || descriptor_line(&d)) {
            out.push(line);
        }
    }
    for line in out {
        crate::xlog_info!("{line}");
    }
}

/// `EmitRaytracingAccelerationStructurePostbuildInfo` was called: log its shape once, count it.
pub(crate) fn note_postbuild(info_type: i32, dest: u64, count: u32, sources: &[u64]) {
    if !on() {
        return;
    }
    let mut out = Vec::new();
    {
        let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let s = g.get_or_insert_with(State::default);
        let mut parts = vec![info_type as u32 as u64, u64::from(count), dest];
        parts.extend(sources.iter().take(4).copied());
        if let Some(line) = s.postbuild_shapes.note(key(&parts), || postbuild_line(info_type, dest, count, sources)) {
            out.push(line);
        }
    }
    for line in out {
        crate::xlog_info!("{line}");
    }
}

/// `CopyRaytracingAccelerationStructure` was called: log its shape once, count it. `bytes` is the
/// structure the emulator built at `src`, when it built one.
pub(crate) fn note_copy(dest: u64, src: u64, mode: i32, bytes: Option<u64>) {
    if !on() {
        return;
    }
    let mut out = Vec::new();
    {
        let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let s = g.get_or_insert_with(State::default);
        if let Some(line) = s.copy_shapes.note(key(&[dest, src, mode as u32 as u64, bytes.unwrap_or(0)]), || copy_line(dest, src, mode, bytes)) {
            out.push(line);
        }
    }
    for line in out {
        crate::xlog_info!("{line}");
    }
}

#[cfg(test)]
pub(crate) struct Bytes {
    pub base: u64,
    pub bytes: Vec<u8>,
}

#[cfg(test)]
impl Memory for Bytes {
    fn read(&self, address: u64, len: usize) -> Option<&[u8]> {
        let at = address.checked_sub(self.base)? as usize;
        self.bytes.get(at..at.checked_add(len)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The console's numbering and every flag the census names, pinned: these are the values GDK
    /// 261000 gives (d3d12_xs.h), and a build of a type outside them is reported as an unknown type
    /// rather than guessed at.
    #[test]
    fn the_console_values_the_census_names() {
        assert_eq!((TOP_LEVEL, BOTTOM_LEVEL), (0, 1), "the console numbers the levels as the PC does");
        assert_eq!((BUILD_ALLOW_UPDATE, BUILD_ALLOW_COMPACTION, BUILD_PREFER_FAST_TRACE, BUILD_PREFER_FAST_BUILD, BUILD_MINIMIZE_MEMORY, BUILD_PERFORM_UPDATE), (1, 2, 4, 8, 16, 32));
        assert_eq!((GEOMETRY_TRIANGLES, GEOMETRY_AABBS), (0, 1));
        assert_eq!((GEOMETRY_OPAQUE, GEOMETRY_NO_DUPLICATE_ANYHIT), (0x1, 0x2));
        assert_eq!((LAYOUT_ARRAY, LAYOUT_POINTERS), (0, 1));
        assert_eq!((POSTBUILD_COMPACTED_SIZE, POSTBUILD_TOOLS_VISUALIZATION, POSTBUILD_SERIALIZATION, POSTBUILD_CURRENT_SIZE), (0, 1, 2, 3));
        assert_eq!((BUILD_DEHYDRATE, POSTBUILD_OFFLINE_STATISTICS), (0x4000_0000, 0x10), "the console's own values");
        assert_eq!((INSTANCE_CULL_DISABLE, INSTANCE_FRONT_COUNTERCLOCKWISE, INSTANCE_FORCE_OPAQUE, INSTANCE_FORCE_NON_OPAQUE), (0x1, 0x2, 0x4, 0x8));
        assert_eq!((INSTANCE_TAPU4, INSTANCE_TAPU16, INSTANCE_TAPU_RESERVED), (0x40, 0xC0, 0x80));
        assert_eq!(INSTANCE_TAPU, 0xC0);
        // the PC structs the reads are written against
        assert_eq!((GEOMETRY_DESC_BYTES, INSTANCE_DESC_BYTES), (std::mem::size_of::<D3D12_RAYTRACING_GEOMETRY_DESC>(), std::mem::size_of::<D3D12_RAYTRACING_INSTANCE_DESC>()));
        assert_eq!(std::mem::offset_of!(D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC, IndexBuffer), 24);
        assert_eq!(std::mem::offset_of!(D3D12_RAYTRACING_GEOMETRY_AABBS_DESC, AABBs), 8);
        assert_eq!(std::mem::offset_of!(D3D12_RAYTRACING_INSTANCE_DESC, AccelerationStructure), 56);
    }

    #[test]
    fn a_top_level_build_reads_and_prints_its_instances() {
        // two instances: one culling-disabled and opaque-forcing, one masked out
        let mut bytes = vec![0u8; 2 * INSTANCE_DESC_BYTES];
        for (k, (flags, mask)) in [(INSTANCE_CULL_DISABLE | INSTANCE_FORCE_OPAQUE, 0xFFu8), (0, 0)].into_iter().enumerate() {
            let at = k * INSTANCE_DESC_BYTES;
            bytes[at..at + 48].copy_from_slice(&[1.0f32, 0.0, 0.0, 10.0, 0.0, 1.0, 0.0, 20.0, 0.0, 0.0, 1.0, 30.0].map(|v| v.to_le_bytes()).concat());
            bytes[at + 48..at + 52].copy_from_slice(&(u32::from(mask) << 24 | k as u32).to_le_bytes());
            bytes[at + 52..at + 56].copy_from_slice(&(u32::from(flags) << 24).to_le_bytes());
            bytes[at + 56..at + 64].copy_from_slice(&(0x1000u64 * (k as u64 + 1)).to_le_bytes());
        }
        let raw = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: 0x2000_0000,
            Inputs: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE(TOP_LEVEL),
                Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS((BUILD_ALLOW_COMPACTION | BUILD_PREFER_FAST_TRACE) as i32),
                NumDescs: 2,
                DescsLayout: D3D12_ELEMENTS_LAYOUT(LAYOUT_ARRAY),
                Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { InstanceDescs: 0x1000 },
            },
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: 0x3000,
        };
        let mem = Bytes { base: 0x1000, bytes };
        let b = read_build(&raw, &[POSTBUILD_COMPACTED_SIZE], &mem);
        assert_eq!(b.instances.len(), 2);
        assert_eq!((b.instances[0].flags, b.instances[0].mask, b.instances[0].address), (0x5, 0xFF, 0x1000));
        assert_eq!((b.instances[1].flags, b.instances[1].mask, b.instances[1].address), (0, 0, 0x2000));
        assert_eq!(b.instances[0].transform, [[1.0, 0.0, 0.0, 10.0], [0.0, 1.0, 0.0, 20.0], [0.0, 0.0, 1.0, 30.0]]);
        assert_eq!(b.unread, None);
        assert_eq!(
            build_line(&b),
            "D3D12.X: rt census: top-level build: flags 0x6 (allow-compaction|prefer-fast-trace), 2 instance descs at 0x1000 (array), dest 0x20000000, scratch 0x3000, postbuild compacted-size"
        );
        let mut flags = Instances::default();
        flags.note(&b.instances, u64::from(b.num_descs));
        assert_eq!((flags.read, flags.total), (2, 2));
        assert_eq!((flags.cull_disable, flags.force_opaque, flags.mask_zero), (1, 1, 1));
        assert_eq!(
            flags.line(),
            "D3D12.X: rt census: instance flags over 2 instances read of 2: 1 cull-disable, 0 front-counterclockwise, 1 force-opaque, 0 force-non-opaque, 0 TAPU4, 0 TAPU16, 0 reserved TAPU value, 1 mask 0"
        );
    }

    #[test]
    fn a_bottom_level_build_reads_and_prints_its_geometries() {
        // one triangle geometry (16-bit indices) and one procedural AABB geometry
        let mut bytes = vec![0u8; 2 * GEOMETRY_DESC_BYTES];
        let mut put = |at: usize, v: u64, n: usize| bytes[at..at + n].copy_from_slice(&v.to_le_bytes()[..n]);
        put(0, GEOMETRY_TRIANGLES as u64, 4);
        put(4, u64::from(GEOMETRY_OPAQUE), 4);
        put(8, 0x40, 8);
        put(16, 57, 4);
        put(20, 6, 4);
        put(24, 300, 4);
        put(28, 200, 4);
        put(32, 0x1_0000, 8);
        put(40, 0x2_0000, 8);
        put(48, 32, 8);
        put(GEOMETRY_DESC_BYTES, GEOMETRY_AABBS as u64, 4);
        put(GEOMETRY_DESC_BYTES + 8, 64, 8);
        put(GEOMETRY_DESC_BYTES + 16, 0x3_0000, 8);
        put(GEOMETRY_DESC_BYTES + 24, 24, 8);
        let (g, unread) = read_geometries(0x4000, 2, LAYOUT_ARRAY, &Bytes { base: 0x4000, bytes }, MAX_GEOMETRIES);
        assert_eq!(unread, None);
        assert_eq!((g[0].ty, g[0].flags, g[0].index_format, g[0].vertex_format, g[0].index_count, g[0].vertex_count), (GEOMETRY_TRIANGLES, 1, 57, 6, 300, 200));
        assert_eq!((g[0].index_buffer, g[0].vertex_buffer, g[0].stride, g[0].transform), (0x1_0000, 0x2_0000, 32, 0x40));
        assert_eq!((g[1].ty, g[1].aabb_count, g[1].aabb_address, g[1].aabb_stride), (GEOMETRY_AABBS, 64, 0x3_0000, 24));
        assert_eq!(
            geometry_line(0, &g[0]),
            "D3D12.X: rt census: geometry 0: triangles, flags 0x1 (opaque), index R16_UINT x 300 at 0x10000, vertex R32G32B32_FLOAT x 200 stride 32 at 0x20000, transform 0x40"
        );
        assert_eq!(
            geometry_line(1, &g[1]),
            "D3D12.X: rt census: geometry 1: procedural AABBs, flags 0x0, 64 boxes stride 24 at 0x30000"
        );
        // a descriptor array the title never committed is a skip, not a fault
        let (g, unread) = read_geometries(0x9000, 2, LAYOUT_ARRAY, &Bytes { base: 0x4000, bytes: vec![0; 112] }, MAX_GEOMETRIES);
        assert!(g.is_empty());
        assert_eq!(unread, Some(("the geometry descriptors are not readable", 2)));
    }

    #[test]
    fn a_bvh_descriptor_prints_its_address_and_box_sort() {
        assert_eq!(
            descriptor_line(&Descriptor { address: 0x12_3456_7800, box_sort: true, zeroed: false }),
            "D3D12.X: rt census: BVH SRV descriptor: address 0x1234567800, box sort on, in unified memory"
        );
        assert_eq!(
            descriptor_line(&Descriptor { address: 0x40, box_sort: false, zeroed: true }),
            "D3D12.X: rt census: BVH SRV descriptor: address 0x40, box sort off, zeroed: the address is not in unified memory"
        );
    }

    #[test]
    fn a_copy_and_an_emit_print_the_mode_and_the_structures() {
        assert_eq!(
            copy_line(0x2000, 0x1000, 1, Some(1024)),
            "D3D12.X: rt census: copy: compact, from 0x1000 to 0x2000, 1024 bytes"
        );
        assert_eq!(copy_line(0x2000, 0x1000, 9, None), "D3D12.X: rt census: copy: mode 9, from 0x1000 to 0x2000, size not recorded");
        assert_eq!(
            postbuild_line(POSTBUILD_COMPACTED_SIZE, 0x3000, 2, &[0x1000, 0x2000]),
            "D3D12.X: rt census: postbuild emit: compacted-size for 2 structures of 0x1000, 0x2000, dest 0x3000"
        );
        assert_eq!(
            postbuild_line(POSTBUILD_SERIALIZATION, 0x40, 12, &[0x10, 0x20, 0x30, 0x40]),
            "D3D12.X: rt census: postbuild emit: serialization for 12 structures of 0x10, 0x20, 0x30, 0x40 and 8 more, dest 0x40"
        );
    }

    #[test]
    fn the_summary_names_the_totals_and_the_shapes_it_had_to_hide() {
        let s = Summary { builds: 64, top: 8, bottom: 56, other: 0, instances: 65_536, geometries: 1024, hidden: 3, descriptors: 12 };
        assert_eq!(
            summary_line(&s),
            "D3D12.X: rt census: 64 builds: 8 top level (65536 instances), 56 bottom level (1024 geometries), 0 of another type; 12 BVH SRV descriptors, 3 shapes not logged"
        );
    }

    #[test]
    fn the_shape_budget_logs_48_then_counts() {
        let mut s = Shapes::default();
        for i in 0..SHAPE_CAP {
            assert!(s.note(i, || format!("shape {i}")).is_some());
        }
        assert!(s.note(0, || "again".into()).is_none(), "a shape logged is not logged again");
        assert!(s.note(SHAPE_CAP, || "over".into()).is_none());
        assert_eq!((s.logged, s.hidden), (SHAPE_CAP, 1));
        assert!(s.note(SHAPE_CAP + 1, || "over".into()).is_none());
        assert_eq!(s.hidden, 2);
    }
}
