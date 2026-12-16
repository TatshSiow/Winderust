use super::*;

#[derive(Debug, PartialEq, Eq)]
enum Call {
    Open(u32, bool),
    Gpu(u32, bool, bool),
    Read(u32, Column),
}

#[derive(Default)]
struct Reader {
    calls: Vec<Call>,
    unavailable: Option<Column>,
    deny_open: bool,
}

impl Reader {
    fn readings(
        &mut self,
        plan: &PriorityPlan,
        target: impl FnOnce() -> Option<u32>,
    ) -> Vec<(Column, bool)> {
        self.calls.clear();
        let mut values = Vec::new();
        plan.observe(
            self,
            plan.needs_session().then_some(3),
            row(),
            target,
            |c, v| values.push((c, v)),
        );
        values
    }
}

impl PriorityReader for Reader {
    type Target = u32;
    type Properties = u32;
    type Reading = bool;

    fn efficiency(enabled: bool) -> bool {
        enabled
    }

    fn gpu(&mut self, id: &u32, allow: bool, guard: &ProcessGuardSettings) -> Option<bool> {
        self.calls
            .push(Call::Gpu(*id, allow, guard.is_enabled("audiodg.exe")));
        (self.unavailable != Some(Column::GpuPriority)).then_some(true)
    }

    fn open(&mut self, id: &u32, allow: bool) -> Option<u32> {
        self.calls.push(Call::Open(*id, allow));
        (!self.deny_open).then_some(*id)
    }

    fn read(&mut self, properties: &u32, column: Column) -> Option<bool> {
        self.calls.push(Call::Read(*properties, column));
        (self.unavailable != Some(column)).then_some(true)
    }
}

fn plan(columns: &[Column], allow: bool) -> PriorityPlan {
    let mut saved = Settings::default();
    saved.process_list.priority_columns = columns.to_vec();
    saved.general.allow_cross_session_process_control = allow;
    saved
        .advanced
        .process_guard
        .set_enabled("audiodg.exe", false);
    PriorityPlan::from_settings(&saved)
}

fn row() -> Sample {
    Sample {
        session: Some(3),
        creation: Some(7),
        resource_creation: 7,
        efficiency: Some(false),
    }
}

#[test]
fn hidden_and_single_priority_columns_only_read_requested_values() {
    for selected in std::iter::once(None).chain(Column::PRIORITY.map(Some)) {
        let plan = plan(selected.as_slice(), true);
        assert_eq!(plan.enabled(), selected.is_some());
        let mut reader = Reader::default();
        let values = reader.readings(&plan, || {
            assert!(!matches!(selected, None | Some(Column::EfficiencyMode)));
            Some(42)
        });
        let expected = selected.map(|column| (column, column != Column::EfficiencyMode));
        assert_eq!(values, expected.as_slice());
        match selected {
            None | Some(Column::EfficiencyMode) => assert!(reader.calls.is_empty()),
            Some(Column::GpuPriority) => assert_eq!(reader.calls, [Call::Gpu(42, true, false)]),
            Some(column) => {
                assert_eq!(reader.calls, [Call::Open(42, true), Call::Read(42, column)])
            }
        }
    }
}

#[test]
fn all_priority_columns_share_one_open_per_row_and_isolate_failed_reads() {
    let columns = [
        Column::ProcessPriority,
        Column::ThreadPriority,
        Column::IoPriority,
        Column::GpuPriority,
        Column::MemoryPriority,
        Column::DynamicPriorityBoost,
        Column::EfficiencyMode,
    ];
    let plan = plan(&columns, false);
    assert!(plan.needs_session());
    let mut reader = Reader::default();
    for (id, failed) in [
        (1, None),
        (2, Some(Column::IoPriority)),
        (3, Some(Column::GpuPriority)),
    ] {
        reader.unavailable = failed;
        let values = reader.readings(&plan, || Some(id));
        assert_eq!(values.len(), columns.len() - usize::from(failed.is_some()));
        for column in columns {
            assert_eq!(
                values.contains(&(column, column != Column::EfficiencyMode)),
                failed != Some(column)
            );
        }
        assert_eq!(
            reader.calls,
            [
                Call::Gpu(id, false, false),
                Call::Open(id, false),
                Call::Read(id, Column::ProcessPriority),
                Call::Read(id, Column::ThreadPriority),
                Call::Read(id, Column::IoPriority),
                Call::Read(id, Column::MemoryPriority),
                Call::Read(id, Column::DynamicPriorityBoost),
            ]
        );
    }
    reader.unavailable = None;
    reader.deny_open = true;
    let values = reader.readings(&plan, || Some(4));
    assert_eq!(
        reader.calls,
        [Call::Gpu(4, false, false), Call::Open(4, false)]
    );
    assert_eq!(
        values,
        [(Column::EfficiencyMode, false), (Column::GpuPriority, true)]
    );
    assert_eq!(
        reader.readings(&plan, || None),
        [(Column::EfficiencyMode, false)]
    );
    assert!(reader.calls.is_empty());
}

#[test]
fn priority_columns_skip_unknown_or_denied_sessions_and_reused_pids() {
    for (allow, session, observed, creation) in [
        (false, None, None, Some(7)),
        (false, None, Some(3), Some(7)),
        (false, Some(3), None, Some(7)),
        (false, Some(3), Some(4), Some(7)),
        (true, None, None, None),
        (true, None, None, Some(8)),
    ] {
        let mut reader = Reader::default();
        plan(&Column::PRIORITY, allow).observe(
            &mut reader,
            session,
            Sample {
                session: observed,
                creation,
                ..row()
            },
            || panic!("ineligible target"),
            |_, _| panic!("ineligible reading"),
        );
        assert!(reader.calls.is_empty());
    }
}
