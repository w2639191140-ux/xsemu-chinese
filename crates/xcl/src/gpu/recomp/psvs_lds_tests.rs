//! LDS in pixel and vertex programs (`psvs_lds`, `XCL_PS_VS_LDS`): the form each accepted
//! access pattern is emitted in, the refusal of what is not lane-private, the census line, and
//! that the default path is the refusal it always was.

use super::psvs_lds::{self, Scan};
use super::{translate, Mode, Options, PsInterface, Translation, VsInterface};
use crate::gpu::dxbc::SigElement;
use crate::gpu::rdna2::{decode, Decoded};

const V: u64 = 256;

fn prog(list: &[(&str, &str, &[(&str, u64)], Option<u32>)]) -> Vec<u8> {
    let mut v = Vec::new();
    for (n, e, f, l) in list {
        v.extend(crate::gpu::rdna2::encode(n, e, f, *l).unwrap_or_else(|x| panic!("{n}: {x}")));
    }
    v.extend(crate::gpu::rdna2::encode("S_ENDPGM", "ENC_SOPP", &[], None).unwrap());
    v
}

fn insts(code: &[u8]) -> Vec<Decoded> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < code.len() {
        let d = decode(&code[at..], at as u64).unwrap_or_else(|e| panic!("{e:?}"));
        at += d.len;
        out.push(d);
    }
    out
}

fn el(name: &str, sv: u32, reg: u32) -> SigElement {
    SigElement { name: name.into(), index: 0, system_value: sv, component_type: 3, register: reg, mask: 0xF, rw_mask: 0xF, stream: 0 }
}

fn ps() -> Mode {
    Mode::Pixel(PsInterface { inputs: vec![el("SV_Position", 1, 0), el("COLOR", 0, 1)], outputs: vec![el("SV_Target", 64, 0)], input_ena: 0x302, attrs: None })
}

fn vs() -> Mode {
    Mode::Vertex(VsInterface {
        inputs: vec![el("POSITION", 0, 0), el("COLOR", 0, 1)],
        outputs: vec![el("SV_Position", 1, 0), el("COLOR", 0, 1)],
        attr_base: 4,
        params: None,
    })
}

/// A translation of `code` with `XCL_PS_VS_LDS` on or off on this thread.
fn graphics(code: &[u8], mode: Mode, on: bool) -> Translation {
    graphics_wave(code, mode, on, false)
}

fn graphics_wave(code: &[u8], mode: Mode, on: bool, wave64: bool) -> Translation {
    let was = psvs_lds::TEST_PSVS_LDS.replace(Some(on));
    let t = translate(code, &Options { mode, wave64, ..Default::default() });
    psvs_lds::TEST_PSVS_LDS.set(was);
    t.unwrap_or_else(|e| panic!("translate: {e}"))
}

/// `m0 = 0`, `v5 = 1`, `ds_write_addtid_b32 v5 offset 0`, `ds_read_addtid_b32 v6 offset at`.
fn addtid(offset: u64) -> Vec<u8> {
    prog(&[
        ("S_MOV_B32", "ENC_SOP1", &[("SDST", 124), ("SSRC0", 128)], None),
        ("V_MOV_B32", "ENC_VOP1", &[("VDST", 5), ("SRC0", 129)], None),
        ("DS_WRITE_ADDTID_B32", "ENC_DS", &[("DATA0", 5), ("OFFSET0", 0)], None),
        ("DS_READ_ADDTID_B32", "ENC_DS", &[("VDST", 6), ("OFFSET0", offset)], None),
    ])
}

/// The default is the refusal a pixel shader's LDS always got: no array, no lowering, and the
/// reason the untranslatable instruction is counted under.
#[test]
fn the_default_stays_the_refusal() {
    let t = graphics(&addtid(0), ps(), false);
    assert_eq!(t.unsupported_why.get("ds_write_addtid_b32: LDS outside compute"), Some(&1), "{:?}", t.unsupported_why);
    assert_eq!(t.unsupported_why.get("ds_read_addtid_b32: LDS outside compute"), Some(&1), "{:?}", t.unsupported_why);
    assert!(t.hlsl.contains("/* UNSUPPORTED (LDS outside compute)"), "{}", t.hlsl);
    assert!(!t.hlsl.contains("xcl_pl") && !t.hlsl.contains("groupshared"), "{}", t.hlsl);
}

