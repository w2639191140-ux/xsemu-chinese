//! LDS (`groupshared`) in pixel and vertex programs: the census of what a title's programs
//! use (`XCL_PS_VS_LDS_CENSUS`), and the lowering of the provably lane-private subset to a
//! per-thread private array (`XCL_PS_VS_LDS`).
//!
//! GDK 261000, "DXC Xbox Extensions" (Groupshared variables in PS): groupshared variables are
//! supported in pixel shaders on Xbox One and Xbox Series X|S. On the host neither stage has a
//! group of its own: DXC refuses `groupshared` storage and `GroupMemoryBarrierWithGroupSync`
//! outside compute, mesh and amplification, and DXIL exposes no per-wave identity in a VS / PS
//! to build a UAV window per wave from. A program that issues an LDS instruction in one of
//! those stages therefore stays untranslatable ("LDS outside compute"), and its draw is
//! skipped until it is ready, which it never is.
//!
//! What can be lowered exactly is the program whose every LDS access is lane-private: no two
//! lanes of a console wave can reach the same LDS dword, so each thread's accesses are its own
//! memory and a per-thread array holds exactly what the console's array held for that lane.
//! That is proved here per program from the addresses the program computes: `k · lane + c`
//! with one stride `k` every access agrees on and a constant offset `c` per access (the
//! `ds_read_addtid_b32` / `ds_write_addtid_b32` forms are the `k = 4` case, their address being
//! `m0 + offset16 + 4 · lane` with a constant `m0`). The test is the real one, not a bound:
//! two lanes `l ≠ l'` collide only when `k · (l' - l)` lands in the gap between two accesses'
//! dwords, so offsets that a wave's lanes cannot reach each other through are private although
//! they are not inside one stride.
//!
//! Everything else stays refused, with the reason naming the pattern: the cross-lane and
//! persistent-state families (`ds_append`, `ds_consume`, the atomics, GDS counted state),
//! sub-dword accesses (they read-modify-write a dword another lane could own), a runtime base
//! (a per-thread array then has no size), an address that is the same in every lane (real
//! sharing), `s_barrier` (it orders a group's LDS and these stages have no group), and an
//! address whose defining instructions this module cannot follow. A per-wave UAV window is not
//! built: DXIL has no per-wave id in these stages, so the general case needs a mapping the
//! title does not give, one group per console wave at the API level.

use std::collections::BTreeMap;

use super::Mode;
use crate::gpu::rdna2::{self, Decoded, Variant};

/// `XCL_PS_VS_LDS=1`: lower a pixel / vertex program's lane-private LDS accesses to a
/// per-thread private array (off by default: such a program keeps today's refusal). Read per
/// program, like the other emission switches; the translated-shader cache does not know it yet
/// (`pso::translated_identity`), so a run that turns it on writes entries a run with it off
/// reuses.
pub(super) fn lowering_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_PSVS_LDS.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("XCL_PS_VS_LDS").is_ok_and(|v| v.trim() == "1"))
}

/// `XCL_PS_VS_LDS_CENSUS=1`: one log line per pixel / vertex program that issues an LDS
/// instruction, and the running share of such programs among all of them. Off by default: how
/// many of a title's programs use LDS is not known before a run with it on, and the line is one
/// per program that does.
pub(super) fn census_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_CENSUS.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("XCL_PS_VS_LDS_CENSUS").is_ok_and(|v| v.trim() == "1"))
}

