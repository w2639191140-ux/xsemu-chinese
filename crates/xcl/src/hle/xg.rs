//! `xg_xs.dll` – the console's texture layout library: where the mips and texels of a texture
//! go in the title's own memory (Fortnite imports `XGCreateTextureComputer`). XCL answers from
//! its own GFX10 model (`gpu::tiling::Chain`, checked on retail textures) in the console's
//! structures; `tests/xg_oracle.rs` compares the answers with the console's own library
//! (`XCL_SAMPLE_XG`).
//!
//! The whole library is answered, all 27 entry points of `xg_xs.lib` (GDK 261000, `xg_xs.h`;
//! the DLL exports them unmangled):
//!
//! * the layout family `XGComputeTexture1D/2D/3DLayout`, `XGComputeBufferLayout` – a
//!   `Texture` (or a buffer's one linear plane) written into the caller's `XG_RESOURCE_LAYOUT`
//!   from the D3D11-style `XG_TEXTURE*_DESC` / `XG_BUFFER_DESC` (with the documented
//!   `E_INVALIDARG` cases: a null desc or layout, `XG_USAGE_DYNAMIC`, a nonzero `Pitch`,
//!   `XG_USAGE_STAGING` without `XG_SWIZZLE_MODE_LINEAR`, flags outside the header's sets);
//! * `XGCreateTexture1D/2D/3DComputer` and `XGCreateTextureComputer(D3D12_RESOURCE_DESC*)` –
//!   the same layouts as computers: 2D textures, arrays and cubes with one sample. `Layout`
//!   1 = linear, 0x100–0x11F = swizzle mode `Layout & 0x1F`, 0 / 2 = the library's choice
//!   (`optimal_mode`), 2 also marks a tiled resource;
//! * `XGComputeOptimalSwizzleMode`, `XGComputeOptimalDepthStencilSwizzleMode`,
//!   `XGValidateDepthStencilSwizzleMode`, `XGComputeTileShape`;
//! * `XGSetHardwareVersion`, `XGInitializeLibrary` / `XGTerminateLibrary`,
//!   `XGEnableExclusiveLocking` / `XGEnterExclusiveLock` / `XGLeaveExclusiveLock`;
//! * and a documented `E_NOTIMPL` (out-params zeroed, first calls logged) for what the model
//!   cannot answer: `XGCreateBVHComputer(2)`, `XGEncodeDCC` / `XGDecodeDCC` /
//!   `XGDecodeDCCSurface`, `XGValidateDescriptor`, `XGShuffleTextureBufferForDirectStorage`
//!   and `XGCreateTextureComputerFromDescriptor` (its input is the console's opaque 8-dword
//!   descriptor, which nothing here produces).
//!
//! `XGTextureAddressComputer` has 14 virtuals (GDK 261000, `xg_xs.h`): AddRef, Release,
//! GetResourceLayout(XG_RESOURCE_LAYOUT*), GetResourceSizeBytes,
//! GetResourceBaseAlignmentBytes, GetMipLevelOffsetBytes(plane, mip),
//! GetTexelElementOffsetBytes(plane, mip, x, y, slice, sample, bit*), GetTexelCoordinate,
//! CopyIntoSubresource(dst, plane, subresource, src, row pitch, slice pitch),
//! CopyFromSubresource(dst, plane, subresource, sample, src, row pitch, slice pitch),
//! GetResourceTiling(tiles, packed mip desc, tile shape, count, first, out),
//! GetTextureViewDescriptor(plane, descriptor*), IsTiledResource, GetSwizzlePatternInfo(plane,
//! info*). `GetTexelCoordinate` (7) and `GetTextureViewDescriptor` (11) answer `E_NOTIMPL`
//! (the first is not modelled, the second cannot produce a console descriptor).
//!
//! Formats: every format the model has an element for, the two-plane video formats with
//! LUMA / CHROMA planes (NV12, P010, P016, 420_OPAQUE, NV11 – GDK 261000, `xg_xs.h`
//! `XG_PLANE_USAGE`), and the packed 4:2:2 ones whose element spans two pixels (YUY2, Y210,
//! Y216, R8G8_B8G8, G8R8_G8B8).
//!
//! `XCL_XG_LAYOUT=legacy` restores the answers this module gave before it covered the library:
//! the video formats refused, the volume mip-tail element offsets left zero, and the layout /
//! computer / swizzle-query entry points answering `E_NOTIMPL` as the `xg_xs.dll` auto-stub did
//! (`XGComputeOptimalSwizzleMode` answers linear there, and the library-state calls – initialize
//! / terminate, the exclusive locks, `XGSetHardwareVersion` – keep their documented answers).
//!
//! * XG_RESOURCE_LAYOUT (0x1B40): size @0, alignment @8, mips @0x10, planes @0x14, planes
//!   from 0x18, 0x6C8 bytes each (usage @0, size @8, slice size @0x10, alignment @0x20, bytes
//!   per element @0x28, first mip in the tail @0x2C, mips in the tail @0x30, then 15 mips of
//!   0x70 from 0x38: size @0, offset @8, slice size @0x10, pitch in pixels @0x18 / bytes
//!   @0x1C, alignment @0x20, padded width / height / depth @0x24 / 0x28 / 0x2C, width /
//!   height in elements @0x30 / 0x34 and pixels @0x38 / 0x3C, depth @0x40, samples @0x44,
//!   swizzle mode @0x48, bank rotation mask / bytes per slice @0x50 / 0x58, slice depth
//!   @0x60, in the tail @0x64, packed tail element offsets @0x68 (X 11 bits, Y 11, Z 10)),
//!   dimension @0x1B38. Levels in the mip tail are reported as 256-byte tiles at their offset
//!   inside the tail block.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::OnceLock;

use crate::gpu::tiling::{Chain, Layout};
use crate::util::{HRESULT, S_OK};

const E_NOTIMPL: HRESULT = 0x8000_4001u32 as i32;
const E_POINTER: HRESULT = 0x8000_4003u32 as i32;
const E_INVALIDARG: HRESULT = 0x8007_0057u32 as i32;
const E_FAIL: HRESULT = 0x8000_4005u32 as i32;

pub const LAYOUT_BYTES: usize = 0x1B40;
const PLANE: usize = 0x18;
const MIP: usize = 0x38;
const MIP_BYTES: usize = 0x70;
/// the console's D16_UNORM_S8_UINT (XCL stores it as D32_FLOAT_S8X24_UINT)
const PLANE_BYTES: usize = MIP + 15 * MIP_BYTES;
const MAX_MIPS: usize = 15;

pub fn exports() -> Vec<(&'static str, usize)> {
    crate::hle_exports![
        XGComputeBufferLayout,
        XGComputeOptimalDepthStencilSwizzleMode,
        XGComputeOptimalSwizzleMode,
        XGComputeTexture1DLayout,
        XGComputeTexture2DLayout,
        XGComputeTexture3DLayout,
        XGComputeTileShape,
        XGCreateBVHComputer,
        XGCreateBVHComputer2,
        XGCreateTexture1DComputer,
        XGCreateTexture2DComputer,
        XGCreateTexture3DComputer,
        XGCreateTextureComputer,
        XGCreateTextureComputerFromDescriptor,
        XGDecodeDCC,
        XGDecodeDCCSurface,
        XGEnableExclusiveLocking,
        XGEncodeDCC,
        XGEnterExclusiveLock,
        XGInitializeLibrary,
        XGLeaveExclusiveLock,
        XGSetHardwareVersion,
        XGShuffleTextureBufferForDirectStorage,
        XGSuggestSwizzleMode,
        XGTerminateLibrary,
        XGValidateDepthStencilSwizzleMode,
        XGValidateDescriptor,
    ]
}

/// `XCL_XG_LAYOUT=legacy`: the answers this module gave before it covered the library – the
/// video formats refused, the volume mip-tail element offsets left zero, and everything but
/// `XGCreateTextureComputer` / `XGSuggestSwizzleMode` answering `E_NOTIMPL` (what the
/// `xg_xs.dll` auto-stub did).
fn legacy() -> bool {
    std::env::var("XCL_XG_LAYOUT").is_ok_and(|v| v.trim().eq_ignore_ascii_case("legacy"))
}

/// Log the first few calls of a path the layer does not model.
fn note(n: &AtomicU32, msg: String) {
    if n.fetch_add(1, Ordering::Relaxed) < 8 {
        crate::xlog_warn!("{msg}");
    }
}

/// The swizzle mode the console's library picks for a 2D texture with `Layout` 0 / 2: 64KB_D
/// for `Layout` 2, depth 64KB_Z_X, render targets 64KB_R_X, otherwise 4KB_S – or for UAVs
/// 4KB_S_X up to 64 KB of texels, else 64KB_R_X.
pub fn optimal_mode(layout: u32, flags: u32, bits_per_pixel: u64, width: u64, height: u32) -> u32 {
    let (rt, depth, uav) = (flags & 1 != 0, flags & 2 != 0, flags & 4 != 0);
    if depth {
        24
    } else if layout == 2 {
        10
    } else if rt {
        27
    } else if !uav {
        5
    } else if bits_per_pixel * width * height as u64 <= 0x8_0000 {
        21
    } else {
        27
    }
}

/// One tiled surface of a texture (color, depth or stencil) as the console lays it out.
pub struct Surface {
    pub chain: Chain,
    pub mode: u32,
    pub bpe: u32,
    /// pixels per element side (4 for BCn)
    pub side: u32,
    /// pixels one element spans horizontally (4 for BCn, 2 for a packed 4:2:2 element)
    pub sx: u32,
    pub width: u32,
    pub height: u32,
    pub array: u32,
    /// depth slices of a 3D texture, 0: a 2D one
    pub depth: u32,
    pub first_tail: usize,
}

/// What a plane of a texture holds.
pub enum PlaneKind {
    Surface(Surface),
    /// compression metadata (CMASK of a render target, HTILE of a depth buffer): only its size
    Meta { bytes: u64, align: u64 },
    /// a plane the library leaves empty (the texels of a BCn render target, the depth of a
    /// depth buffer in a color format)
    Blank,
}

/// A plane of a texture: its usage code in XG_RESOURCE_LAYOUT (1 color, 2 CMASK, 4 HTILE,
/// 5 / 6 depth / stencil, 7 / 8 depth / stencil of a depth buffer) and offset in the resource.
pub struct Plane {
    pub usage: u32,
    pub offset: u64,
    pub kind: PlaneKind,
}

/// A 2D texture as the console lays it out: its planes, and the one the texels are in.
pub struct Texture {
    pub planes: Vec<Plane>,
    pub main: usize,
    pub mips: u32,
    /// a depth buffer in a color format: the library reports a size of 0
    pub empty: bool,
    /// D3D12_RESOURCE_DIMENSION
    dimension: u32,
    /// `Layout` 2 (`XG_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE`) or `XG_RESOURCE_MISC_TILED`
    tiled: bool,
}

/// (log2 bytes per element, pixels per element side) of a DXGI format; None for the 96-bit,
/// the 1-bit and the video formats `video_format` models, and unknown formats. The console's
/// own 116 / 117 (R10G10B10_7E3_A2_FLOAT / _6E4_A2_FLOAT) are 32 bits a pixel, like
/// R10G10B10A2; so are the video formats with one pixel an element (AYUV 100, Y410 101,
/// R10G10B10_SNORM_A2 189, R24G8 191 – 4 bytes; Y416 102 – 8; A8P8 114 – 2; AI44 111, IA44
/// 112, P8 113, R4G4_UNORM 190 – 1; GDK 261000, `xg_xs.h`).
pub fn element(f: u32) -> Option<(u32, u32)> {
    Some(match f {
        1..=4 => (4, 1),
        9..=22 => (3, 1),
        23..=47 | 67 | 87..=93 | 100 | 101 | 116 | 117 | 189 | 191 => (2, 1),
        102 => (3, 1),
        48..=59 | 85 | 86 | 115 | 114 => (1, 1),
        60..=65 | 111..=113 | 190 => (0, 1),
        70..=72 | 79..=81 => (3, 4),
        73..=78 | 82..=84 | 94..=99 => (4, 4),
        _ => return None,
    })
}

/// A video format whose texel is not one whole pixel: the element's size in bytes (log2), how
/// many pixels it spans, and for the two-plane formats the chroma plane's element size and
/// subsampling (GDK 261000, `xg_xs.h`: NV12 103, P010 104, P016 105, 420_OPAQUE 106, NV11 110
/// are two-plane – `XG_PLANE_USAGE`'s LUMA / CHROMA; YUY2 107, Y210 108, Y216 109,
/// R8G8_B8G8 68 and G8R8_G8B8 69 pack two pixels into one element).
#[derive(Clone, Copy)]
pub struct VideoFormat {
    pub bytes_log2: u32,
    /// pixels one element spans
    pub pixels_x: u32,
    pub pixels_y: u32,
    /// (chroma bytes per element log2, width divisor, height divisor); None: one plane. The
    /// chroma element is the interleaved pair (U, V), so it is twice the luma element.
    pub chroma: Option<(u32, u32, u32)>,
}

pub fn video_format(f: u32) -> Option<VideoFormat> {
    let (bytes_log2, dx, dy) = match f {
        103 | 106 => (0, 2, 2), // NV12, 420_OPAQUE
        104 | 105 => (1, 2, 2), // P010, P016
        110 => (0, 4, 1),       // NV11
        _ => match f {
            68 | 69 | 107 => return Some(VideoFormat { bytes_log2: 2, pixels_x: 2, pixels_y: 1, chroma: None }),
            108 | 109 => return Some(VideoFormat { bytes_log2: 3, pixels_x: 2, pixels_y: 1, chroma: None }),
            _ => return None,
        },
    };
    Some(VideoFormat { bytes_log2, pixels_x: 1, pixels_y: 1, chroma: Some((bytes_log2 + 1, dx, dy)) })
}

/// The formats this module answers now that it did not before (`XCL_XG_LAYOUT=legacy` refuses
/// them, as the model did).
fn added_format(f: u32) -> bool {
    video_format(f).is_some() || matches!(f, 100 | 101 | 102 | 111..=114 | 189..=191)
}


/// 256-byte tile size in elements (log2 bytes per element → (w, h))
fn micro(e: u32) -> (usize, usize) {
    (1 << [4, 4, 3, 3, 2][e as usize], 1 << [4, 3, 3, 2, 2][e as usize])
}

impl Texture {
    /// From a D3D12_RESOURCE_DESC (0x38 bytes) as the console's.
    pub fn new(d: &[u8; 0x38]) -> Result<Texture, HRESULT> {
        Self::new_inner(d, crate::gpu::texture::console_pipes(), legacy())
    }

    /// `new` for a given pipe / packer configuration (only the XOR modes depend on it).
    pub fn with_pipes(d: &[u8; 0x38], pipes: crate::gpu::tiling::PipeConfig) -> Result<Texture, HRESULT> {
        Self::new_inner(d, pipes, legacy())
    }

