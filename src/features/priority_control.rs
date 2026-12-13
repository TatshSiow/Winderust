pub(crate) mod dynamic_priority_boost;
pub(crate) mod efficiency_mode;
pub(crate) mod gpu_priority;
pub(crate) mod io_priority;
pub(crate) mod memory_priority;
pub(crate) mod process_priority;
pub(crate) mod thread_priority;

/// Keep Winderust's own processes out of automatic claims and failure tracking.
/// The controller still rechecks helper identity when acquiring a live handle.
pub(crate) fn skip_priority_target(process_id: u32, current_process_id: u32) -> bool {
    process_id == 0
        || process_id == current_process_id
        || crate::backend::is_helper_process(process_id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PriorityProcessTier {
    Foreground,
    VisibleWindow,
    Background,
}

impl PriorityProcessTier {
    pub(crate) fn from_flags(foreground: bool, visible_window: bool) -> Self {
        if foreground {
            Self::Foreground
        } else if visible_window {
            Self::VisibleWindow
        } else {
            Self::Background
        }
    }

    pub(crate) fn select<T: Copy>(self, foreground: T, visible_window: T, background: T) -> T {
        match self {
            Self::Foreground => foreground,
            Self::VisibleWindow => visible_window,
            Self::Background => background,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PriorityProcessTier;

    #[test]
    fn priority_tier_prefers_foreground_then_visible_window_then_background() {
        assert_eq!(
            PriorityProcessTier::from_flags(true, true).select(3, 2, 1),
            3
        );
        assert_eq!(
            PriorityProcessTier::from_flags(false, true).select(3, 2, 1),
            2
        );
        assert_eq!(
            PriorityProcessTier::from_flags(false, false).select(3, 2, 1),
            1
        );
    }
}
