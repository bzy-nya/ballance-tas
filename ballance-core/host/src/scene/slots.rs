//! Stable integer IDs with a paged, page-level Copy-on-Write layout for dense runtime contexts.
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Index,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

const SHIFT: u32 = 7;
const PAGE: usize = 1 << SHIFT;
const MASK: u32 = PAGE as u32 - 1;
// External callers can supply arbitrary IDs; isolated high IDs stay sparse.
const LIMIT: u32 = 1 << 20;

static NEXT_PAGE_ID: AtomicU64 = AtomicU64::new(1);

#[inline]
fn next_page_id() -> u64 {
    NEXT_PAGE_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug)]
pub(crate) struct Page<T> {
    id: u64,
    slots: [Option<T>; PAGE],
}

impl<T> Page<T> {
    fn empty() -> Self {
        Self {
            id: next_page_id(),
            slots: std::array::from_fn(|_| None),
        }
    }
}

impl<T: Clone> Clone for Page<T> {
    fn clone(&self) -> Self {
        Self {
            id: next_page_id(),
            slots: self.slots.clone(),
        }
    }
}

#[derive(Debug)]
pub(crate) enum Slots<T> {
    Sparse(BTreeMap<u32, T>),
    Indexed {
        pages: Vec<Option<Arc<Page<T>>>>,
        /// Per-page `(origin_page_id, dirty_slot_mask)` for live O(dirty_slots)
        /// in-place restore. Snapshots leave this empty to avoid extra heap cost.
        dirty: Vec<(u64, u128)>,
        overflow: BTreeMap<u32, T>,
    },
}

impl<T: Clone> Clone for Slots<T> {
    fn clone(&self) -> Self {
        match self {
            Self::Sparse(values) => Self::Sparse(values.clone()),
            Self::Indexed {
                pages, overflow, ..
            } => Self::Indexed {
                pages: pages.clone(),
                dirty: Vec::new(),
                overflow: overflow.clone(),
            },
        }
    }
}

impl<T> Default for Slots<T> {
    fn default() -> Self {
        Self::Sparse(BTreeMap::new())
    }
}

impl<T> Slots<T> {
    pub fn indexed() -> Self {
        Self::Indexed {
            pages: Vec::new(),
            dirty: Vec::new(),
            overflow: BTreeMap::new(),
        }
    }

    pub fn get(&self, &id: &u32) -> Option<&T> {
        match self {
            Self::Sparse(values) => values.get(&id),
            Self::Indexed { pages, .. } if id < LIMIT => {
                pages.get((id >> SHIFT) as usize)?.as_ref()?.slots[(id & MASK) as usize].as_ref()
            }
            Self::Indexed { overflow, .. } => overflow.get(&id),
        }
    }

    pub fn contains_key(&self, id: &u32) -> bool {
        self.get(id).is_some()
    }

    pub fn clear(&mut self) {
        match self {
            Self::Sparse(values) => values.clear(),
            Self::Indexed {
                pages,
                dirty,
                overflow,
            } => {
                pages.clear();
                dirty.clear();
                overflow.clear();
            }
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (u32, &T)> {
        let (pages, sparse) = match self {
            Self::Sparse(values) => (None, values),
            Self::Indexed {
                pages, overflow, ..
            } => (Some(pages), overflow),
        };
        pages
            .into_iter()
            .flat_map(|pages| pages.iter().enumerate())
            .flat_map(|(page, slots)| {
                slots.iter().flat_map(move |slots| {
                    slots
                        .slots
                        .iter()
                        .enumerate()
                        .filter_map(move |(i, value)| {
                            value.as_ref().map(|v| ((page * PAGE + i) as u32, v))
                        })
                })
            })
            .chain(sparse.iter().map(|(&id, value)| (id, value)))
    }

    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.iter().map(|(_, v)| v)
    }
}

#[inline]
fn ensure_unique_page<'a, T: Clone>(
    page: &'a mut Arc<Page<T>>,
    dirty: &mut Vec<(u64, u128)>,
    page_idx: usize,
    slot_bits: u128,
) -> &'a mut Page<T> {
    if dirty.len() <= page_idx {
        dirty.resize(page_idx + 1, (0, 0));
    }
    if Arc::get_mut(page).is_none() {
        let origin_id = page.id;
        *page = Arc::new((**page).clone());
        dirty[page_idx] = (origin_id, slot_bits);
    } else {
        dirty[page_idx].1 |= slot_bits;
    }
    Arc::get_mut(page).expect("uniquely owned page")
}

