use std::{path::Path, sync::LazyLock};

use cpui::{accesskit::Role, Bitmap, Color, IconName, Rect, Ui};

use crate::application::navigation::Page;
pub(super) use crate::process_icon::IconSize;

// CPUI routes icon presses to ancestors. A control behind the icon is a sibling instead.
pub(super) fn overlay_icon(ui: &mut Ui<'_>, icon: IconName, size: f32, color: Color) {
    ui.canvas(size, size)
        .pointer_events_none()
        .aria_role(Role::GenericContainer)
        .paint(|p| p.icon(icon, Rect::new(0.0, 0.0, size, size), color));
}

impl IconSize {
    pub(super) fn for_scale(logical: i32, scale: f32) -> Self {
        let width = logical as f32 * scale;
        if width <= 32.0 {
            Self::Small
        } else if width <= 48.0 {
            Self::Medium
        } else {
            Self::Large
        }
    }
}

pub(super) fn executable_icon(path: &Path, size: IconSize) -> Option<Bitmap> {
    let pixels = crate::process_icon::load_process_icon(path, size)?;
    Bitmap::from_rgba(pixels.edge, pixels.edge, pixels.rgba)
}

pub(super) static APP_LOGO: LazyLock<Option<Bitmap>> =
    LazyLock::new(|| Bitmap::from_png(include_bytes!("../../image/winderust-logo.png")).ok());

pub(super) fn about_brand_icons(foreground: Color) -> [Bitmap; 2] {
    // The grayscale pixels store the alpha channel of each SVG raster.
    const MASK_EDGE: u32 = 64;
    static MASKS: LazyLock<[Vec<u8>; 2]> = LazyLock::new(|| {
        [
            include_bytes!("../../image/github-mask.png").as_slice(),
            include_bytes!("../../image/discord-mask.png").as_slice(),
        ]
        .map(|bytes| {
            let mask = Bitmap::from_png(bytes).expect("valid bundled brand mask");
            assert_eq!(mask.size(), (MASK_EDGE, MASK_EDGE));
            mask.rgba().iter().step_by(4).copied().collect()
        })
    });
    let [red, green, blue] =
        [foreground.r, foreground.g, foreground.b].map(|value| (value * 255.0).round() as u8);
    MASKS.each_ref().map(|mask| {
        let rgba: Vec<_> = mask
            .iter()
            .flat_map(|&alpha| [red, green, blue, alpha])
            .collect();
        Bitmap::from_rgba(MASK_EDGE, MASK_EDGE, rgba).expect("bundled brand mask dimensions")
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
        Page::Automation => IconName::Play,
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
        Page::ProcessorGroups => IconName::Modules,
        Page::ByFocus => IconName::Locate,
        Page::ByTime => IconName::Calendar,
        Page::ActionLog => IconName::FileText,
        Page::LanguageAndAppearance => IconName::Palette,
        Page::KeyboardShortcuts => IconName::Keyboard,
        Page::Notifications => IconName::Bell,
        Page::ExperimentalFeatures => IconName::Lightbulb,
        Page::Diagnostics => IconName::Monitor,
        Page::TimerResolution => IconName::Hourglass,
        Page::About => IconName::Info,
    }
}

#[test]
fn executable_sources_cover_list_and_picker_pixels() {
    use IconSize::{Large, Medium, Small};
    for (scale, list, picker) in [
        (1.0, Small, Small),
        (1.5, Small, Small),
        (1.75, Small, Medium),
        (2.0, Medium, Medium),
        (2.25, Medium, Medium),
        (2.5, Medium, Large),
        (3.0, Large, Large),
        (4.0, Large, Large),
    ] {
        assert_eq!(IconSize::for_scale(18, scale), list);
        assert_eq!(IconSize::for_scale(20, scale), picker);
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
    use cpui::{accesskit::Role, Ui};

    struct Link {
        label: &'static str,
        icon: Bitmap,
        clicks: usize,
    }

    impl cpui::App for Link {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            if ui.button(self.label).outline().icon(&self.icon).clicked() {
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
