pub(crate) const MAX_RUN_COMMAND_LENGTH: usize = 260;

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
