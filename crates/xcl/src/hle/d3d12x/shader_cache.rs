//! `D3D12_FEATURE_SHADER_CACHE`: the caches the host driver keeps for pipeline compilation.
//!
//! A compile-cost measurement cannot tell a cold run from one whose pipelines the driver already
//! held: both show the same `nvgpucomp` share until the numbers are read against this answer. The
//! console supports serialized pipelines (`CreatePipelineLibrary`, GDK 261000 "Graphics PSO
//! overview"), and `D3D12_SHADER_CACHE_SUPPORT_FLAGS` (GDK 261000, "D3D12_SHADER_CACHE_SUPPORT_
//! FLAGS") names the four caches a driver may keep: one pipeline at a time, a library, and an
//! automatic in-process and on-disk cache. Which of them the adapter reports decides what XCL's
//! own caches (the in-RAM DXIL cache, the driver-blob cache and the pipeline library) have to
//! carry, so it is read once at device creation and written to `report.json`.

use std::ffi::c_void;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use windows::Win32::Graphics::Direct3D12::{ID3D12Device, D3D12_FEATURE_DATA_SHADER_CACHE, D3D12_FEATURE_SHADER_CACHE};

/// GDK 261000, "D3D12_SHADER_CACHE_SUPPORT_FLAGS": one pipeline stored at a time.
pub(super) const SINGLE_PSO: u32 = 1;
/// … a pipeline library (`ID3D12PipelineLibrary`).
pub(super) const LIBRARY: u32 = 2;
/// … an automatic in-process cache, which a second identical create can hit.
pub(super) const AUTOMATIC_INPROC_CACHE: u32 = 4;
/// … an automatic on-disk cache, which a later process can hit.
pub(super) const AUTOMATIC_DISK_CACHE: u32 = 8;

/// The driver's answer, as `report.json` records it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShaderCacheSupport {
    /// the raw `D3D12_SHADER_CACHE_SUPPORT_FLAGS` word
    pub flags: u32,
    /// the flags of that word the GDK names (`SINGLE_PSO`, `LIBRARY`, …); a bit none of them
    /// covers stays in `flags` only, so the record never claims a meaning the GDK does not state
    pub names: Vec<String>,
    /// whether XCL keeps its own pipeline library this process (`XCL_PSO_LIBRARY`)
    pub xcl_library: bool,
    /// whether XCL canonicalises pipeline descriptions before keying and building them
    /// (`XCL_PSO_CANONICAL`)
    pub xcl_canonical: bool,
}

static SUPPORT: OnceLock<Option<ShaderCacheSupport>> = OnceLock::new();

/// The names of the flags in `flags` that the GDK defines, in bit order.
pub(super) fn names(flags: u32) -> Vec<String> {
    let mut out = Vec::new();
    for (bit, name) in [(SINGLE_PSO, "SINGLE_PSO"), (LIBRARY, "LIBRARY"), (AUTOMATIC_INPROC_CACHE, "AUTOMATIC_INPROC_CACHE"), (AUTOMATIC_DISK_CACHE, "AUTOMATIC_DISK_CACHE")] {
        if flags & bit != 0 {
            out.push(name.to_string());
        }
    }
    out
}

