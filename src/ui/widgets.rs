use std::fmt::Display;

use cpui::{accesskit::Role, Color, Container, CursorIcon, Motion, Response, Sizing, Theme, Ui};
use rust_i18n::t;

use crate::{backend::power_source::PowerSourceStatus, config::PowerSourceProfile};

pub(super) fn reveal_progress(ui: &mut Ui<'_>, key: &'static str, visible: bool) -> f32 {
    reveal_progress_with_exit(ui, key, visible, Motion::new(0.0))
}

pub(super) fn reveal_progress_with_exit(
    ui: &mut Ui<'_>,
    key: &'static str,
    visible: bool,
    exit: Motion,
) -> f32 {
    let motion = if visible {
        Motion::new(0.167).cubic_bezier(0.0, 0.0, 0.0, 1.0)
    } else {
        exit
    };
    visibility_progress(ui, key, visible, motion)
}

pub(super) fn visibility_progress(
    ui: &mut Ui<'_>,
    key: &'static str,
    visible: bool,
    motion: Motion,
) -> f32 {
    if !ui.local_mut(key, || false, |seeded| std::mem::replace(seeded, true)) {
        ui.animate_with(key, 0.0, Motion::new(0.0));
    }
    ui.animate_with(key, if visible { 1.0 } else { 0.0 }, motion)
}

/// Returns the dialog action and whether the closed dialog has finished painting.
pub(super) fn stateful_dialog<'a, R>(
    ui: &mut Ui<'a>,
    key: &str,
    title: impl Display,
    content: impl FnOnce(&mut Ui<'a>, bool) -> R,
) -> (Option<R>, bool) {
    let mut painted = false;
    let action = ui.dialog(key).title(title).children(|ui| {
        painted = true;
        let open = ui.is_dialog_open(key);
        content(ui, open)
    });
    (action, !painted && !ui.is_dialog_open(key))
}

pub(super) fn dialog_footer<'a, R>(ui: &mut Ui<'a>, content: impl FnOnce(&mut Ui<'a>) -> R) -> R {
    ui.row().w_fill().gap(8).justify_end().children(content)
}

pub(super) fn confirmation_footer(
    ui: &mut Ui<'_>,
    confirm: impl Display,
    enabled: bool,
) -> (bool, bool) {
    dialog_footer(ui, |ui| {
        let cancel = ui.button(t!("common.cancel")).outline().clicked();
        let confirm = ui.button(confirm).primary().disabled(!enabled).clicked();
        (cancel, confirm)
    })
}

pub(super) fn table_settings_dialog<'a>(
    ui: &mut Ui<'a>,
    key: &str,
    title: impl Display,
    body: impl FnOnce(&mut Ui<'a>),
) {
    ui.dialog(key).title(title).children(|ui| {
        // Reserve room for the frame, scaled title, and fixed Close footer.
        let chrome_height = 104.0 + 56.0 * ui.theme().text_scale;
        let viewport = (ui.window_size().1 - chrome_height).clamp(120.0, 520.0);
        ui.scroll().w_fill().max_h(viewport).gap(8).children(body);
        if dialog_footer(ui, |ui| ui.button(t!("common.close")).outline().clicked()) {
            ui.close_dialog(key);
        }
    });
}

pub(super) fn table_settings_grid<'u, 'a>(ui: &'u mut Ui<'a>) -> Container<'u, 'a> {
    ui.grid(210.0 * ui.theme().text_scale).w_fill().gap(8)
}

pub(super) enum BulkSelection {
    All,
    None,
}

pub(super) fn table_settings_bulk_heading(
    ui: &mut Ui<'_>,
    heading: &str,
    selected: usize,
    total: usize,
) -> Option<BulkSelection> {
    ui.flow()
        .w_fill()
        .gap(8)
        .items_center()
        .justify_end()
        .children(|ui| {
            ui.text(heading)
                .w_fill()
                .font_semibold()
                .aria_role(Role::Heading)
                .aria_label(heading);
            ui.row().gap(8).children(|ui| {
                let select_all = t!("common.select_all");
                let select = ui
                    .button(&select_all)
                    .aria_label(format!("{heading} · {select_all}"))
                    .small()
                    .outline()
                    .disabled(selected == total)
                    .clicked();
                let deselect_all = t!("common.deselect_all");
                let deselect = ui
                    .button(&deselect_all)
                    .aria_label(format!("{heading} · {deselect_all}"))
                    .small()
                    .outline()
                    .disabled(selected == 0)
                    .clicked();
                if select {
                    Some(BulkSelection::All)
                } else if deselect {
                    Some(BulkSelection::None)
                } else {
                    None
                }
            })
        })
}

