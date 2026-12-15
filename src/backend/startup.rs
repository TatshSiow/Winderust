use std::{
    ffi::OsString,
    io,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use winreg::{
    enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ},
    transaction::Transaction,
    types::ToRegValue,
    RegKey, RegValue,
};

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
    #[error("Failed to read startup registry value: {0}")]
    ReadRegistryValue(String),
    #[error("Failed to delete startup registry value: {0}")]
    DeleteRegistryValue(String),
    #[error("Failed to start startup registry transaction: {0}")]
    BeginRegistryTransaction(String),
    #[error("Failed to commit startup registry transaction: {0}")]
    CommitRegistryTransaction(String),
}

pub(crate) fn set_startup_with_windows(enabled: bool) -> Result<(), StartupRegistrationError> {
    if enabled {
        enable_startup()
    } else {
        disable_startup(RUN_KEY)
    }
}

fn enable_startup() -> Result<(), StartupRegistrationError> {
    let command = current_startup_command()?;
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(RUN_KEY)
        .map_err(|error| StartupRegistrationError::CreateRegistryKey(error.to_string()))?;
    if key
        .get_raw_value(VALUE_NAME)
        .is_ok_and(|registered| registered == command.to_reg_value())
    {
        return Ok(());
    }
    key.set_value(VALUE_NAME, &command)
        .map_err(|error| StartupRegistrationError::WriteRegistryValue(error.to_string()))
}

fn disable_startup(subkey: &str) -> Result<(), StartupRegistrationError> {
    let tx = Transaction::new()
        .map_err(|error| StartupRegistrationError::BeginRegistryTransaction(error.to_string()))?;
    let root = RegKey::predef(HKEY_CURRENT_USER);
    let key = match root.open_subkey_transacted_with_flags(
        subkey,
        &tx,
        KEY_QUERY_VALUE | KEY_SET_VALUE,
    ) {
        Ok(key) => key,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(StartupRegistrationError::OpenRegistryKey(error.to_string()));
        }
    };
    if !startup_value_is_owned(key.get_raw_value(VALUE_NAME), current_startup_command)? {
        return Ok(());
    }
    match key.delete_value(VALUE_NAME) {
        Ok(()) => tx.commit().map_err(|error| {
            StartupRegistrationError::CommitRegistryTransaction(error.to_string())
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(StartupRegistrationError::DeleteRegistryValue(
            error.to_string(),
        )),
    }
}

fn startup_value_is_owned(
    registered: io::Result<RegValue<'_>>,
    command: impl FnOnce() -> Result<OsString, StartupRegistrationError>,
) -> Result<bool, StartupRegistrationError> {
    let registered = match registered {
        Ok(value) if value.vtype == REG_SZ => value,
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(StartupRegistrationError::ReadRegistryValue(
                error.to_string(),
            ))
        }
    };
    let command = match command() {
        Err(StartupRegistrationError::CommandTooLong) => return Ok(false),
        result => result?,
    };
    Ok(registered == command.to_reg_value())
}

fn current_startup_command() -> Result<OsString, StartupRegistrationError> {
    let exe = std::env::current_exe()
        .map_err(|error| StartupRegistrationError::ReadExecutablePath(error.to_string()))?;
    startup_command(&sanitize_startup_executable(exe)?)
}

fn startup_command(exe: &Path) -> Result<OsString, StartupRegistrationError> {
    let mut command = OsString::from("\"");
    command.push(exe);
    command.push("\"");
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
    fn startup_quotes_the_executable() {
        let path = Path::new(r"C:\Portable Apps\Winderust.exe");
        assert_eq!(
            startup_command(path).unwrap(),
            r#""C:\Portable Apps\Winderust.exe""#,
        );
    }

    #[test]
    fn startup_checks_the_run_limit_including_quotes() {
        let mut path = "x".repeat(MAX_RUN_COMMAND_LENGTH - 2);
        assert!(startup_command(Path::new(&path)).is_ok());
        path.push('x');
        assert_eq!(
            startup_command(Path::new(&path)),
            Err(StartupRegistrationError::CommandTooLong),
        );
    }

    #[test]
    fn only_the_exact_startup_command_is_owned() {
        let ours = OsString::from(r#""C:\Portable Apps\Winderust.exe""#);
        let other = OsString::from(r#""C:\Other Copy\Winderust.exe""#);
        let mut expandable = ours.to_reg_value();
        expandable.vtype = winreg::enums::REG_EXPAND_SZ;
        for registered in [
            Ok(other.to_reg_value()),
            Ok(expandable),
            Err(io::ErrorKind::NotFound.into()),
        ] {
            assert!(!startup_value_is_owned(registered, || Ok(ours.clone())).unwrap());
        }
        assert!(startup_value_is_owned(Ok(ours.to_reg_value()), || Ok(ours.clone())).unwrap());
        assert!(!startup_value_is_owned(Ok(other.to_reg_value()), || {
            Err(StartupRegistrationError::CommandTooLong)
        })
        .unwrap());
    }

    #[test]
    fn startup_read_failure_is_reported_before_resolving_the_command() {
        assert_eq!(
            startup_value_is_owned(
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied")),
                || panic!("read failure must stop startup cleanup"),
            ),
            Err(StartupRegistrationError::ReadRegistryValue("denied".into())),
        );
    }

    #[test]
    #[ignore = "uses an isolated HKCU registry key"]
    fn native_disabling_startup_only_removes_the_current_copy() -> io::Result<()> {
        struct Fixture<'a> {
            root: &'a RegKey,
            subkey: &'a str,
        }

        impl Drop for Fixture<'_> {
            fn drop(&mut self) {
                if let Err(error) = self.root.delete_subkey(self.subkey) {
                    eprintln!("Could not remove startup test registry key: {error}");
                }
            }
        }

        let root = RegKey::predef(HKEY_CURRENT_USER);
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let subkey = format!(
            r"Software\WinderustStartupTest-{}-{timestamp}",
            std::process::id()
        );
        let (key, disposition) = root.create_subkey(&subkey)?;
        assert_eq!(disposition, winreg::enums::REG_CREATED_NEW_KEY);
        let fixture = Fixture {
            root: &root,
            subkey: &subkey,
        };
        let foreign = OsString::from(r#""C:\Other Copy\Winderust.exe""#);
        let owned = current_startup_command().map_err(io::Error::other)?;
        let disable = || disable_startup(&subkey).map_err(io::Error::other);

        disable()?;
        key.set_value(VALUE_NAME, &foreign)?;
        disable()?;
        assert_eq!(key.get_value::<OsString, _>(VALUE_NAME)?, foreign);
        key.set_value(VALUE_NAME, &owned)?;
        disable()?;
        assert_eq!(
            key.get_raw_value(VALUE_NAME).unwrap_err().kind(),
            io::ErrorKind::NotFound,
        );
        drop(key);
        drop(fixture);
        assert_eq!(
            root.open_subkey(subkey).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        Ok(())
    }
}
