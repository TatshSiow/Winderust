use super::{dashboard, icons, notifications, process_list, ReadRequest, ReaderState, Reading};
use crate::application::SettingsEditor;
use crate::config::{AppLanguage, AppThemeMode, Settings};
use cpui::{App, Appearance, Locale, Options, Ui};
use rust_i18n::t;

struct Preview {
    dashboard: dashboard::Dashboard,
    process_list: process_list::ProcessList,
    process_reader: ReaderState,
    metrics_reader: ReaderState,
    settings_unavailable: bool,
}

impl Preview {
    fn refresh(&mut self, ui: &mut Ui<'_>) {
        if let Some(Reading::Metrics(sample)) =
            self.metrics_reader.refresh(ui, ReadRequest::Metrics, None)
        {
            self.dashboard.record(sample);
        }
        if let Some(Reading::Preview(processes)) =
            self.process_reader.refresh(ui, ReadRequest::Preview, None)
        {
            self.process_list.record(processes);
        }
    }
}

impl App for Preview {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if std::mem::take(&mut self.settings_unavailable) {
            notifications::warning(ui, t!("read_only_preview.settings_unavailable"));
        }
        self.refresh(ui);
        ui.column().w_fill().h_fill().p(20).gap(12).children(|ui| {
            self.dashboard.view(ui);
            ui.heading(t!("process_list.title"));
            self.process_list.view(ui);
        });
    }
}

pub(crate) fn run_preview() -> Result<(), cpui::Error> {
    let settings = SettingsEditor::saved_general();
    let settings_unavailable = settings.is_err();
    let settings = settings.unwrap_or_else(|_| Settings::default().general);
    rust_i18n::set_locale(settings.language.locale());
    let locale = match settings.language {
        AppLanguage::English => Locale::en(),
        AppLanguage::ZhTw => Locale::zh_tw(),
    };
    let appearance = match settings.theme_mode {
        AppThemeMode::System => Appearance::System,
        AppThemeMode::Light => Appearance::Light,
        AppThemeMode::Dark | AppThemeMode::Amoled => Appearance::Dark,
    };
    let title = format!("{} · {}", t!("app.name"), t!("read_only_preview.label"));

    let mut options = Options::new(title)
        .size(1040, 700)
        .min_size(520, 420)
        .locale(locale)
        .appearance(appearance);
    if let Some(logo) = icons::APP_LOGO.as_ref() {
        options = options.icon(logo.clone());
    }
    cpui::run(
        options,
        Preview {
            dashboard: dashboard::Dashboard::default(),
            process_list: process_list::ProcessList::default(),
            process_reader: ReaderState::Parked,
            metrics_reader: ReaderState::Parked,
            settings_unavailable,
        },
    )
}
