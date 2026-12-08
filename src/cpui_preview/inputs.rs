use cpui::{Response, Ui};

use crate::config::executable_pattern_character;

#[derive(Clone, Copy)]
pub(super) enum InputFormat {
    Unsigned,
    Decimal,
    TimerResolution,
    ClockTime,
    HexColor,
    ExecutableName,
    ExecutablePath,
}

impl InputFormat {
    fn allows(self, text: &str) -> bool {
        match self {
            Self::Unsigned => digits(text),
            Self::Decimal => decimal_draft(text),
            Self::TimerResolution => {
                let text = text.trim();
                let number = ["ms", "mS", "Ms", "MS", "m", "M"]
                    .into_iter()
                    .find_map(|unit| text.strip_suffix(unit))
                    .unwrap_or(text);
                decimal_draft(number.trim_end())
                    && (number == text || number.bytes().any(|byte| byte.is_ascii_digit()))
            }
            Self::ClockTime => {
                let part = |text: &str| {
                    let text = text.trim_start();
                    text.len() <= 2 && digits(text)
                };
                text.split_once(':')
                    .map_or_else(|| part(text), |(hour, minute)| part(hour) && part(minute))
            }
            Self::HexColor => {
                let text = text.trim();
                let hex = text.strip_prefix('#').unwrap_or(text);
                hex.len() <= 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
            }
            Self::ExecutableName => text.chars().all(executable_pattern_character),
            Self::ExecutablePath => text
                .strip_prefix(r"\\?")
                .unwrap_or(text)
                .chars()
                .all(|character| !character.is_ascii_control() && !r#"<>|"*?"#.contains(character)),
        }
    }
}

fn digits(text: &str) -> bool {
    text.bytes().all(|byte| byte.is_ascii_digit())
}

fn decimal_draft(text: &str) -> bool {
    let text = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (number, exponent) = text
        .split_once(['e', 'E'])
        .map_or((text, None), |(number, exponent)| (number, Some(exponent)));
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    digits(whole)
        && digits(fraction)
        && exponent.is_none_or(|exponent| {
            !(whole.is_empty() && fraction.is_empty())
                && digits(exponent.strip_prefix(['+', '-']).unwrap_or(exponent))
        })
}

pub(super) fn restrict(
    ui: &mut Ui<'_>,
    value: &mut String,
    format: InputFormat,
    render: impl FnOnce(&mut Ui<'_>, &mut String) -> Response,
) -> (Response, bool) {
    let before = value.clone();
    let response = render(ui, value);
    if response.changed() && !format.allows(value) {
        // Reject the whole edit so mixed pasted text cannot become a different setting.
        *value = before;
        ui.request_repaint();
        return (response, false);
    }
    (response, response.changed())
}

#[cfg(test)]
mod tests {
    use cpui::{
        accesskit::{Action, ActionData, ActionRequest, Role, TreeId},
        App, Context, Offscreen, Theme,
    };

    use super::*;

    #[test]
    fn field_formats_accept_partial_drafts_and_reject_incompatible_characters() {
        use InputFormat::*;

        for (format, accepted, rejected) in [
            (Unsigned, "001", "1e3"),
            (Decimal, ".1e-", "1.2.3"),
            (Decimal, "-0", "1 MB"),
            (TimerResolution, "1e-1 MS", "1 MHz"),
            (ClockTime, " 9: 5", "12:30:00"),
            (HexColor, "#99ab", "99#abc"),
            (HexColor, "#F5A201", "#1234567"),
            (ExecutableName, "範例*?.exe", r"Apps\sample.exe"),
            (ExecutablePath, r"\\?\C:\Apps\範例.exe", r"C:\Apps\*.exe"),
        ] {
            assert!(format.allows(accepted), "{accepted}");
            assert!(!format.allows(rejected), "{rejected}");
            assert!(format.allows(""));
        }
    }

    #[test]
    fn restricted_text_input_rejects_keyboard_text_and_mixed_replacements() {
        struct IntegerField(String);
        impl App for IntegerField {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                restrict(ui, &mut self.0, InputFormat::Unsigned, |ui, value| {
                    ui.text_input(value).aria_label("Value").response()
                });
            }
        }

        let mut app = IntegerField(String::new());
        let mut surface = Offscreen::new(240.0, 90.0, 1.0).expect("input surface");
        let mut context = Context::new(Theme::dark());
        context.frame(&mut surface, &mut app);
        let (id, _) = context
            .accessibility()
            .nodes
            .into_iter()
            .find(|(_, node)| node.role() == Role::TextInput && node.label() == Some("Value"))
            .expect("number field");
        let action = |context: &mut Context, action, data| {
            assert!(context.accessibility_action(ActionRequest {
                action,
                target_tree: TreeId::ROOT,
                target_node: id,
                data,
            }));
        };
        action(&mut context, Action::Focus, None);
        context.frame(&mut surface, &mut app);
        context.input.text.push('x');
        context.frame(&mut surface, &mut app);
        assert!(app.0.is_empty());
        context.input.text.push_str("42");
        context.frame(&mut surface, &mut app);
        assert_eq!(app.0, "42");

        action(
            &mut context,
            Action::SetValue,
            Some(ActionData::Value("10ms".into())),
        );
        context.frame(&mut surface, &mut app);
        assert_eq!(app.0, "42");
        assert!(context
            .accessibility()
            .nodes
            .iter()
            .any(|(node_id, node)| *node_id == id && node.value() == Some("42")));
    }
}
