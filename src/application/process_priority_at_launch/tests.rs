use super::*;
use std::{
    fs,
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::PathBuf,
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::System::Threading::{
    GetPriorityClass, ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW,
    CREATE_SUSPENDED, HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
};
use winreg::HKCU;

fn fixture_name() -> String {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("WinderustLaunchPriorityTest-{}-{nonce}", std::process::id())
}

fn rule(path: &Path, priority: ProcessPrioritySetting) -> ProcessPriorityAtLaunchRule {
    ProcessPriorityAtLaunchRule {
        executable_path: path.to_str().unwrap().to_owned(),
        enabled: true,
        priority,
    }
}

fn stored(root: &RegKey, image: &str) -> BTreeMap<String, u32> {
    let key = root.open_subkey(image).unwrap();
    assert_eq!(key.get_value::<u32, _>("UseFilter").unwrap(), 1);
    key.enum_keys()
        .map(|name| {
            let filter = key.open_subkey(name.unwrap()).unwrap();
            let path = filter.get_value::<String, _>("FilterFullPath").unwrap();
            let perf = filter.open_subkey("PerfOptions").unwrap();
            (path, perf.get_value::<u32, _>("CpuPriorityClass").unwrap())
        })
        .collect()
}

fn missing(root: &RegKey, image: &str) -> bool {
    root.open_subkey(image)
        .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

#[test]
fn disabled_and_previously_saved_paths_remain_known_for_cleanup() {
    let mut settings = Settings::default();
    let mut disabled = rule(
        Path::new(r"C:\Fixture\disabled.exe"),
        ProcessPrioritySetting::Normal,
    );
    disabled.enabled = false;
    settings.process_priority_at_launch.rules.push(disabled);
    let previous = BTreeSet::from([r"D:\Previous\removed.exe".to_owned()]);
    let desired = desired_filters(&settings, &previous).unwrap();
    assert_eq!(desired.len(), 2);
    assert!(desired["disabled.exe"].is_empty());
    assert!(desired["removed.exe"].is_empty());
}

#[test]
#[ignore = "reads the Windows IFEO catalog under the current user's registry permissions"]
fn unrequested_inaccessible_images_do_not_fail_discovery() {
    let root = HKLM.open_subkey_with_flags(IFEO, READ).unwrap();
    let settings = Settings::default();
    let desired = desired_filters(&settings, &BTreeSet::new()).unwrap();
    let (names, errors) = discover_images(&root, &desired);
    assert!(errors.is_empty(), "{errors:?}");
    // Never reconcile a real installed policy. An empty, already-captured worklist has no writes.
    if names.is_empty() {
        apply_images(&root, &desired, &names, errors).unwrap();
    }

    let inaccessible = root.enum_keys().filter_map(Result::ok).find(|name| {
        name.to_ascii_lowercase().ends_with(".exe")
            && root
                .open_subkey_with_flags(name, KEY_QUERY_VALUE | KEY_WOW64_64KEY)
                .is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied)
    });
    if let Some(image) = inaccessible {
        let previous = BTreeSet::from([format!(r"C:\Fixture\{image}")]);
        let known = desired_filters(&settings, &previous).unwrap();
        let (names, errors) = discover_images(&root, &known);
        assert!(errors.is_empty(), "{errors:?}");
        assert!(names.contains(&image));
        assert!(inspect(&root, &image, None)
            .is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied));
        eprintln!("Checked the read-only denial on an explicitly known image: {image}");
    }
}

