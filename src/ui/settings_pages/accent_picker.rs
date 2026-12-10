use cpui::{
    accesskit::Role, Color, ColorStop, CursorIcon, GradientShape, Key, Painter, Rect, Response,
    Sizing, Ui,
};
const WHITE: Color = Color::hex(0xffffff);
const BLACK: Color = Color::hex(0x000000);
const HUES: [Color; 7] = [
    Color::hex(0xff0000),
    Color::hex(0xffff00),
    Color::hex(0x00ff00),
    Color::hex(0x00ffff),
    Color::hex(0x0000ff),
    Color::hex(0xff00ff),
    Color::hex(0xff0000),
];
const ARROWS: [Key; 4] = [Key::Left, Key::Right, Key::Up, Key::Down];
const MARKER_RADIUS: f32 = 7.0;

#[derive(Clone, Copy, PartialEq)]
pub(super) struct AccentPicker {
    hue: f32,
    saturation: f32,
    brightness: f32,
}

impl AccentPicker {
    pub(super) fn new(color: Color) -> Self {
        let mut picker = Self {
            hue: 0.0,
            saturation: 0.0,
            brightness: 0.0,
        };
        picker.set_color(color);
        picker
    }

    pub(super) fn set_color(&mut self, color: Color) {
        let (red, green, blue) = (color.r, color.g, color.b);
        self.brightness = red.max(green).max(blue);
        let chroma = self.brightness - red.min(green).min(blue);
        self.saturation = if self.brightness > 0.0 {
            chroma / self.brightness
        } else {
            0.0
        };
        // Gray has no hue of its own. Keep the hue visible in the picker.
        if chroma > 0.0 {
            let sector = if self.brightness == red {
                (green - blue) / chroma
            } else if self.brightness == green {
                (blue - red) / chroma + 2.0
            } else {
                (red - green) / chroma + 4.0
            };
            self.hue = sector.rem_euclid(6.0) / 6.0;
        }
    }

    pub(super) fn color(&self) -> Color {
        WHITE
            .mix(hue_color(self.hue), self.saturation)
            .mix(BLACK, 1.0 - self.brightness)
    }

    pub(super) fn view(&mut self, ui: &mut Ui<'_>, height: f32) -> bool {
        let before = *self;
        ui.column().w_fill().gap(8).children(|ui| {
            self.saturation_brightness(ui, height);
            self.hue_bar(ui);
        });
        let changed = *self != before;
        if changed {
            ui.request_repaint();
        }
        changed
    }

    fn saturation_brightness(&mut self, ui: &mut Ui<'_>, height: f32) {
        let label = ui.locale().saturation_brightness;
        let area = ui
            .canvas(Sizing::FILL, height)
            .keys(&ARROWS)
            .aria_role(Role::Slider)
            .aria_label(label)
            .aria_value(format!(
                "{:.0}%, {:.0}%",
                self.saturation * 100.0,
                self.brightness * 100.0
            ))
            .aria_range(f64::from(self.brightness) * 100.0, 0.0, 100.0)
            .paint(|painter| {
                let (width, height) = painter.size();
                if width == 0.0 || height == 0.0 {
                    return;
                }
                let area = Rect::new(0.0, 0.0, width, height);
                let radius = painter.theme().radius;
                painter.fill_gradient(
                    area,
                    radius,
                    GradientShape::Linear(90.0),
                    &[
                        ColorStop::new(WHITE, 0.0),
                        ColorStop::new(hue_color(self.hue), 1.0),
                    ],
                );
                painter.fill_gradient(
                    area,
                    radius,
                    GradientShape::Linear(180.0),
                    &[
                        ColorStop::new(BLACK.alpha(0.0), 0.0),
                        ColorStop::new(BLACK, 1.0),
                    ],
                );
                marker(
                    painter,
                    (self.saturation * width, (1.0 - self.brightness) * height),
                );
            });
        if let Some((x, y)) = pointer_position(ui, &area) {
            self.saturation = x;
            self.brightness = 1.0 - y;
        }
        let step = if ui.input().shift { 0.1 } else { 0.01 };
        let (x, y) = axis_keys(ui, &area);
        self.saturation = (self.saturation + x * step).clamp(0.0, 1.0);
        self.brightness = (self.brightness + y * step).clamp(0.0, 1.0);
    }

