//! The title's memory as the console counts it, for `XMemGetWorkingSetStatistics`
//! (GDK 261000, `xmem.h`, `XMEM_WORKING_SET_STATISTICS`).
//!
//! On the console the title's whole memory is one budget with a GPU-optimal-bandwidth part:
//! Series S Standard is 7,904 MiB of GPU-optimal bandwidth plus 94 MiB of standard bandwidth
//! (7,998 MiB), Advanced 8,032 + 540 (8,572); Series X Standard is 10,208 MiB of GPU-optimal
//! bandwidth, Advanced adds 3,104 MiB of standard (GDK 261000, "Configuring memory for your
//! title and dev kit"). What the console reports is the title's own charge — its CPU heap, the
//! memory it asked XCL for, and the GPU memory the driver holds for it — never this process's
//! whole commit, which would bill the title for XCL's compiles and caches.
//!
//! The ledger takes each charge this process can see the title make, once:
//! * the memory recorded in [`crate::memmap`]: the title's own `VirtualAlloc` reservations and
//!   commits, its page views and physical pages, unified memory and the sparse windows;
//! * the title's `XMemAlloc` heap blocks ([`super::xmem_heap_bytes`]);
//! * the graphics memory the driver's allocator holds: live title heaps and committed resources
//!   ([`d3d_created`]), and `XMemAlloc`/`XMemVirtualAlloc` graphics blocks outside the `memmap`
//!   record (unified memory and the sparse windows, charged by address here).
//!
//! The title's own CRT allocations (through its heap) are in none of these: `XMemGetTitleHeap`
//! answers NULL here (see `xmem_extra`), so a title falls back to the process heap, which it
//! shares with XCL. That part is left uncharged and named rather than billed by guess.
//!
//! Pools: on Series S one pool is chosen from — GPU-optimal memory fills first and the rest
//! spills into the standard part (the GDK ignores the bandwidth flags on Lockhart). On Series X
//! the GDK's defaults apply: graphics in GPU-optimal memory, everything else in standard.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// `XMEM_WORKING_SET_TITLE` … `XMEM_WORKING_SET_ALL` (GDK 261000, `xmem.h`): the partitions a
/// caller asks to have filled. `ALL` is their OR.
pub const WORKING_SET_TITLE: u32 = 0x2000_0001;
pub const WORKING_SET_TOOLS: u32 = 0x2000_0002;
pub const WORKING_SET_STACK: u32 = 0x2000_0004;
pub const WORKING_SET_KERNEL_POOL: u32 = 0x2000_0008;
pub const WORKING_SET_CPU_PTE: u32 = 0x2000_0010;
pub const WORKING_SET_ALL: u32 = WORKING_SET_TITLE | WORKING_SET_TOOLS | WORKING_SET_STACK | WORKING_SET_KERNEL_POOL | WORKING_SET_CPU_PTE;

/// `XMEM_WORKING_SET_STATISTICS`: 0x78 bytes, in the header's order.
#[repr(C)]
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub struct WorkingSet {
    pub game_limit: usize,
    pub game_used: usize,
    pub tools_limit: usize,
    pub tools_used: usize,
    pub stack_used: u32,
    pub game_allocated_physical_page_count: u32,
    pub gpu_optimal_bandwidth_limit: usize,
    pub gpu_optimal_bandwidth_used: usize,
    pub tools_gpu_optimal_bandwidth_limit: usize,
    pub tools_gpu_optimal_bandwidth_used: usize,
    pub kernel_pool_used: u32,
    pub kernel_pool_limit: u32,
    pub direct_storage_used: u32,
    pub frame_preserve_buffer_size: u32,
    pub game_used_peak: usize,
    pub gpu_page_table_size: u32,
    pub cpu_page_table_size: u32,
    pub reserved: [usize; 2],
}

impl WorkingSet {
    /// Copies the structure into a caller's buffer. The caller's structure is 0x78 bytes on this
    /// GDK; a title built against an older one passes its older, smaller structure, which is what
    /// `XCL_WS_STATS=legacy` (only the two fields that were always written) exists for.
    pub unsafe fn write_unaligned(&self, stats: *mut u8) {
        std::ptr::write_unaligned(stats as *mut WorkingSet, *self);
    }
}