#[cfg(test)]
thread_local! {
    /// A test's choice for [`lowering_on`], for its thread only.
    pub(super) static TEST_PSVS_LDS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// A test's choice for [`census_on`], for its thread only.
    pub(super) static TEST_CENSUS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Pixel / vertex programs translated with the census on, and how many of them use LDS.
static PROGRAMS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static WITH_LDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// (programs, programs that use LDS) so far.
#[cfg(test)]
pub(super) fn counts() -> (u64, u64) {
    (PROGRAMS.load(std::sync::atomic::Ordering::Relaxed), WITH_LDS.load(std::sync::atomic::Ordering::Relaxed))
}

/// The LDS words one thread of a lowered program owns: which array word each dword an access
/// emits takes, all of them constants.
pub(super) struct Plan {
    /// dwords of the thread's own array
    pub(super) words: u32,
    /// instruction pc → the array word of each dword that access emits, in emission order
    at: BTreeMap<u64, Vec<u32>>,
}

impl Plan {
    /// The array words the access at `pc` emits (None: the plan has no such access).
    pub(super) fn at(&self, pc: u64) -> Option<&[u32]> {
        self.at.get(&pc).map(Vec::as_slice)
    }
}

/// The census and the plan of one pixel / vertex program. `None`: neither switch is on, or the
/// program issues no LDS instruction.
pub(super) fn configure(insts: &[Decoded], leaders: &[u64], mode: &Mode, wave64: bool, code: &[u8]) -> Option<Result<Plan, &'static str>> {
    let lower = lowering_on();
    let census = census_on();
    if !lower && !census {
        return None;
    }
    let scan = Scan::new(insts, leaders, wave64);
    if !scan.lds {
        if census {
            PROGRAMS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        return None;
    }
    // the console wave a private slice must be disjoint within
    let plan = scan.plan(if wave64 { 64 } else { 32 });
    if census {
        let seen = PROGRAMS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let with = WITH_LDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let stage = if matches!(mode, Mode::Vertex(_)) { "VS" } else { "PS" };
        crate::xlog_info!("[SHADER] LDS census: {} (XCL_PS_VS_LDS_CENSUS)", scan.line(stage, crate::gpu::shader::fnv64(code), &plan, with, seen));
    }
    lower.then_some(plan)
}

/// A VGPR's value as far as an LDS address needs it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Val {
    /// a constant
    Const(u32),
    /// `k · lane + c`, both constants
    Lane(u32, u32),
    /// `k · lane` plus a lane-invariant value that is not a constant: a per-lane stride whose
    /// slice has no size this translation knows
    LaneBase(u32),
    /// the same in every lane, not a constant
    Uniform,
    /// not a shape this module follows
    Other,
}

/// One LDS access: the address it computes and the dwords it touches from there.
struct Access {
    /// the instruction's pc
    pc: u64,
    /// the address before the access's own byte offsets
    base: Val,
    /// `ds_read_addtid_b32` / `ds_write_addtid_b32`: `m0 + offset16 + 4 · lane`, no VGPR
    addtid: bool,
    /// (byte offset from `base`, dwords) of each element read or written
    elements: Vec<(u32, u32)>,
}

/// The LDS accesses of a program, and what a census line says about them.
pub(super) struct Scan<'a> {
    insts: &'a [Decoded],
    leaders: &'a [u64],
    accesses: Vec<Access>,
    /// every `ds_*` mnemonic of the program and how often it appears, the permutes included
    mnemonics: BTreeMap<String, usize>,
    /// the program issues an `s_barrier`
    barrier: bool,
    /// why the accesses cannot be lowered (None: every one of them can)
    refused: Option<&'static str>,
    /// the program issues an LDS instruction at all
    lds: bool,
    /// the program writes VGPRs by range (`v_movrel*`), which the operand table does not
    /// describe: no address is followed there
    movrel: bool,
    /// VGPR → the instructions that write it
    writes: BTreeMap<u64, Vec<usize>>,
    /// M0's constant and the instruction that sets it, when the program sets it once to one
    m0: Option<(usize, u32)>,
    /// the program is wave64: `v_mbcnt_lo_u32_b32`'s count is the lane only up to lane 31
    wave64: bool,
}

