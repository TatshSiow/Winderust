use rust_i18n::t;

use crate::process_values::win32_priority_separation::{
    RegistryError, Win32PrioritySeparationStore,
};

const PRIORITY_SEPARATION_MAX: u32 = 0x3f;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Win32PrioritySeparationError {
    #[error("Failed to read Win32 Priority Separation: {0}")]
    ReadCurrent(RegistryError),
    #[error("Failed to read the Win32 Priority Separation backup: {0}")]
    ReadBackup(RegistryError),
    #[error("Win32 Priority Separation is unavailable.")]
    CurrentUnavailable,
    #[error("No Win32 Priority Separation backup is available.")]
    BackupUnavailable,
    #[error("The Win32 Priority Separation backup changed after review.")]
    BackupChanged,
    #[error("Failed to write the Win32 Priority Separation backup: {0}")]
    WriteBackup(RegistryError),
    #[error("Failed to write Win32 Priority Separation: {0}")]
    WriteCurrent(RegistryError),
    #[error("The registry write completed. The machine value could not be verified. {0}")]
    VerifyCurrent(#[source] RegistryReadbackError),
    #[error("The backup write completed. Its value could not be verified. {0}")]
    VerifyBackup(#[source] RegistryReadbackError),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum RegistryReadbackError {
    #[error(transparent)]
    Read(#[from] RegistryError),
    #[error("The value was missing on readback.")]
    Missing,
    #[error("Expected 0x{expected:X}. Read 0x{actual:X} from the registry.")]
    Mismatch { expected: u32, actual: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Win32PrioritySeparationSnapshot {
    pub current: Result<Option<u32>, Win32PrioritySeparationError>,
    pub backup: Result<Option<u32>, Win32PrioritySeparationError>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Win32PrioritySeparationApplyOutcome {
    pub value: u32,
    pub backup: u32,
}

pub(crate) struct Win32PrioritySeparationService {
    store: Box<dyn Win32PrioritySeparationStore>,
}

impl Win32PrioritySeparationService {
    pub(crate) fn with_store(store: impl Win32PrioritySeparationStore + 'static) -> Self {
        Self {
            store: Box::new(store),
        }
    }

    pub(crate) fn snapshot(&self) -> Win32PrioritySeparationSnapshot {
        Win32PrioritySeparationSnapshot {
            current: self
                .store
                .read_current()
                .map_err(Win32PrioritySeparationError::ReadCurrent),
            backup: self
                .store
                .read_backup()
                .map_err(Win32PrioritySeparationError::ReadBackup),
        }
    }

    pub(crate) fn save_backup(&self) -> Result<u32, Win32PrioritySeparationError> {
        let current = self
            .store
            .read_current()
            .map_err(Win32PrioritySeparationError::ReadCurrent)?
            .ok_or(Win32PrioritySeparationError::CurrentUnavailable)?;
        self.store
            .write_backup(current)
            .map_err(Win32PrioritySeparationError::WriteBackup)?;
        confirm_readback(current, self.store.read_backup())
            .map_err(Win32PrioritySeparationError::VerifyBackup)
    }

    pub(crate) fn apply(
        &self,
        value: u32,
    ) -> Result<Win32PrioritySeparationApplyOutcome, Win32PrioritySeparationError> {
        let backup = self.ensure_backup()?;
        let value = self.set_current(value.min(PRIORITY_SEPARATION_MAX))?;
        Ok(Win32PrioritySeparationApplyOutcome { value, backup })
    }

    pub(crate) fn restore_backup(
        &self,
        reviewed: u32,
    ) -> Result<u32, Win32PrioritySeparationError> {
        let backup = self
            .store
            .read_backup()
            .map_err(Win32PrioritySeparationError::ReadBackup)?
            .ok_or(Win32PrioritySeparationError::BackupUnavailable)?;
        // The editor displays the complete DWORD, including bits outside its controls.
        if backup != reviewed {
            return Err(Win32PrioritySeparationError::BackupChanged);
        }
        self.set_current(reviewed)
    }

    fn set_current(&self, value: u32) -> Result<u32, Win32PrioritySeparationError> {
        self.store
            .write_current(value)
            .map_err(Win32PrioritySeparationError::WriteCurrent)?;
        confirm_readback(value, self.store.read_current())
            .map_err(Win32PrioritySeparationError::VerifyCurrent)
    }

    fn ensure_backup(&self) -> Result<u32, Win32PrioritySeparationError> {
        if let Some(backup) = self
            .store
            .read_backup()
            .map_err(Win32PrioritySeparationError::ReadBackup)?
        {
            return Ok(backup);
        }

        self.save_backup()
    }
}

fn confirm_readback(
    expected: u32,
    readback: Result<Option<u32>, RegistryError>,
) -> Result<u32, RegistryReadbackError> {
    let actual = readback?.ok_or(RegistryReadbackError::Missing)?;
    if actual == expected {
        Ok(actual)
    } else {
        Err(RegistryReadbackError::Mismatch { expected, actual })
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Win32PriorityField {
    Duration,
    Behaviour,
    Boost,
}
impl Win32PriorityField {
    pub(crate) const ALL: [Self; 3] = [Self::Duration, Self::Behaviour, Self::Boost];

    pub(crate) fn descriptor(self) -> (&'static str, u32, &'static [Choice]) {
        macro_rules! key {
            ($suffix:literal) => {
                concat!("settings.win32_priority_separation_", $suffix)
            };
        }
        match self {
            Self::Duration => (
                key!("quantum_duration"),
                0x30,
                &[
                    Choice(0x20, key!("quantum_duration_short")),
                    Choice(0x10, key!("quantum_duration_long")),
                ],
            ),
            Self::Behaviour => (
                key!("quantum_behaviour"),
                0x0c,
                &[
                    Choice(0x04, key!("quantum_behaviour_variable")),
                    Choice(0x08, key!("quantum_behaviour_fixed")),
                ],
            ),
            Self::Boost => (
                key!("foreground_boost"),
                0x03,
                &[
                    Choice(0, key!("foreground_boost_none")),
                    Choice(1, key!("foreground_boost_medium")),
                    Choice(2, key!("foreground_boost_high")),
                ],
            ),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Choice(pub(crate) u32, pub(crate) &'static str);
pub(crate) fn normalize(v: u32) -> u32 {
    (match v & 0x30 {
        0x10 | 0x20 => v & 0x30,
        _ => 0x20,
    }) | (match v & 0x0c {
        0x04 | 0x08 => v & 0x0c,
        _ => 0x04,
    }) | (match v & 3 {
        0..=2 => v & 3,
        _ => 2,
    })
}
pub(crate) fn format_value(v: u32) -> String {
    let key = match v {
        0x14 => "long_variable_none",
        0x15 => "long_variable_medium",
        0x16 => "long_variable_high",
        0x18 => "long_fixed_none",
        0x19 => "long_fixed_medium",
        0x1a => "long_fixed_high",
        0x24 => "short_variable_none",
        0x25 => "short_variable_medium",
        0x26 => "short_variable_high",
        0x28 => "short_fixed_none",
        0x29 => "short_fixed_medium",
        0x2a => "short_fixed_high",
        _ => "custom",
    };
    format!("0x{v:02X} ({v}) - {}", {
        let locale_key = format!("settings.win32_priority_separation_desc_{key}");
        t!(&locale_key).to_string()
    })
}
#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    impl Default for Win32PrioritySeparationService {
        fn default() -> Self {
            Self::with_store(FakeStore::new(None, None))
        }
    }

    impl Win32PrioritySeparationService {
        pub(crate) fn fake(current: u32, backup: u32) -> (Self, FakeStore) {
            let store = FakeStore::new(Some(current), Some(backup));
            (Self::with_store(store.clone()), store)
        }
    }

    #[derive(Clone)]
    pub(crate) struct FakeStore {
        state: Arc<Mutex<FakeStoreState>>,
    }

    #[derive(Debug, Clone)]
    struct FakeStoreState {
        current: Result<Option<u32>, RegistryError>,
        backup: Result<Option<u32>, RegistryError>,
        current_after_write: Option<Result<Option<u32>, RegistryError>>,
        backup_after_write: Option<Result<Option<u32>, RegistryError>>,
        write_current_error: Option<RegistryError>,
        write_backup_error: Option<RegistryError>,
        current_writes: Vec<u32>,
        backup_writes: Vec<u32>,
    }

    impl FakeStore {
        fn new(current: Option<u32>, backup: Option<u32>) -> Self {
            Self {
                state: Arc::new(Mutex::new(FakeStoreState {
                    current: Ok(current),
                    backup: Ok(backup),
                    current_after_write: None,
                    backup_after_write: None,
                    write_current_error: None,
                    write_backup_error: None,
                    current_writes: Vec::new(),
                    backup_writes: Vec::new(),
                })),
            }
        }

        pub(crate) fn replace_backup(&self, value: u32) {
            self.state.lock().unwrap().backup = Ok(Some(value));
        }

        pub(crate) fn current_writes(&self) -> Vec<u32> {
            self.snapshot().current_writes
        }

        fn snapshot(&self) -> FakeStoreState {
            self.state.lock().expect("fake registry lock").clone()
        }
    }

    impl Win32PrioritySeparationStore for FakeStore {
        fn read_current(&self) -> Result<Option<u32>, RegistryError> {
            self.state
                .lock()
                .expect("fake registry lock")
                .current
                .clone()
        }

        fn read_backup(&self) -> Result<Option<u32>, RegistryError> {
            self.state
                .lock()
                .expect("fake registry lock")
                .backup
                .clone()
        }

        fn write_current(&self, value: u32) -> Result<(), RegistryError> {
            let mut state = self.state.lock().expect("fake registry lock");
            if let Some(error) = state.write_current_error.clone() {
                return Err(error);
            }
            state.current_writes.push(value);
            state.current = state.current_after_write.take().unwrap_or(Ok(Some(value)));
            Ok(())
        }

        fn write_backup(&self, value: u32) -> Result<(), RegistryError> {
            let mut state = self.state.lock().expect("fake registry lock");
            if let Some(error) = state.write_backup_error.clone() {
                return Err(error);
            }
            state.backup_writes.push(value);
            state.backup = state.backup_after_write.take().unwrap_or(Ok(Some(value)));
            Ok(())
        }
    }

    #[test]
    fn apply_preserves_an_existing_backup() {
        let store = FakeStore::new(Some(0x26), Some(0x18));
        let service = Win32PrioritySeparationService::with_store(store.clone());

        let outcome = service.apply(0x2a).expect("apply");

        assert_eq!(outcome.backup, 0x18);
        assert_eq!(outcome.value, 0x2a);
        let state = store.snapshot();
        assert!(state.backup_writes.is_empty());
        assert_eq!(state.current_writes, vec![0x2a]);
    }

    #[test]
    fn backup_write_failure_blocks_the_machine_write() {
        let store = FakeStore::new(Some(0x26), None);
        store
            .state
            .lock()
            .expect("fake registry lock")
            .write_backup_error = Some(RegistryError::WriteValue("denied".to_owned()));
        let service = Win32PrioritySeparationService::with_store(store.clone());

        assert!(matches!(
            service.apply(0x2a),
            Err(Win32PrioritySeparationError::WriteBackup(_))
        ));
        let state = store.snapshot();
        assert!(state.current_writes.is_empty());
        assert!(state.backup_writes.is_empty());
    }

    #[test]
    fn machine_write_failure_retains_the_new_backup_and_reports_its_stage() {
        let store = FakeStore::new(Some(0x26), None);
        store
            .state
            .lock()
            .expect("fake registry lock")
            .write_current_error = Some(RegistryError::OpenForWrite("denied".to_owned()));
        let service = Win32PrioritySeparationService::with_store(store.clone());

        assert!(matches!(
            service.apply(0x2a),
            Err(Win32PrioritySeparationError::WriteCurrent(_))
        ));
        let state = store.snapshot();
        assert_eq!(state.backup, Ok(Some(0x26)));
        assert_eq!(state.backup_writes, vec![0x26]);
        assert!(state.current_writes.is_empty());
    }

    #[test]
    fn unverified_backup_blocks_the_first_machine_write() {
        let store = FakeStore::new(Some(0x26), None);
        store
            .state
            .lock()
            .expect("fake registry lock")
            .backup_after_write = Some(Ok(None));
        let service = Win32PrioritySeparationService::with_store(store.clone());

        assert_eq!(
            service.apply(0x2a),
            Err(Win32PrioritySeparationError::VerifyBackup(
                RegistryReadbackError::Missing
            ))
        );
        let state = store.snapshot();
        assert_eq!(state.backup_writes, vec![0x26]);
        assert!(state.current_writes.is_empty());
    }

    #[test]
    fn applied_value_must_be_confirmed_and_the_backup_remains_available() {
        let read_error = RegistryError::ReadValue("denied".to_owned());
        for (readback, problem) in [
            (Ok(None), RegistryReadbackError::Missing),
            (
                Err(read_error.clone()),
                RegistryReadbackError::Read(read_error),
            ),
            (
                Ok(Some(0x18)),
                RegistryReadbackError::Mismatch {
                    expected: 0x2a,
                    actual: 0x18,
                },
            ),
        ] {
            let store = FakeStore::new(Some(0x26), None);
            store
                .state
                .lock()
                .expect("fake registry lock")
                .current_after_write = Some(readback);
            let service = Win32PrioritySeparationService::with_store(store.clone());

            assert_eq!(
                service.apply(0x2a),
                Err(Win32PrioritySeparationError::VerifyCurrent(problem))
            );
            let state = store.snapshot();
            assert_eq!(state.backup, Ok(Some(0x26)));
            assert_eq!(state.current_writes, vec![0x2a]);
        }
    }

    #[test]
    fn restore_requires_the_exact_reviewed_backup_to_still_be_readable() {
        let (service, store) = Win32PrioritySeparationService::fake(0x2a, 0x26);
        let reviewed = service.snapshot().backup.unwrap().unwrap();
        store.replace_backup(0x1000_0026);
        assert_eq!(
            service.restore_backup(reviewed),
            Err(Win32PrioritySeparationError::BackupChanged)
        );
        let denied = RegistryError::OpenForRead("denied".into());
        store.state.lock().unwrap().backup = Err(denied.clone());
        assert_eq!(
            service.restore_backup(reviewed),
            Err(Win32PrioritySeparationError::ReadBackup(denied))
        );
        let state = store.snapshot();
        assert!(state.current_writes.is_empty());
        assert!(state.backup_writes.is_empty());
    }

    #[test]
    fn restore_verifies_the_exact_unmodified_backup_value() {
        const RAW_BACKUP: u32 = 0x1000_0026;
        let store = FakeStore::new(Some(0x2a), Some(RAW_BACKUP));
        store
            .state
            .lock()
            .expect("fake registry lock")
            .current_after_write = Some(Ok(Some(0x26)));
        let service = Win32PrioritySeparationService::with_store(store.clone());

        assert_eq!(
            service.restore_backup(RAW_BACKUP),
            Err(Win32PrioritySeparationError::VerifyCurrent(
                RegistryReadbackError::Mismatch {
                    expected: RAW_BACKUP,
                    actual: 0x26,
                }
            ))
        );
        assert_eq!(service.restore_backup(RAW_BACKUP), Ok(RAW_BACKUP));
        let state = store.snapshot();
        assert_eq!(state.current_writes, vec![RAW_BACKUP, RAW_BACKUP]);
        assert!(state.backup_writes.is_empty());
    }

    #[test]
    fn restore_without_a_backup_is_typed_and_does_not_write() {
        let store = FakeStore::new(Some(0x2a), None);
        let service = Win32PrioritySeparationService::with_store(store.clone());

        assert_eq!(
            service.restore_backup(0x26),
            Err(Win32PrioritySeparationError::BackupUnavailable)
        );
        assert!(store.snapshot().current_writes.is_empty());
    }

    #[test]
    fn snapshot_distinguishes_a_read_error_from_a_missing_value() {
        let store = FakeStore::new(None, None);
        store.state.lock().expect("fake registry lock").current =
            Err(RegistryError::OpenForRead("denied".to_owned()));
        let service = Win32PrioritySeparationService::with_store(store);

        let snapshot = service.snapshot();

        assert!(matches!(
            snapshot.current,
            Err(Win32PrioritySeparationError::ReadCurrent(_))
        ));
        assert_eq!(snapshot.backup, Ok(None));
    }
}
