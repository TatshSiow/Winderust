//! Fresh checks for the two launch boundaries. A pending operation owns the
//! single worker slot even when a different rule is due for a retry.
use super::*;

impl<P: Platform> Coordinator<P> {
    pub(super) fn advance_launch(
        &mut self,
        mut flight: InFlight<P::Launch>,
        context: &P::Context,
        binding: &DesktopBindingKey,
        reserve: &mut impl FnMut(
            &KeepRunningRule,
            &mut KeepRunningManager,
            &LaunchTicket,
            Instant,
            Observation<'_>,
        ) -> CommitDisposition,
        log: &mut ActionLog,
        clock: impl Fn() -> Instant,
    ) -> bool {
        let mut known = true;
        if let Some(index) = self
            .owners
            .iter()
            .position(|owner| Arc::ptr_eq(&owner.id, &flight.owner))
        {
            if let Phase::Ready(launch) = flight.phase {
                // Re-enumerate immediately before the shared intake reservation, never use the cycle cache.
                let owner = &mut self.owners[index];
                let exclude = P::launch_key(&launch);
                let fresh =
                    P::scan_fresh(&owner.rule, context, exclude.as_ref(), &self.process_guard);
                let now = clock();
                let disposition = match fresh {
                    Ok(members) => {
                        let keys: Vec<_> = members.iter().map(P::key).collect();
                        let observation = Observation::Complete {
                            observed_at: now,
                            context: binding,
                            members: &keys,
                        };
                        let disposition = reserve(
                            &owner.rule,
                            &mut owner.policy,
                            &flight.ticket,
                            now,
                            observation,
                        );
                        owner.retain_members(members, &keys);
                        disposition
                    }
                    Err(error) => {
                        known = false;
                        owner.report_scan_failure(error);
                        owner.policy.timeout(now, &flight.ticket);
                        if owner.policy.disposal_required(&flight.ticket) {
                            CommitDisposition::DisposeProvisional
                        } else {
                            CommitDisposition::Deferred
                        }
                    }
                };
                flight.phase = match disposition {
                    CommitDisposition::Reserved => match self.send(Work::Commit(launch)) {
                        Ok(()) => Phase::Committing,
                        Err((error, work)) => {
                            let Work::Commit(launch) = *work else {
                                unreachable!("commit submission returns its own command")
                            };
                            self.owners[index].launch_failed(
                                now,
                                &flight.ticket,
                                Failure {
                                    message: error,
                                    kind: FailureKind::Retryable,
                                },
                                log,
                            );
                            Phase::CleanupRetry(launch)
                        }
                    },
                    CommitDisposition::DisposeProvisional | CommitDisposition::Ignore => {
                        Phase::CleanupRetry(launch)
                    }
                    CommitDisposition::Deferred => Phase::Ready(launch),
                };
            }
        }
        self.flight = Some(flight);
        known
    }

    pub(super) fn prepare_retry(
        &mut self,
        eligible: impl Iterator<Item = usize>,
        context: &P::Context,
        binding: &DesktopBindingKey,
        log: &mut ActionLog,
        clock: impl Fn() -> Instant,
    ) -> bool {
        let mut known = true;
        for index in eligible {
            let now = clock();
            if !matches!(self.owners[index].policy.state(), KeepRunningState::Retrying { next_attempt } if now >= next_attempt)
            {
                continue;
            }
            let members =
                match P::scan_fresh(&self.owners[index].rule, context, None, &self.process_guard) {
                    Ok(members) => members,
                    Err(error) => {
                        let owner = &mut self.owners[index];
                        owner.report_scan_failure(error);
                        owner.policy.observe(clock(), Observation::Unavailable);
                        known = false;
                        continue;
                    }
                };
            let keys: Vec<_> = members.iter().map(P::key).collect();
            self.owners[index].retain_members(members, &keys);
            let now = clock();
            if let PrepareDisposition::Prepare(ticket) = self.owners[index].policy.try_prepare(
                now,
                Observation::Complete {
                    observed_at: now,
                    context: binding,
                    members: &keys,
                },
            ) {
                let rule = self.owners[index].rule.as_ref().clone();
                let owner = self.owners[index].id.clone();
                let Some(identity) = self.owners[index].identity.clone() else {
                    self.owners[index]
                        .policy
                        .failed(now, &ticket, FailureKind::UnsupportedContext);
                    self.owners[index]
                        .policy
                        .cleanup_ack(&ticket, CleanupOutcome::NoChildCreated);
                    continue;
                };
                let phase = match self.send(Work::Prepare(
                    rule,
                    P::binding(context),
                    identity,
                    self.process_guard.clone(),
                )) {
                    Ok(()) => Phase::Preparing,
                    Err((error, _)) => {
                        self.owners[index].launch_failed(
                            now,
                            &ticket,
                            Failure {
                                message: error,
                                kind: FailureKind::Retryable,
                            },
                            log,
                        );
                        self.owners[index]
                            .policy
                            .cleanup_ack(&ticket, CleanupOutcome::NoChildCreated);
                        continue;
                    }
                };
                self.flight = Some(InFlight {
                    owner,
                    ticket,
                    phase,
                });
                break;
            }
        }
        known
    }
}
