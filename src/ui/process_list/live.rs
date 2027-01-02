use std::{
    borrow::Cow,
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fmt::Write,
};

use cpui::{
    Align, Color, IconName, Key, Response, Shortcut, Sizing, Sort, SortDirection, TableColumn,
    Theme, Tone, Ui,
};
use rust_i18n::t;

use crate::{
    application::{
        process_list_values::{
            commands::{suspended, Commands},
            compare_process_names, format_cpu_time, format_mebibytes, format_memory_usage,
            live_action_available, percentage_sort_key, protected, LiveSnapshot, PriorityState,
            Snapshot,
        },
        SettingsEditor,
    },
    config::{
        ProcessGuardSettings, ProcessListColumn as Column, ProcessListSettings,
        ProcessListStatus as Status,
    },
    memory_units::MEBIBYTE,
    process_values::{executable_grouping_key, GpuMemorySample, ProcessInfo},
    ui::{
        notifications::{self, Observed},
        table::{table_empty_state, table_fill_width, ExecutableIcons, RULE_ICON_SIZE},
        widgets::{
            reveal_progress, setting_row, settings_section, table_settings_bulk_heading,
            table_settings_choices, table_settings_dialog, table_settings_grid,
            table_settings_select_width, uses_contrast_palette, BulkSelection,
        },
    },
};

use super::{actions, menu, search_placeholder};

#[cfg(test)]
use crate::{
    application::process_list_values::{commands::TestSession, Population},
    process_values::ProcessResourceSample,
};
#[cfg(test)]
use std::sync::Arc;
#[cfg(test)]
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

const ROW_HEIGHT: f32 = 36.0;
const NAME_GAP: f32 = 6.0;
const SETTINGS_DIALOG: &str = "cpui-process-list-settings";
const CONTEXT_MENU_REVEAL: &str = "process-context-menu";

impl Status {
    const ALL: [Self; 6] = [
        Self::Active,
        Self::EfficiencyMode,
        Self::Suspended,
        Self::SystemProtected,
        Self::AccessDenied,
        Self::Unavailable,
    ];

    fn label_key(self) -> &'static str {
        match self {
            Self::AccessDenied => "process_list.status_access_denied",
            Self::Active => "process_list.status_active",
            Self::EfficiencyMode => "process_list.status_efficiency_mode",
            Self::Suspended => "process_list.status_suspended",
            Self::SystemProtected => "process_list.status_system_protected",
            Self::Unavailable => "process_list.status_unavailable",
        }
    }
}

impl Column {
    const COUNT: usize = Self::STANDARD.len() + Self::PRIORITY.len();
    const STANDARD: [Self; 11] = [
        Self::Name,
        Self::Pid,
        Self::Status,
        Self::Cpu,
        Self::CpuTime,
        Self::Gpu,
        Self::WorkingSet,
        Self::PrivateCommit,
        Self::DedicatedGpuMemory,
        Self::SharedGpuMemory,
        Self::User,
    ];

    fn label(self) -> String {
        t!(match self {
            Self::Name => "process_list.process_name",
            Self::Pid => "process_list.pid",
            Self::Status => "process_list.status",
            Self::Cpu => "process_list.cpu_usage",
            Self::CpuTime => "process_list.cpu_time",
            Self::Gpu => "process_list.gpu_usage",
            Self::WorkingSet => "process_list.working_set",
            Self::PrivateCommit => "process_list.private_commit",
            Self::DedicatedGpuMemory => "process_list.dedicated_gpu_memory",
            Self::SharedGpuMemory => "process_list.shared_gpu_memory",
            Self::User => "process_list.user",
            Self::ProcessPriority => "nav.process_priority",
            Self::ThreadPriority => "nav.thread_priority",
            Self::IoPriority => "nav.io_priority",
            Self::GpuPriority => "nav.gpu_priority",
            Self::MemoryPriority => "nav.memory_priority",
            Self::DynamicPriorityBoost => "nav.dynamic_priority_boost",
            Self::EfficiencyMode => "nav.efficiency_mode",
        })
        .into_owned()
    }

