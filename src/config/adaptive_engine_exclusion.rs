use serde::{Deserialize, Serialize};

use super::{settings::default_true, ExecutableSelector};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdaptiveEngineExclusionRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(flatten)]
    pub selector: ExecutableSelector,
}

impl AdaptiveEngineExclusionRule {
    pub(crate) fn exact_path(path: impl Into<String>) -> Self {
        Self {
            enabled: true,
            selector: ExecutableSelector::ExactPath {
                executable_path: path.into(),
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn exact_name(name: impl Into<String>) -> Self {
        Self {
            enabled: true,
            selector: ExecutableSelector::ExactName {
                executable_name: name.into(),
            },
        }
    }
}
