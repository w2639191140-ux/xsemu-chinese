//! The XAlloc/XMem constant table: `XALLOC_ATTRIBUTES`, `XMemFlags`, the allocation types and the
//! graphics protections, at the bit positions `xmem.h` (GDK 261000) gives them.
//!
//! The title hands these words straight to `XMemAlloc`/`XMemVirtualAlloc`, so a field read at the
//! wrong offset does not fail: it silently asks for a different allocation (video memory where a
//! CPU heap was meant, or another page grain). So the layout lives here once, and the tests pin
//! every field to the header.

/// `XALLOC_ATTRIBUTES`: object type 0-13, page size 14-15, allocator id 16-23, alignment 24-28,
/// memory type 29-32, `Address32BitMapping` 33. Bits 34-63 are reserved.
const OBJECT_TYPE_SHIFT: u32 = 0;
const OBJECT_TYPE_MASK: u64 = 0x3FFF;
const PAGE_SIZE_SHIFT: u32 = 14;
const PAGE_SIZE_MASK: u64 = 0x3;
const ALLOCATOR_ID_SHIFT: u32 = 16;
const ALLOCATOR_ID_MASK: u64 = 0xFF;
const ALIGNMENT_SHIFT: u32 = 24;
const ALIGNMENT_MASK: u64 = 0x1F;
const MEMORY_TYPE_SHIFT: u32 = 29;
const MEMORY_TYPE_MASK: u64 = 0xF;
const ADDRESS_32BIT_SHIFT: u32 = 33;

/// A decoded `XALLOC_ATTRIBUTES`.
///
/// The codes stay raw so that an undocumented value still round-trips through `encode`; `MemType`,
/// `PageSize` and `alignment_bytes` say what the documented ones mean.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XAllocAttrs {
    pub object_type: u32,
    pub page_size: u32,
    pub allocator_id: u32,
    pub alignment: u32,
    pub memory_type: u32,
    /// `Address32BitMapping`: the allocation must land below 4 GiB. The d3d12 driver asks for it
    /// on descriptor heaps and PSO memory.
    pub address_32bit: bool,
}

impl XAllocAttrs {
    pub fn decode(a: u64) -> XAllocAttrs {
        XAllocAttrs {
            object_type: ((a >> OBJECT_TYPE_SHIFT) & OBJECT_TYPE_MASK) as u32,
            page_size: ((a >> PAGE_SIZE_SHIFT) & PAGE_SIZE_MASK) as u32,
            allocator_id: ((a >> ALLOCATOR_ID_SHIFT) & ALLOCATOR_ID_MASK) as u32,
            alignment: ((a >> ALIGNMENT_SHIFT) & ALIGNMENT_MASK) as u32,
            memory_type: ((a >> MEMORY_TYPE_SHIFT) & MEMORY_TYPE_MASK) as u32,
            address_32bit: (a >> ADDRESS_32BIT_SHIFT) & 1 != 0,
        }
    }

    pub fn encode(self) -> u64 {
        (u64::from(self.object_type) & OBJECT_TYPE_MASK) << OBJECT_TYPE_SHIFT
            | (u64::from(self.page_size) & PAGE_SIZE_MASK) << PAGE_SIZE_SHIFT
            | (u64::from(self.allocator_id) & ALLOCATOR_ID_MASK) << ALLOCATOR_ID_SHIFT
            | (u64::from(self.alignment) & ALIGNMENT_MASK) << ALIGNMENT_SHIFT
            | (u64::from(self.memory_type) & MEMORY_TYPE_MASK) << MEMORY_TYPE_SHIFT
            | u64::from(self.address_32bit) << ADDRESS_32BIT_SHIFT
    }
}

