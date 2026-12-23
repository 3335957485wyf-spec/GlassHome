//! Colour system: light/dark palettes, six accent gradients, and the eased
//! transition between them.

use crate::color::{Rgba, SoftColor};
use crate::config::{Accent, Settings, ThemeMode};

#[derive(Clone)]
pub struct Palette {
    pub ink: Rgba,
    pub ink2: Rgba,
    pub ink3: Rgba,
    /// Glass tint colour (its alpha is the base tint strength at material 0).
    pub tint: Rgba,
    /// Extra tint opacity added at material 1.
    pub tint_gain: f32,
    pub hi: Rgba,
    pub shade: Rgba,
    pub shadow: Rgba,
    pub btn: Rgba,
    pub btn_hover: Rgba,
    pub btn_line: Rgba,
    pub ghost_hover: Rgba,
    pub danger: Rgba,
    pub ok: Rgba,
    pub track: Rgba,
    pub knob: Rgba,
    pub hover: Rgba,
    pub divider: Rgba,
    pub seg_bg: Rgba,
    pub seg_knob: Rgba,
    pub seg_text: Rgba,
    pub seg_text_on: Rgba,
    pub on_accent: Rgba,
}

impl Palette {
    pub fn light() -> Self {
        Self {
            ink: Rgba::hex(0x17202E, 1.0),
            ink2: Rgba::hex(0x17202E, 0.64),
            ink3: Rgba::hex(0x17202E, 0.42),
            tint: Rgba::hex(0xEEF0F6, 0.02),
            tint_gain: 0.95,
            hi: Rgba::new(1.0, 1.0, 1.0, 0.92),
            shade: Rgba::hex(0x0B1220, 0.34),
            shadow: Rgba::hex(0x0B1220, 0.30),
            btn: Rgba::new(1.0, 1.0, 1.0, 0.50),
            btn_hover: Rgba::new(1.0, 1.0, 1.0, 0.80),
            btn_line: Rgba::new(1.0, 1.0, 1.0, 0.72),
            ghost_hover: Rgba::hex(0x17202E, 0.07),
            danger: Rgba::hex(0xE0454B, 1.0),
            ok: Rgba::hex(0x17936A, 1.0),
            track: Rgba::hex(0x17202E, 0.13),
            knob: Rgba::new(1.0, 1.0, 1.0, 1.0),
            hover: Rgba::hex(0x17202E, 0.06),
            divider: Rgba::hex(0x17202E, 0.10),
            seg_bg: Rgba::hex(0x17202E, 0.07),
            seg_knob: Rgba::new(1.0, 1.0, 1.0, 0.92),
            seg_text: Rgba::hex(0x17202E, 0.60),
            seg_text_on: Rgba::hex(0x17202E, 0.96),
            on_accent: Rgba::new(1.0, 1.0, 1.0, 1.0),
        }
    }

    pub fn dark() -> Self {
        Self {
            ink: Rgba::hex(0xF3F7FF, 1.0),
            ink2: Rgba::hex(0xE8F0FF, 0.68),
            ink3: Rgba::hex(0xE8F0FF, 0.44),
            tint: Rgba::hex(0x22242E, 0.04),
            tint_gain: 0.90,
            hi: Rgba::new(1.0, 1.0, 1.0, 0.40),
            shade: Rgba::hex(0x000000, 0.50),
            shadow: Rgba::hex(0x000000, 0.52),
            btn: Rgba::new(1.0, 1.0, 1.0, 0.10),
            btn_hover: Rgba::new(1.0, 1.0, 1.0, 0.20),
            btn_line: Rgba::new(1.0, 1.0, 1.0, 0.16),
            ghost_hover: Rgba::new(1.0, 1.0, 1.0, 0.09),
            danger: Rgba::hex(0xFF6369, 1.0),
            ok: Rgba::hex(0x3DD68C, 1.0),
            track: Rgba::new(1.0, 1.0, 1.0, 0.16),
            knob: Rgba::new(1.0, 1.0, 1.0, 1.0),
            hover: Rgba::new(1.0, 1.0, 1.0, 0.08),
            divider: Rgba::new(1.0, 1.0, 1.0, 0.11),
            seg_bg: Rgba::new(1.0, 1.0, 1.0, 0.09),
            seg_knob: Rgba::new(1.0, 1.0, 1.0, 0.20),
            seg_text: Rgba::hex(0xE8F0FF, 0.62),
            seg_text_on: Rgba::hex(0xFFFFFF, 0.98),
            on_accent: Rgba::new(1.0, 1.0, 1.0, 1.0),
        }
    }