impl<'a> Scan<'a> {
    pub(super) fn new(insts: &'a [Decoded], leaders: &'a [u64], wave64: bool) -> Scan<'a> {
        let mut writes: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
        let mut movrel = false;
        for (i, d) in insts.iter().enumerate() {
            if d.inst.name.starts_with("V_MOVREL") {
                movrel = true;
            }
            for o in d.ienc.operands.iter().filter(|o| o.output && o.ty == "OPR_VGPR") {
                let Some(field) = o.field else { continue };
                let Some(reg) = rdna2::field_value(d.enc, &d.words, field) else { continue };
                for k in 0..(o.size as u64 / 32).max(1) {
                    writes.entry(reg + k).or_default().push(i);
                }
            }
        }
        let mut scan = Scan { insts, leaders, accesses: Vec::new(), mnemonics: BTreeMap::new(), barrier: false, refused: None, lds: false, movrel, writes, m0: m0_of(insts), wave64 };
        for (i, d) in insts.iter().enumerate() {
            let name = d.inst.name.to_ascii_lowercase();
            if name == "s_barrier" {
                scan.barrier = true;
            }
            if d.enc.name != "ENC_DS" || name == "ds_nop" {
                continue;
            }
            *scan.mnemonics.entry(name.clone()).or_default() += 1;
            if !super::emit::is_lds(&name) {
                continue;
            }
            scan.lds = true;
            scan.access(i, d, &name);
        }
        scan
    }

    /// One LDS access: its address shape, and why it cannot be lowered if it cannot.
    fn access(&mut self, index: usize, d: &Decoded, name: &str) {
        let field = |n: &str| rdna2::field_value(d.enc, &d.words, n).unwrap_or(0);
        let bytes = (field("OFFSET0") | field("OFFSET1") << 8) as u32;
        if field("GDS") != 0 {
            self.refused.get_or_insert("LDS outside compute: GDS counted state");
            return;
        }
        let (base, addtid, elements) = if matches!(name, "ds_read_addtid_b32" | "ds_write_addtid_b32") {
            // the address is M0[15:0] + offset16 + 4 · lane: one dword per lane, and M0 is the
            // same in every lane (None: the program sets no constant M0, and the base is then
            // a runtime one this module cannot size)
            // (the access must follow the set-up in its own straight-line run: a program that
            // sets M0 after its first `addtid` has a base this module does not know there)
            let base = match self.m0.filter(|&(from, _)| from < index && self.same_block(from, index)) {
                Some((_, m0)) => Val::Lane(4, (m0 & 0xFFFF).wrapping_add(bytes)),
                None => Val::LaneBase(4),
            };
            (base, true, vec![(0, 1)])
        } else if let Some((dwords, stride, two)) = rw_form(name) {
            let steps: Vec<(u32, u32)> = if two {
                vec![((field("OFFSET0") * stride) as u32, dwords), ((field("OFFSET1") * stride) as u32, dwords)]
            } else {
                vec![(bytes, dwords)]
            };
            (self.reg(field("ADDR"), index), false, steps)
        } else {
            self.refused.get_or_insert(if name.starts_with("ds_append") || name.starts_with("ds_consume") || name.starts_with("ds_ordered") || name.starts_with("ds_gws") {
                "LDS outside compute: ds_append / ds_consume / GWS state"
            } else if matches!(name, "ds_read_u8" | "ds_read_i8" | "ds_read_u16" | "ds_read_i16" | "ds_write_b8" | "ds_write_b16") || name.contains("_d16") {
                "LDS outside compute: a sub-dword LDS access"
            } else {
                "LDS outside compute: an LDS atomic"
            });
            return;
        };
        self.accesses.push(Access { pc: d.pc, base, addtid, elements });
    }

    /// The value of VGPR `reg` at the instruction at `at`: the value the one instruction that
    /// writes it computes, when that instruction is in the same block and this module follows
    /// it. Anything else (several writers, a writer after the read, a writer in another block,
    /// an instruction that is not modelled) is not a value an address may rest on.
    fn reg(&self, reg: u64, at: usize) -> Val {
        if self.movrel {
            return Val::Other;
        }
        let Some(sites) = self.writes.get(&reg).filter(|sites| sites.len() == 1) else { return Val::Other };
        let from = sites[0];
        if from >= at || !self.same_block(from, at) {
            return Val::Other;
        }
        self.alu(&self.insts[from], from)
    }

    /// The value a modelled instruction of a definition chain writes.
    fn alu(&self, d: &Decoded, at: usize) -> Val {
        if d.variant != Variant::Plain {
            return Val::Other;
        }
        let src = |n: &str| self.operand(d, n, at);
        let src0 = || src("SRC0").unwrap_or(Val::Other);
        let src1 = || src("VSRC1").or_else(|| src("SRC1")).unwrap_or(Val::Other);
        match d.inst.name {
            "V_MOV_B32" => src0(),
            // a full mask's count is the lane's own index up to lane 31; in a 64-lane wave the
            // count of a lane in the upper half is 32 plus its `src1`
            "V_MBCNT_LO_U32_B32" if !self.wave64 => match (src0(), src1()) {
                (Val::Const(0xFFFF_FFFF), Val::Const(c)) => Val::Lane(1, c),
                _ => Val::Other,
            },
            "V_LSHLREV_B32" => match src0() {
                Val::Const(n) if n < 32 => scale(src1(), n),
                _ => Val::Other,
            },
            "V_MUL_LO_U32" => mul(src0(), src1()),
            "V_ADD_CO_U32" | "V_ADD_NC_U32" => add(src0(), src1()),
            "V_SUB_CO_U32" | "V_SUB_NC_U32" => add(src0(), neg(src1())),
            "V_ADD3_U32" => add(add(src0(), src1()), src("SRC2").unwrap_or(Val::Other)),
            _ => Val::Other,
        }
    }

    /// The value of the source operand `name` of the instruction at `at`: an 8-bit VGPR
    /// field holds the register itself, a wider one a source code (`Em::read`).
    fn operand(&self, d: &Decoded, name: &str, at: usize) -> Option<Val> {
        let o = d.ienc.operands.iter().find(|o| o.input && o.field == Some(name))?;
        let field = o.field?;
        let v = rdna2::field_value(d.enc, &d.words, field)?;
        Some(if o.ty.starts_with("OPR_VGPR") && d.enc.field_width(field) <= 8 { self.reg(v, at) } else { self.src(d, v, at) })
    }

    /// The value of a VALU source code at the instruction at `at` (the codes the emitter's
    /// `code32` reads: SGPRs 0..=127, inline constants 128..=255, VGPRs 256..=511).
    fn src(&self, d: &Decoded, code: u64, at: usize) -> Val {
        match code {
            124 => self.m0.map_or(Val::Uniform, |(_, m0)| Val::Const(m0)),
            0..=123 | 126 | 127 => Val::Uniform,
            125 => Val::Const(0),
            128..=192 => Val::Const((code - 128) as u32),
            193..=208 => Val::Const(192u32.wrapping_sub(code as u32)),
            251..=253 => Val::Uniform,
            255 => d.literal.map_or(Val::Other, Val::Const),
            256..=511 => self.reg(code - 256, at),
            _ => Val::Other,
        }
    }

    /// `from` and `to` are one straight-line run: no block starts between them and no branch,
    /// so the instruction that defines a value at `from` runs before the one at `to` on every
    /// path that reaches it.
    fn same_block(&self, from: usize, to: usize) -> bool {
        let (a, b) = (self.insts[from].pc, self.insts[to].pc);
        if self.leaders.iter().any(|&l| l > a && l <= b) {
            return false;
        }
        !self.insts[from..to].iter().any(|d| d.inst.flags & (rdna2::F_BRANCH | rdna2::F_CONDITIONAL | rdna2::F_INDIRECT | rdna2::F_TERMINATOR) != 0)
    }

    /// The thread's own array, one constant word per dword the program's accesses emit.
    pub(super) fn plan(&self, wave_lanes: u32) -> Result<Plan, &'static str> {
        if self.barrier {
            return Err("LDS outside compute: s_barrier in a pixel / vertex program");
        }
        if let Some(why) = self.refused {
            return Err(why);
        }
        // the stride every access agrees on, and the dwords each of them touches
        let mut stride: Option<u32> = None;
        let mut touched: Vec<Vec<i64>> = Vec::with_capacity(self.accesses.len());
        for a in &self.accesses {
            let (k, c) = match a.base {
                Val::Lane(k, c) => (k, c),
                Val::LaneBase(_) => return Err("LDS outside compute: the LDS address has a runtime base"),
                Val::Const(_) | Val::Uniform => return Err("LDS outside compute: the LDS address is the same in every lane"),
                Val::Other => return Err(if a.addtid {
                    "LDS outside compute: the LDS address has a runtime base"
                } else {
                    "LDS outside compute: the LDS address is not lane-relative"
                }),
            };
            if k == 0 || k % 4 != 0 {
                return Err("LDS outside compute: the LDS address is not lane-relative");
            }
            match stride {
                None => stride = Some(k),
                Some(seen) if seen == k => {}
                Some(_) => return Err("LDS outside compute: the LDS accesses use different lane strides"),
            }
            let mut words = Vec::new();
            for &(off, dwords) in &a.elements {
                let at = c.wrapping_add(off);
                if at % 4 != 0 {
                    return Err("LDS outside compute: an LDS access is not dword-aligned");
                }
                let q = (at / 4) as i64;
                words.extend(q..q + dwords as i64);
            }
            touched.push(words);
        }
        let Some(stride) = stride else { return Err("LDS outside compute: no LDS access") };
        let step = (stride / 4) as i64;
        let low = touched.iter().flatten().min().copied().unwrap_or(0);
        let high = touched.iter().flatten().max().copied().unwrap_or(0);
        if high - low + 1 > MAX_WORDS {
            return Err("LDS outside compute: the LDS words are too many for a per-thread array");
        }
        // two lanes reach one word only through a whole stride between two of these dwords, the
        // same access's own dwords included (a 128-bit access narrower than the stride is two
        // lanes' words): dword x of lane l against dword y of lane l' is one word when
        // x + step · (l - l') = y with |l - l'| < wave_lanes
        for a in &touched {
            for b in &touched {
                for &x in a {
                    for &y in b {
                        let gap = y - x;
                        if gap != 0 && gap % step == 0 && (gap / step).abs() < wave_lanes as i64 {
                            return Err("LDS outside compute: lanes of a wave would touch the same LDS word");
                        }
                    }
                }
            }
        }
        let mut at = BTreeMap::new();
        for (a, words) in self.accesses.iter().zip(&touched) {
            at.insert(a.pc, words.iter().map(|&q| (q - low) as u32).collect::<Vec<u32>>());
        }
        Ok(Plan { words: (high - low + 1) as u32, at })
    }
}

