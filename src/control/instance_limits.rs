//! Read-only Instance Limits acquisition. Unknown protected targets are never absence evidence.
use std::path::PathBuf;

use crate::{
    config::{ExecutableSelector, ProcessGuardSettings},
    foreground::{
        ensure_process_action_target_access_on_handle, ProcessActionAccess, ProcessActionTarget,
    },
    platform::windows::instance_limits as native,
    process_values::instance_limits::CountObservation,
};

pub(crate) use native::{member_state, paths_equal, Member, MemberState, MembershipObservation};

/// A counts pass exposes only totals and handle-free path and generation evidence.
/// Each observation handle is released as its row is consumed or the iterator drops.
pub(crate) fn collect_counts(
    selectors: &[&ExecutableSelector],
    guard: &ProcessGuardSettings,
) -> impl ExactSizeIterator<Item = (CountObservation, impl Iterator<Item = (String, u32, u64)>)> {
    collect(selectors, guard, native::Catalog::Counts)
        .into_iter()
        .map(|observation| {
            let (count, members) = observation.into_counted_members();
            (
                count,
                members
                    .into_iter()
                    .map(|member| (member.path, member.id, member.creation_time)),
            )
        })
}

#[cfg(test)]
pub(crate) fn collect_members(paths: &[String]) -> Vec<MembershipObservation> {
    let selectors: Vec<_> = paths
        .iter()
        .cloned()
        .map(ExecutableSelector::from)
        .collect();
    collect_selector_members(
        &selectors.iter().collect::<Vec<_>>(),
        &ProcessGuardSettings::default(),
    )
}

/// Captures read-only verified members; callers must acquire fresh mutation authority separately.
pub(crate) fn collect_selector_members(
    selectors: &[&ExecutableSelector],
    guard: &ProcessGuardSettings,
) -> Vec<MembershipObservation> {
    collect(selectors, guard, native::Catalog::Placement)
}