/// `XALLOC_MEMORY_TYPE`: what the memory is for.
///
/// 0 is the CPU heap, which the GPU cannot see. 1-6 and 10-12 are mapped in the GPU's page tables,
/// so the GPU reads and writes them. 7-9 are PHYSICAL: page-locked CPU memory that the default
/// allocator routes to `XMemVirtualAlloc`, not video memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum MemType {
    HeapCacheable = 0,
    GraphicsWriteCombine = 1,
    GraphicsWriteCombineGpuReadonly = 2,
    GraphicsCacheable = 3,
    GraphicsCacheableNoncoherentGpuReadonly = 4,
    GraphicsCommandBufferWriteCombine = 5,
    GraphicsCommandBufferCacheable = 6,
    PhysicalCacheable = 7,
    PhysicalWriteCombine = 8,
    PhysicalUncached = 9,
    GraphicsGpuUncached = 10,
    GraphicsShaderCacheableNoncoherent = 11,
    GraphicsExecutableWriteCombine = 12,
}

impl MemType {
    /// The 13 documented types, in code order (`ALL[i].bits() == i`).
    pub const ALL: [MemType; 13] = [
        MemType::HeapCacheable,
        MemType::GraphicsWriteCombine,
        MemType::GraphicsWriteCombineGpuReadonly,
        MemType::GraphicsCacheable,
        MemType::GraphicsCacheableNoncoherentGpuReadonly,
        MemType::GraphicsCommandBufferWriteCombine,
        MemType::GraphicsCommandBufferCacheable,
        MemType::PhysicalCacheable,
        MemType::PhysicalWriteCombine,
        MemType::PhysicalUncached,
        MemType::GraphicsGpuUncached,
        MemType::GraphicsShaderCacheableNoncoherent,
        MemType::GraphicsExecutableWriteCombine,
    ];

    pub fn from_bits(bits: u32) -> Option<MemType> {
        Self::ALL.get(bits as usize).copied()
    }

    pub fn bits(self) -> u32 {
        self as u32
    }

    /// Types 1-6 and 10-12: mapped in the GPU's page tables.
    pub fn is_graphics(self) -> bool {
        matches!(self.bits(), 1..=6 | 10..=12)
    }

    /// Types 7-9: page-locked CPU memory, so the CPU and the GPU read it through the same pages.
    pub fn is_physical(self) -> bool {
        matches!(self, MemType::PhysicalCacheable | MemType::PhysicalWriteCombine | MemType::PhysicalUncached)
    }

    /// Type 0: the common heap, CPU only.
    pub fn is_cpu_only(self) -> bool {
        self == MemType::HeapCacheable
    }

    /// Types 5 and 6: memory holding command buffers the GPU executes.
    pub fn is_command_buffer(self) -> bool {
        matches!(self, MemType::GraphicsCommandBufferWriteCombine | MemType::GraphicsCommandBufferCacheable)
    }

    /// Type 11: memory placed for the shader stages' own caches.
    pub fn is_shader_memory(self) -> bool {
        self == MemType::GraphicsShaderCacheableNoncoherent
    }
}

/// `XALLOC_PAGESIZE`: the page grain an allocation asks for.
///
/// `MEM_4MB_PAGES` is #undef'd in this GDK, so code 3 names no size: 4 MiB pages do not exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum PageSize {
    FourKiB = 0,
    SixtyFourKiB = 1,
    TwoMiB = 2,
}

impl PageSize {
    pub const ALL: [PageSize; 3] = [PageSize::FourKiB, PageSize::SixtyFourKiB, PageSize::TwoMiB];

    pub fn from_bits(bits: u32) -> Option<PageSize> {
        Self::ALL.get(bits as usize).copied()
    }

    pub fn bits(self) -> u32 {
        self as u32
    }

    pub fn bytes(self) -> usize {
        match self {
            PageSize::FourKiB => 4 << 10,
            PageSize::SixtyFourKiB => 64 << 10,
            PageSize::TwoMiB => 2 << 20,
        }
    }

    /// The grain the allocation really gets: the GPU's page tables have no 4 KiB entries, so a
    /// graphics allocation is promoted to 64 KiB. A CPU allocation keeps the grain it asked for.
    pub fn grain(self, mem_type: MemType) -> usize {
        match self {
            PageSize::FourKiB | PageSize::SixtyFourKiB if mem_type.is_graphics() => 64 << 10,
            _ => self.bytes(),
        }
    }
}