    fn descriptor(self, label: &str, name_width: Sizing) -> TableColumn<'_> {
        let column = TableColumn::new(label).sortable().resizable();
        match self {
            Self::Name => column.w(name_width),
            Self::Status | Self::User => column.w(self.default_width()),
            _ if Self::PRIORITY.contains(&self) => column.w(self.default_width()),
            _ => column.w(self.default_width()).align(Align::End),
        }
    }

    fn default_width(self) -> f32 {
        match self {
            Self::Name => 220.0,
            Self::Pid | Self::Cpu | Self::Gpu => 78.0,
            Self::CpuTime | Self::WorkingSet | Self::PrivateCommit => 110.0,
            Self::DedicatedGpuMemory | Self::SharedGpuMemory => 142.0,
            Self::DynamicPriorityBoost => 190.0,
            _ => 145.0,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
enum RowKey {
    Group(OsString),
    Process(u32, Option<u64>),
}

struct Row {
    key: RowKey,
    members: RowMembers,
    nested: bool,
}

enum RowMembers {
    One([usize; 1]),
    Group(Vec<usize>),
}

impl RowMembers {
    fn push(&mut self, index: usize) {
        match self {
            Self::One([first]) => *self = Self::Group(vec![*first, index]),
            Self::Group(indices) => indices.push(index),
        }
    }

    fn as_slice(&self) -> &[usize] {
        match self {
            Self::One(index) => index,
            Self::Group(indices) => indices,
        }
    }
}

struct Context {
    menu: menu::Menu,
    selection: actions::Selection,
    readback: actions::Readback,
}

impl Context {
    fn new(anchor: (f32, f32), ui: &Ui<'_>, selection: actions::Selection, keyboard: bool) -> Self {
        Self {
            menu: menu::Menu::new(anchor, ui.pointer(), keyboard),
            selection,
            readback: actions::Readback::default(),
        }
    }
}

enum RowAction {
    ShowMenu,
    Details,
    ExpandGroup,
    Stop,
}

#[derive(Default)]
struct RowProjection {
    rows: Vec<Row>,
    sort: Option<(Column, SortDirection)>,
    search: String,
    grouped: bool,
    hidden_statuses: Vec<Status>,
    suspended: Vec<(u32, u64)>,
    user_locale: Option<String>,
}

pub(in crate::ui) struct List {
    snapshot: Option<LiveSnapshot>,
    icons: ExecutableIcons,
    sample_error: Observed,
    projection: RowProjection,
    search: String,
    preferences: ProcessListSettings,
    guard: ProcessGuardSettings,
    column_widths: [f32; Column::COUNT],
    scroll: (f32, f32),
    restore_scroll: bool,
    sort: Option<(Column, SortDirection)>,
    expanded: BTreeSet<OsString>,
    selected: Option<RowKey>,
    context: Option<Context>,
    context_requested: bool,
    actions: actions::Panel,
}

impl Default for List {
    fn default() -> Self {
        Self {
            snapshot: None,
            icons: ExecutableIcons::default(),
            sample_error: Observed::default(),
            projection: RowProjection::default(),
            search: String::new(),
            preferences: ProcessListSettings::default(),
            guard: ProcessGuardSettings::default(),
            column_widths: [-1.0; Column::COUNT],
            scroll: (0.0, 0.0),
            restore_scroll: false,
            sort: Some((Column::Name, SortDirection::Ascending)),
            expanded: BTreeSet::new(),
            selected: None,
            context: None,
            context_requested: false,
            actions: actions::Panel::default(),
        }
    }
}

impl List {
    pub(in crate::ui) fn record(&mut self, snapshot: LiveSnapshot) {
        if let Ok(snapshot) = &snapshot {
            self.icons.retain_paths(
                snapshot
                    .population
                    .processes
                    .iter()
                    .filter_map(|process| process.image_path.as_deref()),
            );
        }
        self.snapshot = Some(snapshot);
        self.projection = RowProjection::default();
    }

    pub(in crate::ui) fn record_initial_gpu_memory(
        &mut self,
        memory: BTreeMap<u32, GpuMemorySample>,
    ) {
        let by_gpu_memory = matches!(
            self.effective_sort().0,
            Column::DedicatedGpuMemory | Column::SharedGpuMemory
        );
        if let Some(Ok(snapshot)) = &mut self.snapshot {
            snapshot.population.gpu_memory = memory;
            if by_gpu_memory {
                self.projection.sort = None;
            }
        }
    }

    pub(in crate::ui) fn clear_snapshot(&mut self, on_dashboard: bool) {
        self.restore_scroll = on_dashboard;
        self.snapshot = None;
        self.icons = ExecutableIcons::default();
        self.projection = RowProjection::default();
    }

    pub(in crate::ui) fn poll_action(&mut self, ui: &mut Ui<'_>) {
        self.actions.poll_action(ui);
    }

    pub(in crate::ui) fn overlay_open(&self, ui: &Ui<'_>) -> bool {
        self.context.is_some() || ui.is_dialog_open(SETTINGS_DIALOG) || actions::overlay_open(ui)
    }

    pub(in crate::ui) fn request_context_menu(&mut self) {
        self.context_requested = true;
    }

    pub(in crate::ui) fn view(
        &mut self,
        ui: &mut Ui<'_>,
        commands: Commands<'_>,
        status: &[(u32, u64)],
        settings: &mut SettingsEditor,
    ) -> Option<String> {
        let context_requested = std::mem::take(&mut self.context_requested);
        self.icons.poll(ui.scale_factor(), RULE_ICON_SIZE);
        let saved = &settings.global().process_list;
        if &self.preferences != saved {
            self.preferences.clone_from(saved);
        }
        self.tools(ui, settings, commands);
        let guard = &settings.persisted().advanced.process_guard;
        if &self.guard != guard {
            self.guard.clone_from(guard);
            self.projection.sort = None;
        }
        if let Some(Ok(snapshot)) = &mut self.snapshot {
            if snapshot.discard_stale_priorities(settings.priority_request()) {
                self.projection.sort = None;
            }
        }
        self.refresh_rows(status);
        if let Some(snapshot) = &self.snapshot {
            self.sample_error.update(
                ui,
                "live-process-list-sample",
                snapshot.as_ref().err().map(String::as_str),
                Tone::Danger,
            );
        }
        let snapshot = match &self.snapshot {
            Some(Ok(snapshot)) => snapshot,
            Some(Err(_)) => {
                self.context = None;
                ui.text(t!("common.unavailable")).muted();
                return None;
            }
            None => {
                ui.text(t!("common.loading")).muted();
                return None;
            }
        };
        let processes = &snapshot.population.processes;
        let rows = &self.projection.rows;
        let mut selected = self
            .selected
            .as_ref()
            .and_then(|key| rows.iter().position(|row| &row.key == key));
        let selection = |index: usize| {
            let row = &rows[index];
            actions::Selection::new(row.processes(snapshot).cloned().collect(), row.nested)
        };
        // Keep the selected priority readings next to Name, PID and Status.
        let (identity, metrics) = Column::STANDARD.split_at(3);
        let columns: Vec<_> = identity
            .iter()
            .chain(&Column::PRIORITY)
            .chain(metrics)
            .copied()
            .filter(|&column| self.preferences.shows_column(column))
            .collect();
        let labels: Vec<_> = columns.iter().map(|column| column.label()).collect();
        let mut widths: Vec<_> = columns
            .iter()
            .map(|&column| self.column_widths[column as usize])
            .collect();
        // CPUI's table adds 12px between columns and 26px around the row.
        let table_width = columns
            .iter()
            .zip(&widths)
            .map(|(&column, &width)| {
                if width > 0.0 {
                    width
                } else {
                    column.default_width()
                }
            })
            .sum::<f32>()
            + 12.0 * columns.len().saturating_sub(1) as f32
            + 26.0;
        let mut sort = self.sort.and_then(|(column, direction)| {
            Some(Sort {
                column: columns.iter().position(|&value| value == column)?,
                direction,
            })
        });
        let mut expand = None;
        if rows.is_empty() {
            self.context = None;
        }
        let table_interactive = !self.overlay_open(ui);
        ui.stack().w_fill().h_fill().children(|ui| {
            let name_width = table_fill_width(ui, table_width, Column::Name.default_width());
            let headings: Vec<_> = columns
                .iter()
                .zip(&labels)
                .map(|(&column, label)| column.descriptor(label, name_width))
                .collect();
            let previous_selection = selected;
            let mut selected_icon = None;
            let mut child_secondary = None;
            let mut child_activated = None;
            let mut note_child_click = |response: Response, index: usize| {
                if response.secondary_clicked() {
                    child_secondary = Some(index);
                }
                if response.double_clicked() {
                    child_activated = Some(index);
                }
            };
            let icons = &mut self.icons;
            let result = ui
                .table(&headings, rows.len())
                .row_height(ROW_HEIGHT)
                .h_fill()
                .selected(&mut selected)
                .sort(&mut sort)
                .column_widths(&mut widths)
                .scrollbar_gutter()
                .show(|ui_row, index| {
                    let row = &rows[index];
                    for &column in &columns {
                        if column == Column::Name {
                            ui_row.cell(|ui| {
                                let indent = if matches!(row.key, RowKey::Group(_)) {
                                    0.0
                                } else {
                                    ui.theme().control_height_sm
                                        + NAME_GAP
                                        + if row.nested { 22.0 } else { 0.0 }
                                };
                                ui.row()
                                    .items_center()
                                    .gap(NAME_GAP)
                                    .pl(indent)
                                    .children(|ui| {
                                        if let RowKey::Group(key) = &row.key {
                                            let opened = self.expanded.contains(key);
                                            let label = t!(if opened {
                                                "process_list.collapse_group"
                                            } else {
                                                "process_list.expand_group"
                                            });
                                            let icon = if opened {
                                                IconName::ChevronDown
                                            } else {
                                                IconName::ChevronRight
                                            };
                                            let trigger = ui
                                                .button(&label)
                                                .small()
                                                .icon(icon)
                                                .icon_only()
                                                .ghost()
                                                .aria_label(&label)
                                                .tooltip(&label)
                                                .response();
                                            if trigger.clicked() {
                                                expand = Some(key.clone());
                                            }
                                            note_child_click(trigger, index);
                                        }
                                        let process = &processes[row.members()[0]];
                                        let px = RULE_ICON_SIZE;
                                        let icon = if let Some(icon) = process
                                            .image_path
                                            .as_deref()
                                            .and_then(|path| icons.get(path))
                                        {
                                            ui.image(icon).size(px, px).response()
                                        } else {
                                            ui.icon(IconName::FloatingWindow).size(px).response()
                                        };
                                        note_child_click(icon, index);
                                        if previous_selection == Some(index) {
                                            selected_icon = Some(icon);
                                        }
                                        let members = row.members().len();
                                        let name = if members > 1 {
                                            format!("{} ({members})", process.name)
                                        } else {
                                            process.name.clone()
                                        };
                                        ui.text(&name).truncate().tooltip(&name);
                                    });
                            });
                        } else if column == Column::Status {
                            let key = row.status(snapshot, status, &self.guard);
                            let icon = ui_row.cell(|ui| status_cell(ui, key));
                            note_child_click(icon, index);
                        } else {
                            ui_row
                                .text(row.text(
                                    column,
                                    snapshot,
                                    self.preferences.memory_percentage,
                                ))
                                .truncate();
                        }
                    }
                });
            if rows.is_empty() {
                table_empty_state(ui, ROW_HEIGHT, t!("process_list.no_filter_matches"));
            }
            let table = result.response();
            // CPUI drops both scroll offsets when the loading frame omits the table.
            // Restore them once on fresh rows. CPUI still owns focus and clamps the offsets.
            if std::mem::take(&mut self.restore_scroll) {
                let (x, y) = self.scroll;
                if x != 0.0 {
                    ui.set_scroll_offset_x(&table, x);
                }
                if y != 0.0 {
                    ui.set_scroll_offset(&table, y);
                }
            } else {
                self.scroll = (ui.scroll_offset_x(&table), ui.scroll_offset(&table));
            }
            if table_interactive {
                // Buttons and icons own their clicks instead of forwarding them to the row.
                let right_clicked = if table.secondary_clicked() {
                    result.hovered()
                } else {
                    child_secondary
                };
                let activated = result.activated().or(child_activated);
                if let Some((index, anchor)) = right_clicked.zip(ui.pointer()) {
                    selected = Some(index);
                    self.context = selection(index)
                        .map(|selection| Context::new(anchor, ui, selection, false));
                } else if let Some(index) = selected.or(activated) {
                    let row_action = if table.focused()
                        && (context_requested
                            || ui.shortcut_pressed(Shortcut::new(Key::F10).shift()))
                    {
                        Some(RowAction::ShowMenu)
                    } else if ui.key_pressed_on(&table, Key::Enter) && result.activated().is_some()
                    {
                        Some(RowAction::Details)
                    } else if ui.key_pressed_on(&table, Key::Space) {
                        Some(RowAction::ExpandGroup)
                    } else if ui.key_pressed_on(&table, Key::Delete) {
                        Some(RowAction::Stop)
                    } else {
                        None
                    };
                    if let Some(action) = row_action {
                        let icon = selected_icon.filter(|_| previous_selection == selected);
                        let visible = icon.map(|icon| icon.rect()).filter(|rect| {
                            let body = table.rect();
                            rect.w > 0.0
                                && rect.x >= body.x
                                && rect.right() <= body.right()
                                && rect.y >= body.y + ROW_HEIGHT
                                && rect.bottom() <= body.bottom()
                        });
                        if let Some(rect) = visible {
                            match action {
                                RowAction::ShowMenu => {
                                    self.context = selection(index).map(|selection| {
                                        Context::new((rect.x, rect.bottom()), ui, selection, true)
                                    });
                                }
                                RowAction::Details | RowAction::Stop => {
                                    if let Some(selection) = selection(index) {
                                        let action = match action {
                                            RowAction::Details => actions::Action::Details,
                                            _ => actions::Action::Stop(false),
                                        };
                                        self.actions.apply(
                                            ui,
                                            commands,
                                            selection,
                                            action,
                                            &self.guard,
                                        );
                                    }
                                }
                                RowAction::ExpandGroup => {
                                    if let RowKey::Group(key) = &rows[index].key {
                                        expand = Some(key.clone());
                                    }
                                }
                            }
                        } else {
                            ui.set_scroll_offset_x(&table, 0);
                            ui.scroll_to_row(&table, index);
                        }
                    } else if let Some(index) = activated {
                        selected = Some(index);
                        ui.focus(&table);
                        if let RowKey::Group(key) = &rows[index].key {
                            expand = Some(key.clone());
                        } else if let Some(selection) = selection(index) {
                            self.actions.apply(
                                ui,
                                commands,
                                selection,
                                actions::Action::Details,
                                &self.guard,
                            );
                        }
                    }
                }
            }
            let menu_opacity = reveal_progress(ui, CONTEXT_MENU_REVEAL, self.context.is_some());
            if let Some(mut context) = self.context.take() {
                let items =
                    self.actions
                        .menu_items(&mut context.selection, status, processes, &self.guard);
                if context.menu.needs_readback() {
                    context.readback.update(ui, &context.selection, settings);
                }
                match context.menu.view(
                    ui,
                    &items,
                    settings.global().advanced.expose_all_priority_values,
                    &context.readback.current,
                    menu_opacity,
                ) {
                    menu::Outcome::Open => self.context = Some(context),
                    menu::Outcome::Dismiss => ui.focus(&table),
                    menu::Outcome::Run(action) => {
                        ui.focus(&table);
                        self.actions
                            .apply(ui, commands, context.selection, action, &self.guard);
                    }
                }
                if self.context.is_none() {
                    reveal_progress(ui, CONTEXT_MENU_REVEAL, false);
                }
            }
            for (&column, width) in columns.iter().zip(widths) {
                self.column_widths[column as usize] = width;
            }
        });
        self.selected = selected.map(|index| rows[index].key.clone());
        if let Some(expand) = expand {
            if !self.expanded.remove(&expand) {
                self.expanded.insert(expand);
            }
            self.projection.sort = None;
            ui.request_repaint();
        }
        let sort = sort.map(|sort| (columns[sort.column], sort.direction));
        if self.sort != sort {
            self.sort = sort;
            ui.request_repaint();
        }
        let launch_path =
            self.actions
                .view(ui, commands, status, settings, processes, &mut self.icons);
        self.icons.start_queued(ui);
        launch_path
    }

    fn tools(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor, commands: Commands<'_>) {
        let count = match &self.snapshot {
            Some(Ok(snapshot)) => Some(snapshot.population.processes.len()),
            _ => None,
        };
        let label = t!("process_list.settings");
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            if ui
                .text_input(&mut self.search)
                .aria_label(t!("process_list.search_placeholder"))
                .placeholder(search_placeholder(count))
                .w(280)
                .clearable()
                .response()
                .changed()
            {
                self.scroll = (0.0, 0.0);
            }
            ui.spacer();
            if ui.button(&label).icon(IconName::Settings).clicked() {
                ui.open_dialog(SETTINGS_DIALOG);
            }
        });
        self.settings_dialog(ui, &label);
        if self.preferences != settings.global().process_list {
            if let Err(error) = commands.set_preferences(settings, self.preferences.clone()) {
                notifications::error(ui, error);
                self.preferences.clone_from(&settings.global().process_list);
            }
        }
    }

    fn settings_dialog(&mut self, ui: &mut Ui<'_>, title: &str) {
        table_settings_dialog(ui, SETTINGS_DIALOG, title, |ui| {
            settings_section(ui, &t!("process_list.display_options"), |ui| {
                ui.checkbox(
                    &mut self.preferences.grouped,
                    t!("process_list.group_by_app"),
                );
                let label = t!("process_list.working_set_units");
                setting_row(ui, &label, None, |ui| {
                    let width = table_settings_select_width(ui);
                    ui.select(
                        &mut self.preferences.memory_percentage,
                        &[(false, "MiB"), (true, "%")],
                    )
                    .aria_label(&label)
                    .w(width);
                });
            });
            ui.separator();
            ui.column().w_fill().gap(8).children(|ui| {
                visibility_heading(
                    ui,
                    &t!("process_list.columns"),
                    &mut self.preferences.hidden_columns,
                    &Column::STANDARD[1..],
                );
                let groups = [
                    (
                        t!("process_list.columns_process_and_cpu"),
                        [
                            Column::Pid,
                            Column::Status,
                            Column::User,
                            Column::Cpu,
                            Column::CpuTime,
                        ],
                    ),
                    (
                        t!("process_list.columns_memory_and_gpu"),
                        [
                            Column::WorkingSet,
                            Column::PrivateCommit,
                            Column::Gpu,
                            Column::DedicatedGpuMemory,
                            Column::SharedGpuMemory,
                        ],
                    ),
                ];
                table_settings_grid(ui).children(|ui| {
                    for (heading, columns) in groups {
                        ui.column().gap(4).children(|ui| {
                            ui.text(heading).text_sm().font_medium();
                            for column in columns {
                                visibility_checkbox(
                                    ui,
                                    &mut self.preferences.hidden_columns,
                                    column,
                                    &column.label(),
                                );
                            }
                        });
                    }
                });
            });
            ui.separator();
            table_settings_choices(
                ui,
                &t!("nav.priority_control"),
                &mut self.preferences.priority_columns,
                &Column::PRIORITY,
                Column::label,
            );
            ui.separator();
            ui.column().w_fill().gap(8).children(|ui| {
                visibility_heading(
                    ui,
                    &t!("process_list.visible_statuses"),
                    &mut self.preferences.hidden_statuses,
                    &Status::ALL,
                );
                table_settings_grid(ui).children(|ui| {
                    for status in Status::ALL {
                        visibility_checkbox(
                            ui,
                            &mut self.preferences.hidden_statuses,
                            status,
                            &t!(status.label_key()),
                        );
                    }
                });
            });
        });
    }

    fn effective_sort(&self) -> (Column, SortDirection) {
        self.sort
            .filter(|&(column, _)| self.preferences.shows_column(column))
            .unwrap_or((Column::Name, SortDirection::Ascending))
    }

    fn filter_activity(&self) -> bool {
        self.preferences.hidden_statuses.iter().any(|status| {
            matches!(
                status,
                Status::Active | Status::Suspended | Status::EfficiencyMode
            )
        })
    }

    fn refresh_rows(&mut self, status: &[(u32, u64)]) {
        let Some(Ok(snapshot)) = &self.snapshot else {
            return;
        };
        let sort = self.effective_sort();
        let suspended = if sort.0 == Column::Status || self.filter_activity() {
            status
        } else {
            &[]
        };
        let locale = (sort.0 == Column::User).then(rust_i18n::locale);
        let locale = locale.as_deref();
        if self.projection.sort == Some(sort)
            && self.projection.search == self.search
            && self.projection.grouped == self.preferences.grouped
            && self.projection.hidden_statuses == self.preferences.hidden_statuses
            && self.projection.suspended == suspended
            && self.projection.user_locale.as_deref() == locale
        {
            return;
        }
        self.projection = RowProjection {
            rows: self.rows(snapshot, status),
            sort: Some(sort),
            search: self.search.clone(),
            grouped: self.preferences.grouped,
            hidden_statuses: self.preferences.hidden_statuses.clone(),
            suspended: suspended.to_vec(),
            user_locale: locale.map(str::to_owned),
        };
    }

    fn rows(&self, snapshot: &Snapshot, status: &[(u32, u64)]) -> Vec<Row> {
        let processes = &snapshot.population.processes;
        let query = self.search.trim().to_lowercase();
        let hidden = &self.preferences.hidden_statuses;
        let filter_activity = self.filter_activity();
        let mut search_text = String::new();
        let mut groups = BTreeMap::<Cow<'_, OsStr>, RowMembers>::new();
        let mut rows = Vec::new();
        for (index, process) in processes.iter().enumerate() {
            if !query.is_empty() {
                search_text.clear();
                write!(
                    search_text,
                    "{} {} {} {}",
                    process.name,
                    process.id,
                    process
                        .image_path
                        .as_ref()
                        .map(|path| path.to_string_lossy())
                        .unwrap_or_default(),
                    process.user_name.as_deref().unwrap_or_default(),
                )
                .expect("formatting into a String is infallible");
                let matches = if search_text.is_ascii() {
                    search_text.make_ascii_lowercase();
                    search_text.contains(&query)
                } else {
                    search_text.to_lowercase().contains(&query)
                };
                if !matches {
                    continue;
                }
            }
            let row = Row::process(index, process);
            if !hidden.is_empty()
                && row
                    .access_status(snapshot, &self.guard)
                    .or_else(|| filter_activity.then(|| row.activity_status(snapshot, status)))
                    .is_some_and(|status| hidden.contains(&status))
            {
                continue;
            }
            match process
                .image_path
                .as_deref()
                .filter(|_| self.preferences.grouped)
            {
                Some(path) => {
                    groups
                        .entry(executable_grouping_key(path))
                        .and_modify(|members| members.push(index))
                        .or_insert(RowMembers::One([index]));
                }
                None => rows.push(row),
            }
        }
        rows.reserve(groups.len());
        for (key, members) in groups {
            if let [index] = members.as_slice() {
                rows.push(Row::process(*index, &processes[*index]));
            } else {
                rows.push(Row {
                    key: RowKey::Group(key.into_owned()),
                    members,
                    nested: false,
                });
            }
        }
        let (column, direction) = self.effective_sort();
        let descending = direction == SortDirection::Descending;
        self.sort_rows(&mut rows, column, snapshot, status, descending);
        if self.expanded.is_empty() {
            return rows;
        }
        let sort_children = Column::PRIORITY.contains(&column)
            || matches!(
                column,
                Column::Gpu | Column::DedicatedGpuMemory | Column::SharedGpuMemory
            );
        let mut expanded = Vec::with_capacity(rows.len());
        for row in rows {
            let open = matches!(&row.key, RowKey::Group(key) if self.expanded.contains(key));
            let parent = expanded.len();
            expanded.push(row);
            if open {
                let start = expanded.len();
                for index in 0..expanded[parent].members().len() {
                    let child = expanded[parent].members()[index];
                    expanded.push(Row {
                        nested: true,
                        ..Row::process(child, &processes[child])
                    });
                }
                if sort_children {
                    self.sort_rows(&mut expanded[start..], column, snapshot, status, descending);
                }
            }
        }
        expanded
    }

    fn sort_rows(
        &self,
        rows: &mut [Row],
        column: Column,
        snapshot: &Snapshot,
        status: &[(u32, u64)],
        descending: bool,
    ) {
        let first = |row: &Row| &snapshot.population.processes[row.members()[0]];
        let pid = |row: &Row| first(row).id;
        match column {
            Column::Name | Column::Pid => rows.sort_by(|left, right| {
                let order = if column == Column::Name {
                    compare_process_names(&first(left).name, &first(right).name)
                } else {
                    pid(left).cmp(&pid(right))
                };
                (if descending { order.reverse() } else { order })
                    .then_with(|| pid(left).cmp(&pid(right)))
            }),
            Column::Status => sort_rows_by_key(
                rows,
                descending,
                |row| Some(row.status(snapshot, status, &self.guard)),
                pid,
            ),
            Column::User => sort_rows_by_key(rows, descending, |row| Some(row.user(snapshot)), pid),
            Column::Cpu | Column::Gpu => sort_rows_by_key(
                rows,
                descending,
                |row| row.percent(column, snapshot).map(percentage_sort_key),
                pid,
            ),
            Column::CpuTime
            | Column::WorkingSet
            | Column::PrivateCommit
            | Column::DedicatedGpuMemory
            | Column::SharedGpuMemory => {
                sort_rows_by_key(rows, descending, |row| row.quantity(column, snapshot), pid);
            }
            _ => sort_rows_by_key(
                rows,
                descending,
                |row| row.priority(column, snapshot).map(PriorityState::sort_key),
                pid,
            ),
        }
    }
}

