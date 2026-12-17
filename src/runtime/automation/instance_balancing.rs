use super::*;
use crate::runtime::observations::{ExecutableObservations, ObservationSources};
use crate::{
    action_log::{ActionLogFeature, ActionLogResult},
    config::{
        CpuAllocationRule, CpuAllocationSettings, ExecutableSelector, InstanceBalancingRule,
        InstanceBalancingSettings,
    },
    control::{
        cpu_allocation::{
            CpuAllocationApplyError, CpuAllocationApplyOutcome, CpuAllocationClaim,
            CpuAllocationPlatform, CpuAllocationReconciliationSummary, CpuAllocationReleaseSummary,
            CpuAllocationRequest, CpuSetInventory, InstanceBalancingEligibilityError,
        },
        instance_limits::{self as membership, Member, MemberState, MembershipObservation},
        process::{ControlOwner, ProcessControlError, ProcessControlTarget},
    },
    cpu_topology::{CpuTopology, ProcessorId},
    features::cpu_control::instance_balancing::{Assignment, Cohort, Instance, PlanError, Policy},
    process_values::ProcessTargetKey,
};
use rust_i18n::t;
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct InstanceBalancingSnapshot {
    pub(crate) enabled: bool,
    pub(crate) process_activity_known: bool,
    pub(crate) scanned_processes: usize,
    pub(crate) adjusted_processes: usize,
    pub(crate) skipped_processes: usize,
    pub(crate) failed_processes: usize,
    pub(crate) detail: Option<InstanceBalancingDetail>,
    pub(crate) exclusions: Vec<InstanceBalancingExclusion>,
    pub(crate) last_error: Option<String>,
    pub(super) rules: Vec<RuleStatusEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RuleStatusEntry {
    rule: Arc<InstanceBalancingRule>,
    result: ActionLogResult,
    detail: InstanceBalancingDetail,
}

impl InstanceBalancingSnapshot {
    pub(crate) fn rule_result(
        &self,
        rule: &InstanceBalancingRule,
    ) -> Option<(ActionLogResult, &InstanceBalancingDetail)> {
        if !self.enabled || !rule.enabled {
            return None;
        }
        self.rules
            .iter()
            .find(|entry| entry.rule.as_ref() == rule)
            .map(|entry| (entry.result, &entry.detail))
    }

    pub(crate) fn record_rule(
        &mut self,
        rule: Arc<InstanceBalancingRule>,
        result: ActionLogResult,
        detail: InstanceBalancingDetail,
    ) {
        // One configured rule's installation cohorts are recorded together.
        if let Some(existing) = self.rules.last_mut().filter(|entry| entry.rule == rule) {
            match (&mut existing.detail, &detail) {
                (
                    InstanceBalancingDetail::Assigned(current),
                    InstanceBalancingDetail::Assigned(count),
                ) => {
                    *current += count;
                }
                (InstanceBalancingDetail::Diagnostic(_), _) => {}
                (InstanceBalancingDetail::Assigned(_), _) if result != ActionLogResult::Failed => {}
                (
                    _,
                    InstanceBalancingDetail::Assigned(_) | InstanceBalancingDetail::Diagnostic(_),
                ) => {
                    existing.result = result;
                    existing.detail = detail;
                }
                (current, _) if detail.waiting_priority() > current.waiting_priority() => {
                    existing.result = result;
                    existing.detail = detail;
                }
                _ => {}
            }
            return;
        }
        self.rules.push(RuleStatusEntry {
            rule,
            result,
            detail,
        });
    }

    fn record_rule_detail(
        &mut self,
        detail: InstanceBalancingDetail,
        exclusions: Vec<InstanceBalancingExclusion>,
        waiting_exclusions: &mut Vec<InstanceBalancingExclusion>,
    ) {
        let preferred = detail.waiting_priority()
            >= self
                .detail
                .as_ref()
                .map_or(0, InstanceBalancingDetail::waiting_priority);
        if preferred {
            self.detail = Some(detail);
            waiting_exclusions.clear();
        }
        for exclusion in exclusions {
            if exclusion.is_explicit_selection() {
                self.exclusions.push(exclusion);
            } else if preferred {
                waiting_exclusions.push(exclusion);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InstanceBalancingDetail {
    Disabled,
    WaitingForContext,
    NoEnabledRules,
    WaitingForInstances,
    WaitingForStableCohort,
    InsufficientCapacity,
    Assigned(usize),
    Diagnostic(String),
}

impl InstanceBalancingDetail {
    fn waiting_priority(&self) -> u8 {
        match self {
            Self::InsufficientCapacity => 3,
            Self::WaitingForStableCohort => 2,
            Self::WaitingForInstances => 1,
            _ => 0,
        }
    }

    pub(crate) fn message(&self, exclusions: &[InstanceBalancingExclusion]) -> String {
        let mut message = match self {
            Self::Disabled => t!("instance_balancing.disabled"),
            Self::WaitingForContext => t!("instance_balancing.waiting_context"),
            Self::NoEnabledRules => t!("instance_balancing.no_enabled_rules"),
            Self::WaitingForInstances => t!("instance_balancing.waiting"),
            Self::WaitingForStableCohort => t!("instance_balancing.waiting_stable"),
            Self::InsufficientCapacity => t!("instance_balancing.insufficient_capacity"),
            Self::Assigned(count) => t!("instance_balancing.assigned", count = count),
            Self::Diagnostic(error) => std::borrow::Cow::Borrowed(error.as_str()),
        }
        .into_owned();
        if !exclusions.is_empty() {
            let details = exclusions
                .iter()
                .map(InstanceBalancingExclusion::message)
                .collect::<Vec<_>>();
            message.push(' ');
            message.push_str(&details.join("; "));
        }
        message
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InstanceBalancingExclusion {
    ExplicitSelection { process_name: String, pid: u32 },
    Diagnostic(String),
}

impl InstanceBalancingExclusion {
    fn is_explicit_selection(&self) -> bool {
        matches!(self, Self::ExplicitSelection { .. })
    }

    fn message(&self) -> String {
        match self {
            Self::ExplicitSelection { process_name, pid } => format!(
                "{process_name} ({pid}): {}",
                t!("instance_balancing.explicit_selection")
            ),
            Self::Diagnostic(message) => message.clone(),
        }
    }
}

#[derive(Default)]
pub(super) struct PendingResets {
    pub(super) all: bool,
    pub(super) targets: Vec<ExecutableSelector>,
}

pub(super) fn record_settings_changes(
    state: &mut AutomationWorkerState,
    settings: &Settings,
) -> bool {
    let previous = &state.settings;
    let pending = &mut state.pending_instance_balancing_resets;
    pending.all |= previous.general.enabled != settings.general.enabled
        || previous.instance_balancing.enabled != settings.instance_balancing.enabled;
    for (rules, other) in [
        (
            &previous.instance_balancing.rules,
            &settings.instance_balancing.rules,
        ),
        (
            &settings.instance_balancing.rules,
            &previous.instance_balancing.rules,
        ),
    ] {
        for rule in rules.iter().filter(|rule| {
            settings.advanced.process_guard.changed_for_selector(
                &previous.advanced.process_guard,
                &rule.selector,
                &ExecutableObservations,
            ) || !other.contains(rule)
        }) {
            if !pending.targets.contains(&rule.selector) {
                pending.targets.push(rule.selector.clone());
            }
        }
    }
    let placements_changed = |previous: &Settings, current: &Settings| {
        previous.cpu_sets_soft != current.cpu_sets_soft
            || previous.processor_affinity_hard != current.processor_affinity_hard
    };
    (pending.all
        || !pending.targets.is_empty()
        || previous.general.allow_cross_session_process_control
            != settings.general.allow_cross_session_process_control
        || placements_changed(previous, settings)
        || placements_changed(previous.battery_profile(), settings.battery_profile()))
        && clear_rule_status(state)
}

pub(super) fn clear_rule_status(state: &mut AutomationWorkerState) -> bool {
    if state
        .status
        .feature_status
        .instance_balancing
        .rules
        .is_empty()
    {
        return false;
    }
    Arc::make_mut(&mut state.status.feature_status)
        .instance_balancing
        .rules
        .clear();
    true
}

struct Rule {
    settings: Arc<InstanceBalancingRule>,
    generation: Option<u64>,
    cohorts: BTreeMap<Option<String>, CohortState>,
}

#[derive(Default)]
struct CohortState {
    policy: Policy,
    retained: BTreeMap<ProcessTargetKey, Member>,
    exited: BTreeMap<ProcessTargetKey, ProcessControlTarget>,
    accepted: BTreeSet<ProcessTargetKey>,
    last_action: Option<(
        ActionLogResult,
        InstanceBalancingDetail,
        Vec<InstanceBalancingExclusion>,
    )>,
}

#[derive(Default)]
pub(super) struct Runtime {
    enabled: bool,
    next_generation: u64,
    rules: Vec<Rule>,
    controls: Option<(CpuAllocationSettings, CpuAllocationSettings, bool)>,
    dirty: bool,
    status_after_release: Option<InstanceBalancingSnapshot>,
}

impl Runtime {
    pub(super) fn sync(
        &mut self,
        settings: &InstanceBalancingSettings,
        master_enabled: bool,
        resets: PendingResets,
    ) {
        let enabled = master_enabled && settings.enabled;
        let reset_all = resets.all || enabled != self.enabled;
        if !reset_all
            && resets.targets.is_empty()
            && self
                .rules
                .iter()
                .map(|rule| rule.settings.as_ref())
                .eq(settings.rules.iter())
        {
            return;
        }
        self.dirty = true;
        let mut previous = std::mem::take(&mut self.rules);
        let order_changed = previous
            .iter()
            .map(|rule| &rule.settings.selector)
            .ne(settings.rules.iter().map(|rule| &rule.selector));
        self.rules = settings
            .rules
            .iter()
            .map(|settings| {
                let broad_rearm = settings.selector.exact_path().is_none()
                    && (order_changed || !resets.targets.is_empty());
                if !reset_all && !broad_rearm && !resets.targets.contains(&settings.selector) {
                    if let Some(index) = previous
                        .iter()
                        .position(|rule| rule.settings.as_ref() == settings)
                    {
                        return previous.remove(index);
                    }
                }
                let generation = self.next_generation.checked_add(1);
                if let Some(generation) = generation {
                    self.next_generation = generation;
                }
                Rule {
                    settings: Arc::new(settings.clone()),
                    generation,
                    cohorts: BTreeMap::new(),
                }
            })
            .collect();
        self.enabled = enabled;
    }

    pub(super) fn invalidate(&mut self) {
        self.dirty |= (self.enabled && self.rules.iter().any(|rule| rule.settings.enabled))
            || self.cohorts().any(|cohort| !cohort.accepted.is_empty());
        for cohort in self
            .rules
            .iter_mut()
            .flat_map(|rule| rule.cohorts.values_mut())
        {
            cohort.policy.invalidate();
            cohort.accepted.clear();
        }
    }

    pub(super) fn active(&self) -> bool {
        self.dirty || self.cohorts().any(|cohort| !cohort.accepted.is_empty())
    }

    pub(super) fn take_settled_release_status(
        &mut self,
        coordinator: &CpuAllocationCoordinator,
    ) -> Option<InstanceBalancingSnapshot> {
        if self.status_after_release.is_some()
            && coordinator.policy_managed_process_count(ControlOwner::InstanceBalancing) == 0
        {
            return self.status_after_release.take();
        }
        None
    }

    fn remember_release_only_status(&mut self, snapshot: &InstanceBalancingSnapshot) {
        if snapshot.last_error.is_some() {
            self.status_after_release = Some(InstanceBalancingSnapshot {
                enabled: snapshot.enabled,
                detail: snapshot.detail.clone(),
                ..Default::default()
            });
        }
    }

    fn accepted_targets(&self) -> BTreeSet<ProcessTargetKey> {
        self.cohorts()
            .flat_map(|cohort| cohort.accepted.iter().cloned())
            .collect()
    }

    fn cohorts(&self) -> impl Iterator<Item = &CohortState> {
        self.rules.iter().flat_map(|rule| rule.cohorts.values())
    }
}

impl Rule {
    fn observations(
        &self,
        observation: MembershipObservation,
    ) -> BTreeMap<Option<String>, MembershipObservation> {
        use MembershipObservation::{Complete, Incomplete};
        if let Some(path) = self.settings.selector.exact_path() {
            return [(Some(path.to_owned()), observation)].into();
        }
        let (members, incomplete) = match observation {
            Complete(members) => (members, None),
            Incomplete { members, reason } => (members, Some(reason)),
            unavailable => {
                return if self.cohorts.is_empty() {
                    [(None, unavailable)].into()
                } else {
                    self.cohorts
                        .keys()
                        .map(|path| {
                            let observation = match &unavailable {
                                MembershipObservation::Unavailable { reason } => {
                                    MembershipObservation::Unavailable {
                                        reason: reason.clone(),
                                    }
                                }
                                _ => MembershipObservation::Conflict,
                            };
                            (path.clone(), observation)
                        })
                        .collect()
                };
            }
        };
        let mut grouped: BTreeMap<Option<String>, Vec<Member>> = self
            .cohorts
            .keys()
            .filter_map(|path| path.as_ref())
            .map(|path| (Some(path.clone()), Vec::new()))
            .collect();
        for member in members {
            let path = grouped
                .keys()
                .find(|path| {
                    path.as_ref().is_some_and(|path| {
                        matches!(membership::paths_equal(path, &member.path), Ok(true))
                    })
                })
                .cloned()
                .unwrap_or_else(|| Some(member.path.clone()));
            grouped.entry(path).or_default().push(member);
        }
        if grouped.is_empty() {
            grouped.insert(None, Vec::new());
        }
        grouped
            .into_iter()
            .map(|(path, members)| {
                let observation = match &incomplete {
                    Some(reason) => Incomplete {
                        members,
                        reason: reason.clone(),
                    },
                    None => Complete(members),
                };
                (path, observation)
            })
            .collect()
    }
}

impl CohortState {
    fn observe_members(&mut self, observation: MembershipObservation) -> Result<(), String> {
        let (members, mut issue) = match observation {
            MembershipObservation::Complete(members) => (members, None),
            MembershipObservation::Incomplete { members, reason } => (members, Some(reason)),
            MembershipObservation::Unavailable { reason } => (Vec::new(), Some(reason)),
            MembershipObservation::Conflict => (
                Vec::new(),
                Some(t!("instance_balancing.conflict").to_string()),
            ),
        };
        let mut seen = BTreeSet::new();
        for member in members {
            let target = target(&member)?;
            seen.insert(target.key());
            self.retained.insert(target.key(), member);
        }
        self.retained
            .retain(|key, member| match membership::member_state(member) {
                Ok(state @ (MemberState::Exited | MemberState::OutOfScope)) => {
                    if state == MemberState::Exited {
                        match target(member) {
                            Ok(target) => {
                                self.exited.insert(target.key(), target);
                            }
                            Err(reason) => {
                                issue.get_or_insert(reason);
                            }
                        }
                    }
                    if seen.contains(key) {
                        issue.get_or_insert_with(|| t!("instance_balancing.changed").to_string());
                    }
                    false
                }
                Ok(MemberState::Current) => {
                    if !seen.contains(key) {
                        issue.get_or_insert_with(|| {
                            t!("instance_balancing.missing_live").to_string()
                        });
                    }
                    true
                }
                Err(reason) => {
                    issue.get_or_insert(reason);
                    true
                }
            });
        issue.map_or(Ok(()), Err)
    }
}

fn target(member: &Member) -> Result<ProcessControlTarget, String> {
    let path = PathBuf::from(&member.path);
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "The observed process image name is unavailable.".to_owned())?
        .to_owned();
    Ok(ProcessControlTarget::automatic(
        member.id,
        name,
        path,
        member.creation_time,
    ))
}

fn known_exclusion(error: &CpuAllocationApplyError) -> bool {
    matches!(
        error,
        CpuAllocationApplyError::Target(ProcessControlError::AccessDenied(_))
            | CpuAllocationApplyError::Eligibility(
                InstanceBalancingEligibilityError::ExternalAssignment
                    | InstanceBalancingEligibilityError::ExternalChange
                    | InstanceBalancingEligibilityError::Suppressed
            )
    )
}

fn observed_instance(
    key: &ProcessTargetKey,
    target: ProcessControlTarget,
    allowed: BTreeSet<ProcessorId>,
) -> Instance {
    Instance {
        key: key.clone(),
        allowed,
        guard_disabled: target.guard_disabled(),
        name: target.name,
        path: target.executable_path,
    }
}

fn prepare_cohort<P: CpuAllocationPlatform>(
    coordinator: &mut CpuAllocationCoordinator<P>,
    inventory: &mut CpuSetInventory,
    topology: &CpuTopology,
    state: &CohortState,
    generation: u64,
    settings: &Settings,
    explicit_rules: &[&[CpuAllocationRule]],
) -> Result<(Cohort, Vec<InstanceBalancingExclusion>), String> {
    let mut members = Vec::new();
    let mut excluded = Vec::new();
    for (key, member) in &state.retained {
        if membership::member_state(member)? != MemberState::Current {
            return Err(t!("instance_balancing.changed").to_string());
        }
        let target = target(member)?.with_process_guard(&settings.advanced.process_guard);
        if cpu_allocation::contains_process(explicit_rules, &member.path) {
            excluded.push(InstanceBalancingExclusion::ExplicitSelection {
                process_name: target.name,
                pid: target.id,
            });
            continue;
        }
        match coordinator.instance_balancing_allowed_processors(
            inventory,
            topology,
            &target,
            generation,
            settings.general.allow_cross_session_process_control,
        ) {
            Ok(allowed) => members.push(observed_instance(key, target, allowed)),
            Err(error) if known_exclusion(&error) => {
                excluded.push(InstanceBalancingExclusion::Diagnostic(format!(
                    "{} ({}): {error}",
                    target.name, target.id
                )))
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok((Cohort::new(members), excluded))
}

fn context_is_current(
    shared: &SharedAutomationState,
    configured: &Arc<Settings>,
    active: &Settings,
    includes_alternate: bool,
    plugged_in: Option<bool>,
) -> bool {
    let current = active_power_source_settings(configured, plugged_in);
    if (plugged_in.is_none() && cpu_allocation_source_difference(configured).is_some())
        != includes_alternate
        || current.general.enabled != active.general.enabled
        || current.general.allow_cross_session_process_control
            != active.general.allow_cross_session_process_control
        || current.cpu_sets_soft != active.cpu_sets_soft
        || current.processor_affinity_hard != active.processor_affinity_hard
    {
        return false;
    }
    let state = shared.lock_state();
    intake_is_current(&state, configured, true)
}

fn intake_is_current(
    state: &AutomationWorkerState,
    configured: &Arc<Settings>,
    watcher_active: bool,
) -> bool {
    !state.stop_requested
        && Arc::ptr_eq(&state.settings, configured)
        && state.windows_event_watcher_active == watcher_active
        && !state.pending_events.suspend_resume
        && !state.pending_events.session_changed
        && state.pending_events.windows_event_watcher_change.is_none()
        && !state.pending_instance_balancing_resets.all
        && state.pending_instance_balancing_resets.targets.is_empty()
}

pub(super) fn publish_status(
    shared: &SharedAutomationState,
    configured: &Arc<Settings>,
    watcher_active: bool,
    status: InstanceBalancingSnapshot,
) {
    let mut state = shared.lock_state();
    if !intake_is_current(&state, configured, watcher_active)
        || (state.pending_events.power_changed
            && watcher_active
            && instance_balancing_required(configured)
            && cpu_allocation_source_difference(configured).is_some())
        || state.status.feature_status.instance_balancing == status
    {
        return;
    }
    Arc::make_mut(&mut state.status.feature_status).instance_balancing = status;
    bump_status_generation(shared, &mut state);
}

struct PlanRejection {
    outcome: ActionLogResult,
    reason: String,
}

impl From<String> for PlanRejection {
    fn from(reason: String) -> Self {
        Self {
            outcome: ActionLogResult::Skipped,
            reason,
        }
    }
}

fn apply_plan<P: CpuAllocationPlatform>(
    coordinator: &mut CpuAllocationCoordinator<P>,
    inventory: &mut CpuSetInventory,
    topology: &CpuTopology,
    assignments: &[Assignment],
    generation: u64,
    allow_cross_session: bool,
    mut authorize: impl FnMut(&ProcessTargetKey) -> Result<ProcessControlTarget, String>,
) -> Result<(), PlanRejection> {
    for assignment in assignments {
        let target = authorize(&assignment.key)?;
        if target.key() != assignment.key {
            return Err(t!("instance_balancing.changed").to_string().into());
        }
        let result = coordinator
            .apply_policy_claim(
                inventory,
                Ok(topology),
                CpuAllocationClaim {
                    target,
                    owner: ControlOwner::InstanceBalancing,
                    request: CpuAllocationRequest::SoftCpuSets {
                        selection: assignment.selection.clone(),
                    },
                    balancing_generation: Some(generation),
                },
                allow_cross_session,
            )
            .map_err(|error| PlanRejection {
                outcome: match error {
                    CpuAllocationApplyError::Target(
                        ProcessControlError::Failed(_) | ProcessControlError::Recovery(_),
                    ) => ActionLogResult::Failed,
                    _ => ActionLogResult::Skipped,
                },
                reason: error.to_string(),
            })?;
        if !matches!(
            result,
            CpuAllocationApplyOutcome::Applied | CpuAllocationApplyOutcome::Unchanged
        ) {
            return Err(t!("instance_balancing.not_accepted").to_string().into());
        }
    }
    Ok(())
}

fn release<P: CpuAllocationPlatform>(
    runtime: &Runtime,
    coordinator: &mut CpuAllocationCoordinator<P>,
    log: &mut ActionLog,
) -> Option<String> {
    let summary = coordinator
        .release_policy_except(ControlOwner::InstanceBalancing, &runtime.accepted_targets());
    record_release(summary, log)
}

fn record_release(summary: CpuAllocationReleaseSummary, log: &mut ActionLog) -> Option<String> {
    let errors = summary
        .failures
        .iter()
        .filter(|failure| failure.owner == ControlOwner::InstanceBalancing)
        .map(|failure| failure.error.to_string())
        .collect::<Vec<_>>();
    super::placement_generation::record_cpu_allocation_reconciliation(
        CpuAllocationReconciliationSummary {
            releases: summary,
            ..Default::default()
        },
        log,
    );
    (!errors.is_empty()).then(|| errors.join("; "))
}

impl RuntimeCore {
    pub(super) fn run_instance_balancing_update(
        &mut self,
        shared: &SharedAutomationState,
        configured: &Arc<Settings>,
        active: &Settings,
        alternate_cpu_allocation_profile: Option<&Settings>,
        watcher_active: bool,
    ) -> InstanceBalancingSnapshot {
        let runtime = &mut self.instance_balancing;
        runtime.status_after_release = None;
        let controls = (
            &active.cpu_sets_soft,
            &active.processor_affinity_hard,
            active.general.allow_cross_session_process_control,
        );
        match runtime.controls.as_ref() {
            Some((cpu_sets, affinity, cross_session))
                if (cpu_sets, affinity, *cross_session) == controls => {}
            previous => {
                if previous.is_some() {
                    runtime.invalidate();
                }
                runtime.controls = Some((controls.0.clone(), controls.1.clone(), controls.2));
            }
        }
        let mut snapshot = InstanceBalancingSnapshot {
            enabled: runtime.enabled,
            detail: Some(InstanceBalancingDetail::WaitingForInstances),
            ..Default::default()
        };
        let disabled = !runtime.enabled || !active.general.enabled;
        if disabled || !watcher_active {
            runtime.invalidate();
        }
        snapshot.last_error = release(
            runtime,
            &mut self.cpu_allocation_coordinator,
            &mut self.action_log,
        );
        runtime.dirty = false;
        let mut enabled = runtime
            .rules
            .iter()
            .enumerate()
            .filter_map(|(index, rule)| rule.settings.enabled.then_some(index))
            .peekable();
        let no_rules = !disabled && enabled.peek().is_none();
        if disabled || no_rules || !watcher_active {
            snapshot.detail = Some(if disabled {
                InstanceBalancingDetail::Disabled
            } else if no_rules {
                InstanceBalancingDetail::NoEnabledRules
            } else {
                InstanceBalancingDetail::WaitingForContext
            });
            runtime.remember_release_only_status(&snapshot);
            if let Some(error) = snapshot.last_error.as_ref().filter(|_| no_rules) {
                snapshot.detail = Some(InstanceBalancingDetail::Diagnostic(error.clone()));
            }
            return snapshot;
        }
        // Bind the reader once. The final membership check requires a fresh layout,
        // independent of the first read and the automation pass's cached topology.
        let read_topology = ObservationSources::default().cpu_topology;
        let topology = read_topology();
        let enabled = enabled.collect::<Vec<_>>();
        let selectors = enabled
            .iter()
            .map(|index| &runtime.rules[*index].settings.selector)
            .collect::<Vec<_>>();
        let observations =
            membership::collect_selector_members(&selectors, &active.advanced.process_guard);
        if observations.len() != enabled.len() {
            runtime.invalidate();
            snapshot.last_error =
                Some("Instance Balancing received a mismatched collector result.".into());
            if let Some(error) = release(
                runtime,
                &mut self.cpu_allocation_coordinator,
                &mut self.action_log,
            ) {
                snapshot.last_error = Some(error);
            }
            runtime.dirty = false;
            return snapshot;
        }
        let cohort_observations: Vec<_> = enabled
            .into_iter()
            .zip(observations)
            .flat_map(|(index, observation)| {
                runtime.rules[index]
                    .observations(observation)
                    .into_iter()
                    .map(move |(path, observation)| (index, path, observation))
            })
            .collect();
        let rule_count = cohort_observations.len();
        let mut waiting_exclusions = Vec::new();
        let mut explicit_rules = None;
        let mut observed_rules = 0;
        for (index, path, observation) in cohort_observations {
            let rule = &mut runtime.rules[index];
            if path.is_some() {
                rule.cohorts.remove(&None);
            }
            let generation = rule.generation;
            let cohort_state = rule.cohorts.entry(path.clone()).or_default();
            let mut inventory = CpuSetInventory::default();
            let mut observed_counts = None;
            let mut exclusions = Vec::new();
            let mut waiting = InstanceBalancingDetail::WaitingForStableCohort;
            let result = (|| -> Result<Option<BTreeSet<ProcessTargetKey>>, PlanRejection> {
                cohort_state.observe_members(observation)?;
                let generation = generation.ok_or_else(|| {
                    "Instance Balancing exhausted its rule generations.".to_owned()
                })?;
                let topology = topology.as_ref().map_err(Clone::clone)?;
                cohort_state
                    .policy
                    .check_topology(topology)
                    .map_err(|error| error.to_string())?;
                let explicit_rules = explicit_rules.get_or_insert_with(|| {
                    explicit_cpu_allocation_rules(active, alternate_cpu_allocation_profile)
                });
                let (cohort, excluded) = prepare_cohort(
                    &mut self.cpu_allocation_coordinator,
                    &mut inventory,
                    topology,
                    cohort_state,
                    generation,
                    active,
                    explicit_rules,
                )?;
                let counts = (cohort_state.retained.len(), excluded.len());
                observed_counts = Some(counts);
                exclusions = excluded;
                let now = Instant::now();
                let plan = match cohort_state.policy.observe(topology, &cohort, now) {
                    Err(PlanError::WaitingForInstances) => {
                        waiting = InstanceBalancingDetail::WaitingForInstances;
                        return Ok(None);
                    }
                    Err(PlanError::InsufficientCapacity) => {
                        waiting = InstanceBalancingDetail::InsufficientCapacity;
                        return Ok(None);
                    }
                    result => result.map_err(|error| error.to_string())?,
                };
                let Some(plan) = plan else {
                    return Ok(None);
                };
                // Report complete coverage only after the additional preflight agrees.
                observed_counts = None;
                // The second catalog and fresh allocation facts reserve only this exact observed cohort.
                let path = path.as_ref().ok_or_else(|| {
                    "Instance Balancing lost its verified cohort path.".to_owned()
                })?;
                let selector = ExecutableSelector::from(path.as_str());
                let mut fresh = membership::collect_selector_members(
                    &[&selector],
                    &active.advanced.process_guard,
                );
                let observation = fresh.pop().ok_or_else(|| {
                    "Instance Balancing lost its membership observation.".to_owned()
                })?;
                cohort_state.observe_members(observation)?;
                let fresh_topology = read_topology()?;
                cohort_state
                    .policy
                    .check_topology(&fresh_topology)
                    .map_err(|error| error.to_string())?;
                let mut final_inventory = CpuSetInventory::default();
                let (fresh_cohort, fresh_excluded) = prepare_cohort(
                    &mut self.cpu_allocation_coordinator,
                    &mut final_inventory,
                    topology,
                    cohort_state,
                    generation,
                    active,
                    explicit_rules,
                )?;
                if fresh_cohort != cohort || fresh_excluded != exclusions {
                    return Err(t!("instance_balancing.changed").to_string().into());
                }
                observed_counts = Some(counts);
                apply_plan(
                    &mut self.cpu_allocation_coordinator,
                    &mut final_inventory,
                    topology,
                    &plan,
                    generation,
                    active.general.allow_cross_session_process_control,
                    |key| {
                        // An assignment is a share hint. Only the freshly checked
                        // member and active settings can supply the control target.
                        let instance = fresh_cohort
                            .instance(key)
                            .ok_or_else(|| t!("instance_balancing.changed").to_string())?;
                        let member = cohort_state
                            .retained
                            .get(key)
                            .ok_or_else(|| t!("instance_balancing.changed").to_string())?;
                        if membership::member_state(member)? != MemberState::Current {
                            return Err(t!("instance_balancing.changed").to_string());
                        }
                        if !context_is_current(
                            shared,
                            configured,
                            active,
                            alternate_cpu_allocation_profile.is_some(),
                            power_source::is_plugged_in(),
                        ) {
                            return Err(t!("instance_balancing.changed").to_string());
                        }
                        let target =
                            target(member)?.with_process_guard(&active.advanced.process_guard);
                        if target.name != instance.name
                            || target.executable_path != instance.path
                            || target.guard_disabled() != instance.guard_disabled
                        {
                            return Err(t!("instance_balancing.changed").to_string());
                        }
                        Ok(target)
                    },
                )?;
                let accepted_at = Instant::now();
                let accepted = plan
                    .iter()
                    .map(|assignment| assignment.key.clone())
                    .collect();
                cohort_state.policy.accepted(plan, accepted_at);
                Ok(Some(accepted))
            })();
            if let Some((scanned, skipped)) = observed_counts {
                observed_rules += 1;
                snapshot.scanned_processes += scanned;
                snapshot.skipped_processes += skipped;
            }
            cohort_state.exited.retain(|_, target| {
                !self
                    .cpu_allocation_coordinator
                    .retire_exited_instance_balancing(
                        target,
                        active.general.allow_cross_session_process_control,
                    )
            });
            let (outcome, detail) = match result {
                Ok(Some(accepted)) => {
                    let count = accepted.len();
                    cohort_state.accepted = accepted;
                    snapshot.adjusted_processes += count;
                    (
                        ActionLogResult::Applied,
                        InstanceBalancingDetail::Assigned(count),
                    )
                }
                Ok(None) => {
                    cohort_state.accepted.clear();
                    (ActionLogResult::Skipped, waiting)
                }
                Err(PlanRejection { outcome, reason }) => {
                    cohort_state.accepted.clear();
                    cohort_state.policy.invalidate();
                    snapshot.failed_processes += 1;
                    snapshot.last_error = Some(reason.clone());
                    (outcome, InstanceBalancingDetail::Diagnostic(reason))
                }
            };
            if cohort_state.last_action.as_ref().is_none_or(
                |(previous_outcome, previous_detail, previous_exclusions)| {
                    *previous_outcome != outcome
                        || previous_detail != &detail
                        || previous_exclusions != &exclusions
                },
            ) {
                self.action_log.record(
                    ActionLogFeature::InstanceBalancing,
                    None,
                    path.as_deref()
                        .unwrap_or_else(|| rule.settings.selector.value()),
                    outcome,
                    detail.message(&exclusions),
                );
                cohort_state.last_action = Some((outcome, detail.clone(), exclusions.clone()));
            }
            snapshot.record_rule(Arc::clone(&rule.settings), outcome, detail.clone());
            snapshot.record_rule_detail(detail, exclusions, &mut waiting_exclusions);
            if rule.settings.selector.exact_path().is_none()
                && path.is_some()
                && cohort_state.retained.is_empty()
                && cohort_state.exited.is_empty()
                && cohort_state.accepted.is_empty()
            {
                rule.cohorts.remove(&path);
            }
            if let Some(error) = release(
                runtime,
                &mut self.cpu_allocation_coordinator,
                &mut self.action_log,
            ) {
                snapshot.last_error = Some(error);
            }
        }
        snapshot.process_activity_known = observed_rules != 0 && observed_rules == rule_count;
        let assigned = snapshot.adjusted_processes;
        if let Some(error) = &snapshot.last_error {
            snapshot.detail = Some(InstanceBalancingDetail::Diagnostic(error.clone()));
            if assigned == 0 {
                snapshot.exclusions.clear();
            }
        } else if assigned > 0 {
            snapshot.detail = Some(InstanceBalancingDetail::Assigned(assigned));
        } else {
            snapshot.exclusions.extend(waiting_exclusions);
        }
        snapshot
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod intake_tests;

#[cfg(test)]
mod native_tests;
