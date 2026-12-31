//! Verified operations for the opt-in recovery fixtures. Host never receives a native handle or pipe.

use std::{ffi::OsStr, io::Read, os::windows::io::AsRawHandle};

use windows_sys::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
};

use super::*;
use crate::{
    control::{
        cpu_allocation::{
            CpuAllocationApplyOutcome, CpuAllocationClaim, CpuAllocationCoordinator,
            CpuAllocationRequest, CpuSetInventory,
        },
        process::{ControlOwner, ProcessControlTarget},
    },
    cpu_topology::{CpuSelection, CpuTopology, ProcessorId},
    foreground::{
        process_runs_as_service_account_from_handle, process_session_id, ProcessActionTarget,
    },
    platform::windows::{
        cpu_allocation::validate_group_zero_affinity,
        cpu_set_inventory::{index as index_cpu_sets, query as cpu_set_inventory, CpuSetRecord},
    },
};

const PARENT_ARGUMENT: &str = "--recovery-smoke-parent";
const HELPER_ARGUMENT: &str = "--recovery-smoke-helper";
const CPU_SETS_SCENARIO: &str = "cpu-sets-pending-applied";
const CLEAN_RUNTIME_EXIT: &str = "clean-runtime-exit";
const CPU_SETS_RUNTIME_EXIT: &str = "cpu-sets-runtime-exit";
const CPU_SETS_PAIR_RUNTIME_EXIT: &str = "cpu-sets-pair-runtime-exit";
const AFFINITY_RUNTIME_EXIT: &str = "affinity-runtime-exit";

fn parse_target(value: &str) -> Result<ProcessIdentity, String> {
    serde_json::from_str(value).map_err(|error| format!("Invalid smoke target: {error}"))
}

fn fixture_process(target: &ProcessIdentity) -> Result<WinHandle, String> {
    let system_root =
        std::env::var_os("SystemRoot").ok_or_else(|| "SystemRoot is unavailable.".to_owned())?;
    let executable = Path::new(&system_root).join("System32").join("ping.exe");
    if target.id <= 4
        || target.creation_time == 0
        || !crate::foreground::same_executable_path(Path::new(&target.executable_path), &executable)
    {
        return Err("Smoke target must be the exact disposable System32 ping process.".to_owned());
    }
    open_matching_process(target)?
        .ok_or_else(|| "The exact disposable smoke target has exited.".to_owned())
}

struct PlacementCase {
    claim: CpuAllocationClaim,
    topology: CpuTopology,
    original: ProcessValue,
    expected: ProcessValue,
}

/// Parent and helper choose independently from the same group-qualified order.
/// The journal stores normalized CPU Set IDs, not processor numbers.
fn cpu_set_pair(
    records: Vec<CpuSetRecord>,
    original: &[u32],
) -> Result<Option<[(ProcessorId, u32); 2]>, String> {
    let available: Vec<_> = index_cpu_sets(records)
        .ok_or("Smoke CPU Set inventory is ambiguous.")?
        .into_values()
        .filter_map(|record| match record {
            CpuSetRecord::Unallocated { processor, id } => Some((processor, id)),
            CpuSetRecord::Allocated { .. } => None,
        })
        .collect();
    let mut same_group = None;
    // Only one pair can equal the baseline. The first two anchors therefore
    // suffice to find a changed pair, even if only one other group has a Set.
    for (index, first) in available.iter().take(2).enumerate() {
        for second in &available[index + 1..] {
            let mut pair = [*first, *second];
            pair.sort_unstable_by_key(|entry| entry.1);
            if original == pair.map(|entry| entry.1) {
                continue;
            }
            if first.0.group != second.0.group {
                return Ok(Some(pair));
            }
            same_group.get_or_insert(pair);
        }
    }
    Ok(same_group)
}

