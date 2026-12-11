use super::*;
use std::{
    path::PathBuf,
    process::{Child, Command},
};

#[test]
#[ignore = "modifies and restores threads in a disposable Windows process; run in explicit integration QA"]
fn thread_priority_live_apply_and_clean_release() -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};

    struct DisposableProcess(Child);

    impl Drop for DisposableProcess {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let mut executable_path = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .ok_or_else(|| "SystemRoot is unavailable.".to_owned())?;
    executable_path.push(r"System32\PING.EXE");
    // A running child can create a new thread between the one-shot action and its readback.
    let child = Command::new(&executable_path)
        .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
        .spawn()
        .map_err(|error| format!("Could not start disposable process: {error}"))?;
    let child = DisposableProcess(child);
    let deadline = Instant::now() + Duration::from_secs(2);
    let target = loop {
        match crate::foreground::capture_process_action_target(child.0.id(), &executable_path, true)
        {
            Ok(target) => break target,
            Err(_) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(error) => return Err(error.to_string()),
        }
    };
    let baseline = current_process_thread_priority(&target, true, &mut ThreadInventory::default())?
        .ok_or_else(|| "Disposable process started with mixed thread priorities.".to_owned())?;
    let expected = if baseline == ProcessThreadPrioritySetting::BelowNormal {
        ProcessThreadPrioritySetting::AboveNormal
    } else {
        ProcessThreadPrioritySetting::BelowNormal
    };
    let mut controller = ThreadPriorityController::default();

    controller
        .apply_process_list_action(&target, expected, true, &Default::default())
        .map_err(|error| error.to_string())?;
    assert_eq!(
        current_process_thread_priority(&target, true, &mut ThreadInventory::default())?,
        Some(expected)
    );
    assert!(controller
        .restore_process_list_action(&target, expected, true, &Default::default())
        .map_err(|error| error.to_string())?);
    assert_eq!(
        current_process_thread_priority(&target, true, &mut ThreadInventory::default())?,
        Some(baseline)
    );
    controller.shutdown()?;
    Ok(())
}
