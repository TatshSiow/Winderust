//! Handle-free Instance Limits evidence. An incomplete pass can prove only a lower bound.

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CountObservation {
    Complete(u32),
    /// Other spellings could be this installation. Only this lower bound is proven.
    UnresolvedAliases(u32),
    Incomplete {
        known_lower_bound: u32,
        reason: String,
    },
    Unavailable {
        reason: String,
    },
    Conflict,
}

impl CountObservation {
    pub(crate) fn lower_bound(&self) -> u32 {
        match *self {
            Self::Complete(count) | Self::UnresolvedAliases(count) => count,
            Self::Incomplete {
                known_lower_bound, ..
            } => known_lower_bound,
            Self::Unavailable { .. } | Self::Conflict => 0,
        }
    }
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