fn placement_case(
    scenario: &str,
    target: &ProcessIdentity,
    process: &WinHandle,
) -> Result<Option<PlacementCase>, String> {
    let topology = crate::platform::windows::cpu_allocation::topology::query()
        .map_err(|error| format!("Smoke processor topology query failed: {error:?}."))?;
    let (owner, request, original, expected) = if scenario == AFFINITY_RUNTIME_EXIT {
        let original = query_process_value(process.raw(), &ProcessValue::Affinity(0))?;
        let ProcessValue::Affinity(mask) = original else {
            return Err("Smoke target affinity could not be read.".to_owned());
        };
        if topology.groups().len() != 1 || topology.groups()[0].number != 0 || mask.count_ones() < 2
        {
            return Ok(None);
        }
        validate_group_zero_affinity(process).map_err(|error| format!("{error:?}"))?;
        let selected = 1_u64 << mask.trailing_zeros();
        let selection = CpuSelection::from_group_zero_mask(&topology, selected)
            .map_err(|error| error.to_string())?;
        (
            ControlOwner::ProcessorAffinityHard,
            CpuAllocationRequest::HardAffinity { selection },
            original,
            ProcessValue::Affinity(selected),
        )
    } else {
        let original = query_process_value(process.raw(), &ProcessValue::CpuSets(Vec::new()))?;
        let ProcessValue::CpuSets(original_ids) = &original else {
            return Err("Smoke target CPU Sets could not be read.".to_owned());
        };
        let records = cpu_set_inventory()
            .map_err(|error| format!("Smoke CPU Set inventory failed: {error:?}."))?;
        let (processors, ids) = if scenario == CPU_SETS_PAIR_RUNTIME_EXIT {
            let Some(pair) = cpu_set_pair(records, original_ids)? else {
                return Ok(None);
            };
            (
                pair.map(|entry| entry.0).to_vec(),
                pair.map(|entry| entry.1).to_vec(),
            )
        } else {
            let Some((processor, id)) = records.into_iter().find_map(|record| match record {
                CpuSetRecord::Unallocated { id, processor } if original_ids.as_slice() != [id] => {
                    Some((processor, id))
                }
                _ => None,
            }) else {
                return Ok(None);
            };
            (vec![processor], vec![id])
        };
        let selection =
            CpuSelection::bind(&topology, processors).map_err(|error| error.to_string())?;
        (
            ControlOwner::CpuSetsSoft,
            CpuAllocationRequest::SoftCpuSets { selection },
            original,
            ProcessValue::CpuSets(ids),
        )
    };
    Ok(Some(PlacementCase {
        claim: CpuAllocationClaim {
            target: ProcessControlTarget::automatic(
                target.id,
                "ping.exe".to_owned(),
                target.executable_path.clone().into(),
                target.creation_time,
            ),
            owner,
            request,
            balancing_generation: None,
        },
        topology,
        original,
        expected,
    }))
}

fn is_placement_scenario(scenario: &str) -> bool {
    matches!(
        scenario,
        CPU_SETS_RUNTIME_EXIT | CPU_SETS_PAIR_RUNTIME_EXIT | AFFINITY_RUNTIME_EXIT
    )
}

impl PlacementCase {
    /// Recheck the group attribution after the coordinator's verified write.
    /// This reports the process defaults, never a thread's actual residency.
    fn report_pair(&self) -> Result<(), String> {
        let CpuAllocationRequest::SoftCpuSets { selection } = &self.claim.request else {
            return Ok(());
        };
        let [first, second] = selection.processors() else {
            return Ok(());
        };
        let topology = crate::platform::windows::cpu_allocation::topology::query()
            .map_err(|error| format!("Smoke topology recheck failed: {error:?}."))?;
        selection
            .resolve_processors(&topology)
            .map_err(|error| error.to_string())?;
        let records = cpu_set_inventory()
            .map_err(|error| format!("Smoke CPU Set recheck failed: {error:?}."))?;
        let inventory = index_cpu_sets(records).ok_or("Smoke CPU Set recheck is ambiguous.")?;
        let verified = |cpu: &ProcessorId| match inventory.get(cpu) {
            Some(CpuSetRecord::Unallocated { id, .. }) => Ok((cpu.group, cpu.number, *id)),
            _ => Err("A selected CPU Set became allocated or unavailable."),
        };
        let mut pair = [verified(first)?, verified(second)?];
        pair.sort_unstable_by_key(|entry| entry.2);
        if self.expected != ProcessValue::CpuSets(pair.map(|entry| entry.2).to_vec()) {
            return Err("Smoke CPU Set IDs changed before readiness.".to_owned());
        }
        report(serde_json::json!({"state": "cpu_set_pair", "members": pair}))
    }
}

