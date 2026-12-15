use super::*;

#[test]
fn inherited_rules_stay_shared_until_a_battery_row_changes() {
    use cpui::App;
    use cpui_test::{Harness, Role};

    struct Schedule(Editor, SettingsEditor);

    impl App for Schedule {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            self.0
                .by_time(ui, &mut self.1, &RuntimeStatusSnapshot::default());
        }
    }

    let mut settings = SettingsEditor::with_settings(Settings::default());
    settings.select_power_source(PowerSourceProfile::OnBattery);
    let mut test = Harness::new(Schedule(Editor::default(), settings));
    assert!(test.app.1.global().on_battery.is_none());

    test.click(Role::CheckBox, &t!("common.enable"));
    assert!(!test.app.1.by_time.rules[0].enabled);
    assert!(test.app.1.global().by_time.rules[0].enabled);
}

#[test]
fn scheduled_rule_dialog_stages_only_saved_rules_for_its_source() {
    use cpui::accesskit::{Action, ActionData, ActionRequest, NodeId, Role, Toggled, TreeId};
    use cpui::{App, Context, Key, Offscreen, Theme};

    use crate::config::{AppLanguage, WeekdaySetting};

    struct Rules(Editor, SettingsEditor, Page);

    impl App for Rules {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            match self.2 {
                Page::ByTime => self
                    .0
                    .by_time(ui, &mut self.1, &RuntimeStatusSnapshot::default()),
                Page::ByCpuLoad => {
                    self.0
                        .by_cpu_load(ui, &mut self.1, &RuntimeStatusSnapshot::default())
                }
                _ => unreachable!(),
            }
        }
    }

    for page in [Page::ByTime, Page::ByCpuLoad] {
        let mut initial = crate::config::Settings::default();
        initial.by_time.rules.clear();
        initial.by_cpu_load.rules.clear();
        initial.battery_profile_mut();
        let mut app = Rules(
            Editor::default(),
            SettingsEditor::with_settings(initial),
            page,
        );
        let rule_count = |app: &Rules| match app.2 {
            Page::ByTime => app.1.by_time.rules.len(),
            Page::ByCpuLoad => app.1.by_cpu_load.rules.len(),
            _ => unreachable!(),
        };
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("schedule editor surface");
        let mut context = Context::new(theme);
        let locale = crate::ui::locale(AppLanguage::English);
        context.set_locale(locale);
        let click_control = |context: &mut Context, role, label: &str| {
            let tree = context.accessibility();
            let (id, node) = tree
                .nodes
                .iter()
                .find(|(_, node)| {
                    node.label() == Some(label) && node.role() == role && !node.is_disabled()
                })
                .unwrap_or_else(|| panic!("missing action {label} on {page:?}"));
            assert!(node.bounds().is_some_and(|bounds| bounds.y1 <= 470.0));
            assert!(context.accessibility_action(ActionRequest {
                action: Action::Click,
                target_tree: TreeId::ROOT,
                target_node: *id,
                data: None,
            }));
        };
        let click =
            |context: &mut Context, label: &str| click_control(context, Role::Button, label);
        let click_tab =
            |context: &mut Context, label: &str| click_control(context, Role::Tab, label);

        context.frame(&mut surface, &mut app);
        click(&mut context, &t!("common.add_rule"));
        context.frame(&mut surface, &mut app);
        assert_eq!(rule_count(&app), 0);
        context.input.push_key(Key::Escape);
        context.frame(&mut surface, &mut app);
        assert_eq!(rule_count(&app), 0);

        click(&mut context, &t!("common.add_rule"));
        context.frame(&mut surface, &mut app);
        let add = t!("common.add_rule");
        let dialog_bounds = |context: &Context, title: &str| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| node.role() == Role::Dialog && node.label() == Some(title))
                .and_then(|(_, node)| node.bounds())
                .expect("schedule rule dialog bounds")
        };
        let button_disabled = |context: &Context, label: &str| {
            context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == Role::Button && node.label() == Some(label) && node.is_disabled()
            })
        };
        let opened = dialog_bounds(&context, &add);
        assert!(button_disabled(&context, &add));
        if page == Page::ByCpuLoad {
            let tree = context.accessibility();
            let field = |label: &str| {
                tree.nodes
                    .iter()
                    .find(|(_, node)| node.label() == Some(label))
                    .and_then(|(_, node)| node.bounds())
                    .unwrap_or_else(|| panic!("missing {label} bounds"))
            };
            let name = field(&t!("common.rule_name"));
            let condition = field(&t!("by_cpu_load.when_usage"));
            let target = field(&t!("by_cpu_load.target_plan"));
            let footer = field(&t!("common.cancel"));
            assert!(name.y1 <= condition.y0 && condition.y1 <= target.y0);
            assert!(target.y1 <= footer.y0);
            assert!(!tree.nodes.iter().any(|(_, node)| {
                node.role() == Role::Switch && node.label() == Some(&t!("common.enabled"))
            }));
        }
        let set_value = |context: &mut Context, id: NodeId, text: &str| {
            assert!(context.accessibility_action(ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: id,
                data: Some(ActionData::Value(text.into())),
            }));
        };
        let enter_text = |context: &mut Context, role, label: &str, text: &str| {
            let tree = context.accessibility();
            let (id, _) = tree
                .nodes
                .iter()
                .find(|(_, node)| node.role() == role && node.label() == Some(label))
                .unwrap_or_else(|| panic!("missing {label} field"));
            set_value(context, *id, text);
        };
        let segment = |context: &Context, field: &str, label: &str| {
            let tree = context.accessibility();
            let (_, group) = tree
                .nodes
                .iter()
                .find(|(_, node)| node.role() == Role::Group && node.label() == Some(field))
                .unwrap_or_else(|| panic!("missing time field {field}"));
            let (id, node) = tree
                .nodes
                .iter()
                .find(|(id, node)| {
                    group.children().contains(id)
                        && node.role() == Role::SpinButton
                        && node.label() == Some(label)
                })
                .unwrap_or_else(|| panic!("missing time segment {label} in {field}"));
            (*id, node.value().unwrap_or_default().to_owned())
        };
        let focus = |context: &mut Context, id: NodeId| {
            assert!(context.accessibility_action(ActionRequest {
                action: Action::Focus,
                target_tree: TreeId::ROOT,
                target_node: id,
                data: None,
            }));
        };
        enter_text(
            &mut context,
            Role::TextInput,
            &t!("common.rule_name"),
            "Power schedule",
        );
        context.frame(&mut surface, &mut app);
        let threshold = format!("{} (%)", t!("by_cpu_load.threshold"));
        let start = t!("by_time.start");
        let end = t!("by_time.end");
        if page == Page::ByTime {
            let cancel = t!("common.cancel");
            let footer_bounds = |context: &Context| {
                context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find(|(_, node)| node.role() == Role::Button && node.label() == Some(&cancel))
                    .and_then(|(_, node)| node.bounds())
                    .expect("By Time dialog footer")
            };
            let footer = footer_bounds(&context);
            assert!(footer.y1 < opened.y1 - 10.0);
            click_tab(&mut context, &t!("common.power_plan"));
            context.frame(&mut surface, &mut app);
            assert_eq!(dialog_bounds(&context, &add), opened);
            assert_eq!(footer_bounds(&context), footer);
            click_tab(&mut context, &t!("by_time.schedule"));
            context.frame(&mut surface, &mut app);
            let tree = context.accessibility();
            let weekday_bounds = [
                "weekday.mon",
                "weekday.tue",
                "weekday.wed",
                "weekday.thu",
                "weekday.fri",
                "weekday.sat",
                "weekday.sun",
            ]
            .map(|key| {
                let label = t!(key);
                tree.nodes
                    .iter()
                    .find(|(_, node)| {
                        node.role() == Role::Button
                            && node.label() == Some(&label)
                            && node.toggled() == Some(Toggled::False)
                    })
                    .and_then(|(_, node)| node.bounds())
                    .unwrap_or_else(|| panic!("missing weekday toggle {label}"))
            });
            for pair in weekday_bounds.windows(2) {
                assert_eq!(pair[0].y0, pair[1].y0);
                assert_eq!(pair[0].y1, pair[1].y1);
                assert!(pair[0].x1 <= pair[1].x0);
            }
            for day in [t!("weekday.mon"), t!("weekday.fri")] {
                click(&mut context, &day);
                context.frame(&mut surface, &mut app);
                assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                    node.role() == Role::Button
                        && node.label() == Some(&day)
                        && node.toggled() == Some(Toggled::True)
                }));
            }
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == Role::Label && node.value() == Some(&t!("by_time.ends_next_day"))
            }));
            for (part, original, rejected) in
                [(locale.hour, "22", "24"), (locale.minute, "00", "60")]
            {
                let (id, value) = segment(&context, &start, part);
                assert_eq!(value, original);
                set_value(&mut context, id, rejected);
                context.frame(&mut surface, &mut app);
                assert_eq!(segment(&context, &start, part).1, original);
            }
            let (minute, _) = segment(&context, &start, locale.minute);
            focus(&mut context, minute);
            context.frame(&mut surface, &mut app);
            context.input.push_key(Key::Backspace);
        } else {
            enter_text(&mut context, Role::SpinButton, &threshold, "");
        }
        context.frame(&mut surface, &mut app);
        assert_eq!(dialog_bounds(&context, &add), opened);
        assert!(button_disabled(&context, &add));
        if page == Page::ByTime {
            context.input.text.push_str("15");
        } else {
            let release = format!("{} (%)", t!("by_cpu_load.release_above"));
            let release_value = |context: &Context| {
                context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find(|(_, node)| {
                        node.role() == Role::SpinButton && node.label() == Some(&release)
                    })
                    .and_then(|(_, node)| node.value().map(str::to_owned))
            };
            assert_eq!(release_value(&context), None);
            click_tab(&mut context, &t!("by_cpu_load.stability"));
            context.frame(&mut surface, &mut app);
            assert_eq!(dialog_bounds(&context, &add), opened);
            assert_eq!(release_value(&context).as_deref(), Some("25"));
            assert!(button_disabled(&context, &add));
            click_tab(
                &mut context,
                &crate::ui::widgets::tab_label(t!("common.setup"), true),
            );
            context.frame(&mut surface, &mut app);
            enter_text(&mut context, Role::SpinButton, &threshold, "60");
        }
        context.frame(&mut surface, &mut app);
        assert_eq!(dialog_bounds(&context, &add), opened);
        click(&mut context, &t!("common.add_rule"));
        context.frame(&mut surface, &mut app);
        assert_eq!(rule_count(&app), 1);
        if page == Page::ByTime {
            assert_eq!(app.1.by_time.rules[0].start_time.to_string(), "22:15");
            assert_eq!(
                app.1.by_time.rules[0].days,
                [WeekdaySetting::Mon, WeekdaySetting::Fri]
            );
        } else {
            assert!(app.1.by_cpu_load.rules[0].stability.is_none());
        }

        click(&mut context, &t!("common.edit"));
        context.frame(&mut surface, &mut app);
        assert_eq!(dialog_bounds(&context, &t!("common.edit_rule")), opened);
        if page == Page::ByTime {
            let (hour, _) = segment(&context, &end, locale.hour);
            focus(&mut context, hour);
            context.frame(&mut surface, &mut app);
            context.input.push_key(Key::Delete);
            context.frame(&mut surface, &mut app);
            let (minute, _) = segment(&context, &start, locale.minute);
            focus(&mut context, minute);
            context.frame(&mut surface, &mut app);
            assert!(button_disabled(&context, &t!("common.save")));
            assert_eq!(app.1.by_time.rules[0].end_time.to_string(), "08:00");
        }
        context.input.push_key(Key::Escape);
        context.frame(&mut surface, &mut app);
        assert_eq!(rule_count(&app), 1);

        click(&mut context, &t!("common.add_rule"));
        context.frame(&mut surface, &mut app);
        app.1.select_power_source(PowerSourceProfile::OnBattery);
        surface.invalidate();
        context.frame(&mut surface, &mut app);
        assert!(app.0.time_rule.is_none() && app.0.load_rule.is_none());
        assert_eq!(rule_count(&app), 0);
        app.1.select_power_source(PowerSourceProfile::PluggedIn);
        assert_eq!(rule_count(&app), 1);
    }
}

