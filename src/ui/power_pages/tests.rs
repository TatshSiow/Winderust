use super::*;

#[test]
fn scheduled_rule_dialog_stages_only_saved_rules_for_its_source() {
    use cpui::accesskit::{Action, ActionData, ActionRequest, Role, TreeId};
    use cpui::{App, Context, Key, Offscreen, Theme};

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
        let click = |context: &mut Context, label: &str| {
            let tree = context.accessibility();
            let (id, node) = tree
                .nodes
                .iter()
                .find(|(_, node)| {
                    node.label() == Some(label)
                        && node.role() == Role::Button
                        && !node.is_disabled()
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

        context.frame(&mut surface, &mut app);
        click(&mut context, &t!("common.add_rule"));
        context.frame(&mut surface, &mut app);
        assert_eq!(rule_count(&app), 0);
        context.input.push_key(Key::Escape);
        context.frame(&mut surface, &mut app);
        assert_eq!(rule_count(&app), 0);

        click(&mut context, &t!("common.add_rule"));
        context.frame(&mut surface, &mut app);
        let tree = context.accessibility();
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
        let opened = dialog_bounds(&context, &add);
        assert!(tree.nodes.iter().any(|(_, node)| {
            node.role() == Role::Button
                && node.label() == Some(&t!("common.add_rule"))
                && node.is_disabled()
        }));
        let enter_text = |context: &mut Context, label: &str, text: &str| {
            let tree = context.accessibility();
            let (id, _) = tree
                .nodes
                .iter()
                .find(|(_, node)| node.role() == Role::TextInput && node.label() == Some(label))
                .unwrap_or_else(|| panic!("missing {label} field"));
            assert!(context.accessibility_action(ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: *id,
                data: Some(ActionData::Value(text.into())),
            }));
        };
        enter_text(&mut context, &t!("common.rule_name"), "Power schedule");
        context.frame(&mut surface, &mut app);
        let (label, invalid, valid) = if page == Page::ByTime {
            let label = t!("by_time.start").into_owned();
            let clock_value = |context: &Context| {
                context
                    .accessibility()
                    .nodes
                    .iter()
                    .find(|(_, node)| {
                        node.role() == Role::TextInput && node.label() == Some(&label)
                    })
                    .and_then(|(_, node)| node.value())
                    .expect("start time value")
                    .to_owned()
            };
            let original = clock_value(&context);
            for rejected in ["24:01", "12:60"] {
                enter_text(&mut context, &label, rejected);
                context.frame(&mut surface, &mut app);
                context.frame(&mut surface, &mut app);
                assert_eq!(clock_value(&context), original);
            }
            (label, "09:", "09:15")
        } else {
            (format!("{} (%)", t!("by_cpu_load.threshold")), "", "60")
        };
        enter_text(&mut context, &label, invalid);
        context.frame(&mut surface, &mut app);
        assert_eq!(dialog_bounds(&context, &add), opened);
        assert!(context.accessibility().nodes.iter().any(|(_, node)| {
            node.role() == Role::Button
                && node.label() == Some(&t!("common.add_rule"))
                && node.is_disabled()
        }));
        enter_text(&mut context, &label, valid);
        context.frame(&mut surface, &mut app);
        assert_eq!(dialog_bounds(&context, &add), opened);
        click(&mut context, &t!("common.add_rule"));
        context.frame(&mut surface, &mut app);
        assert_eq!(rule_count(&app), 1);

        click(&mut context, &t!("common.edit"));
        context.frame(&mut surface, &mut app);
        assert_eq!(dialog_bounds(&context, &t!("common.edit_rule")), opened);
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
        catalog_loaded: true,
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
fn catalog_refreshes_once_for_a_new_active_plan_after_pending_load() {
    let mut editor = Editor {
        plans: vec![PowerPlan {
            guid: "catalogued".into(),
            name: "Existing plan".into(),
            active: true,
            managed_adaptive: false,
        }],
        catalog_loaded: true,
        ..Default::default()
    };
    assert!(!editor.catalog_refresh_needed(Some("CATALOGUED")));

    let (_sender, pending) = mpsc::channel();
    editor.load = Some(pending);
    assert!(!editor.catalog_refresh_needed(Some("new-plan")));
    editor.load = None;

    assert!(editor.catalog_refresh_needed(Some("new-plan")));
    assert!(!editor.catalog_refresh_needed(Some("NEW-PLAN")));
    assert!(!editor.catalog_refresh_needed(Some("catalogued")));
    assert!(editor.catalog_refresh_needed(Some("new-plan")));
}