pub(super) fn table_settings_select_width(ui: &Ui<'_>) -> f32 {
    144.0 * ui.theme().text_scale.min(1.5)
}

pub(super) fn rule_editor_buttons(ui: &mut Ui<'_>, key: &str, valid: bool, editing: bool) -> bool {
    let label = if editing {
        "common.save"
    } else {
        "common.add_rule"
    };
    let (cancel, save) = confirmation_footer(ui, t!(label), valid);
    if cancel || save {
        ui.close_dialog(key);
    }
    save
}

pub(super) const CARD_RADIUS: i32 = 10;

pub(super) fn setting_row<'a, R>(
    ui: &mut Ui<'a>,
    label: &str,
    help: Option<&str>,
    control: impl FnOnce(&mut Ui<'a>) -> R,
) -> R {
    ui.row()
        .w_fill()
        .min_h(40)
        .gap(12)
        .items_center()
        .children(|ui| {
            ui.column().w_fill().gap(4).children(|ui| {
                ui.text(label).font_medium();
                if let Some(help) = help {
                    ui.text(help).text_size(13).muted();
                }
            });
            control(ui)
        })
}

pub(super) fn settings_card<'u, 'a>(ui: &'u mut Ui<'a>) -> Container<'u, 'a> {
    ui.card()
        .p(16)
        .gap(12)
        .rounded(CARD_RADIUS)
        .shadow(0, 0, Color::hex(0).alpha(0.0))
}

pub(super) struct CardDisclosure<'key> {
    key: &'key str,
    open: bool,
    progress: f32,
    body_height: Option<f32>,
}

impl<'key> CardDisclosure<'key> {
    pub(super) fn new(ui: &mut Ui<'_>, key: &'key str, open: bool) -> Self {
        let body_height = ui.local(("card-body-height", key), || None::<f32>);
        // Measure a previously closed body before starting the chevron and height transition.
        let ready = body_height != Some(0.0) || ui.theme().motion == 0.0;
        let motion = Motion::new(0.167);
        let progress = ui.animate_with(("card-disclosure", key), f32::from(open && ready), motion);
        Self {
            key,
            open,
            progress,
            body_height,
        }
    }

    pub(super) fn button(&self, ui: &mut Ui<'_>, label: &str) -> Response {
        let theme = ui.theme();
        let size = theme.font_size + 2.0;
        let center = size * 0.5;
        let (sin, cos) = (self.progress * std::f32::consts::PI).sin_cos();
        let at = |x: f32, y: f32| (center + x * cos - y * sin, center + x * sin + y * cos);
        let shoulder = size / 4.0;
        let rise = size / 8.0;
        let stroke = size / 12.0;
        ui.stack()
            .center()
            .rounded(theme.radius)
            .hover(|style| style.bg(theme.muted))
            .active(|style| style.bg(theme.muted.mix(theme.foreground, 0.06)))
            .children(|ui| {
                ui.canvas(size, size).paint(|painter| {
                    let tip = at(0.0, rise);
                    painter.line(at(-shoulder, -rise), tip, stroke, theme.foreground);
                    painter.line(tip, at(shoulder, -rise), stroke, theme.foreground);
                });
                ui.button("")
                    .aria_label(label)
                    .tooltip(label)
                    .link()
                    .w(theme.control_height)
                    .response()
            })
    }

    pub(super) fn body(self, ui: &mut Ui<'_>, open: bool, content: impl FnOnce(&mut Ui<'_>)) {
        let progress = if ui.theme().motion > 0.0 {
            self.progress
        } else {
            f32::from(open)
        };
        if self.open != open || (open && progress == 0.0) {
            ui.request_repaint();
        }
        let key = ("card-body-height", self.key);
        if !open && progress <= 0.0 {
            if self.body_height != Some(0.0) {
                ui.local_mut(key, || Some(0.0), |height| *height = Some(0.0));
            }
            return;
        }

        let height = self.body_height.unwrap_or_default();
        // Measure the full body inside the clip, including content outside the viewport.
        let bounds = ui
            .column()
            .w_fill()
            .gap(0)
            .when(progress < 1.0, |clip| {
                clip.h(height * progress).overflow_hidden()
            })
            .children(|ui| {
                ui.column().w_fill().gap(0).children_with_response(|ui| {
                    ui.column()
                        .w_fill()
                        .gap(0)
                        .disabled(!open)
                        .children(content);
                })
            })
            .1
            .rect();
        let measured = (bounds.h > 0.0).then_some(bounds.h);
        if bounds.w > 0.0 && measured != self.body_height {
            ui.local_mut(key, || measured, |height| *height = measured);
        }
    }
}

