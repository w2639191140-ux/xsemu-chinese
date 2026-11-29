//! Ray tracing off as "every ray misses" (`Options::rt_all_miss`, `XCL_RT_GATE`): an
//! `image_bvh(64)_intersect_ray` reads no node and leaves 0xFFFFFFFF in its four result
//! registers - but for GPR3 of a triangle node, which is its hit status and is 0 there; every
//! other instruction is translated as before. And the intersection's own contract (`bvh_spec`,
//! `XCL_BVH_SPEC`): the triangle tuple the descriptor's return mode picks, the hit status of a
//! miss, and box growing by ULPs of each bound (GDK 261000, rt-hardware-design.md,
//! "Intersection return data" and "BVH descriptor"). The translated programs are compiled by
//! the direct backend (`xcl_dxil`) and run by its interpreter.

use super::{translate, Mode, Options};
use crate::gpu::rdna2::encode;
use std::collections::BTreeMap;
use xcl_dxil::interp::{self, Config, Verdict};

type Inst = (&'static str, &'static str, Vec<(&'static str, u64)>);

fn code(insts: &[Inst]) -> Vec<u8> {
    insts.iter().flat_map(|(n, e, f)| encode(n, e, f, None).unwrap_or_else(|x| panic!("{n}: {x}"))).collect()
}

fn intersect(op: &'static str) -> Inst {
    (op, "ENC_MIMG", vec![("VDATA", 100), ("VADDR", 12), ("SRSRC", 2), ("DMASK", 15)])
}

/// `first`, then the four result registers stored at the thread's own offsets.
fn storing(first: Vec<Inst>) -> Vec<u8> {
    storing_bytes(code(&first))
}

/// `first` bytes, then the four result registers stored at the thread's own offsets.
fn storing_bytes(mut p: Vec<u8>) -> Vec<u8> {
    p.extend(code(&[("V_LSHLREV_B32", "ENC_VOP2", vec![("VDST", 44), ("SRC0", 134), ("VSRC1", 0)])]));
    for r in 100..104u64 {
        p.extend(code(&[("BUFFER_STORE_DWORD", "ENC_MUBUF", vec![("VDATA", r), ("VADDR", 44), ("SRSRC", 2), ("SOFFSET", 128), ("OFFSET", 4 * (r - 100)), ("OFFEN", 1)])]));
    }
    p.extend(code(&[("S_ENDPGM", "ENC_SOPP", vec![])]));
    p
}

/// The four result registers set to `src` (an inline constant operand: 128 = 0, 193 = -1).
fn moves(src: u64) -> Vec<Inst> {
    (100..104u64).map(|r| ("V_MOV_B32", "ENC_VOP1", vec![("VDST", r), ("SRC0", src)])).collect()
}

/// The four result registers set to `vals` one by one.
fn result_moves(vals: [u64; 4]) -> Vec<Inst> {
    (0..4).map(|k| ("V_MOV_B32", "ENC_VOP1", vec![("VDST", 100 + k as u64), ("SRC0", vals[k] as u64)])).collect()
}

/// `v12` = the node word `node`, then `rest`: only its type is read here, no node is.
fn node_word(node: u64, rest: Vec<Inst>) -> Vec<Inst> {
    let mut p = vec![("V_MOV_B32", "ENC_VOP1", vec![("VDST", 12), ("SRC0", 128 + node)])];
    p.extend(rest);
    p
}

/// The four result registers set to `words` (a literal operand each).
fn words(words: [u32; 4]) -> Vec<u8> {
    (100..104u64).zip(words).flat_map(|(r, w)| encode("V_MOV_B32", "ENC_VOP1", &[("VDST", r), ("SRC0", 255)], Some(w)).unwrap()).collect()
}

/// The node pointer `v12` set to `node` (its low three bits are the node type), then the
/// intersection, its four registers stored.
fn node_intersect(op: &'static str, node: u32) -> Vec<u8> {
    let mut c = encode("V_MOV_B32", "ENC_VOP1", &[("VDST", 12), ("SRC0", 255)], Some(node)).unwrap();
    c.extend(code(&[intersect(op)]));
    storing_bytes(c)
}

fn translate_cs(code: &[u8], rt_all_miss: bool) -> String {
    translate_cs_with(code, rt_all_miss, false)
}

fn translate_cs_with(code: &[u8], rt_all_miss: bool, rt_miss_shape: bool) -> String {
    let cs = super::CsInterface { threads: [64, 1, 1], user_sgprs: 4, tgid: [true, false, false], tg_size: false, tid_components: 1 };
    let t = translate(code, &Options { mode: Mode::Compute(cs), wave64: false, split_wave64: true, mem_windows: 4, rt_all_miss, rt_miss_shape, ..Default::default() }).unwrap();
    assert!(t.complete(), "{:?}", t.unsupported_why);
    t.hlsl.replace("vector<uint64_t, 4>(", "uint64_t4(")
}

fn load(hlsl: &str) -> interp::Program {
    interp::load(&xcl_dxil::compile(hlsl, "main", "cs_6_6").unwrap_or_else(|e| panic!("{e}\n{hlsl}"))).unwrap()
}

// ------------------------------------------------------------ the node's answers, from a run

/// A kernel-mode translation, one 32-lane wave, whose run gives the program's final registers
/// back through `res` (u1).
fn kernel(code: &[u8], bvh_spec: bool) -> String {
    let t = translate(code, &Options { mode: Mode::Kernel, wave64: false, bvh_node_fix: true, bvh_spec, ..Default::default() }).unwrap();
    assert!(t.complete(), "{:?}", t.unsupported_why);
    t.hlsl
}

/// `image_bvh_intersect_ray` from `v[0:10]` into `v[100:104]`, then the program's end.
fn intersect_program() -> Vec<u8> {
    code(&[("IMAGE_BVH_INTERSECT_RAY", "ENC_MIMG", vec![("VDATA", 100), ("VADDR", 0), ("SRSRC", 2), ("DMASK", 15)]), ("S_ENDPGM", "ENC_SOPP", vec![])])
}

/// io words of a kernel-mode run: s0 = 0 (every lane of the wave live), EXEC all lanes, the BVH
/// descriptor in s[8:11], and every lane's v[0:10] = the node and the ray (extent, origin,
/// direction, reciprocal direction).
fn kernel_io(desc: [u32; 4], node: u32, ray: [f32; 10]) -> Vec<(usize, u32)> {
    let mut io = vec![(0, 0), (126, u32::MAX), (127, u32::MAX)];
    io.extend(desc.iter().enumerate().map(|(k, v)| (8 + k, *v)));
    for lane in 0..super::KERNEL_LANES {
        let at = super::KERNEL_SGPRS + lane * super::KERNEL_VGPRS;
        io.push((at, node));
        io.extend(ray.iter().enumerate().map(|(k, x)| (at + 1 + k, x.to_bits())));
    }
    io
}

/// The `res` word that holds v[`reg`] of `lane` (the kernel ABI's register dump).
fn vgpr(lane: usize, reg: usize) -> usize {
    super::KERNEL_SGPRS + lane * super::KERNEL_VGPRS + reg
}

/// The words a kernel-mode run left in `res`, per io-layout offset: the `io` words and the
/// memory window's words `mem` are set, the window's heap id being the interpreter's (read from
/// a traced run, as `tests::interpreted` does it).
fn run_kernel(hlsl: &str, io: &[(usize, u32)], mem: &[u32]) -> BTreeMap<usize, u32> {
    let p = load(hlsl);
    let word = |ident: u32, w: usize| (ident as u64) << 32 | w as u64;
    let mut patches: Vec<(u64, u32)> = io.iter().map(|&(w, v)| (word(interp::res::IDENT_IO, w), v)).collect();
    let cfg = Config { force_ballots: false, ..Default::default() };
    let trace = interp::run_input(&p, &interp::Input { seed: 0, patches: patches.clone() }, &cfg, true).1.unwrap();
    let views = trace.reads.iter().find(|r| r.0 == word(interp::res::IDENT_IO, super::IO_MEM_VIEWS)).expect("the program reads its memory views").1;
    let window = interp::res::IDENT_HEAP | views;
    patches.extend(mem.iter().enumerate().map(|(w, v)| (word(window, w), *v)));
    let run = interp::run_input(&p, &interp::Input { seed: 0, patches }, &cfg, false).0;
    assert!(run.stop.is_none() && run.ub == 0, "{:?} {}", run.stop, run.ub);
    let res = interp::res::IDENT_IO | 1;
    run.written.iter().filter(|w| w.0 == 0 && w.1 == res).map(|w| (w.2 as usize / 4, w.3[0])).collect()
}

/// The four result registers of one `image_bvh_intersect_ray` over the memory window `mem`,
/// with `desc` in s[8:11] and the node and ray in every lane's v[0:10].
fn intersect_lane(desc: [u32; 4], node: u32, ray: [f32; 10], mem: &[u32], bvh_spec: bool) -> [u32; 4] {
    let res = run_kernel(&kernel(&intersect_program(), bvh_spec), &kernel_io(desc, node, ray), mem);
    [0, 1, 2, 3].map(|k| res[&vgpr(0, 100 + k)])
}

/// The BVH descriptor as the console's traversal header builds it in the shader (GDK 261000,
/// XDXRStandaloneTraverse*.hlsli): base 0, size 0, box growing 0, big pages 1, triangle return
/// mode 1, type 8, box sorting per call. The bit positions are rt-hardware-design.md's, "BVH
/// descriptor": growing bits 62:55 = word 1 bits 30:23, sorting bit 63 = word 1 bit 31, mode
/// bit 120 = word 3 bit 24, big pages bit 123 = word 3 bit 27, type bits 127:124 = word 3
/// bits 31:28.
fn descriptor(sort: bool, mode1: bool, grow: u32) -> [u32; 4] {
    [0, u32::from(sort) << 31 | grow << 23, 0, 0x8 << 28 | 1 << 27 | u32::from(mode1) << 24]
}

/// The node of `bvh::tests` (five vertices, its id word at bytes 63:60) at `at` in a memory
/// window.
fn triangle_window(at: usize) -> Vec<u32> {
    let mut mem = vec![0u32; 0x400 / 4];
    for (k, vert) in crate::gpu::bvh::tests::TRIANGLE_VERTICES.iter().enumerate() {
        for (c, x) in vert.iter().enumerate() {
            mem[at / 4 + 3 * k + c] = x.to_bits();
        }
    }
    mem[(at + 60) / 4] = crate::gpu::bvh::tests::TRIANGLE_REMAP;
    mem
}

#[test]
fn every_intersection_is_a_miss_that_reads_no_node() {
    for op in ["IMAGE_BVH_INTERSECT_RAY", "IMAGE_BVH64_INTERSECT_RAY"] {
        for bvh_node_fix in [false, true] {
            for bvh_spec in [false, true] {
                let c = code(&[intersect(op), ("S_ENDPGM", "ENC_SOPP", vec![])]);
                let traced = translate(&c, &Options { bvh_node_fix, bvh_spec, ..Options::default() }).unwrap();
                assert!(traced.hlsl.contains(" = bvh_intersect("), "{op}");
                let miss = translate(&c, &Options { bvh_node_fix, bvh_spec, rt_all_miss: true, ..Options::default() }).unwrap();
                assert!(miss.complete(), "{op}: {:?}", miss.unsupported_why);
                assert!(!miss.hlsl.contains(" = bvh_intersect("), "{op}");
                let line = miss.hlsl.lines().find(|l| l.contains("= 0xFFFFFFFFu;")).unwrap_or_else(|| panic!("{op}: no miss\n{}", miss.hlsl));
                assert!(line.trim_start().starts_with("if ("), "{op}: {line}");
                if bvh_spec {
                    // GDK 261000, rt-hardware-design.md ("Intersection return data"): GPR3 is the
                    // hit status of a triangle node, so a miss writes 0 there
                    assert_eq!(line.matches("= 0xFFFFFFFFu;").count(), 3, "{op}: {line}");
                    assert!(line.contains("& 7u) <= 3u ? 0u : 0xFFFFFFFFu"), "{op}: {line}");
                } else {
                    assert_eq!(line.matches("= 0xFFFFFFFFu;").count(), 4, "{op}: {line}");
                }
            }
        }
    }
}

#[test]
fn a_miss_leaves_no_hit_in_a_triangle_nodes_status() {
    // a triangle node's miss (GDK 261000, rt-hardware-design.md, "Intersection return data"):
    // GPR3 is its hit status, where 0xFFFFFFFF would read as a hit
    let cfg = Config::default();
    let triangle = load(&translate_cs(&storing(node_word(0, vec![intersect("IMAGE_BVH_INTERSECT_RAY")])), true));
    let box_node = load(&translate_cs(&storing(node_word(4, vec![intersect("IMAGE_BVH_INTERSECT_RAY")])), true));
    let no_hit = load(&translate_cs(&storing(result_moves([193, 193, 193, 128])), true));
    let minus_one = load(&translate_cs(&storing(moves(193)), true));
    let zero = load(&translate_cs(&storing(moves(128)), true));
    assert_eq!(interp::diff(&no_hit, &triangle, 0..8, &cfg).0, Verdict::Equal, "a triangle node's miss leaves 0 in GPR3");
    assert_eq!(interp::diff(&minus_one, &box_node, 0..8, &cfg).0, Verdict::Equal, "a box node's miss is 0xFFFFFFFF x4");
    assert_ne!(interp::diff(&minus_one, &triangle, 0..8, &cfg).0, Verdict::Equal, "a triangle must not read as all-ones");
    assert_ne!(interp::diff(&zero, &box_node, 0..8, &cfg).0, Verdict::Equal, "a box's all-ones miss must show");
}

#[test]
fn a_mode_0_descriptor_returns_the_triangle_id_and_the_hit_status() {
    // GDK 261000, rt-hardware-design.md ("Intersection return data"): in triangle return mode 0
    // GPR2 is the node's triangle id (bytes 63:60) plus the index of the triangle tested and
    // GPR3 the hit status, 0 for a miss; GPR0/GPR1 stay the mode-1 tuple's t and denominator
    use crate::gpu::bvh;
    let base = 0x100usize;
    let mem = triangle_window(base);
    let data: Vec<u8> = mem.iter().flat_map(|x| x.to_le_bytes()).collect();
    for ty in [0u32, 1] {
        for ray in [0usize, 2] {
            let (o, d, t, _) = bvh::tests::triangle_ray(ty as usize, ray);
            let inv = d.map(|x| 1.0 / x);
            let node = (base as u32 >> 3) | ty;
            let got = intersect_lane(descriptor(true, false, 0), node, [1.0, o[0], o[1], o[2], d[0], d[1], d[2], inv[0], inv[1], inv[2]], &mem, true);
            let cpu = bvh::intersect_node(&data, node, 1.0, o, d, inv, bvh::NodeOptions { mode1: false, ..Default::default() });
            let id = (bvh::tests::TRIANGLE_REMAP >> (8 * ty)) & 0xF;
            if t < 0.0 {
                assert_eq!(got, [0x7F800000, 0x3F800000, 0, 0], "type {ty}, ray {ray}: a miss reports no id and no hit");
                assert_eq!(got, cpu, "type {ty}, ray {ray}");
            } else {
                assert_eq!(got[2], id + ty, "type {ty}, ray {ray}: the node's triangle id plus the triangle tested");
                assert_eq!(got[3], 1, "type {ty}, ray {ray}: hit status");
                assert!((f32::from_bits(got[0]) / f32::from_bits(got[1]) - t).abs() < 1e-4, "type {ty}, ray {ray}: t");
                assert_eq!(got[0], cpu[0], "type {ty}, ray {ray}: the t numerator");
                assert_eq!(got[3], cpu[3], "type {ty}, ray {ray}: the CPU model's hit status");
            }
        }
    }
}

#[test]
fn a_mode_1_descriptor_keeps_the_barycentric_tuple() {
    // the descriptor the console's traversal header builds (mode 1): (t_num, t_denom, i_num,
    // j_num) with the barycentrics in the original vertex order, as before this change
    use crate::gpu::bvh;
    let base = 0x100usize;
    let mem = triangle_window(base);
    for ty in [0u32, 1] {
        let (o, d, t, [i, j]) = bvh::tests::triangle_ray(ty as usize, 0);
        let inv = d.map(|x| 1.0 / x);
        let node = (base as u32 >> 3) | ty;
        let ray = [1.0, o[0], o[1], o[2], d[0], d[1], d[2], inv[0], inv[1], inv[2]];
        let got = intersect_lane(descriptor(true, true, 0), node, ray, &mem, true).map(f32::from_bits);
        assert_eq!([got[2] / got[1], got[3] / got[1]], [i, j], "type {ty}: i and j in the original vertex order");
        assert!((got[0] / got[1] - t).abs() < 1e-4, "type {ty}: t");
        // and the form the switch restores leaves the same tuple for a mode-1 descriptor
        assert_eq!(got, intersect_lane(descriptor(true, true, 0), node, ray, &mem, false).map(f32::from_bits), "type {ty}: unchanged");
    }
}

/// A box node (`children[0]` = 8, the box of `bounds`) at `at` in a memory window.
fn box_window(at: usize, bounds: [f32; 6]) -> Vec<u32> {
    let mut mem = vec![0u32; 0x400 / 4];
    mem[at / 4..at / 4 + 4].copy_from_slice(&[8, u32::MAX, u32::MAX, u32::MAX]);
    for (k, x) in bounds.iter().enumerate() {
        mem[at / 4 + 4 + k] = x.to_bits();
    }
    mem
}

#[test]
fn the_box_grows_by_the_descriptors_ulps() {
    // GDK 261000, rt-hardware-design.md ("BVH descriptor", bits 62:55): the "number of ULPs to
    // be added during a ray-box test" moves each bound outward by that many floats of its own
    // magnitude, so a t max 4 floats below a bound stored at 1.0 still hits, and one below that
    // misses
    let base = 0x100usize;
    let mem = box_window(base, [1.0; 6]);
    let node = base as u32 >> 3 | 5;
    let hit = [8, u32::MAX, u32::MAX, u32::MAX];
    let ray = |tmax: u32| [f32::from_bits(tmax), 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];
    assert_eq!(intersect_lane(descriptor(false, true, 4), node, ray(0x3F7F_FFFC), &mem, true), hit, "4 ULPs below 1.0: entered");
    assert_eq!(intersect_lane(descriptor(false, true, 4), node, ray(0x3F7F_FFFB), &mem, true), [u32::MAX; 4], "one float below that: missed");
    assert_eq!(intersect_lane(descriptor(false, true, 0), node, ray(0x3F7F_FFFF), &mem, true), [u32::MAX; 4], "without growing the stored bound is exact");
    assert_eq!(intersect_lane(descriptor(false, true, 0), node, ray(0x3F80_0000), &mem, true), hit);
    // the sorting flag is box_info bit 8 (descriptor word 1 bit 31), which the grow amount in
    // bits 7:0 must not disturb: two boxes entered at t = 2 and t = 1
    let mut two = box_window(base, [-1.0, -1.0, 2.0, 1.0, 1.0, 4.0]);
    two[base / 4 + 1] = 12;
    for (k, x) in [-1.0f32, -1.0, 1.0, 1.0, 1.0, 3.0].iter().enumerate() {
        two[base / 4 + 10 + k] = x.to_bits();
    }
    let far = [100.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, f32::INFINITY, f32::INFINITY, 1.0];
    assert_eq!(intersect_lane(descriptor(true, true, 0), node, far, &two, true), [12, 8, u32::MAX, u32::MAX], "sorted: the closest child first");
    assert_eq!(intersect_lane(descriptor(false, true, 0), node, far, &two, true), [8, 12, u32::MAX, u32::MAX], "unsorted: child order");
}

#[test]
fn the_old_intersection_comes_back_with_the_switch_off() {
    // `XCL_BVH_SPEC=0`: the tuple is mode 1 whatever the descriptor says, and the box grows as a
    // tolerance on the ray's interval (`a <= b * (1 + n * 2^-24)`) - the form this replaces,
    // kept for a bisect
    use crate::gpu::bvh;
    let base = 0x100usize;
    let mut mem = triangle_window(base);
    // a box stored at 1.25 in z, entered from the origin along +z, at 0x200
    let at = base + 0x100;
    mem[at / 4..at / 4 + 4].copy_from_slice(&[8, u32::MAX, u32::MAX, u32::MAX]);
    for (k, x) in [-1.0f32, -1.0, 1.25, 1.0, 1.0, 3.0].iter().enumerate() {
        mem[at / 4 + 4 + k] = x.to_bits();
    }
    let (o, d, _, [i, j]) = bvh::tests::triangle_ray(0, 0);
    let inv = d.map(|x| 1.0 / x);
    let tri = base as u32 >> 3;
    let tri_ray = [1.0, o[0], o[1], o[2], d[0], d[1], d[2], inv[0], inv[1], inv[2]];
    let enter = [f32::from_bits(0x3F9F_FFFA), 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, f32::INFINITY, f32::INFINITY, 1.0];
    // a mode-0 descriptor: this form returns the barycentrics, the mode-following one the id and
    // the hit status
    let new = intersect_lane(descriptor(false, false, 8), tri, tri_ray, &mem, true);
    let old = intersect_lane(descriptor(false, false, 8), tri, tri_ray, &mem, false).map(f32::from_bits);
    assert_eq!(new[2], 9, "bvh_spec: the node's triangle id 9 plus the triangle tested 0");
    assert_eq!(new[3], 1, "bvh_spec: the hit status {new:x?}");
    assert_eq!([old[2] / old[1], old[3] / old[1]], [i, j], "XCL_BVH_SPEC=0: the mode-1 barycentrics");
    // 8 ULPs grow the box's near plane 8 floats below 1.25, which a t max 6 floats below it
    // enters; the tolerance on the interval (`8 * 2^-24` of the t max) did not reach it
    let box_node = at as u32 >> 3 | 5;
    assert_eq!(intersect_lane(descriptor(false, false, 8), box_node, enter, &mem, true), [8, u32::MAX, u32::MAX, u32::MAX], "bvh_spec: grown bounds");
    assert_eq!(intersect_lane(descriptor(false, false, 8), box_node, enter, &mem, false), [u32::MAX; 4], "XCL_BVH_SPEC=0: the interval scaled by the grow amount");
}

#[test]
fn a_program_without_an_intersection_is_translated_the_same() {
    let c = storing(moves(193));
    assert_eq!(translate_cs(&c, false), translate_cs(&c, true));
}

#[test]
fn the_console_miss_shape_depends_on_the_node_type() {
    // a triangle: t = +infinity, its denominator 1, and zero where the triangle id and hit status
    // (triangle return mode 0) or the i / j numerators (mode 1) go
    let console = load(&translate_cs_with(&storing_bytes(words([0x7F80_0000, 0x3F80_0000, 0, 0])), true, true));
    // a box, instance or AABB node: the 0xFFFFFFFF its children or its type answer with
    let all_ones = load(&translate_cs_with(&storing(moves(193)), true, true));
    for op in ["IMAGE_BVH_INTERSECT_RAY", "IMAGE_BVH64_INTERSECT_RAY"] {
        for node in 0..8u32 {
            let miss = load(&translate_cs_with(&node_intersect(op, node), true, true));
            let (want, other) = if node <= 3 { (&console, &all_ones) } else { (&all_ones, &console) };
            assert_eq!(interp::diff(want, &miss, 0..24, &Config::default()).0, Verdict::Equal, "{op}, node type {node}");
            assert_ne!(interp::diff(other, &miss, 0..24, &Config::default()).0, Verdict::Equal, "{op}, node type {node}: the other shape must show");
        }
    }
}

#[test]
fn the_every_ray_a_miss_form_writes_the_console_shape() {
    for op in ["IMAGE_BVH_INTERSECT_RAY", "IMAGE_BVH64_INTERSECT_RAY"] {
        let c = code(&[intersect(op), ("S_ENDPGM", "ENC_SOPP", vec![])]);
        let shaped = translate(&c, &Options { rt_all_miss: true, rt_miss_shape: true, ..Options::default() }).unwrap();
        assert!(shaped.complete(), "{op}: {:?}", shaped.unsupported_why);
        let line = shaped.hlsl.lines().find(|l| l.contains("<= 3u ?")).unwrap_or_else(|| panic!("{op}: no per-node miss\n{}", shaped.hlsl));
        assert!(line.contains("(v12 & 7u) <= 3u ? uint4(0x7F800000u, 0x3F800000u, 0u, 0u)"), "{op}: {line}");
        assert!(line.contains(": uint4(0xFFFFFFFFu, 0xFFFFFFFFu, 0xFFFFFFFFu, 0xFFFFFFFFu)"), "{op}: {line}");
        let today = translate(&c, &Options { rt_all_miss: true, ..Options::default() }).unwrap();
        assert!(!today.hlsl.contains("uint4(0x7F800000u, 0x3F800000u, 0u, 0u)"), "{op}: the switch is off, the console tuple is not written");
    }
}

#[test]
fn the_traversals_triangle_miss_writes_the_console_shape() {
    let c = code(&[intersect("IMAGE_BVH_INTERSECT_RAY"), ("S_ENDPGM", "ENC_SOPP", vec![])]);
    let today = translate(&c, &Options { bvh_node_fix: true, ..Options::default() }).unwrap();
    assert!(today.hlsl.contains("res.x = (res.y & 0x80000000u) | 0x7F800000u;"), "the plane's denominator and barycentrics it keeps today");
    let shaped = translate(&c, &Options { bvh_node_fix: true, rt_miss_shape: true, ..Options::default() }).unwrap();
    assert!(shaped.complete(), "{:?}", shaped.unsupported_why);
    assert!(!shaped.hlsl.contains("res.x = (res.y & 0x80000000u) | 0x7F800000u;"), "the plane's miss is gone");
    // the traversal's miss is now the same four words the every-ray-a-miss form writes
    assert!(shaped.hlsl.contains("return uint4(0x7F800000u, asuint(1.0f), 0u, 0u);"));
    let base = translate(&c, &Options::default()).unwrap();
    let base_shaped = translate(&c, &Options { rt_miss_shape: true, ..Options::default() }).unwrap();
    assert_eq!(base.hlsl, base_shaped.hlsl, "without `XCL_BVH_NODE_FIX` the traversal already writes that miss");
    // and the shaped prelude compiles
    let cs = super::CsInterface { threads: [64, 1, 1], user_sgprs: 4, tgid: [true, false, false], tg_size: false, tid_components: 1 };
    let compiled = translate(&c, &Options { mode: Mode::Compute(cs), wave64: false, split_wave64: true, mem_windows: 4, bvh_node_fix: true, rt_miss_shape: true, ..Default::default() }).unwrap();
    assert!(compiled.complete(), "{:?}", compiled.unsupported_why);
    let _ = load(&compiled.hlsl.replace("vector<uint64_t, 4>(", "uint64_t4("));
}

#[test]
fn the_gate_is_miss_unless_it_is_hold() {
    for miss in [None, Some(""), Some("miss"), Some("1"), Some("holding")] {
        assert!(super::rt_gate_is_miss(miss), "{miss:?}");
    }
    for hold in ["hold", " HOLD ", "Hold"] {
        assert!(!super::rt_gate_is_miss(Some(hold)), "{hold:?}");
    }
    assert!(!super::rt_all_miss(), "unit tests translate for the structures they build");
}

#[test]
fn a_traversal_translated_as_a_miss_has_its_own_cache_identity() {
    let ident = 0x1234_5678_9abc_def1;
    assert_eq!(super::pso::rt_miss_identity(ident, false), ident);
    assert_ne!(super::pso::rt_miss_identity(ident, true), ident);
    assert_eq!(super::pso::rt_miss_identity(0, true), 0, "a disabled cache stays disabled");
    let traversal = code(&[intersect("IMAGE_BVH64_INTERSECT_RAY"), ("S_ENDPGM", "ENC_SOPP", vec![])]);
    assert!(super::code_traces_rays(&traversal));
    assert!(!super::code_traces_rays(&storing(moves(193))));
}

/// `bvh_spec` writes other HLSL, so a cached translation of the old intersection must never be
/// read as one of this: the switch tags the translation identity next to `bvh_node_fix`.
#[test]
fn the_intersections_form_is_in_the_translation_identity() {
    // with the disk cache off there is no per-translation identity to move (`pso::translator_id`)
    if std::env::var("XCL_TRANSLATED_CACHE").is_ok_and(|v| v == "0") {
        return;
    }
    let id = |spec| {
        super::BVH_SPEC.set(Some(spec));
        super::pso::translator_id()
    };
    let (on, off, again) = (id(true), id(false), id(true));
    super::BVH_SPEC.set(None);
    assert_ne!(on, off, "the two intersection forms are two translations");
    assert_eq!(on, again, "and one setting keeps one identity");
    assert!(super::bvh_spec(), "on by default");
}