    /// `new` with the `XCL_XG_LAYOUT=legacy` answer for `legacy` (the video formats refused,
    /// as before the library was covered).
    pub fn new_inner(d: &[u8; 0x38], pipes: crate::gpu::tiling::PipeConfig, legacy: bool) -> Result<Texture, HRESULT> {
        let u = |o: usize| u32::from_le_bytes(d[o..o + 4].try_into().unwrap());
        let w16 = |o: usize| u16::from_le_bytes(d[o..o + 2].try_into().unwrap()) as u32;
        let (dim, width, height, array, mips, format, samples, layout, flags) =
            (u(0), u64::from_le_bytes(d[0x10..0x18].try_into().unwrap()), u(0x18), w16(0x1C), w16(0x1E), u(0x20), u(0x24), u(0x2C), u(0x30));
        if legacy && added_format(format) {
            return Err(E_INVALIDARG);
        }
        if let Some(v) = video_format(format) {
            return Self::video(dim, width, height, array, mips, layout, flags, pipes, v);
        }
        // buffers and MSAA are not modelled
        if dim == 4 && samples <= 1 {
            return Self::volume(width, height, array, mips, format, layout, flags, pipes);
        }
        if !matches!(dim, 2 | 3) || samples > 1 {
            return Err(E_NOTIMPL);
        }
        let line = dim == 2;
        if line && (height != 1 || flags & 3 != 0 || !matches!(layout, 0 | 1 | 0x100 | 0x11B)) {
            return Err(E_INVALIDARG);
        }
        if width == 0 || width > 16384 || height == 0 || height > 16384 || array == 0 {
            return Err(E_INVALIDARG);
        }
        // depth + stencil formats: a 4-byte depth plane and a 1-byte stencil plane
        // depth + stencil formats: a 4-byte depth plane (the console's D16_UNORM_S8_UINT family,
        // 118 – 120: a 2-byte one) and a 1-byte stencil plane
        // (its R16_UNORM_X8_TYPELESS view format, 119, the library lays out as a plain 2-byte
        // colour format – and as the depth + stencil pair for a depth buffer)
        let d16s8 = matches!(format, 118 | 120) || (format == 119 && flags & 3 == 2 && mips == 1);
        let planar = matches!(format, 19..=22 | 44..=47) || d16s8;
        let (e, side) = if d16s8 || format == 119 { (1, 1) } else if planar { (2, 1) } else { element(format).ok_or(E_INVALIDARG)? };
        let mode = match layout {
            1 => 0,
            0 if line => 0, // a 1D texture is linear
            0x100..=0x11F => layout & 0x1F,
            // the choice goes by the whole format's size (D32_S8X24: 64 bits a pixel)
            0 | 2 => optimal_mode(layout, flags, if matches!(format, 19..=22) { 64 } else { (8u64 << e) / (side * side) as u64 }, width, height),
            _ => return Err(E_INVALIDARG),
        };
        let full = 32 - (width as u32).max(height).leading_zeros();
        let mips = if mips == 0 { full } else { mips };
        if mips as usize > MAX_MIPS {
            return Err(E_INVALIDARG);
        }
        let surface = |e: u32, side: u32| Surface::new(mode, e, side, side, width as u32, height, array, mips, pipes);
        let (rt, ds) = (flags & 1 != 0, flags & 2 != 0);
        if planar && layout == 2 && format != 119 {
            return Err(E_INVALIDARG); // a stencil format with the 64KB_D choice
        }
        // a depth buffer (one level: it gets an HTILE) is in the Z modes; in a color format it
        // is left empty. Render target + depth flags: a render target in a Z mode, unless the
        // format has a stencil
        let depth_buffer = ds && mips == 1 && (planar || !rt);
        if depth_buffer && mode != 24 {
            return Err(E_INVALIDARG);
        }
        let depth_format = planar || matches!(format, 39 | 40 | 53 | 55);
        // the texels of a BCn render target / depth buffer of one level are left out too
        let blank = (depth_buffer && !depth_format) || ((rt || ds) && side > 1 && mips == 1);
        // and then the resource is empty – except a render target's CMASK
        let empty = blank && ds;
        // the stencil view format of D16S8 (120): its depth plane takes no room, but in a
        // one-level depth buffer
        let stencil_only = format == 120 && !depth_buffer;
        let main = if blank || stencil_only { PlaneKind::Blank } else { PlaneKind::Surface(surface(e, side)?) };
        let stencil = if planar { Some(surface(0, 1)?) } else { None };
        // metadata planes, per slice: CMASK 1 byte per 128 pixels, HTILE per 16, of the size
        // padded to 1024 × 1024
        let meta = |div: u64| (width.div_ceil(1024) * 1024) * (height.div_ceil(1024) * 1024) as u64 / div * array as u64;
        let mut planes: Vec<(u32, PlaneKind)> = Vec::new();
        let (main_usage, stencil_usage) = if ds { (7, 8) } else if planar { (5, 6) } else { (1, 0) };
        if depth_buffer {
            planes.push((4, PlaneKind::Meta { bytes: meta(16), align: 0x1_0000 }));
        }
        let main_at = planes.len();
        planes.push((if ds && !planar && !depth_buffer { 1 } else { main_usage }, main));
        if let Some(s) = stencil {
            planes.push((stencil_usage, PlaneKind::Surface(s)));
        }
        // a render target of one level gets a CMASK (not with the 64KB_D choice or the _T modes)
        if rt && !depth_buffer && !planar && !empty && mips == 1 && layout != 2 && !(0x110..=0x113).contains(&layout) {
            planes.push((2, PlaneKind::Meta { bytes: meta(128), align: 0x2000 }));
        }
        let mut offset = 0u64;
        let planes = planes
            .into_iter()
            .map(|(usage, kind)| {
                let (bytes, align) = match &kind {
                    PlaneKind::Surface(s) => (s.size(), s.alignment()),
                    PlaneKind::Meta { bytes, align } => (*bytes, *align),
                    PlaneKind::Blank => (0, 0),
                };
                // an empty plane is at 0 and takes no room
                let at = if matches!(kind, PlaneKind::Blank) { 0 } else { offset.div_ceil(align) * align };
                offset = offset.max(at + bytes);
                Plane { usage, offset: at, kind }
            })
            .collect();
        Ok(Texture { planes, main: main_at, mips, empty, dimension: dim, tiled: layout == 2 })
    }

    /// A video-format texture: one plane of elements, or the LUMA plane and a CHROMA plane at
    /// the format's subsampling (GDK 261000, `xg_xs.h` `XG_PLANE_USAGE`; NV12 103, P010 104,
    /// P016 105, 420_OPAQUE 106, NV11 110). Rectangular (4:2:2) elements and the 2×2 / 4×1
    /// chroma planes are why `Surface::sx` exists; the swizzle arithmetic is the same one every
    /// other format uses.
    #[allow(clippy::too_many_arguments)]
    fn video(dim: u32, width: u64, height: u32, array: u32, mips: u32, layout: u32, flags: u32, pipes: crate::gpu::tiling::PipeConfig, v: VideoFormat) -> Result<Texture, HRESULT> {
        // video formats are sampled 2D textures: no render target / depth / UAV, no volume
        if !matches!(dim, 3) || flags != 0 || array == 0 || width == 0 || width > 16384 || height == 0 || height > 16384 {
            return Err(E_INVALIDARG);
        }
        let mode = match layout {
            1 => 0,
            0x100..=0x11F => layout & 0x1F,
            0 | 2 => optimal_mode(layout, 0, (8u64 << v.bytes_log2) / v.pixels_x as u64, width, height),
            _ => return Err(E_INVALIDARG),
        };
        let full = 32 - (width as u32).max(height).leading_zeros();
        let mips = if mips == 0 { full } else { mips };
        if mips as usize > MAX_MIPS {
            return Err(E_INVALIDARG);
        }
        let (w, h) = (width as u32, height);
        let luma = Surface::new(mode, v.bytes_log2, 1, v.pixels_x, w, h, array, mips, pipes)?;
        // XG_PLANE_USAGE_LUMA / CHROMA are the two-plane images' usages; a packed 4:2:2 one
        // plane holds every texel, so it is XG_PLANE_USAGE_DEFAULT
        let mut planes: Vec<(u32, PlaneKind)> = vec![(if v.chroma.is_some() { 5 } else { 1 }, PlaneKind::Surface(luma))];
        if let Some((ce, dx, dy)) = v.chroma {
            let chroma = Surface::new(mode, ce, 1, 1, w.div_ceil(dx), h.div_ceil(dy), array, mips, pipes)?;
            planes.push((6, PlaneKind::Surface(chroma)));
        }
        let mut offset = 0u64;
        let planes = planes
            .into_iter()
            .map(|(usage, kind)| {
                let (bytes, align) = match &kind {
                    PlaneKind::Surface(s) => (s.size(), s.alignment()),
                    PlaneKind::Meta { bytes, align } => (*bytes, *align),
                    PlaneKind::Blank => (0, 0),
                };
                let at = offset.div_ceil(align) * align;
                offset = offset.max(at + bytes);
                Plane { usage, offset: at, kind }
            })
            .collect();
        Ok(Texture { planes, main: 0, mips, empty: false, dimension: dim, tiled: layout == 2 })
    }

    /// A 3D texture: one plane of texels, 4KB_S unless the layout names a mode or it is a UAV
    /// (Fortnite's newer library: 4KB_S for UAVs too, in 2D as well).
    #[allow(clippy::too_many_arguments)]
    fn volume(width: u64, height: u32, depth: u32, mips: u32, format: u32, layout: u32, flags: u32, pipes: crate::gpu::tiling::PipeConfig) -> Result<Texture, HRESULT> {
        if width == 0 || width > 2048 || height == 0 || height > 2048 || depth == 0 || depth > 2048 {
            return Err(E_INVALIDARG);
        }
        // render targets / depth: their planes are not modelled
        if flags & 3 != 0 {
            return Err(E_NOTIMPL);
        }
        let (e, side) = element(format).ok_or(E_INVALIDARG)?;
        let mode = match layout {
            1 => 0,
            0x100..=0x11F => layout & 0x1F,
            // UAVs: the 2D choice, by the texels of all the depth slices
            0 if flags & 4 != 0 => optimal_mode(0, flags, (8u64 << e) / (side * side) as u64 * depth as u64, width, height),
            0 => 5,
            2 => return Err(E_NOTIMPL),
            _ => return Err(E_INVALIDARG),
        };
        let full = 32 - (width as u32).max(height).max(depth).leading_zeros();
        let mips = if mips == 0 { full } else { mips };
        if mips as usize > MAX_MIPS {
            return Err(E_INVALIDARG);
        }
        let l = Layout::new_3d(mode, e, pipes).ok_or(E_INVALIDARG)?;
        let chain = Chain::new_3d(l, width as u32, height, depth, side, mips);
        let first_tail = chain.levels.iter().position(|m| m.tail.is_some()).unwrap_or(chain.levels.len());
        let s = Surface { chain, mode, bpe: 1 << e, side, sx: 1, width: width as u32, height, array: 1, depth, first_tail };
        Ok(Texture { planes: vec![Plane { usage: 1, offset: 0, kind: PlaneKind::Surface(s) }], main: 0, mips, empty: false, dimension: 4, tiled: false })
    }

    pub fn size(&self) -> u64 {
        if self.empty {
            return 0;
        }
        self.planes.iter().map(|p| p.offset + p.bytes()).max().unwrap_or(0)
    }

    pub fn alignment(&self) -> u64 {
        self.planes.iter().map(|p| p.align()).max().unwrap_or(0x100)
    }

    /// the surface of plane `plane` and where it starts (None: metadata or no such plane)
    pub fn plane_surface(&self, plane: u32) -> Option<(&Surface, u64)> {
        let p = self.planes.get(plane as usize)?;
        match &p.kind {
            PlaneKind::Surface(s) => Some((s, p.offset)),
            PlaneKind::Meta { .. } | PlaneKind::Blank => None,
        }
    }

    /// the surface the texels are in (None: the library leaves them out)
    pub fn texels(&self) -> Option<&Surface> {
        self.plane_surface(self.main as u32).map(|(s, _)| s)
    }

    pub(crate) fn has_packed_volume_mips(&self) -> bool {
        self.texels().is_some_and(|s| s.depth > 0 && s.chain.levels.len() > 1 && s.first_tail < s.chain.levels.len())
    }

    /// byte offset of level `i` of the texels from the start of the resource's first slice
    pub fn mip_offset(&self, i: usize) -> u64 {
        self.plane_surface(self.main as u32).map_or(0, |(s, at)| at + s.mip_offset(i))
    }

    /// byte offset of element (x, y) of level `i` in slice `slice` of the texels
    pub fn element_offset(&self, i: usize, x: usize, y: usize, slice: usize) -> u64 {
        self.plane_surface(self.main as u32).map_or(0, |(s, at)| at + s.element_offset(i, x, y, slice))
    }

    /// XG_RESOURCE_LAYOUT
    pub fn write(&self, b: &mut [u8; LAYOUT_BYTES]) {
        self.write_with(b, !legacy());
    }

    /// `write` with the packed volume mip-tail element offsets (GDK 261000, `xg_xs.h`
    /// `XG_MIPLEVEL_LAYOUT.MipTailOffsetElements*`) either filled in or, for
    /// `XCL_XG_LAYOUT=legacy`, left zero.
    pub fn write_with(&self, b: &mut [u8; LAYOUT_BYTES], volume_tail_fields: bool) {
        b.fill(0);
        let q = |b: &mut [u8; LAYOUT_BYTES], o: usize, v: u64| b[o..o + 8].copy_from_slice(&v.to_le_bytes());
        let w = |b: &mut [u8; LAYOUT_BYTES], o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        q(b, 0, self.size());
        q(b, 8, self.alignment());
        w(b, 0x10, self.mips);
        w(b, 0x14, self.planes.len() as u32);
        w(b, 0x1B38, self.dimension);
        for (k, p) in self.planes.iter().enumerate() {
            let pb = PLANE + k * PLANE_BYTES;
            w(b, pb, p.usage);
            q(b, pb + 0x18, p.offset);
            match &p.kind {
                PlaneKind::Surface(s) => s.write_plane(b, pb, volume_tail_fields),
                PlaneKind::Blank => {}
                PlaneKind::Meta { bytes, align } => {
                    q(b, pb + 8, *bytes);
                    q(b, pb + 0x20, *align);
                    q(b, pb + MIP, *bytes);
                    w(b, pb + MIP + 0x20, *align as u32);
                }
            }
        }
    }
}

/// `XG_MIPLEVEL_LAYOUT`'s packed `MipTailOffsetElements`: X 11 bits, Y 11, Z 10 (GDK 261000,
/// `xg_xs.h`).
pub fn mip_tail_offsets(x: u32, y: u32, z: u32) -> u32 {
    (x & 0x7FF) | ((y & 0x7FF) << 11) | ((z & 0x3FF) << 22)
}

impl Plane {
    fn bytes(&self) -> u64 {
        match &self.kind {
            PlaneKind::Surface(s) => s.size(),
            PlaneKind::Meta { bytes, .. } => *bytes,
            PlaneKind::Blank => 0,
        }
    }

    fn align(&self) -> u64 {
        match &self.kind {
            PlaneKind::Surface(s) => s.alignment(),
            PlaneKind::Meta { align, .. } => *align,
            PlaneKind::Blank => 0,
        }
    }
}

