use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct RefreshIndex {
    spans: BTreeMap<u32, BTreeMap<(usize, usize), usize>>,
    pending: BTreeSet<usize>,
}

impl RefreshIndex {
    pub(super) const fn new() -> Self {
        Self { spans: BTreeMap::new(), pending: BTreeSet::new() }
    }

    pub(super) fn insert(&mut self, res: usize, start: usize, size: usize) {
        let bits = usize::BITS - size.saturating_sub(1).leading_zeros();
        self.spans.entry(bits).or_default().insert((start, res), start.saturating_add(size));
    }

    pub(super) fn remove(&mut self, res: usize, start: usize, size: usize) {
        let bits = usize::BITS - size.saturating_sub(1).leading_zeros();
        if let Some(spans) = self.spans.get_mut(&bits) {
            spans.remove(&(start, res));
            if spans.is_empty() {
                self.spans.remove(&bits);
            }
        }
        self.pending.remove(&res);
    }

    pub(super) fn pending(&mut self, res: usize, pending: bool) {
        if pending {
            self.pending.insert(res);
        } else {
            self.pending.remove(&res);
        }
    }

    pub(super) fn watched_ranges(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.spans.values().flatten().map(|(&(start, _), &end)| (start & !0xfff, end.saturating_add(0xfff) & !0xfff))
    }

    pub(super) fn candidates(
        &self, dirty: &[usize], page: usize, entries: usize, mut named: BTreeSet<usize>,
    ) -> Option<BTreeSet<usize>> {
        let budget = (entries / 2).max(32);
        let mut cost = named.len().saturating_add(self.pending.len());
        if cost > budget {
            return None;
        }
        named.extend(self.pending.iter().copied());
        let mut runs = dirty.iter().copied().peekable();
        while let Some(start) = runs.next() {
            let mut end = start.saturating_add(page);
            while let Some(&next) = runs.peek().filter(|&&next| next <= end) {
                runs.next();
                end = next.saturating_add(page);
            }
            for (&bits, spans) in &self.spans {
                cost += 1;
                if cost > budget {
                    return None;
                }
                let max = 1usize.checked_shl(bits).unwrap_or(usize::MAX);
                let earliest = start.saturating_sub(max.saturating_sub(1));
                for (&(_, res), &last) in spans.range((earliest, 0)..(end, 0)) {
                    cost += 1;
                    if cost > budget {
                        return None;
                    }
                    if last > start {
                        named.insert(res);
                    }
                }
            }
        }
        Some(named)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_between_submits_refresh_named_and_unlisted_aliases() {
        let mut index = RefreshIndex::new();
        index.insert(1, 0x1880, 0x300);
        index.insert(2, 0x1920, 0x1b00);
        index.insert(3, 0x3000, 0x1000);
        index.pending(3, true);
        let names = BTreeSet::from([1]);
        let choose = |index: &RefreshIndex, dirty: &[usize]| index.candidates(dirty, 0x1000, 3,
            names.iter().copied().filter(|_| !dirty.is_empty()).collect()).unwrap();
        assert_eq!(choose(&index, &[]), BTreeSet::from([3]));
        index.pending(3, false);
        assert_eq!(choose(&index, &[0x1000]), BTreeSet::from([1, 2]));
        assert!(choose(&index, &[]).is_empty());
        index.remove(2, 0x1920, 0x1b00);
        index.insert(2, 0x5800, 0x1b00);
        assert_eq!(choose(&index, &[0x1000]), BTreeSet::from([1]));
        assert_eq!(index.candidates(&[0x5000], 0x1000, 3, BTreeSet::new()), Some(BTreeSet::from([2])));
    }

    #[test]
    fn indexed_dirty_candidates_match_the_overlap_scan_or_fall_back() {
        let mut index = RefreshIndex::new();
        let entries: Vec<_> = (0usize..600).map(|i| {
            let start = 0x10000 + (i * 0x1631) % 0x320000;
            let size = (1 << (i % 15 + 5)) + i % 63;
            index.insert(i, start, size);
            if i % 31 == 0 { index.pending(i, true); }
            (i, start, size)
        }).collect();
        let expected = |dirty: &[usize]| entries.iter().filter_map(|&(res, start, size)|
            (res % 31 == 0 || dirty.iter().any(|&p| p < start + size && p + 0x1000 > start)).then_some(res)
        ).collect::<BTreeSet<_>>();
        for start in (0x10000..0x400000).step_by(0x77000) {
            let dirty = [start, start + 0x1000, start + 0x5000];
            assert_eq!(index.candidates(&dirty, 0x1000, entries.len(), BTreeSet::new()), Some(expected(&dirty)));
        }
        let dense: Vec<_> = (0x10000..0x400000).step_by(0x1000).collect();
        assert!(index.candidates(&dense, 0x1000, entries.len(), BTreeSet::new()).is_none());
    }
}