/// Bytes an `XALLOC_ALIGNMENT` code asks for: 0 is `XALLOC_ALIGNMENT_ANY`, and otherwise the code
/// is an exponent (2 -> 4 B, 4 -> 16 B, 0x10 -> 64 KiB). The CPU heap's own floor is 16 bytes.
pub fn alignment_bytes(code: u32) -> usize {
    if code == 0 {
        1
    } else {
        1usize.checked_shl(code).unwrap_or(usize::MAX)
    }
}

/// `XMemFlags` bit fields: the allocation kind in bits 0-2, then tool, mappable and 2 MiB
/// alignment, a bandwidth hint, an address width, and a four-character tag in bits 40-63.
pub const XMEM_CPU: u64 = 1;
pub const XMEM_GRAPHICS: u64 = 3;
pub const XMEM_GRAPHICS_32BIT_ADDRESS: u64 = 7;
pub const XMEM_KIND_MASK: u64 = 0x7;
pub const XMEM_TOOL: u64 = 0x10;
pub const XMEM_MAPPABLE: u64 = 0x20;
pub const XMEM_2MB_ALIGN: u64 = 0x40;
pub const XMEM_BANDWIDTH_MASK: u64 = 0x380;
pub const XMEM_STANDARD_REQUIRED: u64 = 0x80;
pub const XMEM_STANDARD_PREFERRED: u64 = 0x180;
pub const XMEM_GPU_OPTIMAL_REQUIRED: u64 = 0x280;
pub const XMEM_GPU_OPTIMAL_PREFERRED: u64 = 0x380;
pub const XMEM_ADDRESS_WIDTH_MASK: u64 = 0x7000;
const XMEM_TAG_SHIFT: u32 = 40;

/// The memory `XMemFlags`'s kind bits name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemKind {
    Cpu,
    Graphics,
    /// Graphics memory, with `XMEM_GRAPHICS_32BIT_ADDRESS` asking for an address below 4 GiB.
    Graphics32bit,
}

/// The bandwidth hint in `XMemFlags`: where the allocation is better off living.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bandwidth {
    None,
    StandardRequired,
    StandardPreferred,
    GpuOptimalRequired,
    GpuOptimalPreferred,
}

/// The `flags` word `XMemVirtualAlloc` takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XMemFlags(pub u64);

impl XMemFlags {
    pub fn bits(self) -> u64 {
        self.0
    }

    /// Only 1, 3 and 7 are documented kinds, so anything else is no kind at all rather than the
    /// CPU's: a title that passes one gets an allocation it did not describe.
    pub fn kind(self) -> Option<MemKind> {
        match self.0 & XMEM_KIND_MASK {
            XMEM_CPU => Some(MemKind::Cpu),
            XMEM_GRAPHICS => Some(MemKind::Graphics),
            XMEM_GRAPHICS_32BIT_ADDRESS => Some(MemKind::Graphics32bit),
            _ => None,
        }
    }

    pub fn is_graphics(self) -> bool {
        matches!(self.kind(), Some(MemKind::Graphics | MemKind::Graphics32bit))
    }

    /// `XMEM_TOOL`: taken from the tool memory pool, which `XMemIsToolsMemAvailable` reports on.
    pub fn tool(self) -> bool {
        self.0 & XMEM_TOOL != 0
    }

    /// `XMEM_MAPPABLE`: the CPU maps the allocation as well as the GPU.
    pub fn mappable(self) -> bool {
        self.0 & XMEM_MAPPABLE != 0
    }

    /// `XMEM_2MB_ALIGN`: the allocation starts on a 2 MiB boundary.
    pub fn two_mb_align(self) -> bool {
        self.0 & XMEM_2MB_ALIGN != 0
    }