fn visibility_heading<T: Copy + PartialEq>(
    ui: &mut Ui<'_>,
    heading: &str,
    hidden: &mut Vec<T>,
    options: &[T],
) {
    let selected = options
        .iter()
        .filter(|option| !hidden.contains(option))
        .count();
    match table_settings_bulk_heading(ui, heading, selected, options.len()) {
        Some(BulkSelection::All) => hidden.clear(),
        Some(BulkSelection::None) => *hidden = options.to_vec(),
        None => {}
    }
}

fn visibility_checkbox<T: Copy + PartialEq>(
    ui: &mut Ui<'_>,
    hidden: &mut Vec<T>,
    value: T,
    label: &str,
) {
    let mut shown = !hidden.contains(&value);
    if ui.checkbox(&mut shown, label).changed() {
        if shown {
            hidden.retain(|&item| item != value);
        } else {
            hidden.push(value);
        }
    }
}

fn sort_rows_by_key<K: Ord>(
    rows: &mut [Row],
    descending: bool,
    key: impl Fn(&Row) -> Option<K>,
    pid: impl Fn(&Row) -> u32,
) {
    fn sort<T: Ord>(rows: &mut [Row], key: impl Fn(&Row) -> T) {
        // Two expanded children need one comparison and no allocation for keys.
        if rows.len() <= 2 {
            rows.sort_by_key(key);
        } else {
            rows.sort_by_cached_key(key);
        }
    }

    // Missing measurements sort last in either direction. PID ties always ascend.
    if descending {
        sort(rows, |row| (Reverse(key(row)), pid(row)));
    } else {
        sort(rows, |row| {
            let value = key(row);
            (value.is_none(), value, pid(row))
        });
    }
}