#[test]
#[ignore = "creates and removes an isolated HKCU registry fixture"]
fn registry_reconciles_owned_rules_and_preserves_foreign_policies() {
    struct UserKey(String);
    impl Drop for UserKey {
        fn drop(&mut self) {
            if let Err(error) = HKCU.delete_subkey_all(&self.0) {
                eprintln!("Could not remove fixture {}: {error}", self.0);
            }
        }
    }

    let key_name = format!(r"Software\{}", fixture_name());
    let (root, created) = HKCU.create_subkey(&key_name).unwrap();
    assert_eq!(created, REG_CREATED_NEW_KEY);
    let _cleanup = UserKey(key_name);
    let mut settings = Settings::default();
    settings.advanced.expose_all_priority_values = true;
    let first = Path::new(r"C:\Fixture\first\sample.exe");
    let second = Path::new(r"C:\Fixture\second\sample.exe");
    let third = Path::new(r"C:\Fixture\third.exe");
    let guarded = Path::new(r"C:\Fixture\audiodg.exe");
    settings.process_priority_at_launch.rules = vec![
        rule(first, ProcessPrioritySetting::Idle),
        rule(second, ProcessPrioritySetting::AboveNormal),
        rule(third, ProcessPrioritySetting::High),
        rule(guarded, ProcessPrioritySetting::High),
    ];
    let (foreign, _) = root.create_subkey("external.exe").unwrap();
    foreign.set_value("OtherSetting", &7u32).unwrap();

    reconcile_at(&root, &settings).unwrap();
    assert_eq!(
        stored(&root, "sample.exe"),
        BTreeMap::from([
            (first.display().to_string(), 1),
            (second.display().to_string(), 6)
        ])
    );
    assert_eq!(stored(&root, "third.exe")[third.to_str().unwrap()], 3);
    assert!(missing(&root, "audiodg.exe"));
    settings
        .advanced
        .process_guard
        .set_enabled("audiodg.exe", false);
    reconcile_at(&root, &settings).unwrap();
    assert_eq!(stored(&root, "audiodg.exe")[guarded.to_str().unwrap()], 3);

    // An extra foreign value on an owned filter invalidates ownership and preserves the entire image.
    let perf = root
        .open_subkey_with_flags(
            r"sample.exe\Winderust 0\PerfOptions",
            KEY_READ | KEY_SET_VALUE,
        )
        .unwrap();
    perf.set_value("OtherSetting", &7u32).unwrap();
    settings.process_priority_at_launch.rules[0].priority = ProcessPrioritySetting::Normal;
    settings.process_priority_at_launch.rules[1].enabled = false;
    settings.process_priority_at_launch.rules[2].enabled = false;
    settings
        .advanced
        .process_guard
        .set_enabled("audiodg.exe", true);
    assert!(reconcile_at(&root, &settings).is_err());
    assert_eq!(
        stored(&root, "sample.exe"),
        BTreeMap::from([
            (first.display().to_string(), 1),
            (second.display().to_string(), 6)
        ])
    );
    assert_eq!(perf.get_value::<u32, _>("OtherSetting").unwrap(), 7);
    assert!(missing(&root, "third.exe"));
    assert!(missing(&root, "audiodg.exe"));
    perf.delete_value("OtherSetting").unwrap();
    drop(perf);
    reconcile_at(&root, &settings).unwrap();
    assert_eq!(
        stored(&root, "sample.exe"),
        BTreeMap::from([(first.display().to_string(), 2)])
    );

    settings.process_priority_at_launch.rules.clear();
    settings.process_priority_at_launch.rules.push(rule(
        Path::new(r"C:\Fixture\external.exe"),
        ProcessPrioritySetting::High,
    ));
    assert!(reconcile_at(&root, &settings).is_err());
    assert!(missing(&root, "sample.exe"));
    assert_eq!(foreign.get_value::<u32, _>("OtherSetting").unwrap(), 7);
    assert_eq!(foreign.query_info().unwrap().sub_keys, 0);
}

fn read_fresh_priority(path: &Path) -> io::Result<u32> {
    // No fixture code runs. Read the native class before ending the suspended process.
    let mut child = Command::new(path)
        .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    // SAFETY: the child owns a valid process handle for the duration of this query.
    let priority = unsafe { GetPriorityClass(child.as_raw_handle()) };
    let result = if priority == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(priority)
    };
    child.kill()?;
    child.wait()?;
    result
}

