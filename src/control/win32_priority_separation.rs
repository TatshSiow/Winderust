use std::io;

use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE,
};
use winreg::RegKey;

use crate::process_values::win32_priority_separation::{
    RegistryError, Win32PrioritySeparationStore,
};

const PRIORITY_CONTROL_SUB_KEY: &str = "SYSTEM\\CurrentControlSet\\Control\\PriorityControl";
const PRIORITY_SEPARATION_VALUE: &str = "Win32PrioritySeparation";
const WINDERUST_REGISTRY_SUB_KEY: &str = "Software\\Winderust";
const PRIORITY_SEPARATION_BACKUP_VALUE: &str = "Win32PrioritySeparationBackup";

pub(crate) struct WindowsWin32PrioritySeparationStore;

impl Win32PrioritySeparationStore for WindowsWin32PrioritySeparationStore {
    fn read_current(&self) -> Result<Option<u32>, RegistryError> {
        try_read_registry_dword_root(
            HKEY_LOCAL_MACHINE,
            PRIORITY_CONTROL_SUB_KEY,
            PRIORITY_SEPARATION_VALUE,
        )
    }

    fn read_backup(&self) -> Result<Option<u32>, RegistryError> {
        try_read_registry_dword_root(
            HKEY_CURRENT_USER,
            WINDERUST_REGISTRY_SUB_KEY,
            PRIORITY_SEPARATION_BACKUP_VALUE,
        )
    }

    fn write_current(&self, value: u32) -> Result<(), RegistryError> {
        let key = RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey_with_flags(PRIORITY_CONTROL_SUB_KEY, KEY_WRITE)
            .map_err(|error| RegistryError::OpenForWrite(error.to_string()))?;
        key.set_value(PRIORITY_SEPARATION_VALUE, &value)
            .map_err(|error| RegistryError::WriteValue(error.to_string()))
    }

    fn write_backup(&self, value: u32) -> Result<(), RegistryError> {
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey_with_flags(WINDERUST_REGISTRY_SUB_KEY, KEY_WRITE)
            .map_err(|error| RegistryError::CreateKey(error.to_string()))?;
        key.set_value(PRIORITY_SEPARATION_BACKUP_VALUE, &value)
            .map_err(|error| RegistryError::WriteValue(error.to_string()))
    }
}

fn try_read_registry_dword_root(
    root: HKEY,
    sub_key: &str,
    value_name: &str,
) -> Result<Option<u32>, RegistryError> {
    let key = match RegKey::predef(root).open_subkey_with_flags(sub_key, KEY_READ) {
        Ok(key) => key,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(RegistryError::OpenForRead(error.to_string())),
    };
    match key.get_value(value_name) {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(RegistryError::ReadValue(error.to_string())),
    }
}