fn authorize(
    target: &ProcessIdentity,
    cpu_set_baseline: Option<u32>,
    placement: Option<&PlacementCase>,
    command: &RecoveryCommand,
) -> Result<(), String> {
    let allowed = match command {
        RecoveryCommand::Begin {
            entry:
                RecoveryEntry::Process {
                    identity,
                    original,
                    expected,
                },
            ..
        } if placement.is_some() => {
            identity == target
                && placement.is_some_and(|case| {
                    (original == &case.original && expected == &case.expected)
                        || (original == &case.expected && expected == &case.original)
                })
        }
        RecoveryCommand::Begin {
            entry:
                RecoveryEntry::Process {
                    identity,
                    original: ProcessValue::PriorityClass(original),
                    expected: ProcessValue::PriorityClass(expected),
                },
            ..
        } => {
            cpu_set_baseline.is_none()
                && identity == target
                && permitted_priority(*original)
                && permitted_priority(*expected)
        }
        RecoveryCommand::Begin {
            entry:
                RecoveryEntry::Process {
                    identity,
                    original: ProcessValue::CpuSets(original),
                    expected: ProcessValue::CpuSets(expected),
                },
            ..
        } => {
            identity == target
                && cpu_set_baseline.is_some_and(|id| original.as_slice() == [id])
                && expected.is_empty()
        }
        RecoveryCommand::Commit { .. } | RecoveryCommand::Cancel { .. } => true,
        _ => false,
    };
    if allowed {
        Ok(())
    } else {
        Err("Smoke scope permits only the scenario's changes for its exact target.".to_owned())
    }
}

fn permitted_priority(value: u32) -> bool {
    [
        NORMAL_PRIORITY_CLASS,
        BELOW_NORMAL_PRIORITY_CLASS,
        IDLE_PRIORITY_CLASS,
    ]
    .contains(&value)
}

pub(crate) struct HelperRequest {
    scenario: String,
    target: ProcessIdentity,
}

impl HelperRequest {
    pub(crate) fn run(self) -> Result<(), String> {
        let scenario = self.scenario.as_str();
        let target = self.target;
        let process = fixture_process(&target)?;
        let placement = if is_placement_scenario(scenario) {
            Some(
                placement_case(scenario, &target, &process)?
                    .ok_or_else(|| "Smoke placement became unavailable before Begin.".to_owned())?,
            )
        } else {
            None
        };
        let cpu_set_baseline = if scenario == CPU_SETS_SCENARIO {
            let ProcessValue::CpuSets(ids) =
                query_process_value(process.raw(), &ProcessValue::CpuSets(Vec::new()))?
            else {
                return Err("Smoke target CPU Sets could not be read.".to_owned());
            };
            let [id] = ids.as_slice() else {
                return Err("Smoke target must have exactly one CPU Set baseline.".to_owned());
            };
            Some(*id)
        } else {
            None
        };
        run_watchdog_loop(
            BufReader::new(std::io::stdin()),
            std::io::stdout(),
            |_| {}, // The smoke helper returns errors on its pipe without starting the log writer.
            |command| authorize(&target, cpu_set_baseline, placement.as_ref(), command),
            |had_replay_entries| {
                if scenario == CLEAN_RUNTIME_EXIT && had_replay_entries {
                    return Err(
                        "The recovery helper had to replay the clean-exit journal.".to_owned()
                    );
                }
                Ok(())
            },
        )
    }
}