/// The most dwords one thread's own array may hold: a per-lane slice of a real program is a
/// handful, and a large one would be scratch memory per pixel.
const MAX_WORDS: i64 = 256;

/// `k · v` for a value that is a constant multiple of the lane.
fn scale(v: Val, n: u32) -> Val {
    norm(match v {
        Val::Const(c) => Val::Const(c.wrapping_shl(n)),
        Val::Lane(k, c) => Val::Lane(k.wrapping_shl(n), c.wrapping_shl(n)),
        Val::LaneBase(k) => Val::LaneBase(k.wrapping_shl(n)),
        Val::Uniform => Val::Uniform,
        Val::Other => Val::Other,
    })
}

fn mul(a: Val, b: Val) -> Val {
    use Val::*;
    norm(match (a, b) {
        (Const(x), Const(y)) => Const(x.wrapping_mul(y)),
        (Const(x), Lane(k, c)) | (Lane(k, c), Const(x)) => Lane(k.wrapping_mul(x), c.wrapping_mul(x)),
        (Const(x), LaneBase(k)) | (LaneBase(k), Const(x)) => LaneBase(k.wrapping_mul(x)),
        (Uniform, Const(_)) | (Const(_), Uniform) | (Uniform, Uniform) => Uniform,
        _ => Other,
    })
}

