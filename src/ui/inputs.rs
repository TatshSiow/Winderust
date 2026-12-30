use std::{ops::RangeInclusive, str::FromStr};

use cpui::{accesskit::Role, IconName, Key, Response, Ui};

use crate::config::executable_pattern_character;

#[derive(Clone, Copy)]
pub(super) enum InputFormat {
    Unsigned,
    Decimal,
    TimerResolution,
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

pub(super) fn percentage_input(
    ui: &mut Ui<'_>,
    raw: &mut String,
    label: &str,
    width: i32,
    maximum: u64,
) -> bool {
    restrict_unsigned(ui, raw, &(0..=maximum), |ui, raw| {
        ui.text_input(raw).w(width).aria_label(label).response()
    })
    .1
}

fn step_button(ui: &mut Ui<'_>, increase: bool, enabled: bool) -> bool {
    let locale = ui.locale();
    let (label, icon) = if increase {
        (locale.increase, IconName::Plus)
    } else {
        (locale.decrease, IconName::Minus)
    };
    ui.button(label)
        .icon(icon)
        .icon_only()
        .outline()
        .tooltip(label)
        .disabled(!enabled)
        .clicked()
}

fn spin_input<N: cpui::Num + Ord + FromStr + ToString>(
    ui: &mut Ui<'_>,
    raw: &mut String,
    value: Option<N>,
    range: &RangeInclusive<N>,
    label: &str,
    width: i32,
) -> (Response, bool) {
    restrict_unsigned(ui, raw, range, |ui, raw| {
        ui.text_input(raw)
            .w(width)
            .aria_label(label)
            .aria_role(Role::SpinButton)
            .when_some(value, |input, value| {
                input.aria_range(value.to_f64(), range.start().to_f64(), range.end().to_f64())
            })
            .response()
    })
}

pub(super) fn percentage_number_input(
    ui: &mut Ui<'_>,
    value: &mut u32,
    range: &RangeInclusive<u32>,
    label: &str,
) -> bool {
    bounded_number_input(ui, value, range, label, 112, true)
}

pub(super) fn bounded_number_input<N: cpui::Num + Ord + FromStr + ToString>(
    ui: &mut Ui<'_>,
    value: &mut N,
    range: &RangeInclusive<N>,
    label: &str,
    width: i32,
    around: bool,
) -> bool {
    let before = *value;
    let (min, max) = N::bounds(range);
    let range = min..=max;
    let step = N::from_f64(1.0);
    let mut raw = ui
        .local("numeric-input", || None::<String>)
        .unwrap_or_else(|| before.to_string());
    let response = ui.row().gap(4).items_center().children(|ui| {
        if around && step_button(ui, false, before > min) {
            *value = cpui::Num::clamp_to(before.offset(step, false), min, max);
            raw = value.to_string();
        }
        let (response, changed) = spin_input(ui, &mut raw, Some(*value), &range, label, width);
        if changed {
            if let Ok(typed) = raw.parse::<N>() {
                if range.contains(&typed) {
                    *value = typed;
                }
            }
        }
        let decrease = !around && step_button(ui, false, *value > min);
        if step_button(ui, true, *value < max) || ui.key_pressed_on(&response, Key::Up) {
            *value = cpui::Num::clamp_to(value.offset(step, true), min, max);
            raw = value.to_string();
        } else if decrease || ui.key_pressed_on(&response, Key::Down) {
            *value = cpui::Num::clamp_to(value.offset(step, false), min, max);
            raw = value.to_string();
        }
        response
    });
    if response.focused() {
        super::lifecycle::keep_window_draft();
    }
    ui.local_mut(
        "numeric-input",
        || None::<String>,
        |draft| {
            *draft = response.focused().then_some(raw);
        },
    );
    if *value != before {
        ui.request_repaint();
    }
    *value != before
}

pub(super) fn slider_stepper(
    ui: &mut Ui<'_>,
    text: &mut String,
    previous: u64,
    allowed: &RangeInclusive<u64>,
    label: &str,
) -> bool {
    let mut value = text
        .parse::<u64>()
        .ok()
        .filter(|n| allowed.contains(n))
        .unwrap_or_else(|| previous.clamp(*allowed.start(), *allowed.end()));
    ui.row()
        .w_fill()
        .max_w(320)
        .gap(8)
        .items_center()
        .children(|ui| {
            let moved = ui
                .slider(&mut value, allowed.clone())
                .aria_label(label)
                .changed();
            if moved {
                *text = value.to_string();
            }
            stepper(ui, text, allowed, label) || moved
        })
}

pub(super) fn stepper(
    ui: &mut Ui<'_>,
    text: &mut String,
    allowed: &RangeInclusive<u64>,
    label: &str,
) -> bool {
    ui.row()
        .gap(4)
        .items_center()
        .children(|ui| draft_stepper(ui, text, None, allowed, 1, label, 80))
}

pub(super) fn draft_stepper<N: cpui::Num + Ord + FromStr + ToString>(
    ui: &mut Ui<'_>,
    raw: &mut String,
    previous: Option<N>,
    range: &RangeInclusive<N>,
    step: N,
    label: &str,
    width: i32,
) -> bool {
    let (min, max) = (*range.start(), *range.end());
    let draft = raw.parse::<N>().ok().filter(|n| range.contains(n));
    let value = draft.or(previous);
    let decrease = step_button(ui, false, value.is_some_and(|n| n > min));
    let (response, edited) = spin_input(ui, raw, draft, range, label, width);
    let increase = step_button(ui, true, value.is_some_and(|n| n < max));
    let up = increase || draft.is_some_and(|n| n < max && ui.key_pressed_on(&response, Key::Up));
    let down =
        decrease || draft.is_some_and(|n| n > min && ui.key_pressed_on(&response, Key::Down));
    if let Some(value) = value.filter(|_| up || down) {
        *raw = value.offset(step, up).clamp(min, max).to_string();
        ui.request_repaint();
        return true;
    }
    edited
}

#[cfg(test)]
mod tests {
    use cpui::{
        accesskit::{Action, ActionData, ActionRequest, TreeId},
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
    fn stepper_respects_bounds_and_partial_drafts_for_typing_and_stepping() {
        struct BoundedField(String);
        impl App for BoundedField {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                stepper(ui, &mut self.0, &(250..=900), "Interval");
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
        let tree = context.accessibility();
        let spin = &tree.nodes.iter().find(|(id, _)| *id == input).unwrap().1;
        assert_eq!(spin.role(), Role::SpinButton);
        assert!(spin.supports_action(Action::Increment) && spin.supports_action(Action::Decrement));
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
        context.input.keys.push(Key::Up);
        context.frame(&mut surface, &mut app);
        assert!(app.0.is_empty());
        for (key, displayed) in [('4', "4"), ('0', "40"), ('0', "400")] {
            context.input.text.push(key);
            context.frame(&mut surface, &mut app);
            assert_eq!(app.0, displayed);
        }
        action(&mut context, input, Action::Increment, None);
        context.frame(&mut surface, &mut app);
        assert_eq!(app.0, "401");
        context.input.keys.push(Key::Down);
        context.frame(&mut surface, &mut app);
        assert_eq!(app.0, "400");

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
