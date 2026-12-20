//! Only this frame can turn an offered choice into an Immediate Action.
//! The resulting request carries no authority over a process.
use std::borrow::Cow;

use super::{
    is_default, request_priority, snapshot_target, CurrentControls, Kind,
    ProcessControlActionReceiver, ProcessGuardSettings, ProcessInfo, ProcessListSetting,
    RuntimeCommandError, RuntimeHandle, Value,
};
use rust_i18n::t;

pub(crate) fn priority_choices(kind: Kind, advanced: bool) -> impl Iterator<Item = Value> {
    kind.choices(advanced)
        .into_iter()
        .filter(|&value| !is_default(value))
}

pub(crate) fn efficiency_labels() -> [(bool, Cow<'static, str>); 2] {
    [(true, t!("common.enabled")), (false, t!("common.disabled"))]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingAction {
    Efficiency(bool),
    RestoreEfficiency(bool),
    Priority(Value),
    RestorePriority(Value),
}

impl SettingAction {
    pub(crate) fn submit(
        self,
        runtime: &RuntimeHandle,
        processes: &[ProcessInfo],
        guard: &ProcessGuardSettings,
    ) -> Result<ProcessControlActionReceiver, RuntimeCommandError> {
        let targets = || {
            processes
                .iter()
                .map(|p| snapshot_target(p, guard))
                .collect()
        };
        match self {
            Self::Efficiency(value) => runtime.request_efficiency_mode_action(targets(), value),
            Self::RestoreEfficiency(value) => runtime.request_restore_process_list_setting(
                targets(),
                ProcessListSetting::EfficiencyMode(value),
            ),
            Self::Priority(value) => request_priority(runtime, value, false, targets),
            Self::RestorePriority(value) => request_priority(runtime, value, true, targets),
        }
    }
}

pub(crate) struct Frame<'a> {
    pub(crate) current: &'a CurrentControls,
    pub(crate) advanced: bool,
    pub(crate) enabled: bool,
}

#[derive(Clone, Copy)]
enum Offered {
    Efficiency(bool),
    Priority(Value),
}

#[derive(Clone, Copy)]
pub(crate) struct Ticket<'a>(&'a Frame<'a>, Offered);

impl<'a> Frame<'a> {
    pub(crate) fn efficiency(&self) -> [(bool, Cow<'static, str>, Ticket<'_>); 2] {
        efficiency_labels()
            .map(|(value, label)| (value, label, Ticket(self, Offered::Efficiency(value))))
    }

    pub(crate) fn priorities(
        &'a self,
        kind: Kind,
    ) -> impl Iterator<Item = (Value, Cow<'static, str>, Ticket<'a>)> {
        priority_choices(kind, self.advanced).map(move |value| {
            (
                value,
                value.to_string().into(),
                Ticket(self, Offered::Priority(value)),
            )
        })
    }

    // The borrow prevents retaining a ticket across draws. Reject a ticket from
    // another simultaneously open menu even if both offer the same value.
    pub(crate) fn resolve(&self, ticket: Ticket<'_>, restore: bool) -> Option<SettingAction> {
        if !self.enabled || !std::ptr::eq(self, ticket.0) {
            return None;
        }
        match ticket.1 {
            Offered::Efficiency(value)
                if restore == (self.current.efficiency_mode == Some(value)) =>
            {
                Some(if restore {
                    SettingAction::RestoreEfficiency(value)
                } else {
                    SettingAction::Efficiency(value)
                })
            }
            Offered::Priority(value) if restore == self.current.priorities.contains(&value) => {
                Some(if restore {
                    SettingAction::RestorePriority(value)
                } else {
                    SettingAction::Priority(value)
                })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tickets_require_the_offering_frame_and_a_permitted_intent() {
        let current = CurrentControls {
            efficiency_mode: Some(true),
            ..Default::default()
        };
        let first = Frame {
            current: &current,
            advanced: true,
            enabled: true,
        };
        let another = Frame { ..first };
        let disabled = Frame {
            enabled: false,
            ..first
        };
        let (value, _, ticket) = first.priorities(Kind::Process).next().unwrap();
        assert_eq!(
            first.resolve(ticket, false),
            Some(SettingAction::Priority(value))
        );
        assert_eq!(first.resolve(ticket, true), None);
        assert_eq!(another.resolve(ticket, false), None);
        let enabled = first.efficiency()[0].2;
        assert_eq!(
            first.resolve(enabled, true),
            Some(SettingAction::RestoreEfficiency(true))
        );
        assert_eq!(first.resolve(enabled, false), None);
        assert_eq!(another.resolve(enabled, true), None);
        assert_eq!(disabled.resolve(disabled.efficiency()[0].2, true), None);
    }
}
