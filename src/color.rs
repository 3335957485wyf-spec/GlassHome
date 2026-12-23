//! Straight-alpha sRGB colour used across the renderer.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const WHITE: Rgba = Rgba::new(1.0, 1.0, 1.0, 1.0);

    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    /// From `0xRRGGBB` and alpha.
    pub fn hex(rgb: u32, a: f32) -> Self {
        let r = ((rgb >> 16) & 0xFF) as f32 / 255.0;
        let g = ((rgb >> 8) & 0xFF) as f32 / 255.0;
        let b = (rgb & 0xFF) as f32 / 255.0;
        Self::new(r, g, b, a)
    }

    pub fn with_a(self, a: f32) -> Self {
        Self { a, ..self }
    }

    pub fn fade(self, k: f32) -> Self {
        Self {
            a: self.a * k,
            ..self
        }
    }

    pub fn lerp(self, other: Rgba, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        Self::new(
            self.r + (other.r - self.r) * t,
            self.g + (other.g - self.g) * t,
            self.b + (other.b - self.b) * t,
            self.a + (other.a - self.a) * t,
        )
    }

    pub fn to_skia(self) -> tiny_skia::Color {
        tiny_skia::Color::from_rgba(
            self.r.clamp(0.0, 1.0),
            self.g.clamp(0.0, 1.0),
            self.b.clamp(0.0, 1.0),
            self.a.clamp(0.0, 1.0),
        )
        .unwrap_or(tiny_skia::Color::TRANSPARENT)
    }
}

/// A colour that eases towards its target: gives theme / accent changes a soft
/// cross-fade instead of a hard cut.
#[derive(Clone, Copy, Debug)]
pub struct SoftColor {
    pub cur: Rgba,
    pub target: Rgba,
}

impl SoftColor {
    pub fn new(c: Rgba) -> Self {
        Self { cur: c, target: c }
    }

    pub fn set(&mut self, target: Rgba) {
        self.target = target;
    }

    pub fn snap(&mut self, c: Rgba) {
        self.cur = c;
        self.target = c;
    }

    pub fn step(&mut self, dt: f32, tau: f32) -> Rgba {
        let k = if tau <= 0.0 {
            1.0
        } else {
            1.0 - (-dt / tau).exp()
        };
        self.cur = self.cur.lerp(self.target, k);
        self.cur
    }
}