impl<T: Clone> Slots<T> {
    /// Apply a small ordered batch of writes. A compact hierarchy often
    /// shares one page, so detach it once and track only the affected slots.
    pub(super) fn update_batch<U>(
        &mut self,
        updates: &[(u32, U)],
        mut write: impl FnMut(&mut T, &U),
    ) -> Result<(), u32> {
        if let Self::Indexed { pages, dirty, .. } = self
            && let Some(&(first, _)) = updates.first()
            && first < LIMIT
            && let Some(bits) = updates.iter().try_fold(0u128, |bits, &(id, _)| {
                (id >> SHIFT == first >> SHIFT).then_some(bits | (1 << (id & MASK)))
            })
        {
            let index = (first >> SHIFT) as usize;
            let page = pages.get_mut(index).and_then(Option::as_mut).ok_or(first)?;
            let slots = &mut ensure_unique_page(page, dirty, index, bits).slots;
            for (id, value) in updates {
                write(slots[(id & MASK) as usize].as_mut().ok_or(*id)?, value);
            }
            return Ok(());
        }
        for (id, value) in updates {
            write(self.get_mut(id).ok_or(*id)?, value);
        }
        Ok(())
    }

    pub fn get_mut(&mut self, &id: &u32) -> Option<&mut T> {
        match self {
            Self::Sparse(values) => values.get_mut(&id),
            Self::Indexed { pages, dirty, .. } if id < LIMIT => {
                let page_idx = (id >> SHIFT) as usize;
                let page = pages.get_mut(page_idx)?.as_mut()?;
                let slot_idx = (id & MASK) as usize;
                if page.slots[slot_idx].is_none() {
                    return None;
                }
                ensure_unique_page(page, dirty, page_idx, 1u128 << slot_idx).slots[slot_idx]
                    .as_mut()
            }
            Self::Indexed { overflow, .. } => overflow.get_mut(&id),
        }
    }

    pub fn insert(&mut self, id: u32, value: T) -> Option<T> {
        match self {
            Self::Sparse(values) => values.insert(id, value),
            Self::Indexed { pages, dirty, .. } if id < LIMIT => {
                let page_idx = (id >> SHIFT) as usize;
                let slot_idx = (id & MASK) as usize;
                if page_idx >= pages.len() {
                    pages.resize_with(page_idx + 1, || None);
                }
                if pages[page_idx].is_none() {
                    pages[page_idx] = Some(Arc::new(Page::empty()));
                    if page_idx < dirty.len() {
                        dirty[page_idx] = (0, 0);
                    }
                }
                let page = pages[page_idx].as_mut().unwrap();
                ensure_unique_page(page, dirty, page_idx, 1u128 << slot_idx).slots[slot_idx]
                    .replace(value)
            }
            Self::Indexed { overflow, .. } => overflow.insert(id, value),
        }
    }

    pub fn get_or_insert_default(&mut self, id: u32) -> &mut T
    where
        T: Default,
    {
        match self {
            Self::Sparse(values) => values.entry(id).or_default(),
            Self::Indexed { pages, dirty, .. } if id < LIMIT => {
                let page_idx = (id >> SHIFT) as usize;
                let slot_idx = (id & MASK) as usize;
                if page_idx >= pages.len() {
                    pages.resize_with(page_idx + 1, || None);
                }
                if pages[page_idx].is_none() {
                    pages[page_idx] = Some(Arc::new(Page::empty()));
                    if page_idx < dirty.len() {
                        dirty[page_idx] = (0, 0);
                    }
                }
                let page = pages[page_idx].as_mut().unwrap();
                ensure_unique_page(page, dirty, page_idx, 1u128 << slot_idx).slots[slot_idx]
                    .get_or_insert_with(T::default)
            }
            Self::Indexed { overflow, .. } => overflow.entry(id).or_default(),
        }
    }