    fn hue_bar(&mut self, ui: &mut Ui<'_>) {
        let label = ui.locale().hue;
        let hue = ui
            .canvas(Sizing::FILL, 24)
            .keys(&ARROWS)
            .aria_role(Role::Slider)
            .aria_label(label)
            .aria_range(f64::from(self.hue) * 360.0, 0.0, 360.0)
            .paint(|painter| {
                let (width, height) = painter.size();
                if width == 0.0 || height == 0.0 {
                    return;
                }
                let center = height / 2.0;
                let stops = std::array::from_fn::<_, 7, _>(|index| {
                    ColorStop::new(HUES[index], index as f32 / 6.0)
                });
                painter.fill_gradient(
                    Rect::new(0.0, center - 5.0, width, 10.0),
                    5.0,
                    GradientShape::Linear(90.0),
                    &stops,
                );
                marker(painter, (self.hue * width, center));
            });
        if let Some((x, _)) = pointer_position(ui, &hue) {
            self.hue = x;
        }
        let step = if ui.input().shift { 10.0 } else { 1.0 } / 360.0;
        let (x, y) = axis_keys(ui, &hue);
        self.hue = (self.hue + (x + y) * step).clamp(0.0, 1.0);
    }
}

fn hue_color(hue: f32) -> Color {
    let scaled = hue * 6.0;
    let sector = (scaled as usize).min(5);
    HUES[sector].mix(HUES[sector + 1], scaled - sector as f32)
}

fn pointer_position(ui: &mut Ui<'_>, response: &Response) -> Option<(f32, f32)> {
    ui.grab(response);
    if response.hovered() || response.pressed() {
        ui.set_cursor(CursorIcon::Crosshair);
    }
    let rect = response.rect();
    let (x, y) = ui.pointer()?;
    (response.pressed() && rect.w > 0.0 && rect.h > 0.0).then(|| {
        (
            ((x - rect.x) / rect.w).clamp(0.0, 1.0),
            ((y - rect.y) / rect.h).clamp(0.0, 1.0),
        )
    })
}

fn axis_keys(ui: &Ui<'_>, response: &Response) -> (f32, f32) {
    let pressed = |key| i8::from(ui.key_pressed_on(response, key));
    (
        f32::from(pressed(Key::Right) - pressed(Key::Left)),
        f32::from(pressed(Key::Up) - pressed(Key::Down)),
    )
}

fn marker(painter: &mut Painter<'_>, position: (f32, f32)) {
    let (width, height) = painter.size();
    let inset = |value: f32, extent: f32| {
        let margin = (MARKER_RADIUS + 1.0).min(extent / 2.0);
        value.clamp(margin, extent - margin)
    };
    let center = (inset(position.0, width), inset(position.1, height));
    painter.circle(center, MARKER_RADIUS, 3.0, BLACK);
    painter.circle(center, MARKER_RADIUS, 1.0, WHITE);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_round_trips_rgb_and_keeps_hue_for_gray() {
        for color in HUES
            .into_iter()
            .chain([0x000000, 0xffffff, 0x4960b9, 0x101011].map(Color::hex))
        {
            assert_eq!(
                super::super::color_value(AccentPicker::new(color).color()),
                super::super::color_value(color)
            );
        }
        let mut picker = AccentPicker::new(Color::hex(0x4466aa));
        let hue = picker.hue;
        picker.set_color(Color::hex(0x888888));
        assert_eq!(picker.hue, hue);
        assert_eq!(super::super::color_value(picker.color()), 0x888888);
    }
}