impl Row {
    fn process(index: usize, process: &ProcessInfo) -> Self {
        Self {
            key: RowKey::Process(process.id, process.creation_time),
            members: RowMembers::One([index]),
            nested: false,
        }
    }

    fn members(&self) -> &[usize] {
        self.members.as_slice()
    }

    fn processes<'a>(&'a self, snapshot: &'a Snapshot) -> impl Iterator<Item = &'a ProcessInfo> {
        self.members()
            .iter()
            .map(|&index| &snapshot.population.processes[index])
    }

    fn status(
        &self,
        snapshot: &Snapshot,
        status: &[(u32, u64)],
        guard: &ProcessGuardSettings,
    ) -> Status {
        self.access_status(snapshot, guard)
            .unwrap_or_else(|| self.activity_status(snapshot, status))
    }

    fn access_status(&self, snapshot: &Snapshot, guard: &ProcessGuardSettings) -> Option<Status> {
        if self.processes(snapshot).all(|p| protected(p, guard)) {
            Some(Status::SystemProtected)
        } else if self.processes(snapshot).all(|p| !p.can_set_information) {
            Some(Status::AccessDenied)
        } else if self
            .processes(snapshot)
            .all(|p| !live_action_available(p, guard))
        {
            Some(Status::Unavailable)
        } else {
            None
        }
    }

    fn activity_status(&self, snapshot: &Snapshot, status: &[(u32, u64)]) -> Status {
        if self.processes(snapshot).any(|p| suspended(p, status)) {
            Status::Suspended
        } else if self.processes(snapshot).any(|p| {
            snapshot
                .population
                .samples
                .get(&p.id)
                .is_some_and(|s| s.efficiency_mode == Some(true))
        }) {
            Status::EfficiencyMode
        } else {
            Status::Active
        }
    }

    fn percent(&self, column: Column, snapshot: &Snapshot) -> Option<f32> {
        match column {
            Column::Cpu => self
                .processes(snapshot)
                .map(|p| snapshot.cpu.get(&p.id).copied())
                .sum(),
            Column::Gpu => {
                let [index] = self.members() else {
                    return None;
                };
                snapshot
                    .population
                    .gpu_usage
                    .get(&snapshot.population.processes[*index].id)
                    .copied()
            }
            _ => unreachable!("only CPU and GPU usage have a percentage"),
        }
    }

    fn quantity(&self, column: Column, snapshot: &Snapshot) -> Option<u64> {
        if matches!(column, Column::DedicatedGpuMemory | Column::SharedGpuMemory) {
            let [index] = self.members() else {
                return None;
            };
            let sample = snapshot
                .population
                .gpu_memory
                .get(&snapshot.population.processes[*index].id)?;
            return if column == Column::DedicatedGpuMemory {
                sample.dedicated_bytes
            } else {
                sample.shared_bytes
            };
        }
        self.processes(snapshot).try_fold(0_u64, |total, process| {
            let sample = snapshot.population.samples.get(&process.id)?;
            let value = match column {
                Column::CpuTime => Some(sample.cpu.cpu_time_100ns),
                Column::WorkingSet => sample.working_set_bytes,
                Column::PrivateCommit => sample.private_commit_bytes,
                _ => unreachable!("only memory and time columns have a quantity"),
            }?;
            total.checked_add(value)
        })
    }

    fn priority(&self, column: Column, snapshot: &Snapshot) -> Option<PriorityState> {
        let mut values = self
            .processes(snapshot)
            .map(|p| snapshot.priority(p.id, column));
        let mut state = values.next()??;
        for value in values {
            if value? != state {
                state = PriorityState::Mixed;
            }
        }
        Some(state)
    }

    fn user(&self, snapshot: &Snapshot) -> String {
        let first = &snapshot.population.processes[self.members()[0]];
        if self
            .processes(snapshot)
            .any(|p| p.user_name != first.user_name || p.session_id != first.session_id)
        {
            return t!("process_list.mixed_accounts_or_sessions").into_owned();
        }
        let unavailable = t!("process_list.user_unavailable");
        let user = first.user_name.as_deref().unwrap_or(&unavailable);
        match first.session_id {
            Some(session) => format!("{user} / S{session}"),
            None => format!("{user} / S?"),
        }
    }

    fn text(&self, column: Column, snapshot: &Snapshot, memory_percentage: bool) -> String {
        let value = match column {
            Column::Name | Column::Status => {
                unreachable!("cells with icons are rendered separately")
            }
            Column::Pid => {
                return if let [index] = self.members() {
                    snapshot.population.processes[*index].id.to_string()
                } else {
                    "—".to_owned()
                };
            }
            Column::User => return self.user(snapshot),
            Column::Cpu | Column::Gpu => self
                .percent(column, snapshot)
                .map(|value| format!("{value:.1}%")),
            Column::CpuTime => self.quantity(column, snapshot).map(format_cpu_time),
            Column::WorkingSet => self.quantity(column, snapshot).map(|bytes| {
                format_memory_usage(
                    bytes,
                    snapshot.population.total_memory_bytes,
                    memory_percentage,
                )
            }),
            Column::PrivateCommit => self.quantity(column, snapshot).map(format_mebibytes),
            Column::DedicatedGpuMemory | Column::SharedGpuMemory => {
                self.quantity(column, snapshot).map(|bytes| match bytes {
                    0 => "0 MiB".to_owned(),
                    bytes if bytes <= MEBIBYTE / 20 => "<0.1 MiB".to_owned(),
                    _ => format_mebibytes(bytes),
                })
            }
            _ => self.priority(column, snapshot).map(|state| match state {
                PriorityState::Value(value) => value.to_string(),
                PriorityState::EfficiencyMode(true) => t!("common.enabled").into_owned(),
                PriorityState::EfficiencyMode(false) => t!("common.disabled").into_owned(),
                PriorityState::Mixed => t!("process_list.mixed").into_owned(),
            }),
        };
        value.unwrap_or_else(|| "—".to_owned())
    }
}

fn status_cell(ui: &mut Ui<'_>, status: Status) -> Response {
    let (icon, color) = status_style(&ui.theme(), status);
    let label = t!(status.label_key());
    ui.row().items_center().gap(6).children(|ui| {
        let icon = ui
            .icon(icon)
            .size(14)
            .text_color(color)
            .when_some(status_help(status), |icon, help| icon.tooltip(t!(help)))
            .response();
        ui.text(&label).text_color(color).truncate();
        icon
    })
}

fn status_style(theme: &Theme, status: Status) -> (IconName, Color) {
    let (icon, tones) = match status {
        Status::Active => (IconName::Play, Some((0x255580, 0x9ac4ef))),
        Status::EfficiencyMode => (IconName::Leaf, Some((0x166138, 0x79db9a))),
        Status::Suspended => (IconName::Pause, Some((0x7d4c00, 0xf5bf56))),
        Status::AccessDenied => (IconName::Ban, Some((0xa12536, 0xffa6af))),
        Status::SystemProtected => (IconName::Shield, None),
        Status::Unavailable => (IconName::Help, Some((0x575761, 0xb6b7bf))),
    };
    let color = match tones {
        Some((light, dark)) if !uses_contrast_palette(theme) => {
            Color::hex(if theme.is_dark() { dark } else { light })
        }
        _ => theme.foreground,
    };
    (icon, color)
}

fn status_help(status: Status) -> Option<&'static str> {
    match status {
        Status::SystemProtected => Some("process_list.protected_system_process_help"),
        Status::AccessDenied => Some("process_list.access_denied_help"),
        _ => None,
    }
}

#[cfg(test)]
pub(in crate::ui) fn grouped_fixture() -> LiveSnapshot {
    Ok(Snapshot {
        population: Population {
            processes: (1..=2)
                .map(|id| ProcessInfo {
                    id: u32::MAX - id,
                    creation_time: Some(u64::from(id)),
                    parent_id: None,
                    session_id: None,
                    user_name: None,
                    is_service_account: Some(false),
                    is_critical: Some(false),
                    can_set_information: true,
                    name: "grouped.exe".into(),
                    image_path: Some(PathBuf::from(r"C:\Apps\grouped.exe")),
                })
                .collect(),
            samples: Arc::default(),
            gpu_memory: BTreeMap::new(),
            gpu_usage: HashMap::new(),
            total_memory_bytes: None,
        },
        cpu: HashMap::default(),
        priorities: Default::default(),
        priority_request: Default::default(),
    })
}

#[cfg(test)]
mod interaction_tests {
    use super::*;
    use crate::application::priority_control::Kind;
    use cpui::App;
    use cpui_test::{Element, Harness, Role, Setup};

