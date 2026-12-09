use cpui::{IconName, Theme, Ui};
use rust_i18n::t;

use crate::{
    application::cpu_placement_presets::processor_kind_label,
    cpu_allocation::{LogicalProcessorInfo, LogicalProcessorKind},
    cpu_topology::{CacheDomain, CacheKind, CpuTopology, ProcessorId},
    ui::widgets::CARD_RADIUS,
};

const TILE_GAP: f32 = 4.0;
const MAX_COLUMNS: f32 = 8.0;

pub(super) fn processor_grid(
    ui: &mut Ui<'_>,
    topology: &CpuTopology,
    frequencies: Option<&[u32; 64]>,
    visible: &[(ProcessorId, LogicalProcessorInfo)],
    members: &mut Vec<ProcessorId>,
    valid: bool,
) -> bool {
    let theme = ui.theme();
    let side = tile_side(theme);
    let max_width = MAX_COLUMNS * side + (MAX_COLUMNS - 1.0) * TILE_GAP;
    let multiple_groups =
        visible.first().map(|(id, _)| id.group) != visible.last().map(|(id, _)| id.group);
    let mut legend = [
        LogicalProcessorKind::Performance,
        LogicalProcessorKind::Efficiency,
    ]
    .into_iter()
    .filter(|kind| visible.iter().any(|(_, cpu)| cpu.kind == *kind))
    .peekable();

    ui.column().w_fill().gap(8).children(|ui| {
        if legend.peek().is_some() {
            ui.flow().w_fill().gap(12).children(|ui| {
                for kind in legend {
                    ui.row().items_center().gap(4).children(|ui| {
                        ui.icon(core_icon(kind)).size(theme.font_size_sm);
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
                        let frequency = frequencies
                            .filter(|_| id.group == 0)
                            .and_then(|values| values.get(usize::from(id.number)))
                            .copied()
                            .filter(|&mhz| mhz != 0);
                        if processor_card(
                            ui,
                            *id,
                            cpu,
                            frequency,
                            topology.caches_for_processor(*id),
                            &mut selected,
                            disabled,
                        ) {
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

fn tile_side(theme: Theme) -> f32 {
    theme.control_height_lg.max(62.0 * theme.text_scale)
}

fn processor_card<'a>(
    ui: &mut Ui<'_>,
    id: ProcessorId,
    cpu: &LogicalProcessorInfo,
    max_mhz: Option<u32>,
    caches: impl Iterator<Item = &'a CacheDomain>,
    selected: &mut bool,
    disabled: bool,
) -> bool {
    let theme = ui.theme();
    let side = tile_side(theme);
    let tile_theme = Theme {
        control_height_sm: side,
        radius: CARD_RADIUS as f32,
        border_strong: if *selected {
            theme.accent
        } else {
            theme.border
        },
        secondary: theme.surface.mix(theme.accent, 0.20),
        ..theme
    };
    let unavailable = t!("common.unavailable");
    let frequency = max_mhz.map(|mhz| format!("{mhz} MHz"));
    let frequency_detail = t!(
        "cpu_allocation.maximum_frequency",
        frequency = frequency.as_deref().unwrap_or(&unavailable)
    );
    let (cache, cache_detail) = cache_details(caches);
    let core = format!("{} {}", processor_kind_label(cpu.kind), cpu.core_index);
    let label = format!(
        "G{}:CPU {} ({core})\n{frequency_detail}\n{cache_detail}",
        id.group, id.number
    );

    ui.stack()
        .size(side, side)
        .rounded(CARD_RADIUS)
        .bg_surface()
        .children(|ui| {
            let changed = ui.column().w(side).items_stretch().children(|ui| {
                ui.with_theme(tile_theme, |ui| {
                    ui.toggle(selected, "")
                        .small()
                        .outline()
                        .aria_label(&label)
                        .tooltip(&label)
                        .disabled(disabled)
                        .changed()
                })
            });
            ui.column()
                .size(side, side)
                .items_center()
                .justify_center()
                .gap(1)
                .children(|ui| {
                    ui.icon(core_icon(cpu.kind)).size(theme.font_size);
                    ui.text(format_args!("CPU{}", id.number))
                        .text_sm()
                        .line_height(14)
                        .font_semibold();
                    ui.text(frequency.as_deref().unwrap_or("\u{2014}"))
                        .text_size(11)
                        .line_height(12)
                        .muted();
                    ui.text(cache.as_deref().unwrap_or("\u{2014}"))
                        .text_size(11)
                        .line_height(12)
                        .muted();
                });
            changed
        })
}

fn cache_details<'a>(caches: impl Iterator<Item = &'a CacheDomain>) -> (Option<String>, String) {
    let mut summary = None;
    let mut levels = String::new();
    for cache in caches.filter(|cache| {
        cache.size_bytes != 0 && matches!(cache.kind, CacheKind::Data | CacheKind::Unified)
    }) {
        let size = cache.size_bytes;
        let capacity = if size >= 1024 * 1024 {
            let megabytes = format!("{:.2}", f64::from(size) / (1024.0 * 1024.0));
            format!(
                "{} MB",
                megabytes.trim_end_matches('0').trim_end_matches('.')
            )
        } else if size >= 1024 {
            format!("{} KB", size / 1024)
        } else {
            format!("{size} B")
        };
        let level = cache.level;
        let label = format!("L{level} {capacity}");
        if !levels.is_empty() {
            levels.push('\n');
        }
        levels.push_str(&t!(
            "cpu_allocation.cache_sharing",
            cache = label.as_str(),
            count = cache.processors.len()
        ));
        if summary
            .as_ref()
            .is_none_or(|(previous, _)| (level == 2, level) > (*previous == 2, *previous))
        {
            summary = Some((level, label));
        }
    }
    if levels.is_empty() {
        levels = t!("common.unavailable").into_owned();
    }
    (
        summary.map(|(_, label)| label),
        t!("cpu_allocation.processor_cache", cache = levels).into_owned(),
    )
}

fn core_icon(kind: LogicalProcessorKind) -> IconName {
    match kind {
        LogicalProcessorKind::Performance => IconName::Rocket,
        LogicalProcessorKind::Efficiency => IconName::Leaf,
        LogicalProcessorKind::Standard => IconName::Cpu,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu_topology::{LogicalProcessor, ProcessorGroup};
    use cpui::{
        accesskit::{Node, Role, Toggled},
        App, Context, Key, Offscreen, Theme,
    };

    struct Grid {
        width: f32,
        topology: CpuTopology,
        processors: Vec<(ProcessorId, LogicalProcessorInfo)>,
        members: Vec<ProcessorId>,
        valid: bool,
    }

    impl App for Grid {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            ui.column().w(self.width).children(|ui| {
                let mut frequencies = [0; 64];
                frequencies[0] = 4820;
                processor_grid(
                    ui,
                    &self.topology,
                    Some(&frequencies),
                    &self.processors,
                    &mut self.members,
                    self.valid,
                );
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
        let side = tile_side(theme);
        let active_groups = [(0, 16), (1, 2)];
        let cpu0 = ProcessorId {
            group: 0,
            number: 0,
        };
        let topology = CpuTopology::new(
            active_groups
                .into_iter()
                .flat_map(|(group, count)| {
                    (0..count).map(move |number| {
                        let id = ProcessorId { group, number };
                        LogicalProcessor {
                            id,
                            core: id,
                            efficiency_class: u8::from(number < 8),
                        }
                    })
                })
                .collect(),
            active_groups
                .into_iter()
                .map(|(number, count)| ProcessorGroup {
                    number,
                    active_mask: (1 << count) - 1,
                })
                .collect(),
            vec![
                CacheDomain {
                    level: 2,
                    kind: CacheKind::Unified,
                    size_bytes: 1280 * 1024,
                    processors: vec![cpu0],
                },
                CacheDomain {
                    level: 3,
                    kind: CacheKind::Unified,
                    size_bytes: 24 * 1024 * 1024,
                    processors: vec![cpu0],
                },
            ],
            Vec::new(),
        )
        .expect("processor grid topology");
        let processors = crate::cpu_allocation::logical_processors_for_topology(&topology);
        let mut surface =
            Offscreen::new(620.0, 460.0, 1.0).expect("create processor picker surface");

        for (width, columns) in [(560.0, 8), (side * 4.0 + TILE_GAP * 3.0 + 1.0, 4)] {
            let mut context = Context::new(theme);
            let mut grid = Grid {
                width,
                topology: topology.clone(),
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
            let first_cpu = current[0].label().expect("CPU0 accessibility label");
            assert!(first_cpu.contains("4820 MHz"));
            assert!(first_cpu.contains("L2 1.25 MB") && first_cpu.contains("L3 24 MB"));
            assert!(context
                .accessibility()
                .nodes
                .iter()
                .any(|(_, node)| node.value() == Some("L2 1.25 MB")));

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
