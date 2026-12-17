//! Decide placement order and retained claims from the outcomes of one generation.
//! Runtime supplies the time and each verified outcome. This module never issues a claim.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::{Duration, Instant},
    vec::IntoIter,
};

use super::{CpuAllocationMode, CpuAllocationTarget, ZoneAllocationFailure};
use crate::{
    config::normalize_path_slashes,
    cpu_topology::{CpuSelection, CpuTopology},
    process_values::ProcessTargetKey,
    rules::ExecutionFailureTracker,
};

impl CpuAllocationTarget {
    pub(crate) fn key(&self) -> ProcessTargetKey {
        ProcessTargetKey::new(
            self.process_id,
            self.creation_time,
            Path::new(&self.executable_path),
        )
    }

    pub(crate) fn valid_selection(&self, topology: &CpuTopology, adaptive: bool) -> bool {
        match self.mode {
            CpuAllocationMode::SoftCpuSets if !adaptive => {
                self.selection.resolve_processors(topology).is_ok()
            }
            _ => self.selection.resolve_group_zero(topology).is_ok(),
        }
    }
}

#[derive(Default)]
pub(crate) struct ZoneHistory {
    generation: Vec<(ProcessTargetKey, CpuSelection)>,
    retry_after: Option<Instant>,
    error: Option<String>,
    failure: ZoneAllocationFailure,
}

impl ZoneHistory {
    pub(crate) fn invalidate(&mut self) {
        self.generation.clear();
        self.retry_after = None;
        self.error = None;
    }

    pub(crate) fn clear(&mut self) {
        self.invalidate();
        self.failure = ZoneAllocationFailure::Waiting;
    }

    pub(crate) fn begin(
        &mut self,
        background: &[CpuAllocationTarget],
        foreground: &[CpuAllocationTarget],
        suppression: &ExecutionFailureTracker,
        now: impl FnOnce() -> Instant,
    ) -> bool {
        let generation = background
            .iter()
            .chain(foreground)
            .map(|target| (target.key(), target.selection.clone()))
            .collect::<BTreeMap<_, _>>()
            .into_iter()
            .collect::<Vec<_>>();
        if generation != self.generation {
            self.generation = generation;
            self.retry_after = None;
            self.error = None;
        }
        if self.retry_after.is_some_and(|deadline| now() < deadline)
            || foreground.iter().any(|target| {
                suppression
                    .is_key_suppressed(normalize_path_slashes(&target.executable_path).as_ref())
            })
        {
            return false;
        }
        self.failure = ZoneAllocationFailure::Waiting;
        true
    }

    pub(crate) fn clears_failure(&self, role: Role) -> bool {
        role.is_zone() || self.generation.is_empty()
    }

    pub(crate) fn unavailable(&mut self) {
        self.failure = ZoneAllocationFailure::Unavailable;
    }

    pub(crate) fn degraded(&mut self, role: Role) {
        if role.is_zone() {
            self.failure = ZoneAllocationFailure::Degraded;
        }
    }

    pub(crate) fn rejected(&mut self, role: Role, shadowed: bool) {
        if role.is_zone() && self.failure != ZoneAllocationFailure::Degraded {
            self.failure = if shadowed {
                ZoneAllocationFailure::Overridden
            } else {
                ZoneAllocationFailure::Unavailable
            };
        }
    }

