//! Pass-local catalog evidence. Live access, guard settings and policy decisions stay with callers.

use std::collections::BTreeSet;

use super::CycleObservations;
use crate::{config::builtin_process_name, process_values::ProcessInfo};

#[derive(Default)]
pub(super) struct CatalogFacts {
    rows: Vec<RowFacts>,
}

#[derive(Default)]
struct RowFacts {
    builtin_name: Option<Option<&'static str>>,
    interactive_non_service: Option<bool>,
}

impl CycleObservations {
    fn catalog_row_facts(&mut self, index: usize, process: &ProcessInfo) -> Option<&mut RowFacts> {
        if !self.is_priority_catalog_row(index, process) {
            return None;
        }
        let rows = &mut self.catalog_facts.rows;
        if rows.len() <= index {
            rows.resize_with(index + 1, RowFacts::default);
        }
        Some(&mut rows[index])
    }

    pub(crate) fn catalog_builtin_name(
        &mut self,
        index: usize,
        process: &ProcessInfo,
    ) -> Option<&'static str> {
        let lookup = || builtin_process_name(&process.name);
        match self.catalog_row_facts(index, process) {
            Some(row) => *row.builtin_name.get_or_insert_with(lookup),
            None => lookup(),
        }
    }

    pub(crate) fn catalog_interactive_non_service(
        &mut self,
        index: usize,
        process: &ProcessInfo,
        service_ids: &BTreeSet<u32>,
    ) -> bool {
        let check = || process.is_interactive_non_service(service_ids);
        match self.catalog_row_facts(index, process) {
            Some(row) => *row.interactive_non_service.get_or_insert_with(check),
            None => check(),
        }
    }
}

#[test]
fn catalog_facts_are_lazy_and_require_the_exact_enriched_row() {
    let mut interactive = ProcessInfo::from_entry(43, 0, "WiNLoGoN.ExE".to_owned());
    interactive.session_id = Some(1);
    interactive.is_service_account = Some(false);
    let mut observations = CycleObservations::with_processes(vec![
        ProcessInfo::from_entry(42, 0, "app.exe".to_owned()),
        interactive,
    ]);
    let partial = observations.processes().unwrap();
    assert_eq!(observations.catalog_builtin_name(0, &partial[0]), None);
    let catalog = observations.processes_with_paths().unwrap();
    let services = BTreeSet::new();
    assert!(!observations.catalog_interactive_non_service(0, &catalog[0].clone(), &services));
    assert!(observations.catalog_facts.rows.is_empty());

    assert_eq!(observations.catalog_builtin_name(0, &catalog[0]), None);
    assert_eq!(observations.catalog_facts.rows[0].builtin_name, Some(None));
    assert_eq!(
        observations.catalog_facts.rows[0].interactive_non_service,
        None
    );
    assert!(!observations.catalog_interactive_non_service(0, &catalog[0], &services));
    assert_eq!(
        observations.catalog_builtin_name(1, &catalog[1]),
        Some("winlogon.exe")
    );
    assert!(observations.catalog_interactive_non_service(1, &catalog[1], &services));
    assert_eq!(
        observations.catalog_facts.rows[1].builtin_name,
        Some(Some("winlogon.exe"))
    );
    assert_eq!(
        observations.catalog_facts.rows[1].interactive_non_service,
        Some(true)
    );
    assert_eq!(observations.catalog_facts.rows[0].builtin_name, Some(None));
    assert_eq!(
        observations.catalog_facts.rows[0].interactive_non_service,
        Some(false)
    );
}
