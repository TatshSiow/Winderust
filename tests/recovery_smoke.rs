#![cfg(all(windows, feature = "recovery-smoke"))]
#![warn(clippy::undocumented_unsafe_blocks)]
#![warn(unsafe_op_in_unsafe_fn)]

mod fixture_control;
use fixture_control::{wait_child, HelperGuard, Identity, OwnedChild, Target, TIMEOUT};
use serde::Deserialize;
use std::{
    ffi::OsString,
    io::{BufRead, BufReader, Read, Write},
    os::windows::{ffi::OsStringExt, process::CommandExt},
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver},
};
use windows_sys::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW, IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
};

const CPU_SETS_PENDING_APPLIED: &str = "cpu-sets-pending-applied";
const CLEAN_RUNTIME_EXIT: &str = "clean-runtime-exit";
const CPU_SETS_RUNTIME_EXIT: &str = "cpu-sets-runtime-exit";
const CPU_SETS_PAIR_RUNTIME_EXIT: &str = "cpu-sets-pair-runtime-exit";
const AFFINITY_RUNTIME_EXIT: &str = "affinity-runtime-exit";

#[derive(Debug, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum FixtureState {
    CpuSetSetup {
        id: u32,
    },
    Spawned {
        helper: Identity,
    },
    CpuSetPair {
        members: [(u16, u8, u32); 2],
    },
    Ready {
        target: u32,
        priority: u32,
        rejected: usize,
    },
    AcquisitionBlocked,
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FixtureExit {
    Clean,
    KillParent,
    KillHelper,
    KillBoth,
}

#[derive(Debug)]
enum NativeResult {
    Verified,
    VerifiedDistinctGroups,
    VerifiedSingleGroup,
    SkippedUnsupported,
}

fn record_native(scenario: &str, exit: FixtureExit, result: NativeResult) -> Result<(), String> {
    let marker = if scenario == CPU_SETS_PAIR_RUNTIME_EXIT {
        "recovery-soft-pair"
    } else {
        "recovery-native"
    };
    let evidence = format!("{marker} {scenario} {exit:?} {result:?}");
    // Write directly so passing tests cannot hide unsupported subcases in libtest's capture.
    writeln!(std::io::stderr(), "{evidence}").map_err(|error| error.to_string())?;
    if matches!(result, NativeResult::SkippedUnsupported)
        && std::env::var_os("WINDERUST_REQUIRE_NATIVE_RECOVERY").is_some()
    {
        return Err(evidence);
    }
    Ok(())
}

#[test]
fn committed_chain_restores_after_pipe_eof() -> Result<(), String> {
    exercise("committed", FixtureExit::Clean)
}

#[test]
fn runtime_restores_priority_before_finishing_recovery() -> Result<(), String> {
    exercise(CLEAN_RUNTIME_EXIT, FixtureExit::Clean)
}

#[test]
fn runtime_blocks_new_priority_and_restores_owned_priority_after_helper_termination(
) -> Result<(), String> {
    exercise(CLEAN_RUNTIME_EXIT, FixtureExit::KillHelper)
}

#[test]
fn surviving_target_keeps_priority_after_both_recovery_owners_terminate() -> Result<(), String> {
    exercise(CLEAN_RUNTIME_EXIT, FixtureExit::KillBoth)
}

#[test]
fn surviving_target_keeps_placement_after_both_recovery_owners_terminate() -> Result<(), String> {
    exercise(CPU_SETS_RUNTIME_EXIT, FixtureExit::KillBoth)?;
    exercise(AFFINITY_RUNTIME_EXIT, FixtureExit::KillBoth)
}

#[test]
fn committed_chain_restores_after_parent_death() -> Result<(), String> {
    exercise("committed", FixtureExit::KillParent)
}

#[test]
fn applied_pending_intent_restores_after_pipe_eof() -> Result<(), String> {
    exercise("pending-applied", FixtureExit::Clean)
}

#[test]
fn applied_pending_intent_restores_after_parent_death() -> Result<(), String> {
    exercise("pending-applied", FixtureExit::KillParent)
}