    #[test]
    fn status_text_keeps_contrast_on_hovered_and_selected_rows() {
        use crate::ui::colors::{contrast_ratio, relative_luminance};

        for base in [Theme::light(), Theme::dark()] {
            let contrast_theme = Theme {
                border: base.foreground,
                ..base
            };
            for status in super::Status::ALL {
                assert_eq!(status_style(&contrast_theme, status).1, base.foreground);
                let luminance = relative_luminance(status_style(&base, status).1);
                // The 14% selection tint can use any custom accent. Black and white bound it.
                for background in [base.background, base.surface, base.muted] {
                    for tint in [background, Color::hex(0x000000), Color::hex(0xffffff)] {
                        let row = relative_luminance(background.mix(tint, 0.14));
                        assert!(contrast_ratio(luminance, row) >= 4.5, "{status:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn status_hover_explains_only_protection_and_access_denial() {
        use std::time::Duration;

        struct Status {
            value: super::Status,
            icon: cpui::Rect,
        }

        impl App for Status {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.icon = status_cell(ui, self.value).rect();
            }
        }

        for (value, expected) in [
            (super::Status::Active, None),
            (
                super::Status::SystemProtected,
                Some("process_list.protected_system_process_help"),
            ),
            (
                super::Status::AccessDenied,
                Some("process_list.access_denied_help"),
            ),
        ] {
            let mut test = Harness::with(
                Setup::new()
                    .size(540, 120)
                    .theme(Theme::dark())
                    .motion(true)
                    .fonts(cpui::FontSet::default()),
                Status {
                    value,
                    icon: cpui::Rect::default(),
                },
            );
            test.frame();
            let icon = test.app.icon;
            test.move_to((icon.x + icon.w * 0.5, icon.y + icon.h * 0.5));
            test.advance(Duration::from_millis(150));
            assert_eq!(
                !test.all(Role::Tooltip).is_empty(),
                expected.is_some(),
                "{value:?}"
            );
            if let Some(help) = expected {
                let label = t!(help);
                assert_eq!(
                    test.get(Role::Label, &label).node.value(),
                    Some(label.as_ref())
                );
            }
        }
    }

    #[test]
    fn live_grouping_keys_borrow_unchanged_windows_paths() {
        use std::os::windows::ffi::OsStringExt;

        let native_path = Path::new(r"C:\Apps\Winderust.exe");
        let alternate_slashes = Path::new("C:/Apps/Winderust.exe");
        let non_unicode = PathBuf::from(OsString::from_wide(&[
            u16::from(b'C'),
            u16::from(b':'),
            u16::from(b'\\'),
            0xd800,
        ]));

        let unchanged = executable_grouping_key(native_path);
        assert!(matches!(unchanged, Cow::Borrowed(_)));
        let normalized = executable_grouping_key(alternate_slashes);
        assert!(matches!(normalized, Cow::Owned(_)));
        assert_eq!(&*normalized, native_path.as_os_str());
        let raw_path = executable_grouping_key(&non_unicode);
        assert!(matches!(raw_path, Cow::Borrowed(_)));
        assert_eq!(&*raw_path, non_unicode.as_os_str());
    }

    #[test]
    fn live_search_matches_across_fields_with_unicode_and_ascii_case() {
        let mut snapshot = grouped_fixture().expect("process fixture");
        let processes = &mut snapshot.population.processes;
        processes[0].user_name = Some("Élodie".into());
        processes[1].user_name = Some("ACCOUNT".into());
        let status = [];
        let mut list = List::default();
        list.record(Ok(snapshot));
        for (query, expected) in [("GROUPED.EXE ÉLODIE", 0), ("GROUPED.EXE account", 1)] {
            list.search = query.into();
            list.refresh_rows(&status);
            let rows = &list.projection.rows;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].members(), [expected]);
        }
    }

    #[test]
    fn numeric_sort_uses_group_totals_with_pid_ties_and_missing_values_last() {
        use crate::cpu::ProcessCpuSample;

        let mut snapshot = grouped_fixture().expect("process fixture");
        let template = snapshot.population.processes[0].clone();
        snapshot.population.processes.clear();
        let sampled_at = std::time::Instant::now();
        for (id, group, value) in [
            (40, 40, 4u64),
            (41, 40, 6),
            (20, 20, 10),
            (10, 10, 0),
            (50, 50, u64::MAX),
            (51, 50, 1),
            (30, 30, 7),
        ] {
            snapshot.population.processes.push(ProcessInfo {
                id,
                image_path: Some(PathBuf::from(format!(r"C:\Apps\group{group}.exe"))),
                ..template.clone()
            });
            if id == 10 {
                continue;
            }
            // Group 50 has incomplete CPU data and overflows a byte sum.
            if id != 50 {
                snapshot.cpu.insert(id, value as f32);
            }
            Arc::make_mut(&mut snapshot.population.samples).insert(
                id,
                ProcessResourceSample {
                    cpu: ProcessCpuSample {
                        cpu_time_100ns: value,
                        sampled_at,
                    },
                    creation_time: template.creation_time.unwrap(),
                    working_set_bytes: Some(value),
                    private_commit_bytes: Some(value),
                    efficiency_mode: None,
                },
            );
        }
        let status = [];
        for column in [
            Column::Cpu,
            Column::WorkingSet,
            Column::PrivateCommit,
            Column::CpuTime,
        ] {
            for (direction, expected) in [
                (SortDirection::Ascending, [30, 20, 40, 10, 50]),
                (SortDirection::Descending, [20, 40, 30, 10, 50]),
            ] {
                let list = List {
                    sort: Some((column, direction)),
                    ..List::default()
                };
                let ids: Vec<_> = list
                    .rows(&snapshot, &status)
                    .iter()
                    .map(|row| snapshot.population.processes[row.members()[0]].id)
                    .collect();
                assert_eq!(ids, expected, "{column:?} {direction:?}");
            }
        }
    }

    #[test]
    fn expanded_group_members_sort_by_all_gpu_columns() {
        let mut snapshot = grouped_fixture().expect("process fixture");
        let [first, second] = snapshot.population.processes.as_slice() else {
            panic!("expected two processes in the same group");
        };
        let key = executable_grouping_key(first.image_path.as_deref().expect("fixture path"))
            .into_owned();
        snapshot.population.gpu_usage = HashMap::from([(first.id, 10.0), (second.id, 1.0)]);
        snapshot.population.gpu_memory = BTreeMap::from([
            (
                first.id,
                GpuMemorySample {
                    dedicated_bytes: Some(52_428),
                    shared_bytes: Some(0),
                },
            ),
            (
                second.id,
                GpuMemorySample {
                    dedicated_bytes: Some(0),
                    shared_bytes: Some(52_429),
                },
            ),
        ]);
        let mut list = List {
            expanded: BTreeSet::from([key]),
            ..List::default()
        };
        for (column, direction) in [
            (Column::Gpu, SortDirection::Ascending),
            (Column::DedicatedGpuMemory, SortDirection::Ascending),
            (Column::SharedGpuMemory, SortDirection::Descending),
        ] {
            list.sort = Some((column, direction));
            let rows = list.rows(&snapshot, &[]);
            assert_eq!(rows[0].members(), [0, 1]);
            assert_eq!(rows[1].members(), [1]);
            assert_eq!(rows[2].members(), [0]);
        }
        let first_row = Row::process(0, first);
        assert_eq!(
            first_row.text(Column::DedicatedGpuMemory, &snapshot, false),
            "<0.1 MiB"
        );
        assert_eq!(
            first_row.text(Column::SharedGpuMemory, &snapshot, false),
            "0 MiB"
        );
        assert_eq!(
            Row::process(1, second).text(Column::SharedGpuMemory, &snapshot, false),
            "0.1 MiB"
        );
    }

    #[test]
    fn priority_columns_show_verified_groups_and_sort_expanded_members() {
        use crate::{
            application::priority_control::Value,
            config::{ProcessPrioritySetting as Priority, ProcessThreadPrioritySetting as Thread},
        };

        let mut snapshot = grouped_fixture().unwrap();
        let processes = &snapshot.population.processes;
        let (first, second) = (processes[0].id, processes[1].id);
        let key = executable_grouping_key(processes[0].image_path.as_deref().unwrap()).into_owned();
        let column = Column::ProcessPriority;
        let mut list = List::default();
        list.preferences.priority_columns.push(column);
        list.expanded.insert(key);
        let status = [];
        let rows = list.rows(&snapshot, &status);
        let group = &rows[0];
        let state = |level| PriorityState::Value(Value::Process(level));
        snapshot
            .priorities
            .insert((first, column), state(Priority::High));
        assert_eq!(group.text(column, &snapshot, false), "—");
        snapshot
            .priorities
            .insert((second, column), state(Priority::High));
        assert_eq!(
            group.text(column, &snapshot, false),
            Value::Process(Priority::High).to_string()
        );
        snapshot
            .priorities
            .insert((second, column), state(Priority::Idle));
        assert_eq!(
            group.text(column, &snapshot, false),
            t!("process_list.mixed")
        );
        for (direction, index) in [
            (SortDirection::Ascending, 1),
            (SortDirection::Descending, 0),
        ] {
            list.sort = Some((column, direction));
            let rows = list.rows(&snapshot, &status);
            assert_eq!(rows[1].members(), [index]);
        }

        // Keep the same expanded group. A missing member overrides a mixed
        // reading, and equal thread priorities break ties by ascending PID.
        let template = snapshot.population.processes[0].clone();
        let column = Column::ThreadPriority;
        list.preferences.priority_columns.push(column);
        list.preferences.hidden_statuses.clear();
        snapshot.population.processes = [40, 50, 30, 20, 10]
            .map(|id| {
                let mut process = template.clone();
                process.id = id;
                process.can_set_information = id != 10;
                process
            })
            .into();
        let normal = PriorityState::Value(Value::Thread(Thread::Normal));
        let idle = PriorityState::Value(Value::Thread(Thread::Idle));
        snapshot.priorities.extend([
            ((40, column), PriorityState::Mixed),
            ((50, column), normal),
            ((30, column), idle),
            ((20, column), normal),
        ]);

        for grouped in [false, true] {
            list.preferences.grouped = grouped;
            for (direction, expected) in [
                (SortDirection::Ascending, [30, 20, 50, 40, 10]),
                (SortDirection::Descending, [40, 20, 50, 30, 10]),
            ] {
                list.sort = Some((column, direction));
                let rows = list.rows(&snapshot, &status);
                let members = if grouped {
                    assert_eq!(rows[0].text(column, &snapshot, false), "—");
                    &rows[1..]
                } else {
                    &rows[..]
                };
                let ids: Vec<_> = members
                    .iter()
                    .map(|row| snapshot.population.processes[row.members()[0]].id)
                    .collect();
                assert_eq!(ids, expected, "{direction:?} grouped={grouped}");
            }
        }

        snapshot.population.processes.truncate(4);
        let rows = list.rows(&snapshot, &status);
        for row in &rows[..2] {
            assert_eq!(row.text(column, &snapshot, false), t!("process_list.mixed"));
        }
    }

    #[test]
    fn user_cell_shows_session_and_preserves_mixed_groups() {
        let mut snapshot = grouped_fixture().expect("process fixture");
        let process = &mut snapshot.population.processes[0];
        process.user_name = Some("account".into());
        process.session_id = Some(7);
        let row = Row::process(0, process);
        assert_eq!(row.user(&snapshot), "account / S7");

        let second = &snapshot.population.processes[1];
        let unavailable = t!("process_list.user_unavailable");
        assert_eq!(
            Row::process(1, second).user(&snapshot),
            format!("{unavailable} / S?")
        );
        let group = &List::default().rows(&snapshot, &[])[0];
        assert_eq!(
            group.user(&snapshot),
            t!("process_list.mixed_accounts_or_sessions")
        );
    }

    #[test]
    fn user_sort_keeps_pid_ties_ascending_in_both_directions() {
        let mut snapshot = grouped_fixture().expect("process fixture");
        let processes = &mut snapshot.population.processes;
        processes[0].id = 20;
        processes[0].user_name = Some("alice".into());
        processes[1].id = 10;
        processes[1].user_name = Some("alice".into());
        processes.push(ProcessInfo {
            id: 30,
            user_name: Some("bob".into()),
            ..processes[0].clone()
        });
        let status = [];
        for (direction, expected) in [
            (SortDirection::Ascending, [10, 20, 30]),
            (SortDirection::Descending, [30, 10, 20]),
        ] {
            let list = List {
                preferences: ProcessListSettings {
                    grouped: false,
                    ..Default::default()
                },
                sort: Some((Column::User, direction)),
                ..List::default()
            };
            let ids: Vec<_> = list
                .rows(&snapshot, &status)
                .iter()
                .map(|row| snapshot.population.processes[row.members()[0]].id)
                .collect();
            assert_eq!(ids, expected);
        }
    }

    #[test]
    fn status_order_tracks_suspension_and_process_lifetime() {
        let mut list = List {
            preferences: ProcessListSettings {
                grouped: false,
                ..Default::default()
            },
            sort: Some((Column::Status, SortDirection::Ascending)),
            ..List::default()
        };
        let mut snapshot = grouped_fixture().expect("process fixture");
        let process = &snapshot.population.processes[1];
        let suspended = (
            process.id,
            process.creation_time.expect("fixture creation time"),
        );
        let mut status = Vec::new();
        let order = |list: &mut List, status: &[(u32, u64)]| {
            list.refresh_rows(status);
            list.projection
                .rows
                .iter()
                .map(|row| row.members()[0])
                .collect::<Vec<_>>()
        };

        list.record(grouped_fixture());
        assert_eq!(order(&mut list, &status), [1, 0]);
        let cached = list.projection.rows.as_ptr();
        assert_eq!(order(&mut list, &status), [1, 0]);
        assert_eq!(list.projection.rows.as_ptr(), cached);
        status.push(suspended);
        assert_eq!(order(&mut list, &status), [0, 1]);

        list.sort = Some((Column::Status, SortDirection::Descending));
        assert_eq!(order(&mut list, &status), [1, 0]);
        list.sort = Some((Column::Status, SortDirection::Ascending));
        assert_eq!(order(&mut list, &status), [0, 1]);

        snapshot.population.processes[1].creation_time = Some(suspended.1 + 1);
        list.record(Ok(snapshot));
        assert_eq!(order(&mut list, &status), [1, 0]);
        list.clear_snapshot(false);
        assert!(order(&mut list, &status).is_empty());
    }

    #[test]
    fn status_filter_updates_group_members_as_suspension_changes() {
        let mut list = List::default();
        list.preferences.hidden_statuses.push(Status::Suspended);
        let snapshot = grouped_fixture().expect("process fixture");
        let process = &snapshot.population.processes[0];
        let mut status = Vec::new();
        status.push((
            process.id,
            process.creation_time.expect("fixture creation time"),
        ));
        list.record(Ok(snapshot));
        list.refresh_rows(&status);
        assert_eq!(list.projection.rows.len(), 1);
        assert_eq!(list.projection.rows[0].members(), [1]);

        status.clear();
        list.refresh_rows(&status);
        assert_eq!(list.projection.rows.len(), 1);
        assert_eq!(list.projection.rows[0].members(), [0, 1]);
    }

    #[test]
    fn initial_gpu_memory_updates_sort_without_changing_selection() {
        let mut list = List {
            preferences: ProcessListSettings {
                grouped: false,
                ..Default::default()
            },
            sort: Some((Column::DedicatedGpuMemory, SortDirection::Ascending)),
            ..List::default()
        };
        let snapshot = grouped_fixture().unwrap();
        let first = &snapshot.population.processes[0];
        let pid = first.id;
        let selected = RowKey::Process(pid, first.creation_time);
        list.selected = Some(selected.clone());
        list.record(Ok(snapshot));
        let status = [];
        list.refresh_rows(&status);
        assert_eq!(list.projection.rows[0].members(), [1]);
        list.record_initial_gpu_memory(BTreeMap::from([(
            pid,
            GpuMemorySample {
                dedicated_bytes: Some(8192),
                shared_bytes: None,
            },
        )]));
        list.refresh_rows(&status);
        assert_eq!(list.projection.rows[0].members(), [0]);
        assert!(list.selected == Some(selected));
    }

    struct Fixture {
        list: List,
        runtime: TestSession,
        settings: SettingsEditor,
        launch_path: Option<String>,
    }

    impl App for Fixture {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            ui.column().w_fill().h_fill().children(|ui| {
                if let Some(path) =
                    self.list
                        .view(ui, self.runtime.commands(), &[], &mut self.settings)
                {
                    self.launch_path = Some(path);
                }
            });
        }
    }

    impl Fixture {
        fn stop(self) {
            self.runtime
                .shutdown()
                .expect("stop isolated process list runtime");
        }
    }

    fn process_list(width: f32, height: f32) -> Harness<Fixture> {
        process_list_with(Setup::new().size(width, height).theme(Theme::dark()))
    }

    fn process_list_with(setup: Setup) -> Harness<Fixture> {
        let mut settings = crate::config::Settings::default();
        settings.general.enabled = false;
        let mut settings = SettingsEditor::with_memory_storage(settings);
        let runtime = TestSession::new(&mut settings);
        let mut list = List::default();
        list.record(grouped_fixture());
        let mut test = Harness::with(
            setup.fonts(cpui::FontSet::default()),
            Fixture {
                list,
                runtime,
                settings,
                launch_path: None,
            },
        );
        test.frame();
        test
    }

    fn first_group_member(test: &Harness<Fixture>) -> Element {
        let mut members = test
            .all(Role::Label)
            .into_iter()
            .filter(|node| node.name() == Some("grouped.exe"));
        let first = members.next().expect("first group member");
        assert_eq!(members.count(), 1, "expected one more group member");
        first
    }

    fn request_context_menu(test: &mut Harness<Fixture>) {
        test.app.list.request_context_menu();
        test.frame();
        // Scrolling the selected row into view takes effect on the next frame.
        test.frame();
    }

    fn bounds(test: &Harness<Fixture>, role: Role, name: &str) -> Option<cpui::accesskit::Rect> {
        test.find(role, name)?.node.bounds()
    }

    #[test]
    fn process_rule_details_open_at_launch_with_the_selected_exact_path() {
        let mut test = process_list(560.0, 470.0);
        test.secondary_click(Role::Label, "grouped.exe (2)");
        test.click(Role::MenuItem, &t!("process_list.open_rule_details"));
        test.frame();
        let title = t!("process_list.rule_details");
        let close = t!("common.close");
        let copy = t!("process_list.copy_executable_path");
        let dialog = bounds(&test, Role::Dialog, &title).expect("visible dialog");
        let footer = bounds(&test, Role::Button, &close).expect("visible Close");
        let identity = bounds(&test, Role::Button, &copy).expect("visible executable");

        test.click(Role::ComboBox, &t!("process_list.priority_type"));
        test.click(Role::ListBoxOption, &t!("nav.io_priority"));
        test.frame();
        assert_eq!(
            test.get(Role::ComboBox, &t!("process_list.priority_type"))
                .node
                .value(),
            Some(t!("nav.io_priority").as_ref())
        );

        for (tab, role, control) in [
            (
                "process_list.details_cpu",
                Role::Switch,
                "nav.adaptive_engine",
            ),
            (
                "process_list.details_power",
                Role::Button,
                "settings.refresh",
            ),
            ("common.actions", Role::Button, "process_list.trim_memory"),
            (
                "process_list.details_priority",
                Role::ComboBox,
                "process_list.priority_type",
            ),
        ] {
            test.click(Role::Tab, &t!(tab));
            test.frame();
            assert!(
                bounds(&test, role, &t!(control)).is_some(),
                "missing {control}"
            );
            assert_eq!(bounds(&test, Role::Dialog, &title), Some(dialog));
            assert_eq!(bounds(&test, Role::Button, &close), Some(footer));
            assert_eq!(bounds(&test, Role::Button, &copy), Some(identity));
        }
        test.click(Role::Button, &t!("process_priority.at_launch_open"));
        test.frame();
        assert_eq!(
            test.app.launch_path.as_deref(),
            Some(r"C:\Apps\grouped.exe")
        );
        assert!(!test.app.settings.has_unsaved_changes());
        test.app.stop();
    }

    #[test]
    fn process_rule_details_keep_close_visible_with_large_text() {
        let mut test = process_list_with(
            Setup::new()
                .size(560, 470)
                .theme(Theme::dark().with_text_scale(2.25)),
        );
        test.secondary_click(Role::Label, "grouped.exe (2)");
        test.click(Role::MenuItem, &t!("process_list.open_rule_details"));
        test.frame();
        let dialog =
            bounds(&test, Role::Dialog, &t!("process_list.rule_details")).expect("visible dialog");
        let footer = bounds(&test, Role::Button, &t!("common.close"))
            .expect("visible Close at maximum text scaling");
        assert!(
            footer.y1 <= dialog.y1,
            "Close {footer:?}, dialog {dialog:?}"
        );
        test.click(Role::Button, &t!("common.close"));
        test.frame();
        assert!(bounds(&test, Role::Dialog, &t!("process_list.rule_details")).is_none());
        test.app.stop();
    }

    #[test]
    fn process_toolbar_shows_count_in_search_and_opens_display_settings() {
        for width in [560.0, 1120.0] {
            let mut test = process_list(width, 470.0);
            let search = t!("process_list.search_placeholder");
            let placeholder = t!("process_list.search_count_placeholder", count = 2);
            assert_eq!(
                test.get(Role::TextInput, &search).node.placeholder(),
                Some(placeholder.as_ref())
            );
            assert!(bounds(&test, Role::Label, &t!("process_list.count", count = 2)).is_none());
            assert!(bounds(&test, Role::Dialog, &t!("process_list.rule_details")).is_none());

            let title = t!("process_list.settings");
            let button = bounds(&test, Role::Button, &title).expect("settings button");
            assert!(button.x1 - button.x0 > button.y1 - button.y0);
            assert!(button.x1 <= f64::from(width));
            test.click(Role::Button, &title);
            test.frame();
            let dialog = bounds(&test, Role::Dialog, &title).expect("settings dialog");
            assert!(bounds(&test, Role::Heading, &t!("process_list.display_options")).is_some());
            let column_bounds = |column: Column| {
                bounds(&test, Role::CheckBox, &column.label()).expect("column toggle")
            };
            let pid = column_bounds(Column::Pid);
            let working_set = column_bounds(Column::WorkingSet);
            assert!(pid.x0 < working_set.x0);
            assert_eq!(pid.y0, working_set.y0);
            assert_eq!(pid.x0, column_bounds(Column::CpuTime).x0);
            assert_eq!(working_set.x0, column_bounds(Column::SharedGpuMemory).x0);
            for column in Column::STANDARD.into_iter().skip(1) {
                let toggle = column_bounds(column);
                assert!(toggle.x1 <= dialog.x1 && toggle.y1 <= dialog.y1);
            }
            test.click(Role::CheckBox, &t!("process_list.group_by_app"));
            test.frame();
            assert!(!test.app.list.preferences.grouped);

            assert!(test.app.list.preferences.gpu_usage_visible());
            test.click(Role::CheckBox, &Column::Gpu.label());
            test.frame();
            assert!(!test.app.list.preferences.gpu_usage_visible());

            test.click(Role::ComboBox, &t!("process_list.working_set_units"));
            assert!(bounds(&test, Role::ListBoxOption, "MiB").is_some());
            test.click(Role::ListBoxOption, "%");
            test.frame();
            assert!(test.app.list.preferences.memory_percentage);

            let units = test.get(Role::ComboBox, &t!("process_list.working_set_units"));
            test.scroll_at(units.center(), 0.0, 960.0);
            for status in Status::ALL {
                let label = t!(status.label_key());
                let bounds = bounds(&test, Role::CheckBox, &label).expect("status filter");
                assert!(bounds.y1 <= dialog.y1);
            }
            let active = t!(Status::Active.label_key());
            test.click(Role::CheckBox, &active);
            test.frame();
            assert!(test.app.list.projection.rows.is_empty());
            assert!(test
                .app
                .settings
                .persisted()
                .process_list
                .hidden_statuses
                .contains(&Status::Active));
            test.click(Role::CheckBox, &active);

            test.click(Role::Button, &t!("common.close"));
            test.frame();
            assert!(bounds(&test, Role::Dialog, &title).is_none());
            assert!(bounds(&test, Role::Label, "grouped.exe (2)").is_none());

            test.secondary_click_at(first_group_member(&test).center());
            assert!(bounds(&test, Role::MenuItem, &t!("process_list.open_rule_details")).is_some());
            test.app.stop();
        }
    }

    #[test]
    fn priority_columns_can_be_selected_together_or_individually() {
        crate::ui::test_both_languages(|language| {
            for (width, height, theme) in [(560, 470, Theme::dark()), (1120, 760, Theme::light())] {
                let mut test = process_list_with(Setup::new().size(width, height).theme(theme));
                test.ctx.set_locale(crate::ui::locale(language));
                test.click(Role::Button, &t!("process_list.settings"));
                test.frame();
                let hide = format!(
                    "{} · {}",
                    t!("process_list.columns"),
                    t!("common.deselect_all")
                );
                test.click(Role::Button, &hide);
                let group = test.get(Role::CheckBox, &t!("process_list.group_by_app"));
                test.scroll_at(group.center(), 0.0, 960.0);
                let heading = t!("nav.priority_control");
                let all = format!("{heading} · {}", t!("common.select_all"));
                let none = format!("{heading} · {}", t!("common.deselect_all"));
                assert!(test.get(Role::Button, &none).node.is_disabled());
                test.click(Role::Button, &all);
                assert_eq!(
                    test.app.settings.persisted().process_list.priority_columns,
                    Column::PRIORITY
                );
                test.click(Role::Button, &none);
                let column = Column::EfficiencyMode;
                test.click(Role::CheckBox, &format!("{heading} · {}", column.label()));
                test.click(Role::Button, &t!("common.close"));
                test.frame();
                assert_eq!(
                    test.app.settings.persisted().process_list.priority_columns,
                    [column]
                );
                assert!(test.find(Role::ColumnHeader, &column.label()).is_some());
                test.app.stop();
            }
        });
    }

    #[test]
    fn process_settings_bulk_selection_keeps_name_and_restores_filtered_rows() {
        let mut test = process_list(560.0, 470.0);
        test.app.list.sort = Some((Column::Cpu, SortDirection::Descending));
        test.click(Role::Button, &t!("process_list.settings"));
        test.frame();

        let select = t!("common.select_all");
        let deselect = t!("common.deselect_all");
        let columns = t!("process_list.columns");
        let select_columns = format!("{columns} · {select}");
        assert!(test.get(Role::Button, &select_columns).node.is_disabled());
        test.click(Role::Button, &format!("{columns} · {deselect}"));
        let preferences = &test.app.settings.persisted().process_list;
        assert_eq!(preferences.hidden_columns, Column::STANDARD[1..]);
        assert!(preferences.shows_column(Column::Name));
        assert_eq!(
            test.app.list.effective_sort(),
            (Column::Name, SortDirection::Ascending)
        );
        test.click(Role::Button, &select_columns);
        assert!(test
            .app
            .settings
            .persisted()
            .process_list
            .hidden_columns
            .is_empty());

        let columns = test.get(Role::Button, &select_columns);
        test.scroll_at(columns.center(), 0.0, 960.0);
        let statuses = t!("process_list.visible_statuses");
        test.click(Role::Button, &format!("{statuses} · {deselect}"));
        assert!(test.app.list.projection.rows.is_empty());
        assert_eq!(
            test.app.settings.persisted().process_list.hidden_statuses,
            Status::ALL
        );
        test.click(Role::Button, &format!("{statuses} · {select}"));
        assert!(!test.app.list.projection.rows.is_empty());
        assert!(test
            .app
            .settings
            .persisted()
            .process_list
            .hidden_statuses
            .is_empty());
        test.app.stop();
    }

    #[test]
    fn process_search_keeps_the_table_and_header_when_no_rows_match() {
        use cpui::accesskit::{Action, ActionData, ActionRequest, TreeId};

        let mut test = process_list(560.0, 470.0);
        let search = t!("process_list.search_placeholder");
        let name = Column::Name.label();
        let empty = t!("process_list.no_filter_matches");
        let table_bounds =
            |test: &Harness<Fixture>| test.only(Role::Table).node.bounds().expect("process table");
        let table = table_bounds(&test);
        let header = bounds(&test, Role::ColumnHeader, &name).expect("process name header");
        let search_id = test.get(Role::TextInput, &search).id;
        for query in ["missing.exe", ""] {
            assert!(test.ctx.accessibility_action(ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: search_id,
                data: Some(ActionData::Value(query.into())),
            }));
            test.frame();
            assert_eq!(table_bounds(&test), table);
            assert_eq!(bounds(&test, Role::ColumnHeader, &name), Some(header));
            if query.is_empty() {
                assert!(bounds(&test, Role::Label, &empty).is_none());
                assert!(bounds(&test, Role::Label, "grouped.exe (2)").is_some());
            } else {
                let message = bounds(&test, Role::Label, &empty).expect("empty table message");
                assert!(message.y0 >= header.y1 && message.y1 <= table.y1);
                assert!(bounds(&test, Role::Label, "grouped.exe (2)").is_none());
            }
        }
        test.app.stop();
    }

