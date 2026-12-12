use std::{
    borrow::Cow,
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ffi::{OsStr, OsString},
    fmt::Write,
    sync::Arc,
};

use cpui::{
    Align, Color, IconName, Key, Response, Shortcut, Sizing, Sort, SortDirection, TableColumn,
    Theme, Tone, Ui,
};
use foldhash::fast::RandomState;
use rust_i18n::t;

use crate::{
    application::{
        process_list_values::{
            compare_process_names, format_cpu_time, format_mebibytes, format_memory_usage,
            live_action_available, load_population, percentage_sort_key, protected, Population,
        },
        SettingsEditor,
    },
    config::{
        ProcessGuardSettings, ProcessListColumn as Column, ProcessListSettings,
        ProcessListStatus as Status,
    },
    cpu::process_cpu_usage_batch,
    foreground::{executable_grouping_key, ProcessInfo, ProcessResourceSample},
    memory_units::MEBIBYTE,
    platform::windows::{gpu_memory::GpuMemorySampler, gpu_usage::GpuUsageQuery},
    runtime::automation::{RuntimeFeatureStatus, RuntimeHandle},
    ui::{
        notifications::{self, Observed},
        table::{table_empty_state, table_fill_width, ExecutableIcons},
        widgets::{
            reveal_progress, setting_row, settings_section, table_settings_bulk_heading,
            table_settings_dialog, table_settings_grid, table_settings_select_width,
            uses_contrast_palette, BulkSelection,
        },
    },
};

use super::{actions, menu, search_placeholder};

#[cfg(test)]
use std::path::{Path, PathBuf};

const ROW_HEIGHT: f32 = 36.0;
const NAME_GAP: f32 = 6.0;
const SETTINGS_DIALOG: &str = "cpui-process-list-settings";
const CONTEXT_MENU_REVEAL: &str = "process-context-menu";

#[derive(Default)]
pub(in crate::ui) struct LiveSampler {
    gpu_usage_query: Option<GpuUsageQuery>,
    gpu_memory: GpuMemorySampler,
    previous: Arc<BTreeMap<u32, ProcessResourceSample>>,
}

pub(in crate::ui) type LiveSnapshot = Result<Snapshot, String>;

pub(in crate::ui) struct Snapshot {
    population: Population,
    cpu: HashMap<u32, f32, RandomState>,
}

impl LiveSampler {
    pub(in crate::ui) fn sample(&mut self, gpu_usage: bool, gpu_memory: bool) -> LiveSnapshot {
        if !gpu_usage {
            self.gpu_usage_query = None;
        }
        if !gpu_memory {
            self.gpu_memory = GpuMemorySampler::default();
        }
        let population = load_population(
            gpu_memory.then_some(&mut self.gpu_memory),
            gpu_usage.then_some(&mut self.gpu_usage_query),
        )?;
        let cpu = self.sample_cpu(&population.samples);
        Ok(Snapshot { population, cpu })
    }

