//! Handle-free Instance Limits evidence. An incomplete pass can prove only a lower bound.

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CountObservation {
    Complete(u32),
    Incomplete {
        known_lower_bound: u32,
        reason: String,
    },
    Unavailable {
        reason: String,
    },
    Conflict,
}

#[derive(Clone)]
pub(crate) struct PathCounts {
    pub(crate) present: Vec<(String, CountObservation)>,
    pub(crate) absent: CountObservation,
}

impl PathCounts {
    pub(crate) fn no_sample(reason: &str) -> Self {
        Self {
            present: Vec::new(),
            absent: CountObservation::Unavailable {
                reason: reason.into(),
            },
        }
    }
}
