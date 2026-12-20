use crate::platform::windows::executable_identity::WindowsIdentity;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
};
use winreg::{
    enums::{
        KEY_CREATE_SUB_KEY, KEY_QUERY_VALUE, KEY_READ, KEY_SET_VALUE, KEY_WOW64_64KEY,
        REG_CREATED_NEW_KEY,
    },
    transaction::Transaction,
    types::ToRegValue,
    RegKey, HKLM,
};

use crate::{
    config::{
        normalize_path_slashes, ProcessPriorityAtLaunchRule, ProcessPrioritySetting, Settings,
    },
    control::{io_priority::io_priority_raw, memory_priority::memory_priority_raw},
    foreground::process_list::same_executable_name,
};

#[cfg(test)]
mod tests;

const IFEO: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options";
const MANIFEST: &str = "WinderustProcessPriorityAtLaunch";
const READ: u32 = KEY_READ | KEY_WOW64_64KEY;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Filter {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    priority: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    io_priority: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    memory_priority: Option<u32>,
}

impl Filter {
    fn values(&self) -> impl Iterator<Item = (&'static str, u32)> {
        [
            ("CpuPriorityClass", self.priority),
            ("IoPriority", self.io_priority),
            ("PagePriority", self.memory_priority),
        ]
        .into_iter()
        .filter_map(|(name, value)| value.map(|value| (name, value)))
    }
}

enum Policy {
    Absent,
    Owned(Vec<Filter>),
    Foreign,
}

fn image_filters<'a>(
    images: &'a mut BTreeMap<String, Vec<Filter>>,
    path: &str,
) -> Result<&'a mut Vec<Filter>, String> {
    let image = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("Missing executable name in {path}."))?;
    let key = images
        .keys()
        .find(|name| same_executable_name(name, image))
        .cloned()
        .unwrap_or_else(|| image.to_owned());
    Ok(images.entry(key).or_default())
}

fn desired_filters(
    settings: &Settings,
    previous_paths: &BTreeSet<String>,
) -> Result<BTreeMap<String, Vec<Filter>>, String> {
    settings
        .process_priority_at_launch
        .validate(&WindowsIdentity)?;
    let mut images = BTreeMap::<String, Vec<Filter>>::new();
    for path in previous_paths {
        if !ProcessPriorityAtLaunchRule::valid_path(path) {
            return Err(format!("Invalid previous launch-priority path: {path}"));
        }
        image_filters(&mut images, path)?;
    }
    for rule in &settings.process_priority_at_launch.rules {
        let path = normalize_path_slashes(&rule.executable_path).into_owned();
        // Retain the basename even if this saved rule is disabled or guarded. Only
        // explicit targets should report an inaccessible image during discovery.
        let filters = image_filters(&mut images, &path)?;
        let priority = match rule.permitted_priority(settings) {
            Some(ProcessPrioritySetting::Idle) => Some(1),
            Some(ProcessPrioritySetting::Normal) => Some(2),
            Some(ProcessPrioritySetting::High) => Some(3),
            Some(ProcessPrioritySetting::BelowNormal) => Some(5),
            Some(ProcessPrioritySetting::AboveNormal) => Some(6),
            Some(_) => return Err(format!("{path}: unsupported priority at launch.")),
            None => None,
        };
        let filter = Filter {
            path,
            priority,
            io_priority: rule
                .permitted_io_priority(settings)
                .and_then(|p| p.priority())
                .map(io_priority_raw),
            memory_priority: rule
                .permitted_memory_priority(settings)
                .and_then(|p| p.priority())
                .map(memory_priority_raw),
        };
        if filter.values().next().is_some() {
            filters.push(filter);
        }
    }
    for filters in images.values_mut() {
        filters.sort_by(|left, right| left.path.cmp(&right.path));
    }
    Ok(images)
}

pub(crate) fn reconcile(
    settings: &Settings,
    previous_paths: &BTreeSet<String>,
) -> Result<(), String> {
    let desired = desired_filters(settings, previous_paths)?;
    let root = match HKLM.open_subkey_with_flags(IFEO, READ) {
        Ok(root) => root,
        Err(error)
            if error.kind() == io::ErrorKind::NotFound && desired.values().all(Vec::is_empty) =>
        {
            return Ok(())
        }
        Err(error) => return Err(format!("{IFEO}: {error}")),
    };
    reconcile_discovered(&root, &desired)
}

