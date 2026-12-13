use super::*;
use cpui::{accesskit::Role, Theme};

#[test]
fn update_check_toasts_once_and_keeps_the_result_available() {
    struct Check(Updates);

    impl cpui::App for Check {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            self.0.poll(ui, UpdateChannel::PreRelease);
            notifications::position(ui, Some(0.0), false);
        }
    }

    let label = t!("about.update_available");
    for (manual, available) in [(false, true), (true, true), (false, false)] {
        let (send, result) = mpsc::channel();
        let mut release = test_release();
        if !available {
            release.available_update = None;
        }
        let detail = format!("{} {}", t!("about.latest_version"), release.latest_version);
        send.send(Ok(UpdateManifest {
            stable: None,
            pre_release: Some(release),
        }))
        .expect("deliver release check");
        let mut fixture = Check(Updates {
            state: CheckState::Checking { result, manual },
            ..Updates::default()
        });
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = cpui::Context::new(theme);
        let mut surface = cpui::Offscreen::new(560.0, 470.0, 1.0).expect("update toast surface");
        let start = Instant::now();
        for ms in [0, 4_999, 5_000, 5_100] {
            context.input.time = Some(start + Duration::from_millis(ms));
            surface.invalidate();
            context.frame(&mut surface, &mut fixture);
            let tree = context.accessibility();
            let mut toasts = tree.nodes.iter().filter(|(_, node)| {
                node.role() == Role::Status && node.label() == Some(label.as_ref())
            });
            let toast = toasts.next();
            assert_eq!(toast.is_some(), available && ms < 5_000);
            assert!(toasts.next().is_none());
            if let Some((_, toast)) = toast {
                assert_eq!(toast.description(), Some(detail.as_str()));
            }
            assert_eq!(fixture.0.available_update().is_some(), available);
        }
    }
}

struct AboutUpdates {
    settings: SettingsEditor,
    checks: Updates,
}

impl cpui::App for AboutUpdates {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        let channel = self.settings.global().general.update_channel;
        self.checks.poll(ui, channel);
        ui.column()
            .w_fill()
            .p(16)
            .children(|ui| self.checks.view(ui, &mut self.settings));
        notifications::position(ui, Some(0.0), false);
    }
}

fn checking(
    manual: bool,
) -> (
    AboutUpdates,
    mpsc::Sender<Result<UpdateManifest, UpdateCheckError>>,
) {
    let (send, result) = mpsc::channel();
    let mut saved = crate::config::Settings::default();
    saved.general.update_channel = UpdateChannel::Stable;
    let settings = SettingsEditor::with_settings(saved);
    let checks = Updates {
        channel: UpdateChannel::Stable,
        state: CheckState::Checking { result, manual },
        manual_retry_at: Instant::now().checked_add(MANUAL_CHECK_COOLDOWN),
        ..Updates::default()
    };
    (AboutUpdates { settings, checks }, send)
}

fn button(context: &cpui::Context, label: &str) -> Option<cpui::accesskit::Node> {
    context
        .accessibility()
        .nodes
        .into_iter()
        .find(|(_, node)| node.role() == Role::Button && node.label() == Some(label))
        .map(|(_, node)| node)
}

fn check_disabled(context: &cpui::Context) -> bool {
    button(context, &t!("about.check_for_updates"))
        .expect("Check for updates button")
        .is_disabled()
}

fn has_text(context: &cpui::Context, text: &str) -> bool {
    context.accessibility().nodes.iter().any(|(_, node)| {
        node.role() != Role::Status && (node.label() == Some(text) || node.value() == Some(text))
    })
}

