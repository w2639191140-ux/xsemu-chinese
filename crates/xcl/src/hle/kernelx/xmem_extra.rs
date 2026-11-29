//! The rest of `xmem.h`: the title's Win32 heap, heap names and tracking hooks, the option
//! store, tags, the physical memory layout, the allocator tuning knobs and write watch.
//!
//! A title that links xmem.lib imports these through kernelx.dll, the HLE module that stands
//! for the console's kernel. Nothing here is GDK code: each function reimplements the documented
//! contract on the host. Where the console has hardware XCL does not model (an Anaconda
//! Advanced's separate fast-memory band) the answer is the honest one rather than a guessed
//! number, and what the host cannot measure is zero.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation as fnd;
use windows_sys::Win32::System::Memory as mem;
use windows_sys::Win32::System::SystemServices::PROCESS_HEAP_REGION;

type HANDLE = *mut c_void;
type BOOL = i32;

/// The heap flags of `XMemCreateWin32Heap`.
const XMEM_HEAP_DEFAULT: u64 = 0;
const XMEM_HEAP_TOOL: u64 = 1;
const XMEM_HEAP_INPLACE: u64 = 2;
const XMEM_HEAP_64K_PAGES: u64 = 4;

// ---------------------------------------------------------------------------------------
// Tags
// ---------------------------------------------------------------------------------------

/// The 6-bit alphabet `XMemMakeTag` packs: A-Z, a-z, 0-9, `$`, and `*` for a character it does
/// not take. The header does not give the alphabet (only what a tag may contain), so this
/// packing is our own and only our own round trip is guaranteed.
const TAG_ALPHABET: [u8; 64] = *b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789$*";

fn tag_code(c: u8) -> u64 {
    match c {
        b'A'..=b'Z' => u64::from(c - b'A'),
        b'a'..=b'z' => u64::from(c - b'a') + 26,
        b'0'..=b'9' => u64::from(c - b'0') + 52,
        b'$' => 62,
        _ => 63,
    }
}

/// The 24-bit tag of a four-character code, in the upper 24 bits of the 64-bit result. The code's
/// first character is its lowest byte, as a multi-character constant is on the console.
pub fn make_tag(code: u32) -> u64 {
    let packed = code.to_le_bytes().into_iter().fold(0u64, |acc, c| acc << 6 | tag_code(c));
    packed << 40
}

/// The four characters of a tag `make_tag` made (`*` where the code had no alphabet character).
pub(crate) fn tag_chars(tag: u64) -> [u8; 4] {
    let packed = ((tag >> 40) & 0xFF_FFFF) as usize;
    std::array::from_fn(|i| TAG_ALPHABET[(packed >> (18 - 6 * i)) & 0x3F])
}

/// `ULONGLONG XMemMakeTag(UINT32 Tag)`: the tag a title ORs into XMemFlags so an allocation, and
/// a leak of it, names its owner. Bits 40-63; the lower 40 stay clear for the flags.
pub unsafe extern "system" fn XMemMakeTag(tag: u32) -> u64 {
    let made = make_tag(tag);
    crate::xlog_trace!("XMemMakeTag: {:?} -> {made:#x}", String::from_utf8_lossy(&tag_chars(made)));
    made
}

// ---------------------------------------------------------------------------------------
// The title heap
// ---------------------------------------------------------------------------------------

/// `XCL_TITLE_HEAP=1` creates the title heap. The default is no heap: a title that calls
/// HeapAlloc on what XMemGetTitleHeap gave it needs a real heap handle, but a real heap also
/// changes what a title sees from XMemAlloc's CPU memory, so the switch is the title's choice.
fn title_heap_enabled() -> bool {
    std::env::var("XCL_TITLE_HEAP").is_ok_and(|v| v.trim() == "1")
}

static TITLE_HEAP: OnceLock<usize> = OnceLock::new();