struct Helper {
    child: Option<Child>,
    transport: Option<RecoveryTransport>,
}

impl Helper {
    fn child_mut(&mut self) -> Result<&mut Child, String> {
        self.child
            .as_mut()
            .ok_or_else(|| "Smoke helper process is unavailable.".to_owned())
    }

    fn into_runtime(mut self) -> Result<RecoveryRuntime, String> {
        let transport = self
            .transport
            .take()
            .ok_or_else(|| "Smoke helper transport is unavailable.".to_owned())?;
        let child = self
            .child
            .take()
            .ok_or_else(|| "Smoke helper process is unavailable.".to_owned())?;
        Ok(RecoveryRuntime {
            child,
            transport,
            next_intent_id: 1,
        })
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        drop(self.transport.take());
        let Some(child) = self.child.as_mut() else {
            return;
        };
        drop(child.stdin.take());
        drop(child.stdout.take());
        if wait_for_watchdog(child, Duration::from_secs(5)).is_err() {
            if let Err(error) = stop_owned_helper(child) {
                eprintln!("Smoke helper cleanup failed: {error}");
            }
        }
    }
}

fn stop_owned_helper(child: &mut Child) -> Result<(), String> {
    if child
        .try_wait()
        .map_err(|error| error.to_string())?
        .is_some()
    {
        return Ok(());
    }
    let kill_error = child.kill().err();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if child
            .try_wait()
            .map_err(|error| error.to_string())?
            .is_some()
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "Owned helper did not exit after termination: {kill_error:?}"
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn report(value: serde_json::Value) -> Result<(), String> {
    let mut output = std::io::stdout();
    writeln!(output, "{value}")
        .and_then(|()| output.flush())
        .map_err(|error| format!("Could not report smoke fixture state: {error}"))
}

/// Each variant binds the verified target to its own scenario, with no generic journal API.
pub(crate) enum Request {
    Unsupported,
    Helper(HelperRequest),
    Journal(Journal),
    Placement(Box<Placement>),
    CleanExit(CleanExit),
}

struct Fixture {
    target: ProcessIdentity,
    process: WinHandle,
    rejected: usize,
}

pub(crate) struct Journal {
    fixture: Fixture,
    helper: Helper,
    cpu_set_baseline: Option<u32>,
    apply: bool,
    commit: bool,
}

pub(crate) struct Placement {
    fixture: Fixture,
    helper: Helper,
    placement: PlacementCase,
}

pub(crate) struct CleanExit {
    fixture: Fixture,
    recovery: Mutex<RecoveryClient>,
}

/// Only the actual command line can request a smoke fixture. Keep the target and
/// scenario sealed together so no caller can supply or replace a process identity.
pub(crate) fn requested_fixture() -> Result<Option<Request>, String> {
    let mut arguments = std::env::args_os().skip(1);
    let Some(mode) = arguments.next() else {
        return Ok(None);
    };
    if !mode.as_encoded_bytes().starts_with(b"--recovery-smoke") {
        return Ok(None);
    }
    let scenario = arguments.next();
    let target = arguments.next();
    let request = match (
        mode.to_str(),
        scenario.as_deref().and_then(OsStr::to_str),
        target.as_deref().and_then(OsStr::to_str),
        arguments.next(),
    ) {
        (Some(HELPER_ARGUMENT), Some(scenario), Some(target), None) => {
            Request::Helper(HelperRequest {
                scenario: scenario.to_owned(),
                target: parse_target(target)?,
            })
        }
        (Some(PARENT_ARGUMENT), Some(scenario), Some(target), None) => {
            prepare_parent(scenario, parse_target(target)?)?
        }
        _ => return Err("Invalid recovery-smoke mode or arguments.".to_owned()),
    };
    Ok(Some(request))
}

fn prepare_parent(scenario: &str, target: ProcessIdentity) -> Result<Request, String> {
    if ![
        "committed",
        "pending-applied",
        "pending-unapplied",
        CPU_SETS_SCENARIO,
        CLEAN_RUNTIME_EXIT,
        CPU_SETS_RUNTIME_EXIT,
        CPU_SETS_PAIR_RUNTIME_EXIT,
        AFFINITY_RUNTIME_EXIT,
    ]
    .contains(&scenario)
    {
        return Err("Unknown recovery-smoke scenario.".to_owned());
    }
    let process = fixture_process(&target)?;
    let placement = if is_placement_scenario(scenario) {
        let Some(placement) = placement_case(scenario, &target, &process)? else {
            report(serde_json::json!({ "state": "unsupported" }))?;
            return Ok(Request::Unsupported);
        };
        Some(placement)
    } else {
        None
    };
    let ProcessValue::PriorityClass(observed_priority) =
        query_process_value(process.raw(), &ProcessValue::PriorityClass(0))?
    else {
        return Err("Smoke priority query returned a different process property.".to_owned());
    };
    if observed_priority != NORMAL_PRIORITY_CLASS {
        return Err(format!(
            "Disposable target for {scenario} (PID {}) had priority class {observed_priority:#x} \
             before helper startup, expected Normal ({NORMAL_PRIORITY_CLASS:#x}).",
            target.id
        ));
    }
    let cpu_set_baseline = if scenario == CPU_SETS_SCENARIO {
        let id = cpu_set_inventory()
            .map_err(|error| format!("Smoke CPU Set inventory failed: {error:?}."))?
            .into_iter()
            .find_map(|record| match record {
                CpuSetRecord::Unallocated { id, .. } => Some(id),
                CpuSetRecord::Allocated { .. } => None,
            })
            .ok_or_else(|| "Smoke test requires one unallocated CPU Set.".to_owned())?;
        report(serde_json::json!({"state": "cpu_set_setup", "id": id}))?;
        let mut byte = [0];
        std::io::stdin()
            .read_exact(&mut byte)
            .map_err(|error| format!("Smoke CPU Set setup was not acknowledged: {error}"))?;
        if byte != *b"S" {
            return Err("Invalid smoke CPU Set setup acknowledgment.".to_owned());
        }
        Some(id)
    } else {
        None
    };
    let serialized_target = serde_json::to_string(&target).map_err(|error| error.to_string())?;
    let child = Command::new(std::env::current_exe().map_err(|error| error.to_string())?)
        .args([HELPER_ARGUMENT, scenario, &serialized_target])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|error| format!("Could not start smoke helper: {error}"))?;
    let mut helper = Helper {
        child: Some(child),
        transport: None,
    };
    let child = helper.child_mut()?;
    let helper_identity = process_identity(child.as_raw_handle().cast())?;
    report(serde_json::json!({"state": "spawned", "helper": helper_identity}))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Smoke helper stdin is unavailable.".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Smoke helper stdout is unavailable.".to_owned())?;
    helper.transport = Some(RecoveryTransport::start(
        stdin,
        BufReader::new(stdout),
        Duration::from_secs(2),
        |_| {}, // Host smoke mode has no diagnostics log.
    )?);
    let transport = helper
        .transport
        .as_mut()
        .ok_or_else(|| "Smoke helper transport is unavailable.".to_owned())?;
    let rejected =
        verify_scope_rejections(transport, &target, cpu_set_baseline, placement.as_ref())?;
    let fixture = Fixture {
        target,
        process,
        rejected,
    };
    if scenario == CLEAN_RUNTIME_EXIT {
        return Ok(Request::CleanExit(CleanExit {
            fixture,
            recovery: Mutex::new(install_recovery_fixture(helper.into_runtime()?)?),
        }));
    }
    if let Some(placement) = placement {
        return Ok(Request::Placement(Box::new(Placement {
            fixture,
            helper,
            placement,
        })));
    }
    Ok(Request::Journal(Journal {
        fixture,
        helper,
        cpu_set_baseline,
        apply: scenario != "pending-unapplied",
        commit: scenario == "committed",
    }))
}