#[test]
fn active_plan_label_tracks_runtime_when_catalog_flags_are_stale() {
    use cpui::{App, Context, Offscreen, Theme};

    struct Catalog(Editor, PowerPlanStatus, String);
    impl App for Catalog {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            self.0.update(ui, &self.1);
            self.2 = self.0.current_plan_label(ui, &self.1);
        }
    }

    let editor = Editor {
        plans: vec![
            PowerPlan {
                guid: "old".into(),
                name: "Old plan".into(),
                active: true,
                managed_adaptive: false,
            },
            PowerPlan {
                guid: "new".into(),
                name: "New plan".into(),
                active: false,
                managed_adaptive: false,
            },
        ],
        catalog_requested: true,
        window_focused: true,
        ..Default::default()
    };
    let mut fixture = Catalog(editor, PowerPlanStatus::default(), String::new());
    let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("create catalog surface");
    let mut context = Context::new(Theme::dark());
    context.frame(&mut surface, &mut fixture);
    assert_eq!(fixture.2, "Old plan");

    fixture.1.current_guid = Some("NEW".into());
    surface.invalidate();
    context.frame(&mut surface, &mut fixture);
    assert_eq!(fixture.2, "New plan");
    assert!(!fixture.0.plans[0].active);
    assert!(fixture.0.plans[1].active);
}

