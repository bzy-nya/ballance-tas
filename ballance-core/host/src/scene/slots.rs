//! Stable integer IDs with a paged, page-level Copy-on-Write layout for dense runtime contexts.
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Index,
    sync::Arc,
};

const SHIFT: u32 = 7;
const PAGE: usize = 1 << SHIFT;
const MASK: u32 = PAGE as u32 - 1;
// External callers can supply arbitrary IDs; isolated high IDs stay sparse.
const LIMIT: u32 = 1 << 20;

#[derive(Debug)]
pub(crate) enum Slots<T> {
    Sparse(BTreeMap<u32, T>),
    Indexed {
        pages: Vec<Option<Arc<[Option<T>; PAGE]>>>,
        overflow: BTreeMap<u32, T>,
    },
}

impl<T: Clone> Clone for Slots<T> {
    fn clone(&self) -> Self {
        match self {
            Self::Sparse(values) => Self::Sparse(values.clone()),
            Self::Indexed { pages, overflow } => Self::Indexed {
                pages: pages.clone(),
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
            overflow: BTreeMap::new(),
        }
    }

    pub fn get(&self, &id: &u32) -> Option<&T> {
        match self {
            Self::Sparse(values) => values.get(&id),
            Self::Indexed { pages, .. } if id < LIMIT => {
                pages.get((id >> SHIFT) as usize)?.as_ref()?[(id & MASK) as usize].as_ref()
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
            Self::Indexed { pages, overflow } => {
                pages.clear();
                overflow.clear();
            }
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (u32, &T)> {
        let (pages, sparse) = match self {
            Self::Sparse(values) => (None, values),
            Self::Indexed { pages, overflow } => (Some(pages), overflow),
        };
        pages
            .into_iter()
            .flat_map(|pages| pages.iter().enumerate())
            .flat_map(|(page, slots)| {
                slots.iter().flat_map(move |slots| {
                    slots.iter().enumerate().filter_map(move |(i, value)| {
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

impl<T: Clone> Slots<T> {
    pub fn get_mut(&mut self, &id: &u32) -> Option<&mut T> {
        match self {
            Self::Sparse(values) => values.get_mut(&id),
            Self::Indexed { pages, .. } if id < LIMIT => {
                let page = pages.get_mut((id >> SHIFT) as usize)?.as_mut()?;
                let slot_idx = (id & MASK) as usize;
                if page[slot_idx].is_none() {
                    return None;
                }
                Arc::make_mut(page)[slot_idx].as_mut()
            }
            Self::Indexed { overflow, .. } => overflow.get_mut(&id),
        }
    }

    pub fn insert(&mut self, id: u32, value: T) -> Option<T> {
        match self {
            Self::Sparse(values) => values.insert(id, value),
            Self::Indexed { pages, .. } if id < LIMIT => {
                let page_idx = (id >> SHIFT) as usize;
                if page_idx >= pages.len() {
                    pages.resize_with(page_idx + 1, || None);
                }
                let page =
                    pages[page_idx].get_or_insert_with(|| Arc::new(std::array::from_fn(|_| None)));
                Arc::make_mut(page)[(id & MASK) as usize].replace(value)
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
            Self::Indexed { pages, .. } if id < LIMIT => {
                let page_idx = (id >> SHIFT) as usize;
                if page_idx >= pages.len() {
                    pages.resize_with(page_idx + 1, || None);
                }
                let page =
                    pages[page_idx].get_or_insert_with(|| Arc::new(std::array::from_fn(|_| None)));
                Arc::make_mut(page)[(id & MASK) as usize].get_or_insert_with(T::default)
            }
            Self::Indexed { overflow, .. } => overflow.entry(id).or_default(),
        }
    }

    pub fn remove(&mut self, &id: &u32) -> Option<T> {
        match self {
            Self::Sparse(values) => values.remove(&id),
            Self::Indexed { pages, .. } if id < LIMIT => {
                let page = pages.get_mut((id >> SHIFT) as usize)?.as_mut()?;
                let slot_idx = (id & MASK) as usize;
                if page[slot_idx].is_none() {
                    return None;
                }
                Arc::make_mut(page)[slot_idx].take()
            }
            Self::Indexed { overflow, .. } => overflow.remove(&id),
        }
    }

    pub fn remove_set(&mut self, ids: &BTreeSet<u32>) {
        for &id in ids {
            self.remove(&id);
        }
    }

    /// Replace live state in place from `source`, skipping untouched CoW pages via `Arc::ptr_eq`
    /// and reusing uniquely-owned pages via `Arc::get_mut` to avoid atomic refcount contention
    /// when multiple worker threads repeatedly restore the same shared checkpoint.
    pub fn restore_from(&mut self, source: &Self) {
        match (self, source) {
            (
                Self::Indexed {
                    pages: dst_pages,
                    overflow: dst_overflow,
                },
                Self::Indexed {
                    pages: src_pages,
                    overflow: src_overflow,
                },
            ) => {
                if dst_pages.len() > src_pages.len() {
                    dst_pages.truncate(src_pages.len());
                }
                for (dst, src) in dst_pages.iter_mut().zip(src_pages.iter()) {
                    match (dst.as_mut(), src.as_ref()) {
                        (Some(a), Some(b)) if Arc::ptr_eq(a, b) => continue,
                        (Some(a), Some(b)) => {
                            if let Some(a_mut) = Arc::get_mut(a) {
                                a_mut.clone_from(b);
                            } else {
                                *a = Arc::clone(b);
                            }
                        }
                        (None, None) => continue,
                        _ => *dst = src.clone(),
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
    /// `Arc<T>` elements via `Arc::get_mut` and skipping unchanged entries via `Arc::ptr_eq`.
    pub fn restore_arc_with(&mut self, source: &Self, mut restore_item: impl FnMut(&mut T, &T)) {
        match (self, source) {
            (
                Self::Indexed {
                    pages: dst_pages,
                    overflow: dst_overflow,
                },
                Self::Indexed {
                    pages: src_pages,
                    overflow: src_overflow,
                },
            ) => {
                if dst_pages.len() > src_pages.len() {
                    dst_pages.truncate(src_pages.len());
                }
                for (dst, src) in dst_pages.iter_mut().zip(src_pages.iter()) {
                    match (dst.as_mut(), src.as_ref()) {
                        (Some(a), Some(b)) if Arc::ptr_eq(a, b) => continue,
                        (Some(a), Some(b)) => {
                            if let Some(a_mut) = Arc::get_mut(a) {
                                for (ds, ss) in a_mut.iter_mut().zip(b.iter()) {
                                    match (ds.as_mut(), ss.as_ref()) {
                                        (Some(da), Some(sb)) if Arc::ptr_eq(da, sb) => continue,
                                        (Some(da), Some(sb)) => {
                                            if let Some(da_mut) = Arc::get_mut(da) {
                                                restore_item(da_mut, sb);
                                            } else {
                                                *da = Arc::clone(sb);
                                            }
                                        }
                                        (None, None) => continue,
                                        _ => *ds = ss.clone(),
                                    }
                                }
                            } else {
                                *a = Arc::clone(b);
                            }
                        }
                        (None, None) => continue,
                        _ => *dst = src.clone(),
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
            Self::Indexed { pages, overflow } => {
                for (page_idx, page_opt) in pages.iter_mut().enumerate() {
                    let Some(page) = page_opt.as_mut() else {
                        continue;
                    };
                    let base = (page_idx * PAGE) as u32;
                    let mut any = false;
                    for (i, slot) in page.iter().enumerate() {
                        if let Some(value) = slot
                            && predicate(base + i as u32, value)
                        {
                            any = true;
                            break;
                        }
                    }
                    if any {
                        let page_mut = Arc::make_mut(page);
                        for (i, slot) in page_mut.iter_mut().enumerate() {
                            if let Some(value) = slot
                                && predicate(base + i as u32, value)
                            {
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
            Self::Indexed { pages, overflow } => (Some(pages), overflow),
        };
        pages
            .into_iter()
            .flat_map(|pages| pages.iter_mut().flatten())
            .flat_map(|page| Arc::make_mut(page).iter_mut().flatten())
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
