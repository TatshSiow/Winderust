use super::PriorityState;
use crate::{
    application::priority_control::Value,
    config::{
        ProcessDynamicPriorityBoostSetting as Boost, ProcessGpuPrioritySetting as Gpu,
        ProcessIoPrioritySetting as Io, ProcessMemoryPrioritySetting as Memory,
        ProcessPrioritySetting as Process, ProcessThreadPrioritySetting as Thread,
    },
};

// Preserve the ascending display order independently of the settings enums.
pub(super) fn sort_key(state: PriorityState) -> i8 {
    match state {
        PriorityState::Value(Value::Process(level)) => match level {
            Process::Idle => -6,
            Process::BelowNormal => -5,
            Process::Normal => -4,
            Process::AboveNormal => -3,
            Process::High => -2,
            Process::Realtime => -1,
            Process::Default => 0,
        },
        PriorityState::Value(Value::Thread(level)) => match level {
            Thread::Idle => -7,
            Thread::Lowest => -6,
            Thread::BelowNormal => -5,
            Thread::Normal => -4,
            Thread::AboveNormal => -3,
            Thread::Highest => -2,
            Thread::TimeCritical => -1,
            Thread::Default => 0,
        },
        PriorityState::Value(Value::Io(level)) => match level {
            Io::VeryLow => -5,
            Io::Low => -4,
            Io::Normal => -3,
            Io::High => -2,
            Io::Critical => -1,
            Io::Default => 0,
        },
        PriorityState::Value(Value::Gpu(level)) => match level {
            Gpu::Idle => -6,
            Gpu::BelowNormal => -5,
            Gpu::Normal => -4,
            Gpu::AboveNormal => -3,
            Gpu::High => -2,
            Gpu::Realtime => -1,
            Gpu::Default => 0,
        },
        PriorityState::Value(Value::Memory(level)) => match level {
            Memory::Default => 0,
            Memory::VeryLow => 1,
            Memory::Low => 2,
            Memory::Medium => 3,
            Memory::BelowNormal => 4,
            Memory::Normal => 5,
        },
        PriorityState::Value(Value::DynamicBoost(level)) => match level {
            Boost::Disabled => -2,
            Boost::Enabled => -1,
            Boost::Default => 0,
        },
        PriorityState::EfficiencyMode(enabled) => i8::from(enabled),
        PriorityState::Mixed => i8::MAX,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_columns_preserve_every_display_rank() {
        fn ranks<const N: usize>(values: [Value; N]) -> [i8; N] {
            values.map(|value| PriorityState::Value(value).sort_key())
        }

        assert_eq!(
            ranks(Process::ADVANCED_ALL.map(Value::Process)),
            [0, -6, -5, -4, -3, -2, -1]
        );
        assert_eq!(
            ranks(Thread::ADVANCED_ALL.map(Value::Thread)),
            [0, -7, -6, -5, -4, -3, -2, -1]
        );
        assert_eq!(
            ranks(Io::ADVANCED_ALL.map(Value::Io)),
            [0, -5, -4, -3, -2, -1]
        );
        assert_eq!(
            ranks(Gpu::ADVANCED_ALL.map(Value::Gpu)),
            [0, -6, -5, -4, -3, -2, -1]
        );
        assert_eq!(ranks(Memory::ALL.map(Value::Memory)), [0, 1, 2, 3, 4, 5]);
        assert_eq!(ranks(Boost::ALL.map(Value::DynamicBoost)), [0, -1, -2]);
        assert_eq!(PriorityState::EfficiencyMode(false).sort_key(), 0);
        assert_eq!(PriorityState::EfficiencyMode(true).sort_key(), 1);
        assert_eq!(PriorityState::Mixed.sort_key(), i8::MAX);
    }
}