/// The title heap's handle, 0 when the title has none. Created lazily on the first call, then
/// the same handle for the process's life, which is what the console promises.
pub fn title_heap() -> usize {
    *TITLE_HEAP.get_or_init(|| {
        if !title_heap_enabled() {
            crate::xlog_info!("XMemGetTitleHeap: no title heap yet (XCL_TITLE_HEAP=1 creates one on demand)");
            return 0;
        }
        let h = unsafe { mem::HeapCreate(0, 0, 0) };
        if h.is_null() {
            crate::xlog_warn!("XMemGetTitleHeap: HeapCreate failed ({})", unsafe { fnd::GetLastError() });
            return 0;
        }
        crate::xlog_info!("XMemGetTitleHeap: the title heap is {h:p} (XCL_TITLE_HEAP=1)");
        h as usize
    })
}

/// `PVOID XMemGetTitleHeap(void)`: the heap a title allocated from, or NULL when it has none.
pub unsafe extern "system" fn XMemGetTitleHeap() -> *mut c_void {
    title_heap() as *mut c_void
}

/// `HANDLE XMemCreateWin32Heap(ULONGLONG HeapFlags, PVOID baseAddress)`: a private heap from the
/// host. DEFAULT, TOOL and 64K_PAGES all give a Windows heap (the tools partition is not there –
/// XMemIsToolsMemAvailable is 0 – and Windows' heaps have no 64 KiB page mode); INPLACE is
/// refused because a Windows heap cannot be placed at a fixed address, and an address is
/// exactly what that flag requires.
pub unsafe extern "system" fn XMemCreateWin32Heap(flags: u64, base: *mut c_void) -> HANDLE {
    let known = matches!(flags, XMEM_HEAP_DEFAULT | XMEM_HEAP_TOOL | XMEM_HEAP_INPLACE | XMEM_HEAP_64K_PAGES);
    if !known || flags == XMEM_HEAP_INPLACE || !base.is_null() {
        fnd::SetLastError(fnd::ERROR_INVALID_PARAMETER);
        return std::ptr::null_mut();
    }
    let h = mem::HeapCreate(0, 0, 0);
    if h.is_null() {
        return h;
    }
    crate::xlog_debug!("XMemCreateWin32Heap: flags {flags} -> {h:p}");
    h
}

// ---------------------------------------------------------------------------------------
// Heap names and tracking hooks
// ---------------------------------------------------------------------------------------

/// The names titles give their heaps, by handle: at most 8 characters, the documented limit.
static HEAP_NAMES: Mutex<BTreeMap<usize, Vec<u8>>> = Mutex::new(BTreeMap::new());

/// `BOOL XMemSetWin32HeapName(HANDLE Heap, PCSTR Buffer, SIZE_T SizeOfBuffer)`: remembers the
/// name for XMemGetWin32HeapName and logs. Longer names are truncated at 8 characters, as the
/// documentation says; a name need not be terminated inside the buffer.
pub unsafe extern "system" fn XMemSetWin32HeapName(heap: HANDLE, buffer: *const u8, size: usize) -> BOOL {
    if heap.is_null() || buffer.is_null() || size == 0 {
        fnd::SetLastError(fnd::ERROR_INVALID_PARAMETER);
        return 0;
    }
    let bytes = std::slice::from_raw_parts(buffer, size);
    let len = bytes.iter().position(|&b| b == 0).unwrap_or(size).min(8);
    HEAP_NAMES.lock().unwrap().insert(heap as usize, bytes[..len].to_vec());
    crate::xlog_debug!("XMemSetWin32HeapName: {heap:p} is {:?}", String::from_utf8_lossy(&bytes[..len]));
    1
}

/// `BOOL XMemGetWin32HeapName(HANDLE Heap, PSTR Buffer, SIZE_T SizeOfBuffer, PSIZE_T ReturnLength)`:
/// copies the name with the Win32 buffer contract – the length always comes back including the
/// terminator, so a caller that got ERROR_INSUFFICIENT_BUFFER can size its buffer and ask again.
/// A heap without a name reads back as the empty string.
pub unsafe extern "system" fn XMemGetWin32HeapName(heap: HANDLE, buffer: *mut u8, size: usize, returned: *mut usize) -> BOOL {
    if heap.is_null() {
        fnd::SetLastError(fnd::ERROR_INVALID_PARAMETER);
        return 0;
    }
    let name = HEAP_NAMES.lock().unwrap().get(&(heap as usize)).cloned().unwrap_or_default();
    let needed = name.len() + 1;
    if !returned.is_null() {
        *returned = needed;
    }
    if buffer.is_null() || size < needed {
        fnd::SetLastError(fnd::ERROR_INSUFFICIENT_BUFFER);
        return 0;
    }
    std::ptr::copy_nonoverlapping(name.as_ptr(), buffer, name.len());
    *buffer.add(name.len()) = 0;
    1
}