#[test]
#[ignore = "requires administrator access to install and remove launch priorities on disposable images"]
fn windows_applies_saved_priorities_only_to_the_selected_paths() {
    struct Fixture<'a> {
        root: &'a RegKey,
        directory: PathBuf,
        image: String,
    }
    impl Drop for Fixture<'_> {
        fn drop(&mut self) {
            if let Err(error) = reconcile_images(
                self.root,
                &Settings::default(),
                &BTreeSet::from([self.image.clone()]),
            ) {
                eprintln!("Could not remove fixture rule for {}: {error}", self.image);
            }
            let other = self.directory.join("other");
            for path in [self.directory.join(&self.image), other.join(&self.image)] {
                if let Err(error) = fs::remove_file(&path) {
                    if error.kind() != io::ErrorKind::NotFound {
                        eprintln!("Could not remove {}: {error}", path.display());
                    }
                }
            }
            for path in [other.as_path(), &self.directory] {
                if let Err(error) = fs::remove_dir(path) {
                    if error.kind() != io::ErrorKind::NotFound {
                        eprintln!("Could not remove {}: {error}", path.display());
                    }
                }
            }
        }
    }

    let root = HKLM.open_subkey_with_flags(IFEO, READ).unwrap();
    let name = fixture_name();
    let directory = std::env::current_dir().unwrap().join("target").join(&name);
    let image = format!("{name}.exe");
    assert!(missing(&root, &image));
    fs::create_dir(&directory).unwrap();
    let fixture = Fixture {
        root: &root,
        directory,
        image,
    };
    let names = BTreeSet::from([fixture.image.clone()]);
    let selected = fixture.directory.join(&fixture.image);
    let elsewhere = fixture.directory.join("other");
    fs::create_dir(&elsewhere).unwrap();
    let other = elsewhere.join(&fixture.image);
    let source = crate::foreground::process_list::system_windows_directory()
        .unwrap()
        .join(r"System32\ping.exe");
    for path in [&selected, &other] {
        fs::copy(&source, path).unwrap();
    }
    let baseline = read_fresh_priority(&selected).unwrap();
    assert_eq!(read_fresh_priority(&other).unwrap(), baseline);
    let mut settings = Settings::default();
    settings.advanced.expose_all_priority_values = true;
    for (priority, class) in [
        (ProcessPrioritySetting::Idle, IDLE_PRIORITY_CLASS),
        (
            ProcessPrioritySetting::BelowNormal,
            BELOW_NORMAL_PRIORITY_CLASS,
        ),
        (ProcessPrioritySetting::Normal, NORMAL_PRIORITY_CLASS),
        (
            ProcessPrioritySetting::AboveNormal,
            ABOVE_NORMAL_PRIORITY_CLASS,
        ),
        (ProcessPrioritySetting::High, HIGH_PRIORITY_CLASS),
    ] {
        settings.process_priority_at_launch.rules = vec![rule(&selected, priority)];
        reconcile_images(&root, &settings, &names).unwrap();
        assert_eq!(
            read_fresh_priority(&selected).unwrap(),
            class,
            "{priority:?}"
        );
        assert_eq!(read_fresh_priority(&other).unwrap(), baseline);
    }
    settings
        .process_priority_at_launch
        .rules
        .push(rule(&other, ProcessPrioritySetting::Idle));
    reconcile_images(&root, &settings, &names).unwrap();
    assert_eq!(read_fresh_priority(&selected).unwrap(), HIGH_PRIORITY_CLASS);
    assert_eq!(read_fresh_priority(&other).unwrap(), IDLE_PRIORITY_CLASS);
    settings.process_priority_at_launch.rules.remove(0);
    reconcile_images(&root, &settings, &names).unwrap();
    assert_eq!(read_fresh_priority(&selected).unwrap(), baseline);
    assert_eq!(read_fresh_priority(&other).unwrap(), IDLE_PRIORITY_CLASS);
    settings.process_priority_at_launch.rules.clear();
    reconcile_images(&root, &settings, &names).unwrap();
    assert!(missing(&root, &fixture.image));
    assert_eq!(read_fresh_priority(&selected).unwrap(), baseline);
    assert_eq!(read_fresh_priority(&other).unwrap(), baseline);
}