    pub(crate) fn finish(
        &mut self,
        attempted: bool,
        complete: bool,
        error: &mut Option<String>,
        now: impl FnOnce() -> Instant,
    ) -> ZoneAllocationFailure {
        if !self.generation.is_empty() && !complete {
            if attempted {
                self.retry_after = Some(now() + Duration::from_secs(3));
                self.error = error.clone();
            } else if error.is_none() {
                *error = self.error.clone();
            }
        } else {
            self.retry_after = None;
            self.error = None;
        }
        self.failure
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Background,
    Foreground,
    Fallback,
    Episode,
}

impl Role {
    pub(crate) fn is_zone(self) -> bool {
        matches!(self, Self::Background | Self::Foreground)
    }
}

pub(crate) struct Generation {
    background: IntoIter<CpuAllocationTarget>,
    foreground: IntoIter<CpuAllocationTarget>,
    fallback: IntoIter<CpuAllocationTarget>,
    expected_foreground: usize,
    background_count: usize,
    foreground_count: usize,
    fallback_started: bool,
    fallback_count: usize,
    episode_limit: Option<usize>,
    stop_fallback: bool,
    active: BTreeSet<ProcessTargetKey>,
}

pub(crate) struct Retained {
    pub(crate) active: BTreeSet<ProcessTargetKey>,
    pub(crate) zone_counts: Option<(usize, usize)>,
    pub(crate) fallback_count: usize,
}

impl Generation {
    /// Before dispatch, release placements outside the original episode shortlist.
    /// Rejected targets leave a slot open for a later effective placement.
    pub(crate) fn episode_targets(
        targets: &[CpuAllocationTarget],
        episode_limit: Option<usize>,
    ) -> Option<BTreeSet<ProcessTargetKey>> {
        episode_limit.map(|limit| {
            targets
                .iter()
                .take(limit)
                .map(CpuAllocationTarget::key)
                .collect()
        })
    }

    pub(crate) fn new(
        mut background: Vec<CpuAllocationTarget>,
        foreground: Vec<CpuAllocationTarget>,
        fallback: Vec<CpuAllocationTarget>,
        attempt_zones: bool,
        episode_limit: Option<usize>,
        cleanup_pending: bool,
    ) -> Self {
        if !attempt_zones {
            background.clear();
        }
        Self {
            background: background.into_iter(),
            expected_foreground: foreground.len(),
            foreground: foreground.into_iter(),
            fallback: fallback.into_iter(),
            background_count: 0,
            foreground_count: 0,
            fallback_started: false,
            fallback_count: 0,
            episode_limit,
            stop_fallback: cleanup_pending,
            active: BTreeSet::new(),
        }
    }

    fn zone_counts(&self) -> Option<(usize, usize)> {
        (self.background_count > 0
            && self.expected_foreground > 0
            && self.foreground_count == self.expected_foreground)
            .then_some((self.foreground_count, self.background_count))
    }

    pub(crate) fn next_target(&mut self) -> Option<(Role, CpuAllocationTarget)> {
        if !self.fallback_started {
            if let Some(target) = self.background.next() {
                return Some((Role::Background, target));
            }
            if self.background_count > 0 {
                if let Some(target) = self.foreground.next() {
                    return Some((Role::Foreground, target));
                }
            }
            if self.zone_counts().is_some() {
                return None;
            }
            // A partial foreground cannot leave successful zone roles active.
            self.active.clear();
            self.fallback_started = true;
        }
        if self.stop_fallback {
            return None;
        }
        let role = if self.episode_limit.is_some() {
            Role::Episode
        } else {
            Role::Fallback
        };
        self.fallback.next().map(|target| (role, target))
    }

    pub(crate) fn record(
        &mut self,
        role: Role,
        key: ProcessTargetKey,
        effective: bool,
        cleanup_pending: bool,
    ) {
        if effective || role == Role::Fallback {
            self.active.insert(key);
        }
        match role {
            Role::Background => self.background_count += usize::from(effective),
            Role::Foreground => self.foreground_count += usize::from(effective),
            Role::Fallback | Role::Episode => {
                self.fallback_count += usize::from(effective);
                self.stop_fallback =
                    cleanup_pending || self.episode_limit == Some(self.fallback_count);
            }
        }
    }

    pub(crate) fn finish(
        mut self,
        inventory_failed: bool,
        desired: BTreeSet<ProcessTargetKey>,
        unresolved: &BTreeSet<ProcessTargetKey>,
    ) -> Retained {
        if inventory_failed && self.episode_limit.is_none() {
            self.active.extend(desired);
        }
        self.active.retain(|key| !unresolved.contains(key));
        Retained {
            zone_counts: self.zone_counts(),
            fallback_count: self.fallback_count,
            active: self.active,
        }
    }
}

#[cfg(test)]
mod tests;