/// The title's heap-tracking callbacks (alloc, realloc, free). They are kept and never called:
/// XCL does not route the host's heap through them, and a callback that is not called cannot
/// report allocations it did not see.
static TRACK_HOOKS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

/// `VOID XMemSetWin32HeapTrackingHooks(AllocRoutine, ReAllocRoutine, FreeRoutine)`
pub unsafe extern "system" fn XMemSetWin32HeapTrackingHooks(alloc: usize, realloc: usize, free: usize) {
    TRACK_HOOKS[0].store(alloc, Ordering::Release);
    TRACK_HOOKS[1].store(realloc, Ordering::Release);
    TRACK_HOOKS[2].store(free, Ordering::Release);
}

// ---------------------------------------------------------------------------------------
// Options
// ---------------------------------------------------------------------------------------

/// `XMEM_OPTION { XMEM_OPTIONS Option; union { BOOL Bool; UINT64 Int; PVOID Pointer; } u; }`: the
/// enum, four bytes of padding, and the 8-byte union at +8, so 16 bytes passed by value.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct XMemOption {
    pub option: u32,
    pub value: u64,
}

/// Option values by option number. 1-7 are BOOL, 8 is the tag tree's size in MiB, 9 is a BOOL.
static OPTIONS: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];

/// `void XMemSetOption(XMEM_OPTION option)`: the options change how the console's own XMem
/// heaps behave (page size, demotion, validation, trap-on-use-after-free). XCL's allocator is
/// the host's and has none of those knobs, so a setting is remembered for the title that reads
/// back what it set and changes nothing else.
pub unsafe extern "system" fn XMemSetOption(option: XMemOption) {
    let i = option.option as usize;
    if i == 0 || i >= OPTIONS.len() {
        crate::xlog_debug!("XMemSetOption: unknown option {:#x} = {:#x}", option.option, option.value);
        return;
    }
    OPTIONS[i].store(option.value, Ordering::Relaxed);
}

#[cfg(test)]
fn option_value(option: u32) -> u64 {
    OPTIONS.get(option as usize).map_or(0, |v| v.load(Ordering::Relaxed))
}

// ---------------------------------------------------------------------------------------
// Physical memory layout
// ---------------------------------------------------------------------------------------

/// `XMEM_PHYSICAL_MEMORY_LAYOUT`: the lowest page number a title can get from
/// XMemAllocatePhysicalPages, and the lowest one that is GPU-optimal.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct XMemPhysicalMemoryLayout {
    pub lowest_page_number: usize,
    pub lowest_page_number_gpu_optimal_bandwidth: usize,
}

/// Page numbers count 4 KiB frames and 0 means "none" (as on the console), so the first page
/// `XMemAllocatePhysicalPages` hands out is `physical::page_number(0)` = 16.
const FIRST_PAGE: usize = 16;

static LAYOUT: OnceLock<XMemPhysicalMemoryLayout> = OnceLock::new();

/// XCL gives physical pages from one host pool, so every page it hands out is GPU-optimal and
/// both figures are the same; the console's separate fast band (higher on an Anaconda Advanced)
/// is not modelled, and a made-up band would only mislead a title sizing a fast pool. The values
/// never change, as the contract promises.
fn physical_layout() -> &'static XMemPhysicalMemoryLayout {
    LAYOUT.get_or_init(|| XMemPhysicalMemoryLayout { lowest_page_number: FIRST_PAGE, lowest_page_number_gpu_optimal_bandwidth: FIRST_PAGE })
}

