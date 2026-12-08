use std::{ops::RangeInclusive, str::FromStr};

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
                let part = |text: &str, maximum: u8| {
                    let text = text.trim_start();
                    text.len() <= 2
                        && digits(text)
                        && (text.is_empty() || text.parse::<u8>().is_ok_and(|n| n <= maximum))
                };
                text.split_once(':').map_or_else(
                    || part(text, 23),
                    |(hour, minute)| part(hour, 23) && part(minute, 59),
                )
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

pub(super) fn restrict_unsigned<N: Ord + FromStr + ToString>(
    ui: &mut Ui<'_>,
    raw: &mut String,
    range: &RangeInclusive<N>,
    render: impl FnOnce(&mut Ui<'_>, &mut String) -> Response,
) -> (Response, bool) {
    let (response, edited) = restrict(ui, raw, InputFormat::Unsigned, render);
    let limit = ui.local_mut(
        ("integer-lower-bound", response.id()),
        || false,
        |pending| {
            let check = edited || *pending;
            *pending = false;
            if !check || raw.is_empty() {
                return None;
            }
            match raw.parse::<N>() {
                Ok(value) if value < *range.start() => {
                    // A positive prefix can still become valid with another digit.
                    *pending = response.focused()
                        && !response.submitted()
                        && !raw.bytes().all(|byte| byte == b'0');
                    (!*pending).then_some(range.start())
                }
                Ok(value) if value <= *range.end() => None,
                _ => Some(range.end()),
            }
        },
    );
    if let Some(limit) = limit {
        *raw = limit.to_string();
        ui.request_repaint();
    }
    (response, edited || limit.is_some())
}

#[cfg(test)]
mod tests {
    use cpui::{
        accesskit::{Action, ActionData, ActionRequest, Role, TreeId},
        App, Context, Key, Offscreen, Theme,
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
            (ClockTime, "23:59", "24:59"),
            (ClockTime, "09:", "09:60"),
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

    #[test]
    fn unsigned_input_applies_bounds_without_blocking_multidigit_entry() {
        struct BoundedField(String);
        impl App for BoundedField {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                restrict_unsigned(ui, &mut self.0, &(250_u64..=900), |ui, raw| {
                    ui.text_input(raw).aria_label("Interval").response()
                });
                ui.button("Next");
            }
        }

        let mut app = BoundedField("500".into());
        let mut surface = Offscreen::new(240.0, 90.0, 1.0).expect("input surface");
        let mut context = Context::new(Theme::dark());
        context.frame(&mut surface, &mut app);
        let id = |label| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| node.label() == Some(label))
                .expect("control")
                .0
        };
        let (input, next) = (id("Interval"), id("Next"));
        let action = |context: &mut Context, id, action, data| {
            assert!(context.accessibility_action(ActionRequest {
                action,
                target_tree: TreeId::ROOT,
                target_node: id,
                data,
            }));
        };
        let set = |context: &mut Context, text: &str| {
            action(
                context,
                input,
                Action::SetValue,
                Some(ActionData::Value(text.into())),
            );
        };
        for (raw, expected) in [("14", "250"), ("18446744073709551616", "900")] {
            set(&mut context, raw);
            context.frame(&mut surface, &mut app);
            assert_eq!(app.0, expected);
        }

        action(&mut context, input, Action::Focus, None);
        context.frame(&mut surface, &mut app);
        set(&mut context, "");
        context.frame(&mut surface, &mut app);
        for (key, displayed) in [('4', "4"), ('0', "40"), ('0', "400")] {
            context.input.text.push(key);
            context.frame(&mut surface, &mut app);
            assert_eq!(app.0, displayed);
        }

        set(&mut context, "40");
        context.frame(&mut surface, &mut app);
        context.input.keys.push(Key::Enter);
        context.frame(&mut surface, &mut app);
        assert_eq!(app.0, "250");

        set(&mut context, "50");
        context.frame(&mut surface, &mut app);
        assert_eq!(app.0, "50");
        action(&mut context, next, Action::Focus, None);
        context.frame(&mut surface, &mut app);
        assert_eq!(app.0, "250");
    }
}
