use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const LIMIT: usize = 65_536;
const REPORT: usize = 64;

#[derive(Clone, Copy)]
pub(super) struct Write {
    pub list: usize,
    pub generation: u64,
    pub va: u64,
    pub value: u64,
}

#[derive(Clone, Copy)]
struct Event {
    at: Instant,
    tid: u32,
    stage: &'static str,
    queue: usize,
    wrapper: usize,
    write: Write,
}

#[derive(Default)]
struct History {
    events: VecDeque<Event>,
    evicted: u64,
}

impl History {
    fn push(&mut self, event: Event, limit: usize) {
        if self.events.len() == limit {
            self.events.pop_front();
            self.evicted += 1;
        }
        self.events.push_back(event);
    }

    fn matching(&self, va: u64, target: u64) -> Vec<Event> {
        self.events.iter().rev().filter(|e| e.write.va == va && e.write.value >= target)
            .take(REPORT).copied().collect()
    }
}

static HISTORY: Mutex<Option<History>> = Mutex::new(None);

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("XCL_TRACE_WRITE64_LINEAGE").is_ok_and(|v| v.trim() == "1"))
}

pub(super) fn note(stage: &'static str, queue: usize, wrapper: usize, writes: impl IntoIterator<Item = Write>) {
    let mut writes = writes.into_iter().peekable();
    if writes.peek().is_none() {
        return;
    }
    let at = Instant::now();
    let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    let mut history = HISTORY.lock().unwrap();
    let history = history.get_or_insert_with(History::default);
    for write in writes {
        history.push(Event { at, tid, stage, queue, wrapper, write }, LIMIT);
    }
}

pub(super) fn disposition(queue: usize, va: u64, value: u64, stage: &'static str) {
    if enabled() {
        note(stage, queue, 0, [Write { list: 0, generation: 0, va, value }]);
    }
}

pub(super) fn dump(va: u64, target: u64, queue_id: impl Fn(usize) -> usize) {
    let (events, evicted) = HISTORY.lock().unwrap().as_ref()
        .map_or((Vec::new(), 0), |h| (h.matching(va, target), h.evicted));
    crate::xlog_error!("Write64 lineage: cell {va:#x}, target {target:#x}, {} recent matching events ({evicted} events evicted globally)", events.len());
    for e in events.into_iter().rev() {
        let Write { list, generation, value, .. } = e.write;
        let q = (e.queue != 0).then(|| queue_id(e.queue));
        crate::xlog_error!(
            "Write64 lineage: {} {}ms ago tid={} q={q:?} wrapper={:#x} list={list:#x} generation={generation} cell={va:#x} value={value:#x}",
            e.stage, e.at.elapsed().as_millis(), e.tid, e.wrapper
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_history_keeps_recent_events_for_the_timed_out_cell_and_value() {
        let mut h = History::default();
        let event = |va, value, stage| Event {
            at: Instant::now(), tid: 0, stage, queue: 0, wrapper: 0,
            write: Write { list: 1, generation: 2, va, value },
        };
        h.push(event(1, 4, "old"), 3);
        h.push(event(2, 4, "other cell"), 3);
        h.push(event(1, 3, "older value"), 3);
        h.push(event(1, 4, "record"), 3);
        assert_eq!(h.evicted, 1);
        let matching = h.matching(1, 4);
        assert_eq!(matching.len(), 1);
        assert_eq!(matching[0].stage, "record");
        assert_eq!(matching[0].write.generation, 2);
    }
}
