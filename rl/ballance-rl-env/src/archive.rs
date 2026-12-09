//! Pure-physics Go-Explore Archive with bounded Pareto checkpoints and
//! lightweight persistent action history for instant frame-0-to-finish `.tas` reconstruction.
use crate::reference::Cp;
use std::collections::HashMap;

/// Pure-physics state-space cell key (100% independent of any human reference trajectory).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CellKey {
    pub vx: i16,
    pub vy: i16,
    pub vz: i16,
    pub speed_bin: u8,
    pub ball_kind: u8,
    pub pickup_count: u8,
    pub sector: u8,
}

impl CellKey {
    #[inline]
    pub fn from_state(
        pos: [f32; 3],
        vel: [f32; 3],
        ball_kind: u8,
        pickup_count: u8,
        sector: i32,
    ) -> Self {
        let speed = (vel[0] * vel[0] + vel[1] * vel[1] + vel[2] * vel[2]).sqrt();
        let speed_bin = if speed < 6.0 {
            0
        } else if speed < 14.0 {
            1
        } else {
            2
        };
        Self {
            vx: (pos[0] / 8.0).floor().clamp(-30000.0, 30000.0) as i16,
            vy: (pos[1] / 5.0).floor().clamp(-30000.0, 30000.0) as i16,
            vz: (pos[2] / 8.0).floor().clamp(-30000.0, 30000.0) as i16,
            speed_bin,
            ball_kind: ball_kind.min(3),
            pickup_count: pickup_count.min(31),
            sector: sector.clamp(0, 15) as u8,
        }
    }
}

/// Lightweight persistent node in the action history tree (~1-4 KB per node).
/// Never evicted during a run, so ANY finished descendant can always reconstruct
/// its exact 264 Hz `.tas` from frame 0.
#[derive(Clone)]
pub struct HistoryNode {
    pub parent: Option<u32>,
    /// Exact DirectInput key bitmasks executed on each 264 Hz frame from `parent` to this state.
    pub delta_keys: Vec<u32>,
}

/// Metadata + physical `SimulationCheckpoint` for an active Go-Explore Archive entry.
pub struct ArchiveEntry {
    pub id: u32,
    pub history_id: u32,
    pub cell: CellKey,
    /// Exact honest score pace = `score + 200 * lives - sr_ms / 500.0`.
    pub score_pace: f32,
    pub sr_ms: f32,
    pub active_frames: u32,
    pub score: i32,
    pub lives: i32,
    pub sector: i32,
    pub collected_mask: u32,
    pub prev_action: u8,
    pub cam_ref_id: Option<u32>,
    pub cam_right: [f32; 2],
    pub cam_fwd: [f32; 2],
    pub pos: [f32; 3],
    pub visits: u32,
    /// External priority updated by GPU Learner (e.g. Critic Ensemble uncertainty / high upper-quantile V).
    pub priority: f32,
    /// Protected entries (e.g. start anchor 0, global sector elites) are never evicted.
    pub protected: bool,
    pub checkpoint: Cp,
}

#[derive(Default)]
struct CellSlots {
    /// Slot 0: best High-Score pace (`max score_pace`).
    best_pace: Option<usize>,
    /// Slot 1: fastest arrival (`min sr_ms`) if distinct from Slot 0.
    fastest: Option<usize>,
    cell_visits: u32,
}

pub struct PhysicsArchive {
    max_entries: usize,
    /// Dense pool of live `ArchiveEntry`s (Option allows O(1) slot reuse on eviction).
    entries: Vec<Option<ArchiveEntry>>,
    free_slots: Vec<usize>,
    live_indices: Vec<usize>,
    /// Pure-physics progress strata `(sector, pickup_count) -> live slot indices` so no early
    /// region can ever monopolize Archive capacity or starve late-game sectors!
    strata: HashMap<(u8, u8), Vec<usize>>,
    strata_keys: Vec<(u8, u8)>,
    cells: HashMap<CellKey, CellSlots>,
    history: Vec<HistoryNode>,
    /// Startup prefix frames `[0..counter_active_frame]` shared by all reconstructed movies.
    #[allow(dead_code)]
    pub startup_keys: Vec<u32>,
    #[allow(dead_code)]
    pub delta_ms: f32,
    pub start_entry_slot: Option<usize>,
    pub total_insertions: u64,
    pub total_improvements: u64,
    pub total_evictions: u64,
}