impl Surface {
    /// `width` × `height` pixels, `array` slices, `mips` levels of `1 << e`-byte elements in
    /// swizzle mode `mode`.
    #[allow(clippy::too_many_arguments)]
    fn new(mode: u32, e: u32, side: u32, sx: u32, width: u32, height: u32, array: u32, mips: u32, pipes: crate::gpu::tiling::PipeConfig) -> Result<Surface, HRESULT> {
        // the modes the console's library takes for a 2D texture (VAR 28 / 31: not modelled)
        let bc = side > 1;
        match mode {
            0 | 1 | 2 | 5 | 6 | 9 | 10 | 17 | 18 | 21 | 22 | 25 | 26 | 27 => {}
            24 if e <= 3 && !bc => {}
            28 | 31 => return Err(E_NOTIMPL),
            _ => return Err(E_INVALIDARG),
        }
        let l = Layout::new(mode, e, pipes).ok_or(E_INVALIDARG)?;
        // a 4:2:2 element is two pixels wide: the chain counts elements, and the height is
        // halved by `side` alone
        let width_elements = if sx > side { width.div_ceil(sx) } else { width };
        let chain = Chain::new(l, width_elements, height, side, mips);
        let first_tail = chain.levels.iter().position(|m| m.tail.is_some()).unwrap_or(chain.levels.len());
        Ok(Surface { chain, mode, bpe: 1 << e, side, sx, width, height, array, depth: 0, first_tail })
    }

    pub fn size(&self) -> u64 {
        let slices = if self.depth > 0 { self.chain.layers() } else { self.array as usize };
        (self.chain.slice_bytes * slices) as u64
    }

    /// depth slices of level `i` (an array's slices) and the same padded to whole blocks
    fn slices(&self, i: usize) -> (u32, u32) {
        if self.depth == 0 {
            return (self.array, self.array);
        }
        let d = (self.depth >> i).max(1);
        if self.mode == 0 {
            return (d, self.depth); // (what the library writes for every linear level)
        }
        if self.chain.layout.block_d == 1 && self.chain.levels.len() > 1 {
            return (d, 1); // thin with mips: the library's sizes are per slice
        }
        // what a level is padded from halves rounding up, as its width and height do
        (d, self.depth.div_ceil(1 << i).next_multiple_of(self.chain.layout.block_d as u32))
    }

    pub fn alignment(&self) -> u64 {
        self.chain.layout.block_bytes as u64
    }

    /// (padded width, padded height) in elements of level `i`
    fn padded(&self, i: usize) -> (usize, usize) {
        let l = &self.chain.layout;
        if i < self.first_tail {
            let h = (self.height.div_ceil(self.side) as usize).div_ceil(1 << i);
            (self.chain.levels[i].pitch, h.div_ceil(l.block_h) * l.block_h)
        } else {
            let (mw, mh) = micro(l.elem_log2);
            let k = i - self.first_tail;
            (((l.block_w / 2) >> k).max(mw), (l.block_h >> k).max(mh))
        }
    }

    /// byte offset of level `i` from the start of a slice
    pub fn mip_offset(&self, i: usize) -> u64 {
        let m = &self.chain.levels[i];
        m.tail.unwrap_or(m.offset) as u64
    }

    /// byte offset of element (x, y) of level `i` in slice `slice`; the slice is z of the 2D
    /// patterns (the XOR modes take pipe bits from it)
    pub fn element_offset(&self, i: usize, x: usize, y: usize, slice: usize) -> u64 {
        let m = &self.chain.levels[i];
        if self.chain.layout.block_d > 1 {
            return self.chain.element_at_z(m, x, y, slice) as u64;
        }
        (slice * self.chain.slice_bytes + m.offset + self.chain.layout.offset_z(x + m.origin.0, y + m.origin.1, slice, m.pitch)) as u64
    }

    /// this surface's plane of XG_RESOURCE_LAYOUT (its header at `pb`)
    fn write_plane(&self, b: &mut [u8; LAYOUT_BYTES], pb: usize, volume_tail_fields: bool) {
        let q = |b: &mut [u8; LAYOUT_BYTES], o: usize, v: u64| b[o..o + 8].copy_from_slice(&v.to_le_bytes());
        let w = |b: &mut [u8; LAYOUT_BYTES], o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        let mips = self.chain.levels.len();
        q(b, pb + 8, self.size());
        q(b, pb + 0x10, self.chain.slice_bytes as u64);
        q(b, pb + 0x20, self.alignment());
        w(b, pb + 0x28, self.bpe);
        w(b, pb + 0x2C, self.first_tail as u32);
        w(b, pb + 0x30, (mips - self.first_tail) as u32);
        for i in 0..mips {
            let m = &self.chain.levels[i];
            let r = pb + MIP + i * MIP_BYTES;
            let tail = i >= self.first_tail;
            let (pw, ph) = self.padded(i);
            let bytes = (pw * ph) as u64 * self.bpe as u64;
            let (slices, padded_slices) = self.slices(i);
            q(b, r, if self.depth > 0 { bytes * padded_slices as u64 } else { bytes });
            q(b, r + 8, self.mip_offset(i));
            q(b, r + 0x10, bytes);
            w(b, r + 0x18, pw as u32 * self.sx);
            w(b, r + 0x1C, pw as u32 * self.bpe);
            w(b, r + 0x20, if tail { 0x100 } else { self.alignment() as u32 });
            w(b, r + 0x24, pw as u32);
            w(b, r + 0x28, ph as u32);
            w(b, r + 0x2C, padded_slices);
            w(b, r + 0x30, m.width as u32);
            w(b, r + 0x34, m.height as u32);
            w(b, r + 0x38, (self.width >> i).max(1));
            w(b, r + 0x3C, (self.height >> i).max(1));
            w(b, r + 0x40, slices);
            w(b, r + 0x44, 1);
            // the tail is in 256-byte tiles of the same kind (S 1, D 2, R 3; Z keeps its mode)
            w(b, r + 0x48, if tail && !self.mode.is_multiple_of(4) { self.mode % 4 } else { self.mode });
            if !tail && (24..=27).contains(&self.mode) {
                w(b, r + 0x50, 0x8000);
                w(b, r + 0x58, 0x8000);
            }
            w(b, r + 0x60, self.chain.layout.block_d as u32);
            // a volume's tail level is split across the tail block's slices, so its place in it
            // is given in elements (GDK 261000, `xg_xs.h` XG_MIPLEVEL_LAYOUT: the fields apply
            // to a tail level whose OffsetBytes does not locate it); the console's own 2D
            // layouts leave them zero (checked field by field against xg_xs.dll)
            if tail && volume_tail_fields && self.depth > 0 {
                let (ox, oy) = m.origin;
                w(b, r + 0x68, mip_tail_offsets(ox as u32, oy as u32, 0));
            }
            w(b, r + 0x64, tail as u32);
        }
    }
}

// ---------------------------------------------------------------------------------------
// the computer
// ---------------------------------------------------------------------------------------

#[repr(C)]
struct Computer {
    vtbl: *const usize,
    refs: AtomicU32,
    tex: Texture,
}

fn vtbl() -> &'static [usize] {
    static V: OnceLock<&'static [usize]> = OnceLock::new();
    V.get_or_init(|| {
        // GetTexelCoordinate (7) has no model here (it is the inverse of the texel addressing)
        let (texel_coordinate, _) = crate::stubs::make_stub_info("xg_xs.dll", "XGTextureAddressComputer::GetTexelCoordinate", E_NOTIMPL as u32 as u64);
        let v = vec![
            add_ref as usize,
            release as usize,
            get_resource_layout as usize,
            get_size as usize,
            get_alignment as usize,
            get_mip_offset as usize,
            get_texel_offset as usize,
            texel_coordinate,
            copy_into as usize,
            copy_from as usize,
            get_resource_tiling as usize,
            get_texture_view_descriptor as usize,
            is_tiled_resource as usize,
            get_swizzle_pattern_info as usize,
        ];
        Box::leak(v.into_boxed_slice())
    })
}

unsafe fn tex<'a>(p: *mut c_void) -> &'a Texture {
    &(*(p as *const Computer)).tex
}

/// `HRESULT XGSuggestSwizzleMode(const XG_RESOURCE_DESC*, XG_SUGGEST_SWIZZLE_MODE_FLAGS,
/// XG_TEXTURE_LAYOUT* out)` (GDK 261000, `xg_xs.h`; a retail game passes 0 and its desc's own
/// layout field as `out`): the explicit layout (0x100 | mode) the library takes for `Layout` 0.
/// The choice itself is checked against the console's library (`optimal_mode`), this function
/// is not – none at hand exports it. The flags are the header's optimize-for-performance (1) /
/// optimize-for-memory-footprint (2), which the model does not distinguish.
pub unsafe extern "system" fn XGSuggestSwizzleMode(desc: *const u8, _flags: u32, out: *mut u32) -> HRESULT {
    if desc.is_null() || out.is_null() {
        return E_POINTER;
    }
    library_init();
    let mut d: [u8; 0x38] = (desc as *const [u8; 0x38]).read_unaligned();
    d[0x2C..0x30].fill(0);
    if d[0] == 2 {
        *out = 0x100; // a 1D texture: linear
        return S_OK;
    }
    let r = Texture::new(&d).and_then(|t| t.texels().map(|s| s.mode).ok_or(E_NOTIMPL));
    let mode = match r {
        Ok(m) => m,
        // not modelled (MSAA, 3D render targets): the usual choice by use
        Err(_) => {
            let u = |o: usize| u32::from_le_bytes(d[o..o + 4].try_into().unwrap());
            let bits = element(u(0x20)).map_or(32, |(e, _)| 8u64 << e);
            optimal_mode(0, u(0x30), bits, u64::from_le_bytes(d[0x10..0x18].try_into().unwrap()), u(0x18))
        }
    };
    *out = 0x100 | mode;
    S_OK
}

/// `HRESULT XGCreateTextureComputer(const XG_RESOURCE_DESC*, XGTextureAddressComputer**)`
/// (GDK 261000, `xg_xs.h`; the header's `XG_RESOURCE_DESC` is D3D12's, 0x38 bytes). `Layout` 2
/// marks a tiled resource (`IsTiledResource`); the computer creation implicitly initializes
/// the library, as the header documents.
pub unsafe extern "system" fn XGCreateTextureComputer(desc: *const u8, out: *mut *mut c_void) -> HRESULT {
    if desc.is_null() || out.is_null() {
        return E_POINTER;
    }
    *out = std::ptr::null_mut();
    library_init();
    match Texture::new(&*(desc as *const [u8; 0x38])) {
        Ok(tex) => {
            *out = Box::into_raw(Box::new(Computer { vtbl: vtbl().as_ptr(), refs: AtomicU32::new(1), tex })) as *mut c_void;
            S_OK
        }
        Err(hr) => {
            static N: AtomicU32 = AtomicU32::new(0);
            if N.fetch_add(1, Ordering::Relaxed) < 8 {
                let d = &*(desc as *const [u8; 0x38]);
                crate::xlog_warn!("XGCreateTextureComputer {hr:#x}: {:x?}", &d[..0x34]);
            }
            hr
        }
    }
}

unsafe extern "system" fn add_ref(p: *mut c_void) -> u32 {
    (*(p as *const Computer)).refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn release(p: *mut c_void) -> u32 {
    let n = (*(p as *const Computer)).refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if n == 0 {
        drop(Box::from_raw(p as *mut Computer));
    }
    n
}

unsafe extern "system" fn get_resource_layout(p: *mut c_void, out: *mut u8) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    tex(p).write(&mut *(out as *mut [u8; LAYOUT_BYTES]));
    S_OK
}

unsafe extern "system" fn get_size(p: *mut c_void) -> u64 {
    tex(p).size()
}

unsafe extern "system" fn get_alignment(p: *mut c_void) -> u64 {
    tex(p).alignment()
}

unsafe extern "system" fn get_mip_offset(p: *mut c_void, plane: u32, mip: u32) -> u64 {
    match tex(p).plane_surface(plane) {
        Some((s, at)) if (mip as usize) < s.chain.levels.len() => at + s.mip_offset(mip as usize),
        _ => 0,
    }
}

unsafe extern "system" fn get_texel_offset(p: *mut c_void, plane: u32, mip: u32, x: u64, y: u32, slice: u32, _sample: u32, bit: *mut u32) -> u64 {
    if !bit.is_null() {
        *bit = 0;
    }
    match tex(p).plane_surface(plane) {
        Some((s, at)) if (mip as usize) < s.chain.levels.len() && slice < s.slices(mip as usize).0 => at + s.element_offset(mip as usize, x as usize, y as usize, slice as usize),
        _ => 0,
    }
}

/// #11 `GetTextureViewDescriptor(plane, XG_DESCRIPTOR_TEXTURE_VIEW*)`: the console's native
/// texture descriptor is not modelled, so a plane that exists gets the documented failure with
/// its 8 dwords zeroed, and one that does not `E_INVALIDARG` (GDK 261000, `xg_xs.h`).
unsafe extern "system" fn get_texture_view_descriptor(p: *mut c_void, plane: u32, out: *mut u32) -> HRESULT {
    if !out.is_null() {
        std::ptr::write_bytes(out, 0, 8);
    }
    let t = tex(p);
    if t.planes.get(plane as usize).is_none_or(|q| !matches!(q.kind, PlaneKind::Surface(_))) {
        return E_INVALIDARG;
    }
    static N: AtomicU32 = AtomicU32::new(0);
    note(&N, format!("XGTextureAddressComputer::GetTextureViewDescriptor(plane {plane}): E_NOTIMPL"));
    E_NOTIMPL
}

/// #12 `bool IsTiledResource()`: the resource was described with `Layout` 2
/// (`XG_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE`) or `XG_RESOURCE_MISC_TILED`.
unsafe extern "system" fn is_tiled_resource(p: *mut c_void) -> bool {
    tex(p).tiled
}

/// #13 `GetSwizzlePatternInfo(plane, XG_SWIZZLE_PATTERN_INFO*)`: the swizzle block's size in
/// elements and its depth in slices (GDK 261000, `xg_xs.h` `XG_SWIZZLE_PATTERN_INFO`). The
/// equation index is documented as internal and is left 0; metadata planes cannot be described
/// (the header says only non-metadata surfaces).
unsafe extern "system" fn get_swizzle_pattern_info(p: *mut c_void, plane: u32, out: *mut [u32; 4]) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    *out = [0; 4];
    let t = tex(p);
    let Some((s, _)) = t.plane_surface(plane) else { return E_INVALIDARG };
    let l = &s.chain.layout;
    *out = [0, l.block_w as u32, l.block_h as u32, l.block_d as u32];
    S_OK
}

