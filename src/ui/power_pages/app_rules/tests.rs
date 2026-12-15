use super::*;
use crate::application::process_rules::executable_identity;
use crate::config::{PowerSourceProfile, Settings};
use crate::control::power_plan::PowerPlanStatus;

#[test]
fn running_preview_requests_only_when_open_and_due() {
    struct Preview(RunningPreview, bool);
    impl cpui::App for Preview {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            self.0.view(ui, &[], self.1);
        }
    }

    let (request, requests) = mpsc::channel();
    let (send, responses) = mpsc::channel();
    let preview = RunningPreview {
        settings: Arc::default(),
        request,
        responses,
        last: None,
        next_refresh: Some(Duration::ZERO),
    };
    let mut test = cpui_test::Harness::new(Preview(preview, true));
    assert!(requests.try_recv().is_ok());
    test.advance(Duration::from_secs(2));
    assert!(requests.try_recv().is_err());
    let result = || {
        Ok(ByRunningAppPreview {
            rules: Vec::new(),
            winner: None,
        })
    };
    send.send(result()).unwrap();
    let deadline = test.frame().wake.expect("next scan");
    assert_eq!(
        test.advance(Duration::from_millis(750)).wake,
        Some(deadline)
    );
    assert!(requests.try_recv().is_err());
    test.advance(Duration::from_millis(250));
    assert!(requests.try_recv().is_ok());
    send.send(result()).unwrap();
    test.frame();
    test.app.1 = false;
    test.advance(Duration::from_secs(2));
    assert!(requests.try_recv().is_err());
}

#[test]
fn rule_preview_keeps_dialog_and_done_button_in_place() {
    use crate::features::power_plan_control::by_running_app::ByRunningAppPreviewRow;
    use cpui::{accesskit::Role, App, Context, Offscreen, Theme};

    struct Preview(Editor, SettingsEditor, bool);

    impl App for Preview {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            ui.open_dialog(PREVIEW);
            self.0.preview(ui, self.2, &self.1);
        }
    }

    let path = r"C:\Apps\worker.exe";
    let mut settings = Settings::default();
    settings.by_running_app.rules = (0..64)
        .map(|i| {
            process_rules::new_by_running_app_rule(
                format!(r"C:\Apps\worker{i}.exe"),
                Some("plan".into()),
            )
        })
        .collect();
    let title = t!("common.preview_matches");
    let done = t!("common.done");
    let bounds = |context: &Context, role: Role, label: &str| {
        context
            .accessibility()
            .nodes
            .into_iter()
            .find(|(_, node)| node.role() == role && node.label() == Some(label))
            .and_then(|(_, node)| node.bounds())
            .unwrap_or_else(|| panic!("missing {label} bounds"))
    };
    for focus in [true, false] {
        let (request, _requests) = mpsc::channel();
        let (_respond, responses) = mpsc::channel();
        let mut app = Preview(
            Editor {
                focus_preview: FocusPreview {
                    input: path.into(),
                    checked_path: Some(path.into()),
                    ..FocusPreview::default()
                },
                running_preview: Some(RunningPreview {
                    settings: Arc::new(settings.by_running_app.clone()),
                    request,
                    responses,
                    last: None,
                    next_refresh: None,
                }),
                ..Editor::default()
            },
            SettingsEditor::with_settings(settings.clone()),
            focus,
        );
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("preview surface");
        context.frame(&mut surface, &mut app);
        let dialog = bounds(&context, Role::Dialog, &title);
        let footer = bounds(&context, Role::Button, &done);
        assert!(dialog.y0 >= 16.0 && footer.y1 <= 454.0);

        for failed in [false, true] {
            if focus {
                let (send, read) = mpsc::channel();
                app.0.focus_preview.reading = Job::from_receiver(read);
                if !failed {
                    assert!(send
                        .send(Ok(vec![FocusMatch {
                            index: 0,
                            rule: path.into(),
                            plan: "plan".into(),
                        }]))
                        .is_ok());
                }
            } else {
                app.0.running_preview.as_mut().expect("preview").last = Some(if failed {
                    Err("The rule preview is unavailable.".into())
                } else {
                    let mut rules: Vec<_> = (0..64).map(|_| Vec::new()).collect();
                    rules[63].push(ByRunningAppPreviewRow {
                        pid: 1234,
                        path: Some(r"C:\Apps\worker63.exe".into()),
                        kind: ByRunningAppPreviewMatch::Match,
                    });
                    Ok(ByRunningAppPreview {
                        rules,
                        winner: Some(63),
                    })
                });
            }
            surface.invalidate();
            context.frame(&mut surface, &mut app);
            if focus {
                let result = app.0.focus_preview.result.as_ref().expect("completed read");
                if failed {
                    assert_eq!(
                        result.as_ref().err().map(String::as_str),
                        Some(t!("common.unavailable").as_ref())
                    );
                } else {
                    assert!(result.as_ref().is_ok_and(|matches| matches[0].rule == path));
                }
            } else if !failed {
                let tree = context.accessibility();
                let headings = tree
                    .nodes
                    .iter()
                    .filter(|(_, node)| node.role() == Role::Heading)
                    .count();
                assert!(
                    (1..10).contains(&headings),
                    "built {headings} preview headings"
                );
                assert!(tree.nodes.iter().any(|(_, node)| node
                    .value()
                    .is_some_and(|text| text.contains("worker63.exe"))));
                context.input.pointer = Some((280.0, 235.0));
                context.input.scroll = 10_000.0;
                context.frame(&mut surface, &mut app);
                context.frame(&mut surface, &mut app);
                let pid = t!("by_running_app.preview_pid", pid = 1234);
                assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                    node.value() == Some(&pid)
                        && node
                            .bounds()
                            .is_some_and(|b| b.y0 > dialog.y0 && b.y1 <= footer.y0)
                }));
            }
            assert_eq!(bounds(&context, Role::Dialog, &title), dialog);
            assert_eq!(bounds(&context, Role::Button, &done), footer);
        }
    }
}