    pub fn mix(a: &Palette, b: &Palette, t: f32) -> Palette {
        let t = t.clamp(0.0, 1.0);
        Palette {
            ink: a.ink.lerp(b.ink, t),
            ink2: a.ink2.lerp(b.ink2, t),
            ink3: a.ink3.lerp(b.ink3, t),
            tint: a.tint.lerp(b.tint, t),
            tint_gain: a.tint_gain + (b.tint_gain - a.tint_gain) * t,
            hi: a.hi.lerp(b.hi, t),
            shade: a.shade.lerp(b.shade, t),
            shadow: a.shadow.lerp(b.shadow, t),
            btn: a.btn.lerp(b.btn, t),
            btn_hover: a.btn_hover.lerp(b.btn_hover, t),
            btn_line: a.btn_line.lerp(b.btn_line, t),
            ghost_hover: a.ghost_hover.lerp(b.ghost_hover, t),
            danger: a.danger.lerp(b.danger, t),
            ok: a.ok.lerp(b.ok, t),
            track: a.track.lerp(b.track, t),
            knob: a.knob.lerp(b.knob, t),
            hover: a.hover.lerp(b.hover, t),
            divider: a.divider.lerp(b.divider, t),
            seg_bg: a.seg_bg.lerp(b.seg_bg, t),
            seg_knob: a.seg_knob.lerp(b.seg_knob, t),
            seg_text: a.seg_text.lerp(b.seg_text, t),
            seg_text_on: a.seg_text_on.lerp(b.seg_text_on, t),
            on_accent: a.on_accent.lerp(b.on_accent, t),
        }
    }
}

#[derive(Clone, Copy)]
pub struct AccentColors {
    pub from: Rgba,
    pub to: Rgba,
    /// Saturated single colour for text / thin strokes on neutral surfaces.
    pub solid: Rgba,
    pub glow: Rgba,
}

fn accent_base(a: Accent) -> AccentColors {
    let (from, to, solid, glow) = match a {
        Accent::Blue => (0x3D7DFF, 0x53D2FF, 0x2F6BFF, 0x4E9BFF),
        Accent::Violet => (0x7B5CFF, 0xC97BFF, 0x6A4BF0, 0x9B78FF),
        Accent::Mint => (0x10B58B, 0x50E2BE, 0x0C9C77, 0x2FD3AC),
        Accent::Peach => (0xFF5F7F, 0xFFA27C, 0xEF4A6E, 0xFF8A88),
        Accent::Amber => (0xFF9A22, 0xFFD25C, 0xDE8200, 0xFFB648),
        Accent::Lime => (0x5DB42D, 0xA9E15C, 0x4C9A22, 0x8ED64A),
    };
    AccentColors {
        from: Rgba::hex(from, 1.0),
        to: Rgba::hex(to, 1.0),
        solid: Rgba::hex(solid, 1.0),
        glow: Rgba::hex(glow, 1.0),
    }
}

pub fn accent_colors(a: Accent, dark: bool) -> AccentColors {
    let mut c = accent_base(a);
    if dark {
        c.from = c.from.lerp(Rgba::WHITE, 0.06);
        c.to = c.to.lerp(Rgba::WHITE, 0.04);
        c.solid = c.solid.lerp(Rgba::WHITE, 0.28);
        c.glow = c.glow.lerp(Rgba::WHITE, 0.05);
    }
    c
}