    fn sample_cpu(
        &mut self,
        samples: &Arc<BTreeMap<u32, ProcessResourceSample>>,
    ) -> HashMap<u32, f32, RandomState> {
        let mut measure = process_cpu_usage_batch();
        let cpu = samples
            .iter()
            .filter_map(|(&pid, sample)| {
                let previous = self.previous.get(&pid)?;
                (previous.creation_time == sample.creation_time).then_some(())?;
                Some((pid, measure(previous.cpu, sample.cpu)?))
            })
            .collect();
        self.previous = Arc::clone(samples);
        cpu
    }
}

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
    const ALL: [Self; 11] = [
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
        })
        .into_owned()
    }

    fn descriptor(self, label: &str, name_width: Sizing) -> TableColumn<'_> {
        let column = TableColumn::new(label).sortable().resizable();
        match self {
            Self::Name => column.w(name_width),
            Self::Status | Self::User => column.w(self.default_width()),
            _ => column.w(self.default_width()).align(Align::End),
        }
    }

    fn default_width(self) -> f32 {
        match self {
            Self::Name => 220.0,
            Self::Pid | Self::Cpu | Self::Gpu => 78.0,
            Self::Status | Self::User => 145.0,
            Self::CpuTime | Self::WorkingSet | Self::PrivateCommit => 110.0,
            Self::DedicatedGpuMemory | Self::SharedGpuMemory => 142.0,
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
    column_widths: [f32; 11],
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
            column_widths: [-1.0; 11],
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
        if let Some(snapshot) = snapshot.as_ref().ok().filter(|_| !self.icons.is_empty()) {
            let paths: HashSet<_> = snapshot
                .population
                .processes
                .iter()
                .filter_map(|process| process.image_path.as_deref())
                .collect();
            self.icons.retain(|path| paths.contains(path));
        }
        self.snapshot = Some(snapshot);
        self.projection = RowProjection::default();
    }

    pub(in crate::ui) fn clear_snapshot(&mut self) {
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
        runtime: &Arc<RuntimeHandle>,
        status: &RuntimeFeatureStatus,
        settings: &mut SettingsEditor,
    ) -> Option<String> {
        let context_requested = std::mem::take(&mut self.context_requested);
        self.icons.poll();
        let saved = &settings.global().process_list;
        if &self.preferences != saved {
            self.preferences.clone_from(saved);
        }
        if self.tools(ui, settings) {
            runtime.replace_settings(&settings.runtime_settings_snapshot());
        }
        let guard = &settings.persisted().advanced.process_guard;
        if &self.guard != guard {
            self.guard.clone_from(guard);
            self.projection.sort = None;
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
        let columns: Vec<_> = Column::ALL
            .into_iter()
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
                                        let icon = if let Some(icon) = process
                                            .image_path
                                            .as_deref()
                                            .and_then(|path| icons.get(path))
                                        {
                                            ui.image(icon).size(18, 18).response()
                                        } else {
                                            ui.icon(IconName::FloatingWindow).size(18).response()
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
                                && rect.x + rect.w <= body.x + body.w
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
                                            runtime,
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
                                runtime,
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
                            .apply(ui, runtime, context.selection, action, &self.guard);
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
                .view(ui, runtime, status, settings, processes, &mut self.icons);
        self.icons.start_queued(ui);
        launch_path
    }

    fn tools(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) -> bool {
        let count = match &self.snapshot {
            Some(Ok(snapshot)) => Some(snapshot.population.processes.len()),
            _ => None,
        };
        let label = t!("process_list.settings");
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.text_input(&mut self.search)
                .aria_label(t!("process_list.search_placeholder"))
                .placeholder(search_placeholder(count))
                .w(280)
                .clearable();
            ui.spacer();
            if ui.button(&label).icon(IconName::Settings).clicked() {
                ui.open_dialog(SETTINGS_DIALOG);
            }
        });
        self.settings_dialog(ui, &label);
        if self.preferences == settings.global().process_list {
            return false;
        }
        match settings.set_process_list_settings(self.preferences.clone()) {
            Ok(changed) => changed,
            Err(error) => {
                notifications::error(ui, error);
                self.preferences.clone_from(&settings.global().process_list);
                false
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
                    &Column::ALL[1..],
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

    fn refresh_rows(&mut self, status: &RuntimeFeatureStatus) {
        let Some(Ok(snapshot)) = &self.snapshot else {
            return;
        };
        let sort = self.effective_sort();
        let suspended = if sort.0 == Column::Status || self.filter_activity() {
            status.app_suspension.suspended_process_instances.as_slice()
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

    fn rows(&self, snapshot: &Snapshot, status: &RuntimeFeatureStatus) -> Vec<Row> {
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
        let sort_children = matches!(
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
        status: &RuntimeFeatureStatus,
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
        status: &RuntimeFeatureStatus,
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

    fn activity_status(&self, snapshot: &Snapshot, status: &RuntimeFeatureStatus) -> Status {
        if self
            .processes(snapshot)
            .any(|p| actions::suspended(p, status))
        {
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
    })
}

#[cfg(test)]
mod interaction_tests {
    use super::*;
    use crate::application::priority_control::Kind;
    use crate::platform::windows::gpu_memory::GpuMemorySample;
    use cpui::{accesskit::Role, App, Offscreen};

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
        use std::time::{Duration, Instant};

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
            let mut context = cpui::Context::new(Theme::dark());
            let mut surface = Offscreen::new(540.0, 120.0, 1.0).expect("status tooltip surface");
            let mut app = Status {
                value,
                icon: cpui::Rect::default(),
            };
            context.frame(&mut surface, &mut app);
            context.frame(&mut surface, &mut app);

            let start = Instant::now();
            let icon = app.icon;
            context.input.pointer = Some((icon.x + icon.w * 0.5, icon.y + icon.h * 0.5));
            context.input.time = Some(start);
            context.frame(&mut surface, &mut app);
            context.input.time = Some(start + Duration::from_millis(150));
            context.frame(&mut surface, &mut app);

            let tree = context.accessibility();
            assert_eq!(
                tree.nodes
                    .iter()
                    .any(|(_, node)| node.role() == Role::Tooltip),
                expected.is_some(),
                "{value:?}"
            );
            if let Some(help) = expected {
                let label = t!(help);
                assert!(tree.nodes.iter().any(|(_, node)| {
                    node.role() == Role::Label && node.value() == Some(label.as_ref())
                }));
            }
        }
    }

    #[cfg(not(miri))]
    #[test]
    fn cpu_samples_share_whole_generations_without_reusing_a_replaced_pid() {
        use crate::cpu::ProcessCpuSample;
        use std::time::{Duration, Instant};

        let mut sampler = LiveSampler::default();
        let pid = 101;
        let start = Instant::now();
        let sample = |second, creation_time, cpu_time_100ns| {
            Arc::new(BTreeMap::from([(
                pid,
                ProcessResourceSample {
                    cpu: ProcessCpuSample {
                        cpu_time_100ns,
                        sampled_at: start + Duration::from_secs(second),
                    },
                    creation_time,
                    working_set_bytes: None,
                    private_commit_bytes: None,
                    efficiency_mode: None,
                },
            )]))
        };
        let first = sample(0, 1, 1_000);
        assert!(sampler.sample_cpu(&first).is_empty());
        assert!(Arc::ptr_eq(&sampler.previous, &first));

        let later = sample(1, 1, 10_000);
        assert!(sampler.sample_cpu(&later)[&pid] > 0.0);
        assert!(Arc::ptr_eq(&sampler.previous, &later));

        let replacement = sample(2, 2, 20_000);
        assert!(sampler.sample_cpu(&replacement).is_empty());
        assert!(Arc::ptr_eq(&sampler.previous, &replacement));

        let later_replacement = sample(3, 2, 30_000);
        assert!(sampler.sample_cpu(&later_replacement)[&pid] > 0.0);
        assert!(Arc::ptr_eq(&sampler.previous, &later_replacement));
        assert_eq!(first[&pid].cpu.cpu_time_100ns, 1_000);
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
        let status = RuntimeFeatureStatus::default();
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
        let status = RuntimeFeatureStatus::default();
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
            let rows = list.rows(&snapshot, &RuntimeFeatureStatus::default());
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
        let group = &List::default().rows(&snapshot, &RuntimeFeatureStatus::default())[0];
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
        let status = RuntimeFeatureStatus::default();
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
        let mut status = RuntimeFeatureStatus::default();
        let order = |list: &mut List, status: &RuntimeFeatureStatus| {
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
        status
            .app_suspension
            .suspended_process_instances
            .push(suspended);
        assert_eq!(order(&mut list, &status), [0, 1]);

        list.sort = Some((Column::Status, SortDirection::Descending));
        assert_eq!(order(&mut list, &status), [1, 0]);
        list.sort = Some((Column::Status, SortDirection::Ascending));
        assert_eq!(order(&mut list, &status), [0, 1]);

        snapshot.population.processes[1].creation_time = Some(suspended.1 + 1);
        list.record(Ok(snapshot));
        assert_eq!(order(&mut list, &status), [1, 0]);
        list.clear_snapshot();
        assert!(order(&mut list, &status).is_empty());
    }

    #[test]
    fn status_filter_updates_group_members_as_suspension_changes() {
        let mut list = List::default();
        list.preferences.hidden_statuses.push(Status::Suspended);
        let snapshot = grouped_fixture().expect("process fixture");
        let process = &snapshot.population.processes[0];
        let mut status = RuntimeFeatureStatus::default();
        status.app_suspension.suspended_process_instances.push((
            process.id,
            process.creation_time.expect("fixture creation time"),
        ));
        list.record(Ok(snapshot));
        list.refresh_rows(&status);
        assert_eq!(list.projection.rows.len(), 1);
        assert_eq!(list.projection.rows[0].members(), [1]);

        status.app_suspension.suspended_process_instances.clear();
        list.refresh_rows(&status);
        assert_eq!(list.projection.rows.len(), 1);
        assert_eq!(list.projection.rows[0].members(), [0, 1]);
    }

    struct Fixture {
        list: List,
        runtime: Arc<RuntimeHandle>,
        settings: SettingsEditor,
        launch_path: Option<String>,
    }

    impl App for Fixture {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            ui.column().w_fill().h_fill().children(|ui| {
                if let Some(path) = self.list.view(
                    ui,
                    &self.runtime,
                    &RuntimeFeatureStatus::default(),
                    &mut self.settings,
                ) {
                    self.launch_path = Some(path);
                }
            });
        }
    }

    fn center(bounds: cpui::accesskit::Rect) -> (f32, f32) {
        (
            ((bounds.x0 + bounds.x1) * 0.5) as f32,
            ((bounds.y0 + bounds.y1) * 0.5) as f32,
        )
    }

    struct Harness {
        surface: Offscreen,
        context: cpui::Context,
        fixture: Fixture,
    }

    impl Harness {
        fn new(width: f32, height: f32) -> Self {
            Self::with_theme(width, height, Theme::dark())
        }

        fn with_theme(width: f32, height: f32, mut theme: Theme) -> Self {
            let mut settings = crate::config::Settings::default();
            settings.general.enabled = false;
            let mut settings = SettingsEditor::with_memory_storage(settings);
            let runtime = Arc::new(RuntimeHandle::start(&settings.runtime_settings_snapshot()));
            let mut fixture = Fixture {
                list: List::default(),
                runtime,
                settings,
                launch_path: None,
            };
            fixture.list.record(grouped_fixture());
            theme.motion = 0.0;
            let mut test = Self {
                surface: Offscreen::new(width, height, 1.0).expect("create process list surface"),
                context: cpui::Context::new(theme),
                fixture,
            };
            test.frame();
            test
        }

        fn frame(&mut self) {
            self.context.frame(&mut self.surface, &mut self.fixture);
            self.context.frame(&mut self.surface, &mut self.fixture);
        }

        fn press(&mut self, key: Key) {
            self.context.input.push_key(key);
            self.frame();
        }

        fn click(&mut self) {
            self.context.input.pressed = true;
            self.frame();
            self.context.input.released = true;
            self.frame();
        }

        fn bounds(&self, role: Role, label: &str) -> Option<cpui::accesskit::Rect> {
            self.context
                .accessibility()
                .nodes
                .into_iter()
                .find_map(|(_, node)| {
                    (node.role() == role
                        && (node.label() == Some(label) || node.value() == Some(label)))
                    .then(|| node.bounds())
                    .flatten()
                })
        }

        fn focused(&self) -> Option<String> {
            let tree = self.context.accessibility();
            tree.nodes.iter().find_map(|(id, node)| {
                (*id == tree.focus)
                    .then(|| node.label().map(str::to_owned))
                    .flatten()
            })
        }

        fn move_to(&mut self, role: Role, label: &str) {
            self.context.input.pointer = Some(center(self.bounds(role, label).expect(label)));
            self.frame();
        }

        fn stop(self) {
            self.fixture
                .runtime
                .shutdown()
                .expect("stop isolated process list runtime");
        }
    }

    #[test]
    fn process_rule_details_open_at_launch_with_the_selected_exact_path() {
        let mut test = Harness::new(560.0, 470.0);
        test.move_to(Role::Label, "grouped.exe (2)");
        test.context.input.secondary = true;
        test.frame();
        test.move_to(Role::MenuItem, &t!("process_list.open_rule_details"));
        test.click();
        let title = t!("process_list.rule_details");
        let close = t!("common.close");
        let copy = t!("process_list.copy_executable_path");
        let dialog = test.bounds(Role::Dialog, &title);
        let footer = test.bounds(Role::Button, &close).expect("visible Close");
        let identity = test
            .bounds(Role::Button, &copy)
            .expect("visible executable");

        test.move_to(Role::ComboBox, &t!("process_list.priority_type"));
        test.click();
        test.move_to(Role::ListBoxOption, &t!("nav.io_priority"));
        test.click();
        assert!(test
            .bounds(Role::ComboBox, &t!("nav.io_priority"))
            .is_some());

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
            test.move_to(Role::Tab, &t!(tab));
            test.click();
            assert!(
                test.bounds(role, &t!(control)).is_some(),
                "missing {control}"
            );
            assert_eq!(test.bounds(Role::Dialog, &title), dialog);
            assert_eq!(test.bounds(Role::Button, &close), Some(footer));
            assert_eq!(test.bounds(Role::Button, &copy), Some(identity));
        }
        test.move_to(Role::Button, &t!("process_priority.at_launch_open"));
        test.click();
        assert_eq!(
            test.fixture.launch_path.as_deref(),
            Some(r"C:\Apps\grouped.exe")
        );
        assert!(!test.fixture.settings.has_unsaved_changes());
        test.stop();
    }

    #[test]
    fn process_rule_details_keep_close_visible_with_large_text() {
        let mut test = Harness::with_theme(560.0, 470.0, Theme::dark().with_text_scale(2.25));
        test.move_to(Role::Label, "grouped.exe (2)");
        test.context.input.secondary = true;
        test.frame();
        test.move_to(Role::MenuItem, &t!("process_list.open_rule_details"));
        test.click();
        let dialog = test
            .bounds(Role::Dialog, &t!("process_list.rule_details"))
            .expect("visible dialog");
        let footer = test
            .bounds(Role::Button, &t!("common.close"))
            .expect("visible Close at maximum text scaling");
        assert!(
            footer.y1 <= dialog.y1,
            "Close {footer:?}, dialog {dialog:?}"
        );
        test.move_to(Role::Button, &t!("common.close"));
        test.click();
        assert!(test
            .bounds(Role::Dialog, &t!("process_list.rule_details"))
            .is_none());
        test.stop();
    }

    #[test]
    fn process_toolbar_shows_count_in_search_and_opens_display_settings() {
        for width in [560.0, 1120.0] {
            let mut test = Harness::new(width, 470.0);
            let tree = test.context.accessibility();
            let search = t!("process_list.search_placeholder");
            let placeholder = t!("process_list.search_count_placeholder", count = 2);
            assert!(tree.nodes.iter().any(|(_, node)| {
                node.role() == Role::TextInput
                    && node.label() == Some(search.as_ref())
                    && node.placeholder() == Some(placeholder.as_ref())
            }));
            assert!(test
                .bounds(Role::Label, &t!("process_list.count", count = 2))
                .is_none());
            assert!(test
                .bounds(Role::Dialog, &t!("process_list.rule_details"))
                .is_none());

            let title = t!("process_list.settings");
            let button = test.bounds(Role::Button, &title).expect("settings button");
            assert!(button.x1 - button.x0 > button.y1 - button.y0);
            assert!(button.x1 <= f64::from(width));
            test.move_to(Role::Button, &title);
            test.click();
            let dialog = test.bounds(Role::Dialog, &title).expect("settings dialog");
            assert!(test
                .bounds(Role::Heading, &t!("process_list.display_options"))
                .is_some());
            let column_bounds = |column: Column| {
                test.bounds(Role::CheckBox, &column.label())
                    .expect("column toggle")
            };
            let pid = column_bounds(Column::Pid);
            let working_set = column_bounds(Column::WorkingSet);
            assert!(pid.x0 < working_set.x0);
            assert_eq!(pid.y0, working_set.y0);
            assert_eq!(pid.x0, column_bounds(Column::CpuTime).x0);
            assert_eq!(working_set.x0, column_bounds(Column::SharedGpuMemory).x0);
            for column in Column::ALL.into_iter().skip(1) {
                let toggle = column_bounds(column);
                assert!(toggle.x1 <= dialog.x1 && toggle.y1 <= dialog.y1);
            }
            test.move_to(Role::CheckBox, &t!("process_list.group_by_app"));
            test.click();
            assert!(!test.fixture.list.preferences.grouped);

            assert!(test.fixture.list.preferences.gpu_usage_visible());
            test.move_to(Role::CheckBox, &Column::Gpu.label());
            test.click();
            assert!(!test.fixture.list.preferences.gpu_usage_visible());

            test.move_to(Role::ComboBox, &t!("process_list.working_set_units"));
            test.click();
            assert!(test.bounds(Role::ListBoxOption, "MiB").is_some());
            test.move_to(Role::ListBoxOption, "%");
            test.click();
            assert!(test.fixture.list.preferences.memory_percentage);

            test.context.input.scroll = 220.0;
            test.frame();
            for status in Status::ALL {
                let label = t!(status.label_key());
                let bounds = test.bounds(Role::CheckBox, &label).expect("status filter");
                assert!(bounds.y1 <= dialog.y1);
            }
            let active = t!(Status::Active.label_key());
            test.move_to(Role::CheckBox, &active);
            test.click();
            assert!(test.fixture.list.projection.rows.is_empty());
            assert!(test
                .fixture
                .settings
                .persisted()
                .process_list
                .hidden_statuses
                .contains(&Status::Active));
            test.click();

            test.move_to(Role::Button, &t!("common.close"));
            test.click();
            assert!(test.bounds(Role::Dialog, &title).is_none());
            assert!(test.bounds(Role::Label, "grouped.exe (2)").is_none());

            test.move_to(Role::Label, "grouped.exe");
            test.context.input.secondary = true;
            test.frame();
            assert!(test
                .bounds(Role::MenuItem, &t!("process_list.open_rule_details"))
                .is_some());
            test.stop();
        }
    }

    #[test]
    fn process_settings_bulk_selection_keeps_name_and_restores_filtered_rows() {
        let mut test = Harness::new(560.0, 470.0);
        test.fixture.list.sort = Some((Column::Cpu, SortDirection::Descending));
        test.move_to(Role::Button, &t!("process_list.settings"));
        test.click();

        let select = t!("common.select_all");
        let deselect = t!("common.deselect_all");
        let columns = t!("process_list.columns");
        let select_columns = format!("{columns} · {select}");
        assert!(test.context.accessibility().nodes.iter().any(|(_, node)| {
            node.role() == Role::Button
                && node.label() == Some(&select_columns)
                && node.is_disabled()
        }));
        test.move_to(Role::Button, &format!("{columns} · {deselect}"));
        test.click();
        let preferences = &test.fixture.settings.persisted().process_list;
        assert_eq!(preferences.hidden_columns, Column::ALL[1..]);
        assert!(preferences.shows_column(Column::Name));
        assert_eq!(
            test.fixture.list.effective_sort(),
            (Column::Name, SortDirection::Ascending)
        );
        test.move_to(Role::Button, &select_columns);
        test.click();
        assert!(test
            .fixture
            .settings
            .persisted()
            .process_list
            .hidden_columns
            .is_empty());

        test.context.input.scroll = 960.0;
        test.frame();
        let statuses = t!("process_list.visible_statuses");
        test.move_to(Role::Button, &format!("{statuses} · {deselect}"));
        test.click();
        assert!(test.fixture.list.projection.rows.is_empty());
        assert_eq!(
            test.fixture
                .settings
                .persisted()
                .process_list
                .hidden_statuses,
            Status::ALL
        );
        test.move_to(Role::Button, &format!("{statuses} · {select}"));
        test.click();
        assert!(!test.fixture.list.projection.rows.is_empty());
        assert!(test
            .fixture
            .settings
            .persisted()
            .process_list
            .hidden_statuses
            .is_empty());
        test.stop();
    }

    #[test]
    fn process_search_keeps_the_table_and_header_when_no_rows_match() {
        use cpui::accesskit::{Action, ActionData, ActionRequest, TreeId};

        let mut test = Harness::new(560.0, 470.0);
        let search = t!("process_list.search_placeholder");
        let name = Column::Name.label();
        let empty = t!("process_list.no_filter_matches");
        let table_bounds = |test: &Harness| {
            test.context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| node.role() == Role::Table)
                .and_then(|(_, node)| node.bounds())
                .expect("process table")
        };
        let table = table_bounds(&test);
        let header = test
            .bounds(Role::ColumnHeader, &name)
            .expect("process name header");
        let search_id = test
            .context
            .accessibility()
            .nodes
            .into_iter()
            .find(|(_, node)| node.role() == Role::TextInput && node.label() == Some(&search))
            .expect("process search")
            .0;
        for query in ["missing.exe", ""] {
            assert!(test.context.accessibility_action(ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: search_id,
                data: Some(ActionData::Value(query.into())),
            }));
            test.frame();
            assert_eq!(table_bounds(&test), table);
            assert_eq!(test.bounds(Role::ColumnHeader, &name), Some(header));
            if query.is_empty() {
                assert!(test.bounds(Role::Label, &empty).is_none());
                assert!(test.bounds(Role::Label, "grouped.exe (2)").is_some());
            } else {
                let message = test
                    .bounds(Role::Label, &empty)
                    .expect("empty table message");
                assert!(message.y0 >= header.y1 && message.y1 <= table.y1);
                assert!(test.bounds(Role::Label, "grouped.exe (2)").is_none());
            }
        }
        test.stop();
    }

    #[test]
    fn process_names_share_a_disclosure_gutter() {
        for width in [560.0, 840.0] {
            let mut test = Harness::new(width, 520.0);
            let mut snapshot = grouped_fixture().expect("process fixture");
            let standalone = ProcessInfo {
                id: u32::MAX - 3,
                name: "standalone.exe".into(),
                image_path: Some(PathBuf::from(r"C:\Apps\standalone.exe")),
                ..snapshot.population.processes[0].clone()
            };
            snapshot.population.processes.push(standalone);
            test.fixture.list.record(Ok(snapshot));
            test.frame();

            let group = test
                .bounds(Role::Label, "grouped.exe (2)")
                .expect("group name");
            let standalone = test
                .bounds(Role::Label, "standalone.exe")
                .expect("standalone name");
            assert_eq!(group.x0, standalone.x0);

            test.move_to(Role::Button, &t!("process_list.expand_group"));
            test.click();

            let member = test
                .bounds(Role::Label, "grouped.exe")
                .expect("expanded member name");
            assert!(member.x0 > group.x0);
            test.stop();
        }
    }

    #[test]
    fn double_click_toggles_a_group_and_enter_opens_details() {
        for width in [560.0, 840.0] {
            let mut test = Harness::new(width, 520.0);
            test.context.input.time = Some(std::time::Instant::now());
            test.move_to(Role::Label, "grouped.exe (2)");
            test.click();
            assert!(test.fixture.list.expanded.is_empty());
            test.click();
            assert_eq!(test.fixture.list.expanded.len(), 1);

            let group = test
                .bounds(Role::Label, "grouped.exe (2)")
                .expect("group name");
            test.context.input.pointer = Some((group.x0 as f32 - NAME_GAP - 9.0, center(group).1));
            test.frame();
            test.click();
            test.click();
            assert!(test.fixture.list.expanded.is_empty());

            test.press(Key::Enter);
            assert!(test
                .bounds(Role::Dialog, &t!("process_list.rule_details"))
                .is_some());
            test.stop();
        }
    }

    #[test]
    fn process_menu_opens_from_text_and_expander_and_preserves_group_actions() {
        let mut test = Harness::new(840.0, 520.0);
        for (role, caption) in [
            (Role::Label, "grouped.exe (2)"),
            (Role::Button, t!("process_list.expand_group").as_ref()),
        ] {
            test.move_to(role, caption);
            test.context.input.secondary = true;
            test.frame();
            assert!(test.fixture.list.context.is_some());
            for (key, visible) in [
                ("process_list.stop_process_tree", true),
                ("process_list.stop_process", false),
                ("process_list.trim_memory", true),
                ("process_list.open_rule_details", true),
            ] {
                assert_eq!(
                    test.bounds(Role::MenuItem, &t!(key)).is_some(),
                    visible,
                    "{key}"
                );
            }
            test.press(Key::Escape);
            assert!(test.fixture.list.context.is_none());
        }
        test.stop();
    }

    #[test]
    fn process_menu_fades_in_at_a_fixed_position_and_dismisses_immediately() {
        use std::time::{Duration, Instant};

        for motion in [0.0, 0.1] {
            let mut test = Harness::new(840.0, 520.0);
            let mut theme = Theme::dark();
            theme.motion = motion;
            test.context = cpui::Context::new(theme);
            let start = Instant::now();
            test.context.input.time = Some(start);
            test.surface.invalidate();
            test.frame();
            test.move_to(Role::Label, "grouped.exe (2)");
            test.context.input.time = Some(start + Duration::from_millis(16));
            test.context.input.secondary = true;
            test.frame();

            let label = t!("process_list.open_rule_details");
            let bounds = test.bounds(Role::MenuItem, &label).expect("entering item");
            let pixel = |surface: &Offscreen| {
                let snapshot = surface.snapshot();
                let (_, y) = center(bounds);
                snapshot.pixels[y as usize * snapshot.width as usize + bounds.x1 as usize - 8]
            };
            let entering = pixel(&test.surface);
            for tick in 2..=16 {
                test.context.input.time = Some(start + Duration::from_millis(16 * tick));
                test.frame();
            }
            assert_eq!(test.bounds(Role::MenuItem, &label), Some(bounds));
            assert_eq!(entering != pixel(&test.surface), motion > 0.0);

            test.press(Key::Escape);
            assert!(test.bounds(Role::MenuItem, &label).is_none());
            test.stop();
        }
    }

    #[test]
    fn process_menu_keyboard_cascade_at_compact_size_and_dismissal() {
        let mut test = Harness::new(560.0, 470.0);
        let advanced = &test.fixture.settings.global().advanced;
        assert!(!advanced.show_advanced_controls);
        let priority = t!("nav.priority_control");
        let process_priority = t!(actions::priority_label(Kind::Process));
        let efficiency = t!("process_list.efficiency_mode");
        test.move_to(Role::Label, "grouped.exe (2)");
        test.click();
        test.press(Key::Space);
        assert!(!test.fixture.list.expanded.is_empty());
        let selected = test.fixture.list.selected.clone();
        test.context.input.secondary = true;
        test.frame();
        assert_ne!(test.focused().as_deref(), Some(efficiency.as_ref()));
        test.press(Key::Down);
        assert_eq!(test.focused().as_deref(), Some(efficiency.as_ref()));
        assert!(test.fixture.list.selected == selected);
        let suspend = t!("process_list.suspend_process");
        let (_, suspend) = test
            .context
            .accessibility()
            .nodes
            .into_iter()
            .find(|(_, node)| {
                node.role() == Role::MenuItem && node.label() == Some(suspend.as_ref())
            })
            .expect("Suspend in the default context menu");
        assert!(suspend.is_disabled());
        test.press(Key::Escape);

        test.context
            .input
            .shortcuts
            .push(Shortcut::new(Key::F10).shift());
        test.frame();
        assert_eq!(test.focused().as_deref(), Some(efficiency.as_ref()));
        test.press(Key::Tab);
        assert_eq!(test.focused().as_deref(), Some(priority.as_ref()));
        test.context.input.shift = true;
        test.press(Key::Tab);
        test.context.input.shift = false;
        assert_eq!(test.focused().as_deref(), Some(efficiency.as_ref()));
        test.press(Key::Down);
        assert_eq!(test.focused().as_deref(), Some(priority.as_ref()));
        test.press(Key::Enter);
        assert_eq!(test.focused().as_deref(), Some(process_priority.as_ref()));
        test.press(Key::Right);
        let values = test
            .context
            .accessibility()
            .nodes
            .into_iter()
            .filter_map(|(_, node)| {
                (node.role() == Role::MenuItem && node.value().is_some())
                    .then(|| node.bounds())
                    .flatten()
            })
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
        assert!(test.bounds(Role::MenuItem, &advanced_value).is_none());
        test.fixture.settings.edit_global(|settings| {
            settings.advanced.expose_all_priority_values = true;
        });
        test.surface.invalidate();
        test.frame();
        assert!(test.bounds(Role::MenuItem, &advanced_value).is_some());

        test.press(Key::Left);
        assert_eq!(test.focused().as_deref(), Some(process_priority.as_ref()));
        test.press(Key::Left);
        assert_eq!(test.focused().as_deref(), Some(priority.as_ref()));
        test.press(Key::Escape);
        test.press(Key::Delete);
        assert!(test
            .bounds(Role::Button, &t!("process_list.stop_process"))
            .is_some());
        assert!(test
            .bounds(Role::Button, &t!("process_list.stop_process_tree"))
            .is_none());
        test.press(Key::Escape);

        test.fixture.list.request_context_menu();
        test.surface.invalidate();
        test.frame();
        assert!(test.fixture.list.context.is_some());
        test.move_to(Role::MenuItem, &priority);
        test.move_to(Role::MenuItem, &process_priority);
        assert!(test
            .context
            .accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.role() == Role::MenuItem && node.value().is_some()));
        test.context.input.pointer = Some((555.0, 465.0));
        test.context.input.pressed = true;
        test.frame();
        assert!(test.fixture.list.context.is_none());
        test.stop();
    }

    #[test]
    fn open_audio_menu_refreshes_permissions_for_the_same_process() {
        let mut test = Harness::new(560.0, 470.0);
        test.fixture.settings.edit_global(|settings| {
            settings.process_list.hidden_statuses.clear();
            settings
                .advanced
                .process_guard
                .set_enabled("audiodg.exe", false);
        });
        test.fixture.settings.save().expect("save disabled guard");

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
        let disabled = |test: &Harness, label: &str| {
            test.context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| node.role() == Role::MenuItem && node.label() == Some(label))
                .expect("context menu item")
                .1
                .is_disabled()
        };
        let priority = t!("nav.priority_control");
        let efficiency = t!("process_list.efficiency_mode");
        let suspend = t!("process_list.suspend_process");
        test.fixture.list.record(audio(false, 1));
        test.frame();
        test.move_to(Role::Label, "audiodg.exe");
        test.context.input.secondary = true;
        test.frame();
        assert!(disabled(&test, &priority));
        assert!(disabled(&test, &efficiency));

        test.fixture.list.record(audio(true, 1));
        test.frame();
        assert!(!disabled(&test, &priority));
        assert!(!disabled(&test, &efficiency));
        assert!(disabled(&test, &suspend));

        test.fixture.list.record(audio(false, 1));
        test.frame();
        assert!(disabled(&test, &priority));

        test.fixture.list.record(audio(true, 2));
        test.frame();
        assert!(disabled(&test, &priority));
        test.stop();
    }

    #[test]
    fn process_menu_keyboard_reveals_a_scrolled_off_row_before_opening() {
        let mut test = Harness::new(560.0, 470.0);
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
        test.fixture.list.record(Ok(snapshot));
        test.surface.invalidate();
        test.frame();
        let name = "grouped.exe (2)";
        test.move_to(Role::Label, name);
        test.context.input.secondary = true;
        test.frame();
        test.press(Key::Escape);
        test.context.input.scroll = 1800.0;
        test.frame();
        assert!(test.bounds(Role::Label, name).is_none());

        test.fixture.list.request_context_menu();
        test.surface.invalidate();
        test.frame();
        assert!(test.fixture.list.context.is_none());
        assert!(test.bounds(Role::Label, name).is_some());

        test.fixture.list.request_context_menu();
        test.surface.invalidate();
        test.frame();
        assert!(test.fixture.list.context.is_some());
        test.press(Key::Escape);

        test.move_to(Role::Label, name);
        test.context.input.scroll_x = 320.0;
        test.frame();
        let hidden_name = test
            .bounds(Role::Label, name)
            .expect("retained process row");
        assert!(hidden_name.x1 < 0.0);

        test.fixture.list.request_context_menu();
        test.surface.invalidate();
        test.frame();
        assert!(test.fixture.list.context.is_none());
        test.fixture.list.request_context_menu();
        test.surface.invalidate();
        test.frame();
        assert!(test.fixture.list.context.is_some());
        test.stop();
    }
}