impl Journal {
    pub(crate) fn run(self) -> Result<(), String> {
        let Self {
            fixture:
                Fixture {
                    target,
                    process,
                    rejected,
                },
            mut helper,
            cpu_set_baseline,
            apply,
            commit,
        } = self;
        let transport = helper
            .transport
            .as_mut()
            .ok_or_else(|| "Smoke helper transport is unavailable.".to_owned())?;
        let expected_priority = if let Some(id) = cpu_set_baseline {
            transition(
                transport,
                &process,
                &target,
                1,
                (
                    ProcessValue::CpuSets(vec![id]),
                    ProcessValue::CpuSets(Vec::new()),
                ),
                true,
                false,
            )?;
            NORMAL_PRIORITY_CLASS
        } else {
            transition(
                transport,
                &process,
                &target,
                1,
                (
                    ProcessValue::PriorityClass(NORMAL_PRIORITY_CLASS),
                    ProcessValue::PriorityClass(BELOW_NORMAL_PRIORITY_CLASS),
                ),
                true,
                true,
            )?;
            transition(
                transport,
                &process,
                &target,
                2,
                (
                    ProcessValue::PriorityClass(BELOW_NORMAL_PRIORITY_CLASS),
                    ProcessValue::PriorityClass(IDLE_PRIORITY_CLASS),
                ),
                apply,
                commit,
            )?;
            if !apply {
                BELOW_NORMAL_PRIORITY_CLASS
            } else {
                IDLE_PRIORITY_CLASS
            }
        };
        wait_for_exit_request(&target, &process, expected_priority, rejected)?;
        drop(helper.transport.take());
        wait_for_watchdog(helper.child_mut()?, Duration::from_secs(5))
    }
}

