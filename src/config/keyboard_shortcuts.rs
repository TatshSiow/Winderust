use serde::{Deserialize, Serialize};

use super::GeneralSettings;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ShortcutAction {
    Search,
    ShowWinderust,
    MasterAutomation,
    ResourceThresholds,
    MemoryTrim,
    KeepRunning,
    SleepPrevention,
    InstanceLimits,
    AppSuspension,
    ByFocus,
    ByRunningApp,
    ByCpuLoad,
    ByActivity,
    ByTime,
    AdaptiveProcessorPower,
    ProcessPriority,
    EfficiencyMode,
    ThreadPriority,
    DynamicPriorityBoost,
    IoPriority,
    GpuPriority,
    MemoryPriority,
    AdaptiveEngine,
    CpuLimiter,
    CpuSetsSoft,
    ProcessorAffinityHard,
    InstanceBalancing,
    TimerResolution,
}

impl ShortcutAction {
    pub(crate) const FEATURES: [Self; 26] = [
        Self::MasterAutomation,
        Self::ResourceThresholds,
        Self::MemoryTrim,
        Self::KeepRunning,
        Self::SleepPrevention,
        Self::InstanceLimits,
        Self::AppSuspension,
        Self::ByFocus,
        Self::ByRunningApp,
        Self::ByCpuLoad,
        Self::ByActivity,
        Self::ByTime,
        Self::AdaptiveProcessorPower,
        Self::ProcessPriority,
        Self::EfficiencyMode,
        Self::ThreadPriority,
        Self::DynamicPriorityBoost,
        Self::IoPriority,
        Self::GpuPriority,
        Self::MemoryPriority,
        Self::AdaptiveEngine,
        Self::CpuLimiter,
        Self::CpuSetsSoft,
        Self::ProcessorAffinityHard,
        Self::InstanceBalancing,
        Self::TimerResolution,
    ];

