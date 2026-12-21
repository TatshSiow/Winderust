#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum RegistryError {
    #[error("Failed to open registry key for read: {0}")]
    OpenForRead(String),
    #[error("Failed to read registry value: {0}")]
    ReadValue(String),
    #[error("Failed to open registry key for write: {0}")]
    OpenForWrite(String),
    #[error("Failed to create registry key: {0}")]
    CreateKey(String),
    #[error("Failed to write registry value: {0}")]
    WriteValue(String),
}

pub(crate) trait Win32PrioritySeparationStore: Send + Sync {
    fn read_current(&self) -> Result<Option<u32>, RegistryError>;
    fn read_backup(&self) -> Result<Option<u32>, RegistryError>;
    fn write_current(&self, value: u32) -> Result<(), RegistryError>;
    fn write_backup(&self, value: u32) -> Result<(), RegistryError>;
}
