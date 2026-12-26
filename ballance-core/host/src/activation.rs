//! Pending owner activations in deterministic dispatch order.
#[derive(Clone, Copy, Debug)]
enum Slot {
    Vacant,
    Deleted,
    Owner { ck_id: u32, handle: u32, delta: i32 },
}

/// CKBehaviorManager's pending XSHashTable, keyed by the recyclable CK ID.
#[derive(Clone, Debug, Default)]
pub struct PendingActivations {
    slots: Vec<Slot>,
    live: usize,
    occupied: usize,
}

impl PendingActivations {
    #[inline]
    pub fn restore_from(&mut self, source: &Self) {
        if self.slots.is_empty() && source.slots.is_empty() {
            self.live = 0;
            self.occupied = 0;
            return;
        }
        // `occupied == 0` guarantees `live == 0` and every slot is `Slot::Vacant`
        // (no `Slot::Deleted` tombstones left behind by `remove_deleted`).
        if self.occupied == 0 && source.occupied == 0 && self.slots.len() == source.slots.len() {
            debug_assert_eq!(self.live, 0);
            debug_assert_eq!(source.live, 0);
            return;
        }
        self.slots.clone_from(&source.slots);
        self.live = source.live;
        self.occupied = source.occupied;
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    pub fn change(&mut self, ck_id: u32, handle: u32, delta: i32) {
        // CK2.dll 0x2400c362 constructs the 8-slot table. Allocate on first use.
        if self.slots.is_empty() {
            self.slots.resize(8, Slot::Vacant);
        }
        self.insert(ck_id, handle, delta);
        // Insertion precedes the occupancy check (0x2400c9e9). Rehash
        // reinserts the old live slots from low to high (0x2400cb46).
        if self.occupied == self.slots.len() * 3 / 4 {
            let count = self.slots.len() * 2;
            let old = std::mem::replace(&mut self.slots, vec![Slot::Vacant; count]);
            self.live = 0;
            self.occupied = 0;
            for slot in old {
                if let Slot::Owner {
                    ck_id,
                    handle,
                    delta,
                } = slot
                {
                    self.insert(ck_id, handle, delta);
                }
            }
        }
    }

    fn insert(&mut self, ck_id: u32, handle: u32, delta: i32) {
        // The retail probe (0x2400cb9a) wraps at the end of the table.
        let mask = self.slots.len() - 1;
        let mut index = ck_id as usize & mask;
        loop {
            let slot = &mut self.slots[index];
            match slot {
                Slot::Owner {
                    ck_id: key,
                    delta: total,
                    ..
                } if *key == ck_id => {
                    *total += delta;
                    return;
                }
                Slot::Owner { .. } => index = (index + 1) & mask,
                Slot::Vacant | Slot::Deleted => {
                    self.occupied += usize::from(matches!(slot, Slot::Vacant));
                    self.live += 1;
                    *slot = Slot::Owner {
                        ck_id,
                        handle,
                        delta,
                    };
                    return;
                }
            }
        }
    }

    pub fn remove_deleted(&mut self, destroyed: &std::collections::BTreeSet<u32>) {
        // SequenceDeleted marks slots deleted without moving other entries
        // (0x2400ca29). Keep the probe layout through the next dispatch.
        if self.live != 0 {
            for slot in &mut self.slots {
                if matches!(slot, Slot::Owner { handle, .. } if destroyed.contains(handle)) {
                    *slot = Slot::Deleted;
                    self.live -= 1;
                }
            }
        }
    }

    pub fn drain(&mut self) -> impl Iterator<Item = (u32, i32)> + '_ {
        // ManageObjectsActivity scans live slots, then clears without shrinking.
        let count = if self.live == 0 { 0 } else { self.slots.len() };
        if count != 0 {
            self.live = 0;
            self.occupied = 0;
        }
        self.slots[..count].iter_mut().filter_map(|slot| {
            match std::mem::replace(slot, Slot::Vacant) {
                Slot::Owner { handle, delta, .. } => Some((handle, delta)),
                _ => None,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_rehashes_after_insertion_in_old_slot_order() {
        let mut table = PendingActivations::default();
        for (index, id) in [7, 23, 15, 31, 1, 2].into_iter().enumerate() {
            table.change(id, index as u32 + 100, 1);
        }
        table.change(23, 101, -1);
        assert_eq!(
            table.drain().collect::<Vec<_>>(),
            [(103, 1), (104, 1), (105, 1), (101, 0), (100, 1), (102, 1)],
        );
        table.change(9, 110, -1);
        table.change(2, 111, 1);
        assert_eq!(table.drain().collect::<Vec<_>>(), [(111, 1), (110, -1)]);
    }

    #[test]
    fn activity_removes_destroyed_handles_before_ck_id_reuse() {
        let mut table = PendingActivations::default();
        table.change(7, 17, 1);
        table.change(15, 18, -1);
        table.remove_deleted(&[17].into());
        table.change(7, 19, 1);
        assert_eq!(table.drain().collect::<Vec<_>>(), [(18, -1), (19, 1)]);
    }

    #[test]
    fn restore_from_preserves_tombstone_layout_and_rehash_boundary() {
        // Build a clean 8-slot table (occupied == 0, all Vacant).
        let mut clean = PendingActivations::default();
        clean.change(1, 10, 1);
        assert_eq!(clean.drain().collect::<Vec<_>>(), [(10, 1)]);
        assert_eq!(clean.live, 0);
        assert_eq!(clean.occupied, 0);

        // Build a tombstoned 8-slot table (live == 0, occupied == 1, Slot::Deleted at slot 1).
        let mut tombstoned = clean.clone();
        tombstoned.change(1, 11, 1);
        tombstoned.remove_deleted(&[11].into());
        assert_eq!(tombstoned.live, 0);
        assert_eq!(tombstoned.occupied, 1);

        // Direction 1: restore clean over tombstoned — must clear Slot::Deleted so
        // inserting at slot 1 increments occupied and triggers rehash at the 6th entry.
        let mut restored_clean = tombstoned.clone();
        restored_clean.restore_from(&clean);
        let mut expected_clean = clean.clone();
        for (i, ck) in [1u32, 2, 3, 4, 5, 6].into_iter().enumerate() {
            restored_clean.change(ck, 100 + i as u32, 1);
            expected_clean.change(ck, 100 + i as u32, 1);
        }
        assert_eq!(restored_clean.slots.len(), expected_clean.slots.len());
        assert_eq!(restored_clean.occupied, expected_clean.occupied);
        assert_eq!(
            restored_clean.drain().collect::<Vec<_>>(),
            expected_clean.drain().collect::<Vec<_>>()
        );

        // Direction 2: restore tombstoned over clean — must restore Slot::Deleted so
        // inserting at slot 1 reuses the tombstone without double-counting occupied.
        let mut restored_tomb = clean.clone();
        restored_tomb.restore_from(&tombstoned);
        let mut expected_tomb = tombstoned.clone();
        for (i, ck) in [1u32, 2, 3, 4, 5, 6].into_iter().enumerate() {
            restored_tomb.change(ck, 200 + i as u32, 1);
            expected_tomb.change(ck, 200 + i as u32, 1);
        }
        assert_eq!(restored_tomb.slots.len(), expected_tomb.slots.len());
        assert_eq!(restored_tomb.occupied, expected_tomb.occupied);
        assert_eq!(
            restored_tomb.drain().collect::<Vec<_>>(),
            expected_tomb.drain().collect::<Vec<_>>()
        );
    }
}