pub(super) fn settings_section<'a, R>(
    ui: &mut Ui<'a>,
    label: &str,
    body: impl FnOnce(&mut Ui<'a>) -> R,
) -> R {
    ui.column().w_fill().gap(8).children(|ui| {
        settings_heading(ui, label);
        body(ui)
    })
}

pub(super) fn settings_heading(ui: &mut Ui<'_>, label: &str) {
    ui.text(label)
        .font_semibold()
        .aria_role(Role::Heading)
        .aria_label(label);
}

pub(super) fn uses_contrast_palette(theme: &Theme) -> bool {
    // The Windows contrast palette uses window text for neutral control borders.
    theme.border == theme.foreground
}

pub(super) fn with_switch_theme<'a, R>(ui: &mut Ui<'a>, draw: impl FnOnce(&mut Ui<'a>) -> R) -> R {
    let mut theme = ui.theme();
    if uses_contrast_palette(&theme) {
        // CPUI always paints a white thumb on an unchecked switch.
        theme.border_strong = Color::hex(0x666666);
        theme.muted_foreground = Color::hex(0x767676);
        ui.with_theme(theme, draw)
    } else {
        draw(ui)
    }
}

pub(super) fn row_switch(ui: &mut Ui<'_>, value: &mut bool, label: &str) -> bool {
    with_switch_theme(ui, |ui| ui.switch(value, "").aria_label(label).changed())
}

pub(super) fn toggle_card(ui: &mut Ui<'_>, value: &mut bool, label: &str, help: Option<&str>) {
    let theme = ui.theme();
    let (_, card) = settings_card(ui)
        .hover(|style| style.bg(theme.muted))
        .active(|style| style.bg(theme.muted.mix(theme.foreground, 0.06)))
        .children_with_response(|ui| {
            setting_row(ui, label, help, |ui| {
                row_switch(ui, value, label);
            });
        });
    if card.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    if card.clicked() {
        *value = !*value;
    }
}

pub(super) fn toggle(ui: &mut Ui<'_>, value: &mut bool, label: &str, help: Option<&str>) {
    let help = help.map(|key| t!(key));
    let title = t!(label);
    setting_row(ui, &title, help.as_deref(), |ui| {
        row_switch(ui, value, &title);
    });
}

pub(super) fn preset_select<V: Clone + PartialEq>(
    ui: &mut Ui<'_>,
    label: &str,
    fallback: &str,
    width: impl Into<Sizing>,
    mut selected: Option<V>,
    choices: &[(Option<V>, impl std::fmt::Display)],
) -> Option<V> {
    ui.stack().w(width).children(|ui| {
        let unmatched = selected.is_none();
        let changed = ui
            .select(&mut selected, choices)
            .w_fill()
            .aria_label(label)
            .when(unmatched, |select| select.aria_value(fallback))
            .changed();
        if selected.is_none() {
            // shortcut: CPUI Select has no placeholder, remove this label when it supports one.
            let theme = ui.theme();
            ui.row()
                .w_fill()
                .h(theme.control_height)
                .pl(theme.spacing * 1.5)
                .pr(theme.spacing * 1.5 + 18.0)
                .items_center()
                .children(|ui| {
                    ui.text(fallback).muted().truncate();
                });
        }
        if changed {
            ui.request_repaint();
            selected
        } else {
            None
        }
    })
}

pub(super) fn tab_theme(ui: &Ui<'_>) -> Theme {
    let mut theme = ui.theme();
    theme.shadow = theme.shadow.alpha(0.0);
    if !uses_contrast_palette(&theme) {
        theme.surface = selection_surface(theme);
    }
    theme
}

pub(super) fn selection_surface(theme: Theme) -> Color {
    if uses_contrast_palette(&theme) {
        // Windows contrast themes pair window text with the window color.
        theme.muted
    } else {
        theme.surface.mix(theme.accent, 0.14)
    }
}

pub(super) fn tab_bar<T: Clone + PartialEq>(
    ui: &mut Ui<'_>,
    selected: &mut T,
    tabs: &[(T, impl Display)],
) -> Response {
    ui.with_theme(tab_theme(ui), |ui| ui.tabs(selected, tabs).response())
}