fn add(a: Val, b: Val) -> Val {
    use Val::*;
    norm(match (a, b) {
        (Const(x), Const(y)) => Const(x.wrapping_add(y)),
        (Const(y), Lane(k, c)) | (Lane(k, c), Const(y)) => Lane(k, c.wrapping_add(y)),
        (Lane(k1, c1), Lane(k2, c2)) => Lane(k1.wrapping_add(k2), c1.wrapping_add(c2)),
        (Lane(k, _), Uniform) | (Uniform, Lane(k, _)) => LaneBase(k),
        (Lane(k1, _), LaneBase(k2)) | (LaneBase(k2), Lane(k1, _)) => LaneBase(k1.wrapping_add(k2)),
        (LaneBase(k1), LaneBase(k2)) => LaneBase(k1.wrapping_add(k2)),
        (LaneBase(k), Const(_)) | (Const(_), LaneBase(k)) | (LaneBase(k), Uniform) | (Uniform, LaneBase(k)) => LaneBase(k),
        (Uniform, Const(_)) | (Const(_), Uniform) | (Uniform, Uniform) => Uniform,
        _ => Other,
    })
}

fn neg(v: Val) -> Val {
    match v {
        Val::Const(c) => Val::Const(c.wrapping_neg()),
        Val::Lane(k, c) => Val::Lane(k.wrapping_neg(), c.wrapping_neg()),
        Val::LaneBase(k) => Val::LaneBase(k.wrapping_neg()),
        v => v,
    }
}