/// #10 GetResourceTiling(&tiles, &packed mip info, &tile shape, &count, first subresource,
/// tilings) – D3D12's, for the texture's 64 KiB tiles (as the console's library answers: other
/// swizzle modes E_FAIL; the mip tail is tile 0 of a slice; `count` comes back as the standard
/// – not packed – subresources among the asked ones, written at their index from `first`, the
/// packed ones left as they were). Volumes: not modelled (E_NOTIMPL).
unsafe extern "system" fn get_resource_tiling(p: *mut c_void, tiles: *mut u32, packed: *mut [u32; 3], shape: *mut [u32; 3], count: *mut u32, first: u32, out: *mut [u32; 3]) -> HRESULT {
    let Some(s) = tex(p).texels() else { return E_FAIL };
    if s.depth > 0 {
        return E_NOTIMPL;
    }
    let l = &s.chain.layout;
    if l.block_bytes != TILE_BYTES {
        return E_FAIL;
    }
    let tile = TILE_BYTES as u64;
    let mips = s.chain.levels.len();
    let std_mips = s.first_tail.min(mips);
    if !tiles.is_null() {
        *tiles = s.size().div_ceil(tile) as u32;
    }
    if !packed.is_null() {
        let n_packed = (mips - std_mips) as u32;
        let tail_tiles = if n_packed > 0 { 1 } else { 0 };
        *packed = [std_mips as u32 | n_packed << 8, tail_tiles, 0];
    }
    if !shape.is_null() {
        *shape = [(l.block_w as u32) * s.side, (l.block_h as u32) * s.side, l.block_d as u32];
    }
    if !count.is_null() {
        let asked = *count as usize;
        let subs = mips * s.array as usize;
        let mut written = 0u32;
        for k in 0..asked {
            let sub = first as usize + k;
            if sub >= subs {
                break;
            }
            let (i, slice) = (sub % mips, sub / mips);
            if i >= std_mips {
                continue;
            }
            written += 1;
            if !out.is_null() {
                let (pw, ph) = s.padded(i);
                let start = (slice as u64 * s.chain.slice_bytes as u64 + s.mip_offset(i)) / tile;
                *out.add(k) = [pw.div_ceil(l.block_w) as u32, ph.div_ceil(l.block_h) as u32 | 1 << 16, start as u32];
            }
        }
        *count = written;
    }
    S_OK
}

/// bytes of a tiled resource's tile
const TILE_BYTES: usize = 0x1_0000;

/// (surface, its offset, level, slice) of a subresource (mip + slice × mips) of a plane
fn subresource(t: &Texture, plane: u32, sub: u32) -> Option<(&Surface, u64, usize, usize)> {
    let (s, at) = t.plane_surface(plane)?;
    let mips = s.chain.levels.len();
    let (i, k) = (sub as usize % mips, sub as usize / mips);
    (k < s.array as usize).then_some((s, at, i, k))
}

/// rows of `src` (`row_pitch` apart) → the level's place in `dst` (the whole resource)
unsafe extern "system" fn copy_into(p: *mut c_void, dst: *mut u8, plane: u32, sub: u32, src: *const u8, row_pitch: u32, slice_pitch: u32) -> HRESULT {
    let Some((t, at, i, k)) = subresource(tex(p), plane, sub).filter(|_| !dst.is_null() && !src.is_null()) else { return E_INVALIDARG };
    let m = t.chain.levels[i];
    let row = m.width * t.bpe as usize;
    if t.depth > 0 {
        let mut linear = vec![0u8; row * m.height * m.depth];
        for (n, to) in linear.chunks_exact_mut(row).enumerate() {
            let from = n / m.height * slice_pitch as usize + n % m.height * row_pitch as usize;
            to.copy_from_slice(std::slice::from_raw_parts(src.add(from), row));
        }
        t.chain.tile_volume(std::slice::from_raw_parts_mut(dst.add(at as usize), t.size() as usize), i, &linear);
        return S_OK;
    }
    let mut linear = vec![0u8; row * m.height];
    for y in 0..m.height {
        linear[y * row..(y + 1) * row].copy_from_slice(std::slice::from_raw_parts(src.add(y * row_pitch as usize), row));
    }
    let slice = std::slice::from_raw_parts_mut(dst.add(at as usize + k * t.chain.slice_bytes), t.chain.slice_bytes);
    t.chain.tile_level(slice, i, k, &linear);
    S_OK
}

/// the level's place in `src` (the whole resource) → rows of `dst` (`row_pitch` apart)
unsafe extern "system" fn copy_from(p: *mut c_void, dst: *mut u8, plane: u32, sub: u32, _arg4: u32, src: *const u8, row_pitch: u32, slice_pitch: u32) -> HRESULT {
    let Some((t, at, i, k)) = subresource(tex(p), plane, sub).filter(|_| !dst.is_null() && !src.is_null()) else { return E_INVALIDARG };
    let m = t.chain.levels[i];
    let row = m.width * t.bpe as usize;
    if t.depth > 0 {
        let linear = t.chain.detile_volume(std::slice::from_raw_parts(src.add(at as usize), t.size() as usize), i);
        for (n, from) in linear.chunks_exact(row).enumerate() {
            let to = n / m.height * slice_pitch as usize + n % m.height * row_pitch as usize;
            std::ptr::copy_nonoverlapping(from.as_ptr(), dst.add(to), row);
        }
        return S_OK;
    }
    let slice = std::slice::from_raw_parts(src.add(at as usize + k * t.chain.slice_bytes), t.chain.slice_bytes);
    let linear = t.chain.detile_level(slice, i, k);
    for y in 0..m.height {
        std::ptr::copy_nonoverlapping(linear[y * row..].as_ptr(), dst.add(y * row_pitch as usize), row);
    }
    S_OK
}

// ---------------------------------------------------------------------------------------
// the library's own state
// ---------------------------------------------------------------------------------------

const S_FALSE: HRESULT = 1;

/// `XGInitializeLibrary` / `XGTerminateLibrary`: `S_OK` the first time, `S_FALSE` when the
/// library is already in that state (GDK 261000, `xg_xs.h`). The header documents an implicit
/// initialization in the computer creation methods and `XGSetHardwareVersion`.
struct Lifecycle {
    up: AtomicBool,
}

impl Lifecycle {
    const fn new() -> Self {
        Lifecycle { up: AtomicBool::new(false) }
    }

    fn init(&self) -> HRESULT {
        if self.up.swap(true, Ordering::Relaxed) { S_FALSE } else { S_OK }
    }

    fn terminate(&self) -> HRESULT {
        if self.up.swap(false, Ordering::Relaxed) { S_OK } else { S_FALSE }
    }
}

static LIB: Lifecycle = Lifecycle::new();

fn library_init() {
    LIB.init();
}

pub unsafe extern "system" fn XGInitializeLibrary() -> HRESULT {
    LIB.init()
}

pub unsafe extern "system" fn XGTerminateLibrary() -> HRESULT {
    LIB.terminate()
}

/// `XG_HARDWARE_VERSION_XBOX_SCARLETT_LOCKHART` – the layer's own device type until a title
/// says otherwise.
static HARDWARE: AtomicU32 = AtomicU32::new(4);
static HARDWARE_CALLS: AtomicU32 = AtomicU32::new(0);

/// `void XGSetHardwareVersion(XG_HARDWARE_VERSION)`: the header's 0-6 (Xbox One, One S, One X,
/// One X devkit, Scarlett Lockhart, Scarlett Anaconda, Scarlett devkit). Recorded — the layout
/// model takes its pipe / packer configuration from the layer's device type
/// (`gpu::texture::console_pipes`), which is the Lockhart/Anaconda choice the user makes, so a
/// title's version cannot silently disagree with the layouts verified against the console.
pub unsafe extern "system" fn XGSetHardwareVersion(version: u32) {
    if version > 6 {
        note(&HARDWARE_CALLS, format!("XGSetHardwareVersion({version:#x}): not an XG_HARDWARE_VERSION"));
        return;
    }
    library_init();
    HARDWARE.store(version, Ordering::Relaxed);
    note(&HARDWARE_CALLS, format!("XGSetHardwareVersion({version})"));
}

static LOCKS: AtomicBool = AtomicBool::new(false);

/// `void XGEnableExclusiveLocking(BOOL)`: recorded; the layout computation here has no shared
/// mutable state to guard, and the header's `XGEnterExclusiveLock` contract (FALSE when the
/// locking is disabled) is what a title can observe.
pub unsafe extern "system" fn XGEnableExclusiveLocking(enabled: i32) {
    LOCKS.store(enabled != 0, Ordering::Relaxed);
}

/// `BOOL XGEnterExclusiveLock()`: TRUE when exclusive locking is enabled, else FALSE.
pub unsafe extern "system" fn XGEnterExclusiveLock() -> i32 {
    i32::from(LOCKS.load(Ordering::Relaxed))
}

/// `void XGLeaveExclusiveLock()`: nothing to release; see `XGEnterExclusiveLock`.
pub unsafe extern "system" fn XGLeaveExclusiveLock() {}

// ---------------------------------------------------------------------------------------
// the layout family
// ---------------------------------------------------------------------------------------

/// The descriptor structs of GDK 261000's `xg_xs.h`, in bytes: XG_TEXTURE1D_DESC 0x28,
/// XG_TEXTURE2D_DESC 0x34, XG_TEXTURE3D_DESC 0x2C, XG_BUFFER_DESC 0x18.
#[derive(Clone, Copy, Debug)]
enum DescKind {
    One,
    Two,
    Three,
}

/// XG_BIND_FLAG's and XG_CPU_ACCESS_FLAG's defined bits, and the bits XG_RESOURCE_MISC_FLAG
/// defines (0x1 GENERATE_MIPS, 0x4 TEXTURECUBE, 0x10 DRAWINDIRECT_ARGS, 0x20
/// BUFFER_ALLOW_RAW_VIEWS, 0x40 BUFFER_STRUCTURED, 0x80 RESOURCE_CLAMP, 0x1000
/// RESTRICTED_CONTENT, 0x8000 FORCE_TEXTURE_COMPATIBILITY, 0x20000 ESRAM_RESIDENT, 0x80000
/// NO_COLOR_COMPRESSION, 0x100000 NO_DEPTH_COMPRESSION, 0x200000 NO_STENCIL_COMPRESSION,
/// 0x400000 ALLOW_DCC, 0x4000000 TILE_POOL, 0x8000000 TILED).
const BIND_BITS: u32 = 0x6FF;
const CPU_ACCESS_BITS: u32 = 0x3_0000;
const MISC_BITS: u32 = 0x0C7A_90F5;
const MISC_TILED: u32 = 0x0800_0000;

/// The D3D12-style (0x38-byte) desc a GDK texture desc describes, with the layout functions'
/// documented `E_INVALIDARG` cases checked: a nonzero `Pitch`, `XG_USAGE_DYNAMIC`, `XG_USAGE_STAGING`
/// without `XG_SWIZZLE_MODE_LINEAR`, a swizzle mode outside 0-31, flags outside the header's
/// sets (GDK 261000, `xg_xs.h`; the E_INVALIDARG list is the one `XGComputeTexture2DLayout`
/// documents). Returns the desc and whether the resource is a tiled one
/// (`XG_RESOURCE_MISC_TILED`).
unsafe fn desc_to_d3d12(desc: *const u8, kind: DescKind) -> Result<([u8; 0x38], bool), HRESULT> {
    let u = |o: usize| (desc.add(o) as *const u32).read_unaligned();
    let (dim, width, height, slices, mips, format, samples, usage, bind, cpu, misc, mode, pitch) = match kind {
        DescKind::One => (2u32, u(0) as u64, 1, u(8), u(4), u(0xC), 1, u(0x10), u(0x14), u(0x18), u(0x1C), u(0x20), u(0x24)),
        DescKind::Two => (3, u(0) as u64, u(4), u(0xC), u(8), u(0x10), u(0x14), u(0x1C), u(0x20), u(0x24), u(0x28), u(0x2C), u(0x30)),
        DescKind::Three => (4, u(0) as u64, u(4), u(8), u(0xC), u(0x10), 1, u(0x14), u(0x18), u(0x1C), u(0x20), u(0x24), u(0x28)),
    };
    if pitch != 0 || usage > 3 || usage == 2 {
        return Err(E_INVALIDARG);
    }
    if bind & !BIND_BITS != 0 || cpu & !CPU_ACCESS_BITS != 0 || misc & !MISC_BITS != 0 || mode > 31 {
        return Err(E_INVALIDARG);
    }
    if usage == 3 && mode != 0 {
        return Err(E_INVALIDARG); // only a linear swizzle mode with a staging resource
    }
    let (Ok(slices), Ok(mips)) = (u16::try_from(slices), u16::try_from(mips)) else { return Err(E_INVALIDARG) };
    let mut d = [0u8; 0x38];
    d[0..4].copy_from_slice(&dim.to_le_bytes());
    d[0x10..0x18].copy_from_slice(&width.to_le_bytes());
    d[0x18..0x1C].copy_from_slice(&height.to_le_bytes());
    d[0x1C..0x1E].copy_from_slice(&slices.to_le_bytes());
    d[0x1E..0x20].copy_from_slice(&mips.to_le_bytes());
    d[0x20..0x24].copy_from_slice(&format.to_le_bytes());
    d[0x24..0x28].copy_from_slice(&samples.to_le_bytes());
    d[0x2C..0x30].copy_from_slice(&(if usage == 3 { 1 } else { 0x100 | mode }).to_le_bytes());
    // XG_BIND_RENDER_TARGET 0x20 / XG_BIND_DEPTH_STENCIL 0x40 / XG_BIND_UNORDERED_ACCESS 0x80
    // are D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET 1 / _DEPTH_STENCIL 2 / _UNORDERED_ACCESS 4
    d[0x30..0x34].copy_from_slice(&((bind & 0xE0) >> 5).to_le_bytes());
    Ok((d, misc & MISC_TILED != 0))
}

unsafe fn texture_from_desc(desc: *const u8, kind: DescKind) -> Result<Texture, HRESULT> {
    let (d, tiled) = desc_to_d3d12(desc, kind)?;
    let mut t = Texture::new_inner(&d, crate::gpu::texture::console_pipes(), legacy())?;
    t.tiled = tiled;
    Ok(t)
}

/// The layout family's shared body: the desc's layout in the caller's XG_RESOURCE_LAYOUT (0 for
/// every failure, per this module's out-parameter rule).
unsafe fn compute_layout(name: &str, desc: *const u8, out: *mut u8, kind: DescKind) -> HRESULT {
    if desc.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    std::ptr::write_bytes(out, 0, LAYOUT_BYTES);
    if legacy() {
        note(&LEGACY_CALLS, format!("{name}: E_NOTIMPL (XCL_XG_LAYOUT=legacy)"));
        return E_NOTIMPL;
    }
    match texture_from_desc(desc, kind) {
        Ok(t) => {
            t.write_with(&mut *(out as *mut [u8; LAYOUT_BYTES]), true);
            S_OK
        }
        Err(hr) => {
            static N: AtomicU32 = AtomicU32::new(0);
            note(&N, format!("{name}: {hr:#x}"));
            hr
        }
    }
}

/// The computer-creating family's shared body.
unsafe fn create_from_desc(name: &str, desc: *const u8, out: *mut *mut c_void, kind: DescKind) -> HRESULT {
    if desc.is_null() || out.is_null() {
        return E_POINTER;
    }
    *out = std::ptr::null_mut();
    library_init();
    if legacy() {
        note(&LEGACY_CALLS, format!("{name}: E_NOTIMPL (XCL_XG_LAYOUT=legacy)"));
        return E_NOTIMPL;
    }
    match texture_from_desc(desc, kind) {
        Ok(tex) => {
            *out = Box::into_raw(Box::new(Computer { vtbl: vtbl().as_ptr(), refs: AtomicU32::new(1), tex })) as *mut c_void;
            S_OK
        }
        Err(hr) => {
            static N: AtomicU32 = AtomicU32::new(0);
            note(&N, format!("{name}: {hr:#x}"));
            hr
        }
    }
}

