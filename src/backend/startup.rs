use std::{
    ffi::OsString,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use winreg::{enums::HKEY_CURRENT_USER, RegKey};

use crate::CPUI_ARGUMENT;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "Winderust";
const STARTUP_ALLOWED_EXTENSIONS: &[&str] = &["exe", "com"];
const MAX_RUN_COMMAND_LENGTH: usize = 260;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum StartupRegistrationError {
    #[error("failed to read Winderust executable path: {0}")]
    ReadExecutablePath(String),
    #[error("failed to resolve Winderust executable path: {0}")]
    ResolveExecutablePath(String),
    #[error("Winderust executable path is not a file.")]
    ExecutableIsNotFile,
    #[error("Winderust executable path has no extension.")]
    ExecutableHasNoExtension,
    #[error("Winderust executable path has unexpected extension ({0:?}).")]
    UnexpectedExecutableExtension(String),
    #[error("The startup command exceeds the Windows Run key limit of {MAX_RUN_COMMAND_LENGTH} characters.")]
    CommandTooLong,
    #[error("Failed to create startup registry key: {0}")]
    CreateRegistryKey(String),
    #[error("Failed to write startup registry value: {0}")]
    WriteRegistryValue(String),
    #[error("Failed to open startup registry key: {0}")]
    OpenRegistryKey(String),
    #[error("Failed to delete startup registry value: {0}")]
    DeleteRegistryValue(String),
}

pub(crate) fn set_startup_with_windows(
    enabled: bool,
    use_cpui: bool,
) -> Result<(), StartupRegistrationError> {
    if enabled {
        enable_startup(use_cpui)
    } else {
        disable_startup()
    }
}

fn enable_startup(use_cpui: bool) -> Result<(), StartupRegistrationError> {
    let exe = std::env::current_exe()
        .map_err(|error| StartupRegistrationError::ReadExecutablePath(error.to_string()))?;
    let exe = sanitize_startup_executable(exe)?;
    let command = startup_command(&exe, use_cpui)?;
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(RUN_KEY)
        .map_err(|error| StartupRegistrationError::CreateRegistryKey(error.to_string()))?;
    if key
        .get_value::<OsString, _>(VALUE_NAME)
        .is_ok_and(|registered| registered == command)
    {
        return Ok(());
    }
    key.set_value(VALUE_NAME, &command)
        .map_err(|error| StartupRegistrationError::WriteRegistryValue(error.to_string()))
}

fn disable_startup() -> Result<(), StartupRegistrationError> {
    let key = RegKey::predef(HKEY_CURRENT_USER);
    let key = match key.open_subkey_with_flags(RUN_KEY, winreg::enums::KEY_SET_VALUE) {
        Ok(key) => key,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(StartupRegistrationError::OpenRegistryKey(error.to_string()));
        }
    };
    match key.delete_value(VALUE_NAME) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(StartupRegistrationError::DeleteRegistryValue(
            error.to_string(),
        )),
    }
}

fn startup_command(exe: &Path, use_cpui: bool) -> Result<OsString, StartupRegistrationError> {
    let mut command = OsString::from("\"");
    command.push(exe);
    command.push("\"");
    if use_cpui {
        command.push(" ");
        command.push(CPUI_ARGUMENT);
    }
    if command.encode_wide().count() > MAX_RUN_COMMAND_LENGTH {
        return Err(StartupRegistrationError::CommandTooLong);
    }
    Ok(command)
}

fn sanitize_startup_executable(exe: PathBuf) -> Result<PathBuf, StartupRegistrationError> {
    let exe = exe
        .canonicalize()
        .map_err(|error| StartupRegistrationError::ResolveExecutablePath(error.to_string()))?;

    if !exe.is_file() {
        return Err(StartupRegistrationError::ExecutableIsNotFile);
    }
    if let Some(extension) = exe.extension().and_then(|extension| extension.to_str()) {
        if !STARTUP_ALLOWED_EXTENSIONS
            .iter()
            .any(|allowed| extension.eq_ignore_ascii_case(allowed))
        {
            return Err(StartupRegistrationError::UnexpectedExecutableExtension(
                extension.to_owned(),
            ));
        }
    } else {
        return Err(StartupRegistrationError::ExecutableHasNoExtension);
    }

    Ok(exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_preserves_the_renderer_outside_the_quoted_executable() {
        let path = Path::new(r"C:\Portable Apps\Winderust.exe");
        assert_eq!(
            startup_command(path, false).unwrap(),
            r#""C:\Portable Apps\Winderust.exe""#,
        );
        assert_eq!(
            startup_command(path, true).unwrap(),
            r#""C:\Portable Apps\Winderust.exe" --cpui"#,
        );
    }

    #[test]
    fn startup_checks_the_run_limit_with_the_renderer_option_included() {
        let path = format!("C:\\{}.exe", "x".repeat(MAX_RUN_COMMAND_LENGTH - 9));
        let path = Path::new(&path);
        assert!(startup_command(path, false).is_ok());
        assert_eq!(
            startup_command(path, true),
            Err(StartupRegistrationError::CommandTooLong),
        );
    }
}
