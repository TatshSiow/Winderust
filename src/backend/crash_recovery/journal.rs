//! In-memory identity, compaction and replay rules shared by the client and watchdog.

use std::mem::{discriminant, Discriminant};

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

pub(super) fn compact_or_push(entries: &mut Vec<RecoveryEntry>, entry: RecoveryEntry) {
    let key = entry.key();
    if let Some(index) = entries.iter().rposition(|previous| previous.key() == key) {
        let mut compacted = true;
        let remove = match (&mut entries[index], &entry) {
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
    entries.push(entry);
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
