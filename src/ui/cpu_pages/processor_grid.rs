use cpui::{IconName, Ui};
use rust_i18n::t;

use crate::{
    application::cpu_placement_presets::processor_kind_label,
    cpu_allocation::{LogicalProcessorInfo, LogicalProcessorKind},
    cpu_topology::ProcessorId,
};

const TILE_GAP: f32 = 4.0;
const MAX_COLUMNS: f32 = 8.0;

pub(super) fn processor_grid(
    ui: &mut Ui<'_>,
    visible: &[(ProcessorId, LogicalProcessorInfo)],
    members: &mut Vec<ProcessorId>,
    valid: bool,
) -> bool {
    let theme = ui.theme();
    let side = theme.control_height_lg.max(theme.font_size_sm * 4.0);
    let max_width = MAX_COLUMNS * side + (MAX_COLUMNS - 1.0) * TILE_GAP;
    let tile_theme = cpui::Theme {
        control_height_sm: side,
        spacing: 2.0,
        secondary: theme.surface.mix(theme.accent, 0.25),
        ..theme
    };
    let multiple_groups =
        visible.first().map(|(id, _)| id.group) != visible.last().map(|(id, _)| id.group);
    let mut legend = [
        LogicalProcessorKind::Performance,
        LogicalProcessorKind::Efficiency,
    ]
    .into_iter()
    .filter_map(|kind| {
        let icon = core_icon(kind)?;
        visible
            .iter()
            .any(|(_, cpu)| cpu.kind == kind)
            .then_some((kind, icon))
    })
    .peekable();

    ui.column().w_fill().gap(8).children(|ui| {
        if legend.peek().is_some() {
            ui.flow().w_fill().gap(12).children(|ui| {
                for (kind, icon) in legend {
                    ui.row().items_center().gap(4).children(|ui| {
                        ui.icon(icon).size(theme.font_size_sm);
                        ui.text(processor_kind_label(kind)).text_sm();
                    });
                }
            });
        }
        let mut edited = false;
        for group in visible.chunk_by(|(a, _), (b, _)| a.group == b.group) {
            if multiple_groups {
                ui.text(t!(
                    "cpu_allocation.processor_group_preset",
                    group = group[0].0.group
                ))
                .text_sm();
            }
            ui.flow()
                .w_fill()
                .max_w(max_width)
                .gap(TILE_GAP)
                .children(|ui| {
                    for (id, cpu) in group {
                        let index = members.iter().position(|member| member == id);
                        let mut selected = index.is_some();
                        let disabled = !valid || (selected && members.len() == 1);
                        let core = format!("{} {}", processor_kind_label(cpu.kind), cpu.core_index);
                        let label = format!("G{}:CPU {} ({core})", id.group, id.number);
                        let changed = ui.stack().size(side, side).children(|ui| {
                            let changed = ui.column().w(side).items_stretch().children(|ui| {
                                ui.with_theme(tile_theme, |ui| {
                                    ui.toggle(&mut selected, format!("CPU{}", id.number))
                                        .small()
                                        .outline()
                                        .aria_label(label)
                                        .disabled(disabled)
                                        .changed()
                                })
                            });
                            if let Some(icon) = core_icon(cpu.kind) {
                                ui.icon(icon)
                                    .size(theme.font_size_sm)
                                    .text_color(theme.muted_foreground)
                                    .self_start()
                                    .justify_self_end()
                                    .offset(-4, 3);
                            }
                            changed
                        });
                        if changed {
                            if let Some(index) = index {
                                members.remove(index);
                            } else {
                                members.push(*id);
                            }
                            edited = true;
                        }
                    }
                });
        }
        edited
    })
}

fn core_icon(kind: LogicalProcessorKind) -> Option<IconName> {
    match kind {
        LogicalProcessorKind::Performance => Some(IconName::Zap),
        LogicalProcessorKind::Efficiency => Some(IconName::Leaf),
        LogicalProcessorKind::Standard => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpui::{
        accesskit::{Node, Role, Toggled},
        App, Context, Key, Offscreen, Theme,
    };

    struct Grid {
        width: f32,
        processors: Vec<(ProcessorId, LogicalProcessorInfo)>,
        members: Vec<ProcessorId>,
        valid: bool,
    }

    impl App for Grid {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            ui.column().w(self.width).children(|ui| {
                processor_grid(ui, &self.processors, &mut self.members, self.valid);
            });
        }
    }

    fn tiles(context: &Context) -> Vec<Node> {
        context
            .accessibility()
            .nodes
            .into_iter()
            .filter_map(|(_, node)| (node.role() == Role::Button).then_some(node))
            .collect()
    }

    #[test]
    fn processor_tiles_wrap_in_group_order_and_toggle_with_keyboard() {
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let side = theme.control_height_lg.max(theme.font_size_sm * 4.0);
        let processors = [(0, 12), (1, 2)]
            .into_iter()
            .flat_map(|(group, count)| {
                (0..count).map(move |number| {
                    let index = usize::from(number);
                    (
                        ProcessorId { group, number },
                        LogicalProcessorInfo {
                            index,
                            core_index: index / 2,
                            kind: if number < 8 {
                                LogicalProcessorKind::Performance
                            } else {
                                LogicalProcessorKind::Efficiency
                            },
                            efficiency_class: u8::from(number < 8),
                        },
                    )
                })
            })
            .collect::<Vec<_>>();
        let mut surface =
            Offscreen::new(560.0, 420.0, 1.0).expect("create processor picker surface");

        for (width, columns) in [(500.0, 8), (side * 4.0 + TILE_GAP * 3.0 + 1.0, 4)] {
            let mut context = Context::new(theme);
            let mut grid = Grid {
                width,
                processors: processors.clone(),
                members: vec![processors[0].0],
                valid: true,
            };
            context.frame(&mut surface, &mut grid);
            let current = tiles(&context);
            assert_eq!(current.len(), processors.len());
            for (index, (node, (id, _))) in current.iter().zip(&processors).enumerate() {
                let rect = node.bounds().expect("processor tile bounds");
                assert!((rect.width() - f64::from(side)).abs() < 0.5);
                assert!((rect.height() - f64::from(side)).abs() < 0.5);
                let expected = format!("G{}:CPU {} (", id.group, id.number);
                assert!(node
                    .label()
                    .is_some_and(|label| label.starts_with(&expected)));
                let starts_row = usize::from(id.number) % columns == 0;
                if let Some(previous) = index.checked_sub(1).and_then(|i| current[i].bounds()) {
                    if starts_row {
                        assert!(rect.x0 < previous.x0 && rect.y0 > previous.y0);
                    } else {
                        assert!(rect.x0 > previous.x0 && (rect.y0 - previous.y0).abs() < 0.5);
                    }
                }
            }
            assert_eq!(current[0].toggled(), Some(Toggled::True));
            assert!(current[0].is_disabled());
            assert_eq!(current[1].toggled(), Some(Toggled::False));

            context.input.push_key(Key::Tab);
            context.frame(&mut surface, &mut grid);
            context.input.push_key(Key::Space);
            context.frame(&mut surface, &mut grid);
            assert_eq!(grid.members, [processors[0].0, processors[1].0]);
            assert_eq!(tiles(&context)[1].toggled(), Some(Toggled::True));

            grid.valid = false;
            surface.invalidate();
            context.frame(&mut surface, &mut grid);
            assert!(tiles(&context).iter().all(Node::is_disabled));
        }
    }
}