fn norm(v: Val) -> Val {
    match v {
        Val::Lane(0, c) => Val::Const(c),
        Val::LaneBase(0) => Val::Uniform,
        v => v,
    }
}

/// M0's constant and the instruction that sets it: the program writes the scalar once, with
/// `s_mov_b32 m0, <constant>`. None otherwise (never written, written more than once, or from
/// a register).
fn m0_of(insts: &[Decoded]) -> Option<(usize, u32)> {
    let mut sites = Vec::new();
    for (i, d) in insts.iter().enumerate() {
        for o in d.ienc.operands.iter().filter(|o| o.output && o.ty == "OPR_SDST") {
            let Some(field) = o.field else { continue };
            if rdna2::field_value(d.enc, &d.words, field) == Some(124) {
                sites.push(i);
            }
        }
    }
    if sites.len() != 1 {
        return None;
    }
    let d = &insts[sites[0]];
    if d.inst.name != "S_MOV_B32" {
        return None;
    }
    let code = rdna2::field_value(d.enc, &d.words, "SSRC0")?;
    let value = match code {
        125 => 0,
        128..=192 => (code - 128) as u32,
        193..=208 => 192u32.wrapping_sub(code as u32),
        255 => d.literal?,
        _ => return None,
    };
    Some((sites[0], value))
}

/// The (dwords, offset stride in bytes, two elements?) shape of a plain LDS read or write, as
/// the emitter's own switch over the mnemonics reads it.
pub(super) fn rw_form(name: &str) -> Option<(u32, u64, bool)> {
    Some(match name {
        "ds_read_b32" | "ds_write_b32" => (1, 1, false),
        "ds_read_b64" | "ds_write_b64" => (2, 1, false),
        "ds_read_b96" | "ds_write_b96" => (3, 1, false),
        "ds_read_b128" | "ds_write_b128" => (4, 1, false),
        "ds_read2_b32" | "ds_write2_b32" => (1, 4, true),
        "ds_read2_b64" | "ds_write2_b64" => (2, 8, true),
        "ds_read2st64_b32" | "ds_write2st64_b32" => (1, 256, true),
        "ds_read2st64_b64" | "ds_write2st64_b64" => (2, 512, true),
        _ => return None,
    })
}

impl Scan<'_> {
    /// The one census line of this program: what it issues, the address shapes, and whether
    /// the lowering would take it.
    pub(super) fn line(&self, stage: &str, hash: u64, plan: &Result<Plan, &'static str>, with: u64, seen: u64) -> String {
        let mut names: Vec<String> = self.mnemonics.iter().map(|(n, c)| format!("{n} {c}")).collect();
        if names.len() > 4 {
            let more = names.len() - 4;
            names.truncate(4);
            names.push(format!("and {more} more"));
        }
        let count = |pick: fn(&Access) -> bool| self.accesses.iter().filter(|a| pick(a)).count();
        let mut shapes = Vec::new();
        for (label, n) in [
            ("addtid", count(|a| a.addtid)),
            ("lane-const", count(|a| !a.addtid && matches!(a.base, Val::Lane(_, _)))),
            ("lane-base", count(|a| !a.addtid && matches!(a.base, Val::LaneBase(_)))),
            ("uniform", count(|a| !a.addtid && matches!(a.base, Val::Const(_) | Val::Uniform))),
            ("other", count(|a| !a.addtid && matches!(a.base, Val::Other))),
        ] {
            if n > 0 {
                shapes.push(format!("{label} {n}"));
            }
        }
        let verdict = match plan {
            Ok(p) => format!("lane-private yes ({} dword(s) per thread)", p.words),
            Err(why) => format!("lane-private no ({})", why.trim_start_matches("LDS outside compute: ")),
        };
        format!(
            "{stage} {hash:016x}: {} LDS op(s) [{}], s_barrier {}, addresses [{}], {verdict}; {with} of {seen} VS/PS programs use LDS",
            self.accesses.len(),
            names.join(", "),
            if self.barrier { "yes" } else { "no" },
            shapes.join(", ")
        )
    }
}