fn install_recovery_fixture(helper: RecoveryRuntime) -> Result<RecoveryClient, String> {
    let mut recovery = RUNTIME
        .lock()
        .map_err(|_| "Smoke recovery state is poisoned.".to_owned())?;
    if recovery.is_some() {
        return Err("Smoke recovery was already initialized.".to_owned());
    }
    WATCHDOG_PROCESS_ID.store(helper.child.id(), Ordering::Relaxed);
    *recovery = Some(helper);
    Ok(RecoveryClient {
        completion: Completion::Pending,
    })
}

impl CleanExit {
    pub(crate) fn recovery(&self) -> &Mutex<RecoveryClient> {
        &self.recovery
    }

    pub(crate) fn action(&self) -> ProcessActionTarget {
        let Fixture {
            target, process, ..
        } = &self.fixture;
        ProcessActionTarget {
            id: target.id,
            name: "ping.exe".to_owned(),
            executable_path: target.executable_path.clone().into(),
            creation_time: target.creation_time,
            session_id: process_session_id(target.id),
            is_service_account: process_runs_as_service_account_from_handle(process),
        }
    }

    pub(crate) fn wait_for_exit_request(&self) -> Result<(), String> {
        let Fixture {
            target,
            process,
            rejected,
        } = &self.fixture;
        wait_for_exit_request(target, process, IDLE_PRIORITY_CLASS, *rejected)
    }

    pub(crate) fn verify_blocked(&self, accepted: bool) -> Result<(), String> {
        if accepted
            || query_process_value(self.fixture.process.raw(), &ProcessValue::PriorityClass(0))?
                != ProcessValue::PriorityClass(IDLE_PRIORITY_CLASS)
        {
            return Err("A new priority adjustment was not blocked after helper exit.".to_owned());
        }
        report(serde_json::json!({"state": "acquisition_blocked"}))
    }
}