/// What the console gives this title, in bytes, and whether the device is a Series S.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Budget {
    pub total: u64,
    pub gpu_optimal: u64,
    pub series_s: bool,
}

impl Budget {
    pub fn new(total: u64, gpu_optimal: u64, series_s: bool) -> Budget {
        Budget { total, gpu_optimal: gpu_optimal.min(total), series_s }
    }
}

/// How the figure splits between the two bandwidth pools (GDK 261000, "Configuring memory for
/// your title and dev kit"): on Lockhart the one pool fills in order; on Anaconda the GDK's
/// default puts graphics memory in the GPU-optimal part and everything else in standard.
pub fn split(total: u64, graphics: u64, budget: Budget) -> (u64, u64) {
    let gpu = if budget.series_s { total.min(budget.gpu_optimal) } else { graphics.min(budget.gpu_optimal).min(total) };
    (gpu, total - gpu)
}

/// The charges, always live: a release takes its own back.
#[derive(Default)]
struct Ledger {
    /// Graphics memory charged by address: `XMemAlloc`/`XMemVirtualAlloc` blocks outside the
    /// `memmap` record (unified memory, the sparse windows).
    graphics: BTreeMap<usize, u64>,
    /// Live title heaps and committed resources the driver holds, by object address.
    d3d: BTreeMap<usize, u64>,
    /// Physical pages the title allocated (`XMemAllocatePhysicalPages`), 64 KiB each.
    physical_pages: u64,
}

static LEDGER: Mutex<Ledger> = Mutex::new(Ledger { graphics: BTreeMap::new(), d3d: BTreeMap::new(), physical_pages: 0 });

/// The most the title has been charged at once, in bytes: kept here so a peak between two calls
/// of the statistics is not missed.
static PEAK: AtomicU64 = AtomicU64::new(0);

fn note_peak(bytes: u64) {
    let mut old = PEAK.load(Ordering::Relaxed);
    while bytes > old {
        match PEAK.compare_exchange_weak(old, bytes, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return,
            Err(actual) => old = actual,
        }
    }
}

/// A graphics block at `base` of `bytes` from a path the `memmap` record does not hold.
pub fn graphics_alloc(base: usize, bytes: u64) {
    LEDGER.lock().unwrap().graphics.insert(base, bytes);
    note_peak(charged());
}

/// The block at `base` is gone (released or decommitted), whatever path freed it.
pub fn graphics_free(base: usize) {
    if LEDGER.lock().unwrap().graphics.remove(&base).is_some() {
        note_peak(charged());
    }
}

/// A title heap or committed resource the driver made for the title.
pub fn d3d_created(obj: usize, bytes: u64) {
    LEDGER.lock().unwrap().d3d.insert(obj, bytes);
    note_peak(charged());
}

/// Its last reference went.
pub fn d3d_released(obj: usize) {
    if LEDGER.lock().unwrap().d3d.remove(&obj).is_some() {
        note_peak(charged());
    }
}

/// The title's physical pages: 64 KiB each, allocated and not freed.
pub fn set_physical_pages(pages: u64) {
    LEDGER.lock().unwrap().physical_pages = pages;
    note_peak(charged());
}

/// Bytes the ledger itself holds now: (graphics blocks, driver objects, everything charged).
fn charged() -> u64 {
    let g = LEDGER.lock().unwrap();
    g.graphics.values().copied().sum::<u64>() + g.d3d.values().copied().sum::<u64>()
}

/// What the title holds now, in bytes: (its whole charge, the graphics part, physical pages).
pub fn charged_title() -> (u64, u64, u64) {
    let (graphics, d3d, physical_pages) = {
        let g = LEDGER.lock().unwrap();
        (
            g.graphics.values().copied().sum::<u64>(),
            g.d3d.values().copied().sum::<u64>(),
            g.physical_pages,
        )
    };
    let virtual_bytes = crate::memmap::committed_bytes();
    let heap = super::xmem_heap_bytes() as u64;
    let total = virtual_bytes + heap + graphics + d3d;
    // (a `memmap` commit is not an event this ledger sees: the peak is taken whenever the figure
    // is asked for, so a query never answers a peak below what the title holds now)
    note_peak(total);
    (total, graphics + d3d, physical_pages)
}

