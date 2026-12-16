//! Coordinate one Process Priority and Efficiency Mode pass.
//! Selection precedes withdrawal. The shared controller retains both properties and the journal.
pub(crate) mod efficiency_mode;
#[cfg(test)]
mod native_tests;
pub(crate) mod process_priority;
