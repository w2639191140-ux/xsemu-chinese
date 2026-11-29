//! Memory at an address below 4 GiB, for `XALLOC_ATTRIBUTES::Address32BitMapping` (GDK 261000,
//! `xmem.h` bit 33, "forces allocation to get an address that's below 4GB (required by the GPU)").
//!
//! On the console such an allocation lands in the 2-4 GiB part of the graphics address space
//! (GDK 261000, "Xbox Series X|S graphics memory overview"), because a title may hand the GPU
//! such an address in a 32-bit field and truncating anything wider corrupts it. On this PC the
//! title's address is a real Windows address, so the requirement has to be met by Windows:
//! `VirtualAlloc2` with `MEM_ADDRESS_REQUIREMENTS` picks a free range in [2 GiB, 4 GiB).
//!
//! Only CPU-hosted allocations can be honoured: XCL's GPU-visible memory lives in the unified
//! memory windows, which sit far above 4 GiB (one window is 4 GiB by itself, and the console's
//! GPU address is `(address >> 32) & 3` plus the low 32 bits), so a graphics allocation keeps its
//! usual placement and the caller logs that its address is not what it asked for.

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use windows_sys::Win32::System::Memory as mem;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// The console's range for a 32-bit mapped allocation: 2 GiB to 4 GiB.
const LOWEST: usize = 0x8000_0000;
const HIGHEST: usize = 0x1_0000_0000;

/// The blocks handed out here: `XMemFreeDefault` frees them itself, whatever memtype they came
/// from, so it must not hand one to the process heap.
static BLOCKS: Mutex<BTreeSet<usize>> = Mutex::new(BTreeSet::new());

/// Whether this process can place memory below 4 GiB at all (`VirtualAlloc2` with an address
/// requirement is Windows 10 1803+; under Wine it may not answer).
static AVAILABLE: AtomicBool = AtomicBool::new(true);

/// A block of `size` bytes, `align`-aligned, below 4 GiB: its base, or `None` when Windows has no
/// room in the range (the caller falls back to its usual placement and says so once).
pub fn alloc(size: usize, align: usize) -> Option<*mut c_void> {
    if !AVAILABLE.load(Ordering::Relaxed) {
        return None;
    }
    let size = size.max(1);
    let align = align.max(0x1000).next_power_of_two().min(1 << 21);
    let mut req = mem::MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: LOWEST as *mut c_void,
        HighestEndingAddress: HIGHEST as *mut c_void,
        Alignment: align,
    };
    let mut param = mem::MEM_EXTENDED_PARAMETER {
        Anonymous1: mem::MEM_EXTENDED_PARAMETER_0 { _bitfield: mem::MemExtendedParameterAddressRequirements as u64 },
        Anonymous2: mem::MEM_EXTENDED_PARAMETER_1 { Pointer: std::ptr::from_mut(&mut req).cast() },
    };
    let q = unsafe {
        mem::VirtualAlloc2(
            GetCurrentProcess(),
            std::ptr::null(),
            size,
            mem::MEM_RESERVE | mem::MEM_COMMIT,
            mem::PAGE_READWRITE,
            &mut param,
            1,
        )
    };
    if q.is_null() {
        // (no answer from the API at all: stop asking for this process's life)
        if unsafe { windows_sys::Win32::Foundation::GetLastError() } == 120 {
            AVAILABLE.store(false, Ordering::Relaxed);
        }
        return None;
    }
    let base = q as usize;
    if !(LOWEST..HIGHEST).contains(&base) {
        // (a Windows that ignored the requirement: give the memory back rather than lie)
        unsafe { mem::VirtualFree(q, 0, mem::MEM_RELEASE) };
        return None;
    }
    BLOCKS.lock().unwrap().insert(base);
    crate::memmap::reserved(base, size);
    crate::memmap::committed(base, size, mem::PAGE_READWRITE);
    Some(q)
}

/// Whether `p` is a block from here: then `free` takes it back and answers `true`.
pub fn free(p: *mut c_void) -> bool {
    let base = p as usize;
    if !BLOCKS.lock().unwrap().remove(&base) {
        return false;
    }
    crate::memmap::released(base);
    unsafe { mem::VirtualFree(p, 0, mem::MEM_RELEASE) != 0 }
}
