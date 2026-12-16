mod by_running_app;
pub mod decision_engine;
pub mod execution_failure;
pub(crate) mod power_plan_choice;
pub(crate) mod power_plan_inputs;

pub(crate) use by_running_app::RunningAppSelection;
pub use decision_engine::{decide, ByRunningAppDecision, DecisionInput};
pub use execution_failure::{
    execution_failure_suppression_threshold, set_execution_failure_suppression_threshold,
    ExecutionFailureTracker, ExecutionSuppression,
};
