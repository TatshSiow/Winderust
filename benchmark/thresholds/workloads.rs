// Extra untimed controls for the optional identity workload export.
fn prepare_workload(
    workload: &str,
    rows: &mut [ProcessInfo],
    settings: &mut ResourceThresholdsSettings,
    manager: &mut ResourceThresholdsManager,
    guard: &ProcessGuardSettings,
    checks: &mut impl Write,
) -> crate::process_values::ResourceThresholdsSnapshot {
    use crate::{
        config::ExecutableIdentity, foreground::process_list::VERIFIED_PROCESS_PATH_LOOKUP,
        platform::windows::executable_identity::WindowsIdentity,
        process_values::ResourceThresholdsSnapshot,
    };
    use std::path::PathBuf;

    thread_local! {
        static IMAGE: RefCell<PathBuf> = RefCell::new(PathBuf::new());
        static FALLBACK: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
    }
    let local = PathBuf::from(std::env::var_os("STUDY_FILE").unwrap());
    let selected = match workload {
        "fallback" | "mixed" => {
            let alias = local.with_file_name("PROBE.EXE");
            assert_eq!(
                std::fs::canonicalize(&local).unwrap(),
                std::fs::canonicalize(&alias).unwrap()
            );
            assert_eq!(WindowsIdentity.try_same_path(&local, &alias), Some(true));
            IMAGE.set(alias);
            VERIFIED_PROCESS_PATH_LOOKUP.set(|row| {
                FALLBACK.with_borrow_mut(|ids| ids.push(row.id));
                Some(IMAGE.with_borrow(Clone::clone))
            });
            for (i, row) in rows
                .iter_mut()
                .enumerate()
                .filter(|(_, row)| row.name == "probe.exe")
            {
                match i % 20 {
                    0 => row.image_path = None,
                    1 if workload == "mixed" => row.creation_time = None,
                    2 if workload == "mixed" => row.image_path = Some(r"C:\Other\probe.exe".into()),
                    _ => row.image_path = Some(local.clone()),
                }
            }
            local
        }
        "unavailable" => {
            // Windows ordinal comparison accepts the two spellings. Both paths
            // are missing so the ASCII-only fallback cannot decide their identity.
            let selected = local.with_file_name("É").join("missing.exe");
            let observed = local.with_file_name("é").join("missing.exe");
            assert_eq!(WindowsIdentity.try_same_path(&selected, &observed), None);
            for row in rows.iter_mut().step_by(20) {
                row.name = "missing.exe".into();
                row.image_path = Some(observed.clone());
            }
            selected
        }
        _ => panic!("unexpected workload"),
    };
    settings.rules[0].selector = ResourceThresholdsSelector::ExactPath {
        executable_path: selected.into_os_string().into_string().unwrap(),
    };
    *manager = ResourceThresholdsManager::default();
    let metadata: Vec<_> = rows
        .iter()
        .filter(|p| p.name != "other.exe")
        .map(|p| p.id)
        .collect();
    let sampled: Vec<_> = rows
        .iter()
        .filter(|p| p.name == "probe.exe")
        .map(|p| p.id)
        .collect();
    let requested: Vec<_> = rows
        .iter()
        .filter(|p| p.image_path.is_none())
        .map(|p| p.id)
        .collect();
    let skipped = if workload == "mixed" {
        rows.len() / 20
    } else {
        0
    };
    let mut expected = ResourceThresholdsSnapshot {
        observation_known: true,
        monitored_processes: sampled.len() - skipped,
        ..Default::default()
    };
    let (at, tick, load) = FRAME.get().unwrap();
    for age in [1, 0] {
        FRAME.set(Some((at - Duration::from_secs(age), tick - age, load)));
        let (snapshot, events) =
            manager.update(settings, guard, true, &mut input::<true>(Some(rows)));
        // The first batch establishes a CPU baseline for each verified generation.
        expected.skipped_processes = if age == 1 { sampled.len() } else { skipped };
        assert_eq!(snapshot, expected);
        assert!(events.is_empty());
        let reads = READS.take();
        assert_eq!(reads.catalog, 1);
        assert_eq!(reads.metadata, metadata);
        assert_eq!(reads.images, metadata);
        assert_eq!(reads.sampled, sampled);
        assert_eq!(reads.batches, [true]);
        assert_eq!(reads.memory, 1);
        assert_eq!(reads.processors, usize::from(age == 0));
        // The original policy repeated successful fallback for grouping.
        let mut paths = FALLBACK.take();
        paths.sort_unstable();
        paths.dedup();
        assert_eq!(paths, requested);
        writeln!(checks, "{workload} {reads:?} {paths:?} {snapshot:?}").unwrap();
    }
    if !requested.is_empty() {
        VERIFIED_PROCESS_PATH_LOOKUP.set(|_| Some(IMAGE.with_borrow(Clone::clone)));
    }
    expected
}