impl Placement {
    pub(crate) fn run(self) -> Result<(), String> {
        let Fixture {
            target,
            process,
            rejected,
        } = &self.fixture;
        let placement = self.placement;
        let mut recovery = install_recovery_fixture(self.helper.into_runtime()?)?;
        let result = (|| {
            let mut coordinator = CpuAllocationCoordinator::default();
            let mut inventory = CpuSetInventory::default();
            let topology = Ok(&placement.topology);
            let outcome = coordinator
                .apply_policy_claim(&mut inventory, topology, placement.claim.clone(), false)
                .map_err(|error| error.to_string())?;
            if outcome != CpuAllocationApplyOutcome::Applied
                || query_process_value(process.raw(), &placement.expected)? != placement.expected
            {
                return Err("Smoke did not establish an owned CPU placement.".to_owned());
            }
            placement.report_pair()?;
            wait_for_exit_request(target, process, NORMAL_PRIORITY_CLASS, *rejected)?;
            coordinator.shutdown()?;
            if query_process_value(process.raw(), &placement.original)? != placement.original {
                return Err("Smoke did not restore the exact CPU placement baseline.".to_owned());
            }
            if recovery_helper_has_exited() {
                let new_claim = coordinator.apply_policy_claim(
                    &mut inventory,
                    topology,
                    placement.claim,
                    false,
                );
                if new_claim.is_ok()
                    || query_process_value(process.raw(), &placement.original)?
                        != placement.original
                {
                    return Err(
                        "A new CPU placement claim was not blocked after helper exit.".to_owned(),
                    );
                }
                report(serde_json::json!({ "state": "acquisition_blocked" }))?;
            }
            Ok(())
        })();
        result.and(recovery.finish())
    }
}

fn wait_for_exit_request(
    target: &ProcessIdentity,
    process: &WinHandle,
    expected_priority: u32,
    rejected: usize,
) -> Result<(), String> {
    let current = query_process_value(process.raw(), &ProcessValue::PriorityClass(0))?;
    if current != ProcessValue::PriorityClass(expected_priority) {
        return Err("Smoke target did not reach its verified pre-recovery state.".to_owned());
    }
    report(serde_json::json!({
        "state": "ready",
        "target": target.id,
        "priority": expected_priority,
        "rejected": rejected,
    }))?;
    let mut byte = [0_u8; 1];
    if std::io::stdin()
        .read(&mut byte)
        .map_err(|error| error.to_string())?
        != 0
    {
        return Err("Close fixture-parent stdin to request clean EOF.".to_owned());
    }
    Ok(())
}

fn transition(
    transport: &mut RecoveryTransport,
    process: &WinHandle,
    target: &ProcessIdentity,
    id: u64,
    values: (ProcessValue, ProcessValue),
    apply: bool,
    commit: bool,
) -> Result<(), String> {
    let (original, expected) = values;
    transport.send(RecoveryCommand::Begin {
        id,
        entry: RecoveryEntry::Process {
            identity: target.clone(),
            original,
            expected: expected.clone(),
        },
    })?;
    if apply {
        apply_process_value(process.raw(), &expected)?;
        if query_process_value(process.raw(), &expected)? != expected {
            return Err("Native smoke process value verification failed.".to_owned());
        }
    }
    if commit {
        transport.send(RecoveryCommand::Commit { id })?;
    }
    Ok(())
}

