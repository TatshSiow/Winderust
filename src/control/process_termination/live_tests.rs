use super::*;
use std::path::PathBuf;

#[test]
#[ignore = "trims and terminates its own disposable Windows process; run in integration QA"]
fn live_trim_and_termination_validate_identity() -> Result<(), String> {
    use crate::control::memory_trim::{MemoryTrimController, MemoryTrimOutcome};
    use std::{
        io::BufRead,
        os::windows::process::CommandExt,
        process::{Command, Stdio},
    };

    struct DisposableProcess(std::process::Child);

    impl Drop for DisposableProcess {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let executable = PathBuf::from(std::env::var_os("SystemRoot").ok_or("SystemRoot missing")?)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut child = DisposableProcess(Command::new(&executable)
        .args(["-NoProfile", "-Command", "$a = New-Object byte[] 67108864; for ($i=0; $i -lt $a.Length; $i+=4096) { $a[$i]=1 }; [Console]::WriteLine('ready'); Start-Sleep -Seconds 30"])
        .creation_flags(0x0800_0000)
        .stdout(Stdio::piped()).spawn().map_err(|e| e.to_string())?);
    let mut ready = String::new();
    std::io::BufReader::new(child.0.stdout.take().ok_or("No stdout")?)
        .read_line(&mut ready)
        .map_err(|e| e.to_string())?;
    assert_eq!(ready.trim(), "ready");
    let target = crate::foreground::capture_process_action_target(child.0.id(), &executable, false)
        .map_err(|e| e.to_string())?;
    let control_target = ProcessControlTarget::from_action_target(&target);
    let mut trim = MemoryTrimController::default();
    let before = trim
        .sample(&control_target, false, true)
        .map_err(|e| e.to_string())?;
    assert!(before.working_set_bytes >= 64 * 1024 * 1024);
    let declined = trim
        .trim(&control_target, false, u64::MAX)
        .map_err(|e| e.to_string())?;
    assert_eq!(declined, MemoryTrimOutcome::BelowMinimumWorkingSet);
    let outcome = trim
        .trim(&control_target, false, 64 * 1024 * 1024)
        .map_err(|e| e.to_string())?;
    assert!(matches!(
        outcome,
        MemoryTrimOutcome::Trimmed {
            working_set_reduction_bytes: Some(bytes)
        } if bytes > 0
    ));
    assert!(child.0.try_wait().map_err(|e| e.to_string())?.is_none());

    let mut termination = ProcessTerminationController::default();
    let mut stale = target.clone();
    stale.creation_time = stale.creation_time.wrapping_add(1);
    let rejected =
        termination.terminate_batch(vec![target.clone(), stale], false, &Default::default());
    assert!(rejected.preflight_failed);
    assert!(child.0.try_wait().map_err(|e| e.to_string())?.is_none());
    termination
        .terminate_batch(vec![target], false, &Default::default())
        .into_termination_result()?;
    child.0.wait().map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
#[ignore = "trims and stops a disposable guarded-name executable under target"]
fn saved_guard_controls_trim_and_termination_of_the_captured_instance() {
    use crate::{config::ProcessGuardSettings, control::memory_trim::MemoryTrimController};
    crate::control::process_guard_fixture::with_guarded_process("stop", |process, path, child| {
        let target =
            crate::foreground::capture_process_action_target(process.id, path, false).unwrap();
        let mut guard = ProcessGuardSettings::default();
        let mut trim = MemoryTrimController::default();
        let mut stop = ProcessTerminationController::default();
        let control_target = ProcessControlTarget::from_action_target(&target);
        assert!(matches!(
            trim.trim(&control_target.clone().with_process_guard(&guard), false, 1),
            Err(crate::control::process::ProcessControlError::AccessDenied(
                _
            ))
        ));
        guard.set_enabled(&target.name, false);
        trim.trim(&control_target.with_process_guard(&guard), false, 1)
            .unwrap();
        guard.set_enabled(&target.name, true);
        assert!(
            stop.terminate_batch(vec![target.clone()], false, &guard)
                .preflight_failed
        );
        assert!(child.try_wait().unwrap().is_none());
        guard.set_enabled(&target.name, false);
        assert_eq!(
            stop.terminate_batch(vec![target], false, &guard)
                .into_termination_result()
                .unwrap(),
            1
        );
        child.wait().unwrap();
    });
}