static LEGACY_CALLS: AtomicU32 = AtomicU32::new(0);

/// `HRESULT XGComputeTexture1DLayout(const XG_TEXTURE1D_DESC*, XG_RESOURCE_LAYOUT*)`
pub unsafe extern "system" fn XGComputeTexture1DLayout(desc: *const u8, out: *mut u8) -> HRESULT {
    compute_layout("XGComputeTexture1DLayout", desc, out, DescKind::One)
}

/// `HRESULT XGComputeTexture2DLayout(const XG_TEXTURE2D_DESC*, XG_RESOURCE_LAYOUT*)`
pub unsafe extern "system" fn XGComputeTexture2DLayout(desc: *const u8, out: *mut u8) -> HRESULT {
    compute_layout("XGComputeTexture2DLayout", desc, out, DescKind::Two)
}

/// `HRESULT XGComputeTexture3DLayout(const XG_TEXTURE3D_DESC*, XG_RESOURCE_LAYOUT*)`
pub unsafe extern "system" fn XGComputeTexture3DLayout(desc: *const u8, out: *mut u8) -> HRESULT {
    compute_layout("XGComputeTexture3DLayout", desc, out, DescKind::Three)
}

/// `HRESULT XGComputeBufferLayout(const XG_BUFFER_DESC*, XG_RESOURCE_LAYOUT*)`: a buffer is one
/// linear plane of `ByteWidth` bytes, 256-byte aligned – the alignment the header gives the
/// linear mip layouts (`XG_MIPLEVEL_LAYOUT.AlignmentBytes` 256 for linear levels, GDK 261000,
/// `xg_xs.h`; `scarlett-tex-layouts` "the mip levels are 256-byte aligned"), with one element a
/// byte. The header's function has no other restrictions, so every desc succeeds; the console's
/// exact answer is not checked against a DLL here.
pub unsafe extern "system" fn XGComputeBufferLayout(desc: *const u8, out: *mut u8) -> HRESULT {
    if desc.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    let b = &mut *(out as *mut [u8; LAYOUT_BYTES]);
    b.fill(0);
    if legacy() {
        note(&LEGACY_CALLS, "XGComputeBufferLayout: E_NOTIMPL (XCL_XG_LAYOUT=legacy)".to_string());
        return E_NOTIMPL;
    }
    let bytes = (desc as *const u32).read_unaligned();
    let q = |b: &mut [u8; LAYOUT_BYTES], o: usize, v: u64| b[o..o + 8].copy_from_slice(&v.to_le_bytes());
    let w = |b: &mut [u8; LAYOUT_BYTES], o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    let (size, align, elements) = (bytes as u64, 0x100u64, bytes);
    q(b, 0, size);
    q(b, 8, align);
    w(b, 0x10, 1); // mips
    w(b, 0x14, 1); // planes
    w(b, 0x1B38, 1); // XG_RESOURCE_DIMENSION_BUFFER
    w(b, PLANE, 1); // XG_PLANE_USAGE_DEFAULT
    q(b, PLANE + 8, size);
    q(b, PLANE + 0x10, size);
    q(b, PLANE + 0x20, align);
    w(b, PLANE + 0x28, 1); // bytes per element
    w(b, PLANE + 0x2C, 1); // standard mips
    let m = PLANE + MIP;
    q(b, m, size);
    q(b, m + 0x10, size);
    w(b, m + 0x18, elements); // pitch in elements
    w(b, m + 0x1C, elements); // pitch in bytes
    w(b, m + 0x20, align as u32);
    w(b, m + 0x24, elements);
    w(b, m + 0x28, 1);
    w(b, m + 0x2C, 1);
    w(b, m + 0x30, elements);
    w(b, m + 0x34, 1);
    w(b, m + 0x38, elements);
    w(b, m + 0x3C, 1);
    w(b, m + 0x40, 1);
    w(b, m + 0x44, 1);
    w(b, m + 0x60, 1); // slice depth in elements
    S_OK
}

/// `HRESULT XGCreateTexture1DComputer(const XG_TEXTURE1D_DESC*, XGTextureAddressComputer**)`
pub unsafe extern "system" fn XGCreateTexture1DComputer(desc: *const u8, out: *mut *mut c_void) -> HRESULT {
    create_from_desc("XGCreateTexture1DComputer", desc, out, DescKind::One)
}

/// `HRESULT XGCreateTexture2DComputer(const XG_TEXTURE2D_DESC*, XGTextureAddressComputer**)`
pub unsafe extern "system" fn XGCreateTexture2DComputer(desc: *const u8, out: *mut *mut c_void) -> HRESULT {
    create_from_desc("XGCreateTexture2DComputer", desc, out, DescKind::Two)
}

/// `HRESULT XGCreateTexture3DComputer(const XG_TEXTURE3D_DESC*, XGTextureAddressComputer**)`
pub unsafe extern "system" fn XGCreateTexture3DComputer(desc: *const u8, out: *mut *mut c_void) -> HRESULT {
    create_from_desc("XGCreateTexture3DComputer", desc, out, DescKind::Three)
}

/// `HRESULT XGComputeTileShape(XG_RESOURCE_DIMENSION, XG_FORMAT, UINT BytesPerElement, UINT
/// SampleCount, XG_TILE_SHAPE* in texels, XG_TILE_SHAPE_ELEMENTS* in elements)`: a tiled
/// resource's tile is 64 KB (`XG_TILED_RESOURCE_TILE_SIZE_IN_BYTES`, GDK 261000, `xg_xs.h`) and
/// its shape is the 64 KB swizzle block of the model's tiling – the same block geometry for
/// every 64 KB mode, which is why the function has no mode parameter. `XG_FORMAT_UNKNOWN` takes
/// `BytesPerElement` (1, 2, 4, 8 or 16) and reports no texel shape, as the header says; a
/// sample count above one is folded into the element size, and one whose element would exceed
/// 16 bytes is not modelled (`E_NOTIMPL`).
pub unsafe extern "system" fn XGComputeTileShape(dim: u32, format: u32, bpe: u32, samples: u32, texels: *mut [u32; 3], elements: *mut [u32; 3]) -> HRESULT {
    if !texels.is_null() {
        *texels = [0; 3];
    }
    if !elements.is_null() {
        *elements = [0; 3];
    }
    let sample_ok = if dim == 3 { matches!(samples, 1 | 2 | 4 | 8) } else { samples == 1 };
    if !sample_ok || !matches!(dim, 1..=4) {
        return E_INVALIDARG;
    }
    if legacy() {
        note(&LEGACY_CALLS, "XGComputeTileShape: E_NOTIMPL (XCL_XG_LAYOUT=legacy)".to_string());
        return E_NOTIMPL;
    }
    let (e, px, py, unknown_format) = if format == 0 {
        if !matches!(bpe, 1 | 2 | 4 | 8 | 16) {
            return E_INVALIDARG;
        }
        (bpe.trailing_zeros(), 1, 1, true)
    } else if let Some((e, side)) = element(format) {
        (e, side, side, false)
    } else if let Some(v) = video_format(format) {
        (v.bytes_log2, v.pixels_x, v.pixels_y, false)
    } else {
        return E_INVALIDARG;
    };
    let total = e + samples.trailing_zeros();
    if total > 4 {
        return E_NOTIMPL;
    }
    // the 64 KB block's dimensions do not depend on the pipe / packer configuration
    let pipes = crate::gpu::texture::console_pipes();
    let l = if dim == 4 { Layout::new_3d(9, total, pipes) } else { Layout::new(9, total, pipes) };
    let Some(l) = l else { return E_NOTIMPL };
    let shape = [l.block_w as u32, l.block_h as u32, l.block_d as u32];
    if !elements.is_null() {
        *elements = if dim == 1 || dim == 2 { [shape[0] * shape[1] * shape[2], 1, 1] } else { shape };
    }
    if !texels.is_null() && !unknown_format {
        *texels = if dim == 1 || dim == 2 { [shape[0] * shape[1] * shape[2] * px, py, 1] } else { [shape[0] * px, shape[1] * py, shape[2]] };
    }
    S_OK
}

/// `XG_SWIZZLE_MODE XGComputeOptimalSwizzleMode(XG_RESOURCE_DIMENSION, XG_FORMAT, UINT Width,
/// UINT Height, UINT DepthOrArraySize, UINT SampleCount, UINT BindFlags, UINT MiscFlags)`:
/// linear for buffers and 1D textures, the model's 2D choice for 2D ones (`optimal_mode`: depth
/// 64KB_Z_X, tiled 64KB_D, render targets 64KB_R_X, UAVs by size, else 4KB_S) and 4KB_S for
/// volumes (the 2D choice for a UAV, by the texels of all depth slices). A derived helper; the
/// deprecated function's exact answers are not checked against a DLL.
pub unsafe extern "system" fn XGComputeOptimalSwizzleMode(dim: u32, format: u32, width: u32, height: u32, depth_or_array: u32, samples: u32, bind: u32, misc: u32) -> u32 {
    if legacy() {
        return 0;
    }
    let flags = (bind & 0xE0) >> 5;
    let bits = format_bits(format);
    let tiled = misc & MISC_TILED != 0;
    let depth = flags & 2 != 0;
    match dim {
        4 => {
            if depth {
                24
            } else if tiled {
                10
            } else if flags & 4 != 0 {
                optimal_mode(0, flags, bits * depth_or_array.max(1) as u64, width as u64, height)
            } else if flags & 1 != 0 {
                optimal_mode(0, flags, bits, width as u64, height)
            } else {
                5
            }
        }
        0..=2 => 0, // a buffer, a 1D texture (GDK 261000, scarlett-tex-layouts: "linear, used for all 1D textures")
        _ => {
            let layout = if tiled && !depth { 2 } else { 0 };
            let _ = samples;
            optimal_mode(layout, flags, bits, width as u64, height)
        }
    }
}

/// bits a pixel of `format`: the model's element size (a BCn block counts as one element), the
/// 64-bit depth + stencil formats, the 16-bit ones, a video format's element over its pixels.
fn format_bits(format: u32) -> u64 {
    match format {
        19..=22 => 64,
        118..=120 => 16,
        _ => {
            if let Some((e, side)) = element(format) {
                (8u64 << e) / (side * side) as u64
            } else if let Some(v) = video_format(format) {
                (8u64 << v.bytes_log2) / v.pixels_x as u64
            } else {
                32
            }
        }
    }
}

/// `VOID XGComputeOptimalDepthStencilSwizzleMode(XG_FORMAT, UINT Width, UINT Height, UINT
/// DepthOrArraySize, UINT SampleCount, BOOL Compressed, BOOL TiledResource, BOOL
/// TextureCompatible, XG_SWIZZLE_MODE* pDepthSwizzleMode)`: 64KB_Z_X, the swizzle mode the
/// header's table requires for depth stencil targets (`scarlett-tex-layouts`), which is also the
/// only mode the model accepts for a depth buffer. A format that is not a depth format has no
/// answer from the header (the function returns nothing); `XG_SWIZZLE_MODE_INVALID` is written.
pub unsafe extern "system" fn XGComputeOptimalDepthStencilSwizzleMode(format: u32, _width: u32, _height: u32, _depth: u32, _samples: u32, _compressed: i32, _tiled: i32, _compatible: i32, out: *mut u32) {
    if out.is_null() || legacy() {
        return;
    }
    if !depth_format(format) {
        static N: AtomicU32 = AtomicU32::new(0);
        note(&N, format!("XGComputeOptimalDepthStencilSwizzleMode({format}): not a depth format"));
        *out = u32::MAX; // XG_SWIZZLE_MODE_INVALID
        return;
    }
    *out = 24;
}

/// The depth formats: the depth-stencil ones (20, 45, 118), the depth-only ones (40, 55), the
/// two stencil-side view formats of the D16 family (119, 120) and the typeless formats a depth
/// view can be made from (19, 39, 44, 53).
fn depth_format(f: u32) -> bool {
    matches!(f, 19 | 20 | 39 | 40 | 44 | 45 | 53 | 55 | 118 | 119 | 120)
}

/// `HRESULT XGValidateDepthStencilSwizzleMode(XG_FORMAT, UINT SampleCount, XG_SWIZZLE_MODE)`:
/// `E_INVALIDARG` when the format is not a depth format or the mode cannot be a depth buffer's
/// in any circumstances, `E_FAIL` when it cannot be one for this format and sample count, `S_OK`
/// otherwise (GDK 261000, `xg_xs.h`). 64KB_Z_X is the only mode the header allows for a depth
/// stencil target, so every other mode is the `E_INVALIDARG` case.
pub unsafe extern "system" fn XGValidateDepthStencilSwizzleMode(format: u32, samples: u32, mode: u32) -> HRESULT {
    if legacy() {
        return E_NOTIMPL;
    }
    if !depth_format(format) || !matches!(samples, 1 | 2 | 4 | 8) {
        return E_INVALIDARG;
    }
    if mode != 24 {
        return E_INVALIDARG;
    }
    S_OK
}

// ---------------------------------------------------------------------------------------
// what the model does not answer
// ---------------------------------------------------------------------------------------

/// The documented failure of an entry point the model has no answer for: `E_NOTIMPL`, every
/// pointer-sized out-parameter zeroed by the caller's wrapper, the first calls logged.
unsafe fn unimplemented(name: &str, n: &AtomicU32) -> HRESULT {
    note(n, format!("{name}: E_NOTIMPL (not modelled)"));
    E_NOTIMPL
}

/// `HRESULT XGCreateBVHComputer(XGBVHComputer**)`: there is no BVH layout model here.
pub unsafe extern "system" fn XGCreateBVHComputer(out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    *out = std::ptr::null_mut();
    static N: AtomicU32 = AtomicU32::new(0);
    unimplemented("XGCreateBVHComputer", &N)
}

/// `HRESULT XGCreateBVHComputer2(ID3D12Device*, XGBVHComputer**)`: see `XGCreateBVHComputer`.
pub unsafe extern "system" fn XGCreateBVHComputer2(_device: *mut c_void, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    *out = std::ptr::null_mut();
    static N: AtomicU32 = AtomicU32::new(0);
    unimplemented("XGCreateBVHComputer2", &N)
}

/// `HRESULT XGCreateTextureComputerFromDescriptor(const XG_DESCRIPTOR_TEXTURE_VIEW*, XGTextureAddressComputer**)`:
/// the descriptor is the console's opaque 8-dword texture view descriptor, which only
/// `GetTextureViewDescriptor` produces (and that answers E_NOTIMPL here), so there is nothing
/// to decode.
pub unsafe extern "system" fn XGCreateTextureComputerFromDescriptor(_desc: *const u8, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    *out = std::ptr::null_mut();
    static N: AtomicU32 = AtomicU32::new(0);
    unimplemented("XGCreateTextureComputerFromDescriptor", &N)
}