/// Fully resolved theme for one frame.
#[derive(Clone)]
pub struct Theme {
    /// 0 = light, 1 = dark (fractional while transitioning).
    pub dark_mix: f32,
    pub pal: Palette,
    pub accent: AccentColors,
    pub accent_idx: usize,
    pub glass_idx: usize,
    pub reduce_motion: bool,
}

impl Theme {
    pub fn is_dark(&self) -> bool {
        self.dark_mix > 0.5
    }
}

/// Animated version of the theme: every input change glides to its target.
pub struct ThemeAnim {
    dark: SoftColor,
    from: SoftColor,
    to: SoftColor,
    solid: SoftColor,
    glow: SoftColor,
    pub theme: Theme,
}

impl ThemeAnim {
    pub fn new(settings: &Settings, system_dark: bool) -> Self {
        let dark = resolve_dark(settings.theme, system_dark);
        let acc = accent_colors(settings.accent, dark);
        let pal = Palette::mix(
            &Palette::light(),
            &Palette::dark(),
            if dark { 1.0 } else { 0.0 },
        );
        let theme = Theme {
            dark_mix: if dark { 1.0 } else { 0.0 },
            pal,
            accent: acc,
            accent_idx: settings.accent.index(),
            glass_idx: settings.glass.index(),
            reduce_motion: !settings.motion,
        };
        Self {
            dark: SoftColor::new(Rgba::new(if dark { 1.0 } else { 0.0 }, 0.0, 0.0, 1.0)),
            from: SoftColor::new(acc.from),
            to: SoftColor::new(acc.to),
            solid: SoftColor::new(acc.solid),
            glow: SoftColor::new(acc.glow),
            theme,
        }
    }

    pub fn retarget(&mut self, settings: &Settings, system_dark: bool, animate: bool) {
        let dark = resolve_dark(settings.theme, system_dark);
        let acc = accent_colors(settings.accent, dark);
        if animate {
            self.dark
                .set(Rgba::new(if dark { 1.0 } else { 0.0 }, 0.0, 0.0, 1.0));
            self.from.set(acc.from);
            self.to.set(acc.to);
            self.solid.set(acc.solid);
            self.glow.set(acc.glow);
        } else {
            self.dark
                .snap(Rgba::new(if dark { 1.0 } else { 0.0 }, 0.0, 0.0, 1.0));
            self.from.snap(acc.from);
            self.to.snap(acc.to);
            self.solid.snap(acc.solid);
            self.glow.snap(acc.glow);
        }
        self.theme.accent_idx = settings.accent.index();
        self.theme.glass_idx = settings.glass.index();
        self.theme.reduce_motion = !settings.motion;
        self.apply();
    }

    pub fn step(&mut self, dt: f32, tau: f32) -> &Theme {
        self.dark.step(dt, tau);
        self.from.step(dt, tau);
        self.to.step(dt, tau);
        self.solid.step(dt, tau);
        self.glow.step(dt, tau);
        self.apply();
        &self.theme
    }

    fn apply(&mut self) {
        let t = self.dark.cur.r.clamp(0.0, 1.0);
        self.theme.dark_mix = t;
        self.theme.pal = Palette::mix(&Palette::light(), &Palette::dark(), t);
        self.theme.accent = AccentColors {
            from: self.from.cur,
            to: self.to.cur,
            solid: self.solid.cur,
            glow: self.glow.cur,
        };
    }

    pub fn settled(&self) -> bool {
        (self.dark.cur.r - self.dark.target.r).abs() < 0.002
            && color_near(self.from.cur, self.from.target)
            && color_near(self.solid.cur, self.solid.target)
    }
}

fn color_near(a: Rgba, b: Rgba) -> bool {
    (a.r - b.r).abs() + (a.g - b.g).abs() + (a.b - b.b).abs() < 0.004
}

pub fn resolve_dark(mode: ThemeMode, system_dark: bool) -> bool {
    match mode {
        ThemeMode::Auto => system_dark,
        ThemeMode::Light => false,
        ThemeMode::Dark => true,
    }
}
