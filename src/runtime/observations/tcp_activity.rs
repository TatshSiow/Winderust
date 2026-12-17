//! Process-path and connection-local TCP payload history for App Suspension.
use std::collections::BTreeMap;

pub(crate) type NetworkConnectionSnapshot = BTreeMap<String, NetworkConnections>;
pub(crate) type NetworkConnections = BTreeMap<String, Option<NetworkActivityCounters>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NetworkActivityCounters {
    pub(crate) bytes_in: u64,
    pub(crate) bytes_out: u64,
}

/// Compare only connections with usable counters in both samples.
/// First observations and gaps establish a baseline without reporting activity.
pub(crate) fn payload_deltas<'a>(
    previous: &'a NetworkConnections,
    current: &'a NetworkConnections,
) -> impl Iterator<Item = NetworkActivityCounters> + 'a {
    current.iter().filter_map(|(key, sample)| {
        let sample = sample.as_ref()?;
        let baseline = previous.get(key)?.as_ref()?;
        Some(NetworkActivityCounters {
            bytes_in: sample.bytes_in.saturating_sub(baseline.bytes_in),
            bytes_out: sample.bytes_out.saturating_sub(baseline.bytes_out),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_deltas_require_continuous_counters_and_do_not_wrap() {
        let counters = |bytes_in, bytes_out| {
            Some(NetworkActivityCounters {
                bytes_in,
                bytes_out,
            })
        };
        let previous = BTreeMap::from([
            ("steady".into(), counters(10, 30)),
            ("lost".into(), counters(20, 40)),
            ("restored".into(), None),
        ]);
        let current = BTreeMap::from([
            ("steady".into(), counters(9, 35)),
            ("lost".into(), None),
            ("restored".into(), counters(80, 90)),
            ("new".into(), counters(90, 100)),
        ]);
        assert_eq!(
            payload_deltas(&previous, &current).collect::<Vec<_>>(),
            [NetworkActivityCounters {
                bytes_in: 0,
                bytes_out: 5
            }]
        );
    }
}
