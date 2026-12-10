use std::{path::Path, sync::LazyLock};

use cpui::{accesskit::Role, Bitmap, Color, IconName, Ui};

use crate::application::navigation::Page;

pub(super) fn executable_icon(path: &Path) -> Option<Bitmap> {
    let bytes = crate::process_icon::load_process_icon_bmp(path)?;
    let rgba = image::load_from_memory_with_format(&bytes, image::ImageFormat::Bmp)
        .ok()?
        .into_rgba8();
    Bitmap::from_rgba(rgba.width(), rgba.height(), rgba.into_raw())
}

pub(super) static APP_LOGO: LazyLock<Option<Bitmap>> = LazyLock::new(|| {
    let image = image::load_from_memory(include_bytes!("../../image/winderust-logo.png"))
        .ok()?
        .into_rgba8();
    Bitmap::from_rgba(image.width(), image.height(), image.into_raw())
});

pub(super) fn about_brand_icons(foreground: Color) -> [Bitmap; 2] {
    // Each bundled PNG stores the alpha channel of the corresponding 64 px SVG raster.
    static MASKS: LazyLock<[image::GrayImage; 2]> = LazyLock::new(|| {
        [
            include_bytes!("../../image/github-mask.png").as_slice(),
            include_bytes!("../../image/discord-mask.png").as_slice(),
        ]
        .map(|bytes| {
            image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
                .expect("valid bundled brand mask")
                .into_luma8()
        })
    });
    let [red, green, blue] =
        [foreground.r, foreground.g, foreground.b].map(|value| (value * 255.0).round() as u8);
    MASKS.each_ref().map(|mask| {
        let rgba: Vec<_> = mask
            .as_raw()
            .iter()
            .flat_map(|&alpha| [red, green, blue, alpha])
            .collect();
        Bitmap::from_rgba(mask.width(), mask.height(), rgba).expect("bundled brand mask dimensions")
    })
}

pub(super) fn about_brand_button(ui: &mut Ui<'_>, label: &str, icon: &Bitmap) -> bool {
    let theme = ui.theme();
    let icon_size = theme.font_size + 2.0;
    // Place the stock button above the bitmap so it owns the entire hit target.
    ui.stack()
        .center()
        .rounded(theme.radius)
        .bg_surface()
        .border(1, theme.border_strong)
        .hover(|style| style.bg(theme.muted))
        .active(|style| style.bg(theme.muted.mix(theme.foreground, 0.06)))
        .children(|ui| {
            ui.row()
                .items_center()
                .gap(theme.spacing * 0.75)
                .px(theme.spacing * 1.75)
                .children(|ui| {
                    ui.image(icon).size(icon_size, icon_size);
                    ui.text(label).aria_role(Role::GenericContainer);
                });
            ui.button("").aria_label(label).link().w_fill().clicked()
        })
}

pub(super) fn page_icon(page: Page) -> IconName {
    match page {
        Page::Dashboard => IconName::Home,
        Page::PowerPlanControl | Page::AdaptiveProcessorPower => IconName::Zap,
        Page::Watchdog => IconName::Shield,
        Page::CpuControl => IconName::Cpu,
        Page::PriorityControl => IconName::ArrowUp,
        Page::SettingsHome | Page::WinderustBehaviour => IconName::Settings,
        Page::AdvancedControls => IconName::Gear,
        Page::ByActivity => IconName::Mouse,
        Page::ByCpuLoad => IconName::Percent,
        Page::AdvancedPowerPlanTuning | Page::Win32PrioritySeparation => IconName::Wrench,
        Page::ProcessPriority => IconName::Modules,
        Page::ThreadPriority => IconName::Diagram,
        Page::DynamicPriorityBoost => IconName::ArrowUp,
        Page::CpuLimiter => IconName::MinusCircle,
        Page::CpuSetsSoft => IconName::Layers,
        Page::AdaptiveEngine => IconName::Settings,
        Page::EfficiencyMode => IconName::Leaf,
        Page::AppSuspension => IconName::Pause,
        Page::SleepPrevention => IconName::Coffee,
        Page::KeepRunning => IconName::RotateCcw,
        Page::InstanceLimits => IconName::List,
        Page::ByRunningApp => IconName::FloatingWindow,
        Page::IoPriority => IconName::HardDrive,
        Page::GpuPriority => IconName::Monitor,
        Page::MemoryPriority => IconName::Layers,
        Page::MemoryTrim => IconName::Scissors,
        Page::ResourceThresholds => IconName::Monitor,
        Page::ProcessorAffinityHard => IconName::Lock,
        Page::InstanceBalancing => IconName::Compare,
        Page::ByFocus => IconName::Locate,
        Page::ByTime => IconName::Calendar,
        Page::ActionLog => IconName::FileText,
        Page::LanguageAndAppearance => IconName::Palette,
        Page::KeyboardShortcuts => IconName::Keyboard,
        Page::Notifications => IconName::Bell,
        Page::ExperimentalFeatures => IconName::Lightbulb,
        Page::TimerResolution => IconName::Hourglass,
        Page::About => IconName::Info,
    }
}

#[test]
fn app_logo_decodes() {
    assert_eq!(
        APP_LOGO.as_ref().expect("bundled app logo").size(),
        (192, 192)
    );
}

#[test]
fn about_brand_links_render_inside_their_accessible_click_targets() {
    struct Link {
        label: &'static str,
        icon: Bitmap,
        clicks: usize,
    }

    impl cpui::App for Link {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            if about_brand_button(ui, self.label, &self.icon) {
                self.clicks += 1;
            }
        }
    }

    let mut theme = cpui::Theme::dark();
    theme.motion = 0.0;
    for (label, icon) in ["GitHub", "Discord"]
        .into_iter()
        .zip(about_brand_icons(theme.foreground))
    {
        let mut app = Link {
            label,
            icon,
            clicks: 0,
        };
        let mut surface = cpui::Offscreen::new(280.0, 160.0, 1.0).expect("About test surface");
        let mut context = cpui::Context::new(theme);
        context.frame(&mut surface, &mut app);
        let bounds = context
            .accessibility()
            .nodes
            .iter()
            .find(|(_, node)| node.role() == Role::Button && node.label() == Some(label))
            .and_then(|(_, node)| node.bounds())
            .expect("named About button");
        assert_eq!(bounds.y1 - bounds.y0, f64::from(theme.control_height));
        let center_y = (bounds.y0 + bounds.y1) * 0.5;
        let icon_x = bounds.x0 + f64::from(theme.spacing * 1.75);
        let snapshot = surface.snapshot();
        assert!(
            (center_y as usize - 4..center_y as usize + 4).any(|y| {
                (icon_x as usize..icon_x as usize + 14)
                    .any(|x| snapshot.pixels[y * snapshot.width as usize + x] & 0xff > 0x90)
            }),
            "{label} icon"
        );
        context.input.pointer = Some(((icon_x + 6.0) as f32, center_y as f32));
        (context.input.pressed, context.input.down) = (true, true);
        context.frame(&mut surface, &mut app);
        (context.input.released, context.input.down) = (true, false);
        context.frame(&mut surface, &mut app);
        assert_eq!(app.clicks, 1);
    }
}