    pub fn remove(&mut self, &id: &u32) -> Option<T> {
        match self {
            Self::Sparse(values) => values.remove(&id),
            Self::Indexed { pages, dirty, .. } if id < LIMIT => {
                let page_idx = (id >> SHIFT) as usize;
                let page = pages.get_mut(page_idx)?.as_mut()?;
                let slot_idx = (id & MASK) as usize;
                if page.slots[slot_idx].is_none() {
                    return None;
                }
                ensure_unique_page(page, dirty, page_idx, 1u128 << slot_idx).slots[slot_idx].take()
            }
            Self::Indexed { overflow, .. } => overflow.remove(&id),
        }
    }

    pub fn remove_set(&mut self, ids: &BTreeSet<u32>) {
        for &id in ids {
            self.remove(&id);
        }
    }

    /// Replace live state in place from `source`, skipping untouched CoW pages via `Arc::ptr_eq`,
    /// reusing uniquely-owned pages via `Arc::get_mut` to avoid atomic refcount contention, and
    /// restoring only dirty slots when the private page derives from `source`'s page ID.
    pub fn restore_from(&mut self, source: &Self) {
        match (self, source) {
            (
                Self::Indexed {
                    pages: dst_pages,
                    dirty: dst_dirty,
                    overflow: dst_overflow,
                },
                Self::Indexed {
                    pages: src_pages,
                    overflow: src_overflow,
                    ..
                },
            ) => {
                if dst_pages.len() > src_pages.len() {
                    dst_pages.truncate(src_pages.len());
                }
                if dst_dirty.len() > src_pages.len() {
                    dst_dirty.truncate(src_pages.len());
                }
                for (page_idx, (dst, src)) in dst_pages.iter_mut().zip(src_pages.iter()).enumerate()
                {
                    match (dst.as_mut(), src.as_ref()) {
                        (Some(a), Some(b)) if Arc::ptr_eq(a, b) => continue,
                        (Some(a), Some(b)) => {
                            if let Some(a_mut) = Arc::get_mut(a) {
                                if let Some(&(origin_id, mut mask)) = dst_dirty.get(page_idx)
                                    && origin_id == b.id
                                    && origin_id != 0
                                {
                                    while mask != 0 {
                                        let s = mask.trailing_zeros() as usize;
                                        mask &= mask - 1;
                                        a_mut.slots[s].clone_from(&b.slots[s]);
                                    }
                                    dst_dirty[page_idx].1 = 0;
                                } else {
                                    a_mut.slots.clone_from(&b.slots);
                                    if dst_dirty.len() <= page_idx {
                                        dst_dirty.resize(page_idx + 1, (0, 0));
                                    }
                                    dst_dirty[page_idx] = (b.id, 0);
                                }
                            } else {
                                *a = Arc::clone(b);
                                if page_idx < dst_dirty.len() {
                                    dst_dirty[page_idx] = (0, 0);
                                }
                            }
                        }
                        (None, None) => continue,
                        _ => {
                            *dst = src.clone();
                            if page_idx < dst_dirty.len() {
                                dst_dirty[page_idx] = (0, 0);
                            }
                        }
                    }
                }
                if dst_pages.len() < src_pages.len() {
                    dst_pages.extend(src_pages[dst_pages.len()..].iter().cloned());
                }
                if !dst_overflow.is_empty() || !src_overflow.is_empty() {
                    dst_overflow.clone_from(src_overflow);
                }
            }
            (dst, src) => dst.clone_from(src),
        }
    }
}

