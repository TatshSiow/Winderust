use std::path::{Path, PathBuf};

/// Adaptive's read-only view of the ordered By Running App search.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) enum RunningAppSelection {
    #[default]
    NoMatch,
    Unknown,
    Selected {
        id: u32,
        creation_time: u64,
        path: PathBuf,
        unresolved: Vec<(u32, u64)>,
    },
}

impl RunningAppSelection {
    pub(crate) fn winner(&self) -> Option<(u32, u64)> {
        match self {
            Self::Selected {
                id, creation_time, ..
            } => Some((*id, *creation_time)),
            _ => None,
        }
    }

    pub(crate) fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown)
    }

    pub(crate) fn needs_retry(&self) -> bool {
        self.is_unknown()
            || matches!(self, Self::Selected { unresolved, .. } if !unresolved.is_empty())
    }

    pub(crate) fn excludes(&self, pid: u32, generation: Option<u64>, image: Option<&Path>) -> bool {
        match self {
            Self::NoMatch => false,
            Self::Unknown => true,
            Self::Selected {
                id,
                creation_time,
                path,
                unresolved,
            } => {
                // Missing evidence cannot disprove a match. A known replacement is a new target.
                (*id == pid
                    && generation.is_none_or(|time| {
                        time == *creation_time && image.is_none_or(|p| may_be_same_image(p, path))
                    }))
                    || unresolved
                        .iter()
                        .any(|&(id, time)| id == pid && generation.is_none_or(|g| time == g))
            }
        }
    }
}

// A case alias can defer acquisition, but never authorizes a Windows operation.
fn may_be_same_image(observed: &Path, selected: &Path) -> bool {
    !observed.is_absolute()
        || observed == selected
        || observed
            .to_str()
            .zip(selected.to_str())
            .is_none_or(|(a, b)| {
                a.replace('/', "\\").to_uppercase() == b.replace('/', "\\").to_uppercase()
            })
}
