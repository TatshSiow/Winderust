//! Read-only Instance Limits acquisition. Unknown protected targets are never absence evidence.
use std::path::PathBuf;

use crate::{
    config::{ExecutableSelector, ProcessGuardSettings},
    foreground::{
        ensure_process_action_target_access_on_handle, ProcessActionAccess, ProcessActionTarget,
    },
    platform::windows::instance_limits as native,
};

pub(crate) use native::{
    member_state, paths_equal, validate_path, CountObservation, Member, MemberState,
    MembershipObservation,
};

#[derive(Clone)]
pub(crate) struct PathCounts {
    pub(crate) present: Vec<(String, CountObservation)>,
    pub(crate) absent: CountObservation,
}

impl PathCounts {
    pub(crate) fn no_sample(reason: &str) -> Self {
        Self {
            present: Vec::new(),
            absent: CountObservation::Unavailable {
                reason: reason.into(),
            },
        }
    }
}

pub(crate) fn collect_selectors(
    selectors: &[&ExecutableSelector],
    guard: &ProcessGuardSettings,
) -> Vec<PathCounts> {
    collect(selectors, guard, native::Catalog::Counts)
        .into_iter()
        .zip(selectors)
        .map(|(observation, selector)| {
            if let Some(path) = selector.exact_path() {
                return PathCounts {
                    present: vec![(path.into(), observation.count())],
                    absent: CountObservation::Complete(0),
                };
            }
            let (members, absent) = match observation {
                MembershipObservation::Complete(members) => {
                    (members, CountObservation::Complete(0))
                }
                MembershipObservation::Incomplete { members, reason } => (
                    members,
                    CountObservation::Incomplete {
                        known_lower_bound: 0,
                        reason,
                    },
                ),
                other => (Vec::new(), other.count()),
            };
            let mut counts: Vec<(String, u32)> = Vec::new();
            for member in members {
                if let Some((_, count)) = counts.iter_mut().find(|(path, _)| {
                    crate::foreground::same_executable_path(
                        std::path::Path::new(path),
                        std::path::Path::new(&member.path),
                    )
                }) {
                    *count += 1;
                } else {
                    counts.push((member.path, 1));
                }
            }
            let present = counts
                .into_iter()
                .map(|(path, count)| {
                    let observation = match &absent {
                        CountObservation::Incomplete { reason, .. } => {
                            CountObservation::Incomplete {
                                known_lower_bound: count,
                                reason: reason.clone(),
                            }
                        }
                        _ => CountObservation::Complete(count),
                    };
                    (path, observation)
                })
                .collect();
            PathCounts { present, absent }
        })
        .collect()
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
        let protected = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32")
            .join("csrss.exe")
            .to_str()
            .unwrap()
            .to_owned();
        loop {
            let mut result = collect_members(&[path.into(), protected.clone()]);
            let counts: Vec<_> = result.iter().map(MembershipObservation::count).collect();
            if counts[0] == CountObservation::Complete(expected.len() as u32) {
                let projected = collect_selectors(
                    &[&path.into(), &protected.clone().into()],
                    &ProcessGuardSettings::default(),
                );
                assert_eq!(projected[0].present[0].1, counts[0]);
                assert!(matches!(
                    projected[1].present[0].1,
                    CountObservation::Incomplete { .. }
                ));
                assert!(
                    matches!(counts[1], CountObservation::Incomplete { .. }),
                    "Protected matching targets cannot prove absence: {counts:?}"
                );
                let MembershipObservation::Complete(members) = result.remove(0) else {
                    panic!("Complete counts must retain complete members")
                };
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
        let name_counts = collect_selectors(&[&selector], &ProcessGuardSettings::default());
        assert_eq!(name_counts[0].absent, CountObservation::Complete(0));
        let mut groups = name_counts[0].present.clone();
        groups.sort_by_key(|(_, count)| match count {
            CountObservation::Complete(n) => *n,
            _ => 0,
        });
        assert_eq!(groups.len(), 2);
        assert!(native::paths_equal(&groups[0].0, other_path.to_str().unwrap()).unwrap());
        assert_eq!(groups[0].1, CountObservation::Complete(1));
        assert!(native::paths_equal(&groups[1].0, target).unwrap());
        assert_eq!(groups[1].1, CountObservation::Complete(2));

        let literal =
            ExecutableSelector::from_name(selected.file_name().unwrap().to_str().unwrap()).unwrap();
        let exact: ExecutableSelector = target.into();
        let priorities = collect_selectors(
            &[&selector, &literal, &exact],
            &ProcessGuardSettings::default(),
        );
        assert!(priorities[0].present.is_empty());
        assert_eq!(priorities[1].present.len(), 1);
        assert_eq!(priorities[1].present[0].1, CountObservation::Complete(1));
        assert_eq!(priorities[2].present.len(), 1);
        assert_eq!(priorities[2].present[0].1, CountObservation::Complete(2));
        let listed_rule: ExecutableSelector = listed.to_str().unwrap().into();
        let mut guard = ProcessGuardSettings::default();
        for (enabled, expected) in [(true, false), (false, true), (true, false)] {
            guard.set_enabled("audiodg.exe", enabled);
            let mut observations = collect_selector_members(&[&listed_rule], &guard);
            let counts = collect_selectors(&[&listed_rule], &guard);
            assert_eq!(counts[0].present[0].1, observations[0].count());
            let members = match observations.pop().unwrap() {
                MembershipObservation::Complete(members)
                | MembershipObservation::Incomplete { members, .. } => members,
                other => panic!(
                    "Expected a verified or incomplete observation: {:?}",
                    other.count()
                ),
            };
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