fn collect(
    selectors: &[&ExecutableSelector],
    guard: &ProcessGuardSettings,
    catalog: native::Catalog,
) -> Vec<MembershipObservation> {
    native::collect(
        selectors,
        catalog,
        &|name| guard.excludes(name),
        |id, path, creation_time, process| {
            if id == std::process::id() || crate::backend::is_helper_process(id) {
                return Err("Winderust and its recovery helper cannot be monitored.".into());
            }
            let path = PathBuf::from(path);
            let name = path
                .file_name()
                .and_then(|value| value.to_str())
                .ok_or_else(|| "The process image name is unavailable.".to_owned())?;
            let target = ProcessActionTarget {
                id,
                name: name.to_owned(),
                executable_path: path,
                creation_time,
                session_id: None,
                is_service_account: None,
            };
            ensure_process_action_target_access_on_handle(
                &target,
                ProcessActionAccess::SafetyOnly,
                process,
                guard.allows_listed_path(&target.executable_path),
            )
        },
    )
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, Write},
        os::windows::process::CommandExt,
        path::Path,
        process::{Child, Command, Stdio},
        sync::mpsc,
        time::{Duration, Instant},
    };

    use super::*;

    #[test]
    #[ignore = "Owned fixture entry point; run through native_counts_only_the_selected_image_path"]
    fn native_worker() {
        let (send, receive) = mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            let _ = std::io::stdin().lock().read_line(&mut line);
            let _ = send.send(());
        });
        let _ = receive.recv_timeout(Duration::from_secs(30));
    }

    struct Worker(Child);

    impl Worker {
        fn start(path: &Path) -> Self {
            Self(
                Command::new(path)
                    .args([
                        "--ignored",
                        "--exact",
                        "control::instance_limits::tests::native_worker",
                    ])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .creation_flags(0x0800_0000)
                    .spawn()
                    .unwrap(),
            )
        }
    }

    impl Drop for Worker {
        fn drop(&mut self) {
            if let Some(mut input) = self.0.stdin.take() {
                let _ = input.write_all(b"\n");
            }
            self.0.wait().unwrap();
        }
    }

    fn await_members(path: &str, expected: &[u32]) -> Vec<Member> {
        let deadline = Instant::now() + Duration::from_secs(5);
        // An elevated runner can prove a system process is out of scope. This live process
        // always matches our session and account, but the safety check must reject it.
        let protected = std::env::current_exe()
            .unwrap()
            .into_os_string()
            .into_string()
            .unwrap();
        loop {
            let (counts, mut groups): (Vec<_>, Vec<_>) =
                collect_members(&[path.into(), protected.clone()])
                    .into_iter()
                    .map(MembershipObservation::into_counted_members)
                    .unzip();
            if counts[0] == CountObservation::Complete(expected.len() as u32) {
                let projected: Vec<_> = collect_counts(
                    &[&path.into(), &protected.clone().into()],
                    &ProcessGuardSettings::default(),
                )
                .map(|(count, _)| count)
                .collect();
                assert_eq!(projected[0], counts[0]);
                let rejected = CountObservation::Incomplete {
                    known_lower_bound: 0,
                    reason: "Winderust and its recovery helper cannot be monitored.".into(),
                };
                assert_eq!(projected[1], rejected);
                assert_eq!(counts[1], rejected);
                let members = groups.remove(0);
                let actual: std::collections::BTreeSet<_> =
                    members.iter().map(|member| member.id).collect();
                assert_eq!(actual, expected.iter().copied().collect());
                for member in &members {
                    assert_eq!(member_state(member), Ok(MemberState::Current));
                    assert!(native::paths_equal(&member.path, path).unwrap());
                    assert_eq!(
                        member.process.process_creation_time(),
                        Some(member.creation_time)
                    );
                }
                return members;
            }
            assert!(
                Instant::now() < deadline,
                "Expected {} members, got {counts:?}",
                expected.len()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    #[ignore = "Starts bounded owned worker fixtures; requires ordinary host process access"]
    fn native_counts_only_the_selected_image_path() {
        let directory = std::env::current_dir()
            .unwrap()
            .join("target")
            .join(format!("instance-limits-native-{}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let other_directory = directory.join("other");
        std::fs::create_dir(&other_directory).unwrap();
        let selected = directory.join("worker \u{00e9} \u{6d4b}\u{8bd5}.exe");
        let named_alias = directory.join("other worker.exe");
        let listed = directory.join("audiodg.exe");
        let other_path = other_directory.join(selected.file_name().unwrap());
        let source = std::env::current_exe().unwrap();
        for path in [&selected, &named_alias, &other_path, &listed] {
            std::fs::hard_link(&source, path).unwrap();
        }
        let target = selected.to_str().unwrap();
        let negative_name = Worker::start(&named_alias);
        let negative_directory = Worker::start(&other_path);
        await_members(target, &[]);
        // Wait for a later fixture to pass the creation-time cutoff before comparing guard results.
        let listed_worker = Worker::start(&listed);
        let first = Worker::start(&selected);
        let retained_first = await_members(target, &[first.0.id()]);
        let second = Worker::start(&selected);
        await_members(target, &[first.0.id(), second.0.id()]);
        let selector = ExecutableSelector::from_name("worker *.exe").unwrap();
        let (count, paths) = collect_counts(&[&selector], &ProcessGuardSettings::default())
            .next()
            .unwrap();
        assert_eq!(count, CountObservation::Complete(3));
        let paths = paths.map(|(path, _, _)| path).collect::<Vec<_>>();
        for (path, expected) in [(other_path.to_str().unwrap(), 1), (target, 2)] {
            assert_eq!(
                paths
                    .iter()
                    .filter(|observed| native::paths_equal(observed, path).unwrap())
                    .count(),
                expected
            );
        }

        let literal =
            ExecutableSelector::from_name(selected.file_name().unwrap().to_str().unwrap()).unwrap();
        let exact: ExecutableSelector = target.into();
        let priorities: Vec<_> = collect_counts(
            &[&selector, &literal, &exact],
            &ProcessGuardSettings::default(),
        )
        .map(|(count, _)| count)
        .collect();
        assert_eq!(
            priorities,
            [
                CountObservation::Complete(0),
                CountObservation::Complete(1),
                CountObservation::Complete(2),
            ]
        );
        let listed_rule: ExecutableSelector = listed.to_str().unwrap().into();
        let mut guard = ProcessGuardSettings::default();
        for (enabled, expected) in [(true, false), (false, true), (true, false)] {
            guard.set_enabled("audiodg.exe", enabled);
            let mut observations = collect_selector_members(&[&listed_rule], &guard);
            let (count, _) = collect_counts(&[&listed_rule], &guard).next().unwrap();
            let (observed, members) = observations.pop().unwrap().into_counted_members();
            assert_eq!(count, observed);
            assert!(
                matches!(
                    observed,
                    CountObservation::Complete(_) | CountObservation::Incomplete { .. }
                ),
                "Expected a verified or incomplete observation: {observed:?}"
            );
            assert_eq!(
                members
                    .iter()
                    .any(|member| member.id == listed_worker.0.id()),
                expected
            );
        }
        drop(listed_worker);
        drop(first);
        assert_eq!(member_state(&retained_first[0]), Ok(MemberState::Exited));
        drop(retained_first);
        await_members(target, &[second.0.id()]);
        drop(second);
        await_members(target, &[]);
        drop((negative_name, negative_directory));
        for path in [&selected, &named_alias, &other_path, &listed] {
            std::fs::remove_file(path).unwrap();
        }
        std::fs::remove_dir(other_directory).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }
}
