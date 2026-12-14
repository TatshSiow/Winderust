//! In-memory identity, compaction and replay rules for the recovery watchdog.

use std::{
    collections::HashMap,
    mem::{discriminant, Discriminant},
};

use super::{ProcessValue, RecoveryEntry};

// Journal keys group transitions. Replay still verifies the live target and its path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum RecoveryKey<'a> {
    Process {
        process_id: u32,
        creation_time: u64,
        property: Discriminant<ProcessValue>,
    },
    ThreadPriority {
        process_id: u32,
        process_creation_time: u64,
        thread_id: u32,
        thread_creation_time: u64,
    },
    ThreadSuspension {
        process_id: u32,
        process_creation_time: u64,
        thread_id: u32,
        thread_creation_time: u64,
    },
    PowerPlan,
    SuspendedJob(&'a str),
}

impl RecoveryEntry {
    pub(super) fn key(&self) -> RecoveryKey<'_> {
        match self {
            Self::Process {
                identity, expected, ..
            } => RecoveryKey::Process {
                process_id: identity.id,
                creation_time: identity.creation_time,
                property: discriminant(expected),
            },
            Self::ThreadPriority {
                process,
                thread_id,
                thread_creation_time,
                ..
            } => RecoveryKey::ThreadPriority {
                process_id: process.id,
                process_creation_time: process.creation_time,
                thread_id: *thread_id,
                thread_creation_time: *thread_creation_time,
            },
            Self::ThreadSuspension {
                process,
                thread_id,
                thread_creation_time,
                ..
            } => RecoveryKey::ThreadSuspension {
                process_id: process.id,
                process_creation_time: process.creation_time,
                thread_id: *thread_id,
                thread_creation_time: *thread_creation_time,
            },
            Self::PowerPlan { .. } => RecoveryKey::PowerPlan,
            Self::SuspendedJob { name, .. } => RecoveryKey::SuspendedJob(name),
        }
    }
}

// Pending intents may or may not have executed. Keep their edges and the committed
// boundary intact so recovery can recognize either outcome without losing a baseline.
pub(super) fn append_pending_intents(
    entries: &mut Vec<RecoveryEntry>,
    pending: Vec<(u64, RecoveryEntry)>,
) -> usize {
    let committed_len = entries.len();
    entries.extend(pending.into_iter().map(|(_, entry)| entry));
    committed_len
}

// The ID narrows the search. Only a full recovery key match authorizes compaction or removal.
impl RecoveryKey<'_> {
    fn bucket(self) -> u32 {
        match self {
            Self::Process { process_id, .. } => process_id,
            Self::ThreadPriority { thread_id, .. } | Self::ThreadSuspension { thread_id, .. } => {
                thread_id
            }
            Self::PowerPlan | Self::SuspendedJob(_) => 0,
        }
    }
}

#[derive(Default)]
#[cfg_attr(test, derive(Clone))]
pub(super) struct CommittedJournal {
    groups: HashMap<u32, Vec<(u64, RecoveryEntry)>>,
    sequence: u64,
}

impl CommittedJournal {
    pub(super) fn commit(&mut self, entry: RecoveryEntry) {
        let bucket = entry.key().bucket();
        let entries = self
            .groups
            .entry(bucket)
            .or_insert_with(|| Vec::with_capacity(1));
        self.sequence += 1;
        compact_or_push(entries, self.sequence, entry);
        if entries.is_empty() {
            self.groups.remove(&bucket);
        }
    }

    pub(super) fn contains(&self, key: RecoveryKey<'_>) -> bool {
        self.groups
            .get(&key.bucket())
            .is_some_and(|entries| entries.iter().any(|(_, entry)| entry.key() == key))
    }

    pub(super) fn forget(&mut self, key: RecoveryKey<'_>) {
        let bucket = key.bucket();
        if let Some(entries) = self.groups.get_mut(&bucket) {
            entries.retain(|(_, entry)| entry.key() != key);
            if entries.is_empty() {
                self.groups.remove(&bucket);
            }
        }
    }

