use crate::platform::windows::executable_identity::WindowsIdentity;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use crate::platform::windows::local_clock::local_date_today;
use atomic_write_file::AtomicWriteFile;

use super::Settings;

const CONFIG_FILE: &str = "settings.toml";

fn config_path() -> io::Result<PathBuf> {
    Ok(config_dir()?.join(CONFIG_FILE))
}

pub(crate) fn default_export_toml_filename() -> String {
    format!(
        "winderust_{}_{}.toml",
        env!("CARGO_PKG_VERSION"),
        local_date_today()
    )
}

pub(crate) fn config_dir() -> io::Result<PathBuf> {
    executable_directory(std::env::current_exe())
}

fn executable_directory(executable: io::Result<PathBuf>) -> io::Result<PathBuf> {
    executable?
        .parent()
        .filter(|directory| directory.is_absolute())
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "The executable directory is unavailable.",
            )
        })
}

/// Loads and validates the portable settings, using defaults if the file is missing.
///
/// # Errors
///
/// Returns an error if locating the file fails, reading fails for a reason other
/// than a missing file, or the TOML cannot be parsed or validated.
pub fn load() -> Result<Settings, String> {
    let path = config_path().map_err(|error| format!("Failed to locate {CONFIG_FILE}: {error}"))?;
    load_from_path(&path)
}

pub(crate) fn load_from_path(path: &Path) -> Result<Settings, String> {
    match fs::read_to_string(path) {
        Ok(raw) => parse_toml_settings(path, &raw),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(error) => Err(format!("Failed to read {}: {error}", path.display())),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum SaveError {
    #[error("{0}")]
    Validation(String),
    #[error("{0}")]
    Serialization(String),
    #[error("{0}")]
    Write(String),
}

/// Validates the settings and atomically replaces the active TOML file.
///
/// # Errors
///
/// Returns an error if path lookup, validation, serialization, or writing fails.
pub(crate) fn save(settings: &Settings) -> Result<(), SaveError> {
    let path = config_path()
        .map_err(|error| SaveError::Write(format!("Failed to locate {CONFIG_FILE}: {error}")))?;
    save_to_path(&path, settings)
}

fn save_to_path(path: &Path, settings: &Settings) -> Result<(), SaveError> {
    let raw = encode_settings(settings, |error| {
        format!("Failed to save {}: {error}", path.display())
    })?;
    write_bytes_atomically(path, raw.as_bytes())
        .map_err(|error| SaveError::Write(format!("Failed to save {}: {error}", path.display())))
}

/// Writes a validated TOML copy to a user-selected destination.
///
/// # Errors
///
/// Rejects the active settings path even before the file exists. Also returns
/// an error if path lookup, validation, serialization, or writing fails.
pub fn export_toml_to(path: &Path, settings: &Settings) -> Result<(), String> {
    config_path()
        .and_then(|active_settings| export_destination(path, &active_settings))
        .and_then(|destination| write_toml_settings(&destination, settings))
        .map_err(|error| {
            rust_i18n::t!(
                "settings.export_failed",
                path = path.display(),
                error = error
            )
            .to_string()
        })
}

pub fn export_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    export_bytes_to(path, bytes, &config_path()?)
}

fn export_bytes_to(path: &Path, bytes: &[u8], active_settings: &Path) -> io::Result<()> {
    write_bytes_atomically(&export_destination(path, active_settings)?, bytes)
}

fn export_destination(path: &Path, active_settings: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let active_settings = std::path::absolute(active_settings)?;
    // The directory entry is reserved even before settings.toml exists.
    let same_entry = path.as_os_str().eq_ignore_ascii_case(&active_settings)
        || path
            .file_name()
            .zip(active_settings.file_name())
            .is_some_and(|(name, active_name)| name.eq_ignore_ascii_case(active_name))
            && path
                .parent()
                .zip(active_settings.parent())
                .is_some_and(|(parent, active_parent)| same_canonical_path(parent, active_parent));
    if same_entry || same_canonical_path(&path, &active_settings) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            rust_i18n::t!("common.export_active_settings").to_string(),
        ));
    }
    Ok(path)
}

fn same_canonical_path(left: &Path, right: &Path) -> bool {
    left.canonicalize()
        .is_ok_and(|left| right.canonicalize().ok().as_ref() == Some(&left))
}

/// Reads and validates a TOML file without replacing the active settings.
///
/// # Errors
///
/// Returns an error if reading, parsing, or validation fails. Unlike [`load`],
/// a missing import file is an error.
pub fn import_toml_from(path: &Path) -> Result<Settings, String> {
    read_toml_settings(path)
}

fn read_toml_settings(path: &Path) -> Result<Settings, String> {
    let raw = fs::read_to_string(path)
        .map_err(|err| format!("Failed to read {}: {err}", path.display()))?;
    parse_toml_settings(path, &raw)
}

fn parse_toml_settings(path: &Path, raw: &str) -> Result<Settings, String> {
    let settings: Settings =
        toml::from_str(raw).map_err(|err| format!("Failed to parse {}: {err}", path.display()))?;
    settings.validate(&WindowsIdentity)?;
    Ok(settings)
}

fn encode_settings(
    settings: &Settings,
    describe: impl Fn(String) -> String,
) -> Result<String, SaveError> {
    settings
        .validate(&WindowsIdentity)
        .map_err(|error| SaveError::Validation(describe(error)))?;
    toml::to_string_pretty(settings)
        .map_err(|error| SaveError::Serialization(describe(error.to_string())))
}

fn write_toml_settings(path: &Path, settings: &Settings) -> io::Result<()> {
    let raw = encode_settings(settings, std::convert::identity)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    write_bytes_atomically(path, raw.as_bytes())
}

fn write_bytes_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut file = AtomicWriteFile::open(path)?;
    file.write_all(bytes)?;
    file.commit()
}

#[cfg(test)]
mod tests;