/// `BOOL XMemGetPhysicalMemoryLayout(PXMEM_PHYSICAL_MEMORY_LAYOUT)`
pub unsafe extern "system" fn XMemGetPhysicalMemoryLayout(layout: *mut XMemPhysicalMemoryLayout) -> BOOL {
    if layout.is_null() {
        fnd::SetLastError(fnd::ERROR_INVALID_PARAMETER);
        return 0;
    }
    *layout = *physical_layout();
    1
}

// ---------------------------------------------------------------------------------------
// Allocator tuning
// ---------------------------------------------------------------------------------------

/// The allocator's tuning per memory type and heap class: what the title set, so it reads back
/// what it set. XCL's allocator has no per-class hysteresis to tune.
static HYSTERESIS: Mutex<Vec<(u64, usize)>> = Mutex::new(Vec::new());

fn hysteresis_key(mem_type: u32, large: BOOL) -> u64 {
    u64::from(mem_type) << 1 | u64::from(large != 0)
}

/// `BOOL XMemSetAllocationHysteresis(DWORD MemType, BOOL LargeHeap, SIZE_T Size)`
pub unsafe extern "system" fn XMemSetAllocationHysteresis(mem_type: u32, large: BOOL, size: usize) -> BOOL {
    let key = hysteresis_key(mem_type, large);
    let mut h = HYSTERESIS.lock().unwrap();
    match h.iter_mut().find(|(k, _)| *k == key) {
        Some((_, v)) => *v = size,
        None => h.push((key, size)),
    }
    1
}

/// `SIZE_T XMemGetAllocationHysteresis(DWORD MemType, BOOL LargeHeap)`: 0 when never set.
pub unsafe extern "system" fn XMemGetAllocationHysteresis(mem_type: u32, large: BOOL) -> usize {
    let key = hysteresis_key(mem_type, large);
    HYSTERESIS.lock().unwrap().iter().find(|(k, _)| *k == key).map_or(0, |&(_, v)| v)
}

/// `BOOL XMemPreallocateFreeSpace(DWORD MemType, BOOL LargeHeap)`: the console's allocator can
/// page in a heap class's worth of free space up front. The host allocator has no free list to
/// prepare, so this succeeds without doing anything; the allocation that follows still succeeds
/// or fails on its own.
pub unsafe extern "system" fn XMemPreallocateFreeSpace(_mem_type: u32, _large: BOOL) -> BOOL {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| crate::xlog_debug!("XMemPreallocateFreeSpace: nothing to preallocate (host allocator)"));
    1
}

/// `XMEM_HEAP_STATISTICS`: 0x20 bytes (4 + 4 + 8 + 8 + 4 + 4, no trailing padding in C).
/// (A caller built against an older GDK may pass 0x28; only what this one has is written.)
#[repr(C)]
#[derive(Clone, Copy)]
pub struct XMemHeapStatistics {
    pub dw_size: u32,
    pub dw_page_group_size: u32,
    pub dw_maximum_allocated_size: usize,
    pub dw_minimum_free_depth: usize,
    pub dw_allocation_count: u32,
    pub dw_free_count: u32,
}

/// `BOOL XMemGetAllocationStatistics(DWORD MemType, BOOL LargeHeap, PXMEM_HEAP_STATISTICS)`:
/// XCL counts no per-memory-type heap figures, so the structure comes back sized and zeroed
/// rather than invented. `dwSize` is the caller's buffer size and only that many bytes are
/// touched: older GDK structures are shorter, and zeroing past a caller's buffer has crashed a
/// title here before (XMemGetWorkingSetStatistics).
pub unsafe extern "system" fn XMemGetAllocationStatistics(_mem_type: u32, _large: BOOL, stats: *mut XMemHeapStatistics) -> BOOL {
    if stats.is_null() {
        fnd::SetLastError(fnd::ERROR_INVALID_PARAMETER);
        return 0;
    }
    let size = std::mem::size_of::<XMemHeapStatistics>();
    let n = match (*stats).dw_size as usize {
        0 => size,
        v => v.min(size),
    };
    if n < 4 {
        fnd::SetLastError(fnd::ERROR_INVALID_PARAMETER);
        return 0;
    }
    std::ptr::write_bytes(stats as *mut u8, 0, n);
    (*stats).dw_size = size as u32;
    1
}

