mod actions;
mod live;
mod menu;
mod presentation;
mod rule_details;

use std::borrow::Cow;

use cpui::{Align, TableColumn, Tone, Ui};
use rust_i18n::t;

use crate::foreground::process_list::list_process_entries;

use super::{
    notifications::Observed,
    table::{table_empty_state, TableRows, TableSortKey},
};

pub(super) use crate::application::process_list_values::{LiveSampler, LiveSnapshot};
#[cfg(test)]
pub(super) use live::grouped_fixture;
pub(super) use live::List as LiveList;

fn search_placeholder(count: Option<usize>) -> Cow<'static, str> {
    match count {
        Some(count) => t!("process_list.search_count_placeholder", count = count),
        None => t!("process_list.search_placeholder"),
    }
}

pub(super) struct Snapshot(Result<Vec<Process>, String>);

struct Process {
    name: String,
    search_name: String,
    pid: u32,
}

impl Process {
    fn new(name: String, pid: u32) -> Self {
        let search_name = name.to_lowercase();
        Self {
            name,
            search_name,
            pid,
        }
    }
}

pub(super) fn sample() -> Snapshot {
    Snapshot(list_process_entries().map(|processes| {
        let mut rows: Vec<_> = processes
            .into_iter()
            .map(|process| Process::new(process.name, process.id))
            .collect();
        rows.sort_unstable_by(|left, right| {
            left.search_name
                .cmp(&right.search_name)
                .then_with(|| left.pid.cmp(&right.pid))
        });
        rows
    }))
}

#[derive(Default)]
pub(super) struct PreviewList {
    snapshot: Option<Snapshot>,
    sample_error: Observed,
    search: String,
    matches: Vec<usize>,
}

impl PreviewList {
    pub(super) fn record(&mut self, snapshot: Snapshot) {
        self.snapshot = Some(snapshot);
        self.update_matches();
    }

    pub(super) fn view(&mut self, ui: &mut Ui<'_>) {
        let count = match &self.snapshot {
            Some(Snapshot(Ok(processes))) => Some(processes.len()),
            _ => None,
        };
        if ui
            .text_input(&mut self.search)
            .placeholder(search_placeholder(count))
            .aria_label(t!("process_list.search_placeholder"))
            .w_fill()
            .clearable()
            .changed()
        {
            self.update_matches();
        }

        self.sample_error.update(
            ui,
            "preview-process-list-sample",
            self.snapshot
                .as_ref()
                .and_then(|Snapshot(result)| result.as_ref().err().map(String::as_str)),
            Tone::Danger,
        );
        let processes = match &self.snapshot {
            None => {
                ui.text(t!("common.loading")).muted();
                return;
            }
            Some(Snapshot(Err(_))) => {
                ui.text(t!("common.unavailable")).muted();
                return;
            }
            Some(Snapshot(Ok(processes))) => processes,
        };

        let name = t!("process_list.process_name");
        let pid = t!("process_list.pid");
        let columns = [
            TableColumn::new(&name).sortable(),
            TableColumn::new(&pid)
                .sortable()
                .w(104.0 * ui.theme().text_scale)
                .align(Align::End),
        ];
        let rows = TableRows::all(self.matches.len()).sorted(ui, |index, column| {
            let process = &processes[self.matches[index]];
            match column {
                0 => TableSortKey::text(&process.search_name),
                1 => TableSortKey::number(process.pid),
                _ => TableSortKey::Empty,
            }
        });
        let mut sort = rows.sort();
        const ROW_HEIGHT: f32 = 36.0;
        ui.stack().w_fill().h_fill().children(|ui| {
            ui.table(&columns, self.matches.len())
                .row_height(ROW_HEIGHT)
                .sort(&mut sort)
                .scrollbar_gutter()
                .h_fill()
                .show(|row, index| {
                    let process = &processes[self.matches[rows.index(index)]];
                    row.text(&process.name).truncate();
                    row.text(process.pid);
                });
            if self.matches.is_empty() {
                table_empty_state(ui, ROW_HEIGHT, t!("process_list.no_filter_matches"));
            }
        });
        rows.remember_sort(ui, sort);
    }

    fn update_matches(&mut self) {
        self.matches.clear();
        let Some(Snapshot(Ok(processes))) = &self.snapshot else {
            return;
        };
        let query = self.search.trim().to_lowercase();
        let pid = query.parse::<u32>().ok();
        self.matches.extend(
            processes
                .iter()
                .enumerate()
                .filter(|(_, process)| {
                    process.search_name.contains(&query) || pid == Some(process.pid)
                })
                .map(|(index, _)| index),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_matches_names_and_pids_after_population_changes() {
        let mut list = PreviewList {
            search: " ÉD ".into(),
            ..Default::default()
        };
        list.record(Snapshot(Ok(vec![
            Process::new("Éditeur.exe".into(), 17),
            Process::new("Terminal.exe".into(), 92),
        ])));
        assert_eq!(list.matches, [0]);

        list.search = "92".into();
        list.update_matches();
        assert_eq!(list.matches, [1]);

        list.record(Snapshot(Ok(vec![Process::new("Terminal.exe".into(), 93)])));
        assert!(list.matches.is_empty());
    }
}
