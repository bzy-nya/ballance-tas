//! Copy-on-Write `Arc`-backed containers for low-churn scene state.
//!
//! Snapshots clone in O(1) via `Arc::clone`, restores skip unchanged data via
//! `Arc::ptr_eq`, and mutations clone on write only when shared with a live
//! checkpoint.
use std::borrow::Borrow;
use std::collections::{BTreeMap, btree_map};
use std::ops::Deref;
use std::sync::Arc;

#[derive(Debug)]
pub struct CowMap<K, V>(Arc<BTreeMap<K, V>>);

impl<K, V> Clone for CowMap<K, V> {
    #[inline]
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<K, V> Default for CowMap<K, V> {
    fn default() -> Self {
        Self(Arc::new(BTreeMap::new()))
    }
}

impl<K: PartialEq, V: PartialEq> PartialEq for CowMap<K, V> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || *self.0 == *other.0
    }
}

impl<K: Eq, V: Eq> Eq for CowMap<K, V> {}

impl<K, V> Deref for CowMap<K, V> {
    type Target = BTreeMap<K, V>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<K, V> From<BTreeMap<K, V>> for CowMap<K, V> {
    fn from(map: BTreeMap<K, V>) -> Self {
        Self(Arc::new(map))
    }
}

impl<'a, K, V> IntoIterator for &'a CowMap<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = btree_map::Iter<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<K, V> CowMap<K, V> {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }
}

impl<K: Ord + Clone, V: Clone> CowMap<K, V> {
    #[inline]
    pub fn restore_from(&mut self, src: &Self) {
        if Arc::ptr_eq(&self.0, &src.0) {
            return;
        }
        if let Some(dst) = Arc::get_mut(&mut self.0) {
            dst.clone_from(&src.0);
        } else {
            self.0 = Arc::clone(&src.0);
        }
    }
    #[inline]
    pub fn make_mut(&mut self) -> &mut BTreeMap<K, V> {
        Arc::make_mut(&mut self.0)
    }

    #[inline]
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        self.make_mut().insert(key, value)
    }

    #[inline]
    pub fn remove<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        if !self.0.contains_key(key) {
            return None;
        }
        self.make_mut().remove(key)
    }

    #[inline]
    pub fn get_mut<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        if !self.0.contains_key(key) {
            return None;
        }
        self.make_mut().get_mut(key)
    }

    #[inline]
    pub fn entry(&mut self, key: K) -> btree_map::Entry<'_, K, V> {
        self.make_mut().entry(key)
    }

    #[inline]
    pub fn clear(&mut self) {
        if !self.0.is_empty() {
            if let Some(map) = Arc::get_mut(&mut self.0) {
                map.clear();
            } else {
                self.0 = Arc::new(BTreeMap::new());
            }
        }
    }

    #[inline]
    pub fn values_mut(&mut self) -> btree_map::ValuesMut<'_, K, V> {
        self.make_mut().values_mut()
    }

    #[inline]
    pub fn iter_mut(&mut self) -> btree_map::IterMut<'_, K, V> {
        self.make_mut().iter_mut()
    }

    #[inline]
    pub fn retain<F>(&mut self, f: F)
    where
        F: FnMut(&K, &mut V) -> bool,
    {
        if !self.0.is_empty() {
            self.make_mut().retain(f);
        }
    }
}

#[derive(Debug)]
pub struct CowVec<T>(Arc<Vec<T>>);

impl<T> Clone for CowVec<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Default for CowVec<T> {
    fn default() -> Self {
        Self(Arc::new(Vec::new()))
    }
}

impl<T: PartialEq> PartialEq for CowVec<T> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || *self.0 == *other.0
    }
}

impl<T: Eq> Eq for CowVec<T> {}

impl<T> Deref for CowVec<T> {
    type Target = Vec<T>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> From<Vec<T>> for CowVec<T> {
    fn from(vec: Vec<T>) -> Self {
        Self(Arc::new(vec))
    }
}

impl<'a, T> IntoIterator for &'a CowVec<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<T> CowVec<T> {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }
}

impl<T: Clone> CowVec<T> {
    #[inline]
    pub fn restore_from(&mut self, src: &Self) {
        if Arc::ptr_eq(&self.0, &src.0) {
            return;
        }
        if let Some(dst) = Arc::get_mut(&mut self.0) {
            dst.clone_from(&src.0);
        } else {
            self.0 = Arc::clone(&src.0);
        }
    }
    #[inline]
    pub fn make_mut(&mut self) -> &mut Vec<T> {
        Arc::make_mut(&mut self.0)
    }

    #[inline]
    pub fn push(&mut self, value: T) {
        self.make_mut().push(value);
    }

    #[inline]
    pub fn clear(&mut self) {
        if !self.0.is_empty() {
            if let Some(vec) = Arc::get_mut(&mut self.0) {
                vec.clear();
            } else {
                self.0 = Arc::new(Vec::new());
            }
        }
    }

    #[inline]
    pub fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        self.make_mut().extend(iter);
    }

    #[inline]
    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, T> {
        self.make_mut().iter_mut()
    }

    #[inline]
    pub fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        if index >= self.0.len() {
            return None;
        }
        self.make_mut().get_mut(index)
    }
}

impl<T, I: std::slice::SliceIndex<[T]>> std::ops::Index<I> for CowVec<T> {
    type Output = I::Output;

    #[inline]
    fn index(&self, index: I) -> &Self::Output {
        &self.0[index]
    }
}

impl<T: Clone, I: std::slice::SliceIndex<[T]>> std::ops::IndexMut<I> for CowVec<T> {
    #[inline]
    fn index_mut(&mut self, index: I) -> &mut Self::Output {
        &mut self.make_mut()[index]
    }
}