/// The structure for `flags`, from the charges above and `budget`.
pub fn snapshot(flags: u32, budget: Budget) -> WorkingSet {
    let (total, graphics, physical_pages) = charged_title();
    let (gpu_used, _standard_used) = split(total, graphics, budget);
    let mut ws = WorkingSet {
        game_limit: budget.total.min(usize::MAX as u64) as usize,
        game_used: total.min(usize::MAX as u64) as usize,
        gpu_optimal_bandwidth_limit: budget.gpu_optimal.min(usize::MAX as u64) as usize,
        gpu_optimal_bandwidth_used: gpu_used.min(usize::MAX as u64) as usize,
        game_used_peak: PEAK.load(Ordering::Relaxed).max(total).min(usize::MAX as u64) as usize,
        game_allocated_physical_page_count: physical_pages.min(u32::MAX as u64) as u32,
        ..Default::default()
    };
    // The title's own figures are always answered: a caller that passes no flag still reads them
    // today (only those two fields were written), and answering less would be a regression.
    if flags & WORKING_SET_TOOLS != 0 {
        // no tooling runs in a game process (`XMEM_TOOL` allocations are not served): nothing
        ws.tools_limit = 0;
        ws.tools_used = 0;
        ws.tools_gpu_optimal_bandwidth_limit = 0;
        ws.tools_gpu_optimal_bandwidth_used = 0;
    }
    if flags & WORKING_SET_STACK != 0 {
        // the stacks are Windows threads' and are charged to the process, not split out here
        ws.stack_used = 0;
    }
    if flags & WORKING_SET_KERNEL_POOL != 0 {
        ws.kernel_pool_used = 0;
        ws.kernel_pool_limit = 0;
    }
    if flags & WORKING_SET_CPU_PTE != 0 {
        ws.cpu_page_table_size = 0;
    }
    ws
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The header's structure is 0x78 bytes with these offsets (GDK 261000, xmem.h:172-202).
    #[test]
    fn the_structure_is_the_headers_0x78_bytes_in_order() {
        use std::mem::{offset_of, size_of};
        assert_eq!(size_of::<WorkingSet>(), 0x78);
        assert_eq!(std::mem::align_of::<WorkingSet>(), 8);
        assert_eq!(offset_of!(WorkingSet, game_limit), 0x00);
        assert_eq!(offset_of!(WorkingSet, game_used), 0x08);
        assert_eq!(offset_of!(WorkingSet, tools_limit), 0x10);
        assert_eq!(offset_of!(WorkingSet, tools_used), 0x18);
        assert_eq!(offset_of!(WorkingSet, stack_used), 0x20);
        assert_eq!(offset_of!(WorkingSet, game_allocated_physical_page_count), 0x24);
        assert_eq!(offset_of!(WorkingSet, gpu_optimal_bandwidth_limit), 0x28);
        assert_eq!(offset_of!(WorkingSet, gpu_optimal_bandwidth_used), 0x30);
        assert_eq!(offset_of!(WorkingSet, tools_gpu_optimal_bandwidth_limit), 0x38);
        assert_eq!(offset_of!(WorkingSet, tools_gpu_optimal_bandwidth_used), 0x40);
        assert_eq!(offset_of!(WorkingSet, kernel_pool_used), 0x48);
        assert_eq!(offset_of!(WorkingSet, kernel_pool_limit), 0x4c);
        assert_eq!(offset_of!(WorkingSet, direct_storage_used), 0x50);
        assert_eq!(offset_of!(WorkingSet, frame_preserve_buffer_size), 0x54);
        assert_eq!(offset_of!(WorkingSet, game_used_peak), 0x58);
        assert_eq!(offset_of!(WorkingSet, gpu_page_table_size), 0x60);
        assert_eq!(offset_of!(WorkingSet, cpu_page_table_size), 0x64);
        assert_eq!(offset_of!(WorkingSet, reserved), 0x68);
    }

    /// The working-set flags are the header's, and ALL is their OR.
    #[test]
    fn the_working_set_flags_are_the_headers() {
        assert_eq!(WORKING_SET_TITLE, 0x2000_0001);
        assert_eq!(WORKING_SET_TOOLS, 0x2000_0002);
        assert_eq!(WORKING_SET_STACK, 0x2000_0004);
        assert_eq!(WORKING_SET_KERNEL_POOL, 0x2000_0008);
        assert_eq!(WORKING_SET_CPU_PTE, 0x2000_0010);
        assert_eq!(WORKING_SET_ALL, 0x2000_001F);
    }

    /// A Series S fills GPU-optimal memory first and spills the rest into the standard part
    /// (7,904 of 7,998 MiB, GDK 261000, system-memory-tooling.md).
    #[test]
    fn a_series_s_spills_from_the_gpu_optimal_part_into_the_standard_part() {
        let budget = Budget::new(7998 << 20, 7904 << 20, true);
        assert_eq!(split(0, 0, budget), (0, 0));
        assert_eq!(split(1000, 900, budget), (1000, 0));
        assert_eq!(split(7904 << 20, 1, budget), (7904 << 20, 0));
        assert_eq!(split((7904 << 20) + 94, 5, budget), (7904 << 20, 94));
        assert_eq!(split(8000 << 20, 0, budget), (7904 << 20, 96 << 20));
        // Advanced adds 128 MiB of GPU-optimal bandwidth to the pool
        let advanced = Budget::new(8572 << 20, 8032 << 20, true);
        assert_eq!(split(8040 << 20, 0, advanced), (8032 << 20, 8 << 20));
    }

    /// A Series X takes the GDK's defaults: graphics in GPU-optimal memory, the rest standard,
    /// and the GPU-optimal part never above its own limit.
    #[test]
    fn a_series_x_puts_graphics_in_the_gpu_optimal_part() {
        let budget = Budget::new(13312 << 20, 10208 << 20, false);
        assert_eq!(split(1000, 600, budget), (600, 400));
        assert_eq!(split(20000 << 20, 20000 << 20, budget), (10208 << 20, 9792 << 20));
        // Standard has no standard-bandwidth part at all: everything may be GPU-optimal
        let standard = Budget::new(10208 << 20, 10208 << 20, false);
        assert_eq!(split(1000, 600, standard), (600, 400));
        assert_eq!(standard.gpu_optimal, 10208 << 20);
    }

    /// A caller that asks for no partition at all still reads the title's own two figures, as it
    /// always could: answering less than before would be a regression, not a correction.
    #[test]
    fn a_snapshot_without_flags_still_answers_the_title_figures() {
        let ws = snapshot(0, Budget::new(7998 << 20, 7904 << 20, true));
        assert_eq!(ws.game_limit, 7998 << 20);
        assert!(ws.gpu_optimal_bandwidth_limit == 7904 << 20);
        assert!(ws.game_used <= 7998 << 20);
        assert_eq!(ws.tools_used, 0);
    }

    /// A structure full of partitions names itself: nothing of the tooling or kernel pool is
    /// invented, and the reserved words stay zero.
    #[test]
    fn a_snapshot_leaves_the_partitions_it_cannot_measure_at_zero() {
        let ws = snapshot(WORKING_SET_ALL, Budget::new(7998 << 20, 7904 << 20, true));
        assert_eq!(ws.tools_limit, 0);
        assert_eq!(ws.tools_used, 0);
        assert_eq!(ws.stack_used, 0);
        assert_eq!(ws.kernel_pool_used, 0);
        assert_eq!(ws.kernel_pool_limit, 0);
        assert_eq!(ws.cpu_page_table_size, 0);
        assert_eq!(ws.reserved, [0, 0]);
        assert_eq!(ws.game_limit, 7998 << 20);
        assert!(ws.game_used >= ws.gpu_optimal_bandwidth_used);
    }
}
