//! `XCL_SUBMIT_PROBE=1` (off by default): what the title's `ExecuteCommandLists` costs on its
//! thread, split into the parts of the submission body, one line a second.
//!
//! Off, `real::execute_mapped` reads one `OnceLock<bool>` and takes no clock. On, a submission
//! records four parts of its body:
//! - `pre`: from entry through the memory sweep, texture refresh, page links and residency pins,
//!   up to the waits (`title_textures::refresh` to `residency::before_submit`);
//! - `driver`: the PC `ExecuteCommandLists` and the two wrappers around it (page mappings,
//!   `gpu_timing`), per chunk when a wait splits the batch;
//! - `submit`: the whole per-chunk closure - markers, indirect arguments, the driver call, the
//!   plane writes, the write64 cell fences, the sparse readback and the CPU-side writes;
//! - `post`: the residency, vram, page-mapping and texture-state work after the last chunk.
//!
//! What is left of the body is the time spent in the waits between chunks; the line prints it as
//! `waits` so the four parts and it add up to the body.
//!
//! The line carries the window's count, its total and longest submission, the four parts, and the
//! body per frame presented in the same window (`present::counters`): that last number is what the
//! async-submit question turns on, whether a submission body is a frame's worth of time or a
//! rounding error. `KickoffX`, `XCL_SINGLE_QUEUE`'s held work and XCL's own helper submissions are
//! not measured - only the title's `ExecuteCommandLists` on its own queue.

use std::fmt::Write as _;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// What one `ExecuteCommandLists` cost, in nanoseconds.
#[derive(Clone, Copy, Default)]
pub(super) struct Parts {
    pub pre: u64,
    pub driver: u64,
    pub submit: u64,
    pub post: u64,
    pub body: u64,
    pub refresh: Option<RefreshParts>,
}

#[derive(Clone, Copy, Default)]
pub(super) struct RefreshParts {
    pub lock: u64,
    pub dirty: u64,
    pub dirty_ranges: u64,
    pub dirty_watch: u64,
    pub range_count: usize,
    pub watched_pages: usize,
    pub dirty_pages: usize,
    pub entries: usize,
    pub pending: usize,
    pub uploads: usize,
    pub indexed: usize,
    pub dense: usize,
    pub examined: usize,
    pub sparse: u64,
    pub select: u64,
    pub upload: u64,
    pub residency: u64,
}

impl RefreshParts {
    fn add(&mut self, p: Self) {
        self.lock += p.lock;
        self.dirty += p.dirty;
        self.dirty_ranges += p.dirty_ranges;
        self.dirty_watch += p.dirty_watch;
        self.range_count += p.range_count;
        self.watched_pages += p.watched_pages;
        self.dirty_pages += p.dirty_pages;
        self.entries += p.entries;
        self.pending += p.pending;
        self.uploads += p.uploads;
        self.indexed += p.indexed;
        self.dense += p.dense;
        self.examined += p.examined;
        self.sparse += p.sparse;
        self.select += p.select;
        self.upload += p.upload;
        self.residency += p.residency;
    }

    fn total(&self) -> u64 {
        self.lock + self.dirty + self.sparse + self.select + self.upload + self.residency
    }
}

pub(super) fn refresh_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("XCL_SUBMIT_REFRESH_PROBE").is_ok_and(|v| v.trim() == "1"))
}

#[inline]
pub(super) fn measure<T>(out: Option<&mut u64>, f: impl FnOnce() -> T) -> T {
    let Some(out) = out else { return f() };
    let at = Instant::now();
    let result = f();
    *out = at.elapsed().as_nanos() as u64;
    result
}

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("XCL_SUBMIT_PROBE").is_ok_and(|v| v.trim() == "1");
        if on {
            crate::xlog_info!(
                "submit probe: on (XCL_SUBMIT_PROBE=1): one line a second with what the title's ExecuteCommandLists costs on its thread, in its four parts and per frame presented; no behaviour changes"
            );
        }
        on
    })
}

struct Window {
    /// when the window opened, and the frame counter then
    opened: Option<(Instant, u64)>,
    calls: u64,
    pre: u64,
    driver: u64,
    submit: u64,
    post: u64,
    body: u64,
    longest: u64,
    refresh: Option<RefreshParts>,
}

impl Window {
    fn add(&mut self, parts: Parts) {
        self.calls += 1;
        self.longest = self.longest.max(parts.body);
        self.pre += parts.pre;
        self.driver += parts.driver;
        self.submit += parts.submit;
        self.post += parts.post;
        self.body += parts.body;
        if let Some(refresh) = parts.refresh {
            self.refresh.get_or_insert_with(RefreshParts::default).add(refresh);
        }
    }
}

impl Default for Window {
    fn default() -> Self {
        Window { opened: Some((Instant::now(), super::present::counters().1)), calls: 0, pre: 0, driver: 0, submit: 0, post: 0, body: 0, longest: 0, refresh: None }
    }
}

static WINDOW: Mutex<Option<Window>> = Mutex::new(None);

/// A submission's parts, added to the window (a line when a second has passed).
pub(super) fn record(parts: Parts) {
    let mut g = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    let w = g.get_or_insert_with(Window::default);
    w.add(parts);
    let Some((opened, frames_then)) = w.opened else { return };
    let elapsed = opened.elapsed();
    if elapsed < Duration::from_secs(1) {
        return;
    }
    let frames = super::present::counters().1.saturating_sub(frames_then);
    crate::xlog_info!("D3D12.X: {}", line(w, frames, elapsed));
    *g = Some(Window::default());
}