#[test]
fn unapplied_pending_intent_preserves_older_baseline_after_pipe_eof() -> Result<(), String> {
    exercise("pending-unapplied", FixtureExit::Clean)
}

#[test]
fn unapplied_pending_intent_preserves_older_baseline_after_parent_death() -> Result<(), String> {
    exercise("pending-unapplied", FixtureExit::KillParent)
}

#[test]
fn cleared_cpu_set_restores_its_exact_baseline_after_parent_death() -> Result<(), String> {
    exercise(CPU_SETS_PENDING_APPLIED, FixtureExit::KillParent)
}

#[test]
fn owned_cpu_sets_restore_after_either_recovery_owner_terminates() -> Result<(), String> {
    exercise(CPU_SETS_RUNTIME_EXIT, FixtureExit::KillParent)?;
    exercise(CPU_SETS_RUNTIME_EXIT, FixtureExit::KillHelper)
}

#[test]
fn owned_cpu_set_pair_restores_after_either_recovery_owner_terminates() -> Result<(), String> {
    exercise(CPU_SETS_PAIR_RUNTIME_EXIT, FixtureExit::KillParent)?;
    exercise(CPU_SETS_PAIR_RUNTIME_EXIT, FixtureExit::KillHelper)
}

#[test]
fn owned_processor_affinity_restores_after_either_recovery_owner_terminates() -> Result<(), String>
{
    exercise(AFFINITY_RUNTIME_EXIT, FixtureExit::KillParent)?;
    exercise(AFFINITY_RUNTIME_EXIT, FixtureExit::KillHelper)
}

#[test]
fn smoke_mode_rejects_non_unicode_arguments_without_panicking() -> Result<(), String> {
    let invalid = OsString::from_wide(&[0xd800]);
    let mut child = OwnedChild(
        Command::new(env!("CARGO_BIN_EXE_winderust"))
            .args(["--recovery-smoke-parent", "committed"])
            .arg(invalid)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|error| format!("Could not start fixture: {error}"))?,
    );
    assert_eq!(wait_child(&mut child.0)?.code(), Some(2));
    Ok(())
}