/// `HRESULT XGValidateDescriptor(UINT DescriptorDwordCount, const UINT* pDescriptor, UINT Flags)`:
/// the console's descriptor encoding is not modelled.
pub unsafe extern "system" fn XGValidateDescriptor(_count: u32, _desc: *const u32, _flags: u32) -> HRESULT {
    static N: AtomicU32 = AtomicU32::new(0);
    unimplemented("XGValidateDescriptor", &N)
}

/// `HRESULT XGShuffleTextureBufferForDirectStorage(const void* pSourceData, void* pDestData,
/// SIZE_T BufferSizeBytes, XG_FORMAT TextureFormat, UINT32* DStorageSwizzleMode)`: the transform
/// (BC1/BC3/BC4/BC5 for DirectStorage) is not modelled; no swizzle mode is reported.
pub unsafe extern "system" fn XGShuffleTextureBufferForDirectStorage(_src: *const c_void, _dst: *mut c_void, _bytes: usize, _format: u32, mode: *mut u32) -> HRESULT {
    if !mode.is_null() {
        *mode = 0;
    }
    static N: AtomicU32 = AtomicU32::new(0);
    unimplemented("XGShuffleTextureBufferForDirectStorage", &N)
}

/// `HRESULT XGEncodeDCC(UINT32 DataSizeBlocks, const void* pSourceData, void* pDestData,
/// void* pDestKeys, UINT* pDestCompressedSizes, XG_FORMAT, XG_SWIZZLE_MODE,
/// XG_RESOURCE_DIMENSION, const XG_DCC_OPTIONS*)`: the delta colour compression codec is not
/// modelled; the per-block sizes come back zero.
pub unsafe extern "system" fn XGEncodeDCC(blocks: u32, _src: *const c_void, _dst: *mut c_void, _keys: *mut c_void, sizes: *mut u32, _format: u32, _mode: u32, _dim: u32, _options: *const u8) -> HRESULT {
    if !sizes.is_null() {
        std::ptr::write_bytes(sizes, 0, blocks as usize);
    }
    static N: AtomicU32 = AtomicU32::new(0);
    unimplemented("XGEncodeDCC", &N)
}

/// `HRESULT XGDecodeDCC(UINT32 DataSizeBlocks, const void* pSourceData, const void* pSourceKeys,
/// void* pDestData, XG_FORMAT, XG_SWIZZLE_MODE, XG_RESOURCE_DIMENSION, const XG_DCC_OPTIONS*)`:
/// see `XGEncodeDCC`.
pub unsafe extern "system" fn XGDecodeDCC(_blocks: u32, _src: *const c_void, _keys: *const c_void, _dst: *mut c_void, _format: u32, _mode: u32, _dim: u32, _options: *const u8) -> HRESULT {
    static N: AtomicU32 = AtomicU32::new(0);
    unimplemented("XGDecodeDCC", &N)
}