    #[test]
    fn initial_gpu_memory_keeps_visible_process_groups_expanded() {
        crate::ui::test_both_languages(|language| {
            for theme in [Theme::light(), Theme::dark()] {
                for width in [560.0, 1680.0] {
                    let mut test = process_list_with(Setup::new().size(width, 520.0).theme(theme));
                    test.ctx.set_locale(crate::ui::locale(language));
                    test.click(Role::Button, &t!("process_list.expand_group"));
                    test.frame();
                    let before = first_group_member(&test).node.bounds();
                    assert!(test.find(Role::Label, "8.0 MiB").is_none());
                    test.app.list.record_initial_gpu_memory(BTreeMap::from([(
                        u32::MAX - 1,
                        GpuMemorySample {
                            dedicated_bytes: Some(8 * MEBIBYTE),
                            shared_bytes: None,
                        },
                    )]));
                    test.frame();
                    assert_eq!(first_group_member(&test).node.bounds(), before);
                    if width == 1680.0 {
                        assert!(test.find(Role::Label, "8.0 MiB").is_some());
                    }
                    test.app.stop();
                }
            }
        });
    }

    #[test]
    fn process_names_share_a_disclosure_gutter() {
        for width in [560.0, 840.0] {
            let mut test = process_list(width, 520.0);
            let mut snapshot = grouped_fixture().expect("process fixture");
            let standalone = ProcessInfo {
                id: u32::MAX - 3,
                name: "standalone.exe".into(),
                image_path: Some(PathBuf::from(r"C:\Apps\standalone.exe")),
                ..snapshot.population.processes[0].clone()
            };
            snapshot.population.processes.push(standalone);
            test.app.list.record(Ok(snapshot));
            test.frame();

            let group = bounds(&test, Role::Label, "grouped.exe (2)").expect("group name");
            let standalone = bounds(&test, Role::Label, "standalone.exe").expect("standalone name");
            assert_eq!(group.x0, standalone.x0);

            test.click(Role::Button, &t!("process_list.expand_group"));
            test.frame();

            let member = first_group_member(&test)
                .node
                .bounds()
                .expect("expanded member name");
            assert!(member.x0 > group.x0);
            test.app.stop();
        }
    }