fn exercise(scenario: &str, exit: FixtureExit) -> Result<(), String> {
    let mut target = Target::spawn()?;
    let identity = target.identity()?;
    let observed_priority = target.priority()?;
    if observed_priority != NORMAL_PRIORITY_CLASS {
        return Err(format!(
            "Disposable target for {scenario} (PID {}) had priority class {observed_priority:#x} \
             at the initial check, expected Normal ({NORMAL_PRIORITY_CLASS:#x}).",
            identity.id
        ));
    }
    let mut expected_affinity = (scenario == AFFINITY_RUNTIME_EXIT)
        .then(|| target.affinity())
        .transpose()?;
    let mut expected_cpu_sets =
        matches!(scenario, CPU_SETS_RUNTIME_EXIT | CPU_SETS_PAIR_RUNTIME_EXIT)
            .then(|| target.default_cpu_sets())
            .transpose()?;
    let identity_json = serde_json::to_string(&identity).map_err(|error| error.to_string())?;
    let mut parent = OwnedChild(
        Command::new(env!("CARGO_BIN_EXE_winderust"))
            .args(["--recovery-smoke-parent", scenario, &identity_json])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|error| format!("Could not start fixture parent: {error}"))?,
    );
    let messages = read_fixture_messages(
        parent
            .0
            .stdout
            .take()
            .ok_or_else(|| "Fixture stdout is unavailable.".to_owned())?,
    );
    let cpu_set_baseline = if scenario == CPU_SETS_PENDING_APPLIED {
        let FixtureState::CpuSetSetup { id } = next_state(&messages)? else {
            return Err("Expected a CPU Set ID before starting the helper.".to_owned());
        };
        target.seed_default_cpu_set(id)?;
        parent
            .0
            .stdin
            .as_mut()
            .ok_or_else(|| "Fixture stdin is unavailable.".to_owned())?
            .write_all(b"S")
            .map_err(|error| format!("Could not acknowledge the CPU Set baseline: {error}"))?;
        Some(id)
    } else {
        None
    };
    let spawned = next_state(&messages)?;
    if matches!(spawned, FixtureState::Unsupported)
        && (expected_affinity.is_some() || expected_cpu_sets.is_some())
        && wait_child(&mut parent.0)?.success()
    {
        return record_native(scenario, exit, NativeResult::SkippedUnsupported);
    }
    let FixtureState::Spawned { helper } = spawned else {
        return Err("Expected helper identity before readiness.".to_owned());
    };
    let helper = HelperGuard::open(&helper)?;
    let pair = if scenario == CPU_SETS_PAIR_RUNTIME_EXIT {
        let FixtureState::CpuSetPair { members } = next_state(&messages)? else {
            return Err("Expected two verified processor and CPU Set mappings.".into());
        };
        Some(members)
    } else {
        None
    };
    let FixtureState::Ready {
        target: reported_target,
        priority: reported_priority,
        rejected,
    } = next_state(&messages)?
    else {
        return Err("Expected readiness after helper identity.".to_owned());
    };
    let expected = match scenario {
        "pending-unapplied" => BELOW_NORMAL_PRIORITY_CLASS,
        CPU_SETS_PENDING_APPLIED
        | CPU_SETS_RUNTIME_EXIT
        | CPU_SETS_PAIR_RUNTIME_EXIT
        | AFFINITY_RUNTIME_EXIT => NORMAL_PRIORITY_CLASS,
        _ => IDLE_PRIORITY_CLASS,
    };
    let expected_rejections = match scenario {
        CPU_SETS_PENDING_APPLIED => 9,
        CPU_SETS_PAIR_RUNTIME_EXIT => 8,
        _ => 6,
    };
    if reported_target != identity.id
        || reported_priority != expected
        || rejected != expected_rejections
        || target.priority()? != expected
    {
        return Err(
            "Fixture readiness did not establish acknowledged transitions and scope rejection."
                .to_owned(),
        );
    }
    if cpu_set_baseline.is_some() && !target.default_cpu_sets()?.is_empty() {
        return Err("The target CPU Set was not cleared before parent termination.".to_owned());
    }
    // With neither owner alive the surviving child keeps its verified applied state.
    if let Some(expected) = &mut expected_affinity {
        let applied = target.affinity()?;
        if applied == *expected {
            return Err(
                "The target reached readiness without applying Processor Affinity.".to_owned(),
            );
        }
        if exit == FixtureExit::KillBoth {
            *expected = applied;
        }
    }
    let mut result = NativeResult::Verified;
    if let Some(expected) = &mut expected_cpu_sets {
        let applied = target.default_cpu_sets()?;
        if applied == *expected {
            return Err("The target reached readiness without applying CPU Sets.".to_owned());
        }
        if let Some([(g0, n0, a), (g1, n1, b)]) = pair {
            if n0 >= 64 || n1 >= 64 || (g0, n0) == (g1, n1) || a >= b || applied != [a, b] {
                return Err("The applied CPU Sets do not verify both selected processors.".into());
            }
            result = if g0 == g1 {
                NativeResult::VerifiedSingleGroup
            } else {
                NativeResult::VerifiedDistinctGroups
            };
        } else if applied.len() != 1 {
            return Err("Expected exactly one applied CPU Set.".into());
        }
        if exit == FixtureExit::KillBoth {
            *expected = applied;
        }
    }
    let kill_helper = matches!(exit, FixtureExit::KillHelper | FixtureExit::KillBoth);
    let kill_parent = matches!(exit, FixtureExit::KillParent | FixtureExit::KillBoth);
    if kill_helper {
        helper.terminate()?;
    }
    if kill_parent {
        parent
            .0
            .kill()
            .map_err(|error| format!("Could not terminate the fixture parent: {error}"))?;
    } else {
        drop(parent.0.stdin.take());
    }
    if exit == FixtureExit::KillHelper
        && !matches!(next_state(&messages)?, FixtureState::AcquisitionBlocked)
    {
        return Err("Fixture did not verify new acquisition was blocked.".to_owned());
    }
    let status = wait_child(&mut parent.0)?;
    if kill_parent && status.success() {
        return Err("Terminated fixture parent reported a successful exit.".to_owned());
    }
    if exit == FixtureExit::KillHelper && status.code() != Some(2) {
        return Err(format!("Fixture did not report helper failure: {status}."));
    }
    if exit == FixtureExit::Clean && !status.success() {
        return Err(format!("Fixture parent failed during clean EOF: {status}."));
    }
    if !kill_helper {
        let code = helper.exit_code()?;
        if code != 0 {
            return Err(format!("Smoke helper exited with code {code}."));
        }
    }
    if target.has_exited()? {
        return Err("Disposable target exited before restoration could be established.".to_owned());
    }
    let expected_priority = if exit == FixtureExit::KillBoth {
        expected
    } else {
        NORMAL_PRIORITY_CLASS
    };
    let actual = target.priority()?;
    if actual != expected_priority {
        return Err(format!(
            "Disposable target has priority {actual}, expected {expected_priority}."
        ));
    }
    if let Some(expected) = cpu_set_baseline {
        let restored = target.default_cpu_sets()?;
        if restored != [expected] {
            return Err(format!(
                "Helper exited with CPU Set {restored:?}. Expected original CPU Set {expected}."
            ));
        }
        println!("Restored default CPU Set {expected} after fixture parent termination.");
    }
    if let Some(expected) = expected_affinity {
        let actual = target.affinity()?;
        if actual != expected {
            return Err(format!(
                "Processor Affinity is {actual:#x}, expected {expected:#x}."
            ));
        }
        println!("Verified Processor Affinity {expected:#x} in {scenario}.");
    }
    if let Some(expected) = expected_cpu_sets {
        let actual = target.default_cpu_sets()?;
        if actual != expected {
            return Err(format!(
                "Default CPU Sets are {actual:?}, expected {expected:?}."
            ));
        }
        println!("Verified default CPU Sets {expected:?} in {scenario}.");
    }
    record_native(scenario, exit, result)
}

