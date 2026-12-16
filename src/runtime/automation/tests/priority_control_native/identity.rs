use super::{CycleObservations, OwnedChild, RuntimeCore, Settings};
use crate::{
    config::{
        ProcessDynamicPriorityBoostSetting as Boost, ProcessIoPrioritySetting as Io,
        ProcessMemoryPrioritySetting as Memory,
    },
    foreground::{
        capture_process_action_target, process_list::observe_policy_process_metadata, ProcessInfo,
    },
    platform::windows::{
        process_properties::ProcessProperties, verified_process::with_unavailable_identity,
    },
    rules::execution_failure_suppression_threshold,
};
use std::{os::windows::process::CommandExt, path::PathBuf, process::Command};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, NORMAL_PRIORITY_CLASS,
};

#[test]
#[ignore = "changes and restores three priorities on one owned suspended Windows process"]
fn unavailable_identity_retries_memory_io_and_boost_without_auto_exclusion(
) -> Result<(), Box<dyn std::error::Error>> {
    let image = PathBuf::from(std::env::var_os("SystemRoot").ok_or("Missing SystemRoot")?)
        .join(r"System32\PING.EXE");
    let child = OwnedChild(
        Command::new(&image)
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED | NORMAL_PRIORITY_CLASS)
            .spawn()?,
    );
    let target = capture_process_action_target(child.0.id(), &image, false)?;
    let mut row = ProcessInfo::from_entry(target.id, std::process::id(), target.name.clone());
    observe_policy_process_metadata(&mut row, true);
    assert_eq!(row.creation_time, Some(target.creation_time));

    // Every read independently reopens the exact child outside the denial hook.
    let read = || -> Result<_, Box<dyn std::error::Error>> {
        let properties = ProcessProperties::open(&target, false)?;
        Ok((
            properties.memory_priority()?,
            properties.io_priority()?,
            properties.dynamic_priority_boost()?,
        ))
    };
    let baseline = read()?;
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.general.allow_cross_session_process_control = false;
    let memory = &mut settings.memory_priority;
    memory.enabled = true;
    memory.foreground_detection_enabled = false;
    memory.visible_window_detection_enabled = false;
    memory.preserve_background_priority = false;
    memory.background_priority = if baseline.0 == Memory::Low {
        Memory::Medium
    } else {
        Memory::Low
    };
    let io = &mut settings.io_priority;
    io.enabled = true;
    io.foreground_detection_enabled = false;
    io.visible_window_detection_enabled = false;
    io.preserve_background_priority = false;
    io.background_priority = if baseline.1 == Io::VeryLow {
        Io::Low
    } else {
        Io::VeryLow
    };
    let boost = &mut settings.dynamic_priority_boost;
    boost.enabled = true;
    boost.foreground_detection_enabled = false;
    boost.visible_window_detection_enabled = false;
    boost.background_boost = if baseline.2 == Boost::Enabled {
        Boost::Disabled
    } else {
        Boost::Enabled
    };
    let requested = (
        memory.background_priority,
        io.background_priority,
        boost.background_boost,
    );

    let mut runner = RuntimeCore::default();
    let attempts = usize::from(execution_failure_suppression_threshold()) + 1;
    for pass in 0..=attempts {
        let mut update = || {
            let mut observations = CycleObservations::with_processes(vec![row.clone()])
                .with_foreground_source(|| None);
            (
                runner.run_memory_priority_update(&settings, false, &mut observations),
                runner.run_io_priority_update(&settings, false, &mut observations),
                runner.run_dynamic_priority_boost_update(&settings, false, &mut observations),
            )
        };
        let withheld = pass < attempts;
        let (memory, io, boost) = if withheld {
            with_unavailable_identity(target.id, update)
        } else {
            update()
        };
        assert!(memory.auto_excluded_processes.is_empty(), "{memory:?}");
        assert!(io.auto_excluded_processes.is_empty(), "{io:?}");
        assert!(boost.auto_excluded_processes.is_empty(), "{boost:?}");
        assert_eq!(
            [
                memory.failed_processes,
                io.failed_processes,
                boost.failed_processes
            ],
            [usize::from(withheld); 3],
            "{memory:?} {io:?} {boost:?}"
        );
        assert_eq!(
            [
                memory.adjusted_processes,
                io.adjusted_processes,
                boost.adjusted_processes
            ],
            [usize::from(!withheld); 3],
            "{memory:?} {io:?} {boost:?}"
        );
        assert_eq!(read()?, if withheld { baseline } else { requested });
        if withheld {
            let summaries = runner.action_log.summaries();
            assert_eq!(summaries.len(), 3);
            for summary in summaries.values() {
                assert_eq!(summary.successful_actions, 0);
                assert_eq!(summary.failed_actions, pass + 1);
            }
        }
    }
    runner.shutdown()?;
    assert_eq!(read()?, baseline);
    println!("Memory, I/O, Boost: {attempts} unverified passes unchanged at {baseline:?}, applied {requested:?}, restored {baseline:?}");
    Ok(())
}
