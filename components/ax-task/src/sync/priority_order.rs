//! Ordering core for priority wait queues.

use alloc::vec::Vec;

use crate::sched::{FairMode, SchedulePolicy};

/// Insertion-ordered waiter storage with priority-aware removal.
pub struct OrderedWaiters<W> {
    entries: Vec<Entry<W>>,
    next_sequence: u64,
}

struct Entry<W> {
    waiter: W,
    sequence: u64,
}

impl<W> OrderedWaiters<W> {
    /// Creates an empty waiter list.
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            next_sequence: 0,
        }
    }

    /// Appends a waiter and returns its stable selection sequence.
    pub fn push(&mut self, waiter: W) -> u64 {
        let sequence = self.next_sequence;
        self.next_sequence = self
            .next_sequence
            .checked_add(1)
            .expect("priority waiter sequence space exhausted");
        self.entries.push(Entry { waiter, sequence });
        sequence
    }

    /// Removes one waiter by selection sequence.
    pub fn remove(&mut self, sequence: u64) -> Option<W> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.sequence == sequence)?;
        Some(self.entries.remove(index).waiter)
    }

    /// Returns whether no waiter is queued.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Removes and returns the oldest waiter.
    pub fn pop_oldest(&mut self) -> Option<W> {
        if self.is_empty() {
            return None;
        }
        Some(self.entries.remove(0).waiter)
    }

    /// Removes and returns the highest-priority waiter, preserving FIFO on ties.
    ///
    /// `priority` is evaluated at selection time so a waiter whose scheduling
    /// policy changed while blocked is ordered by its current priority.
    pub fn pop_highest_by<F>(&mut self, mut priority: F) -> Option<W>
    where
        F: FnMut(&W) -> u8,
    {
        let mut best = None;
        for (index, entry) in self.entries.iter().enumerate() {
            let current = priority(&entry.waiter);
            match best {
                None => best = Some((index, current)),
                Some((_, best_priority)) if current > best_priority => {
                    best = Some((index, current));
                }
                Some(_) => {}
            }
        }
        let (index, _) = best?;
        Some(self.entries.remove(index).waiter)
    }
}

impl<W> Default for OrderedWaiters<W> {
    fn default() -> Self {
        Self::new()
    }
}

/// Maps a scheduling policy onto the wake-ordering priority space.
///
/// The space keeps the scheduler's class order: Fair below RT, RT below
/// Deadline, and the runtime-only kernel stopper highest. Fair nice values and
/// POSIX real-time priorities stay ordered inside their class.
pub fn priority_from_policy(policy: SchedulePolicy) -> u8 {
    const FAIR_LOW: u8 = 0;
    const RT_LOW: u8 = 100;
    const DEADLINE: u8 = 220;
    const KERNEL_STOP: u8 = 230;

    match policy {
        SchedulePolicy::KernelStop => KERNEL_STOP,
        SchedulePolicy::Deadline(_) => DEADLINE,
        SchedulePolicy::Fifo { priority } | SchedulePolicy::RoundRobin { priority, .. } => {
            RT_LOW + priority.get()
        }
        SchedulePolicy::Fair { nice, mode } => match mode {
            FairMode::Idle => FAIR_LOW,
            FairMode::Normal | FairMode::Batch => FAIR_LOW + 1 + (19 - nice.get()) as u8,
        },
    }
}