    pub(super) fn into_entries(self) -> Vec<RecoveryEntry> {
        // Compaction retains the first commit's position. Restore global order before appending pending intents.
        let mut entries: Vec<_> = self.groups.into_values().flatten().collect();
        entries.sort_unstable_by_key(|(sequence, _)| *sequence);
        entries.into_iter().map(|(_, entry)| entry).collect()
    }
}

fn compact_or_push(entries: &mut Vec<(u64, RecoveryEntry)>, sequence: u64, entry: RecoveryEntry) {
    let key = entry.key();
    if let Some(index) = entries
        .iter()
        .rposition(|(_, previous)| previous.key() == key)
    {
        let mut compacted = true;
        let remove = match (&mut entries[index].1, &entry) {
            (
                RecoveryEntry::Process {
                    original: baseline,
                    expected: prior,
                    ..
                },
                RecoveryEntry::Process {
                    original, expected, ..
                },
            ) if prior == original => {
                *prior = expected.clone();
                baseline == prior
            }
            (
                RecoveryEntry::ThreadPriority {
                    original: baseline,
                    expected: prior,
                    ..
                },
                RecoveryEntry::ThreadPriority {
                    original, expected, ..
                },
            ) if prior == original => {
                *prior = *expected;
                baseline == prior
            }
            (RecoveryEntry::ThreadSuspension { .. }, RecoveryEntry::ThreadSuspension { .. }) => {
                return
            }
            (
                RecoveryEntry::PowerPlan {
                    original_guid: baseline,
                    expected_guid: prior,
                },
                RecoveryEntry::PowerPlan {
                    original_guid,
                    expected_guid,
                },
            ) if prior.eq_ignore_ascii_case(original_guid) => {
                *prior = expected_guid.clone();
                baseline.eq_ignore_ascii_case(prior)
            }
            (RecoveryEntry::SuspendedJob { .. }, RecoveryEntry::SuspendedJob { .. }) => return,
            _ => {
                compacted = false;
                false
            }
        };
        if compacted {
            if remove {
                entries.remove(index);
            }
            return;
        }
    }
    entries.push((sequence, entry));
}

pub(super) fn unwind_process_value(
    key: RecoveryKey<'_>,
    current: &ProcessValue,
    entries: &[RecoveryEntry],
    committed_len: usize,
) -> ProcessValue {
    let mut desired = current.clone();
    for (index, entry) in entries
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, entry)| entry.key() == key)
    {
        if let RecoveryEntry::Process {
            original, expected, ..
        } = entry
        {
            if *expected == desired {
                desired = original.clone();
            } else if index < committed_len || *original != desired {
                break;
            }
        }
    }
    desired
}

pub(super) fn unwind_thread_priority(
    key: RecoveryKey<'_>,
    current: i32,
    entries: &[RecoveryEntry],
    committed_len: usize,
) -> i32 {
    let mut desired = current;
    for (index, entry) in entries
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, entry)| entry.key() == key)
    {
        if let RecoveryEntry::ThreadPriority {
            original, expected, ..
        } = entry
        {
            if *expected == desired {
                desired = *original;
            } else if index < committed_len || *original != desired {
                break;
            }
        }
    }
    desired
}

pub(super) fn unwind_power_plan_guid(
    current: &str,
    entries: &[RecoveryEntry],
    committed_len: usize,
) -> String {
    let mut desired = current.to_owned();
    for (index, entry) in entries.iter().enumerate().rev() {
        if let RecoveryEntry::PowerPlan {
            original_guid,
            expected_guid,
        } = entry
        {
            if expected_guid.eq_ignore_ascii_case(&desired) {
                desired = original_guid.clone();
            } else if index < committed_len || !original_guid.eq_ignore_ascii_case(&desired) {
                break;
            }
        }
    }
    desired
}