fn read_fixture_messages(stdout: std::process::ChildStdout) -> Receiver<Result<String, String>> {
    let (sender, receiver) = mpsc::sync_channel(2);
    // This reader owns only stdout. Keep state waits bounded instead of joining a
    // stalled pipe; the owned-parent cleanup closes its writer on every exit path.
    std::thread::spawn(move || {
        let mut input = BufReader::new(stdout);
        loop {
            let mut line = String::new();
            let result = match input.by_ref().take(16 * 1024).read_line(&mut line) {
                Ok(0) => return,
                Ok(_) if line.ends_with('\n') => Ok(line),
                Ok(_) => Err(
                    "Fixture output exceeded its bounded line length or ended mid-line.".to_owned(),
                ),
                Err(error) => Err(format!("Could not read fixture output: {error}")),
            };
            let failed = result.is_err();
            if sender.send(result).is_err() || failed {
                return;
            }
        }
    });
    receiver
}

fn next_state(messages: &Receiver<Result<String, String>>) -> Result<FixtureState, String> {
    let line = messages
        .recv_timeout(TIMEOUT)
        .map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => {
                format!("Fixture did not report the next state within {TIMEOUT:?}.")
            }
            mpsc::RecvTimeoutError::Disconnected => {
                "Fixture output closed before reporting the next state.".to_owned()
            }
        })??;
    serde_json::from_str(&line).map_err(|error| format!("Invalid fixture state: {error}: {line}"))
}

#[test]
fn fixture_state_reports_closed_output() {
    let (sender, messages) = mpsc::channel();
    drop(sender);
    assert_eq!(
        next_state(&messages).unwrap_err(),
        "Fixture output closed before reporting the next state."
    );
}