pub(super) fn editor_tabs<T: Clone + PartialEq>(
    ui: &mut Ui<'_>,
    selected: &mut T,
    tabs: &[(T, impl std::fmt::Display)],
    compact: bool,
) {
    if compact {
        ui.select(selected, tabs).aria_label(t!("nav.feature_view"));
    } else {
        tab_bar(ui, selected, tabs);
    }
}

pub(super) fn tab_label(label: impl std::fmt::Display, invalid: bool) -> String {
    if invalid {
        format!("{label} ❗")
    } else {
        label.to_string()
    }
}

pub(super) fn editor_tabs_with_errors<T: Clone + PartialEq>(
    ui: &mut Ui<'_>,
    selected: &mut T,
    tabs: &[(T, impl std::fmt::Display)],
    compact: bool,
    invalid: impl Fn(&T) -> bool,
) {
    if tabs.iter().any(|(tab, _)| invalid(tab)) {
        // CPUI's native tabs use text labels and retain keyboard and screen-reader selection.
        let labels: Vec<_> = tabs
            .iter()
            .map(|(tab, label)| (tab.clone(), tab_label(label, invalid(tab))))
            .collect();
        editor_tabs(ui, selected, &labels, compact);
    } else {
        editor_tabs(ui, selected, tabs, compact);
    }
}