fn verify_scope_rejections(
    transport: &mut RecoveryTransport,
    target: &ProcessIdentity,
    cpu_set_baseline: Option<u32>,
    placement: Option<&PlacementCase>,
) -> Result<usize, String> {
    let mut stale = target.clone();
    stale.creation_time = stale.creation_time.wrapping_add(1);
    let entries = [
        RecoveryEntry::PowerPlan {
            original_guid: "forbidden".to_owned(),
            expected_guid: "forbidden".to_owned(),
        },
        RecoveryEntry::SuspendedJob {
            name: "forbidden".to_owned(),
            process: target.clone(),
        },
        RecoveryEntry::ThreadPriority {
            process: target.clone(),
            thread_id: 0,
            thread_creation_time: 0,
            original: 0,
            expected: 0,
        },
        RecoveryEntry::Process {
            identity: target.clone(),
            original: ProcessValue::Affinity(0),
            expected: ProcessValue::Affinity(0),
        },
        RecoveryEntry::Process {
            identity: stale.clone(),
            original: ProcessValue::PriorityClass(NORMAL_PRIORITY_CLASS),
            expected: ProcessValue::PriorityClass(IDLE_PRIORITY_CLASS),
        },
        RecoveryEntry::Process {
            identity: target.clone(),
            original: ProcessValue::PriorityClass(NORMAL_PRIORITY_CLASS),
            expected: ProcessValue::PriorityClass(HIGH_PRIORITY_CLASS),
        },
    ];
    let cpu_set_entries = cpu_set_baseline.into_iter().flat_map(|id| {
        let singleton = ProcessValue::CpuSets(vec![id]);
        let cleared = ProcessValue::CpuSets(Vec::new());
        [
            RecoveryEntry::Process {
                identity: stale.clone(),
                original: singleton.clone(),
                expected: cleared.clone(),
            },
            RecoveryEntry::Process {
                identity: target.clone(),
                original: singleton.clone(),
                expected: singleton,
            },
            RecoveryEntry::Process {
                identity: target.clone(),
                original: cleared.clone(),
                expected: cleared,
            },
        ]
    });
    let pair_entries = match placement {
        Some(PlacementCase {
            original,
            expected: ProcessValue::CpuSets(ids),
            ..
        }) if ids.len() == 2 => Some([
            RecoveryEntry::Process {
                identity: stale.clone(),
                original: original.clone(),
                expected: ProcessValue::CpuSets(ids.clone()),
            },
            RecoveryEntry::Process {
                identity: target.clone(),
                original: original.clone(),
                expected: ProcessValue::CpuSets(vec![ids[0]]),
            },
        ]),
        _ => None,
    };
    let mut rejected = 0;
    for entry in entries
        .into_iter()
        .chain(cpu_set_entries)
        .chain(pair_entries.into_iter().flatten())
    {
        let id = 100 + rejected as u64;
        match transport.send(RecoveryCommand::Begin { id, entry }) {
            Err(error) if error.contains("Smoke scope permits only") => rejected += 1,
            other => {
                let _ = transport.send(RecoveryCommand::Cancel { id });
                return Err(format!(
                    "Smoke helper accepted or mishandled an out-of-scope command: {other:?}"
                ));
            }
        }
    }
    Ok(rejected)
}

#[test]
fn cpu_set_pair_prefers_distinct_groups_and_skips_the_original_pair() {
    let a = ProcessorId {
        group: 0,
        number: 0,
    };
    let b = ProcessorId {
        group: 0,
        number: 63,
    };
    let c = ProcessorId {
        group: 2,
        number: 63,
    };
    let set = |processor, id| CpuSetRecord::Unallocated { processor, id };
    let reserved = CpuSetRecord::Allocated {
        processor: ProcessorId {
            group: 1,
            number: 0,
        },
        id: 23,
    };
    let local = vec![set(b, 900), reserved, set(a, 500)];
    assert_eq!(
        cpu_set_pair(local.clone(), &[]).unwrap(),
        Some([(a, 500), (b, 900)])
    );
    assert_eq!(cpu_set_pair(local.clone(), &[500, 900]).unwrap(), None);
    let mut records = local;
    records.insert(0, set(c, 7));
    assert_eq!(
        cpu_set_pair(records.clone(), &[7, 500]).unwrap(),
        Some([(c, 7), (b, 900)])
    );
    records.push(set(
        ProcessorId {
            group: 1,
            number: 3,
        },
        900,
    ));
    assert!(cpu_set_pair(records, &[]).is_err());
}