// ---------------------------------------------------------------------------------------
// Win32 heap statistics
// ---------------------------------------------------------------------------------------

/// `WIN32_HEAP_STATISTICS`: both figures are SIZE_T and the six reserved words follow, so 64
/// bytes.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Win32HeapStatistics {
    pub segment_commit_size: usize,
    pub large_alloc_commit_size: usize,
    pub reserved: [usize; 6],
}

/// The committed bytes of a heap: HeapSummary where the host has it, else the committed size of
/// each region from HeapWalk. Wine's kernel32 exports HeapSummary as an unimplemented stub that
/// aborts the process when called, and its HeapWalk works, so Wine gets the walk.
unsafe fn heap_commit(heap: HANDLE) -> Option<usize> {
    if !crate::util::under_wine() {
        let mut s: mem::HEAP_SUMMARY = std::mem::zeroed();
        s.cb = std::mem::size_of::<mem::HEAP_SUMMARY>() as u32;
        if mem::HeapSummary(heap, 0, &mut s) != 0 {
            return Some(s.cbCommitted);
        }
    }
    let mut entry: mem::PROCESS_HEAP_ENTRY = std::mem::zeroed();
    let mut total = 0usize;
    while mem::HeapWalk(heap, &mut entry) != 0 {
        if u32::from(entry.wFlags) & PROCESS_HEAP_REGION != 0 {
            total = total.saturating_add(entry.Anonymous.Region.dwCommittedSize as usize);
        }
    }
    (fnd::GetLastError() == fnd::ERROR_NO_MORE_ITEMS).then_some(total)
}

/// `BOOL XMemGetWin32HeapStatistics(HANDLE Heap, PWIN32_HEAP_STATISTICS Statistics)`: the heap's
/// committed bytes, the figure SegmentCommitSize describes. LargeAllocCommitSize stays 0: neither
/// the summary nor the walk splits the blocks Windows services with VirtualAlloc from the rest,
/// and a guessed split is worse than none.
pub unsafe extern "system" fn XMemGetWin32HeapStatistics(heap: HANDLE, stats: *mut Win32HeapStatistics) -> BOOL {
    if heap.is_null() || stats.is_null() {
        fnd::SetLastError(fnd::ERROR_INVALID_PARAMETER);
        return 0;
    }
    std::ptr::write_bytes(stats as *mut u8, 0, std::mem::size_of::<Win32HeapStatistics>());
    let Some(committed) = heap_commit(heap) else { return 0 };
    (*stats).segment_commit_size = committed;
    1
}

// ---------------------------------------------------------------------------------------
// Write watch
// ---------------------------------------------------------------------------------------

/// `UINT XMemGetWriteWatch(DWORD dwFlags, PVOID BaseAddress, SIZE_T RegionSize, PVOID* Addresses,
/// ULONG_PTR* Count, LPDWORD Granularity)`: the host's GetWriteWatch over the addresses the
/// title allocated, whose graphics memory XCL reserves with MEM_WRITE_WATCH (XMemAllocDefault).
/// Nothing is remapped or reinterpreted here: a range Windows does not watch fails as Windows
/// fails it, with ERROR_INVALID_PARAMETER.
pub unsafe extern "system" fn XMemGetWriteWatch(flags: u32, base: *const c_void, size: usize, addresses: *mut *mut c_void, count: *mut usize, granularity: *mut u32) -> u32 {
    if base.is_null() || addresses.is_null() || count.is_null() {
        fnd::SetLastError(fnd::ERROR_INVALID_PARAMETER);
        return u32::MAX;
    }
    mem::GetWriteWatch(flags, base, size, addresses, count, granularity)
}

/// `UINT XMemResetWriteWatch(PVOID BaseAddress, SIZE_T RegionSize)`: forget the writes Windows
/// has recorded in the range, 0 on success as GetWriteWatch reports success.
pub unsafe extern "system" fn XMemResetWriteWatch(base: *mut c_void, size: usize) -> u32 {
    if base.is_null() {
        fnd::SetLastError(fnd::ERROR_INVALID_PARAMETER);
        return u32::MAX;
    }
    mem::ResetWriteWatch(base, size)
}

