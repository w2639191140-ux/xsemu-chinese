// SPDX-License-Identifier: GPL-3.0-or-later
// Written for xsemu (CAPA-98). Not CGBJ code, but part of crates/xcl-cgbj, which is CGBJ's
// shader translator (GPL-3.0-or-later, see ../../LICENSE and ../../PROVENANCE.md), so it carries
// that licence.
//! `ds_swizzle_b32`'s four offset modes: the lane map each names, held against the published
//! formulas over every offset, and the form each lowering takes — quad operations for a map
//! that keeps every lane in its quad, a wave read of the lane the map names for one that does
//! not.

use super::bitcode::{Bin, V};
use super::lower::{self, LaneOps, Parts, Swizzle};
use crate::native::{ComputeIo, HwStage, NativeProgram, StageIo};
use crate::{io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;

/// The lane `offset` makes lane `lane` read, from the two formulas the intrinsic's doc gives:
/// with bit 15 clear `((lane & offset[4:0]) | offset[9:5]) ^ offset[14:10]`, over the lane's
/// 32-lane half; with it set each lane of a quad takes the lane its own two-bit field of
/// offset[7:0] names, and the quads of the second half repeat it.
fn documented(offset: u32, lane: u32) -> u32 {
    if offset & 0x8000 == 0 {
        (((lane & 0x1F & offset) | offset >> 5 & 0x1F) ^ offset >> 10 & 0x1F) | lane & 0x20
    } else {
        (lane & !3) | (offset >> (2 * (lane & 3)) & 3)
    }
}

/// The same, from the ISA's pseudocode for the two modes it adds: a rotate of `offset[9:5]`
/// places along the lanes `offset[4:0]` covers (rightward when bit 10 is set), and the low five
/// bits of the lane reversed and shifted down by the set bits of `offset[4:0]`.
fn isa(offset: u32, lane: u32) -> u32 {
    if offset >= 0xE000 {
        let mask = offset & 0x1F;
        let reversed = (lane & 0x1F).reverse_bits() >> 27;
        (reversed >> mask.count_ones()) | lane & mask | lane & 0x20
    } else {
        let (mask, n) = (offset & 0x1F, offset >> 5 & 0x1F);
        let rot = if offset & 0x400 == 0 { n as i32 } else { -(n as i32) };
        (((lane & mask) | (lane.wrapping_add(rot as u32) & !mask)) & 0x1F) | lane & 0x20
    }
}

/// The lane `offset` makes lane `lane` read, by the mode the offset names.
fn reference(offset: u32, lane: u32) -> u32 {
    if offset < 0xC000 {
        documented(offset, lane)
    } else {
        isa(offset, lane)
    }
}

/// Evaluates the arithmetic the lowering reads another lane with, step by step: the same code
/// that lays the operations down in the module, on values.
#[derive(Default)]
struct Eval {
    vals: Vec<u32>,
}

impl Eval {
    fn of(&self, v: V) -> u32 {
        match v {
            V::Inst(i) => self.vals[i as usize],
            _ => panic!("a lane map value it did not make"),
        }
    }
}

impl LaneOps for Eval {
    fn k(&mut self, v: u32) -> V {
        self.vals.push(v);
        V::Inst((self.vals.len() - 1) as u32)
    }

    fn bin(&mut self, op: Bin, a: V, b: V) -> V {
        let (x, y) = (self.of(a), self.of(b));
        let r = match op {
            Bin::And => x & y,
            Bin::Or => x | y,
            Bin::Xor => x ^ y,
            Bin::Add => x.wrapping_add(y),
            Bin::Sub => x.wrapping_sub(y),
            Bin::Shl => x << y,
            Bin::LShr => x >> y,
            _ => panic!("{op:?} in a lane map"),
        };
        self.vals.push(r);
        V::Inst((self.vals.len() - 1) as u32)
    }
}

/// The lane the lowering's arithmetic gives each lane of `mode`.
fn emitted(mode: Swizzle) -> Vec<u32> {
    let mut e = Eval::default();
    (0..64u32)
        .map(|lane| {
            e.vals.clear();
            let l = e.k(lane);
            let r = lower::swizzle_lane(&mut e, mode, l);
            e.of(r)
        })
        .collect()
}

/// A compute program of `threads` per group: `v1 = v0`, `ds_swizzle_b32 v2, v1` at `offset`,
/// then v2 to LDS through its address — one swizzle per lowering.
fn program(offset: u32, wave64: bool) -> NativeProgram {
    let words = [
        0x7E00_0200 | 1 << 17 | 256, // v_mov_b32 v1, v0
        0xD800_0000 | 0x35 << 18 | offset & 0xFFFF,
        2 << 24 | 257, // ds_swizzle_b32 v2, v1
        0xD834_0000,
        0x0000_0200, // ds_write_b32 v0, v2
        S_ENDPGM,
    ];
    let threads = if wave64 { 64 } else { 32 };
    NativeProgram {
        stage: HwStage::Cs,
        wave64,
        vgprs: 256,
        layout: vec![],
        used: vec![],
        io: StageIo::Cs(ComputeIo { rsrc2: 1 << 15, threads: [threads, 1, 1] }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

/// Lowers `native`, in the packed form when `packed`, and gives the mode each
/// `ds_swizzle_b32` took and whether it read a quad.
fn forms(native: &NativeProgram, packed: bool) -> Vec<(Swizzle, bool)> {
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resources");
    let io = io::raise(&p, native).expect("io");
    let parts = Parts {
        native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    };
    let was = lower::TEST_HOST_WAVE.replace(Some(32));
    let out = if packed { lower::with_packed(|| lower::lower(&parts)) } else { lower::lower(&parts) };
    lower::TEST_HOST_WAVE.set(was);
    out.expect("lowering");
    lower::swizzles()
}

/// Every offset, every lane: the map the mode names, both as the lowering's model of it and as
/// the arithmetic the lowering lays down.
#[test]
fn every_offset_lowers_the_lane_its_formula_names() {
    for offset in 0..0x10000u32 {
        let mode = Swizzle::of(offset);
        assert_eq!(matches!(mode, Swizzle::Bit { .. }), offset < 0x8000, "offset {offset:#06x}");
        assert_eq!(matches!(mode, Swizzle::Quad { .. }), (0x8000..0xC000).contains(&offset), "offset {offset:#06x}");
        assert_eq!(matches!(mode, Swizzle::Rotate { .. }), (0xC000..0xE000).contains(&offset), "offset {offset:#06x}");
        assert_eq!(matches!(mode, Swizzle::Fft { .. }), offset >= 0xE000, "offset {offset:#06x}");
        let lanes = emitted(mode);
        for lane in 0..64 {
            let want = reference(offset, lane);
            assert_eq!(mode.lane(lane), want, "offset {offset:#06x}, lane {lane}");
            assert_eq!(lanes[lane as usize], want, "offset {offset:#06x}, lane {lane}, arithmetic");
        }
    }
}

/// The rotate and FFT lanes the ISA's worked examples name, by hand.
#[test]
fn rotate_and_fft_read_the_lanes_the_isa_names() {
    let lanes = |offset: u32| std::array::from_fn(|i| Swizzle::of(offset).lane(i as u32));
    // Left by one with no mask: each lane reads the next, inside its own half of the wave.
    assert_eq!(lanes(0xC020), [1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!([31, 32, 63].map(|i| Swizzle::of(0xC020).lane(i)), [0, 33, 32u32]);
    // Right by one: bit 10 of the offset.
    assert_eq!(lanes(0xC420), [31, 0, 1, 2, 3, 4, 5, 6]);
    // Mask 1: the lane it covers swaps with the next, the others hold.
    assert_eq!(lanes(0xC021), [0, 3, 2, 5, 4, 7, 6, 9]);
    assert_eq!([30, 31].map(|i| Swizzle::of(0xC021).lane(i)), [30, 1]);
    // Mask 3: four lanes at a time.
    assert_eq!(lanes(0xC023), [0, 1, 2, 7, 4, 5, 6, 11]);
    // FFT: the low five bits reversed (lane 3 reads 24, not its quad's lane 0).
    assert_eq!(lanes(0xE000), [0, 16, 8, 24, 4, 20, 12, 28]);
    assert_eq!(Swizzle::of(0xE000).lane(31), 31);
    // Bit 4 of the mask held, one shift fewer; bits 11 and 12 are read by no mode.
    assert_eq!(lanes(0xE010), [0, 8, 4, 12, 2, 10, 6, 14]);
    assert_eq!(lanes(0xFFF0), lanes(0xE010));
    for lane in 0..64 {
        assert_eq!(Swizzle::of(0xE01F).lane(lane), lane, "the whole mask keeps the lane");
    }
    // The arithmetic the lowering lays down reads the same lanes.
    for offset in [0xC020, 0xC420, 0xC021, 0xC023, 0xE000, 0xE010, 0xFFF0, 0xE01F] {
        let lanes = emitted(Swizzle::of(offset));
        for lane in 0..64 {
            assert_eq!(lanes[lane as usize], isa(offset, lane), "offset {offset:#06x}, lane {lane}");
        }
    }
}

/// A map that keeps every lane in its own quad is the one the quad operations compute; every
/// other map is not. The test is the map's own, not a bit of the offset.
#[test]
fn the_quad_path_is_the_lane_map() {
    for offset in 0..0x10000u32 {
        let quad = Swizzle::of(offset).quad();
        let local = (0..64).all(|lane| {
            let src = reference(offset, lane);
            src & !3 == lane & !3 && src & 3 == reference(offset, lane & 3) & 3
        });
        assert_eq!(quad.is_some(), local, "offset {offset:#06x}");
        for lane in 0..(if local { 64 } else { 0 }) {
            assert_eq!(
                (lane & !3) | u32::from(quad.expect("a quad map")[(lane & 3) as usize]),
                reference(offset, lane),
                "offset {offset:#06x}, lane {lane}"
            );
        }
    }
}

/// The picks of the maps a reader would name, including the two the offset's bit 15 says
/// nothing about.
#[test]
fn the_quad_maps_are_the_ones_the_offsets_name() {
    // SWAPX1: neighbouring lanes swap, in every quad.
    assert_eq!(Swizzle::of(0x041F).quad(), Some([1, 0, 3, 2]));
    // A quad reverse: fields 3, 2, 1, 0.
    assert_eq!(Swizzle::of(0x801B).quad(), Some([3, 2, 1, 0]));
    // A broadcast of lane 5 out of its quad is no quad map.
    assert_eq!(Swizzle::of(0x00A0).quad(), None);
    // A rotate over the quad bits: they hold, so the map is a quad one.
    assert_eq!(Swizzle::of(0xC03C).quad(), Some([1, 2, 3, 0]));
    // The identity rotate is one; the rotate and FFT that move a lane out of its quad are not.
    assert_eq!(Swizzle::of(0xC000).quad(), Some([0, 1, 2, 3]));
    assert_eq!(Swizzle::of(0xC020).quad(), None);
    assert_eq!(Swizzle::of(0xE000).quad(), None);
}

/// Offsets from 0xC000 were read as quad permutes of offset[7:0]; a lowering reads the lane the
/// mode names instead, and only a map that keeps its quads goes through the quad operations.
#[test]
fn a_lowering_reads_the_isa_modes_across_the_wave() {
    let wave32 = |offset| forms(&program(offset, false), false);
    // A quad reverse, through the quad operations; and a bit-mode map that keeps its quads.
    assert_eq!(wave32(0x801B), vec![(Swizzle::Quad { picks: [3, 2, 1, 0] }, true)]);
    assert_eq!(wave32(0x041F), vec![(Swizzle::Bit { and: 0x1F, or: 0, xor: 1 }, true)]);
    // A broadcast out of the quad reads the lane the map names.
    assert_eq!(wave32(0x00A0), vec![(Swizzle::Bit { and: 0, or: 5, xor: 0 }, false)]);
    // The two modes bit 15 does not make a quad permute.
    assert_eq!(wave32(0xC020), vec![(Swizzle::Rotate { mask: 0, rot: 1 }, false)]);
    assert_eq!(wave32(0xE000), vec![(Swizzle::Fft { mask: 0 }, false)]);
    // The identity rotate keeps every lane in its quad: the same map, through the quad path.
    assert_eq!(wave32(0xC000), vec![(Swizzle::Rotate { mask: 0, rot: 0 }, true)]);
}

/// The packed form of a wave64 program holds console lanes i and i + 32 in one host lane of 32,
/// where a lane read stays inside its half: every mode keeps the half, so the two modes the
/// offset's bit 15 does not name lower in that form too, rather than being refused.
#[test]
fn the_packed_form_lowers_the_isa_modes_in_each_half() {
    for (offset, want) in [
        (0xC020, Swizzle::Rotate { mask: 0, rot: 1 }),
        (0xC021, Swizzle::Rotate { mask: 1, rot: 1 }),
        (0xE000, Swizzle::Fft { mask: 0 }),
        (0xE010, Swizzle::Fft { mask: 0x10 }),
        (0x801B, Swizzle::Quad { picks: [3, 2, 1, 0] }),
    ] {
        // One lowering per half, each reading that half's console lane.
        let quad = Swizzle::of(offset).quad().is_some();
        assert_eq!(forms(&program(offset, true), true), vec![(want, quad); 2], "offset {offset:#06x}");
    }
}