    /// The four hints differ only in bits 0x100/0x200, so the whole 0x380 field decides.
    pub fn bandwidth(self) -> Bandwidth {
        match self.0 & XMEM_BANDWIDTH_MASK {
            XMEM_STANDARD_REQUIRED => Bandwidth::StandardRequired,
            XMEM_STANDARD_PREFERRED => Bandwidth::StandardPreferred,
            XMEM_GPU_OPTIMAL_REQUIRED => Bandwidth::GpuOptimalRequired,
            XMEM_GPU_OPTIMAL_PREFERRED => Bandwidth::GpuOptimalPreferred,
            _ => Bandwidth::None,
        }
    }

    /// Bits 12-14: 0x1000 asks for 46-bit addresses, each step up one bit narrower, 0x7000 for
    /// 40-bit. Unset means the title asks for nothing.
    pub fn address_width_bits(self) -> Option<u32> {
        match (self.0 & XMEM_ADDRESS_WIDTH_MASK) >> 12 {
            0 => None,
            width => Some(47 - width as u32),
        }
    }

    /// The tag the title puts in bits 40-63, as its three bytes. Four characters sit in there six
    /// bits each, so decoding them to text needs the title's own `XMEM_TAG` spelling.
    pub fn tag_bytes(self) -> [u8; 3] {
        let tag = self.0 >> XMEM_TAG_SHIFT;
        [tag as u8, (tag >> 8) as u8, (tag >> 16) as u8]
    }
}

/// `AllocationType` of `XMemVirtualAlloc`. `MEM_64K_PAGES` is the 64 KiB-page request, which is
/// `MEM_2MB_PAGES` with `MEM_PHYSICAL` set, not a 2 MB page size.
pub const MEM_2MB_PAGES: u32 = 0x2000_0000;
pub const MEM_PHYSICAL: u32 = 0x0040_0000;
pub const MEM_64K_PAGES: u32 = MEM_2MB_PAGES | MEM_PHYSICAL;

/// The graphics half of a protection word: `PAGE_GRAPHICS_*` picks the GPU's access level and its
/// cache behaviour, and is passed beside the CPU's own `PAGE_*` bits.
pub const PAGE_GRAPHICS_NOACCESS: u32 = 0x800;
pub const PAGE_GRAPHICS_READONLY: u32 = 0x1000;
pub const PAGE_GRAPHICS_READWRITE: u32 = 0x2000;
pub const PAGE_GRAPHICS_EXECUTE: u32 = 0x4000;
pub const PAGE_GRAPHICS_EXECUTE_READ: u32 = 0x8000;
pub const PAGE_GRAPHICS_EXECUTE_READWRITE: u32 = 0x1_0000;
pub const PAGE_GRAPHICS_COHERENT: u32 = 0x2_0000;
pub const PAGE_GRAPHICS_NOCACHE: u32 = 0x4_0000;

/// Every `PAGE_GRAPHICS_*` bit: the six access levels and the two modifiers.
pub const PAGE_GRAPHICS_ALL: [u32; 8] = [
    PAGE_GRAPHICS_NOACCESS,
    PAGE_GRAPHICS_READONLY,
    PAGE_GRAPHICS_READWRITE,
    PAGE_GRAPHICS_EXECUTE,
    PAGE_GRAPHICS_EXECUTE_READ,
    PAGE_GRAPHICS_EXECUTE_READWRITE,
    PAGE_GRAPHICS_COHERENT,
    PAGE_GRAPHICS_NOCACHE,
];

const GRAPHICS_ACCESS_MASK: u32 = 0x1_F800;
const GRAPHICS_MASK: u32 = 0x7_F800;

/// The access level in a `PAGE_GRAPHICS_*` word; the modifiers ride along beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphicsAccess {
    NoAccess,
    ReadOnly,
    ReadWrite,
    Execute,
    ExecuteRead,
    ExecuteReadWrite,
}

/// Any graphics protection bit: what tells a GPU mapping's protection from a CPU one.
pub fn has_graphics_protect(p: u32) -> bool {
    p & GRAPHICS_MASK != 0
}

