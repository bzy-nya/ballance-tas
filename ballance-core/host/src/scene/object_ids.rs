use crate::{Error, Result};

// CKDependenciesContext constructs its ID table at 0x24025bdd.
pub(super) const INITIAL_DEPENDENCY_BUCKETS: usize = 16;

pub(super) fn dependency_order<T>(
    entries: impl IntoIterator<Item = (u32, T)>,
    bucket_count: &mut usize,
) -> impl Iterator<Item = (u32, T)> {
    let mut entries = entries.into_iter().peekable();
    let mut buckets: Vec<Vec<(u32, T)>> = Vec::new();
    if entries.peek().is_some() {
        buckets.resize_with(*bucket_count, Vec::new);
        for (size, entry) in entries.enumerate() {
            // AddDependencies expands at 0x2401d10b. Rehash visits old
            // chains head first and prepends each entry at 0x2400fa91.
            if size == buckets.len() * 3 / 4 {
                let mut grown = Vec::with_capacity(buckets.len() * 2);
                grown.resize_with(buckets.len() * 2, Vec::new);
                let mask = grown.len() - 1;
                for (id, payload) in buckets
                    .into_iter()
                    .flat_map(|chain| chain.into_iter().rev())
                {
                    grown[id as usize & mask].push((id, payload));
                }
                buckets = grown;
            }
            let index = entry.0 as usize & (buckets.len() - 1);
            buckets[index].push(entry);
        }
        *bucket_count = buckets.len();
    }
    buckets
        .into_iter()
        .flat_map(|chain| chain.into_iter().rev())
}

/// CK IDs can be recycled after destruction. Live Rust references use a
/// separate monotonically allocated handle so a stale handle cannot alias a
/// newly registered object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ObjectIds {
    last_handle: u32,
    high_water: u32,
    free: Vec<u32>,
    deletion_bucket_count: usize,
}

impl Default for ObjectIds {
    fn default() -> Self {
        Self {
            last_handle: 0,
            high_water: 0,
            free: Vec::new(),
            deletion_bucket_count: INITIAL_DEPENDENCY_BUCKETS,
        }
    }
}

impl ObjectIds {
    pub(super) fn register(&mut self) -> Result<(u32, u32)> {
        let handle = self
            .last_handle
            .checked_add(1)
            .ok_or_else(|| Error("context identity overflow".into()))?;
        let ck_id = self.register_ck_id()?;
        self.last_handle = handle;
        Ok((handle, ck_id))
    }

    // CKObjectManager::RegisterObject (CK2.dll 0x2400ed49).
    pub(super) fn register_ck_id(&mut self) -> Result<u32> {
        if let Some(id) = self.free.pop() {
            return Ok(id);
        }
        self.high_water = self
            .high_water
            .checked_add(1)
            .ok_or_else(|| Error("CK object identity overflow".into()))?;
        Ok(self.high_water)
    }

    pub(super) fn initialize_player_renderer(&mut self) -> Result<()> {
        if self.high_water != 0 {
            return Err(Error(
                "player renderer must be initialized before loading objects".into(),
            ));
        }
        // RCKRenderManager creates Default Mat, 2DRootFore and 2DRootBack
        // (CK2_3D.dll 0x1007270c, 0x10072740, 0x100727dc). The player creates
        // the render context (0x10073818), which constructs CKRenderedScene
        // with a 3D root and background material (0x1006f913, 0x1006f94d).
        for _ in 0..6 {
            self.register_ck_id()?;
        }
        Ok(())
    }

    pub(super) fn release_batch(&mut self, entries: impl Iterator<Item = (u32, bool)>) {
        // Clear retains the buckets. FinishDestroyObjects walks them in
        // order and UnRegisterObject checks CK_OBJECT_FREEID at 0x2400ee43.
        self.free.extend(
            dependency_order(entries, &mut self.deletion_bucket_count)
                .filter_map(|(id, recycle)| recycle.then_some(id)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reusable_ck_ids_are_popped_in_reverse_destruction_order() {
        let mut ids = ObjectIds::default();
        assert_eq!(ids.register().unwrap(), (1, 1));
        assert_eq!(ids.register().unwrap(), (2, 2));
        assert_eq!(ids.register().unwrap(), (3, 3));
        ids.release_batch([(2, true), (3, false), (1, true)].into_iter());
        assert_eq!(ids.register().unwrap(), (4, 2));
        assert_eq!(ids.register().unwrap(), (5, 1));
        assert_eq!(ids.register().unwrap(), (6, 4));
    }

    #[test]
    fn deletion_hash_reverses_existing_chains_on_growth_and_keeps_capacity() {
        let mut ids = ObjectIds::default();
        ids.release_batch([1, 33, 17].into_iter().chain(2..=11).map(|id| (id, true)));
        assert_eq!(ids.deletion_bucket_count, 32);
        assert_eq!(&ids.free[..2], &[1, 33]);
        assert_eq!(ids.register().unwrap().1, 17);

        ids.release_batch([(16, true), (32, true)].into_iter());
        assert_eq!(ids.register().unwrap().1, 16);
        assert_eq!(ids.register().unwrap().1, 32);
    }
}
