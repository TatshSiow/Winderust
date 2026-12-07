use std::sync::LazyLock;

use cpui::{accesskit::Role, Bitmap, Color, IconName, Ui};

use crate::{
    application::navigation::Page,
    icon_assets::{DISCORD_SVG, GITHUB_SVG},
};

pub(super) static APP_LOGO: LazyLock<Option<Bitmap>> = LazyLock::new(|| {
    let image = image::load_from_memory(include_bytes!("../../image/icon-design.png"))
        .ok()?
        .into_rgba8();
    Bitmap::from_rgba(image.width(), image.height(), image.into_raw())
});

const ICON_RASTER_SIZE: u32 = 64;

fn render_icon(svg: &str) -> Vec<u8> {
    use resvg::{
        tiny_skia::{Pixmap, Transform},
        usvg,
    };

    let tree =
        usvg::Tree::from_str(svg, &usvg::Options::default()).expect("valid bundled icon SVG");
    let mut pixmap =
        Pixmap::new(ICON_RASTER_SIZE, ICON_RASTER_SIZE).expect("fixed icon dimensions");
    let side = ICON_RASTER_SIZE as f32;
    let (width, height) = (tree.size().width(), tree.size().height());
    let scale = side / width.max(height);
    let transform = Transform::from_scale(scale, scale)
        .post_translate((side - width * scale) / 2.0, (side - height * scale) / 2.0);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    pixmap.take()
}

pub(super) fn about_brand_icons(foreground: Color) -> [Bitmap; 2] {
    static MASKS: LazyLock<[Vec<u8>; 2]> =
        LazyLock::new(|| [GITHUB_SVG, DISCORD_SVG].map(render_icon));
    let rgb = [foreground.r, foreground.g, foreground.b].map(|value| (value * 255.0).round() as u8);
    std::array::from_fn(|index| {
        let mut rgba = MASKS[index].clone();
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel[..3].copy_from_slice(&rgb);
        }
        Bitmap::from_rgba(ICON_RASTER_SIZE, ICON_RASTER_SIZE, rgba).expect("fixed icon bitmap")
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
        Page::ExperimentalFeatures => IconName::Lightbulb,
        Page::TimerResolution => IconName::Hourglass,
        Page::About => IconName::Info,
    }
}

#[test]
fn app_logo_decodes() {
    let (width, height) = APP_LOGO.as_ref().expect("bundled app logo").size();
    assert!(width > 0 && height > 0);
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