/// The one access level `p` names, or `None` when it names none or two: the GPU takes a single
/// level per mapping.
pub fn graphics_access(p: u32) -> Option<GraphicsAccess> {
    Some(match p & GRAPHICS_ACCESS_MASK {
        PAGE_GRAPHICS_NOACCESS => GraphicsAccess::NoAccess,
        PAGE_GRAPHICS_READONLY => GraphicsAccess::ReadOnly,
        PAGE_GRAPHICS_READWRITE => GraphicsAccess::ReadWrite,
        PAGE_GRAPHICS_EXECUTE => GraphicsAccess::Execute,
        PAGE_GRAPHICS_EXECUTE_READ => GraphicsAccess::ExecuteRead,
        PAGE_GRAPHICS_EXECUTE_READWRITE => GraphicsAccess::ExecuteReadWrite,
        _ => return None,
    })
}

/// `PAGE_GRAPHICS_COHERENT`: the GPU's caches stay coherent with the CPU's for this mapping.
pub fn graphics_coherent(p: u32) -> bool {
    p & PAGE_GRAPHICS_COHERENT != 0
}

/// `PAGE_GRAPHICS_NOCACHE`: the mapping bypasses the GPU's caches.
pub fn graphics_nocache(p: u32) -> bool {
    p & PAGE_GRAPHICS_NOCACHE != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const NO_ATTRS: XAllocAttrs =
        XAllocAttrs { object_type: 0, page_size: 0, allocator_id: 0, alignment: 0, memory_type: 0, address_32bit: false };

    #[test]
    fn attributes_fields_sit_at_their_documented_offsets() {
        // each field alone at its own offset, encoded and decoded back
        for (a, word) in [
            (XAllocAttrs { object_type: 0x2A5, ..NO_ATTRS }, 0x2A5u64),
            (XAllocAttrs { page_size: 2, ..NO_ATTRS }, 2 << 14),
            (XAllocAttrs { allocator_id: 0xC3, ..NO_ATTRS }, 0xC3 << 16),
            (XAllocAttrs { alignment: 0x11, ..NO_ATTRS }, 0x11 << 24),
            (XAllocAttrs { memory_type: 0xA, ..NO_ATTRS }, 0xA << 29),
            (XAllocAttrs { address_32bit: true, ..NO_ATTRS }, 1 << 33),
        ] {
            assert_eq!(a.encode(), word);
            assert_eq!(XAllocAttrs::decode(word), a);
        }

        // no field bleeds into its neighbour, and 34-63 are reserved
        assert_eq!(XAllocAttrs::decode(0x3FFF).page_size, 0);
        assert_eq!(XAllocAttrs::decode(1 << 14).object_type, 0);
        assert_eq!(XAllocAttrs::decode(1 << 23).allocator_id, 0x80);
        assert_eq!(XAllocAttrs::decode(1 << 24).alignment, 1);
        assert_eq!(XAllocAttrs::decode(1 << 28).memory_type, 0);
        assert_eq!(XAllocAttrs::decode(1 << 29).memory_type, 1);
        assert!(!XAllocAttrs::decode(1 << 32).address_32bit);
        assert!(XAllocAttrs::decode(1 << 33).address_32bit);
        assert_eq!(XAllocAttrs::decode(u64::MAX).encode(), (1 << 34) - 1);
    }

    #[test]
    fn every_mem_type_decodes_with_its_predicates() {
        // bits: graphics, physical, cpu only, command buffer, shader memory
        let expected = [
            (false, false, true, false, false),
            (true, false, false, false, false),
            (true, false, false, false, false),
            (true, false, false, false, false),
            (true, false, false, false, false),
            (true, false, false, true, false),
            (true, false, false, true, false),
            (false, true, false, false, false),
            (false, true, false, false, false),
            (false, true, false, false, false),
            (true, false, false, false, false),
            (true, false, false, false, true),
            (true, false, false, false, false),
        ];
        assert_eq!(MemType::ALL.len(), 13);
        for (bits, want) in expected.iter().enumerate() {
            let bits = bits as u32;
            let t = MemType::from_bits(bits).expect("documented type");
            assert_eq!(MemType::ALL[bits as usize], t);
            assert_eq!(t.bits(), bits);
            assert_eq!(t.is_graphics(), want.0, "type {bits}");
            assert_eq!(t.is_physical(), want.1, "type {bits}");
            assert_eq!(t.is_cpu_only(), want.2, "type {bits}");
            assert_eq!(t.is_command_buffer(), want.3, "type {bits}");
            assert_eq!(t.is_shader_memory(), want.4, "type {bits}");
        }
        // the field holds 4 bits but only 13 meanings
        for bits in 13..16 {
            assert_eq!(MemType::from_bits(bits), None);
        }
    }

    #[test]
    fn page_sizes_and_the_graphics_grain() {
        for (bits, size, bytes) in [
            (0, PageSize::FourKiB, 4096),
            (1, PageSize::SixtyFourKiB, 65536),
            (2, PageSize::TwoMiB, 2 << 20),
        ] {
            assert_eq!(PageSize::from_bits(bits), Some(size));
            assert_eq!(PageSize::ALL[bits as usize], size);
            assert_eq!(size.bits(), bits);
            assert_eq!(size.bytes(), bytes);
        }
        // 3 is free: this GDK #undefs MEM_4MB_PAGES, so there is no fourth page size
        assert_eq!(PageSize::from_bits(3), None);

        // the GPU page tables have no 4 KiB entries, so graphics memory is promoted to 64 KiB
        assert_eq!(PageSize::FourKiB.grain(MemType::GraphicsWriteCombine), 65536);
        assert_eq!(PageSize::SixtyFourKiB.grain(MemType::GraphicsCacheable), 65536);
        assert_eq!(PageSize::TwoMiB.grain(MemType::GraphicsCommandBufferCacheable), 2 << 20);
        // a CPU allocation keeps what it asked for
        assert_eq!(PageSize::FourKiB.grain(MemType::HeapCacheable), 4096);
        assert_eq!(PageSize::SixtyFourKiB.grain(MemType::HeapCacheable), 65536);
        assert_eq!(PageSize::TwoMiB.grain(MemType::HeapCacheable), 2 << 20);
        // physical memory is page-locked CPU memory, not video memory: no promotion
        assert_eq!(PageSize::FourKiB.grain(MemType::PhysicalUncached), 4096);
    }

    #[test]
    fn alignment_codes_are_exponents() {
        // 0 is ANY, then 2 -> 4 B, 4 -> 16 B (the CPU heap's floor), 0x10 -> 64 KiB, 0x13 -> 512 KiB
        assert_eq!(alignment_bytes(0), 1);
        assert_eq!(alignment_bytes(2), 4);
        assert_eq!(alignment_bytes(4), 16);
        assert_eq!(alignment_bytes(0x10), 65536);
        assert_eq!(alignment_bytes(0x13), 512 << 10);
        // the field is 5 bits wide, so a caller's wider code is what the saturating arm is for
        assert_eq!(alignment_bytes(0x1F), 2 << 30);
        assert_eq!(alignment_bytes(u32::MAX), usize::MAX);
    }

    #[test]
    fn xmem_flag_kinds() {
        assert_eq!(XMemFlags(XMEM_CPU).kind(), Some(MemKind::Cpu));
        assert_eq!(XMemFlags(XMEM_GRAPHICS).kind(), Some(MemKind::Graphics));
        assert_eq!(XMemFlags(XMEM_GRAPHICS_32BIT_ADDRESS).kind(), Some(MemKind::Graphics32bit));
        assert!(XMemFlags(XMEM_GRAPHICS).is_graphics());
        assert!(XMemFlags(XMEM_GRAPHICS_32BIT_ADDRESS).is_graphics());
        assert!(!XMemFlags(XMEM_CPU).is_graphics());

        // 0 and the kinds the header does not document are no kind at all
        for kind in [0, 2, 4, 5, 6] {
            assert_eq!(XMemFlags(kind).kind(), None);
            assert!(!XMemFlags(kind).is_graphics());
        }

        // the hint bits do not disturb the kind
        let flags = XMemFlags(XMEM_GRAPHICS | XMEM_TOOL | XMEM_MAPPABLE | XMEM_2MB_ALIGN | XMEM_GPU_OPTIMAL_PREFERRED);
        assert_eq!(flags.kind(), Some(MemKind::Graphics));
        assert_eq!(flags.bits(), XMEM_GRAPHICS | XMEM_TOOL | XMEM_MAPPABLE | XMEM_2MB_ALIGN | XMEM_GPU_OPTIMAL_PREFERRED);

        assert!(flags.tool());
        assert!(!XMemFlags(XMEM_CPU).tool());
        assert!(flags.mappable());
        assert!(!XMemFlags(XMEM_CPU).mappable());
        assert!(flags.two_mb_align());
        assert!(!XMemFlags(XMEM_CPU).two_mb_align());
    }

    #[test]
    fn bandwidth_hints_classify_the_whole_field() {
        assert_eq!(XMemFlags(XMEM_CPU).bandwidth(), Bandwidth::None);
        assert_eq!(XMemFlags(XMEM_CPU | XMEM_STANDARD_REQUIRED).bandwidth(), Bandwidth::StandardRequired);
        assert_eq!(XMemFlags(XMEM_CPU | XMEM_STANDARD_PREFERRED).bandwidth(), Bandwidth::StandardPreferred);
        assert_eq!(XMemFlags(XMEM_CPU | XMEM_GPU_OPTIMAL_REQUIRED).bandwidth(), Bandwidth::GpuOptimalRequired);
        assert_eq!(XMemFlags(XMEM_CPU | XMEM_GPU_OPTIMAL_PREFERRED).bandwidth(), Bandwidth::GpuOptimalPreferred);
        // the four values differ only in bits 0x100/0x200, so 0x80 alone is not a prefix
        assert_eq!([XMEM_STANDARD_REQUIRED, XMEM_STANDARD_PREFERRED, XMEM_GPU_OPTIMAL_REQUIRED, XMEM_GPU_OPTIMAL_PREFERRED], [0x80, 0x180, 0x280, 0x380]);
        assert_eq!(XMemFlags(XMEM_CPU | 0x100).bandwidth(), Bandwidth::None);
        assert_eq!(XMemFlags(XMEM_CPU | 0x200).bandwidth(), Bandwidth::None);
    }

    #[test]
    fn address_width_flags() {
        // 0x1000 asks for 46-bit addresses, each step up one bit narrower, 0x7000 for 40-bit
        for (flag, bits) in [(0x1000, 46), (0x2000, 45), (0x3000, 44), (0x4000, 43), (0x5000, 42), (0x6000, 41), (0x7000, 40)] {
            assert_eq!(XMemFlags(XMEM_GRAPHICS | flag).address_width_bits(), Some(bits));
        }
        assert_eq!(XMemFlags(XMEM_GRAPHICS).address_width_bits(), None);
        assert_eq!(XMemFlags(0).address_width_bits(), None);
    }

    #[test]
    fn the_tag_is_the_top_three_bytes() {
        assert_eq!(XMemFlags(XMEM_GRAPHICS | (0xAB_C0DEu64 << 40)).tag_bytes(), [0xDE, 0xC0, 0xAB]);
        assert_eq!(XMemFlags(XMEM_CPU).tag_bytes(), [0, 0, 0]);
    }

    #[test]
    fn allocation_types_are_64k_pages_with_physical_set() {
        assert_eq!(MEM_2MB_PAGES, 0x2000_0000);
        assert_eq!(MEM_64K_PAGES & MEM_2MB_PAGES, MEM_2MB_PAGES);
        assert_eq!(MEM_64K_PAGES & MEM_PHYSICAL, MEM_PHYSICAL);
        assert_ne!(MEM_64K_PAGES, MEM_2MB_PAGES);
    }

    #[test]
    fn graphics_protection_bits() {
        // the header's values, and the level each names
        let levels = [
            (PAGE_GRAPHICS_NOACCESS, 0x800, GraphicsAccess::NoAccess),
            (PAGE_GRAPHICS_READONLY, 0x1000, GraphicsAccess::ReadOnly),
            (PAGE_GRAPHICS_READWRITE, 0x2000, GraphicsAccess::ReadWrite),
            (PAGE_GRAPHICS_EXECUTE, 0x4000, GraphicsAccess::Execute),
            (PAGE_GRAPHICS_EXECUTE_READ, 0x8000, GraphicsAccess::ExecuteRead),
            (PAGE_GRAPHICS_EXECUTE_READWRITE, 0x10000, GraphicsAccess::ExecuteReadWrite),
        ];
        for (bit, raw, level) in levels {
            assert_eq!(bit, raw);
            assert!(has_graphics_protect(bit));
            assert_eq!(graphics_access(bit), Some(level));
            assert!(!graphics_coherent(bit));
            assert!(!graphics_nocache(bit));
        }
        assert_eq!(PAGE_GRAPHICS_COHERENT, 0x20000);
        assert_eq!(PAGE_GRAPHICS_NOCACHE, 0x40000);

        // the modifiers ride along with any level
        let both = PAGE_GRAPHICS_EXECUTE_READ | PAGE_GRAPHICS_COHERENT | PAGE_GRAPHICS_NOCACHE;
        assert!(has_graphics_protect(both));
        assert_eq!(graphics_access(both), Some(GraphicsAccess::ExecuteRead));
        assert!(graphics_coherent(both));
        assert!(graphics_nocache(both));

        // no level, or two at once, is not a protection the GPU can take
        assert_eq!(graphics_access(0), None);
        assert_eq!(graphics_access(PAGE_GRAPHICS_COHERENT), None);
        assert_eq!(graphics_access(PAGE_GRAPHICS_READONLY | PAGE_GRAPHICS_READWRITE), None);
        assert_eq!(graphics_access(both & !PAGE_GRAPHICS_NOCACHE), Some(GraphicsAccess::ExecuteRead));

        // a CPU-only word carries no graphics bit
        assert!(!has_graphics_protect(0));
        assert!(!has_graphics_protect(0x4));
        assert!(!has_graphics_protect(0x40));

        // the set holds every bit the header defines, and each exactly once
        assert_eq!(PAGE_GRAPHICS_ALL.len(), 8);
        assert!(PAGE_GRAPHICS_ALL.iter().all(|b| has_graphics_protect(*b)));
        assert_eq!(PAGE_GRAPHICS_ALL.iter().copied().fold(0, |m, b| m | b), GRAPHICS_MASK);
        for (i, a) in PAGE_GRAPHICS_ALL.iter().enumerate() {
            for b in &PAGE_GRAPHICS_ALL[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn a_descriptor_heap_allocation_decodes() {
        // what the title asks for a descriptor heap: object type 4, 64 KiB pages, allocator 0x80,
        // 16-byte alignment, graphics write-combine memory, below 4 GiB for the d3d12 driver
        let word: u64 = 4 | (1 << 14) | (0x80 << 16) | (4 << 24) | (1 << 29) | (1 << 33);
        let a = XAllocAttrs::decode(word);
        assert_eq!(a.object_type, 4);
        assert_eq!(a.page_size, PageSize::SixtyFourKiB.bits());
        assert_eq!(a.allocator_id, 0x80);
        assert_eq!(a.alignment, 4);
        assert_eq!(alignment_bytes(a.alignment), 16);
        assert_eq!(a.memory_type, MemType::GraphicsWriteCombine.bits());
        assert!(a.address_32bit);
        assert_eq!(PageSize::SixtyFourKiB.grain(MemType::GraphicsWriteCombine), 65536);

        // the flags word that goes with it: graphics below 4 GiB, bandwidth required
        let flags = XMemFlags(XMEM_GRAPHICS_32BIT_ADDRESS | XMEM_STANDARD_REQUIRED);
        assert_eq!(flags.kind(), Some(MemKind::Graphics32bit));
        assert!(flags.is_graphics());
        assert_eq!(flags.bandwidth(), Bandwidth::StandardRequired);
    }
}