/// `ds_*_addtid_b32` with a constant M0: the address is `m0 + offset16 + 4 · lane`, one dword
/// per lane, so the two accesses at one offset are one word of the thread's own array.
#[test]
fn addtid_accesses_become_this_threads_words() {
    for mode in [ps(), vs()] {
        let t = graphics(&addtid(0), mode, true);
        assert!(t.unsupported_why.is_empty(), "{:?}\n{}", t.unsupported_why, t.hlsl);
        assert!(t.hlsl.contains("uint xcl_pl[1]; // XCL_PS_VS_LDS"), "{}", t.hlsl);
        assert!(t.hlsl.contains("xcl_pl[0] = v5;"), "{}", t.hlsl);
        assert!(t.hlsl.contains("v6 = xcl_pl[0];"), "{}", t.hlsl);
        assert!(!t.hlsl.contains("groupshared"), "{}", t.hlsl);
    }
}

/// Two `addtid` arrays 32 dwords apart: lane 0's second word is lane 32's first, and a 32-lane
/// wave has no lane 32, so they are private although they are not inside one stride.
#[test]
fn addtid_arrays_a_wave_cannot_reach_are_private() {
    let t = graphics(&addtid(128), ps(), true);
    assert!(t.unsupported_why.is_empty(), "{:?}\n{}", t.unsupported_why, t.hlsl);
    assert!(t.hlsl.contains("uint xcl_pl[33];"), "{}", t.hlsl);
    assert!(t.hlsl.contains("xcl_pl[0] = v5;"), "{}", t.hlsl);
    assert!(t.hlsl.contains("v6 = xcl_pl[32];"), "{}", t.hlsl);
}

/// The same two arrays in a wave64 program are not private: lanes 32..63 exist, so lane 32's
/// first word is lane 0's second.
#[test]
fn the_wave_size_decides_which_arrays_are_private() {
    let t = graphics_wave(&addtid(128), ps(), true, true);
    let why = "LDS outside compute: lanes of a wave would touch the same LDS word";
    assert_eq!(t.unsupported_why.get(&format!("ds_read_addtid_b32: {why}")), Some(&1), "{:?}", t.unsupported_why);
}

/// Two `addtid` arrays one dword apart are one array seen twice: lane 0's second word is lane
/// 1's first, so the accesses are not private and the program keeps the refusal.
#[test]
fn addtid_offsets_a_wave_reaches_across_stay_refused() {
    let t = graphics(&addtid(4), ps(), true);
    let why = "LDS outside compute: lanes of a wave would touch the same LDS word";
    assert_eq!(t.unsupported_why.get(&format!("ds_write_addtid_b32: {why}")), Some(&1), "{:?}", t.unsupported_why);
    assert_eq!(t.unsupported_why.get(&format!("ds_read_addtid_b32: {why}")), Some(&1), "{:?}", t.unsupported_why);
}

/// A VGPR holding `lane · stride`: a two-dword slice per lane, one `ds_write_b64` and its read.
#[test]
fn a_lane_stride_address_becomes_this_threads_words() {
    let code = prog(&[
        ("V_MBCNT_LO_U32_B32", "ENC_VOP3", &[("VDST", 5), ("SRC0", 193), ("SRC1", 125)], None),
        ("V_LSHLREV_B32", "ENC_VOP2", &[("VDST", 6), ("SRC0", 131), ("VSRC1", 5)], None),
        ("V_MOV_B32", "ENC_VOP1", &[("VDST", 7), ("SRC0", 129)], None),
        ("DS_WRITE_B64", "ENC_DS", &[("ADDR", 6), ("DATA0", 7), ("DATA1", 8), ("OFFSET0", 0)], None),
        ("DS_READ_B64", "ENC_DS", &[("VDST", 9), ("ADDR", 6), ("OFFSET0", 0)], None),
    ]);
    let t = graphics(&code, ps(), true);
    assert!(t.unsupported_why.is_empty(), "{:?}\n{}", t.unsupported_why, t.hlsl);
    assert!(t.hlsl.contains("uint xcl_pl[2];"), "{}", t.hlsl);
    assert!(t.hlsl.contains("xcl_pl[0] = v7; xcl_pl[1] = v8;"), "{}", t.hlsl);
    assert!(t.hlsl.contains("v9 = xcl_pl[0]; v10 = xcl_pl[1];"), "{}", t.hlsl);
}