    #[test]
    fn double_click_toggles_a_group_and_enter_opens_details() {
        for width in [560.0, 840.0] {
            let mut test = process_list(width, 520.0);
            test.click(Role::Label, "grouped.exe (2)");
            assert!(test.app.list.expanded.is_empty());
            test.click(Role::Label, "grouped.exe (2)");
            assert_eq!(test.app.list.expanded.len(), 1);
            test.frame();
            let group = test.get(Role::Label, "grouped.exe (2)");
            let icon = (group.rect().x - NAME_GAP - 9.0, group.center().1);
            test.click_at(icon);
            test.click_at(icon);
            assert!(test.app.list.expanded.is_empty());
            test.key(Key::Enter);
            test.frame();
            assert!(bounds(&test, Role::Dialog, &t!("process_list.rule_details")).is_some());
            test.app.stop();
        }
    }

    #[test]
    fn process_menu_opens_from_text_and_expander_and_preserves_group_actions() {
        crate::ui::test_both_languages(|_| verify_group_actions());
    }

    fn verify_group_actions() {
        let mut test = process_list(840.0, 520.0);
        for (role, caption) in [
            (Role::Label, "grouped.exe (2)"),
            (Role::Button, t!("process_list.expand_group").as_ref()),
        ] {
            test.secondary_click(role, caption);
            assert!(test.app.list.context.is_some());
            for (key, visible) in [
                ("process_list.stop_process_tree", true),
                ("process_list.stop_process", false),
                ("process_list.trim_memory", true),
                ("process_list.open_rule_details", true),
            ] {
                assert_eq!(
                    bounds(&test, Role::MenuItem, &t!(key)).is_some(),
                    visible,
                    "{key}"
                );
            }
            test.key(Key::Escape);
            assert!(test.app.list.context.is_none());
        }
        test.app.stop();
    }

