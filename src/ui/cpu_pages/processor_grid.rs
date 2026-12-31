use std::collections::BTreeMap;

use cpui::{IconName, Theme, Ui};
use rust_i18n::t;

use crate::{
    application::cpu_placement_presets::{processor_kind_label, ProcessorClockQuery},
    cpu_topology::{
        CacheDomain, CacheKind, CpuTopology, LogicalProcessorInfo, LogicalProcessorKind,
        ProcessorId,
    },
    memory_units::{KIBIBYTE, MEBIBYTE},
    ui::{icons::overlay_icon, widgets::CARD_RADIUS},
};

const TILE_GAP: f32 = 6.0;
const MAX_COLUMNS: f32 = 8.0;

pub(super) fn visible_processors(
    topology: &CpuTopology,
    hard: bool,
) -> Vec<(ProcessorId, LogicalProcessorInfo)> {
    topology
        .logical_processors()
        .into_iter()
        .filter(|(id, _)| !hard || id.group == 0)
        .collect()
}

pub(super) fn selection_grid(
    ui: &mut Ui<'_>,
    topology: &CpuTopology,
    visible: &[(ProcessorId, LogicalProcessorInfo)],
    members: &mut Vec<ProcessorId>,
    show_count: bool,
    editable: bool,
) -> bool {
    if show_count {
        ui.text(t!(
            "cpu_allocation.preset_selected_count",
            count = members.len(),
            total = visible.len()
        ))
        .muted();
    }
    let frequencies = ProcessorClockQuery::for_topology(topology).and_then(|query| {
        let group = query.group;
        ui.local_mut(
            ("processor-reported-clocks", group.number, group.active_mask),
            || query.read(),
            |frequencies| *frequencies,
        )
    });
    processor_grid(
        ui,
        topology,
        frequencies.as_ref(),
        visible,
        members,
        editable,
    )
}

pub(super) fn processor_grid(
    ui: &mut Ui<'_>,
    topology: &CpuTopology,
    frequencies: Option<&[u32; 64]>,
    visible: &[(ProcessorId, LogicalProcessorInfo)],
    members: &mut Vec<ProcessorId>,
    editable: bool,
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
        if topology.groups().len() > 1 {
            ui.text(t!(if multiple_groups {
                "cpu_allocation.cross_group_hint"
            } else {
                "cpu_allocation.group_zero_hint"
            }))
            .text_sm()
            .muted()
            .w_fill();
        }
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
            let summary = processor_summary(topology, frequencies, group);
            if !summary.is_empty() {
                ui.text(summary).text_sm().muted().w_fill();
            }
            ui.flow()
                .w_fill()
                .max_w(max_width)
                .gap(TILE_GAP)
                .children(|ui| {
                    for (id, cpu) in group {
                        let index = members.iter().position(|member| member == id);
                        let mut selected = index.is_some();
                        let disabled = !editable || (selected && members.len() == 1);
                        if processor_card(
                            ui,
                            *id,
                            cpu,
                            reported_clock(*id, frequencies),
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
    theme.control_height_lg.max(52.0 * theme.text_scale)
}

fn reported_clock(id: ProcessorId, frequencies: Option<&[u32; 64]>) -> Option<u32> {
    frequencies
        .filter(|_| id.group == 0)
        .and_then(|values| values.get(usize::from(id.number)))
        .copied()
        .filter(|&mhz| mhz != 0)
}

fn processor_summary(
    topology: &CpuTopology,
    frequencies: Option<&[u32; 64]>,
    group: &[(ProcessorId, LogicalProcessorInfo)],
) -> String {
    let mut readings = Vec::new();
    let frequencies = group
        .iter()
        .filter_map(|(id, _)| reported_clock(*id, frequencies));
    if let Some(min) = frequencies.clone().min() {
        let max = frequencies.max().unwrap_or(min);
        let frequency = if min == max {
            format!("{min} MHz")
        } else {
            format!("{min}–{max} MHz")
        };
        readings.push(t!("cpu_allocation.reported_clock", frequency = frequency).into_owned());
    }

    let mut sizes_by_level = BTreeMap::<u8, (u32, u32)>::new();
    for cache in topology
        .caches()
        .iter()
        .filter(|cache| visible_cache(cache))
    {
        if cache
            .processors
            .iter()
            .any(|id| group.binary_search_by_key(id, |(cpu, _)| *cpu).is_ok())
        {
            let size = cache.size_bytes;
            let (min, max) = sizes_by_level.entry(cache.level).or_insert((size, size));
            *min = (*min).min(size);
            *max = (*max).max(size);
        }
    }
    readings.extend(sizes_by_level.into_iter().map(|(level, (min, max))| {
        let low = cache_capacity(min);
        if min == max {
            format!("L{level} {low}")
        } else {
            format!("L{level} {low}–{}", cache_capacity(max))
        }
    }));
    readings.join(" · ")
}

fn processor_card<'a>(
    ui: &mut Ui<'_>,
    id: ProcessorId,
    cpu: &LogicalProcessorInfo,
    reported_mhz: Option<u32>,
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
            theme.border.mix(theme.accent, 0.5)
        } else {
            theme.border
        },
        secondary: theme.surface.mix(theme.accent, 0.16),
        ..theme
    };
    let unavailable = t!("common.unavailable");
    let frequency = reported_mhz.map(|mhz| format!("{mhz} MHz"));
    let frequency_detail = t!(
        "cpu_allocation.reported_clock",
        frequency = frequency.as_deref().unwrap_or(&unavailable)
    );
    let cache_detail = cache_details(caches);
    let core = format!("{} {}", processor_kind_label(cpu.kind), cpu.core_index);
    let label = format!(
        "G{}:CPU {} ({core})\n{frequency_detail}\n{cache_detail}",
        id.group, id.number
    );

    let tile = ui
        .stack()
        .size(side, side)
        .rounded(CARD_RADIUS)
        .bg_surface();
    let content = |ui: &mut Ui<'_>| {
        let changed = ui.column().w(side).items_stretch().children(|ui| {
            ui.with_theme(tile_theme, |ui| {
                ui.toggle(selected, "")
                    .small()
                    .outline()
                    .aria_label(&label)
                    .when(!disabled, |toggle| toggle.tooltip(&label))
                    .disabled(disabled)
                    .changed()
            })
        });
        ui.column()
            .size(side, side)
            .items_center()
            .justify_center()
            .gap(4)
            .children(|ui| {
                overlay_icon(ui, core_icon(cpu.kind), theme.font_size, theme.foreground);
                ui.text(format_args!("CPU{}", id.number))
                    .text_sm()
                    .font_semibold();
            });
        changed
    };
    if disabled {
        // Disabled toggles cannot receive hover, but their details remain useful.
        let (_, tile) = tile.children_with_response(content);
        ui.tooltip(&tile, &label);
        false
    } else {
        tile.children(content)
    }
}