#[test]
fn app_rule_tables_keep_plan_selection_and_priority() {
    use cpui::{
        accesskit::{Action, ActionData, ActionRequest, Role, TreeId},
        App, Context, Offscreen, Theme,
    };

    struct Rules(Editor, SettingsEditor, Page, RuntimeStatusSnapshot);

    impl App for Rules {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            self.0.by_app(ui, self.2, &mut self.1, &self.3);
        }
    }

    let paths = [r"C:\Apps\First.exe", r"C:\Apps\Second.exe"];
    let first = "First.exe";
    let second = "Second.exe";
    for page in [Page::ByFocus, Page::ByRunningApp] {
        let editor = Editor {
            plans: vec![
                PowerPlan {
                    guid: "allowed".into(),
                    name: "Ordinary plan".into(),
                    active: false,
                    managed_adaptive: false,
                },
                PowerPlan {
                    guid: "managed".into(),
                    name: "Managed plan".into(),
                    active: true,
                    managed_adaptive: true,
                },
            ],
            ..Editor::default()
        };
        let mut initial = crate::config::Settings::default();
        initial.general.enabled = true;
        initial.by_focus.enabled = true;
        initial.by_running_app.enabled = true;
        initial.by_focus.rules = paths
            .map(|path| process_rules::new_by_focus_rule(path, None))
            .into();
        initial.by_running_app.rules = paths
            .map(|path| process_rules::new_by_running_app_rule(path, None))
            .into();
        let mut app = Rules(
            editor,
            SettingsEditor::with_settings(initial),
            page,
            RuntimeStatusSnapshot::default(),
        );
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("app rules surface");
        let mut context = Context::new(theme);
        let click = |context: &mut Context, role, label: &str| {
            let tree = context.accessibility();
            let (id, _) = tree
                .nodes
                .iter()
                .find(|(_, node)| {
                    node.role() == role && node.label() == Some(label) && !node.is_disabled()
                })
                .unwrap_or_else(|| panic!("missing {label} on {page:?}"));
            assert!(context.accessibility_action(ActionRequest {
                action: Action::Click,
                target_tree: TreeId::ROOT,
                target_node: *id,
                data: None,
            }));
        };

        context.frame(&mut surface, &mut app);
        let search_label = t!("common.search_rules");
        let preview_label = t!("common.preview_matches");
        let add_label = t!("common.add_rule");
        let tree = context.accessibility();
        let (search, field) = tree
            .nodes
            .iter()
            .find(|(_, node)| {
                node.role() == Role::TextInput && node.label() == Some(search_label.as_ref())
            })
            .expect("search rules field");
        let button_bounds = |label: &str| {
            tree.nodes
                .iter()
                .find(|(_, node)| node.role() == Role::Button && node.label() == Some(label))
                .and_then(|(_, node)| node.bounds())
                .expect("rules toolbar button")
        };
        let search_bounds = field.bounds().expect("search bounds");
        let preview = button_bounds(&preview_label);
        let add = button_bounds(&add_label);
        assert!(search_bounds.x1 <= preview.x0 && preview.x1 <= add.x0);
        assert_eq!(preview.y0, add.y0);
        assert!(context.accessibility_action(ActionRequest {
            action: Action::SetValue,
            target_tree: TreeId::ROOT,
            target_node: *search,
            data: Some(ActionData::Value(r"c:\APPS\SECOND".into())),
        }));
        context.frame(&mut surface, &mut app);
        let plan = t!("common.power_plan");
        let none = t!("common.none");
        let edit_plan = format!("{plan} · {} · {none}", paths[1]);
        for (confirmation, confirmed) in [("common.cancel", false), ("common.done", true)] {
            click(&mut context, Role::Button, &edit_plan);
            context.frame(&mut surface, &mut app);
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == Role::ComboBox
                    && node.label() == Some(&plan)
                    && node.value() == Some(&none)
            }));
            click(&mut context, Role::ComboBox, &plan);
            context.frame(&mut surface, &mut app);
            assert!(!context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == Role::ListBoxOption && node.label() == Some("Managed plan")
            }));
            click(&mut context, Role::ListBoxOption, "Ordinary plan");
            context.frame(&mut surface, &mut app);
            assert!(!app.1.has_unsaved_changes());
            click(&mut context, Role::Button, &t!(confirmation));
            context.frame(&mut surface, &mut app);
            context.frame(&mut surface, &mut app);
            assert_eq!(app.1.has_unsaved_changes(), confirmed);
        }
        assert_eq!(app.1.persisted().by_focus.rules[1].power_plan_guid, None);
        assert_eq!(
            app.1.persisted().by_running_app.rules[1].power_plan_guid,
            None
        );
        app.3.power_plan_status = Arc::new(PowerPlanStatus {
            owner: Some(crate::control::power_plan::PowerPlanOwner::OrdinaryAutomation),
            decision_state: Some(if page == Page::ByFocus {
                DecisionState::ByFocus
            } else {
                DecisionState::ByRunningApp
            }),
            rule_index: Some(1),
            target_guid: Some("allowed".into()),
            current_guid: Some("allowed".into()),
            ..Default::default()
        });
        app.3.power_plan_rule_context = Some(crate::runtime::automation::PowerPlanRuleContext {
            settings: Arc::new(app.1.global().clone()),
            source: PowerSourceProfile::PluggedIn,
        });
        click(&mut context, Role::Button, &t!("common.move_rule_up"));
        context.frame(&mut surface, &mut app);
        context.frame(&mut surface, &mut app);
        assert!(context.accessibility().nodes.iter().any(|(_, node)| {
            node.label() == Some(&t!("common.applied"))
                || node.value() == Some(&t!("common.applied"))
        }));
        let rows: Vec<_> = if page == Page::ByFocus {
            app.1
                .by_focus
                .rules
                .iter()
                .map(|rule| {
                    (
                        rule.name.as_str(),
                        rule.selector.value(),
                        rule.power_plan_guid.as_deref(),
                    )
                })
                .collect()
        } else {
            app.1
                .by_running_app
                .rules
                .iter()
                .map(|rule| {
                    (
                        rule.name.as_str(),
                        rule.selector.value(),
                        rule.power_plan_guid.as_deref(),
                    )
                })
                .collect()
        };
        assert_eq!(
            rows,
            [(second, paths[1], Some("allowed")), (first, paths[0], None)]
        );

        let assert_plan_form = |context: &Context, value: &str| {
            let tree = context.accessibility();
            assert!(!tree.nodes.iter().any(|(_, node)| {
                node.role() == Role::TextInput && node.label() == Some(&t!("common.rule_name"))
            }));
            assert!(tree.nodes.iter().any(|(_, node)| {
                node.role() == Role::ComboBox
                    && node.label() == Some(&plan)
                    && node.value() == Some(value)
            }));
        };
        click(&mut context, Role::Button, &t!("common.edit"));
        context.frame(&mut surface, &mut app);
        assert_plan_form(&context, "Ordinary plan");
        click(&mut context, Role::Button, &t!("common.cancel"));
        context.frame(&mut surface, &mut app);

        click(&mut context, Role::Button, &t!("common.add_rule"));
        context.frame(&mut surface, &mut app);
        assert!(context.accessibility().nodes.iter().any(|(_, node)| {
            node.role() == Role::Dialog && node.label() == Some(&t!("common.add_rule"))
        }));
        let name_label = t!("common.executable_name");
        click(&mut context, Role::Tab, &name_label);
        context.frame(&mut surface, &mut app);
        let (name, _) = context
            .accessibility()
            .nodes
            .into_iter()
            .find(|(_, node)| {
                node.role() == Role::TextInput && node.label() == Some(name_label.as_ref())
            })
            .expect("executable name field");
        assert!(context.accessibility_action(ActionRequest {
            action: Action::SetValue,
            target_tree: TreeId::ROOT,
            target_node: name,
            data: Some(ActionData::Value("worker?.exe".into())),
        }));
        context.frame(&mut surface, &mut app);
        assert_eq!(app.1.by_focus.rules.len(), 2);
        assert_eq!(app.1.by_running_app.rules.len(), 2);
        click(&mut context, Role::Button, &t!("common.continue"));
        context.frame(&mut surface, &mut app);
        assert_eq!(app.1.by_focus.rules.len(), 2);
        assert_eq!(app.1.by_running_app.rules.len(), 2);
        assert_plan_form(&context, &none);
        click(&mut context, Role::ComboBox, &plan);
        context.frame(&mut surface, &mut app);
        click(&mut context, Role::ListBoxOption, "Ordinary plan");
        context.frame(&mut surface, &mut app);
        click(&mut context, Role::Button, &t!("common.add_rule"));
        context.frame(&mut surface, &mut app);
        let (selector, label, plan) = if page == Page::ByFocus {
            let rule = &app.1.by_focus.rules[2];
            (&rule.selector, &rule.name, &rule.power_plan_guid)
        } else {
            let rule = &app.1.by_running_app.rules[2];
            (&rule.selector, &rule.name, &rule.power_plan_guid)
        };
        assert!(selector.matches_name("WORKERA.EXE", &executable_identity()));
        assert!(!selector.matches_name("WORKERAB.EXE", &executable_identity()));
        assert_eq!(label, "worker?.exe");
        assert_eq!(plan.as_deref(), Some("allowed"));
        if page == Page::ByFocus {
            click(&mut context, Role::Button, &preview_label);
            context.frame(&mut surface, &mut app);
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == Role::Dialog && node.label() == Some(&preview_label)
            }));
            click(&mut context, Role::Button, &t!("common.done"));
            context.frame(&mut surface, &mut app);
            app.1.by_focus.rules.clear();
        } else {
            app.1.by_running_app.rules.clear();
        }
        surface.invalidate();
        context.frame(&mut surface, &mut app);
        let tree = context.accessibility();
        for (label, disabled) in [(&preview_label, true), (&add_label, false)] {
            assert!(tree.nodes.iter().any(|(_, node)| {
                node.role() == Role::Button
                    && node.label() == Some(label)
                    && node.is_disabled() == disabled
            }));
        }
    }
}