#[cfg(test)]
fn reconcile_at(root: &RegKey, settings: &Settings) -> Result<(), String> {
    reconcile_discovered(root, &desired_filters(settings, &BTreeSet::new())?)
}

fn reconcile_discovered(
    root: &RegKey,
    desired: &BTreeMap<String, Vec<Filter>>,
) -> Result<(), String> {
    let (names, errors) = discover_images(root, desired);
    apply_images(root, desired, &names, errors)
}

fn discover_images(
    root: &RegKey,
    desired: &BTreeMap<String, Vec<Filter>>,
) -> (BTreeSet<String>, Vec<String>) {
    let mut names: BTreeSet<_> = desired.keys().cloned().collect();
    let mut errors = Vec::new();
    // An image can outlive its portable settings file. Discover only our marker so
    // disabling, deleting or importing rules can also withdraw orphaned policies.
    for result in root.enum_keys_os_string() {
        let name = match result {
            Ok(name) => name,
            Err(error) => {
                errors.push(format!("{IFEO}: {error}"));
                break;
            }
        };
        let Some(name) = name.to_str() else { continue };
        if !name.to_ascii_lowercase().ends_with(".exe")
            || names
                .iter()
                .any(|requested| same_executable_name(requested, name))
        {
            continue;
        }
        let marker = root
            .open_subkey_with_flags(name, KEY_QUERY_VALUE | KEY_WOW64_64KEY)
            .and_then(|key| key.get_raw_value(MANIFEST));
        match marker {
            Ok(_) => {
                names.insert(name.to_owned());
            }
            // These are unrelated keys. Windows security software can protect them
            // from ordinary readers; no setting asks us to manage them.
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) => {}
            Err(error) => errors.push(format!("{name}: {error}")),
        }
    }
    (names, errors)
}

#[cfg(test)]
fn reconcile_images(
    root: &RegKey,
    settings: &Settings,
    names: &BTreeSet<String>,
) -> Result<(), String> {
    apply_images(
        root,
        &desired_filters(settings, &BTreeSet::new())?,
        names,
        Vec::new(),
    )
}

fn apply_images(
    root: &RegKey,
    desired: &BTreeMap<String, Vec<Filter>>,
    names: &BTreeSet<String>,
    mut errors: Vec<String>,
) -> Result<(), String> {
    for name in names {
        let wanted = desired
            .iter()
            .find(|(image, _)| same_executable_name(image, name))
            .map_or(&[][..], |(_, filters)| filters.as_slice());
        if let Err(error) = reconcile_image(root, name, wanted) {
            let paths = wanted
                .iter()
                .map(|filter| filter.path.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let target = if paths.is_empty() { name } else { &paths };
            errors.push(format!("{target}: {error}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

fn reconcile_image(root: &RegKey, image: &str, wanted: &[Filter]) -> io::Result<()> {
    let tx = Transaction::new()?;
    let previous = match inspect(root, image, Some(&tx))? {
        Policy::Absent | Policy::Foreign if wanted.is_empty() => return Ok(()),
        Policy::Foreign => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "An existing Windows launch policy owns this image.",
            ))
        }
        Policy::Owned(ref filters) if filters == wanted => return Ok(()),
        Policy::Owned(filters) => filters,
        Policy::Absent => Vec::new(),
    };
    write_filters(root, image, &previous, wanted, &tx)?;
    tx.commit()?;
    match inspect(root, image, None)? {
        Policy::Absent if wanted.is_empty() => Ok(()),
        Policy::Owned(filters) if filters == wanted => Ok(()),
        _ => Err(io::Error::other(
            "Windows did not retain the expected launch priority.",
        )),
    }
}

fn open_read(parent: &RegKey, name: &str, tx: Option<&Transaction>) -> io::Result<RegKey> {
    match tx {
        Some(tx) => parent.open_subkey_transacted_with_flags(name, tx, READ),
        None => parent.open_subkey_with_flags(name, READ),
    }
}

fn changed_policy() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Winderust's launch policy was changed outside the app. Its registry settings have been preserved.")
}

fn inspect(root: &RegKey, image: &str, tx: Option<&Transaction>) -> io::Result<Policy> {
    let key = match open_read(root, image, tx) {
        Ok(key) => key,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Policy::Absent),
        Err(error) => return Err(error),
    };
    let marker = match key.get_raw_value(MANIFEST) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Policy::Foreign),
        Err(error) => return Err(error),
    };
    let record: String = key.get_value(MANIFEST)?;
    let filters: Vec<Filter> = serde_json::from_str(&record).map_err(|_| changed_policy())?;
    let info = key.query_info()?;
    if filters.is_empty()
        || marker != record.to_reg_value()
        || info.values != 2
        || info.sub_keys as usize != filters.len()
        || key.get_raw_value("UseFilter")? != 1u32.to_reg_value()
    {
        return Err(changed_policy());
    }
    for (index, expected) in filters.iter().enumerate() {
        if !ProcessPriorityAtLaunchRule::valid_path(&expected.path)
            || !Path::new(&expected.path)
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| same_executable_name(name, image))
            || expected
                .priority
                .is_some_and(|p| !matches!(p, 1 | 2 | 3 | 5 | 6))
            || expected.io_priority.is_some_and(|p| p > 2)
            || expected
                .memory_priority
                .is_some_and(|p| !(1..=5).contains(&p))
            || expected.values().next().is_none()
        {
            return Err(changed_policy());
        }
        let filter = open_read(&key, &format!("Winderust {index}"), tx)?;
        let perf = open_read(&filter, "PerfOptions", tx)?;
        let filter_info = filter.query_info()?;
        let perf_info = perf.query_info()?;
        if filter_info.sub_keys != 1
            || filter_info.values != 1
            || perf_info.sub_keys != 0
            || perf_info.values as usize != expected.values().count()
            || filter.get_raw_value("FilterFullPath")? != expected.path.to_reg_value()
        {
            return Err(changed_policy());
        }
        for (name, value) in expected.values() {
            if perf.get_raw_value(name)? != value.to_reg_value() {
                return Err(changed_policy());
            }
        }
    }
    Ok(Policy::Owned(filters))
}