fn visible_cache(cache: &CacheDomain) -> bool {
    cache.size_bytes != 0 && matches!(cache.kind, CacheKind::Data | CacheKind::Unified)
}

fn cache_capacity(size: u32) -> String {
    let size = u64::from(size);
    if size >= MEBIBYTE {
        let mebibytes = format!("{:.2}", size as f64 / MEBIBYTE as f64);
        format!(
            "{} MiB",
            mebibytes.trim_end_matches('0').trim_end_matches('.')
        )
    } else if size >= KIBIBYTE {
        format!("{} KiB", size / KIBIBYTE)
    } else {
        format!("{size} B")
    }
}

fn cache_details<'a>(caches: impl Iterator<Item = &'a CacheDomain>) -> String {
    let mut levels = String::new();
    for cache in caches.filter(|cache| visible_cache(cache)) {
        let label = format!("L{} {}", cache.level, cache_capacity(cache.size_bytes));
        if !levels.is_empty() {
            levels.push('\n');
        }
        levels.push_str(&t!(
            "cpu_allocation.cache_sharing",
            cache = label.as_str(),
            count = cache.processors.len()
        ));
    }
    if levels.is_empty() {
        levels = t!("common.unavailable").into_owned();
    }
    t!("cpu_allocation.processor_cache", cache = levels).into_owned()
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
                frequencies[1] = 3350;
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
    fn processor_tiles_wrap_in_group_order_and_toggle_with_keyboard_and_pointer() {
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
                    level: 2,
                    kind: CacheKind::Unified,
                    size_bytes: 2 * 1024 * 1024,
                    processors: vec![ProcessorId { number: 1, ..cpu0 }],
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
        assert!(ProcessorClockQuery::for_topology(&topology).is_none());
        let processors = topology.logical_processors();
        let mut surface =
            Offscreen::new(620.0, 460.0, 1.0).expect("create processor picker surface");

        for (width, columns) in [(470.0, 8), (side * 4.0 + TILE_GAP * 3.0 + 1.0, 4)] {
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
            let clock = t!("cpu_allocation.reported_clock", frequency = "4820 MHz");
            assert!(first_cpu.contains(clock.as_ref()));
            assert!(first_cpu.contains("L2 1.25 MiB") && first_cpu.contains("L3 24 MiB"));
            let clock_range = t!("cpu_allocation.reported_clock", frequency = "3350–4820 MHz");
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.value().is_some_and(|value| {
                    value.contains(clock_range.as_ref())
                        && value.contains("L2 1.25 MiB–2 MiB")
                        && value.contains("L3 24 MiB")
                })
            }));

            context.input.push_key(Key::Tab);
            context.frame(&mut surface, &mut grid);
            context.input.push_key(Key::Space);
            context.frame(&mut surface, &mut grid);
            assert_eq!(grid.members, [processors[0].0, processors[1].0]);
            assert_eq!(tiles(&context)[1].toggled(), Some(Toggled::True));

            // Press the core icon in the upper half of the second tile.
            let tile = current[1].bounds().expect("second processor tile");
            context.input.pointer = Some((
                tile.x0.midpoint(tile.x1) as f32,
                tile.y0 as f32 + side / 3.0,
            ));
            (context.input.pressed, context.input.down) = (true, true);
            context.frame(&mut surface, &mut grid);
            (context.input.released, context.input.down) = (true, false);
            context.frame(&mut surface, &mut grid);
            assert_eq!(grid.members, [processors[0].0]);

            grid.valid = false;
            surface.invalidate();
            context.frame(&mut surface, &mut grid);
            assert!(tiles(&context).iter().all(Node::is_disabled));
        }
    }
}