    fn is_feature(self) -> bool {
        !matches!(self, Self::Search | Self::ShowWinderust)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShortcutAssignmentError {
    Invalid,
    Reserved,
    Conflict(ShortcutAction),
}

impl GeneralSettings {
    pub(crate) fn shortcut(&self, action: ShortcutAction) -> Option<KeyboardShortcut> {
        let binding = match action {
            ShortcutAction::Search => &self.search_shortcut.primary,
            ShortcutAction::ShowWinderust => {
                return self.show_winderust_shortcut.map(KeyboardShortcut::from)
            }
            _ => self.feature_shortcuts.get(&action)?,
        };
        binding.enabled.then(|| binding.clone())
    }

    pub(crate) fn check_shortcut(
        &self,
        action: ShortcutAction,
        binding: &KeyboardShortcut,
    ) -> Result<(), ShortcutAssignmentError> {
        if action.is_feature() {
            SystemWideShortcut::try_from(binding)?;
        } else if action == ShortcutAction::Search
            && !binding.has_modifiers()
            && matches!(binding.chord_key(), Some(ChordKey::Char('1'..='9')))
        {
            return Err(ShortcutAssignmentError::Reserved);
        }
        self.check_saved_chord(action, binding)
    }

    fn check_saved_chord(
        &self,
        action: ShortcutAction,
        binding: &KeyboardShortcut,
    ) -> Result<(), ShortcutAssignmentError> {
        use ShortcutAssignmentError::{Conflict, Invalid, Reserved};

        let (Some(key), true) = (binding.chord_key(), binding.enabled) else {
            return Err(Invalid);
        };
        if action == ShortcutAction::ShowWinderust {
            ShowWinderustShortcut::try_from(binding.clone()).map_err(|_| Invalid)?;
        } else {
            match key {
                ChordKey::Function(number) if action == ShortcutAction::Search && number > 12 => {
                    return Err(Invalid);
                }
                ChordKey::Char(_) if action.is_feature() && !binding.has_modifiers() => {
                    return Err(Invalid);
                }
                _ => {}
            }
        }
        if matches!(
            (key, binding.ctrl, binding.alt, binding.shift),
            (ChordKey::Function(2), false, false, false)
                | (ChordKey::Function(4), false, true, false)
                | (ChordKey::Function(10), false, false, true)
        ) {
            return Err(Reserved);
        }

        let predefined = [ShortcutAction::Search, ShortcutAction::ShowWinderust];
        for other in predefined.into_iter().chain(ShortcutAction::FEATURES) {
            if other != action
                && self
                    .shortcut(other)
                    .is_some_and(|other| binding.same_chord(&other))
            {
                return Err(Conflict(other));
            }
        }
        Ok(())
    }

    pub(crate) fn set_shortcut(
        &mut self,
        action: ShortcutAction,
        mut binding: Option<KeyboardShortcut>,
    ) -> Result<(), ShortcutAssignmentError> {
        if let Some(binding) = &mut binding {
            self.check_shortcut(action, binding)?;
            binding.key.make_ascii_lowercase();
        }
        match action {
            ShortcutAction::Search => match binding {
                Some(binding) => self.search_shortcut.primary = binding,
                None => self.search_shortcut.primary.enabled = false,
            },
            ShortcutAction::ShowWinderust => {
                self.show_winderust_shortcut = binding
                    .map(ShowWinderustShortcut::try_from)
                    .transpose()
                    .map_err(|_| ShortcutAssignmentError::Invalid)?;
            }
            _ => {
                if let Some(binding) = binding {
                    self.feature_shortcuts.insert(action, binding);
                } else {
                    self.feature_shortcuts.remove(&action);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn restore_shortcut_defaults(&mut self) {
        self.search_shortcut = SearchShortcut::default();
        self.show_winderust_shortcut = None;
        self.feature_shortcuts.clear();
    }

    pub(crate) fn system_wide_shortcuts(
        &self,
    ) -> impl Iterator<
        Item = (
            ShortcutAction,
            Result<SystemWideShortcut, ShortcutAssignmentError>,
        ),
    > + '_ {
        self.show_winderust_shortcut
            .into_iter()
            .map(|shortcut| (ShortcutAction::ShowWinderust, Ok(shortcut.into())))
            .chain(
                self.feature_shortcuts
                    .iter()
                    .map(|(&action, binding)| (action, SystemWideShortcut::try_from(binding))),
            )
    }

    pub(super) fn validate_feature_shortcuts(&self) -> Result<(), ShortcutAssignmentError> {
        for (&action, binding) in &self.feature_shortcuts {
            if !action.is_feature() {
                return Err(ShortcutAssignmentError::Invalid);
            }
            // A saved shortcut can use a key that Windows cannot register system-wide.
            // Keep that binding so the app can show it and let the user reassign it.
            self.check_saved_chord(action, binding)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChordKey {
    Char(char),
    Function(u8),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardShortcut {
    pub key: String,
    #[serde(default = "shortcut_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub alt: bool,
    #[serde(default)]
    pub shift: bool,
}

impl KeyboardShortcut {
    fn chord_key(&self) -> Option<ChordKey> {
        let mut characters = self.key.chars();
        let key = characters.next()?;
        if characters.next().is_none() {
            return (!key.is_whitespace() && !key.is_control())
                .then_some(ChordKey::Char(key.to_ascii_lowercase()));
        }
        let number = self.key.strip_prefix(['f', 'F'])?.parse().ok()?;
        (1..=24)
            .contains(&number)
            .then_some(ChordKey::Function(number))
    }

    fn has_modifiers(&self) -> bool {
        self.ctrl || self.alt || self.shift
    }

    fn same_chord(&self, other: &Self) -> bool {
        self.ctrl == other.ctrl
            && self.alt == other.alt
            && self.shift == other.shift
            && self.chord_key() == other.chord_key()
    }
}

impl std::fmt::Display for KeyboardShortcut {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (enabled, label) in [
            (self.ctrl, "Ctrl+"),
            (self.alt, "Alt+"),
            (self.shift, "Shift+"),
        ] {
            if enabled {
                formatter.write_str(label)?;
            }
        }
        formatter.write_str(&self.key.to_uppercase())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchShortcut {
    pub primary: KeyboardShortcut,
}
impl Default for SearchShortcut {
    fn default() -> Self {
        Self {
            primary: KeyboardShortcut {
                key: "k".into(),
                enabled: true,
                ctrl: true,
                alt: false,
                shift: false,
            },
        }
    }
}

fn shortcut_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SystemWideShortcutKey {
    Character(u8),
    Function(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SystemWideShortcut {
    key: SystemWideShortcutKey,
    ctrl: bool,
    alt: bool,
    shift: bool,
}

impl SystemWideShortcut {
    pub(crate) fn key(self) -> SystemWideShortcutKey {
        self.key
    }

    pub(crate) fn modifiers(self) -> (bool, bool, bool) {
        (self.ctrl, self.alt, self.shift)
    }
}

impl TryFrom<&KeyboardShortcut> for SystemWideShortcut {
    type Error = ShortcutAssignmentError;

    fn try_from(binding: &KeyboardShortcut) -> Result<Self, Self::Error> {
        use ShortcutAssignmentError::{Invalid, Reserved};

        if !binding.enabled {
            return Err(Invalid);
        }
        let key = match binding.chord_key() {
            Some(ChordKey::Char(key)) if key.is_ascii_alphanumeric() && binding.has_modifiers() => {
                SystemWideShortcutKey::Character(key.to_ascii_uppercase() as u8)
            }
            Some(ChordKey::Function(12)) => return Err(Reserved),
            Some(ChordKey::Function(number)) => SystemWideShortcutKey::Function(number),
            _ => return Err(Invalid),
        };
        Ok(Self {
            key,
            ctrl: binding.ctrl,
            alt: binding.alt,
            shift: binding.shift,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "KeyboardShortcut", into = "KeyboardShortcut")]
pub struct ShowWinderustShortcut(SystemWideShortcut);

impl ShowWinderustShortcut {
    pub(crate) fn conflicts_with_search(self, search: &KeyboardShortcut) -> bool {
        search.enabled && KeyboardShortcut::from(self).same_chord(search)
    }
}

impl From<ShowWinderustShortcut> for SystemWideShortcut {
    fn from(binding: ShowWinderustShortcut) -> Self {
        binding.0
    }
}

impl TryFrom<KeyboardShortcut> for ShowWinderustShortcut {
    type Error = &'static str;

    fn try_from(binding: KeyboardShortcut) -> Result<Self, Self::Error> {
        const INVALID: &str = "Show Winderust requires at least two of Ctrl, Alt, and Shift plus A–Z, a digit, or a function key other than F12.";
        let modifiers = [binding.ctrl, binding.alt, binding.shift];
        if modifiers.into_iter().filter(|pressed| *pressed).count() < 2 {
            return Err(INVALID);
        }
        let shortcut = SystemWideShortcut::try_from(&binding).map_err(|_| INVALID)?;
        if let SystemWideShortcutKey::Function(number) = shortcut.key {
            if !binding.key.eq_ignore_ascii_case(&format!("f{number}")) {
                return Err(INVALID);
            }
        }
        Ok(Self(shortcut))
    }
}

impl From<ShowWinderustShortcut> for KeyboardShortcut {
    fn from(binding: ShowWinderustShortcut) -> Self {
        let binding = binding.0;
        let key = match binding.key {
            SystemWideShortcutKey::Character(key) => {
                char::from(key.to_ascii_lowercase()).to_string()
            }
            SystemWideShortcutKey::Function(number) => format!("f{number}"),
        };
        Self {
            key,
            enabled: true,
            ctrl: binding.ctrl,
            alt: binding.alt,
            shift: binding.shift,
        }
    }
}

impl std::fmt::Display for ShowWinderustShortcut {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&KeyboardShortcut::from(*self), formatter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;

    fn shortcut(key: &str) -> KeyboardShortcut {
        KeyboardShortcut {
            key: key.into(),
            enabled: true,
            ctrl: true,
            alt: false,
            shift: true,
        }
    }

    #[test]
    fn show_winderust_accepts_only_supported_keys_with_two_modifiers() {
        for key in ["a", "7", "f1", "F11", "F13", "f24"] {
            assert!(ShowWinderustShortcut::try_from(shortcut(key)).is_ok());
        }
        for key in ["/", "é", "f0", "f01", "f+1", "F12", "f25"] {
            assert!(ShowWinderustShortcut::try_from(shortcut(key)).is_err());
        }
        let mut unsupported = shortcut("a");
        unsupported.shift = false;
        assert!(ShowWinderustShortcut::try_from(unsupported).is_err());
    }

    #[test]
    fn show_winderust_round_trips_and_rejects_an_active_search_conflict() {
        let mut settings = Settings::default();
        let previous = toml::to_string(&settings).unwrap();
        assert!(!previous.contains("show_winderust_shortcut"));
        assert_eq!(
            toml::from_str::<Settings>(&previous)
                .unwrap()
                .general
                .show_winderust_shortcut,
            None
        );

        let chord = ShowWinderustShortcut::try_from(shortcut("F9")).unwrap();
        settings.general.show_winderust_shortcut = Some(chord);
        settings.battery_profile_mut();
        let saved: Settings = toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
        assert_eq!(saved.general.show_winderust_shortcut, Some(chord));
        assert_eq!(
            saved.battery_profile().general.show_winderust_shortcut,
            Some(chord)
        );

        settings.general.search_shortcut.primary = shortcut("f9");
        assert!(settings.validate().is_err());
        settings.general.search_shortcut.primary.enabled = false;
        assert!(settings.validate().is_ok());
    }

    #[test]
    fn feature_shortcuts_validate_chords_before_assignment() {
        use ShortcutAction::{CpuLimiter, MemoryTrim, Search, ShowWinderust};
        use ShortcutAssignmentError::{Conflict, Invalid, Reserved};

        let mut general = Settings::default().general;
        assert_eq!(
            general.check_shortcut(
                MemoryTrim,
                &KeyboardShortcut {
                    key: "K".into(),
                    ..general.search_shortcut.primary.clone()
                }
            ),
            Err(Conflict(Search))
        );
        assert_eq!(
            general.check_shortcut(
                MemoryTrim,
                &KeyboardShortcut {
                    ctrl: false,
                    shift: false,
                    ..shortcut("f2")
                }
            ),
            Err(Reserved)
        );
        assert_eq!(
            general.check_shortcut(
                MemoryTrim,
                &KeyboardShortcut {
                    ctrl: false,
                    shift: false,
                    ..shortcut("k")
                }
            ),
            Err(Invalid)
        );
        assert!(general.check_shortcut(MemoryTrim, &shortcut("f13")).is_ok());
        assert_eq!(
            general.check_shortcut(MemoryTrim, &shortcut("f12")),
            Err(Reserved)
        );
        assert_eq!(
            general.check_shortcut(MemoryTrim, &shortcut("f25")),
            Err(Invalid)
        );
        assert_eq!(
            general.check_shortcut(MemoryTrim, &shortcut("/")),
            Err(Invalid)
        );
        assert_eq!(
            general.check_shortcut(
                Search,
                &KeyboardShortcut {
                    ctrl: false,
                    shift: false,
                    ..shortcut("1")
                }
            ),
            Err(Reserved)
        );

        general
            .set_shortcut(MemoryTrim, Some(shortcut("F9")))
            .unwrap();
        assert_eq!(general.shortcut(MemoryTrim), Some(shortcut("f9")));
        assert_eq!(
            general.check_shortcut(CpuLimiter, &shortcut("f09")),
            Err(Conflict(MemoryTrim))
        );
        assert_eq!(
            general.check_shortcut(ShowWinderust, &shortcut("f9")),
            Err(Conflict(MemoryTrim))
        );
        general.set_shortcut(MemoryTrim, None).unwrap();
        general
            .set_shortcut(ShowWinderust, Some(shortcut("f9")))
            .unwrap();
        assert_eq!(
            general.check_shortcut(MemoryTrim, &shortcut("F9")),
            Err(Conflict(ShowWinderust))
        );
    }

    #[test]
    fn system_wide_registration_preserves_saved_bindings_that_need_reassignment() {
        use ShortcutAction::{KeepRunning, MemoryTrim, ShowWinderust};

        let mut settings = Settings::default();
        settings
            .general
            .set_shortcut(ShowWinderust, Some(shortcut("f9")))
            .unwrap();
        let prior_binding = shortcut("/");
        settings
            .general
            .feature_shortcuts
            .insert(KeepRunning, prior_binding.clone());
        let native_binding = KeyboardShortcut {
            ctrl: false,
            shift: false,
            ..shortcut("f6")
        };
        settings
            .general
            .set_shortcut(MemoryTrim, Some(native_binding.clone()))
            .unwrap();

        let saved: Settings = toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
        assert!(saved.validate().is_ok());
        assert_eq!(saved.general.shortcut(KeepRunning), Some(prior_binding));
        let registrations: Vec<_> = saved.general.system_wide_shortcuts().collect();
        assert_eq!(
            registrations,
            [
                (ShowWinderust, SystemWideShortcut::try_from(&shortcut("f9"))),
                (MemoryTrim, SystemWideShortcut::try_from(&native_binding)),
                (KeepRunning, Err(ShortcutAssignmentError::Invalid)),
            ]
        );
    }

    #[test]
    fn shortcuts_round_trip_and_reset_as_shared_settings() {
        use ShortcutAction::{KeepRunning, MasterAutomation, Search, ShowWinderust};

        let mut settings = Settings::default();
        let default_text = toml::to_string(&settings).unwrap();
        assert!(!default_text.contains("feature_shortcuts"));
        let previous: Settings = toml::from_str(&default_text).unwrap();
        for action in ShortcutAction::FEATURES {
            assert_eq!(previous.general.shortcut(action), None);
        }

        let assigned = [
            (MasterAutomation, shortcut("9")),
            (KeepRunning, shortcut("f5")),
            (ShowWinderust, shortcut("f6")),
            (Search, shortcut("j")),
        ];
        for (action, binding) in &assigned {
            settings
                .general
                .set_shortcut(*action, Some(binding.clone()))
                .unwrap();
        }
        settings.keep_running.enabled = true;
        settings.battery_profile_mut();
        let saved: Settings = toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
        assert!(saved.validate().is_ok());
        for (action, binding) in assigned {
            assert_eq!(saved.general.shortcut(action).as_ref(), Some(&binding));
            assert_eq!(
                saved.battery_profile().general.shortcut(action),
                Some(binding)
            );
        }

        settings.general.restore_shortcut_defaults();
        settings.sync_shared_settings_to_battery();
        assert_eq!(settings.general, previous.general);
        assert_eq!(settings.battery_profile().general, previous.general);
        assert!(settings.keep_running.enabled);
    }

    #[test]
    fn search_shortcut_retains_the_saved_primary_and_omits_secondary() {
        let mut settings = Settings::default();
        let primary = KeyboardShortcut {
            ctrl: false,
            shift: false,
            ..shortcut("1")
        };
        settings.general.search_shortcut.primary = primary.clone();
        let mut previous = toml::to_string(&settings).unwrap();
        assert!(previous.contains("[general.search_hotkeys.primary]"));
        previous.push_str("\n[general.search_hotkeys.secondary]\nkey = \"/\"\n");

        let saved: Settings = toml::from_str(&previous).unwrap();
        assert!(saved.validate().is_ok());
        assert_eq!(
            saved.general.shortcut(ShortcutAction::Search),
            Some(primary)
        );
        assert!(!toml::to_string(&saved)
            .unwrap()
            .contains("search_hotkeys.secondary"));
    }

    #[test]
    fn persisted_feature_shortcuts_reject_invalid_targets_and_duplicates() {
        use ShortcutAction::{MemoryTrim, Search, SleepPrevention};

        let mut settings = Settings::default();
        let shortcuts = &mut settings.general.feature_shortcuts;
        shortcuts.insert(Search, shortcut("a"));
        assert!(settings.validate().is_err());

        let shortcuts = &mut settings.general.feature_shortcuts;
        shortcuts.remove(&Search);
        shortcuts.insert(MemoryTrim, shortcut("f6"));
        shortcuts.insert(SleepPrevention, shortcut("F6"));
        assert!(settings.validate().is_err());
    }
}