impl<T: Clone> Slots<Arc<T>> {
    /// Restore `Slots<Arc<T>>` in place, reusing both uniquely-owned pages and uniquely-owned
    /// `Arc<T>` elements via `Arc::get_mut`, skipping unchanged entries via `Arc::ptr_eq`, and
    /// touching only dirty slots when the private page derives from `source`'s page ID.
    pub fn restore_arc_with(&mut self, source: &Self, mut restore_item: impl FnMut(&mut T, &T)) {
        #[inline]
        fn restore_slot<T: Clone>(
            ds: &mut Option<Arc<T>>,
            ss: &Option<Arc<T>>,
            restore_item: &mut impl FnMut(&mut T, &T),
        ) {
            match (ds.as_mut(), ss.as_ref()) {
                (Some(da), Some(sb)) if Arc::ptr_eq(da, sb) => {}
                (Some(da), Some(sb)) => {
                    if let Some(da_mut) = Arc::get_mut(da) {
                        restore_item(da_mut, sb);
                    } else {
                        *da = Arc::clone(sb);
                    }
                }
                (None, None) => {}
                _ => *ds = ss.clone(),
            }
        }
        match (self, source) {
            (
                Self::Indexed {
                    pages: dst_pages,
                    dirty: dst_dirty,
                    overflow: dst_overflow,
                },
                Self::Indexed {
                    pages: src_pages,
                    overflow: src_overflow,
                    ..
                },
            ) => {
                if dst_pages.len() > src_pages.len() {
                    dst_pages.truncate(src_pages.len());
                }
                if dst_dirty.len() > src_pages.len() {
                    dst_dirty.truncate(src_pages.len());
                }
                for (page_idx, (dst, src)) in dst_pages.iter_mut().zip(src_pages.iter()).enumerate()
                {
                    match (dst.as_mut(), src.as_ref()) {
                        (Some(a), Some(b)) if Arc::ptr_eq(a, b) => continue,
                        (Some(a), Some(b)) => {
                            if let Some(a_mut) = Arc::get_mut(a) {
                                if let Some(&(origin_id, mut mask)) = dst_dirty.get(page_idx)
                                    && origin_id == b.id
                                    && origin_id != 0
                                {
                                    while mask != 0 {
                                        let s = mask.trailing_zeros() as usize;
                                        mask &= mask - 1;
                                        restore_slot(
                                            &mut a_mut.slots[s],
                                            &b.slots[s],
                                            &mut restore_item,
                                        );
                                    }
                                    dst_dirty[page_idx].1 = 0;
                                } else {
                                    for (ds, ss) in a_mut.slots.iter_mut().zip(b.slots.iter()) {
                                        restore_slot(ds, ss, &mut restore_item);
                                    }
                                    if dst_dirty.len() <= page_idx {
                                        dst_dirty.resize(page_idx + 1, (0, 0));
                                    }
                                    dst_dirty[page_idx] = (b.id, 0);
                                }
                            } else {
                                *a = Arc::clone(b);
                                if page_idx < dst_dirty.len() {
                                    dst_dirty[page_idx] = (0, 0);
                                }
                            }
                        }
                        (None, None) => continue,
                        _ => {
                            *dst = src.clone();
                            if page_idx < dst_dirty.len() {
                                dst_dirty[page_idx] = (0, 0);
                            }
                        }
                    }
                }
                if dst_pages.len() < src_pages.len() {
                    dst_pages.extend(src_pages[dst_pages.len()..].iter().cloned());
                }
                if !dst_overflow.is_empty() || !src_overflow.is_empty() {
                    dst_overflow.clone_from(src_overflow);
                }
            }
            (dst, src) => dst.clone_from(src),
        }
    }
}

