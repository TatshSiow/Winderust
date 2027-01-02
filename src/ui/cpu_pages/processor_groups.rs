use cpui::{Theme, Ui};
use rust_i18n::t;

use super::{
    processor_grid, read_topology, saved_selection_error, selection_text, verify_selection,
    CpuAllocationPreset, CpuSelection, CpuTopology, Editor,
};
use crate::{
    application::cpu_placement_presets::{ProcessorClockQuery, SoftMappingPreview},
    cpu_topology::{LogicalProcessorInfo, ProcessorId},
    ui::widgets::{setting_row, settings_card, settings_section},
};

pub(super) struct Layout {
    topology: CpuTopology,
    visible: Vec<(ProcessorId, LogicalProcessorInfo)>,
    clocks: Option<[u32; 64]>,
    mapping: Option<SoftMappingPreview>,
}

impl Layout {
    fn snapshot(topology: CpuTopology) -> Box<Self> {
        Box::new(Self {
            visible: topology.logical_processors(),
            clocks: ProcessorClockQuery::for_topology(&topology).and_then(|query| query.read()),
            mapping: None,
            topology,
        })
    }

    fn mappings(
        &mut self,
        ui: &mut Ui<'_>,
        read: impl FnOnce(&CpuTopology) -> Option<SoftMappingPreview>,
    ) {
        if self.topology.groups().len() < 2 {
            return;
        }
        if ui
            .button(t!("processor_groups.check_mappings"))
            .outline()
            .clicked()
        {
            self.mapping = read(&self.topology);
        }
        let Some(mapping) = &self.mapping else { return };
        match mapping {
            SoftMappingPreview::Unavailable => {
                ui.alert(t!("processor_groups.mapping_unavailable"))
                    .tone(cpui::Tone::Warning);
            }
            SoftMappingPreview::Checked { missing, allocated } => {
                let total = self.visible.len();
                ui.text(t!(
                    "processor_groups.mapping_coverage",
                    mapped = total - missing.count,
                    total = total,
                    missing = missing.count,
                    allocated = allocated.count
                ))
                .w_fill();
                super::cpu_allocation::soft_mapping_members(ui, missing, allocated);
                ui.text(t!("processor_groups.mapping_scope"))
                    .w_fill()
                    .muted();
            }
        }
    }
}

impl Editor {
    pub(in crate::ui) fn leave_processor_groups(&mut self) {
        self.group_preview = None;
    }

    pub(super) fn processor_groups(&mut self, ui: &mut Ui<'_>, presets: &[CpuAllocationPreset]) {
        settings_section(ui, &t!("processor_groups.layout"), |ui| {
            settings_card(ui).children(|ui| {
                let refresh = ui.row().w_fill().gap(12).items_center().children(|ui| {
                    ui.text(t!("processor_groups.snapshot")).w_fill().muted();
                    ui.button(t!("settings.refresh")).outline().clicked()
                });
                if refresh {
                    self.leave_processor_groups();
                }
                let preview = self.group_preview.get_or_insert_with(|| {
                    read_topology(ui, "cpu_allocation.topology_unavailable").map(Layout::snapshot)
                });
                let Ok(snapshot) = preview else {
                    ui.text(t!("cpu_allocation.layout_unknown")).w_fill();
                    return;
                };
                ui.text(t!(
                    "processor_groups.summary",
                    groups = snapshot.topology.groups().len(),
                    processors = snapshot.visible.len()
                ))
                .font_medium();
                snapshot.mappings(ui, SoftMappingPreview::read_layout);
                let layout = &snapshot.topology;
                ui.collapsible(t!("processor_groups.review"))
                    .default_open(false)
                    .children(|ui| {
                        if presets.is_empty() {
                            ui.text(t!("common.no_presets")).muted();
                        }
                        for preset in presets {
                            ui.text(&preset.name).font_medium().w_fill();
                            ui.text(selection_text(&preset.selection)).muted().w_fill();
                            ui.text(preset_scope(&preset.selection, layout)).w_fill();
                        }
                    });
                let theme = Theme {
                    disabled_opacity: 1.0,
                    ..ui.theme()
                };
                ui.with_theme(theme, |ui| {
                    processor_grid::processor_grid(
                        ui,
                        layout,
                        snapshot.clocks.as_ref(),
                        &snapshot.visible,
                        &mut Vec::new(),
                        false,
                    );
                });
            });
        });
        settings_section(ui, &t!("processor_groups.limits"), |ui| {
            settings_card(ui).children(|ui| {
                ui.text(t!("processor_groups.hard")).w_fill();
                ui.text(t!("processor_groups.balancing")).w_fill();
                let label = t!("processor_groups.ideal");
                let help = t!("processor_groups.ideal_help");
                setting_row(ui, &label, Some(&help), |ui| {
                    ui.button(t!("common.unavailable"))
                        .outline()
                        .aria_label(&label)
                        .aria_description(&help)
                        .disabled(true);
                });
            });
        });
    }
}

