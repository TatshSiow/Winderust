#[cfg(test)]
mod tests {
    use super::super::PriorityState;
    use crate::{
        application::priority_control::Value,
        config::{
            ProcessDynamicPriorityBoostSetting as Boost, ProcessGpuPrioritySetting as Gpu,
            ProcessIoPrioritySetting as Io, ProcessMemoryPrioritySetting as Memory,
            ProcessPrioritySetting as Process, ProcessThreadPrioritySetting as Thread,
        },
    };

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