/// The two-element forms take their own offsets within the lane's stride: `ds_read2_b32` at
/// `lane · 8` reads words 0 and 1 of the thread's slice.
#[test]
fn a_two_element_access_keeps_its_two_words() {
    let code = prog(&[
        ("V_MBCNT_LO_U32_B32", "ENC_VOP3", &[("VDST", 5), ("SRC0", 193), ("SRC1", 125)], None),
        ("V_LSHLREV_B32", "ENC_VOP2", &[("VDST", 6), ("SRC0", 131), ("VSRC1", 5)], None),
        ("DS_READ2_B32", "ENC_DS", &[("VDST", 7), ("ADDR", 6), ("OFFSET0", 0), ("OFFSET1", 1)], None),
    ]);
    let t = graphics(&code, ps(), true);
    assert!(t.unsupported_why.is_empty(), "{:?}\n{}", t.unsupported_why, t.hlsl);
    assert!(t.hlsl.contains("uint xcl_pl[2];"), "{}", t.hlsl);
    assert!(t.hlsl.contains("v7 = xcl_pl[0]; v8 = xcl_pl[1];"), "{}", t.hlsl);
}

/// An `addtid` access whose M0 the program loads from a register, or sets after the access,
/// has no slice size this translation knows there: refused, and the reason says so.
#[test]
fn a_runtime_lds_base_is_refused() {
    let why = "LDS outside compute: the LDS address has a runtime base";
    for code in [
        prog(&[
            ("S_MOV_B32", "ENC_SOP1", &[("SDST", 124), ("SSRC0", 0)], None),
            ("DS_WRITE_ADDTID_B32", "ENC_DS", &[("DATA0", V + 5), ("OFFSET0", 0)], None),
        ]),
        prog(&[
            ("DS_WRITE_ADDTID_B32", "ENC_DS", &[("DATA0", V + 5), ("OFFSET0", 0)], None),
            ("S_MOV_B32", "ENC_SOP1", &[("SDST", 124), ("SSRC0", 128)], None),
        ]),
    ] {
        let t = graphics(&code, ps(), true);
        assert_eq!(t.unsupported_why.get(&format!("ds_write_addtid_b32: {why}")), Some(&1), "{:?}", t.unsupported_why);
    }
}

/// A 128-bit access at a stride of one dword is four lanes' words as well as its own: the
/// words of two lanes overlap, so it is refused even though its address is lane-relative.
#[test]
fn an_access_wider_than_its_lane_stride_is_refused() {
    let code = prog(&[
        ("V_MBCNT_LO_U32_B32", "ENC_VOP3", &[("VDST", 5), ("SRC0", 193), ("SRC1", 125)], None),
        ("V_LSHLREV_B32", "ENC_VOP2", &[("VDST", 6), ("SRC0", 130), ("VSRC1", 5)], None),
        ("DS_WRITE_B128", "ENC_DS", &[("ADDR", 6), ("DATA0", 7), ("OFFSET0", 0)], None),
    ]);
    let t = graphics(&code, ps(), true);
    let why = "LDS outside compute: lanes of a wave would touch the same LDS word";
    assert_eq!(t.unsupported_why.get(&format!("ds_write_b128: {why}")), Some(&1), "{:?}", t.unsupported_why);
}

/// An address with no lane term is one word every lane touches: real sharing, refused.
#[test]
fn an_address_every_lane_shares_is_refused() {
    let code = prog(&[
        ("V_MOV_B32", "ENC_VOP1", &[("VDST", 5), ("SRC0", 128)], None),
        ("DS_WRITE_B32", "ENC_DS", &[("ADDR", 5), ("DATA0", V + 6), ("OFFSET0", 0)], None),
    ]);
    let t = graphics(&code, ps(), true);
    let why = "LDS outside compute: the LDS address is the same in every lane";
    assert_eq!(t.unsupported_why.get(&format!("ds_write_b32: {why}")), Some(&1), "{:?}", t.unsupported_why);
}