fn write_filters(
    root: &RegKey,
    image: &str,
    previous: &[Filter],
    wanted: &[Filter],
    tx: &Transaction,
) -> io::Result<()> {
    let rights = KEY_SET_VALUE | KEY_CREATE_SUB_KEY | KEY_WOW64_64KEY;
    let key = if previous.is_empty() {
        let parent =
            root.open_subkey_transacted_with_flags("", tx, KEY_CREATE_SUB_KEY | KEY_WOW64_64KEY)?;
        let (key, disposition) = parent.create_subkey_transacted_with_flags(image, tx, rights)?;
        if disposition != REG_CREATED_NEW_KEY {
            return Err(changed_policy());
        }
        key
    } else {
        root.open_subkey_transacted_with_flags(image, tx, rights)?
    };
    for (index, policy) in wanted.iter().enumerate() {
        if previous.get(index) == Some(policy) {
            continue;
        }
        let name = format!("Winderust {index}");
        let (filter, disposition) = key.create_subkey_transacted_with_flags(&name, tx, rights)?;
        let creating = index >= previous.len();
        if (disposition == REG_CREATED_NEW_KEY) != creating {
            return Err(changed_policy());
        }
        let (perf, disposition) = filter.create_subkey_transacted_with_flags(
            "PerfOptions",
            tx,
            KEY_SET_VALUE | KEY_WOW64_64KEY,
        )?;
        if (disposition == REG_CREATED_NEW_KEY) != creating {
            return Err(changed_policy());
        }
        filter.set_value("FilterFullPath", &policy.path)?;
        // inspect verified the entire previous filter inside this transaction. Replace
        // its exact set of values so clearing a column restores the Windows default.
        if let Some(previous) = previous.get(index) {
            for (name, _) in previous.values() {
                perf.delete_value(name)?;
            }
        }
        for (name, value) in policy.values() {
            perf.set_value(name, &value)?;
        }
    }
    for index in wanted.len()..previous.len() {
        let name = format!("Winderust {index}");
        key.delete_subkey_transacted_with_flags(
            format!(r"{name}\PerfOptions"),
            tx,
            KEY_WOW64_64KEY,
        )?;
        key.delete_subkey_transacted_with_flags(name, tx, KEY_WOW64_64KEY)?;
    }
    if wanted.is_empty() {
        drop(key);
        root.delete_subkey_transacted_with_flags(image, tx, KEY_WOW64_64KEY)?;
    } else {
        let manifest = serde_json::to_string(wanted).map_err(io::Error::other)?;
        key.set_value(MANIFEST, &manifest)?;
        key.set_value("UseFilter", &1u32)?;
    }
    Ok(())
}
