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
}