#[test]
fn switching_channels_uses_the_same_check_and_distinguishes_an_empty_channel() {
    crate::ui::test_both_languages(|language| {
        for (width, mut theme) in [(560.0, Theme::dark()), (1000.0, Theme::light())] {
            let (mut app, send) = checking(false);
            theme.motion = 0.0;
            let mut context = cpui::Context::new(theme);
            context.set_locale(crate::ui::locale(language));
            let mut surface = cpui::Offscreen::new(width, 550.0, 1.0).unwrap();
            app.settings
                .edit_global(|s| s.general.update_channel = UpdateChannel::PreRelease);
            context.frame(&mut surface, &mut app);
            assert!(check_disabled(&context));
            assert!(has_text(&context, &t!("about.checking")));

            send.send(Ok(UpdateManifest {
                stable: None,
                pre_release: Some(test_release()),
            }))
            .unwrap();
            for channel in [
                UpdateChannel::PreRelease,
                UpdateChannel::Stable,
                UpdateChannel::PreRelease,
            ] {
                app.settings
                    .edit_global(|s| s.general.update_channel = channel);
                surface.invalidate();
                context.frame(&mut surface, &mut app);
                let pre_release = channel == UpdateChannel::PreRelease;
                assert_eq!(app.checks.available_update().is_some(), pre_release);
                assert_eq!(
                    has_text(&context, &t!("about.no_published_release")),
                    !pre_release
                );
                assert_eq!(
                    has_text(&context, &test_release().latest_version),
                    pre_release
                );
                assert_eq!(
                    button(&context, &t!("about.open_release_page")).is_some(),
                    pre_release
                );
                assert!(!has_text(&context, &t!("about.up_to_date")));
                assert!(!has_text(&context, &t!("about.update_check_failed")));
                assert!(check_disabled(&context));
                assert!(has_text(&context, &t!("about.update_check_cooldown")));
            }
        }
    });
}

#[test]
fn failed_check_offers_the_release_page_and_allows_retry_after_cooldown() {
    crate::ui::test_both_languages(|language| {
        for (width, mut theme, manual) in [
            (560.0, Theme::dark(), false),
            (1000.0, Theme::light(), true),
        ] {
            let (mut app, send) = checking(manual);
            let message = t!("about.update_check_failed");
            theme.motion = 0.0;
            let mut context = cpui::Context::new(theme);
            context.set_locale(crate::ui::locale(language));
            let mut surface = cpui::Offscreen::new(width, 550.0, 1.0).unwrap();
            send.send(Err(UpdateCheckError::HttpStatus(503))).unwrap();

            for cooling in [true, false] {
                if !cooling {
                    app.checks.manual_retry_at = Some(Instant::now());
                    app.settings
                        .edit_global(|s| s.general.update_channel = UpdateChannel::PreRelease);
                }
                surface.invalidate();
                context.frame(&mut surface, &mut app);
                assert_eq!(check_disabled(&context), cooling);
                assert_eq!(
                    has_text(&context, &t!("about.update_check_cooldown")),
                    cooling
                );
                assert!(!has_text(&context, &t!("about.up_to_date")));
                assert!(app.checks.available_update().is_none());
                let tree = context.accessibility();
                let (_, status) = tree
                    .nodes
                    .iter()
                    .find(|(_, node)| {
                        node.role() != Role::Status
                            && (node.label() == Some(&message) || node.value() == Some(&message))
                    })
                    .expect("failed check in Update status");
                let link =
                    button(&context, &t!("about.open_release_page")).expect("release page link");
                assert!(!link.is_disabled());
                let rect = status.bounds().unwrap();
                let button = link.bounds().unwrap();
                assert!(
                    rect.x0 >= 0.0 && rect.x1 <= button.x0 && button.x1 <= width as f64,
                    "failure message {rect:?}, button {button:?}, viewport {width}"
                );
                assert_eq!(
                    tree.nodes
                        .iter()
                        .filter(|(_, node)| node.role() == Role::Status
                            && node.label() == Some(&message))
                        .count(),
                    usize::from(manual)
                );
            }
        }
    });
}

#[test]
fn a_reply_processed_after_the_cooldown_does_not_start_another_wait() {
    let (mut app, send) = checking(false);
    app.checks.manual_retry_at = Some(Instant::now());
    let mut context = cpui::Context::new(Theme::dark());
    let mut surface = cpui::Offscreen::new(560.0, 550.0, 1.0).unwrap();
    context.frame(&mut surface, &mut app);
    assert!(check_disabled(&context));

    let mut current = test_release();
    current.available_update = None;
    send.send(Ok(UpdateManifest {
        stable: Some(current),
        pre_release: Some(test_release()),
    }))
    .unwrap();
    surface.invalidate();
    context.frame(&mut surface, &mut app);
    assert!(!check_disabled(&context));
    assert!(has_text(&context, &t!("about.up_to_date")));
    assert!(app.checks.available_update().is_none());
}
