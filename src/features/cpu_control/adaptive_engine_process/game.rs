//! Resolve one foreground game against the active power source's saved tuning.
use crate::{
    config::{
        AdaptiveEngineProcessSettings, AdaptiveGameProfile, ExecutableIdentity, UnresolvedRule,
    },
    process_values::ProcessInfo,
};
use std::path::{Path, PathBuf};

/// Continuity marker only. Every pass needs fresh evidence before applying this pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GameWorkload {
    pub(super) generation: (u32, u64),
    pub(crate) thresholds: BackgroundThresholds,
}

impl GameWorkload {
    pub(crate) fn status(self) -> (u32, u8, u8) {
        (
            self.generation.0,
            self.thresholds.background,
            self.thresholds.recovery,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BackgroundThresholds {
    pub(super) background: u8,
    pub(super) recovery: u8,
}

impl From<&AdaptiveEngineProcessSettings> for BackgroundThresholds {
    fn from(base: &AdaptiveEngineProcessSettings) -> Self {
        Self {
            background: base.background_app_cpu_threshold_percent,
            recovery: base.cpu_recovery_threshold_percent,
        }
    }
}

/// Conditional tuning only. This is never evidence of a live foreground match.
pub(crate) fn game_thresholds(
    base: &AdaptiveEngineProcessSettings,
    game: &AdaptiveGameProfile,
) -> Option<(u8, u8)> {
    let hot = game.background_app_cpu_threshold_percent;
    let recovery = game.cpu_recovery_threshold_percent;
    (game.enabled
        && (hot != base.background_app_cpu_threshold_percent
            || recovery != base.cpu_recovery_threshold_percent))
        .then_some((hot, recovery))
}

fn effective_profiles<'a>(
    base: &'a AdaptiveEngineProcessSettings,
    profiles: &'a [AdaptiveGameProfile],
) -> impl Iterator<Item = (&'a Path, u8, u8)> {
    profiles.iter().filter_map(|game| {
        let (hot, recovery) = game_thresholds(base, game)?;
        Some((Path::new(&game.executable_path), hot, recovery))
    })
}

pub(crate) fn game_requires_foreground(settings: &crate::config::Settings) -> bool {
    effective_profiles(
        &settings.adaptive_engine_process,
        &settings.adaptive_game_profiles,
    )
    .next()
    .is_some()
}

/// The caller has already checked master switches and active process policies.
pub(crate) fn same_game_profiles(
    ac: &crate::config::Settings,
    dc: &crate::config::Settings,
) -> bool {
    effective_profiles(&ac.adaptive_engine_process, &ac.adaptive_game_profiles).eq(
        effective_profiles(&dc.adaptive_engine_process, &dc.adaptive_game_profiles),
    )
}

pub(crate) fn game_workload<'a>(
    base: &AdaptiveEngineProcessSettings,
    profiles: &[AdaptiveGameProfile],
    foreground: impl FnOnce() -> Option<&'a ProcessInfo>,
    session: u32,
    identity: &impl ExecutableIdentity,
    observed_path: impl Fn(&ProcessInfo) -> Option<PathBuf>,
) -> Result<Option<GameWorkload>, UnresolvedRule> {
    let mut enabled = effective_profiles(base, profiles).peekable();
    if enabled.peek().is_none() {
        return Ok(None);
    }
    let process = foreground().ok_or(UnresolvedRule)?;
    let mut path = None;
    for (target, background, recovery) in enabled {
        let basename = target
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(UnresolvedRule)?;
        if !identity
            .try_same_name(&process.name, basename)
            .ok_or(UnresolvedRule)?
        {
            continue;
        }
        let generation = (process.id, process.creation_time.ok_or(UnresolvedRule)?);
        if process.session_id != Some(session) || session == 0 {
            return Err(UnresolvedRule);
        }
        let observed = path
            .get_or_insert_with(|| observed_path(process))
            .as_deref()
            .filter(|p| p.is_absolute() && p.to_str().is_some())
            .ok_or(UnresolvedRule)?;
        if identity
            .try_same_path(target, observed)
            .ok_or(UnresolvedRule)?
        {
            return Ok(Some(GameWorkload {
                generation,
                thresholds: BackgroundThresholds {
                    background,
                    recovery,
                },
            }));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TestIdentity;
    use std::cell::Cell;

    #[test]
    fn game_profile_resolution_is_lazy_and_needs_a_verified_session_and_path() {
        let base = AdaptiveEngineProcessSettings::default();
        let mut game = AdaptiveGameProfile {
            enabled: false,
            name: "Game".into(),
            executable_path: r"C:\Games\play.exe".into(),
            background_app_cpu_threshold_percent: 20,
            cpu_recovery_threshold_percent: 4,
        };
        let mut row = ProcessInfo::from_entry(21, 1, "play.exe".into());
        row.creation_time = Some(77);
        row.session_id = Some(2);
        let unused = |_: &ProcessInfo| panic!("unexpected foreground path read");
        let skipped = |game: &AdaptiveGameProfile| {
            game_workload(
                &base,
                std::slice::from_ref(game),
                || panic!("unexpected foreground lookup"),
                2,
                &TestIdentity,
                unused,
            )
        };
        assert_eq!(skipped(&game), Ok(None));
        game.enabled = true;
        assert_eq!(
            skipped(&AdaptiveGameProfile {
                background_app_cpu_threshold_percent: base.background_app_cpu_threshold_percent,
                cpu_recovery_threshold_percent: base.cpu_recovery_threshold_percent,
                ..game.clone()
            }),
            Ok(None)
        );
        let mut other = game.clone();
        other.executable_path = r"C:\Other\play.exe".into();
        let games = [other, game];
        let uncertain = crate::config::executable_identity::ComparisonFixture {
            name: Some(true),
            path: None,
        };
        assert_eq!(
            game_workload(
                &base,
                &games,
                || Some(&row),
                2,
                &uncertain,
                |_| { Some(PathBuf::from(r"C:\Games\play.exe")) }
            ),
            Err(UnresolvedRule)
        );
        for session in [0, 1] {
            assert_eq!(
                game_workload(&base, &games, || Some(&row), session, &TestIdentity, unused),
                Err(UnresolvedRule)
            );
        }
        let reads = Cell::new(0);
        let matched = game_workload(
            &base,
            &games,
            || Some(&row),
            2,
            &TestIdentity,
            |_| {
                reads.set(reads.get() + 1);
                Some(PathBuf::from(r"C:\Games\play.exe"))
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(reads.get(), 1);
        assert_eq!(matched.generation, (21, 77));
        assert_eq!(
            (matched.thresholds.background, matched.thresholds.recovery),
            (20, 4)
        );
        row.creation_time = None;
        assert_eq!(
            game_workload(&base, &games, || Some(&row), 2, &TestIdentity, unused),
            Err(UnresolvedRule)
        );
        row.name = "launcher.exe".into();
        assert_eq!(
            game_workload(&base, &games, || Some(&row), 2, &TestIdentity, unused),
            Ok(None)
        );
    }
}