/// The window's line: counts, total, longest, the four parts, the waits left over, and the body a
/// frame presented in the window paid for.
fn line(w: &Window, frames: u64, elapsed: Duration) -> String {
    let ms = |ns: u64| ns as f64 / 1e6;
    let waits = w.body.saturating_sub(w.pre + w.submit + w.post);
    let per_frame = if frames == 0 {
        "no frame presented".to_string()
    } else {
        format!("{:.1} ms a frame", ms(w.body) / frames as f64)
    };
    let mut out = format!(
        "submit probe: {} submissions in {} ms, {frames} frame(s): body {:.1} ms over the window ({:.1} a submission, {:.1} the longest) = {per_frame}; pre {:.1}, driver {:.1}, submit {:.1}, post {:.1}, waits {:.1} ms",
        w.calls,
        elapsed.as_millis(),
        ms(w.body),
        ms(w.body) / w.calls.max(1) as f64,
        ms(w.longest),
        ms(w.pre),
        ms(w.driver),
        ms(w.submit),
        ms(w.post),
        ms(waits),
    );
    if let Some(p) = w.refresh {
        let other = w.pre.saturating_sub(p.total());
        write!(out, "; pre split ms: refresh lock {:.1}, dirty collection {:.1}, sparse/VRAM {:.1}, texture selection {:.1}, texture upload {:.1}, residency {:.1}, other {:.1}",
            ms(p.lock), ms(p.dirty), ms(p.sparse), ms(p.select), ms(p.upload), ms(p.residency), ms(other)).unwrap();
        let rest = p.dirty.saturating_sub(p.dirty_ranges.saturating_add(p.dirty_watch));
        write!(out, "; dirty split ms: ranges {:.1}, GetWriteWatch {:.1}, alias/sync/sort {:.1}; ranges scanned {}, pages from watch {}, final dirty pages {}; texture entries {}, pending {}, selected {}",
            ms(p.dirty_ranges), ms(p.dirty_watch), ms(rest), p.range_count, p.watched_pages, p.dirty_pages,
            p.entries, p.pending, p.uploads).unwrap();
        write!(out, "; texture selection work: indexed {}, dense fallback {}, examined {}", p.indexed, p.dense, p.examined).unwrap();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    /// (the driver call is part of `submit`, not beside it)
    fn parts(pre: u64, driver: u64, submit: u64, post: u64, waits: u64) -> Parts {
        assert!(driver <= submit);
        Parts { pre: pre * MS, driver: driver * MS, submit: submit * MS, post: post * MS, body: (pre + submit + post + waits) * MS, refresh: None }
    }

    #[test]
    fn a_window_sums_its_parts_and_the_frame() {
        let mut w = Window::default();
        w.add(parts(10, 2, 60, 3, 5)); // 78 ms
        w.add(parts(20, 4, 120, 6, 4)); // 150 ms
        let text = line(&w, 2, Duration::from_millis(1000));
        assert!(text.contains("2 submissions in 1000 ms, 2 frame(s)"), "{text}");
        assert!(text.contains("body 228.0 ms over the window (114.0 a submission, 150.0 the longest) = 114.0 ms a frame"), "{text}");
        assert!(text.contains("pre 30.0, driver 6.0, submit 180.0, post 9.0, waits 9.0 ms"), "{text}");
        assert!(!text.contains("pre split"), "{text}");
    }

    #[test]
    fn refresh_parts_roll_up_inside_the_existing_pre_bucket() {
        let mut w = Window::default();
        let mut p = parts(25, 1, 2, 0, 0);
        p.refresh = Some(RefreshParts {
            lock: MS, dirty: 2 * MS, sparse: 3 * MS, select: 4 * MS, upload: 5 * MS, residency: 6 * MS,
            dirty_ranges: MS / 2, dirty_watch: MS, range_count: 3, watched_pages: 4, dirty_pages: 9,
            entries: 12, pending: 1, uploads: 2,
            indexed: 1, dense: 0, examined: 3,
        });
        w.add(p);
        w.add(p);
        let text = line(&w, 1, Duration::from_secs(1));
        assert!(text.contains("pre 50.0, driver 2.0"), "{text}");
        assert!(text.contains("refresh lock 2.0, dirty collection 4.0, sparse/VRAM 6.0, texture selection 8.0, texture upload 10.0, residency 12.0, other 8.0"), "{text}");
        assert!(text.contains("dirty split ms: ranges 1.0, GetWriteWatch 2.0, alias/sync/sort 1.0; ranges scanned 6, pages from watch 8, final dirty pages 18; texture entries 24, pending 2, selected 4"), "{text}");
        assert!(text.ends_with("indexed 2, dense fallback 0, examined 6"), "{text}");
        w.pre = 0;
        assert!(line(&w, 1, Duration::from_secs(1)).contains("other 0.0;"));
    }

    #[test]
    fn no_frame_in_the_window_says_so_and_waits_never_wrap() {
        let mut w = Window::default();
        // a body smaller than its parts (a clock read out of order): waits stays at zero
        w.calls = 1;
        w.pre = 5 * MS;
        w.submit = 5 * MS;
        w.post = 5 * MS;
        w.body = 12 * MS;
        let text = line(&w, 0, Duration::from_millis(1500));
        assert!(text.contains("0 frame(s)"), "{text}");
        assert!(text.contains("no frame presented"), "{text}");
        assert!(text.contains("waits 0.0 ms"), "{text}");
    }
}