impl<T: Clone> Slots<T> {
    /// Visit only slots matching a read-only predicate, avoiding unnecessary CoW on untouched pages.
    pub fn mutate_matching(
        &mut self,
        mut predicate: impl FnMut(u32, &T) -> bool,
        mut mutate: impl FnMut(u32, &mut T),
    ) {
        match self {
            Self::Sparse(values) => {
                for (&id, value) in values.iter_mut() {
                    if predicate(id, value) {
                        mutate(id, value);
                    }
                }
            }
            Self::Indexed {
                pages,
                dirty,
                overflow,
            } => {
                for (page_idx, page_opt) in pages.iter_mut().enumerate() {
                    let Some(page) = page_opt.as_mut() else {
                        continue;
                    };
                    let base = (page_idx * PAGE) as u32;
                    let mut match_mask = 0u128;
                    for (i, slot) in page.slots.iter().enumerate() {
                        if let Some(value) = slot
                            && predicate(base + i as u32, value)
                        {
                            match_mask |= 1u128 << i;
                        }
                    }
                    if match_mask != 0 {
                        let page_mut = ensure_unique_page(page, dirty, page_idx, match_mask);
                        let mut m = match_mask;
                        while m != 0 {
                            let i = m.trailing_zeros() as usize;
                            m &= m - 1;
                            if let Some(value) = &mut page_mut.slots[i] {
                                mutate(base + i as u32, value);
                            }
                        }
                    }
                }
                for (&id, value) in overflow.iter_mut() {
                    if predicate(id, value) {
                        mutate(id, value);
                    }
                }
            }
        }
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut T> {
        let (pages, sparse) = match self {
            Self::Sparse(values) => (None, values),
            Self::Indexed {
                pages,
                dirty,
                overflow,
            } => {
                dirty.clear();
                (Some(pages), overflow)
            }
        };
        pages
            .into_iter()
            .flat_map(|pages| pages.iter_mut().flatten())
            .flat_map(|page| Arc::make_mut(page).slots.iter_mut().flatten())
            .chain(sparse.values_mut())
    }
}

impl<T> Index<&u32> for Slots<T> {
    type Output = T;

    fn index(&self, id: &u32) -> &T {
        self.get(id).expect("registered slot")
    }
}

impl<T: Clone> Extend<(u32, T)> for Slots<T> {
    fn extend<I: IntoIterator<Item = (u32, T)>>(&mut self, entries: I) {
        match self {
            Self::Sparse(values) => values.extend(entries),
            Self::Indexed { .. } => {
                for (id, value) in entries {
                    self.insert(id, value);
                }
            }
        }
    }
}

impl<T> FromIterator<(u32, T)> for Slots<T> {
    fn from_iter<I: IntoIterator<Item = (u32, T)>>(entries: I) -> Self {
        Self::Sparse(entries.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batched_writes_preserve_checkpoint_and_restore_all_changed_slots() {
        let mut live = Slots::indexed();
        for id in [0, 3, 127, 128, LIMIT] {
            live.insert(id, 1);
        }
        let start = live.clone();
        let add = |v: &mut i32, delta: &i32| *v += delta;
        for _ in 0..2 {
            live.update_batch(&[(0, 1), (127, 2), (3, 3), (0, 4)], add)
                .unwrap();
            assert_eq!(live.get(&0), Some(&6));
            let branch = live.clone();
            live.update_batch(&[(128, 1), (127, 7), (LIMIT, 9)], add)
                .unwrap();
            assert_eq!(live.get(&127), Some(&10));
            live.restore_from(&branch);
            assert_eq!(live.get(&127), Some(&3));
            assert_eq!(live.get(&3), Some(&4));
            live.restore_from(&start);
            assert!(live.values().all(|v| *v == 1));
        }
    }

    #[test]
    fn indexed_slots_preserve_sparse_ids_and_iteration_order() {
        let mut slots = Slots::indexed();
        slots.insert(3, "c");
        slots.insert(1, "a");
        slots.insert(1_500_000, "high");
        assert_eq!(slots.get(&1), Some(&"a"));
        assert_eq!(slots.get(&3), Some(&"c"));
        assert_eq!(slots.get(&1_500_000), Some(&"high"));
        assert_eq!(
            slots.iter().map(|(id, &v)| (id, v)).collect::<Vec<_>>(),
            vec![(1, "a"), (3, "c"), (1_500_000, "high")]
        );
        let snap = slots.clone();
        slots.insert(1, "a2");
        assert_eq!(slots.get(&1), Some(&"a2"));
        assert_eq!(snap.get(&1), Some(&"a"));
        slots.restore_from(&snap);
        assert_eq!(slots.get(&1), Some(&"a"));
        slots.remove(&3);
        assert_eq!(slots.get(&3), None);
    }
}