/// `HRESULT XGDecodeDCCSurface(UINT, UINT, XG_FORMAT, XG_SWIZZLE_MODE, const XG_DCC_OPTIONS*,
/// UINT64, UINT64, const void*, const void*, void*)`: see `XGEncodeDCC`.
pub unsafe extern "system" fn XGDecodeDCCSurface(_a: u32, _b: u32, _format: u32, _mode: u32, _options: *const u8, _c: u64, _d: u64, _src: *const c_void, _keys: *const c_void, _dst: *mut c_void) -> HRESULT {
    static N: AtomicU32 = AtomicU32::new(0);
    unimplemented("XGDecodeDCCSurface", &N)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc(width: u64, height: u32, array: u16, mips: u16, format: u32, layout: u32) -> [u8; 0x38] {
        let mut d = [0u8; 0x38];
        d[0..4].copy_from_slice(&3u32.to_le_bytes());
        d[0x10..0x18].copy_from_slice(&width.to_le_bytes());
        d[0x18..0x1C].copy_from_slice(&height.to_le_bytes());
        d[0x1C..0x1E].copy_from_slice(&array.to_le_bytes());
        d[0x1E..0x20].copy_from_slice(&mips.to_le_bytes());
        d[0x20..0x24].copy_from_slice(&format.to_le_bytes());
        d[0x24..0x28].copy_from_slice(&1u32.to_le_bytes());
        d[0x2C..0x30].copy_from_slice(&layout.to_le_bytes());
        d
    }

    /// As the console's library answers (seen on it): RGBA8 256×256, full chain, 64KB_S.
    #[test]
    fn rgba8_64kb_s_layout() {
        let t = Texture::new(&desc(256, 256, 1, 0, 28, 0x109)).unwrap();
        let mut b = [0u8; LAYOUT_BYTES];
        t.write(&mut b);
        let q = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
        let w = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        assert_eq!((q(0), q(8), w(0x10), w(PLANE + 0x2C), w(PLANE + 0x30)), (0x60000, 0x10000, 9, 2, 7));
        let mip = |i: usize, k: usize| w(PLANE + MIP + i * MIP_BYTES + 4 * k);
        let offsets: Vec<u32> = (0..9).map(|i| mip(i, 2)).collect();
        assert_eq!(offsets, [0x20000, 0x10000, 0x8000, 0x4000, 0x2000, 0x1000, 0x800, 0x600, 0x500]);
        assert_eq!((mip(2, 0), mip(2, 9), mip(2, 10), mip(2, 18), mip(6, 9), mip(6, 10)), (0x8000, 0x40, 0x80, 1, 8, 8));
        assert_eq!(optimal_mode(0, 0, 32, 256, 256), 5);
    }


    // -----------------------------------------------------------------------------------
    // the library's surface: 27 exports (GDK 261000, xg_xs.lib / xg_xs.dll)
    // -----------------------------------------------------------------------------------

    /// Every entry point of `xg_xs.lib` (27, dumpbin /exports; the DLL exports these unmangled
    /// names) is answered here, so none falls through to the auto-stub.
    #[test]
    fn exports_are_all_twenty_seven_entry_points() {
        let names: Vec<&str> = exports().iter().map(|(n, _)| *n).collect();
        assert_eq!(
            names,
            [
                "XGComputeBufferLayout",
                "XGComputeOptimalDepthStencilSwizzleMode",
                "XGComputeOptimalSwizzleMode",
                "XGComputeTexture1DLayout",
                "XGComputeTexture2DLayout",
                "XGComputeTexture3DLayout",
                "XGComputeTileShape",
                "XGCreateBVHComputer",
                "XGCreateBVHComputer2",
                "XGCreateTexture1DComputer",
                "XGCreateTexture2DComputer",
                "XGCreateTexture3DComputer",
                "XGCreateTextureComputer",
                "XGCreateTextureComputerFromDescriptor",
                "XGDecodeDCC",
                "XGDecodeDCCSurface",
                "XGEnableExclusiveLocking",
                "XGEncodeDCC",
                "XGEnterExclusiveLock",
                "XGInitializeLibrary",
                "XGLeaveExclusiveLock",
                "XGSetHardwareVersion",
                "XGShuffleTextureBufferForDirectStorage",
                "XGSuggestSwizzleMode",
                "XGTerminateLibrary",
                "XGValidateDepthStencilSwizzleMode",
                "XGValidateDescriptor",
            ]
        );
        let unique: std::collections::BTreeSet<&str> = names.iter().copied().collect();
        assert_eq!(unique.len(), names.len());
    }

    fn computer(d: &[u8; 0x38]) -> *mut c_void {
        let mut c = std::ptr::null_mut();
        assert_eq!(unsafe { XGCreateTextureComputer(d.as_ptr(), &mut c) }, S_OK);
        c
    }

    unsafe fn slot<F>(c: *mut c_void, i: usize) -> F {
        let p: usize = *(*(c as *const *const usize)).add(i);
        std::mem::transmute_copy(&p)
    }

    unsafe fn release(c: *mut c_void) {
        let f: unsafe extern "system" fn(*mut c_void) -> u32 = slot(c, 1);
        f(c);
    }

    /// The computer's vtable has the header's 14 virtuals (GDK 261000, `xg_xs.h`), and the three
    /// the model added answer with the header's signatures: GetTextureViewDescriptor(plane,
    /// descriptor*), IsTiledResource(), GetSwizzlePatternInfo(plane, info*).
    #[test]
    fn vtable_is_fourteen_slots() {
        assert_eq!(vtbl().len(), 14);
        let d = desc(256, 256, 1, 0, 28, 0x109);
        let c = computer(&d);
        unsafe {
            // 11: GetTextureViewDescriptor – a console descriptor cannot be produced
            let view: unsafe extern "system" fn(*mut c_void, u32, *mut u32) -> HRESULT = slot(c, 11);
            let mut words = [0xA5u32; 8];
            assert_eq!(view(c, 0, words.as_mut_ptr()), E_NOTIMPL);
            assert_eq!(words, [0; 8], "the descriptor comes back zeroed");
            assert_eq!(view(c, 1, words.as_mut_ptr()), E_INVALIDARG, "no plane 1");
            // 12: IsTiledResource
            let tiled: unsafe extern "system" fn(*mut c_void) -> bool = slot(c, 12);
            assert!(!tiled(c), "0x109 is not a tiled resource");
            // 13: GetSwizzlePatternInfo – 64KB_S of 4-byte elements is 128x128 elements
            let info: unsafe extern "system" fn(*mut c_void, u32, *mut [u32; 4]) -> HRESULT = slot(c, 13);
            let mut i = [0xA5u32; 4];
            assert_eq!(info(c, 0, &mut i), S_OK);
            assert_eq!(i, [0, 128, 128, 1]);
            assert_eq!(info(c, 1, &mut i), E_INVALIDARG);
            release(c);
        }
        // a tiled resource: Layout 2, the 64KB_D choice for a tiled resource
        let t = Texture::new(&desc(256, 256, 1, 0, 28, 2)).unwrap();
        assert!(t.tiled);
        assert_eq!(t.texels().unwrap().mode, 10);
        // a 3D texture's block slices are its block's depth
        let v = Texture::new(&desc3d(64, 64, 16, 1, 28, 0x109)).unwrap();
        let mut b = [0u8; LAYOUT_BYTES];
        v.write_with(&mut b, true);
        assert_eq!(u32::from_le_bytes(b[PLANE + MIP + 0x60..][..4].try_into().unwrap()), 16);
    }

    fn desc3d(width: u32, height: u32, depth: u32, mips: u32, format: u32, layout: u32) -> [u8; 0x38] {
        let mut d = desc(width as u64, height, depth as u16, mips as u16, format, layout);
        d[0..4].copy_from_slice(&4u32.to_le_bytes());
        d
    }

    /// The packed volume mip-tail element offsets (GDK 261000, xg_xs.h XG_MIPLEVEL_LAYOUT:
    /// MipTailOffsetElementsX 11 bits, Y 11, Z 10, at 0x68) are the tail level's origin in the
    /// tail block, which is what the model's texel addressing uses; 2D layouts keep them zero,
    /// as the console's own library writes them.
    #[test]
    fn volume_mip_tail_element_offsets() {
        assert_eq!(mip_tail_offsets(0x7FF, 0x7FF, 0x3FF), 0xFFFF_FFFF);
        assert_eq!(mip_tail_offsets(1, 0, 0), 0x1);
        assert_eq!(mip_tail_offsets(0, 1, 0), 0x800);
        assert_eq!(mip_tail_offsets(0, 0, 1), 0x40_0000);
        assert_eq!(mip_tail_offsets(0x1234, 0, 0), 0x234, "X is 11 bits");

        let t = Texture::new(&desc3d(64, 64, 16, 4, 28, 0x109)).unwrap();
        let s = t.texels().unwrap();
        assert_eq!(s.first_tail, 2, "mips 2 and 3 are the tail");
        let mut b = [0u8; LAYOUT_BYTES];
        t.write_with(&mut b, true);
        let bits = |i: usize| u32::from_le_bytes(b[PLANE + MIP + i * MIP_BYTES + 0x68..][..4].try_into().unwrap());
        let origin = |i: usize| s.chain.levels[i].origin;
        assert_eq!((origin(2), origin(3)), ((16, 0), (0, 16)));
        assert_eq!(bits(2), mip_tail_offsets(16, 0, 0));
        assert_eq!(bits(3), mip_tail_offsets(0, 16, 0));
        assert_eq!((bits(0), bits(1)), (0, 0), "a level outside the tail has no tail offset");
        assert_eq!(u32::from_le_bytes(b[PLANE + MIP + 2 * MIP_BYTES + 0x64..][..4].try_into().unwrap()), 1);

        let mut old = [0u8; LAYOUT_BYTES];
        t.write_with(&mut old, false);
        assert_eq!(u32::from_le_bytes(old[PLANE + MIP + 2 * MIP_BYTES + 0x68..][..4].try_into().unwrap()), 0);

        // a 2D tail: the console's library leaves the fields zero (checked field by field with
        // xg_xs.dll in tests/xg_oracle.rs)
        let t = Texture::new(&desc(256, 256, 1, 0, 28, 0x109)).unwrap();
        t.write_with(&mut b, true);
        for i in 0..t.mips as usize {
            assert_eq!(u32::from_le_bytes(b[PLANE + MIP + i * MIP_BYTES + 0x68..][..4].try_into().unwrap()), 0);
        }
    }

    // -----------------------------------------------------------------------------------
    // video formats
    // -----------------------------------------------------------------------------------

    fn surface(t: &Texture, plane: u32) -> &Surface {
        t.plane_surface(plane).unwrap().0
    }

    /// The two-plane video formats: a LUMA plane and a CHROMA plane at the format's subsampling
    /// (GDK 261000, xg_xs.h XG_PLANE_USAGE 5 / 6; XG_FORMAT 103 NV12, 104 P010, 105 P016,
    /// 106 420_OPAQUE, 110 NV11).
    #[test]
    fn two_plane_video_formats() {
        let t = Texture::new(&desc(1920, 1080, 1, 1, 103, 1)).unwrap();
        assert_eq!(t.planes.iter().map(|p| p.usage).collect::<Vec<_>>(), [5, 6]);
        assert_eq!((surface(&t, 0).width, surface(&t, 0).height, surface(&t, 0).bpe), (1920, 1080, 1));
        // the chroma plane is (w/2, h/2) elements of the interleaved UV pair (2 bytes)
        assert_eq!((surface(&t, 1).width, surface(&t, 1).height, surface(&t, 1).bpe), (960, 540, 2));
        assert_eq!(t.planes[1].bytes(), t.planes[0].bytes() / 2, "NV12 is 1.5 bytes a pixel");
        // linear rows are 256-byte aligned: 2048 x 1080 for the luma plane
        assert_eq!(t.planes[0].bytes(), 2048 * 1080);
        assert_eq!(t.planes[1].offset, t.planes[0].bytes());
        assert_eq!(t.size(), t.planes[0].bytes() + t.planes[1].bytes());
        assert!(t.size() > 1920 * 1080 * 3 / 2 && t.size() < 1920 * 1080 * 2);

        for (f, bpe) in [(104u32, 2u32), (105, 2)] {
            let t = Texture::new(&desc(1920, 1080, 1, 1, f, 1)).unwrap();
            assert_eq!((surface(&t, 0).bpe, surface(&t, 1).bpe), (bpe, 2 * bpe), "format {f}");
            assert_eq!(t.planes[1].bytes(), t.planes[0].bytes() / 2, "format {f}");
            assert_eq!((surface(&t, 1).width, surface(&t, 1).height), (960, 540), "format {f}");
            assert_eq!(t.planes[0].bytes(), 1920 * 1080 * bpe as u64, "format {f}");
        }
        // NV11: 4:1:1, the chroma plane is a quarter as wide and as tall as the luma one
        let t = Texture::new(&desc(640, 480, 1, 1, 110, 1)).unwrap();
        assert_eq!((surface(&t, 1).width, surface(&t, 1).height), (160, 480));
        // 420_OPAQUE is the same 4:2:0 geometry as NV12
        let t = Texture::new(&desc(256, 256, 1, 1, 106, 1)).unwrap();
        assert_eq!((surface(&t, 1).width, surface(&t, 1).height), (128, 128));
        // an odd width rounds the chroma plane up
        let t = Texture::new(&desc(5, 4, 1, 1, 103, 1)).unwrap();
        assert_eq!((surface(&t, 1).width, surface(&t, 1).height), (3, 2));
    }

    /// Packed 4:2:2 video formats: one element is two pixels wide (GDK 261000, xg_xs.h
    /// XG_FORMAT 107 YUY2 16 bpp, 108 Y210 32 bpp, 109 Y216 32 bpp, 68 R8G8_B8G8 16 bpp,
    /// 69 G8R8_G8B8 16 bpp), so the mip level's WidthElements is half its WidthPixels.
    #[test]
    fn packed_422_video_formats() {
        let count = |f: u32| {
            let t = Texture::new(&desc(64, 16, 1, 1, f, 1)).unwrap();
            assert_eq!(t.planes.len(), 1, "format {f} has one plane");
            assert_eq!(t.planes[0].usage, 1);
            let s = surface(&t, 0);
            let mut b = [0u8; LAYOUT_BYTES];
            t.write_with(&mut b, true);
            let m = PLANE + MIP;
            let w = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
            (s.bpe, s.chain.levels[0].width, s.width, s.sx, w(m + 0x30), w(m + 0x38), t.size())
        };
        // 4-byte elements over two pixels: 32 elements a row, 128 bytes, 256-byte rows
        assert_eq!(count(107), (4, 32, 64, 2, 32, 64, 256 * 16));
        assert_eq!(count(68), (4, 32, 64, 2, 32, 64, 256 * 16));
        assert_eq!(count(69), (4, 32, 64, 2, 32, 64, 256 * 16));
        // 8-byte elements: 32 elements a row is 256 bytes
        assert_eq!(count(108), (8, 32, 64, 2, 32, 64, 256 * 16));
        assert_eq!(count(109), (8, 32, 64, 2, 32, 64, 256 * 16));
        // texel addressing of a level still starts at element 0
        let t = Texture::new(&desc(64, 16, 1, 1, 107, 1)).unwrap();
        assert_eq!(t.element_offset(0, 0, 0, 0), 0);
        assert_eq!(t.element_offset(0, 1, 0, 0), 4, "one element is 2 pixels");
    }

    /// The single-plane video formats are ordinary elements (GDK 261000, xg_xs.h XG_FORMAT:
    /// 100 AYUV, 101 Y410, 189 R10G10B10_SNORM_A2 – 4 bytes a pixel; 102 Y416 – 8; 114 A8P8 –
    /// 2; 111 AI44, 112 IA44, 113 P8, 190 R4G4 – 1; 191 R24G8 – 4). R1_UNORM (66) is one bit a
    /// pixel and is refused.
    #[test]
    fn single_plane_video_formats() {
        for (f, bpe) in [(100u32, 4u32), (101, 4), (189, 4), (191, 4), (102, 8), (114, 2), (111, 1), (112, 1), (113, 1), (190, 1)] {
            let t = Texture::new(&desc(64, 64, 1, 1, f, 1)).unwrap_or_else(|hr| panic!("format {f}: {hr:#x}"));
            assert_eq!(t.planes.len(), 1, "format {f}");
            assert_eq!(t.planes[0].usage, 1, "format {f}");
            assert_eq!(surface(&t, 0).bpe, bpe, "format {f}");
            assert_eq!(surface(&t, 0).sx, 1, "format {f}");
        }
        assert_eq!(Texture::new(&desc(64, 64, 1, 1, 66, 1)).err(), Some(E_INVALIDARG));
        // a video format is not a render target, a depth buffer, a UAV or a volume
        let mut x = desc(64, 64, 1, 1, 103, 1);
        x[0x30..0x34].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(Texture::new(&x).err(), Some(E_INVALIDARG));
        assert_eq!(Texture::new(&desc3d(64, 64, 4, 1, 103, 1)).err(), Some(E_INVALIDARG));
    }

    /// XCL_XG_LAYOUT=legacy's answers: the video formats the model did not have are refused.
    #[test]
    fn legacy_refuses_the_new_formats() {
        let pipes = crate::gpu::texture::console_pipes();
        for f in [100u32, 103, 104, 107, 110, 114, 190, 191] {
            let d = desc(64, 64, 1, 1, f, 1);
            assert!(Texture::new_inner(&d, pipes, false).is_ok(), "format {f}");
            assert_eq!(Texture::new_inner(&d, pipes, true).err(), Some(E_INVALIDARG), "format {f} (legacy)");
        }
        // the formats the model already had are unchanged
        let d = desc(256, 256, 1, 0, 28, 0x109);
        let (now, before) = (Texture::new_inner(&d, pipes, false).unwrap(), Texture::new_inner(&d, pipes, true).unwrap());
        assert_eq!((now.size(), now.alignment()), (before.size(), before.alignment()));
    }


    // -----------------------------------------------------------------------------------
    // the layout family (GDK 261000, xg_xs.h)
    // -----------------------------------------------------------------------------------

    /// XG_TEXTURE2D_DESC (0x34): Width, Height, MipLevels, ArraySize, Format, SampleDesc.Count,
    /// SampleDesc.Quality, Usage, BindFlags, CPUAccessFlags, MiscFlags, SwizzleMode, Pitch.
    #[allow(clippy::too_many_arguments)]
    fn xg2d(w: u32, h: u32, mips: u32, array: u32, format: u32, usage: u32, bind: u32, misc: u32, mode: u32, pitch: u32) -> [u8; 0x34] {
        let mut d = [0u8; 0x34];
        for (o, v) in [(0, w), (4, h), (8, mips), (0xC, array), (0x10, format), (0x14, 1), (0x18, 0), (0x1C, usage), (0x20, bind), (0x24, 0), (0x28, misc), (0x2C, mode), (0x30, pitch)] {
            d[o..o + 4].copy_from_slice(&v.to_le_bytes());
        }
        d
    }

    /// XG_TEXTURE3D_DESC (0x2C): Width, Height, Depth, MipLevels, Format, Usage, BindFlags,
    /// CPUAccessFlags, MiscFlags, SwizzleMode, Pitch.
    #[allow(clippy::too_many_arguments)]
    fn xg3d(w: u32, h: u32, depth: u32, mips: u32, format: u32, usage: u32, bind: u32, mode: u32) -> [u8; 0x2C] {
        let mut d = [0u8; 0x2C];
        for (o, v) in [(0, w), (4, h), (8, depth), (0xC, mips), (0x10, format), (0x14, usage), (0x18, bind), (0x1C, 0), (0x20, 0), (0x24, mode), (0x28, 0)] {
            d[o..o + 4].copy_from_slice(&v.to_le_bytes());
        }
        d
    }

    /// XG_TEXTURE1D_DESC (0x28): Width, MipLevels, ArraySize, Format, Usage, BindFlags,
    /// CPUAccessFlags, MiscFlags, SwizzleMode, Pitch.
    fn xg1d(w: u32, mips: u32, array: u32, format: u32, mode: u32, pitch: u32) -> [u8; 0x28] {
        let mut d = [0u8; 0x28];
        for (o, v) in [(0, w), (4, mips), (8, array), (0xC, format), (0x10, 0), (0x14, 0), (0x18, 0), (0x1C, 0), (0x20, mode), (0x24, pitch)] {
            d[o..o + 4].copy_from_slice(&v.to_le_bytes());
        }
        d
    }

    /// XG_BUFFER_DESC (0x18): ByteWidth, Usage, BindFlags, CPUAccessFlags, MiscFlags,
    /// StructureByteStride.
    fn xgbuf(bytes: u32) -> [u8; 0x18] {
        let mut d = [0u8; 0x18];
        d[0..4].copy_from_slice(&bytes.to_le_bytes());
        d
    }

    fn u32v(b: &[u8; LAYOUT_BYTES], o: usize) -> u32 {
        u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
    }

    fn u64v(b: &[u8; LAYOUT_BYTES], o: usize) -> u64 {
        u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
    }

    fn layout_of(d: &[u8], f: unsafe extern "system" fn(*const u8, *mut u8) -> HRESULT) -> Result<[u8; LAYOUT_BYTES], HRESULT> {
        let mut b = [0xCDu8; LAYOUT_BYTES];
        let hr = unsafe { f(d.as_ptr(), b.as_mut_ptr()) };
        if hr < 0 { Err(hr) } else { Ok(b) }
    }

    #[test]
    fn layout_family_writes_the_computers_layout() {
        // XGComputeTexture2DLayout is the computer's GetResourceLayout (the header says so)
        let d2 = xg2d(256, 256, 0, 1, 28, 0, 0, 0, 9, 0);
        let expected = {
            let mut b = [0u8; LAYOUT_BYTES];
            Texture::new(&desc(256, 256, 1, 0, 28, 0x109)).unwrap().write_with(&mut b, true);
            b
        };
        assert_eq!(layout_of(&d2, XGComputeTexture2DLayout).unwrap(), expected);
        assert_eq!(u32::from_le_bytes(expected[0x1B38..][..4].try_into().unwrap()), 3, "TEXTURE2D");

        // the 3D case (a volume) and the buffer case (one linear plane) are written too
        let b = layout_of(&xg3d(64, 64, 16, 1, 28, 0, 0, 9), XGComputeTexture3DLayout).unwrap();
        assert_eq!((u32v(&b, 0x1B38), u32v(&b, 0x10), u32v(&b, 0x14)), (4, 1, 1));
        // 64x64x16 of 4-byte elements: four 32x32x16 64 KB blocks
        assert_eq!((u64v(&b, 0), u32v(&b, PLANE), u32v(&b, PLANE + 0x28), u32v(&b, PLANE + MIP + 0x60)), (0x4_0000, 1, 4, 16));
        assert_eq!(u64v(&b, 8), 0x1_0000);

        let b = layout_of(&xg1d(256, 1, 1, 28, 0, 0), XGComputeTexture1DLayout).unwrap();
        assert_eq!((u32v(&b, 0x1B38), u32v(&b, 0x10)), (2, 1));
        assert_eq!((u32v(&b, PLANE + 0x2C), u32v(&b, PLANE + 0x30)), (1, 0), "one mip, no tail");
        assert_eq!(u32v(&b, PLANE + MIP + 0x48), 0, "a 1D texture is XG_SWIZZLE_MODE_LINEAR");

        // XG_BUFFER_DESC: one plane of ByteWidth bytes, 256-byte aligned (XG_RESOURCE_DIMENSION_BUFFER)
        let b = layout_of(&xgbuf(1000), XGComputeBufferLayout).unwrap();
        assert_eq!((u32v(&b, 0x1B38), u32v(&b, 0x10), u32v(&b, 0x14)), (1, 1, 1));
        assert_eq!((u64v(&b, 0), u64v(&b, 8)), (1000, 0x100));
        assert_eq!((u32v(&b, PLANE), u64v(&b, PLANE + 8), u32v(&b, PLANE + 0x28), u32v(&b, PLANE + 0x2C)), (1, 1000, 1, 1));
        assert_eq!((u32v(&b, PLANE + MIP), u32v(&b, PLANE + MIP + 0x1C), u32v(&b, PLANE + MIP + 0x20)), (1000, 1000, 0x100));
    }

    /// The layout functions' documented E_INVALIDARG cases (GDK 261000, xg_xs.h – the list the
    /// XGComputeTexture2DLayout page gives): a null desc or layout, XG_USAGE_DYNAMIC, a nonzero
    /// Pitch, XG_USAGE_STAGING without XG_SWIZZLE_MODE_LINEAR, flags outside the header's sets.
    #[test]
    fn layout_family_validation() {
        let mut out = [0xCDu8; LAYOUT_BYTES];
        assert_eq!(unsafe { XGComputeTexture2DLayout(std::ptr::null(), out.as_mut_ptr()) }, E_INVALIDARG);
        assert_eq!(unsafe { XGComputeTexture2DLayout(xg2d(4, 4, 1, 1, 28, 0, 0, 0, 9, 0).as_ptr(), std::ptr::null_mut()) }, E_INVALIDARG);
        assert_eq!(unsafe { XGComputeBufferLayout(std::ptr::null(), out.as_mut_ptr()) }, E_INVALIDARG);
        // a null desc or layout is the only restriction XGComputeBufferLayout has
        assert!(layout_of(&xgbuf(0), XGComputeBufferLayout).is_ok());

        for (name, d, hr) in [
            ("pitch", xg2d(4, 4, 1, 1, 28, 0, 0, 0, 9, 256), E_INVALIDARG),
            ("dynamic", xg2d(4, 4, 1, 1, 28, 2, 0, 0, 9, 0), E_INVALIDARG),
            ("staging tiled", xg2d(4, 4, 1, 1, 28, 3, 0, 0, 9, 0), E_INVALIDARG),
            ("bad bind", xg2d(4, 4, 1, 1, 28, 0, 0x1000, 0, 9, 0), E_INVALIDARG),
            ("bad misc", xg2d(4, 4, 1, 1, 28, 0, 0, 0x2, 9, 0), E_INVALIDARG),
            ("bad mode", xg2d(4, 4, 1, 1, 28, 0, 0, 0, 32, 0), E_INVALIDARG),
            ("msaa", xg2d(4, 4, 1, 1, 28, 0, 0, 0, 9, 0), S_OK),
        ] {
            let got = layout_of(&d, XGComputeTexture2DLayout);
            assert_eq!(got.err().unwrap_or(S_OK), hr, "{name}");
        }
        // staging + LINEAR: a row-major layout, plane 0 linear
        let b = layout_of(&xg2d(64, 64, 1, 1, 28, 3, 0, 0, 0, 0), XGComputeTexture2DLayout).unwrap();
        assert_eq!(u32::from_le_bytes(b[PLANE + MIP + 0x48..][..4].try_into().unwrap()), 0);
        let mut failed = [0xCDu8; LAYOUT_BYTES];
        unsafe { XGComputeTexture2DLayout(xg2d(4, 4, 1, 1, 28, 0, 0x1000, 0, 9, 0).as_ptr(), failed.as_mut_ptr()) };
        assert!(failed.iter().all(|&v| v == 0), "a failed layout comes back zeroed");
    }

    /// The computers the desc forms create answer like XGCreateTextureComputer's.
    #[test]
    fn computer_entry_points_of_each_dimension() {
        type F = unsafe extern "system" fn(*const u8, *mut *mut c_void) -> HRESULT;
        for (f, d, dim) in [
            (XGCreateTexture1DComputer as F, xg1d(256, 1, 1, 28, 0, 0).to_vec(), 2u32),
            (XGCreateTexture2DComputer as F, xg2d(256, 256, 0, 1, 28, 0, 0, 0, 9, 0).to_vec(), 3),
            (XGCreateTexture3DComputer as F, xg3d(64, 64, 16, 1, 28, 0, 0, 9).to_vec(), 4),
        ] {
            let mut c = std::ptr::null_mut();
            assert_eq!(unsafe { f(d.as_ptr(), &mut c) }, S_OK);
            unsafe {
                let mut b = [0u8; LAYOUT_BYTES];
                let get: unsafe extern "system" fn(*mut c_void, *mut u8) -> HRESULT = slot(c, 2);
                assert_eq!(get(c, b.as_mut_ptr()), S_OK);
                assert_eq!(u32::from_le_bytes(b[0x1B38..][..4].try_into().unwrap()), dim);
                let size: unsafe extern "system" fn(*mut c_void) -> u64 = slot(c, 3);
                assert_eq!(size(c), u64::from_le_bytes(b[0..8].try_into().unwrap()));
                release(c);
            }
        }
        let mut c = std::ptr::null_mut();
        assert_eq!(unsafe { XGCreateTexture2DComputer(xg2d(4, 4, 1, 1, 28, 2, 0, 0, 9, 0).as_ptr(), &mut c) }, E_INVALIDARG);
        assert!(c.is_null());
    }

    /// XGComputeTileShape: a 64 KB tile in the shape of the 64 KB swizzle block (GDK 261000,
    /// xg_xs.h XG_TILED_RESOURCE_TILE_SIZE_IN_BYTES 65536).
    #[test]
    fn tile_shape_of_the_64kb_block() {
        type T = unsafe extern "system" fn(u32, u32, u32, u32, *mut [u32; 3], *mut [u32; 3]) -> HRESULT;
        let shape = |dim: u32, format: u32, bpe: u32, samples: u32| {
            let (mut t, mut e) = ([9u32; 3], [9u32; 3]);
            let hr = unsafe { (XGComputeTileShape as T)(dim, format, bpe, samples, &mut t, &mut e) };
            (hr, e, t)
        };
        // XG_RESOURCE_DIMENSION_TEXTURE2D: 128x128 4-byte elements; BC7 is 64x64 blocks of 4x4 texels
        assert_eq!(shape(3, 28, 0, 1), (S_OK, [128, 128, 1], [128, 128, 1]));
        assert_eq!(shape(3, 98, 0, 1), (S_OK, [64, 64, 1], [256, 256, 1]));
        assert_eq!(shape(3, 61, 0, 1), (S_OK, [256, 256, 1], [256, 256, 1]));
        assert_eq!(shape(3, 2, 0, 1), (S_OK, [64, 64, 1], [64, 64, 1]));
        // MSAA folds into the element size: 4x of an 8-byte element is a 16-byte one
        assert_eq!(shape(3, 28, 0, 4), (S_OK, [64, 64, 1], [64, 64, 1]));
        assert_eq!(shape(3, 28, 0, 8), (E_NOTIMPL, [0, 0, 0], [0, 0, 0]));
        // 3D: the thick 64 KB_S block, 32x32x16 of 4-byte elements
        assert_eq!(shape(4, 28, 0, 1), (S_OK, [32, 32, 16], [32, 32, 16]));
        // buffers and 1D textures: one 64 KB row
        assert_eq!(shape(1, 28, 0, 1), (S_OK, [16384, 1, 1], [16384, 1, 1]));
        assert_eq!(shape(2, 28, 0, 1), (S_OK, [16384, 1, 1], [16384, 1, 1]));
        // XG_FORMAT_UNKNOWN takes BytesPerElement (1, 2, 4, 8, 16) and reports no texels
        assert_eq!(shape(3, 0, 4, 1), (S_OK, [128, 128, 1], [0, 0, 0]));
        assert_eq!(shape(3, 0, 3, 1), (E_INVALIDARG, [0, 0, 0], [0, 0, 0]));
        // sample counts are 1 for every dimension but 2D, where they are 1, 2, 4, 8
        assert_eq!(shape(4, 28, 0, 2).0, E_INVALIDARG);
        assert_eq!(shape(3, 28, 0, 3).0, E_INVALIDARG);
        // 1 bit a pixel is not an element
        assert_eq!(shape(3, 66, 0, 1).0, E_INVALIDARG);
        // a packed 4:2:2 element reports both pixels
        assert_eq!(shape(3, 107, 0, 1), (S_OK, [128, 128, 1], [256, 128, 1]));
    }

    /// XGComputeOptimalSwizzleMode / XGComputeOptimalDepthStencilSwizzleMode /
    /// XGValidateDepthStencilSwizzleMode (GDK 261000, xg_xs.h).
    #[test]
    fn swizzle_mode_queries() {
        type O = unsafe extern "system" fn(u32, u32, u32, u32, u32, u32, u32, u32) -> u32;
        let optimal = |dim: u32, format: u32, w: u32, h: u32, d: u32, bind: u32, misc: u32| unsafe { (XGComputeOptimalSwizzleMode as O)(dim, format, w, h, d, 1, bind, misc) };
        // XG_BIND_RENDER_TARGET 0x20, XG_BIND_DEPTH_STENCIL 0x40, XG_BIND_UNORDERED_ACCESS 0x80
        assert_eq!(optimal(3, 28, 256, 256, 1, 0, 0), 5);
        assert_eq!(optimal(3, 28, 256, 256, 1, 0x20, 0), 27);
        assert_eq!(optimal(3, 40, 256, 256, 1, 0x40, 0), 24);
        assert_eq!(optimal(3, 28, 256, 256, 1, 0, 0x0800_0000), 10);
        assert_eq!(optimal(3, 28, 256, 256, 1, 0x80, 0), 27, "a large UAV");
        assert_eq!(optimal(3, 28, 64, 64, 1, 0x80, 0), 21, "a small UAV");
        assert_eq!(optimal(4, 28, 64, 64, 16, 0, 0), 5, "a volume");
        assert_eq!(optimal(2, 28, 256, 1, 1, 0, 0), 0, "a 1D texture is linear");
        assert_eq!(optimal(1, 0, 256, 1, 1, 0, 0), 0, "a buffer is linear");

        type D = unsafe extern "system" fn(u32, u32, u32, u32, u32, i32, i32, i32, *mut u32);
        let (mut mode, ds) = (0xCDu32, XGComputeOptimalDepthStencilSwizzleMode as D);
        unsafe { ds(40, 1920, 1080, 1, 1, 1, 0, 0, &mut mode) };
        assert_eq!(mode, 24, "64KB_Z_X is the depth stencil mode");
        unsafe { ds(28, 256, 256, 1, 1, 1, 0, 0, &mut mode) };
        assert_eq!(mode, u32::MAX, "XG_SWIZZLE_MODE_INVALID for a colour format");

        type V = unsafe extern "system" fn(u32, u32, u32) -> HRESULT;
        let validate = |f: u32, samples: u32, mode: u32| unsafe { (XGValidateDepthStencilSwizzleMode as V)(f, samples, mode) };
        assert_eq!(validate(40, 1, 24), S_OK);
        assert_eq!(validate(45, 4, 24), S_OK);
        assert_eq!(validate(118, 1, 24), S_OK);
        assert_eq!(validate(40, 1, 25), E_INVALIDARG, "64KB_S_X cannot be a depth buffer");
        assert_eq!(validate(28, 1, 24), E_INVALIDARG, "a colour format is not a depth format");
        assert_eq!(validate(40, 3, 24), E_INVALIDARG);
    }

    /// XGInitializeLibrary / XGTerminateLibrary: S_OK the first time, S_FALSE when already in
    /// that state (GDK 261000, xg_xs.h); the exclusive-lock calls are FALSE while the locking is
    /// disabled and TRUE once it is enabled.
    #[test]
    fn library_lifecycle_and_locks() {
        let l = Lifecycle::new();
        assert_eq!((l.init(), l.init(), l.terminate(), l.terminate(), l.init()), (S_OK, S_FALSE, S_OK, S_FALSE, S_OK));
        assert!(unsafe { XGInitializeLibrary() } >= 0);
        unsafe {
            XGEnableExclusiveLocking(0);
            assert_eq!(XGEnterExclusiveLock(), 0);
            XGEnableExclusiveLocking(1);
            assert_eq!(XGEnterExclusiveLock(), 1);
            XGLeaveExclusiveLock();
            XGEnableExclusiveLocking(0);
        }
        unsafe { XGSetHardwareVersion(4) };
        unsafe { XGSetHardwareVersion(99) };
    }

    /// The entry points the model cannot answer fail loudly with their out-parameters zeroed
    /// (instead of the auto-stub's S_OK-less E_NOTIMPL with an untouched pointer).
    #[test]
    fn unmodelled_entry_points_fail_loudly() {
        unsafe {
            let mut c = 0x1 as *mut c_void;
            assert_eq!(XGCreateBVHComputer(&mut c), E_NOTIMPL);
            assert!(c.is_null());
            let mut c = 0x1 as *mut c_void;
            assert_eq!(XGCreateBVHComputer2(std::ptr::null_mut(), &mut c), E_NOTIMPL);
            assert!(c.is_null());
            let mut c = 0x1 as *mut c_void;
            assert_eq!(XGCreateTextureComputerFromDescriptor([0u8; 32].as_ptr(), &mut c), E_NOTIMPL);
            assert!(c.is_null());
            assert_eq!(XGValidateDescriptor(8, [0u32; 8].as_ptr(), 0), E_NOTIMPL);

            let src = [7u8; 64];
            let mut dst = [0u8; 64];
            let mut mode = 0xCDu32;
            assert_eq!(XGShuffleTextureBufferForDirectStorage(src.as_ptr().cast(), dst.as_mut_ptr().cast(), 64, 71, &mut mode), E_NOTIMPL);
            assert_eq!(mode, 0);
            assert_eq!(dst, [0; 64], "the destination is untouched");

            let mut sizes = [0xCDu32; 3];
            assert_eq!(XGEncodeDCC(3, src.as_ptr().cast(), dst.as_mut_ptr().cast(), dst.as_mut_ptr().cast(), sizes.as_mut_ptr(), 28, 9, 3, std::ptr::null()), E_NOTIMPL);
            assert_eq!(sizes, [0; 3]);
            assert_eq!(XGDecodeDCC(1, src.as_ptr().cast(), src.as_ptr().cast(), dst.as_mut_ptr().cast(), 28, 9, 3, std::ptr::null()), E_NOTIMPL);
            assert_eq!(XGDecodeDCCSurface(1, 1, 28, 9, std::ptr::null(), 0, 0, src.as_ptr().cast(), src.as_ptr().cast(), dst.as_mut_ptr().cast()), E_NOTIMPL);
        }
    }

    #[test]
    fn copy_subresource_vtable_uses_distinct_signatures() {
        type CopyInto = unsafe extern "system" fn(*mut c_void, *mut u8, u32, u32, *const u8, u32, u32) -> HRESULT;
        type CopyFrom = unsafe extern "system" fn(*mut c_void, *mut u8, u32, u32, u32, *const u8, u32, u32) -> HRESULT;
        let d = desc(32, 16, 1, 1, 28, 1);
        let size = Texture::new(&d).unwrap().size() as usize;
        let mut computer = std::ptr::null_mut();
        let (row, pitch, height) = (128, 144, 16);
        let src: Vec<u8> = (0..pitch * height).map(|i| (i ^ (i >> 8)) as u8).collect();
        let mut tiled = vec![0; size];
        let mut dst = vec![0xA5; pitch * height];
        unsafe {
            assert_eq!(XGCreateTextureComputer(d.as_ptr(), &mut computer), S_OK);
            let vtable = *(computer as *const *const usize);
            let into: CopyInto = std::mem::transmute(*vtable.add(8));
            let from: CopyFrom = std::mem::transmute(*vtable.add(9));
            let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*vtable.add(1));
            let (pitch, slice) = (pitch as u32, (pitch * height) as u32);
            assert_eq!(into(computer, tiled.as_mut_ptr(), 0, 0, src.as_ptr(), pitch, slice), S_OK);
            assert_eq!(from(computer, dst.as_mut_ptr(), 0, 0, 0, tiled.as_ptr(), pitch, slice), S_OK);
            release(computer);
        }
        for (input, output) in src.chunks_exact(pitch).zip(dst.chunks_exact(pitch)) {
            assert_eq!(output[..row], input[..row]);
            assert!(output[row..].iter().all(|&v| v == 0xA5));
        }
    }

    fn usages_and_bytes(t: &Texture) -> Vec<(u32, u32)> {
        t.planes.iter().map(|p| (p.usage, if let PlaneKind::Surface(s) = &p.kind { s.bpe } else { 0 })).collect()
    }

    /// The console's D16_UNORM_S8_UINT (118): a 2-byte depth plane and a 1-byte stencil plane,
    /// after the HTILE in a depth buffer – a real size, which the PC's allocation info had not
    /// (u64::MAX, and the title stopped on its assertion).
    #[test]
    fn d16s8_is_planar_depth_and_stencil() {
        let mut x = desc(1920, 1080, 1, 1, 118, 0);
        x[0x30..0x34].copy_from_slice(&2u32.to_le_bytes()); // ALLOW_DEPTH_STENCIL
        let t = Texture::new(&x).unwrap();
        assert_eq!(usages_and_bytes(&t), [(4, 0), (7, 2), (8, 1)]);
        let end = t.planes.iter().map(|p| p.offset + p.bytes()).max().unwrap();
        assert!(t.planes.windows(2).all(|w| w[0].offset + w[0].bytes() <= w[1].offset));
        assert_eq!(t.size(), end);
        assert!(t.size() >= 1920 * 1080 * 3 && t.size() < 1920 * 1080 * 8, "{:#x}", t.size());
        assert_eq!(t.alignment(), 0x1_0000);
        // the same format, not a depth buffer: depth and stencil planes only
        let t = Texture::new(&desc(512, 512, 1, 1, 118, 0)).unwrap();
        assert_eq!(usages_and_bytes(&t), [(5, 2), (6, 1)]);
        assert!(t.size() >= 512 * 512 * 3 && t.size() != u64::MAX);
    }

    /// The console's R10G10B10_7E3_A2_FLOAT / _6E4_A2_FLOAT (116 / 117): 32 bits a pixel, laid
    /// out as R10G10B10A2 (24).
    #[test]
    fn console_floats_are_32_bits() {
        let rgb10a2 = Texture::new(&desc(1920, 1080, 1, 1, 24, 0)).unwrap();
        for f in [116, 117] {
            let t = Texture::new(&desc(1920, 1080, 1, 1, f, 0)).unwrap();
            assert_eq!(usages_and_bytes(&t), [(1, 4)]);
            assert_eq!((t.size(), t.alignment()), (rgb10a2.size(), rgb10a2.alignment()));
        }
    }
}