impl PhysicsArchive {
    pub fn new(max_entries: usize, delta_ms: f32, startup_keys: Vec<u32>) -> Self {
        let mut history = Vec::with_capacity(65_536);
        history.push(HistoryNode {
            parent: None,
            delta_keys: startup_keys.clone(),
        });
        Self {
            max_entries: max_entries.max(64),
            entries: Vec::with_capacity(max_entries.min(16_384)),
            free_slots: Vec::new(),
            live_indices: Vec::with_capacity(max_entries.min(16_384)),
            strata: HashMap::with_capacity(128),
            strata_keys: Vec::with_capacity(128),
            cells: HashMap::with_capacity(max_entries.min(16_384)),
            history,
            startup_keys,
            delta_ms,
            start_entry_slot: None,
            total_insertions: 0,
            total_improvements: 0,
            total_evictions: 0,
        }
    }

    #[inline]
    pub fn num_live_entries(&self) -> usize {
        self.live_indices.len()
    }

    #[inline]
    pub fn num_cells(&self) -> usize {
        self.cells.len()
    }

    #[inline]
    pub fn get(&self, slot: usize) -> Option<&ArchiveEntry> {
        self.entries.get(slot).and_then(|o| o.as_ref())
    }

    #[inline]
    pub fn record_visit(&mut self, slot: usize) {
        if let Some(Some(e)) = self.entries.get_mut(slot) {
            e.visits = e.visits.saturating_add(1);
            if let Some(c) = self.cells.get_mut(&e.cell) {
                c.cell_visits = c.cell_visits.saturating_add(1);
            }
        }
    }

    pub fn update_priorities(&mut self, slots: &[usize], priorities: &[f32]) {
        for (&slot, &prio) in slots.iter().zip(priorities.iter()) {
            if let Some(Some(e)) = self.entries.get_mut(slot)
                && prio.is_finite()
            {
                e.priority = prio.clamp(0.01, 100.0);
            }
        }
    }

    /// Reconstruct the complete 264 Hz DirectInput key stream from frame 0
    /// up to `history_id`, plus optional `tail_keys`.
    pub fn reconstruct_keys(&self, history_id: u32, tail_keys: &[u32]) -> Vec<u32> {
        let mut chain = Vec::new();
        let mut cur = Some(history_id);
        let mut total_len = tail_keys.len();
        while let Some(hid) = cur {
            let node = &self.history[hid as usize];
            total_len += node.delta_keys.len();
            chain.push(hid);
            cur = node.parent;
        }
        let mut out = Vec::with_capacity(total_len);
        for &hid in chain.iter().rev() {
            out.extend_from_slice(&self.history[hid as usize].delta_keys);
        }
        out.extend_from_slice(tail_keys);
        out
    }