    #[test]
    fn process_menu_fades_in_at_a_fixed_position_and_dismisses_immediately() {
        use std::time::Duration;

        for motion in [0.0, 0.1] {
            let mut theme = Theme::dark();
            theme.motion = motion;
            let mut test = process_list_with(Setup::new().size(840, 520).theme(theme).motion(true));
            test.hover(Role::Label, "grouped.exe (2)");
            test.advance(Duration::from_millis(16));
            test.secondary_click(Role::Label, "grouped.exe (2)");

            let label = t!("process_list.open_rule_details");
            let item = test.get(Role::MenuItem, &label);
            let rect = item.node.bounds().expect("entering item");
            let pixel = |test: &Harness<Fixture>| {
                let snapshot = test.snapshot();
                snapshot.pixels
                    [item.center().1 as usize * snapshot.width as usize + rect.x1 as usize - 8]
            };
            let entering = pixel(&test);
            for _ in 0..15 {
                test.advance(Duration::from_millis(16));
            }
            assert_eq!(test.get(Role::MenuItem, &label).node.bounds(), Some(rect));
            assert_eq!(entering != pixel(&test), motion > 0.0);
            test.key(Key::Escape);
            assert!(test.find(Role::MenuItem, &label).is_none());
            test.app.stop();
        }
    }

    #[test]
    fn process_menu_keyboard_cascade_at_compact_size_and_dismissal() {
        crate::ui::test_both_languages(|_| verify_compact_keyboard_menu());
    }

    fn verify_compact_keyboard_menu() {
        let mut test = process_list(560.0, 470.0);
        let advanced = &test.app.settings.global().advanced;
        assert!(!advanced.show_advanced_controls);
        let priority = t!("nav.priority_control");
        let process_priority = t!(actions::priority_label(Kind::Process));
        let efficiency = t!("process_list.efficiency_mode");
        test.click(Role::Label, "grouped.exe (2)");
        test.key(Key::Space);
        assert!(!test.app.list.expanded.is_empty());
        let selected = test.app.list.selected.clone();
        let focused = |test: &Harness<Fixture>, name: &str| {
            test.focused() == Some(test.get(Role::MenuItem, name))
        };
        test.secondary_click(Role::Label, "grouped.exe (2)");
        assert!(!focused(&test, &efficiency));
        test.key(Key::Down);
        test.frame();
        assert!(focused(&test, &efficiency));
        assert!(test.app.list.selected == selected);
        let suspend = t!("process_list.suspend_process");
        assert!(test.get(Role::MenuItem, &suspend).node.is_disabled());
        test.key(Key::Escape);

        test.shortcut(Shortcut::new(Key::F10).shift());
        test.frame();
        assert!(focused(&test, &efficiency));
        test.key(Key::Tab);
        test.frame();
        assert!(focused(&test, &priority));
        test.shortcut(Shortcut::new(Key::Tab).shift());
        test.frame();
        assert!(focused(&test, &efficiency));
        test.key(Key::Down);
        test.frame();
        assert!(focused(&test, &priority));
        test.key(Key::Enter);
        test.frame();
        assert!(focused(&test, &process_priority));
        test.key(Key::Right);
        test.frame();
        let values = test
            .all(Role::MenuItem)
            .into_iter()
            .filter(|item| item.node.value().is_some())
            .filter_map(|item| item.node.bounds())
            .collect::<Vec<_>>();
        assert!(values.len() >= 3);
        for bounds in values {
            assert!(
                bounds.x0 >= 0.0 && bounds.y0 >= 0.0 && bounds.x1 <= 560.0 && bounds.y1 <= 470.0
            );
        }
        let ordinary = Kind::Process.choices(false);
        let advanced_value = Kind::Process
            .choices(true)
            .into_iter()
            .find(|value| !ordinary.contains(value))
            .expect("advanced priority choice")
            .to_string();
        assert!(bounds(&test, Role::MenuItem, &advanced_value).is_none());
        test.app.settings.edit_global(|settings| {
            settings.advanced.expose_all_priority_values = true;
        });
        test.frame();
        assert!(bounds(&test, Role::MenuItem, &advanced_value).is_some());

        test.key(Key::Left);
        test.frame();
        assert!(focused(&test, &process_priority));
        test.key(Key::Left);
        test.frame();
        assert!(focused(&test, &priority));
        test.key(Key::Escape);
        test.key(Key::Delete);
        test.frame();
        assert!(bounds(&test, Role::Button, &t!("process_list.stop_process")).is_some());
        assert!(bounds(&test, Role::Button, &t!("process_list.stop_process_tree")).is_none());
        test.key(Key::Escape);

        request_context_menu(&mut test);
        assert!(test.app.list.context.is_some());
        test.hover(Role::MenuItem, &priority);
        test.frame();
        test.hover(Role::MenuItem, &process_priority);
        test.frame();
        assert!(test
            .all(Role::MenuItem)
            .iter()
            .any(|item| item.node.value().is_some()));
        test.press_at((555.0, 465.0));
        assert!(test.app.list.context.is_none());
        test.app.stop();
    }

    #[test]
    fn open_audio_menu_refreshes_permissions_for_the_same_process() {
        let mut test = process_list(560.0, 470.0);
        test.app.settings.edit_global(|settings| {
            settings.process_list.hidden_statuses.clear();
            settings
                .advanced
                .process_guard
                .set_enabled("audiodg.exe", false);
        });
        test.app.settings.save().expect("save disabled guard");

        let audio = |can_set_information, creation_time| {
            let mut snapshot = grouped_fixture().expect("process snapshot fixture");
            snapshot.population.processes.truncate(1);
            let process = &mut snapshot.population.processes[0];
            process.name = "audiodg.exe".into();
            process.image_path = Some(PathBuf::from(r"C:\Windows\System32\audiodg.exe"));
            process.creation_time = Some(creation_time);
            process.session_id = Some(0);
            process.is_service_account = Some(true);
            process.can_set_information = can_set_information;
            Ok(snapshot)
        };
        let disabled = |test: &Harness<Fixture>, label: &str| {
            test.get(Role::MenuItem, label).node.is_disabled()
        };
        let priority = t!("nav.priority_control");
        let efficiency = t!("process_list.efficiency_mode");
        let suspend = t!("process_list.suspend_process");
        test.app.list.record(audio(false, 1));
        test.frame();
        test.secondary_click(Role::Label, "audiodg.exe");
        assert!(disabled(&test, &priority));
        assert!(disabled(&test, &efficiency));

        test.app.list.record(audio(true, 1));
        test.frame();
        assert!(!disabled(&test, &priority));
        assert!(!disabled(&test, &efficiency));
        assert!(disabled(&test, &suspend));

        test.app.list.record(audio(false, 1));
        test.frame();
        assert!(disabled(&test, &priority));

        test.app.list.record(audio(true, 2));
        test.frame();
        assert!(disabled(&test, &priority));
        test.app.stop();
    }

    fn scrolling_fixture() -> LiveSnapshot {
        let mut snapshot = grouped_fixture().expect("process list fixture");
        let template = snapshot.population.processes[0].clone();
        snapshot.population.processes.extend((3..=80).map(|id| {
            let name = format!("worker-{id}.exe");
            ProcessInfo {
                id: u32::MAX - id,
                image_path: Some(PathBuf::from(format!(r"C:\Apps\{name}"))),
                name,
                ..template.clone()
            }
        }));
        Ok(snapshot)
    }

    fn long_process_list() -> Harness<Fixture> {
        let mut test = process_list(560.0, 470.0);
        test.app.list.record(scrolling_fixture());
        test.frame();
        test.frame();
        test
    }

    #[test]
    fn parked_table_recovers_viewport_after_loading() {
        crate::ui::test_both_languages(|_| {
            let mut test = long_process_list();
            let first = "grouped.exe (2)";
            let at = test.get(Role::Label, first).center();
            test.click(Role::Label, "worker-10.exe");
            test.scroll_at(at, 0.0, 800.0);
            test.scroll_at(at, 280.0, 0.0);
            test.frame();
            let row = test
                .all(Role::Label)
                .into_iter()
                .find(|row| row.name().is_some_and(|name| name.starts_with("worker-")))
                .unwrap();
            let name = row.name().unwrap();
            let position = row.node.bounds().unwrap();
            assert!(position.x1 < 0.0 && bounds(&test, Role::Label, first).is_none());
            assert_eq!(test.focused(), Some(test.only(Role::Table)));

            // Retain the same CPUI context while the Dashboard waits for a fresh sample.
            test.app.list.clear_snapshot(true);
            test.frame();
            test.frame();
            assert!(test.all(Role::Table).is_empty());
            test.app.list.record(scrolling_fixture());
            test.frame();
            test.frame();
            assert_eq!(bounds(&test, Role::Label, name), Some(position));
            assert!(bounds(&test, Role::Label, first).is_none());
            assert_eq!(test.focused(), Some(test.only(Role::Table)));
            test.app.stop();
        });
    }

    #[test]
    fn parked_table_respects_search_edits_and_pid_reuse() {
        let mut test = long_process_list();
        let name = "worker-10.exe";
        let pid = u32::MAX - 10;
        test.click(Role::Label, name);
        assert!(test.app.list.selected == Some(RowKey::Process(pid, Some(1))));
        test.scroll_at(test.get(Role::Label, name).center(), 0.0, 800.0);
        test.frame();
        assert!(bounds(&test, Role::Label, name).is_none());

        test.app.list.clear_snapshot(true);
        test.frame();
        let search = t!("process_list.search_placeholder");
        test.click(Role::TextInput, &search);
        test.type_text("worker");
        let mut snapshot = scrolling_fixture().unwrap();
        let replacement = snapshot
            .population
            .processes
            .iter_mut()
            .find(|p| p.id == pid)
            .unwrap();
        replacement.creation_time = Some(2);
        test.app.list.record(Ok(snapshot));
        test.frame();
        test.frame();
        assert!(bounds(&test, Role::Label, name).is_some());
        assert!(test.app.list.selected.is_none());
        assert_eq!(test.focused(), Some(test.get(Role::TextInput, &search)));
        test.app.stop();
    }

    #[test]
    fn process_menu_keyboard_reveals_a_scrolled_off_row_before_opening() {
        let mut test = long_process_list();
        let name = "grouped.exe (2)";
        test.secondary_click(Role::Label, name);
        test.key(Key::Escape);
        test.scroll_at(test.get(Role::Label, name).center(), 0.0, 1800.0);
        assert!(bounds(&test, Role::Label, name).is_none());

        request_context_menu(&mut test);
        assert!(test.app.list.context.is_none());
        assert!(bounds(&test, Role::Label, name).is_some());

        request_context_menu(&mut test);
        assert!(test.app.list.context.is_some());
        test.key(Key::Escape);

        test.scroll_at(test.get(Role::Label, name).center(), 320.0, 0.0);
        let hidden_name = bounds(&test, Role::Label, name).expect("retained process row");
        assert!(hidden_name.x1 < 0.0);

        request_context_menu(&mut test);
        assert!(test.app.list.context.is_none());
        request_context_menu(&mut test);
        assert!(test.app.list.context.is_some());
        test.app.stop();
    }
}
