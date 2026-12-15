use std::{collections::BTreeMap, ffi::OsString, fs, path::Path};

use super::{executable_grouping_key, ProcessCandidateInfo};

// A package listing costs more than a handful of direct probes. Only scan for
// broad selections such as the Exclusion picker, never for Windows or System32.
const MIN_NAMES_FOR_LISTING: usize = 8;

pub(super) fn insert(
    windows: &Path,
    names: &[&str],
    candidates: &mut BTreeMap<OsString, ProcessCandidateInfo>,
) {
    let mut probe = |directory: &Path, name: &str| {
        // Even after a listing, check the requested spelling. The directory can
        // be case-sensitive, and a matching entry can be a directory or link.
        let image_path = directory.join(name);
        if image_path.is_file() {
            candidates
                .entry(executable_grouping_key(&image_path).into_owned())
                .and_modify(|candidate| candidate.guard_override = true)
                .or_insert_with(|| ProcessCandidateInfo {
                    name: name.to_owned(),
                    image_path,
                    has_control_access: false,
                    has_suspendable_instance: false,
                    guard_override: true,
                    running: Vec::new(),
                });
        }
    };
    let system32 = windows.join("System32");
    for name in names {
        probe(&system32, name);
        probe(windows, name);
    }

    let Ok(packages) = fs::read_dir(windows.join("SystemApps")) else {
        return;
    };
    // read_dir omits alternate 8.3 names. Probe every possible short alias
    // directly. The input consists solely of built-in names ending in ".exe".
    let (direct, long): (Vec<_>, Vec<_>) = names
        .iter()
        .copied()
        .partition(|name| !name.is_ascii() || name.len() <= 8 + ".exe".len());
    for package in packages.flatten() {
        let directory = package.path();
        let listed = if long.len() >= MIN_NAMES_FOR_LISTING {
            listed_names(&directory, &long)
        } else {
            None
        };
        for name in direct.iter().chain(listed.as_deref().unwrap_or(&long)) {
            probe(&directory, name);
        }
    }
}

// An incomplete listing or non-ASCII spelling cannot rule out a match.
// Leave those cases to the same direct Windows lookup as small selections.
fn listed_names<'a>(directory: &Path, names: &[&'a str]) -> Option<Vec<&'a str>> {
    let mut matches = Vec::new();
    for entry in fs::read_dir(directory).ok()? {
        let file_name = entry.ok()?.file_name();
        if !file_name.is_ascii() {
            return None;
        }
        if let Some(&name) = names
            .iter()
            .find(|name| file_name.eq_ignore_ascii_case(name))
        {
            matches.push(name);
        }
    }
    Some(matches)
}

#[cfg(test)]
mod tests {
    use super::super::ProcessCandidateInstance;
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn package_listing_matches_direct_probes_and_preserves_live_access() {
        let windows = std::env::temp_dir().join(format!("guard-candidates-{}", std::process::id()));
        fs::create_dir(&windows).unwrap();
        let system32 = windows.join("System32");
        let package = windows.join("SystemApps").join("Package");
        let live = package.join("searchhost.exe");
        fs::create_dir(&system32).unwrap();
        fs::create_dir_all(package.join("textinputhost.exe")).unwrap();
        fs::write(windows.join("explorer.exe"), []).unwrap();
        fs::write(system32.join("audiodg.exe"), []).unwrap();
        fs::write(&live, []).unwrap();
        fs::write(package.join("RuntimeBroker.EXE"), []).unwrap();
        fs::write(package.join("unlisted.exe"), []).unwrap();
        fs::write(package.join("audiodg.exe"), []).unwrap();

        let names = [
            "explorer.exe",
            "audiodg.exe",
            "searchhost.exe",
            "runtimebroker.exe",
            "textinputhost.exe",
            "backgroundtaskhost.exe",
            "applicationframehost.exe",
            "startmenuexperiencehost.exe",
            "appactions.exe",
            "fontdrvhost.exe",
        ];
        let expected: BTreeSet<_> = [&windows, &system32, &package]
            .into_iter()
            .flat_map(|directory| names.map(|name| directory.join(name)))
            .filter(|path| path.is_file())
            .map(|path| path.into_os_string())
            .collect();
        let mut running = ProcessCandidateInfo {
            name: "searchhost.exe".to_owned(),
            image_path: live.clone(),
            has_control_access: true,
            has_suspendable_instance: true,
            guard_override: false,
            running: vec![ProcessCandidateInstance {
                pid: 42,
                name: "searchhost.exe".to_owned(),
            }],
        };
        let mut candidates = BTreeMap::from([(live.clone().into_os_string(), running.clone())]);
        let long = &names[2..];
        let listed = listed_names(&package, long).unwrap();
        assert_eq!(
            listed.into_iter().collect::<BTreeSet<_>>(),
            BTreeSet::from(["runtimebroker.exe", "searchhost.exe", "textinputhost.exe"])
        );
        assert!(listed_names(&live, long).is_none());
        insert(&windows, &names, &mut candidates);
        running.guard_override = true;
        assert_eq!(candidates[live.as_os_str()], running);
        assert_eq!(candidates.into_keys().collect::<BTreeSet<_>>(), expected);

        // A listing that cannot establish ASCII equality falls back to direct probes.
        fs::write(package.join("測試.exe"), []).unwrap();
        assert!(listed_names(&package, long).is_none());
        let mut installed = BTreeMap::new();
        insert(&windows, &names, &mut installed);
        assert_eq!(installed.keys().cloned().collect::<BTreeSet<_>>(), expected);
        assert!(installed.values().all(|candidate| candidate.guard_override
            && candidate.running.is_empty()
            && !candidate.has_control_access
            && !candidate.has_suspendable_instance));
        fs::remove_dir_all(windows).unwrap();
    }
}