#[test]
fn catalog_discards_reads_after_refocus_or_an_active_plan_change() {
    struct Catalog(Editor, PowerPlanStatus);
    impl cpui::App for Catalog {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            self.0.update(ui, &self.1);
        }
    }
    let plan = |guid: &str| PowerPlan {
        guid: guid.into(),
        name: guid.into(),
        active: false,
        managed_adaptive: false,
    };
    let editor = Editor {
        plans: vec![plan("A"), plan("B")],
        catalog_requested: true,
        window_focused: true,
        ..Default::default()
    };
    let mut test = cpui_test::Harness::new(Catalog(editor, PowerPlanStatus::default()));
    test.ctx.set_window_focused(false);
    test.app.1.current_guid = Some("A".into());
    test.frame();
    assert!(test.app.0.catalog_requested);
    let pending = |editor: &mut Editor| {
        let (send, receive) = std::sync::mpsc::channel();
        editor.load = Job::from_receiver(receive);
        editor.catalog_requested = true;
        send
    };
    let send = pending(&mut test.app.0);
    test.ctx.set_window_focused(true);
    test.frame();
    assert!(!test.app.0.catalog_requested && test.app.0.load.pending());
    send.send(Ok(vec![plan("stale")])).unwrap();
    test.frame();
    assert!(!test.app.0.catalog_requested && !test.app.0.load.pending());
    assert_eq!(test.app.0.plans[0].name, "A");

    let send = pending(&mut test.app.0);
    send.send(Ok(vec![plan("stale")])).unwrap();
    test.app.1.current_guid = Some("B".into());
    test.frame();
    assert!(!test.app.0.catalog_requested && test.app.0.plans[1].active);

    let send = pending(&mut test.app.0);
    send.send(Ok(vec![plan("B")])).unwrap();
    test.frame();
    assert!(test.app.0.catalog_requested);
    test.app.1.current_guid = Some("new".into());
    test.frame();
    assert!(!test.app.0.catalog_requested);
    let send = pending(&mut test.app.0);
    test.app.1.current_guid = Some("NEW".into());
    send.send(Ok(vec![plan("new")])).unwrap();
    test.frame();
    assert!(test.app.0.catalog_requested && test.app.0.plans[0].active);
    assert_eq!(test.app.0.plans[0].name, "new");
}