pub(super) fn rule_editor_tabs<T: Copy + PartialEq, R>(
    ui: &mut Ui<'_>,
    selected: &mut T,
    tabs: &[(T, impl Display)],
    body_height: impl Into<Sizing>,
    invalid: impl Fn(&T) -> bool,
    body: impl FnOnce(&mut Ui<'_>, T) -> R,
) -> R {
    if tabs.len() > 1 {
        editor_tabs_with_errors(ui, selected, tabs, false, invalid);
    }
    let key = tabs.iter().position(|(tab, _)| tab == selected);
    ui.key(key, |ui| {
        ui.scroll()
            .w_fill()
            .h(body_height)
            .gap(8)
            .scrollbar_gutter()
            .children(|ui| body(ui, *selected))
    })
}

pub(super) fn rule_editor_body_height(ui: &Ui<'_>) -> f32 {
    (ui.window_size().1 - 248.0).clamp(100.0, 400.0)
}

pub(super) fn power_profile_control(
    ui: &mut Ui<'_>,
    profile: &mut PowerSourceProfile,
    compact: bool,
    invalid: [bool; 2],
    status: PowerSourceStatus,
) {
    if status.no_system_battery {
        *profile = PowerSourceProfile::PluggedIn;
    }
    let plugged_in = status
        .plugged_in
        .filter(|&on_ac| on_ac || !status.no_system_battery);
    if compact {
        let profiles = power_profile_options(plugged_in, invalid);
        let width = (144.0 * ui.theme().text_scale).min(ui.window_size().0 * 0.35);
        ui.select(profile, &profiles)
            .w(width)
            .when(status.no_system_battery, |select| {
                select.disabled_options(&[PowerSourceProfile::OnBattery])
            })
            .aria_label(power_profile_label(plugged_in));
    } else {
        power_profile_tabs(ui, profile, plugged_in, invalid, status.no_system_battery);
    }
}

fn power_profile_tabs(
    ui: &mut Ui<'_>,
    profile: &mut PowerSourceProfile,
    plugged_in: Option<bool>,
    invalid: [bool; 2],
    no_system_battery: bool,
) {
    let profiles = power_profile_options(None, invalid);
    let width = (240.0 * ui.theme().text_scale).min((ui.window_size().0 - 96.0).max(0.0));
    ui.row().w(width).children(|ui| {
        ui.with_theme(tab_theme(ui), |ui| {
            ui.segmented(profile)
                .aria_label(power_profile_label(plugged_in))
                .w_fill()
                .children(|group| {
                    for (choice, label) in profiles {
                        let live = plugged_in == Some(choice == PowerSourceProfile::PluggedIn);
                        group
                            .item(choice, label)
                            .disabled(no_system_battery && choice == PowerSourceProfile::OnBattery)
                            .when(live, |item| item.badge("•"));
                    }
                });
        });
    });
}

fn power_profile_label(plugged_in: Option<bool>) -> String {
    let editing = t!("power_source.editing_profile");
    let Some(on_ac) = plugged_in else {
        return editing.into_owned();
    };
    let power_source = t!(if on_ac {
        "power_source.plugged_in"
    } else {
        "power_source.on_battery"
    });
    format!(
        "{editing} · {}",
        t!("power_source.live_status", source = power_source)
    )
}

pub(super) fn power_profile_options(
    plugged_in: Option<bool>,
    invalid: [bool; 2],
) -> [(PowerSourceProfile, String); 2] {
    [
        (
            PowerSourceProfile::PluggedIn,
            t!("power_source.plugged_in"),
            true,
        ),
        (
            PowerSourceProfile::OnBattery,
            t!("power_source.on_battery"),
            false,
        ),
    ]
    .map(|(profile, label, source)| {
        let indicator = if plugged_in == Some(source) {
            " •"
        } else {
            ""
        };
        let index = usize::from(profile == PowerSourceProfile::OnBattery);
        (
            profile,
            tab_label(format_args!("{label}{indicator}"), invalid[index]),
        )
    })
}

#[cfg(test)]
mod tests {
    use cpui::Theme;
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn battery_profile_is_disabled_only_when_windows_confirms_no_battery() {
        use PowerSourceProfile::{OnBattery, PluggedIn};

        struct Profiles {
            selected: PowerSourceProfile,
            compact: bool,
            status: PowerSourceStatus,
        }

        impl cpui::App for Profiles {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                power_profile_control(
                    ui,
                    &mut self.selected,
                    self.compact,
                    [false; 2],
                    self.status,
                );
            }
        }

        let label = t!("power_source.on_battery");
        for compact in [false, true] {
            let mut theme = Theme::dark();
            theme.motion = 0.0;
            let mut context = cpui::Context::new(theme);
            let mut surface = cpui::Offscreen::new(560.0, 220.0, 1.0).unwrap();
            let mut profiles = Profiles {
                selected: PluggedIn,
                compact,
                status: PowerSourceStatus::default(),
            };
            let role = if compact {
                Role::ListBoxOption
            } else {
                Role::RadioButton
            };
            let control = |context: &cpui::Context, role, label: Option<&str>| {
                context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find(|(_, node)| {
                        node.role() == role && label.is_none_or(|label| node.label() == Some(label))
                    })
                    .map(|(_, node)| node)
                    .expect("power source control")
            };
            let click = |context: &mut cpui::Context,
                         surface: &mut cpui::Offscreen,
                         profiles: &mut Profiles,
                         node: cpui::accesskit::Node| {
                let bounds = node.bounds().expect("visible power source control");
                context.input.pointer = Some((
                    ((bounds.x0 + bounds.x1) / 2.0) as f32,
                    ((bounds.y0 + bounds.y1) / 2.0) as f32,
                ));
                (context.input.pressed, context.input.down) = (true, true);
                context.frame(surface, profiles);
                (context.input.released, context.input.down) = (true, false);
                context.frame(surface, profiles);
            };
            for (status, expected) in [
                (PowerSourceStatus::default(), OnBattery),
                (
                    PowerSourceStatus {
                        plugged_in: Some(true),
                        no_system_battery: true,
                        ..PowerSourceStatus::default()
                    },
                    PluggedIn,
                ),
            ] {
                profiles.status = status;
                context.frame(&mut surface, &mut profiles);
                if compact {
                    let select = control(&context, Role::ComboBox, None);
                    click(&mut context, &mut surface, &mut profiles, select);
                }
                let battery = control(&context, role, Some(&label));
                assert_eq!(battery.is_disabled(), status.no_system_battery);
                click(&mut context, &mut surface, &mut profiles, battery);
                assert_eq!(profiles.selected, expected);
                if compact && status.no_system_battery {
                    assert!(control(&context, role, Some(&label)).is_disabled());
                    context.input.push_key(cpui::Key::Escape);
                    context.frame(&mut surface, &mut profiles);
                    assert!(!context
                        .accessibility()
                        .nodes
                        .iter()
                        .any(|(_, node)| node.role() == role));
                }
            }
        }
    }

    #[test]
    fn live_power_source_marks_only_the_matching_profile() {
        for (source, expected) in [
            (Some(true), [true, false]),
            (Some(false), [false, true]),
            (None, [false, false]),
        ] {
            assert_eq!(
                power_profile_options(source, [false; 2]).map(|(_, label)| label.ends_with('•')),
                expected
            );
        }
        let labels = power_profile_options(Some(true), [false; 2]);
        let invalid = power_profile_options(Some(true), [false, true]);
        assert_eq!(invalid[0], labels[0]);
        assert_eq!(invalid[1].0, labels[1].0);
        assert_eq!(invalid[1].1, tab_label(&labels[1].1, true));
    }

    #[test]
    fn power_source_tabs_keep_bounds_while_the_live_source_changes() {
        use PowerSourceProfile::{OnBattery, PluggedIn};

        struct ProfileTabs {
            selected: PowerSourceProfile,
            source: Option<bool>,
        }

        impl cpui::App for ProfileTabs {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                power_profile_control(
                    ui,
                    &mut self.selected,
                    false,
                    [false; 2],
                    PowerSourceStatus {
                        plugged_in: self.source,
                        ..PowerSourceStatus::default()
                    },
                );
            }
        }

        let choices = [
            (PluggedIn, t!("power_source.plugged_in")),
            (OnBattery, t!("power_source.on_battery")),
        ];
        let mut theme = cpui::Theme::dark();
        theme.motion = 0.0;
        let mut context = cpui::Context::new(theme);
        let mut surface = cpui::Offscreen::new(560.0, 120.0, 1.0).expect("profile tabs surface");
        let mut baseline = None;
        for (source, selected) in [
            (Some(true), PluggedIn),
            (Some(true), OnBattery),
            (Some(false), OnBattery),
            (Some(false), PluggedIn),
            (None, PluggedIn),
        ] {
            let mut app = ProfileTabs { selected, source };
            surface.invalidate();
            context.frame(&mut surface, &mut app);
            let tree = context.accessibility();
            let bounds = choices.each_ref().map(|(profile, label)| {
                let tab = tree
                    .nodes
                    .iter()
                    .map(|(_, node)| node)
                    .find(|node| {
                        node.role() == Role::RadioButton && node.label() == Some(label.as_ref())
                    })
                    .expect("profile segment with its plain label");
                assert_eq!(
                    tab.toggled(),
                    Some(if *profile == selected {
                        cpui::accesskit::Toggled::True
                    } else {
                        cpui::accesskit::Toggled::False
                    })
                );
                assert_eq!(
                    tab.description()
                        .filter(|description| !description.is_empty()),
                    source
                        .filter(|&on_ac| on_ac == (*profile == PluggedIn))
                        .map(|_| "•")
                );
                tab.bounds().expect("visible profile tab")
            });
            assert_eq!(bounds, *baseline.get_or_insert(bounds));

            if let Some(plugged_in) = source {
                let label = &choices[usize::from(!plugged_in)].1;
                let expected = t!("power_source.live_status", source = label);
                assert!(tree.nodes.iter().any(|(_, node)| {
                    node.role() == Role::RadioGroup
                        && node
                            .label()
                            .is_some_and(|label| label.ends_with(expected.as_ref()))
                }));
            }
        }
    }

    #[test]
    fn card_disclosure_reveals_its_body_and_disables_it_while_closing() {
        use cpui::accesskit::{Action, ActionRequest, TreeId};

        struct Fixture(bool);

        impl cpui::App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                settings_card(ui).gap(0).children(|ui| {
                    let disclosure = CardDisclosure::new(ui, "disclosure-test", self.0);
                    if disclosure.button(ui, "Details").clicked() {
                        self.0 = !self.0;
                    }
                    disclosure.body(ui, self.0, |ui| {
                        ui.column().h(96).children(|ui| {
                            ui.button("Body action");
                        });
                    });
                });
                ui.button("After card");
            }
        }

        for motion in [0.0, 0.1] {
            let mut theme = Theme::dark();
            theme.motion = motion;
            let mut fixture = Fixture(false);
            let mut context = cpui::Context::new(theme);
            let mut surface = cpui::Offscreen::new(420.0, 320.0, 1.0).expect("card surface");
            let start = Instant::now();
            let mut frame = |context: &mut cpui::Context, fixture: &mut Fixture, tick: u64| {
                context.input.time = Some(start + Duration::from_millis(16 * tick));
                surface.invalidate();
                context.frame(&mut surface, fixture)
            };
            let button =
                |context: &cpui::Context, label| {
                    context.accessibility().nodes.into_iter().find(|(_, node)| {
                        node.role() == Role::Button && node.label() == Some(label)
                    })
                };
            let position = |context: &cpui::Context, label| {
                button(context, label)
                    .and_then(|(_, node)| node.bounds())
                    .unwrap()
            };
            let click = |context: &mut cpui::Context| {
                assert!(context.accessibility_action(ActionRequest {
                    action: Action::Click,
                    target_tree: TreeId::ROOT,
                    target_node: button(context, "Details").unwrap().0,
                    data: None,
                }));
            };

            frame(&mut context, &mut fixture, 0);
            let collapsed = position(&context, "After card").y0;
            let header = position(&context, "Details");
            click(&mut context);
            let mut previous = collapsed;
            let mut steps = 0;
            for tick in 1..=15 {
                frame(&mut context, &mut fixture, tick);
                assert_eq!(position(&context, "Details"), header);
                let next = position(&context, "After card").y0;
                assert!(next >= previous);
                if motion > 0.0 {
                    assert!(
                        next - previous <= 35.0,
                        "opening frame {tick} jumped from {previous} to {next}"
                    );
                }
                steps += usize::from(next > previous);
                previous = next;
            }
            assert_eq!(previous - collapsed, 96.0);
            if motion > 0.0 {
                assert!(steps >= 3, "the body snapped open");
            } else {
                assert_eq!(steps, 1);
            }

            click(&mut context);
            frame(&mut context, &mut fixture, 16);
            assert!(!fixture.0);
            if motion > 0.0 {
                let (_, closing) = button(&context, "Body action").expect("body during collapse");
                assert!(closing.is_disabled());
                assert!(position(&context, "After card").y0 > collapsed);
            } else {
                assert_eq!(position(&context, "After card").y0, collapsed);
            }
            for tick in 17..=29 {
                frame(&mut context, &mut fixture, tick);
            }
            assert!(button(&context, "Body action").is_none());
            assert_eq!(position(&context, "After card").y0, collapsed);
            assert!(!frame(&mut context, &mut fixture, 30).repaint);
        }
    }

    #[test]
    fn dialog_exit_keeps_painting_without_returning_actions() {
        #[derive(Default)]
        struct Fixture {
            open: Option<bool>,
            finished: bool,
            action: Option<bool>,
            painted: bool,
        }

        impl cpui::App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                const KEY: &str = "dialog-motion-test";
                match self.open.take() {
                    Some(true) => ui.open_dialog(KEY),
                    Some(false) => ui.close_dialog(KEY),
                    None => {}
                }
                self.painted = false;
                (self.action, self.finished) = stateful_dialog(ui, KEY, "Edit", |ui, open| {
                    self.painted = true;
                    ui.text("Existing draft");
                    open
                });
            }
        }

        for motion in [0.0, 0.1] {
            let mut theme = Theme::dark();
            theme.motion = motion;
            let mut fixture = Fixture {
                open: Some(true),
                ..Fixture::default()
            };
            let mut context = cpui::Context::new(theme);
            let mut surface = cpui::Offscreen::new(420.0, 320.0, 1.0).expect("dialog surface");
            let start = Instant::now();
            let mut frame = |fixture: &mut Fixture, tick: u64| {
                context.input.time = Some(start + Duration::from_millis(16 * tick));
                surface.invalidate();
                context.frame(&mut surface, fixture);
            };
            for tick in 0..12 {
                frame(&mut fixture, tick);
            }
            assert_eq!(fixture.action, Some(true));
            assert!(fixture.painted && !fixture.finished);

            fixture.open = Some(false);
            frame(&mut fixture, 12);
            assert_eq!(fixture.action, None);
            assert_eq!(fixture.painted, motion > 0.0);
            assert_eq!(fixture.finished, motion == 0.0);
            for tick in 13..25 {
                frame(&mut fixture, tick);
            }
            assert!(fixture.finished && !fixture.painted);
        }
    }

    #[test]
    fn dialog_footer_places_actions_in_order_at_the_right_edge() {
        struct Fixture;

        impl cpui::App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.open_dialog("footer-test");
                ui.dialog("footer-test").title("Edit").children(|ui| {
                    ui.text("Dialog content");
                    dialog_footer(ui, |ui| {
                        ui.button("Cancel").outline();
                        ui.button("Save").primary();
                    });
                });
            }
        }

        for width in [380.0, 1080.0] {
            let mut theme = Theme::dark();
            theme.motion = 0.0;
            let mut context = cpui::Context::new(theme);
            let mut surface = cpui::Offscreen::new(width, 320.0, 1.0).expect("dialog surface");
            context.frame(&mut surface, &mut Fixture);
            let tree = context.accessibility();
            let bounds = |role, label| {
                tree.nodes
                    .iter()
                    .find(|(_, node)| node.role() == role && node.label() == Some(label))
                    .and_then(|(_, node)| node.bounds())
                    .expect("dialog element bounds")
            };
            let dialog = bounds(Role::Dialog, "Edit");
            let cancel = bounds(Role::Button, "Cancel");
            let save = bounds(Role::Button, "Save");
            assert!(cancel.x1 < save.x0 && cancel.y0 == save.y0);
            let padding = dialog.x1 - save.x1;
            assert!((0.0..40.0).contains(&padding), "right padding {padding}");
        }
    }

    #[test]
    fn toggle_card_has_one_switch_and_accepts_clicks_on_its_surface() {
        struct Fixture(bool);

        impl cpui::App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.column().p(8).children(|ui| {
                    toggle_card(ui, &mut self.0, "Enable feature", None);
                });
            }
        }

        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut fixture = Fixture(false);
        let mut surface = cpui::Offscreen::new(360.0, 120.0, 1.0).expect("toggle card surface");
        let mut context = cpui::Context::new(theme);
        context.frame(&mut surface, &mut fixture);
        let tree = context.accessibility();
        let mut switches = tree
            .nodes
            .iter()
            .filter(|(_, node)| node.role() == Role::Switch);
        let (_, switch) = switches.next().expect("card switch");
        assert_eq!(switch.label(), Some("Enable feature"));
        assert!(switches.next().is_none());
        let bounds = switch.bounds().expect("switch bounds");
        let center_y = ((bounds.y0 + bounds.y1) / 2.0) as f32;
        let center_x = ((bounds.x0 + bounds.x1) / 2.0) as f32;
        for (x, expected) in [(14.0, true), (center_x, false)] {
            context.input.pointer = Some((x, center_y));
            (context.input.pressed, context.input.down) = (true, true);
            context.frame(&mut surface, &mut fixture);
            (context.input.released, context.input.down) = (true, false);
            context.frame(&mut surface, &mut fixture);
            assert_eq!(fixture.0, expected);
        }
    }

    #[test]
    fn preset_select_displays_unmatched_tuning_and_opens_on_click() {
        struct Fixture(Option<u8>);

        impl cpui::App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                if let Some(preset) = preset_select(
                    ui,
                    "Preset",
                    "Custom tuning",
                    204,
                    self.0,
                    &[(Some(0), "Balanced"), (Some(1), "My saved preset")],
                ) {
                    self.0 = Some(preset);
                }
            }
        }

        let mut fixture = Fixture(None);
        let mut surface = cpui::Offscreen::new(430.0, 250.0, 1.0).expect("preset select surface");
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = cpui::Context::new(theme);
        context.frame(&mut surface, &mut fixture);

        let tree = context.accessibility();
        assert!(tree.nodes.iter().any(|(_, node)| {
            node.role() == Role::ComboBox
                && node.label() == Some("Preset")
                && node.value() == Some("Custom tuning")
        }));
        let fallback = tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == Role::Label && node.value() == Some("Custom tuning"))
            .and_then(|(_, node)| node.bounds())
            .expect("visible fallback label");

        let mut click = |context: &mut cpui::Context, fixture: &mut Fixture, bounds| {
            let bounds: cpui::accesskit::Rect = bounds;
            context.input.pointer = Some((
                ((bounds.x0 + bounds.x1) / 2.0) as f32,
                ((bounds.y0 + bounds.y1) / 2.0) as f32,
            ));
            (context.input.pressed, context.input.down) = (true, true);
            context.frame(&mut surface, fixture);
            (context.input.released, context.input.down) = (true, false);
            context.frame(&mut surface, fixture);
        };
        click(&mut context, &mut fixture, fallback);
        assert_eq!(fixture.0, None);

        let tree = context.accessibility();
        let options: Vec<_> = tree
            .nodes
            .iter()
            .filter_map(|(_, node)| (node.role() == Role::ListBoxOption).then_some(node))
            .collect();
        let labels: Vec<_> = options.iter().filter_map(|node| node.label()).collect();
        assert_eq!(labels, ["Balanced", "My saved preset"]);
        click(
            &mut context,
            &mut fixture,
            options[1].bounds().expect("saved preset option"),
        );
        assert_eq!(fixture.0, Some(1));
        context.frame(&mut surface, &mut fixture);
        assert!(context.accessibility().nodes.iter().any(|(_, node)| {
            node.role() == Role::ComboBox && node.value() == Some("My saved preset")
        }));
    }
}
