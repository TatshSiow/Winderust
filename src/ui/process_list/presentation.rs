//! A row carries an opaque choice from the current menu. Labels are already
//! localized. No process targets, native handles or action callbacks enter here.
use std::borrow::Cow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request<T> {
    Apply(T),
    Restore(T),
}

pub struct Row<T> {
    pub label: Cow<'static, str>,
    pub checked: Option<bool>,
    pub request: Option<Request<T>>,
}

impl<T> Row<T> {
    fn new(label: Cow<'static, str>, checked: Option<bool>, enabled: bool, key: T) -> Self {
        let request = if checked == Some(true) {
            Request::Restore(key)
        } else {
            Request::Apply(key)
        };
        Self {
            label,
            checked,
            request: enabled.then_some(request),
        }
    }
}

pub fn efficiency<T>(
    choices: [(bool, Cow<'static, str>, T); 2],
    current: Option<bool>,
    enabled: bool,
) -> [Row<T>; 2] {
    choices.map(|(value, label, key)| {
        Row::new(
            label,
            current.map(|observed| observed == value),
            enabled,
            key,
        )
    })
}

pub fn priorities<'a, V: PartialEq + 'a, T: 'a>(
    choices: impl Iterator<Item = (V, Cow<'static, str>, T)> + 'a,
    current: &'a [V],
    enabled: bool,
) -> impl Iterator<Item = Row<T>> + 'a {
    choices.map(move |(value, label, key)| {
        Row::new(label, Some(current.contains(&value)), enabled, key)
    })
}