fn preset_scope(selection: &CpuSelection, layout: &CpuTopology) -> String {
    if selection.is_empty() {
        return t!("cpu_allocation.no_logical_cpus").into_owned();
    }
    if let Err(error) = verify_selection(selection, layout, false) {
        return saved_selection_error(error, selection, layout, false);
    }
    t!(if verify_selection(selection, layout, true).is_ok() {
        "processor_groups.both"
    } else {
        "processor_groups.soft_only"
    })
    .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu_topology::{test_multi_group_topology, test_topology};
    use cpui::accesskit::Role;

    #[test]
    fn layout_mappings_read_only_on_request_and_replace_stale_results_in_both_languages() {
        use crate::application::cpu_placement_presets::MappingMembers;

        struct Probe(Box<Layout>, usize);
        impl cpui::App for Probe {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.column().w_fill().children(|ui| {
                    self.0.mappings(ui, |_| {
                        self.1 += 1;
                        Some(if self.1 == 1 {
                            SoftMappingPreview::Checked {
                                missing: MappingMembers::new(&[ProcessorId {
                                    group: 0,
                                    number: 63,
                                }]),
                                allocated: MappingMembers::new(&[ProcessorId {
                                    group: 1,
                                    number: 63,
                                }]),
                            }
                        } else {
                            SoftMappingPreview::Unavailable
                        })
                    });
                });
            }
        }
        crate::ui::test_both_languages(|language| {
            let mut page =
                cpui_test::Harness::new(Probe(Layout::snapshot(test_multi_group_topology()), 0));
            page.ctx.set_locale(crate::ui::locale(language));
            let check = t!("processor_groups.check_mappings");
            let coverage = t!(
                "processor_groups.mapping_coverage",
                mapped = 65,
                total = 66,
                missing = 1,
                allocated = 1
            );
            page.frame();
            assert_eq!(page.app.1, 0);
            page.click(Role::Button, &check);
            page.frame();
            page.get(Role::Label, &coverage);
            for (key, processor) in [
                ("cpu_allocation.mapping_missing_members", "G0:CPU 63"),
                ("cpu_allocation.mapping_allocated_members", "G1:CPU 63"),
            ] {
                page.get(Role::Label, &t!(key, processors = processor));
            }
            assert_eq!(page.app.1, 1);
            page.click(Role::Button, &check);
            page.frame();
            assert!(page.find(Role::Label, &coverage).is_none());
            assert_eq!(page.app.1, 2);
        });
    }

    #[test]
    fn layout_review_preserves_cross_group_and_stale_presets_in_both_languages() {
        struct Fixture(Editor, CpuAllocationPreset);
        impl cpui::App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.scroll().w_fill().h_fill().children(|ui| {
                    self.0.processor_groups(ui, std::slice::from_ref(&self.1));
                });
            }
        }
        crate::ui::test_both_languages(|language| {
            let layout = test_multi_group_topology();
            let soft = CpuSelection::bind(
                &layout,
                vec![
                    ProcessorId {
                        group: 0,
                        number: 63,
                    },
                    ProcessorId {
                        group: 1,
                        number: 63,
                    },
                ],
            )
            .unwrap();
            let hard = super::super::all_processors(&layout, true).unwrap();
            assert_eq!(preset_scope(&hard, &layout), t!("processor_groups.both"));
            assert!(preset_scope(&soft, &test_topology()).contains("G1:CPU 63"));
            let mut page = cpui_test::Harness::new(Fixture(
                Editor {
                    group_preview: Some(Ok(Layout::snapshot(layout))),
                    ..Editor::default()
                },
                CpuAllocationPreset {
                    name: "A + B".into(),
                    selection: soft,
                },
            ));
            page.ctx.set_locale(crate::ui::locale(language));
            page.frame();
            page.click(Role::Button, &t!("processor_groups.review"));
            page.get(Role::Label, "A + B");
            page.get(Role::Label, "G0:CPU 63, G1:CPU 63");
            page.get(Role::Label, &t!("processor_groups.soft_only"));
            let tree = page.ctx.accessibility();
            for id in ["G0:CPU 63 ", "G1:CPU 63 "] {
                assert!(tree.nodes.iter().any(|(_, node)| {
                    node.label().is_some_and(|s| s.starts_with(id)) && node.is_disabled()
                }));
            }
            assert!(page
                .get(Role::Button, &t!("processor_groups.ideal"))
                .node
                .is_disabled());
            page.app.0.leave_processor_groups();
            assert!(page.app.0.group_preview.is_none());
        });
    }
}
