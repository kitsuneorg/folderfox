//! Bounded priority task scheduler with separate local/remote budgets and
//! generation-based cancellation (`FEN-013.2`).
//!
//! Guarantees:
//! - Priority ordering: `Visible > Interactive > Prefetch > Background`.
//! - Separate concurrency slots for `LocalIo`, `RemoteIo` (SMB/Cloud), and `Cpu`,
//!   so a stalled network share never blocks local folder listing.
//! - Bounded queue capacity: drops stale `Prefetch` tasks on saturation, never
//!   silently drops user-initiated `Visible` / `Interactive` work.
//! - Generation invalidation cleanly discards obsolete navigation tasks.

use std::collections::{HashMap, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Priority {
    Background = 0,
    Prefetch = 1,
    Interactive = 2,
    Visible = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lane {
    LocalIo,
    RemoteIo,
    Cpu,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskSpec {
    pub id: u64,
    pub owner: u64,
    pub generation: u64,
    pub lane: Lane,
    pub priority: Priority,
    /// Optional deduplication key for coalescing identical pending requests.
    pub coalesce_key: Option<String>,
}

#[derive(Clone, Copy, Debug)]
pub struct LaneBudgets {
    pub local_io: usize,
    pub remote_io: usize,
    pub cpu: usize,
    pub max_pending_per_lane: usize,
}

impl Default for LaneBudgets {
    fn default() -> Self {
        Self {
            local_io: 4,
            remote_io: 2,
            cpu: 4,
            max_pending_per_lane: 256,
        }
    }
}

pub struct BoundedScheduler {
    budgets: LaneBudgets,
    pending: HashMap<Lane, VecDeque<TaskSpec>>,
    in_flight: HashMap<Lane, usize>,
    owner_generations: HashMap<u64, u64>,
    dropped_prefetch: u64,
    coalesced: u64,
}

impl BoundedScheduler {
    pub fn new(budgets: LaneBudgets) -> Self {
        let mut pending = HashMap::new();
        let mut in_flight = HashMap::new();
        for lane in [Lane::LocalIo, Lane::RemoteIo, Lane::Cpu] {
            pending.insert(lane, VecDeque::new());
            in_flight.insert(lane, 0);
        }
        Self {
            budgets,
            pending,
            in_flight,
            owner_generations: HashMap::new(),
            dropped_prefetch: 0,
            coalesced: 0,
        }
    }

    /// Advances `owner`'s generation and drops all pending tasks from older generations.
    pub fn set_generation(&mut self, owner: u64, generation: u64) {
        self.owner_generations.insert(owner, generation);
        for q in self.pending.values_mut() {
            q.retain(|t| t.owner != owner || t.generation >= generation);
        }
    }

    /// Enqueues `task`, coalescing duplicates and enforcing per-lane caps.
    /// Returns `true` if queued (or coalesced), `false` if rejected (only possible for
    /// stale generation or saturated `Prefetch`/`Background` queue).
    pub fn enqueue(&mut self, task: TaskSpec) -> bool {
        if let Some(&cur) = self.owner_generations.get(&task.owner)
            && task.generation < cur
        {
            return false;
        }
        let q = self.pending.get_mut(&task.lane).unwrap();
        if let Some(key) = &task.coalesce_key
            && let Some(existing) = q.iter_mut().find(|t| t.coalesce_key.as_deref() == Some(key.as_str()))
        {
            if task.priority > existing.priority {
                existing.priority = task.priority;
            }
            existing.generation = existing.generation.max(task.generation);
            self.coalesced += 1;
            return true;
        }
        if q.len() >= self.budgets.max_pending_per_lane {
            // Try to evict the oldest low-priority task first.
            if let Some(pos) = q.iter().position(|t| t.priority <= Priority::Prefetch) {
                q.remove(pos);
                self.dropped_prefetch += 1;
            } else if task.priority <= Priority::Prefetch {
                self.dropped_prefetch += 1;
                return false;
            }
        }
        q.push_back(task);
        true
    }

    fn lane_limit(&self, lane: Lane) -> usize {
        match lane {
            Lane::LocalIo => self.budgets.local_io.max(1),
            Lane::RemoteIo => self.budgets.remote_io.max(1),
            Lane::Cpu => self.budgets.cpu.max(1),
        }
    }

    /// Pops the highest-priority task for `lane` if concurrency budget allows.
    pub fn pop_next(&mut self, lane: Lane) -> Option<TaskSpec> {
        let active = *self.in_flight.get(&lane).unwrap_or(&0);
        if active >= self.lane_limit(lane) {
            return None;
        }
        let q = self.pending.get_mut(&lane)?;
        let best_idx = q
            .iter()
            .enumerate()
            .max_by_key(|(idx, t)| (t.priority, std::cmp::Reverse(*idx)))
            .map(|(idx, _)| idx)?;
        let task = q.remove(best_idx)?;
        *self.in_flight.get_mut(&lane).unwrap() = active + 1;
        Some(task)
    }

    /// Marks one in-flight task in `lane` as finished.
    pub fn complete(&mut self, lane: Lane) {
        if let Some(c) = self.in_flight.get_mut(&lane) {
            *c = c.saturating_sub(1);
        }
    }

    /// Returns `true` if a completed result is still valid for its owner's generation.
    pub fn is_fresh(&self, owner: u64, generation: u64) -> bool {
        self.owner_generations.get(&owner).is_none_or(|&cur| generation >= cur)
    }

    pub fn dropped_prefetch(&self) -> u64 {
        self.dropped_prefetch
    }

    pub fn coalesced(&self) -> u64 {
        self.coalesced
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_saturation_never_blocks_local_visible_work() {
        let mut s = BoundedScheduler::new(LaneBudgets {
            local_io: 2,
            remote_io: 1,
            cpu: 2,
            max_pending_per_lane: 4,
        });
        assert!(s.enqueue(TaskSpec {
            id: 1,
            owner: 1,
            generation: 1,
            lane: Lane::RemoteIo,
            priority: Priority::Visible,
            coalesce_key: None,
        }));
        assert!(s.enqueue(TaskSpec {
            id: 2,
            owner: 1,
            generation: 1,
            lane: Lane::RemoteIo,
            priority: Priority::Visible,
            coalesce_key: None,
        }));
        assert!(s.enqueue(TaskSpec {
            id: 3,
            owner: 2,
            generation: 1,
            lane: Lane::LocalIo,
            priority: Priority::Visible,
            coalesce_key: None,
        }));

        // Remote lane saturates at 1, but LocalIo still pops immediately.
        assert_eq!(s.pop_next(Lane::RemoteIo).unwrap().id, 1);
        assert!(s.pop_next(Lane::RemoteIo).is_none());
        assert_eq!(s.pop_next(Lane::LocalIo).unwrap().id, 3);
    }

    #[test]
    fn priority_generation_and_coalescing_work() {
        let mut s = BoundedScheduler::new(LaneBudgets::default());
        s.enqueue(TaskSpec {
            id: 1,
            owner: 10,
            generation: 1,
            lane: Lane::Cpu,
            priority: Priority::Prefetch,
            coalesce_key: Some("thumb:a".into()),
        });
        // Coalesce upgrades priority to Visible.
        s.enqueue(TaskSpec {
            id: 2,
            owner: 10,
            generation: 1,
            lane: Lane::Cpu,
            priority: Priority::Visible,
            coalesce_key: Some("thumb:a".into()),
        });
        assert_eq!(s.coalesced(), 1);
        assert_eq!(s.pop_next(Lane::Cpu).unwrap().priority, Priority::Visible);

        // Stale generation tasks are purged.
        s.enqueue(TaskSpec {
            id: 3,
            owner: 10,
            generation: 1,
            lane: Lane::LocalIo,
            priority: Priority::Interactive,
            coalesce_key: None,
        });
        s.set_generation(10, 2);
        assert!(s.pop_next(Lane::LocalIo).is_none());
        assert!(!s.is_fresh(10, 1));
        assert!(s.is_fresh(10, 2));
    }
}