/// Read `D3D12_FEATURE_SHADER_CACHE` once and say what it means for the caches on both sides.
/// Called at device creation, before any pipeline is built.
pub(super) fn probe(dev: &ID3D12Device) {
    let mut data = D3D12_FEATURE_DATA_SHADER_CACHE::default();
    let size = std::mem::size_of::<D3D12_FEATURE_DATA_SHADER_CACHE>() as u32;
    let hr = unsafe { dev.CheckFeatureSupport(D3D12_FEATURE_SHADER_CACHE, &mut data as *mut _ as *mut c_void, size) };
    let support = hr.is_ok().then(|| {
        let flags = data.SupportFlags.0 as u32;
        ShaderCacheSupport {
            flags,
            names: names(flags),
            xcl_library: super::pso_library::on(),
            xcl_canonical: super::pso_canon::enabled(),
        }
    });
    let logged = support.clone();
    let _ = SUPPORT.set(support);
    match logged {
        Some(s) => {
            if s.flags == 0 {
                crate::xlog_info!("D3D12.X: driver shader cache: none (D3D12_SHADER_CACHE_SUPPORT_NONE) – every pipeline this process builds is a driver compile; XCL's own DXIL and blob caches are the only reuse");
            } else {
                crate::xlog_info!("D3D12.X: driver shader cache: {} ({:#x})", s.names.join("|"), s.flags);
            }
            if s.flags & AUTOMATIC_INPROC_CACHE == 0 {
                crate::xlog_info!("D3D12.X: the driver keeps no automatic in-process shader cache – a pipeline description built twice is compiled twice unless XCL's blob cache or pipeline library (on: {}) holds it", s.xcl_library);
            }
            if s.flags & LIBRARY != 0 && !s.xcl_library {
                crate::xlog_info!("D3D12.X: the driver supports ID3D12PipelineLibrary but XCL keeps none (XCL_PSO_LIBRARY=0) – every start is cold for the driver");
            }
        }
        None => crate::xlog_info!("D3D12.X: CheckFeatureSupport(D3D12_FEATURE_SHADER_CACHE) failed ({hr:?}) – the driver's own caches are unknown for this run"),
    }
}

/// The driver's answer, if the device answered and this process asked.
pub fn support() -> Option<ShaderCacheSupport> {
    SUPPORT.get().cloned().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GDK 261000, "D3D12_SHADER_CACHE_SUPPORT_FLAGS": NONE 0, SINGLE_PSO 1, LIBRARY 2,
    /// AUTOMATIC_INPROC_CACHE 4, AUTOMATIC_DISK_CACHE 8.
    #[test]
    fn the_documented_cache_flags_decode_by_their_gdk_values() {
        assert_eq!(SINGLE_PSO, 1);
        assert_eq!(LIBRARY, 2);
        assert_eq!(AUTOMATIC_INPROC_CACHE, 4);
        assert_eq!(AUTOMATIC_DISK_CACHE, 8);
        assert!(names(0).is_empty());
        assert_eq!(names(1 | 2 | 4 | 8), ["SINGLE_PSO", "LIBRARY", "AUTOMATIC_INPROC_CACHE", "AUTOMATIC_DISK_CACHE"]);
        assert_eq!(names(2 | 8), ["LIBRARY", "AUTOMATIC_DISK_CACHE"]);
    }

    /// A bit the GDK does not name is kept in the raw word and left unnamed, so a report never
    /// ascribes a meaning to it.
    #[test]
    fn an_undocumented_bit_keeps_its_value_and_gains_no_name() {
        let only_unknown = 0x40;
        assert!(names(only_unknown).is_empty());
        assert_eq!(names(only_unknown | LIBRARY), ["LIBRARY"]);
    }

    /// The report's default (`None`, meaning the device never answered) is distinguishable from a
    /// driver that answered "no caches".
    #[test]
    fn no_answer_and_an_empty_answer_differ() {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

        const CHILD: &str = "XCL_TEST_SHADER_CACHE_UNPROBED";
        const CHECKED: &str = "checked the unprobed shader-cache state";
        if std::env::var_os(CHILD).is_some() {
            assert!(support().is_none());
            let none = ShaderCacheSupport::default();
            assert_eq!(none.flags, 0);
            assert!(none.names.is_empty());
            println!("{CHECKED}");
            return;
        }

        let test = std::thread::current();
        let result = Command::new(std::env::current_exe().unwrap())
            .creation_flags(CREATE_NO_WINDOW)
            .args([test.name().expect("libtest name"), "--exact", "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .expect("start isolated shader-cache fixture");
        let stdout = String::from_utf8_lossy(&result.stdout);
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success() && stdout.contains(CHECKED), "{}\n{stdout}\n{stderr}", result.status);
    }
}