    /// Register the initial gameplay start state (Entry 0) corresponding to `history[0]`.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_start_entry(
        &mut self,
        cell: CellKey,
        score_pace: f32,
        sr_ms: f32,
        active_frames: u32,
        score: i32,
        lives: i32,
        sector: i32,
        collected_mask: u32,
        prev_action: u8,
        cam_ref_id: Option<u32>,
        cam_right: [f32; 2],
        cam_fwd: [f32; 2],
        pos: [f32; 3],
        checkpoint: Cp,
    ) -> usize {
        let slot = self.alloc_slot(ArchiveEntry {
            id: 0,
            history_id: 0,
            cell,
            score_pace,
            sr_ms,
            active_frames,
            score,
            lives,
            sector,
            collected_mask,
            prev_action,
            cam_ref_id,
            cam_right,
            cam_fwd,
            pos,
            visits: 0,
            priority: 1.0,
            protected: true,
            checkpoint,
        });
        let c = self.cells.entry(cell).or_default();
        c.best_pace = Some(slot);
        self.start_entry_slot = Some(slot);
        self.total_insertions += 1;
        slot
    }

    /// Check whether a candidate state improves its physics cell's Pareto frontier
    /// (BEFORE paying the ~0.64 MB checkpoint clone cost!).
    #[inline]
    pub fn should_admit(&self, cell: CellKey, score_pace: f32, sr_ms: f32) -> bool {
        let Some(slots) = self.cells.get(&cell) else {
            return true;
        };
        let beats_pace = match slots.best_pace.and_then(|s| self.get(s)) {
            None => true,
            Some(cur) => score_pace > cur.score_pace + 0.005, // > ~0.66 frames better
        };
        if beats_pace {
            return true;
        }
        let beats_fast = match slots.fastest.and_then(|s| self.get(s)) {
            None => match slots.best_pace.and_then(|s| self.get(s)) {
                None => true,
                Some(cur) => sr_ms + 4.0 < cur.sr_ms, // strictly faster than best-pace by > 1 frame
            },
            Some(cur) => sr_ms + 4.0 < cur.sr_ms,
        };
        beats_fast
    }

    /// Insert or Pareto-upgrade a candidate state into the Archive.
    /// Returns `Some(slot)` if admitted (new cell or Pareto improvement), `None` otherwise.
    #[allow(clippy::too_many_arguments)]
    pub fn try_insert(
        &mut self,
        parent_history_id: u32,
        delta_keys: Vec<u32>,
        cell: CellKey,
        score_pace: f32,
        sr_ms: f32,
        active_frames: u32,
        score: i32,
        lives: i32,
        sector: i32,
        collected_mask: u32,
        prev_action: u8,
        cam_ref_id: Option<u32>,
        cam_right: [f32; 2],
        cam_fwd: [f32; 2],
        pos: [f32; 3],
        protected: bool,
        checkpoint: Cp,
    ) -> Option<usize> {
        if !protected && !self.should_admit(cell, score_pace, sr_ms) {
            return None;
        }

        let is_new_cell = !self.cells.contains_key(&cell);
        let cur_pace_slot = self.cells.get(&cell).and_then(|c| c.best_pace);
        let cur_fast_slot = self.cells.get(&cell).and_then(|c| c.fastest);

        let beats_pace = match cur_pace_slot.and_then(|s| self.get(s)) {
            None => true,
            Some(cur) => score_pace > cur.score_pace + 0.005,
        };
        let beats_fast = match cur_fast_slot.and_then(|s| self.get(s)) {
            None => match cur_pace_slot.and_then(|s| self.get(s)) {
                None => false,
                Some(cur) => sr_ms + 4.0 < cur.sr_ms,
            },
            Some(cur) => sr_ms + 4.0 < cur.sr_ms,
        };

        if !is_new_cell && !beats_pace && !beats_fast && !protected {
            return None;
        }

        // Push lightweight history node
        let history_id = self.history.len() as u32;
        self.history.push(HistoryNode {
            parent: Some(parent_history_id),
            delta_keys,
        });

        let entry_id = self.total_insertions as u32 + 1;
        let new_entry = ArchiveEntry {
            id: entry_id,
            history_id,
            cell,
            score_pace,
            sr_ms,
            active_frames,
            score,
            lives,
            sector,
            collected_mask,
            prev_action,
            cam_ref_id,
            cam_right,
            cam_fwd,
            pos,
            visits: 0,
            priority: 1.5, // slight optimism boost for newly discovered frontier states
            protected,
            checkpoint,
        };

        // Decide which cell slot to replace (or allocate new)
        let replace_slot = if beats_pace {
            cur_pace_slot
        } else if beats_fast {
            cur_fast_slot
        } else {
            cur_pace_slot
        };

        let assigned_slot = if let Some(old_slot) = replace_slot {
            // Never overwrite a protected start anchor in-place; if old is protected, use fastest slot
            let old_protected = self.get(old_slot).is_some_and(|e| e.protected);
            if old_protected && !protected {
                if let Some(fslot) = cur_fast_slot
                    && !self.get(fslot).is_some_and(|e| e.protected)
                {
                    self.entries[fslot] = Some(new_entry);
                    fslot
                } else {
                    self.ensure_capacity();
                    let s = self.alloc_slot(new_entry);
                    self.cells.entry(cell).or_default().fastest = Some(s);
                    s
                }
            } else {
                self.entries[old_slot] = Some(new_entry);
                old_slot
            }
        } else {
            self.ensure_capacity();
            self.alloc_slot(new_entry)
        };

        let c = self.cells.entry(cell).or_default();
        if beats_pace || c.best_pace.is_none() {
            c.best_pace = Some(assigned_slot);
        } else if beats_fast {
            c.fastest = Some(assigned_slot);
        }

        if is_new_cell {
            self.total_insertions += 1;
        } else {
            self.total_improvements += 1;
        }
        Some(assigned_slot)
    }

    fn alloc_slot(&mut self, entry: ArchiveEntry) -> usize {
        let skey = (entry.cell.sector, entry.cell.pickup_count);
        let slot = if let Some(slot) = self.free_slots.pop() {
            self.entries[slot] = Some(entry);
            self.live_indices.push(slot);
            slot
        } else {
            let slot = self.entries.len();
            self.entries.push(Some(entry));
            self.live_indices.push(slot);
            slot
        };
        let list = self.strata.entry(skey).or_insert_with(|| {
            self.strata_keys.push(skey);
            Vec::new()
        });
        list.push(slot);
        slot
    }

    /// Enforce hard RAM cap by water-filling eviction: ALWAYS evict from the MOST OVERCROWDED
    /// `(sector, pickup_count)` stratum so early-game exploration can NEVER evict late-game sectors!
    fn ensure_capacity(&mut self) {
        if self.live_indices.len() < self.max_entries {
            return;
        }
        // Find the most overcrowded stratum (ignoring tiny strata with <= 8 entries)
        let mut target_skey: Option<(u8, u8)> = None;
        let mut max_len = 0usize;
        for (&skey, list) in &self.strata {
            if list.len() > max_len {
                max_len = list.len();
                target_skey = Some(skey);
            }
        }
        let Some(skey) = target_skey else {
            return;
        };
        let Some(list) = self.strata.get(&skey) else {
            return;
        };
        let m = list.len();
        if m == 0 {
            return;
        }

        // Tournament of 32 candidates INSIDE the most overcrowded stratum
        let mut worst_slot: Option<usize> = None;
        let mut worst_list_pos = 0usize;
        let mut worst_utility = f32::INFINITY;
        let seed_step = (self.total_evictions as usize * 2654435761usize) ^ 0x9E37_79B9;
        for k in 0..32usize.min(m) {
            let lpos = (seed_step.wrapping_add(k * 7919)) % m;
            let slot = list[lpos];
            let Some(e) = self.get(slot) else {
                continue;
            };
            if e.protected {
                continue;
            }
            let utility = e.score_pace * 0.01 + e.priority - (1.0 + e.visits as f32).ln() * 1.5;
            if utility < worst_utility {
                worst_utility = utility;
                worst_slot = Some(slot);
                worst_list_pos = lpos;
            }
        }
        if let Some(slot) = worst_slot {
            if let Some(list_mut) = self.strata.get_mut(&skey) {
                list_mut.swap_remove(worst_list_pos);
                if list_mut.is_empty() {
                    self.strata.remove(&skey);
                    self.strata_keys.retain(|&k| k != skey);
                }
            }
            if let Some(pos) = self.live_indices.iter().position(|&s| s == slot) {
                self.live_indices.swap_remove(pos);
            }
            if let Some(removed) = self.entries[slot].take() {
                if let Some(c) = self.cells.get_mut(&removed.cell) {
                    if c.best_pace == Some(slot) {
                        c.best_pace = c.fastest.take();
                    } else if c.fastest == Some(slot) {
                        c.fastest = None;
                    }
                    if c.best_pace.is_none() && c.fastest.is_none() {
                        self.cells.remove(&removed.cell);
                    }
                }
                self.free_slots.push(slot);
                self.total_evictions += 1;
            }
        }
    }

    /// Stratified Go-Explore sampling:
    /// - `start_prob`: true level start (slot 0) for end-to-end grounding;
    /// - remaining: pick uniformly across ALL active `(sector, pickup_count)` progress strata FIRST,
    ///   then run a frontier novelty + Critic-priority tournament inside that stratum!
    pub fn sample_slots(&self, count: usize, start_prob: f32, rng_seed: u64) -> Vec<usize> {
        let mut out = Vec::with_capacity(count);
        let start_slot = self.start_entry_slot.unwrap_or(0);
        let num_strata = self.strata_keys.len();
        if num_strata == 0 || self.live_indices.is_empty() {
            out.resize(count, start_slot);
            return out;
        }
        let mut x = rng_seed.max(1) ^ 0x9E37_79B9_7F4A_7C15;
        let mut next_u64 = || -> u64 {
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            x = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
            x
        };

        for _ in 0..count {
            let r = (next_u64() as f64) / (u64::MAX as f64);
            if r < f64::from(start_prob) {
                out.push(start_slot);
                continue;
            }
            let skey = self.strata_keys[(next_u64() as usize) % num_strata];
            let Some(list) = self.strata.get(&skey) else {
                out.push(start_slot);
                continue;
            };
            let m = list.len();
            if m == 0 {
                out.push(start_slot);
                continue;
            }
            let mut best_slot = list[(next_u64() as usize) % m];
            let mut best_w = f32::NEG_INFINITY;
            for _ in 0..6usize.min(m) {
                let slot = list[(next_u64() as usize) % m];
                if let Some(e) = self.get(slot) {
                    let cell_visits = self
                        .cells
                        .get(&e.cell)
                        .map_or(e.visits, |c| c.cell_visits);
                    let novelty = 1.0 / (1.0 + cell_visits as f32).sqrt();
                    let jitter = ((next_u64() & 0xffff) as f32) / 65536.0 * 0.25;
                    let w = e.priority * (0.4 + 1.6 * novelty) + jitter;
                    if w > best_w {
                        best_w = w;
                        best_slot = slot;
                    }
                }
            }
            out.push(best_slot);
        }
        out
    }
}