/// The cross-lane and persistent-state families stay refused whatever the addresses.
#[test]
fn lds_atomics_and_gds_state_stay_refused() {
    let atomic = prog(&[
        ("V_MBCNT_LO_U32_B32", "ENC_VOP3", &[("VDST", 5), ("SRC0", 193), ("SRC1", 125)], None),
        ("V_LSHLREV_B32", "ENC_VOP2", &[("VDST", 6), ("SRC0", 131), ("VSRC1", 5)], None),
        ("DS_ADD_U32", "ENC_DS", &[("ADDR", 6), ("DATA0", V + 7), ("OFFSET0", 0)], None),
    ]);
    let t = graphics(&atomic, ps(), true);
    let why = "LDS outside compute: an LDS atomic";
    assert_eq!(t.unsupported_why.get(&format!("ds_add_u32: {why}")), Some(&1), "{:?}", t.unsupported_why);
    let append = prog(&[
        ("V_MBCNT_LO_U32_B32", "ENC_VOP3", &[("VDST", 5), ("SRC0", 193), ("SRC1", 125)], None),
        ("V_LSHLREV_B32", "ENC_VOP2", &[("VDST", 6), ("SRC0", 131), ("VSRC1", 5)], None),
        ("DS_APPEND", "ENC_DS", &[("VDST", 7), ("ADDR", 6), ("OFFSET0", 0)], None),
    ]);
    let t = graphics(&append, ps(), true);
    let why = "LDS outside compute: ds_append / ds_consume / GWS state";
    assert_eq!(t.unsupported_why.get(&format!("ds_append: {why}")), Some(&1), "{:?}", t.unsupported_why);
}

/// `s_barrier` orders a group's LDS, and a pixel shader has no group on the host: a program
/// with one is refused even where every access is private.
#[test]
fn a_barrier_keeps_the_refusal() {
    let code = prog(&[
        ("S_MOV_B32", "ENC_SOP1", &[("SDST", 124), ("SSRC0", 128)], None),
        ("S_BARRIER", "ENC_SOPP", &[], None),
        ("DS_WRITE_ADDTID_B32", "ENC_DS", &[("DATA0", V + 5), ("OFFSET0", 0)], None),
    ]);
    let t = graphics(&code, ps(), true);
    let why = "LDS outside compute: s_barrier in a pixel / vertex program";
    assert_eq!(t.unsupported_why.get(&format!("ds_write_addtid_b32: {why}")), Some(&1), "{:?}", t.unsupported_why);
}

/// The census counts every pixel / vertex program and the ones that use LDS, and its line
/// names what a program issues, the address shapes and the verdict.
#[test]
fn the_census_counts_and_names_the_program() {
    let with = addtid(0);
    let without = prog(&[("V_MOV_B32", "ENC_VOP1", &[("VDST", 5), ("SRC0", 128)], None)]);
    let before = psvs_lds::counts();
    psvs_lds::TEST_CENSUS.set(Some(true));
    let _ = graphics(&with, ps(), false);
    let _ = graphics(&without, ps(), false);
    psvs_lds::TEST_CENSUS.set(None);
    let after = psvs_lds::counts();
    assert_eq!((after.0 - before.0, after.1 - before.1), (2, 1));

    let code = insts(&with);
    let scan = Scan::new(&code, &[], false);
    let line = scan.line("PS", 0x1234, &scan.plan(32), 3, 11);
    assert!(line.starts_with("PS 0000000000001234: 2 LDS op(s) [ds_read_addtid_b32 1, ds_write_addtid_b32 1]"), "{line}");
    assert!(line.contains("s_barrier no"), "{line}");
    assert!(line.contains("addresses [addtid 2]"), "{line}");
    assert!(line.contains("lane-private yes (1 dword(s) per thread)"), "{line}");
    assert!(line.contains("3 of 11 VS/PS programs use LDS"), "{line}");
    let shared = insts(&addtid(4));
    let refused = Scan::new(&shared, &[], false);
    let line = refused.line("VS", 0x1234, &refused.plan(32), 3, 11);
    assert!(line.contains("lane-private no (lanes of a wave would touch the same LDS word)"), "{line}");
}

/// A pixel / vertex program with no LDS access is untouched by both switches.
#[test]
fn a_program_without_lds_is_unchanged() {
    let code = prog(&[("V_MOV_B32", "ENC_VOP1", &[("VDST", 5), ("SRC0", 128)], None)]);
    let off = graphics(&code, ps(), false);
    let on = graphics(&code, ps(), true);
    assert_eq!(off.hlsl, on.hlsl);
    assert!(!on.hlsl.contains("xcl_pl"));
}
