//! Stable integer IDs with a paged layout for dense runtime contexts.
use std::{collections::BTreeMap, ops::Index};

const SHIFT: u32 = 7;
const PAGE: usize = 1 << SHIFT;
const MASK: u32 = PAGE as u32 - 1;
// External callers can supply arbitrary IDs; isolated high IDs stay sparse.
const LIMIT: u32 = 1 << 20;

#[derive(Debug, Clone)]
pub(crate) enum Slots<T> {
    Sparse(BTreeMap<u32, T>),
    Indexed {
        pages: Vec<Option<Box<[Option<T>; PAGE]>>>,
        overflow: BTreeMap<u32, T>,
    },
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

    pub fn make_indexed(&mut self) {
        if let Self::Sparse(values) = self {
            let mut indexed = Self::indexed();
            indexed.extend(std::mem::take(values));
            *self = indexed;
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

    pub fn get_mut(&mut self, &id: &u32) -> Option<&mut T> {
        match self {
            Self::Sparse(values) => values.get_mut(&id),
            Self::Indexed { pages, .. } if id < LIMIT => {
                pages.get_mut((id >> SHIFT) as usize)?.as_mut()?[(id & MASK) as usize].as_mut()
            }
            Self::Indexed { overflow, .. } => overflow.get_mut(&id),
        }
    }

    pub fn insert(&mut self, id: u32, value: T) -> Option<T> {
        match self {
            Self::Sparse(values) => values.insert(id, value),
            Self::Indexed { pages, .. } if id < LIMIT => {
                let page = (id >> SHIFT) as usize;
                if page >= pages.len() {
                    pages.resize_with(page + 1, || None);
                }
                let slots =
                    pages[page].get_or_insert_with(|| Box::new(std::array::from_fn(|_| None)));
                slots[(id & MASK) as usize].replace(value)
            }
            Self::Indexed { overflow, .. } => overflow.insert(id, value),
        }
    }

    pub fn remove(&mut self, &id: &u32) -> Option<T> {
        match self {
            Self::Sparse(values) => values.remove(&id),
            Self::Indexed { pages, .. } if id < LIMIT => {
                pages.get_mut((id >> SHIFT) as usize)?.as_mut()?[(id & MASK) as usize].take()
            }
            Self::Indexed { overflow, .. } => overflow.remove(&id),
        }
    }

    pub fn contains_key(&self, id: &u32) -> bool {
        self.get(id).is_some()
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

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut T> {
        let (pages, sparse) = match self {
            Self::Sparse(values) => (None, values),
            Self::Indexed { pages, overflow } => (Some(pages), overflow),
        };
        pages
            .into_iter()
            .flat_map(|pages| pages.iter_mut().flatten())
            .flat_map(|slots| slots.iter_mut().flatten())
            .chain(sparse.values_mut())
    }
}

impl<T> Index<&u32> for Slots<T> {
    type Output = T;

    fn index(&self, id: &u32) -> &T {
        self.get(id).expect("registered slot")
    }
}

impl<T> Extend<(u32, T)> for Slots<T> {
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
        let ids = [0, 127, 128, 4203, LIMIT, u32::MAX];
        let mut slots: Slots<_> = ids.into_iter().map(|id| (id, id)).collect();
        slots.make_indexed();
        assert_eq!(slots.iter().map(|(id, _)| id).collect::<Vec<_>>(), ids);
        for id in ids {
            assert_eq!(slots.insert(id, 10), Some(id));
            assert_eq!(slots.remove(&id), Some(10));
            assert_eq!(slots.get(&id), None);
        }
    }
}
