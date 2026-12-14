//! Ordinary scans share one catalog. Only a retained handle can confirm an exit.
//! Neither this catalog nor its member list authorizes a launch.
use super::*;

#[derive(Default)]
struct RuleEvidence {
    // Some(empty) proves absence for this scan. None supplies no evidence.
    members: Option<Vec<ProcessTargetKey>>,
    conflict: bool,
}

impl RuleEvidence {
    fn shares_member(&self, other: &Self) -> bool {
        self.members
            .as_ref()
            .zip(other.members.as_ref())
            .is_some_and(|(a, b)| a.iter().any(|key| b.contains(key)))
    }
}

pub(super) struct RuleObservations {
    pub(super) known: bool,
    rules: Vec<RuleEvidence>,
}

impl RuleObservations {
    pub(super) fn eligible_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.rules
            .iter()
            .enumerate()
            .filter_map(|(index, rule)| (rule.members.is_some() && !rule.conflict).then_some(index))
    }

    fn pause_conflicts<P: Platform>(&mut self, owners: &mut [Owner<P>]) {
        // Check all pairs before discarding any evidence. A rule can share a
        // file with one neighbor and a live process with a different neighbor.
        for (i, left) in owners.iter().enumerate() {
            if !left.active || !left.rule.enabled {
                continue;
            }
            let identity = left.current_identity();
            for (j, right) in owners.iter().enumerate().skip(i + 1) {
                if !right.active || !right.rule.enabled {
                    continue;
                }
                let same_file = identity.is_some() && identity == right.current_identity();
                if same_file || self.rules[i].shares_member(&self.rules[j]) {
                    self.rules[i].conflict = true;
                    self.rules[j].conflict = true;
                }
            }
        }
        for (owner, evidence) in owners.iter_mut().zip(&self.rules) {
            if evidence.conflict {
                owner.policy.pause(PauseReason::UnsupportedContext);
                if owner.replacement_identity.is_none() {
                    owner.last_error = Some(RuleError::AliasConflict);
                }
            }
        }
    }
}

impl<P: Platform> Coordinator<P> {
    pub(super) fn observe_rules(
        &mut self,
        settings: &KeepRunningSettings,
        context: &P::Context,
        binding: &DesktopBindingKey,
        now: Instant,
        clock: impl Fn() -> Instant,
    ) -> RuleObservations {
        let catalog = settings
            .rules
            .iter()
            .filter(|rule| rule.enabled)
            .nth(1)
            .map(|_| P::Catalog::default());
        let mut observations = RuleObservations {
            known: true,
            rules: Vec::with_capacity(self.owners.len()),
        };
        for owner in &mut self.owners {
            let mut evidence = RuleEvidence::default();
            if owner.active && owner.policy.state() != KeepRunningState::Disabled {
                let exits_known = owner.check_exits(now);
                let flight = self
                    .flight
                    .as_ref()
                    .filter(|flight| Arc::ptr_eq(&flight.owner, &owner.id));
                if flight.is_some_and(|flight| !matches!(flight.phase, Phase::Ready(_))) {
                    owner.policy.observe(now, Observation::Partial);
                } else {
                    let identity_known = owner.verify_identity(&self.process_guard);
                    let exclude = flight.and_then(|flight| match &flight.phase {
                        Phase::Ready(launch) => P::launch_key(launch),
                        _ => None,
                    });
                    let scan = P::scan(
                        &owner.rule,
                        context,
                        exclude.as_ref(),
                        catalog.as_ref(),
                        &self.process_guard,
                    );
                    evidence.members = owner.observe_members(
                        clock(),
                        binding,
                        exits_known && identity_known,
                        scan,
                    );
                }
                observations.known &= evidence.members.is_some();
            }
            observations.rules.push(evidence);
        }
        drop(catalog);
        observations.pause_conflicts(&mut self.owners);
        observations
    }
}

impl<P: Platform> Owner<P> {
    fn current_identity(&self) -> Option<&P::Identity> {
        self.replacement_identity
            .as_ref()
            .or(self.identity.as_ref())
    }

    fn check_exits(&mut self, now: Instant) -> bool {
        let mut known = true;
        self.members.retain(|key, member| match P::exited(member) {
            Ok(true) => {
                self.policy.exited(now, key);
                false
            }
            Ok(false) => true,
            Err(error) => {
                self.last_error = Some(RuleError::Pending(error.message));
                known = false;
                true
            }
        });
        known
    }

    fn verify_identity(&mut self, guard: &ProcessGuardSettings) -> bool {
        match P::identity(&self.rule, guard) {
            Ok(identity) if self.identity.as_ref().is_none_or(|old| old == &identity) => {
                self.identity.get_or_insert(identity);
                self.replacement_identity = None;
                true
            }
            Ok(identity) => {
                // Use the current file for conflicts while keeping the launch identity pinned.
                self.replacement_identity = Some(identity);
                self.policy.pause(PauseReason::UnsupportedContext);
                self.last_error = Some(RuleError::Pending(
                    "The Keep Running executable changed; edit the rule before resuming.".into(),
                ));
                false
            }
            Err(error) => {
                self.report_scan_failure(error);
                false
            }
        }
    }

    pub(super) fn report_scan_failure(&mut self, error: Failure) {
        if matches!(error.kind, FailureKind::UnsupportedContext) {
            self.policy.pause(PauseReason::UnsupportedContext);
        }
        self.last_error = Some(RuleError::Pending(error.message));
    }

    fn observe_members(
        &mut self,
        now: Instant,
        binding: &DesktopBindingKey,
        verified: bool,
        scan: Result<Vec<P::Member>, Failure>,
    ) -> Option<Vec<ProcessTargetKey>> {
        match scan {
            Ok(members) if verified => {
                if !matches!(self.policy.state(), KeepRunningState::Paused(_)) {
                    self.last_error = None;
                }
                let keys: Vec<_> = members.iter().map(P::key).collect();
                self.policy.observe(
                    now,
                    Observation::Complete {
                        observed_at: now,
                        context: binding,
                        members: &keys,
                    },
                );
                self.retain_members(members, &keys);
                Some(keys)
            }
            Ok(_) => {
                self.policy.observe(now, Observation::Partial);
                None
            }
            Err(error) => {
                self.report_scan_failure(error);
                self.policy.observe(now, Observation::Unavailable);
                None
            }
        }
    }

    pub(super) fn retain_members(&mut self, members: Vec<P::Member>, keys: &[ProcessTargetKey]) {
        assert_eq!(
            members.len(),
            keys.len(),
            "each scanned member must have a key"
        );
        for (member, key) in members.into_iter().zip(keys) {
            // Preserve the original exact handle and avoid normalizing its path a second time.
            if !self.members.contains_key(key) {
                self.members.insert(key.clone(), member);
            }
        }
    }
}