/// `BOOL XMemResumeWriteWatch(void)`: nothing here pauses write watch – the host tracks writes
/// for as long as the range exists – so resuming succeeds.
pub unsafe extern "system" fn XMemResumeWriteWatch() -> BOOL {
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_round_trip_covers_the_alphabet() {
        for (i, &c) in TAG_ALPHABET.iter().enumerate() {
            let code = u32::from_le_bytes([c; 4]);
            let tag = make_tag(code);
            assert_eq!(tag & 0xFF_FFFF_FFFF, 0, "the tag sits in the upper 24 bits");
            assert_eq!(tag_chars(tag), [c; 4], "alphabet code {i}");
        }
        // position matters: the code's first character is the tag's top six bits
        let mixed = make_tag(u32::from_le_bytes(*b"Az9$"));
        assert_eq!(tag_chars(mixed), *b"Az9$");
        assert_eq!(mixed >> 40, 0b000000_110011_111101_111110);
        // a character outside the alphabet reads back as '*'
        let invalid = make_tag(u32::from_le_bytes(*b"!a \x80"));
        assert_eq!(tag_chars(invalid), *b"*a**");
    }

    #[test]
    fn win32_heap_name_buffer_contract() {
        let heap = 0x1234usize as HANDLE;
        let mut out = [0u8; 16];
        let mut n = 0usize;
        unsafe {
            assert_eq!(XMemSetWin32HeapName(heap, b"render\0".as_ptr(), 7), 1);
            assert_eq!(XMemGetWin32HeapName(heap, out.as_mut_ptr(), out.len(), &mut n), 1);
            assert_eq!((n, &out[..7]), (7, &b"render\0"[..]));
            // too small: FALSE, the error, and the length the caller needs (terminator included)
            let mut small = [0u8; 3];
            assert_eq!(XMemGetWin32HeapName(heap, small.as_mut_ptr(), small.len(), &mut n), 0);
            assert_eq!((n, fnd::GetLastError()), (7, fnd::ERROR_INSUFFICIENT_BUFFER));
            // exactly enough fits
            let mut exact = [0u8; 7];
            assert_eq!(XMemGetWin32HeapName(heap, exact.as_mut_ptr(), exact.len(), &mut n), 1);
            assert_eq!(&exact, b"render\0");
            // the documented 8-character limit truncates a longer name
            assert_eq!(XMemSetWin32HeapName(heap, b"0123456789".as_ptr(), 10), 1);
            assert_eq!(XMemGetWin32HeapName(heap, out.as_mut_ptr(), out.len(), &mut n), 1);
            assert_eq!(&out[..9], b"01234567\0");
            // a name without a terminator inside its buffer, and a heap never named
            assert_eq!(XMemSetWin32HeapName(heap, b"abc".as_ptr(), 3), 1);
            assert_eq!(XMemGetWin32HeapName(heap, out.as_mut_ptr(), out.len(), &mut n), 1);
            assert_eq!(&out[..4], b"abc\0");
            let other = 0x5678usize as HANDLE;
            assert_eq!(XMemGetWin32HeapName(other, out.as_mut_ptr(), out.len(), &mut n), 1);
            assert_eq!((n, out[0]), (1, 0));
            // bad parameters
            assert_eq!(XMemSetWin32HeapName(std::ptr::null_mut(), b"x".as_ptr(), 1), 0);
            assert_eq!(fnd::GetLastError(), fnd::ERROR_INVALID_PARAMETER);
            assert_eq!(XMemGetWin32HeapName(std::ptr::null_mut(), out.as_mut_ptr(), out.len(), &mut n), 0);
            // a length-only query still reports what the caller needs
            assert_eq!(XMemGetWin32HeapName(heap, std::ptr::null_mut(), 0, &mut n), 0);
            assert_eq!(n, 4);
        }
    }

    #[test]
    fn hysteresis_is_remembered_per_memory_type_and_heap_class() {
        unsafe {
            assert_eq!(XMemGetAllocationHysteresis(3, 0), 0, "never set");
            assert_eq!(XMemSetAllocationHysteresis(3, 0, 0x40_000), 1);
            assert_eq!(XMemSetAllocationHysteresis(3, 1, 0x400_000), 1);
            assert_eq!(XMemGetAllocationHysteresis(3, 0), 0x40_000);
            assert_eq!(XMemGetAllocationHysteresis(3, 1), 0x400_000, "the heap class is part of the key");
            assert_eq!(XMemGetAllocationHysteresis(4, 0), 0, "another memory type keeps its own");
            assert_eq!(XMemSetAllocationHysteresis(3, 0, 0x80_000), 1);
            assert_eq!(XMemGetAllocationHysteresis(3, 0), 0x80_000, "a second set replaces the value");
            assert_eq!(XMemPreallocateFreeSpace(3, 1), 1);
        }
    }

    #[test]
    fn statistics_structures_have_their_gdk_sizes() {
        assert_eq!(std::mem::size_of::<Win32HeapStatistics>(), 64);
        // (4 + 4 + 8 + 8 + 4 + 4, eight-byte aligned: no padding after the last ULONG in C)
        assert_eq!(std::mem::size_of::<XMemHeapStatistics>(), 0x20);
        assert_eq!(std::mem::size_of::<XMemPhysicalMemoryLayout>(), 16);
        assert_eq!(std::mem::size_of::<XMemOption>(), 16);
    }

    #[test]
    fn physical_layout_is_nonzero_and_stable() {
        let mut a = XMemPhysicalMemoryLayout { lowest_page_number: 0, lowest_page_number_gpu_optimal_bandwidth: 0 };
        let mut b = a;
        unsafe {
            assert_eq!(XMemGetPhysicalMemoryLayout(&mut a), 1);
            assert_eq!(XMemGetPhysicalMemoryLayout(&mut b), 1);
            assert_eq!(XMemGetPhysicalMemoryLayout(std::ptr::null_mut()), 0, "a null structure is refused");
        }
        assert_eq!(
            (a.lowest_page_number, a.lowest_page_number_gpu_optimal_bandwidth),
            (b.lowest_page_number, b.lowest_page_number_gpu_optimal_bandwidth),
            "the layout never changes"
        );
        assert_ne!(a.lowest_page_number, 0, "page 0 means none in the page allocator");
        assert!(a.lowest_page_number_gpu_optimal_bandwidth >= a.lowest_page_number);
    }

    #[test]
    fn option_store_remembers_each_option() {
        unsafe {
            XMemSetOption(XMemOption { option: 4, value: 1 });
            XMemSetOption(XMemOption { option: 8, value: 256 });
            XMemSetOption(XMemOption { option: 9, value: 1 });
            XMemSetOption(XMemOption { option: 7, value: 1 });
            XMemSetOption(XMemOption { option: 0x1234, value: 7 });
        }
        assert_eq!(option_value(4), 1);
        assert_eq!(option_value(8), 256, "the tag tree size is an Int in MiB");
        assert_eq!(option_value(9), 1);
        assert_eq!(option_value(7), 1);
        assert_eq!(option_value(1), 0, "an option never set stays clear");
        assert_eq!(option_value(0x1234), 0, "an unknown option is dropped");
    }

    #[test]
    fn created_heaps_allocate_and_report_statistics() {
        unsafe {
            let h = XMemCreateWin32Heap(XMEM_HEAP_DEFAULT, std::ptr::null_mut());
            assert!(!h.is_null());
            let p = mem::HeapAlloc(h, 0, 0x4000);
            assert!(!p.is_null());
            *(p as *mut u64) = 0xABCD;
            let mut stats: Win32HeapStatistics = std::mem::zeroed();
            assert_eq!(XMemGetWin32HeapStatistics(h, &mut stats), 1, "the heap's committed bytes");
            assert!(stats.segment_commit_size >= 0x4000);
            assert_eq!(stats.large_alloc_commit_size, 0, "what neither the summary nor the walk splits stays 0");
            assert!(stats.reserved.iter().all(|&r| r == 0));
            assert_eq!(mem::HeapFree(h, 0, p), 1);
            assert_eq!(mem::HeapDestroy(h), 1);
            // the other flags still give a private heap; an in-place heap has no host equivalent
            for flags in [XMEM_HEAP_TOOL, XMEM_HEAP_64K_PAGES] {
                let h = XMemCreateWin32Heap(flags, std::ptr::null_mut());
                assert!(!h.is_null(), "flags {flags}");
                assert_eq!(mem::HeapDestroy(h), 1);
            }
            fnd::SetLastError(0);
            assert!(XMemCreateWin32Heap(XMEM_HEAP_INPLACE, 0x1_0000 as *mut c_void).is_null());
            assert_eq!(fnd::GetLastError(), fnd::ERROR_INVALID_PARAMETER);
            assert!(XMemCreateWin32Heap(XMEM_HEAP_DEFAULT, 0x1_0000 as *mut c_void).is_null(), "DEFAULT documents a null base");
            assert!(XMemCreateWin32Heap(8, std::ptr::null_mut()).is_null(), "an unknown flag");
        }
    }

    #[test]
    fn allocation_statistics_are_sized_and_zeroed_within_the_callers_buffer() {
        let mut stats: XMemHeapStatistics = unsafe { std::mem::zeroed() };
        stats.dw_size = 0x28;
        unsafe {
            assert_eq!(XMemGetAllocationStatistics(1, 0, &mut stats), 1);
            // the caller's 0x28 is larger than this GDK's structure: the answer is the size written
            assert_eq!((stats.dw_size, stats.dw_page_group_size), (0x20, 0));
            assert_eq!((stats.dw_maximum_allocated_size, stats.dw_minimum_free_depth), (0, 0));
            assert_eq!((stats.dw_allocation_count, stats.dw_free_count), (0, 0));
            assert_eq!(XMemGetAllocationStatistics(1, 0, std::ptr::null_mut()), 0);
        }
        // an older, shorter structure is only written up to the size its caller gives
        let mut short = [0xFFu8; 0x28];
        short[..4].copy_from_slice(&0x18u32.to_le_bytes());
        unsafe {
            assert_eq!(XMemGetAllocationStatistics(1, 0, short.as_mut_ptr() as *mut XMemHeapStatistics), 1);
        }
        assert_eq!(u32::from_le_bytes(short[..4].try_into().unwrap()), 0x20);
        assert!(short[4..0x18].iter().all(|&b| b == 0), "what the caller's size covers is zeroed");
        assert!(short[0x18..].iter().all(|&b| b == 0xFF), "beyond the caller's size: untouched");
    }

    #[test]
    fn write_watch_reports_a_written_page() {
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        unsafe {
            let p = mem::VirtualAlloc(std::ptr::null(), 0x1_0000, mem::MEM_COMMIT | mem::MEM_RESERVE | MEM_WRITE_WATCH, mem::PAGE_READWRITE);
            assert!(!p.is_null());
            let mut addresses = [std::ptr::null_mut(); 4];
            let mut n = addresses.len();
            let mut granularity = 0u32;
            assert_eq!(XMemGetWriteWatch(0, p, 0x1000, addresses.as_mut_ptr(), &mut n, &mut granularity), 0);
            assert_eq!((n, addresses[0]), (0, std::ptr::null_mut()), "nothing written yet");
            *(p as *mut u8) = 1;
            n = addresses.len();
            assert_eq!(XMemGetWriteWatch(0, p, 0x1000, addresses.as_mut_ptr(), &mut n, &mut granularity), 0);
            assert_eq!((n, addresses[0]), (1, p));
            assert_eq!(XMemResetWriteWatch(p, 0x1000), 0);
            n = addresses.len();
            assert_eq!(XMemGetWriteWatch(0, p, 0x1000, addresses.as_mut_ptr(), &mut n, &mut granularity), 0);
            assert_eq!(n, 0, "reset forgot the write");
            assert_eq!(XMemResumeWriteWatch(), 1);
            assert_eq!(XMemGetWriteWatch(0, std::ptr::null(), 0x1000, addresses.as_mut_ptr(), &mut n, &mut granularity), u32::MAX);
            assert_eq!(fnd::GetLastError(), fnd::ERROR_INVALID_PARAMETER);
            assert_eq!(mem::VirtualFree(p, 0, mem::MEM_RELEASE), 1);
        }
    }
}
