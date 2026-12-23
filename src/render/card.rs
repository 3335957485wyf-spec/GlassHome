//! Recycle-bin widget: layout, drawing and hit-testing.
//!
//! The UI is authored in a 228×88 logical box whose proportions replicate the
//! classic RecycleGlass widget (2.59:1, 52 px icon tile at x = 20, text column
//! at x = 84, title 16.5 px, count line 12.5 px, "…" on the title's right);
//! hovering reveals the Clear / Open buttons over the count row; `zoom` (size
//! preset) and the DPI scale map it to physical pixels. Rendering is split into a glass pass
//! and a cached UI overlay pass so the controller can repaint only what moved.
//!
//! Layout (matching the classic RecycleGlass widget): a rounded glass tile
//! with the bin mark on the left, the title and the "count · size" line in the
//! middle and a "…" menu button in the top-right corner. While a confirmation
//! is pending the title asks "Empty the bin?" and the count line turns into
//! two equal-width buttons (Cancel / Delete forever).

use tiny_skia::{Path, PathBuilder, Pixmap, Transform};

use crate::anim::Ease;
use crate::color::Rgba;
use crate::config::GlassStyle;
use crate::gfx::brand::BrandMark;
use crate::gfx::canvas::{
    fill_rrect, gradient_paint, soft_shadow, solid_paint, stroke_path,
    stroke_rrect,
};
use crate::gfx::icon;
use crate::gfx::text::{FontId, TextSystem};
use crate::gfx::ui_icons::UiIcon;
use crate::glass::capture::Plane;
use crate::i18n::Tr;
use crate::render::glass_fx::{paint_glass, GlassSpec, Shape};
use crate::render::widgets::{mp, xf_mul, xf_rotate_about, xf_scale_about, Ui};
use crate::theme::Theme;
use crate::widgets::canvas::Canvas;
use crate::widgets::Pal;

pub const CARD_W: f32 = 228.0;
pub const CARD_H: f32 = 88.0;
/// Logical margin around the card inside the layered window (anti-aliasing).
pub const SHADOW_PAD: f32 = 10.0;
/// Logical capture margin beyond the window rectangle (refraction + blur).
pub const CAP_MARGIN: f32 = 22.0;

/// Left edge of the text column and vertical centres of the two text rows.
const TX: f32 = 84.0;
const TITLE_CY: f32 = 33.0;
const ROW2_CY: f32 = 60.0;
/// Radius of the round "…" menu button next to the title.
const MORE_R: f32 = 13.0;
/// Width of one action button (Clear / Open / Cancel / Delete).
const BTN_W: f32 = 62.0;
const BTN_H: f32 = 24.0;

/// Card corner radius for the "corner" slider value (logical px). The default
/// (29 px on an 88 px tall card) reproduces the reference radius of 0.33·H;
/// the slider can take it from a crisp 10 px up to a full capsule (44 px).
pub fn radius(corner: f32) -> f32 {
    corner.clamp(10.0, CARD_H * 0.5)
}

#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Hit {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x <= self.x + self.w && y >= self.y && y <= self.y + self.h
    }
    pub fn cx(&self) -> f32 {
        self.x + self.w * 0.5
    }
    pub fn cy(&self) -> f32 {
        self.y + self.h * 0.5
    }
}

/// Logical hit rectangles (card space, zoom 1).
pub struct CardLayout {
    pub card: Hit,
    pub chip: Hit,
    /// "…" menu button in the top-right corner.
    pub more: Hit,
    /// Clear / Open (shown on hover) share one width and sit on the count row.
    pub empty: Hit,
    pub open: Hit,
    /// Cancel / Delete forever share the same row and width.
    pub cancel: Hit,
    pub delete: Hit,
}

pub fn layout() -> CardLayout {
    CardLayout {
        card: Hit {
            x: 0.0,
            y: 0.0,
            w: CARD_W,
            h: CARD_H,
        },
        chip: Hit {
            x: 20.0,
            y: 18.0,
            w: 52.0,
            h: 52.0,
        },
        // Round "…" button: centre (194, 33), 26 px across, right of the title
        // and clear of the action row below.
        more: Hit {
            x: 194.0 - MORE_R,
            y: TITLE_CY - MORE_R,
            w: MORE_R * 2.0,
            h: MORE_R * 2.0,
        },
        // Clear / Open (and Cancel / Delete) fill the text column from TX to
        // the same right edge as the title, 62 px each with a 4 px gap.
        empty: Hit {
            x: TX,
            y: ROW2_CY - BTN_H * 0.5,
            w: BTN_W,
            h: BTN_H,
        },
        open: Hit {
            x: TX + BTN_W + 4.0,
            y: ROW2_CY - BTN_H * 0.5,
            w: BTN_W,
            h: BTN_H,
        },
        cancel: Hit {
            x: TX,
            y: ROW2_CY - BTN_H * 0.5,
            w: BTN_W,
            h: BTN_H,
        },
        delete: Hit {
            x: TX + BTN_W + 4.0,
            y: ROW2_CY - BTN_H * 0.5,
            w: BTN_W,
            h: BTN_H,
        },
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CardPhase {
    Idle,
    Confirm,
    Busy {
        removed: u64,
    },
    Drop {
        count: usize,
        size_text: Option<String>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToastKind {
    Ok,
    Warn,
    Info,
}

#[derive(Clone, Debug)]
pub struct ToastView {
    pub text: String,
    pub kind: ToastKind,
    /// 0..1 visibility (spring driven, may slightly overshoot).
    pub t: f32,
}

/// Everything the card renderer needs for one frame.
pub struct CardView {
    pub win_x: i32,
    pub win_y: i32,
    pub scale: f32,
    pub zoom: f32,
    pub corner: f32,
    pub tr: Tr,
    pub phase: CardPhase,
    pub count: u64,
    pub size_text: String,
    /// Rolling counter: 0..1 progress, old subtitle line while rolling.
    pub roll: f32,
    pub prev_line: Option<String>,
    pub card_scale: f32,
    pub intro: f32,
    pub hover_card: f32,
    pub hover_more: f32,
    pub hover_open: f32,
    pub hover_empty: f32,
    pub hover_cancel: f32,
    pub hover_delete: f32,
    pub press_more: f32,
    pub press_open: f32,
    pub press_empty: f32,
    pub press_cancel: f32,
    pub press_delete: f32,
    pub confirm: f32,
    pub drop: f32,
    pub busy: f32,
    /// 0..1 emptying progress, negative = indeterminate.
    pub progress: f32,
    pub tilt_deg: f32,
    pub chip_lift: f32,
    pub chip_scale: f32,
    pub chip_parallax: [f32; 2],
    pub ripple: f32,
    pub shake: f32,
    pub lag: [f32; 2],
    pub toast: Option<ToastView>,
    /// 0 = dark ink on a bright backdrop, 1 = white ink on a dark backdrop.
    /// `text_on_dark` applies to the title row, `text_on_dark2` to the count
    /// row (sampled separately so a card straddling a window edge stays legible).
    pub text_on_dark: f32,
    pub text_on_dark2: f32,
    pub time: f32,
}

pub struct Backdrop<'a> {
    pub plane: Option<&'a Plane>,
    pub blurred: Option<&'a [u32]>,
    pub blur_w: usize,
    pub blur_h: usize,
    pub blur_k: f32,
    /// `blurred` is an unmodified copy of the raw plane (no blur at all).
    pub sharp: bool,
}

pub struct CardStyle<'a> {
    pub theme: &'a Theme,
    pub style: GlassStyle,
    pub material: f32,
    pub refraction: f32,
    pub surface_alpha: f32,
    /// Draw the theme-coloured accent rim around the card.
    pub accent_rim: bool,
}

/// Physical window size for a DPI scale + size preset.
pub fn window_size(scale: f32, zoom: f32) -> (u32, u32) {
    let w = ((CARD_W * zoom + 2.0 * SHADOW_PAD) * scale)
        .round()
        .max(64.0) as u32;
    let h = ((CARD_H * zoom + 2.0 * SHADOW_PAD) * scale)
        .round()
        .max(48.0) as u32;
    (w, h)
}

fn card_geometry(pix_w: f32, pix_h: f32, v: &CardView) -> (f32, f32, f32) {
    let k = v.scale * v.zoom * v.card_scale.clamp(0.7, 1.3);
    let card_w = CARD_W * k;
    let card_h = CARD_H * k;
    (k, (pix_w - card_w) * 0.5, (pix_h - card_h) * 0.5)
}

// ---------------------------------------------------------------------------
// Glass pass
// ---------------------------------------------------------------------------

/// Glass specification of the card body in a `pix_w x pix_h` window (shared
/// by the CPU glass pass and the GPU one, so both draw the same glass).
pub fn glass_spec<'a>(
    pix_w: f32,
    pix_h: f32,
    v: &CardView,
    bd: &'a Backdrop,
    st: &'a CardStyle,
) -> GlassSpec<'a> {
    let s = v.scale;
    let (k, ox, oy) = card_geometry(pix_w, pix_h, v);
    let card_h = CARD_H * k;
    let shape = Shape {
        x: ox,
        y: oy,
        w: CARD_W * k,
        h: card_h,
        r: (radius(v.corner) * v.zoom * s * v.card_scale.clamp(0.7, 1.3)).min(card_h * 0.5),
    };
    GlassSpec {
        win_x: v.win_x,
        win_y: v.win_y,
        shape,
        plane: bd.plane,
        blurred: bd.blurred,
        blur_w: bd.blur_w,
        blur_h: bd.blur_h,
        blur_k: bd.blur_k,
        scale: s,
        dark: st.theme.dark_mix,
        pal: &st.theme.pal,
        accent_from: st.theme.accent.from,
        accent_to: st.theme.accent.to,
        style: st.style,
        material: st.material,
        refraction: st.refraction,
        time: v.time,
        surface_alpha: st.surface_alpha,
        frost_boost: 0.0,
        // Same unified accent rim light as every other widget, brightening a
        // little while hovered.
        glow: st.theme.accent.solid.with_a(if st.accent_rim {
            0.42 + 0.20 * v.hover_card.clamp(0.0, 1.0)
        } else {
            0.0
        }),
        shadow: 0.0,
        hover: v.hover_card.max(v.drop),
        composite: false,
        sharp_backdrop: bd.sharp,
    }
}

/// Paints the glass body onto `pix` (no halo, no outer drop shadow).
pub fn render_glass(pix: &mut Pixmap, v: &CardView, bd: &Backdrop, st: &CardStyle) {
    let ww = pix.width() as f32;
    let wh = pix.height() as f32;
    if ww == 0.0 || wh == 0.0 {
        return;
    }
    let spec = glass_spec(ww, wh, v, bd, st);
    paint_glass(pix, &spec);
}

// ---------------------------------------------------------------------------
// UI pass
// ---------------------------------------------------------------------------

/// Paints the interactive layer (mark, texts, buttons, toast) onto a
/// transparent pixmap of the same size as the glass layer.
pub fn paint_ui(
    pix: &mut Pixmap,
    v: &CardView,
    st: &CardStyle,
    text: &mut TextSystem,
    brand: Option<&BrandMark>,
) {
    let ww = pix.width() as f32;
    let wh = pix.height() as f32;
    if ww == 0.0 || wh == 0.0 {
        return;
    }
    let (k, origin_x, origin_y) = card_geometry(ww, wh, v);

    // UI transform: logical card space -> physical pixels, with entrance,
    // inertia lag and shake applied in logical space.
    let base = Transform::from_row(k, 0.0, 0.0, k, origin_x, origin_y);
    let ie = Ease::OutCubic.apply(v.intro.clamp(0.0, 1.0));
    let intro_scale = 0.92 + 0.08 * ie;
    let intro = xf_scale_about(intro_scale, CARD_W * 0.5, CARD_H * 0.5)
        .post_translate(0.0, (1.0 - ie) * 8.0);
    let lag = Transform::from_translate(v.lag[0] + v.shake, v.lag[1]);
    let xf_ui = xf_mul(base, xf_mul(lag, intro));

    let lay = layout();
    let pal = &st.theme.pal;
    let accent = &st.theme.accent;
    // Adaptive ink: the glass is mostly transparent, so the text colour follows
    // the brightness of the glass behind the text column.
    let k_ink = v.text_on_dark.clamp(0.0, 1.0);
    // Dark ink is kept nearly opaque so thin glyphs stay crisp on bright glass;
    // white ink keeps the palette's full alpha.
    let ink = pal.ink.lerp(Rgba::WHITE, k_ink).with_a(0.90 + 0.10 * k_ink);
    let ink2 = pal.ink2.lerp(Rgba::new(1.0, 1.0, 1.0, 0.84), k_ink).with_a(0.78 + 0.06 * k_ink);
    let k_row = v.text_on_dark2.clamp(0.0, 1.0);
    let ink_r = pal.ink.lerp(Rgba::WHITE, k_row).with_a(0.90 + 0.10 * k_row);
    let ink2_r = pal.ink2.lerp(Rgba::new(1.0, 1.0, 1.0, 0.84), k_row).with_a(0.78 + 0.06 * k_row);
    let drop_e = Ease::OutCubic.apply(v.drop.clamp(0.0, 1.0));
    let confirm_e = Ease::OutCubic.apply(v.confirm.clamp(0.0, 1.0));
    let busy_e = v.busy.clamp(0.0, 1.0);
    let reveal = Ease::OutCubic.apply(v.hover_card.clamp(0.0, 1.0));
    let dark_ink = k_row < 0.5;
    let in_drop = matches!(v.phase, CardPhase::Drop { .. });

    // ---- brand mark chip ----------------------------------------------------
    {
        let chip = lay.chip;
        let cxl = chip.cx();
        let cyl = chip.cy() - v.chip_lift;
        let cs_chip = v.chip_scale.clamp(0.6, 1.4);
        let lift = Transform::from_row(
            cs_chip,
            0.0,
            0.0,
            cs_chip,
            cxl - cxl * cs_chip,
            cyl - cyl * cs_chip,
        );
        let xf_chip = xf_mul(xf_ui, lift);
        let center = mp(xf_chip, cxl, cyl);

        // ripple rings (celebration when files were recycled)
        if v.ripple < 1.0 && !in_drop {
            for (extra, delay) in [(0.0f32, 0.0f32), (4.0, 0.2)] {
                let tt = ((v.ripple - delay) / (1.0 - delay)).clamp(0.0, 1.0);
                if tt <= 0.0 || tt >= 1.0 {
                    continue;
                }
                let rr = 29.0 + tt * 24.0 + extra;
                let a = (1.0 - tt) * (1.0 - tt) * 0.55;
                if let Some(path) = ring_path(cxl, cyl, rr) {
                    stroke_path(
                        pix,
                        &path,
                        2.0 * (1.0 - tt * 0.5),
                        &solid_paint(accent.solid.with_a(a)),
                        xf_chip,
                    );
                }
            }
        }

        // progress ring (emptying)
        if busy_e > 0.02 {
            let rr = 31.5;
            if let Some(path) = ring_path(cxl, cyl, rr) {
                stroke_path(
                    pix,
                    &path,
                    2.4,
                    &solid_paint(pal.track.with_a(0.85 * busy_e)),
                    xf_ui,
                );
            }
            let (start, sweep, alpha) = if v.progress >= 0.0 {
                (
                    -std::f32::consts::FRAC_PI_2,
                    v.progress.clamp(0.0, 1.0) * std::f32::consts::TAU,
                    busy_e,
                )
            } else {
                let ang = v.time * 4.2;
                (ang - 1.3, 2.4, busy_e)
            };
            if sweep > 0.02 {
                if let Some(path) = arc_path(cxl, cyl, rr, start, sweep) {
                    stroke_path(
                        pix,
                        &path,
                        2.4,
                        &solid_paint(accent.solid.with_a(alpha)),
                        xf_ui,
                    );
                }
            }
        }

        // Soft accent glow under the icon tile: gives the chip depth and a
        // touch of theme colour on the glass.
        {
            let half = chip.w * 0.5 * xf_chip.sx;
            soft_shadow(
                pix,
                center.x - half,
                center.y - half + 3.0 * xf_chip.sy,
                half * 2.0,
                half * 2.0,
                13.0 * xf_chip.sx,
                4.2 * xf_chip.sx,
                0.0,
                accent.solid.with_a(0.20 * (1.0 - 0.35 * drop_e)),
            );
        }

        // the mark; tilts with the lift spring and follows the pointer slightly
        let tl = mp(xf_chip, chip.x, chip.y);
        let tilt = xf_rotate_about((v.tilt_deg * 0.30).clamp(-9.0, 9.0), center.x, center.y);
        let px = v.chip_parallax[0] * 1.4 * xf_chip.sx;
        let py = v.chip_parallax[1] * 1.4 * xf_chip.sy;
        let extra = xf_mul(Transform::from_row(1.0, 0.0, 0.0, 1.0, px, py), tilt);
        if let Some(m) = brand {
            m.draw(
                pix,
                tl.x,
                tl.y,
                chip.w * xf_chip.sx,
                1.0 - 0.32 * drop_e,
                extra,
            );
        }
        if drop_e > 0.001 {
            let bob = (v.time * 3.2).sin() * 1.0 * xf_chip.sx;
            icon::arrow_down(
                pix,
                center.x,
                center.y + bob,
                24.0 * xf_chip.sx,
                Rgba::new(1.0, 1.0, 1.0, 0.97 * drop_e),
            );
        }
    }

    // ---- text column --------------------------------------------------------
    let mut ui = Ui::new(xf_ui, text);
    let title_base = ui.base_center(FontId::Bold, 16.5, TITLE_CY);
    let row2_base = ui.base_center(FontId::Regular, 12.0, ROW2_CY);

    // title: normal cross-fades to the confirmation prompt, or slides away
    // for the drop prompt.
    let idle_title = (1.0 - drop_e) * (1.0 - confirm_e);
    if idle_title > 0.004 {
        ui.draw(
            pix,
            v.tr.app_title(),
            TX,
            title_base - drop_e * 7.0 - confirm_e * 5.0,
            FontId::Bold,
            16.5,
            ink,
            idle_title,
        );
    }
    if confirm_e * (1.0 - drop_e) > 0.004 {
        ui.draw(
            pix,
            v.tr.confirm_title(),
            TX,
            title_base + (1.0 - confirm_e) * 5.0,
            FontId::Bold,
            15.5,
            ink,
            confirm_e * (1.0 - drop_e),
        );
    }
    if drop_e > 0.004 {
        let title = match &v.phase {
            CardPhase::Drop { count, .. } => {
                if *count > 0 {
                    v.tr.drop_release(*count)
                } else {
                    v.tr.drop_release_any().to_string()
                }
            }
            _ => v.tr.drop_release_any().to_string(),
        };
        let size = if ui.width(&title, FontId::Bold, 15.0) > CARD_W - TX - 14.0 {
            13.0
        } else {
            15.0
        };
        ui.draw(
            pix,
            &title,
            TX,
            title_base + (1.0 - drop_e) * 7.0,
            FontId::Bold,
            size,
            ink,
            drop_e,
        );
    }

    // second row: count line / toast / drop size / busy line — the confirmation
    // buttons fade in over this row.
    let row_a = (1.0 - drop_e) * (1.0 - confirm_e) * (1.0 - busy_e);
    let toast_shown = v
        .toast
        .as_ref()
        .map(|t| t.t > 0.004)
        .unwrap_or(false);
    if let Some(toast) = &v.toast {
        if toast_shown && row_a > 0.004 {
            draw_toast(&mut ui, pix, toast, TX, ROW2_CY, pal, st.theme);
        }
    }
    let count_a = row_a * (1.0 - reveal);
    if count_a > 0.004 && !toast_shown {
        let roll = v.roll.clamp(0.0, 1.0);
        let e = Ease::OutCubic.apply(roll);
        if roll < 1.0 {
            if let Some(prev) = &v.prev_line {
                ui.draw(
                    pix,
                    prev,
                    TX,
                    row2_base - e * 8.0,
                    FontId::Regular,
                    12.0,
                    ink2_r,
                    (1.0 - e) * 0.9 * count_a,
                );
            }
        }
        if roll > 0.0 || v.prev_line.is_none() {
            let off = (1.0 - e) * 9.0;
            let count_part = v.count.to_string();
            let full = v.tr.items_line(v.count, &v.size_text);
            let rest = full.strip_prefix(&count_part).unwrap_or("").to_string();
            let dim = if v.count == 0 { ink2_r } else { ink_r };
            let pen = ui.draw(
                pix,
                &count_part,
                TX,
                row2_base + off,
                FontId::Bold,
                12.5,
                dim,
                count_a,
            );
            ui.draw(
                pix,
                &rest,
                pen,
                row2_base + off,
                FontId::Regular,
                12.0,
                ink2_r,
                count_a,
            );
        }
    }
    if drop_e > 0.004 {
        if let CardPhase::Drop {
            size_text: Some(sz),
            ..
        } = &v.phase
        {
            let s = v.tr.drop_size(sz);
            ui.draw(
                pix,
                &s,
                TX,
                row2_base + (1.0 - drop_e) * 6.0,
                FontId::Regular,
                12.0,
                ink2_r,
                drop_e * 0.95,
            );
        }
    }
    if busy_e > 0.004 {
        let line = match &v.phase {
            CardPhase::Busy { removed } if *removed > 0 => v.tr.busy_emptying(*removed),
            _ => v.tr.busy_starting().to_string(),
        };
        ui.draw(
            pix,
            &line,
            TX,
            row2_base + (1.0 - busy_e) * 6.0,
            FontId::Regular,
            12.0,
            ink_r,
            busy_e * (1.0 - drop_e),
        );
    }

    // ---- "…" menu button ------------------------------------------------------
    let more_a = idle_title * (1.0 - busy_e);
    if more_a > 0.004 {
        let m = lay.more;
        let hov = v.hover_more.clamp(0.0, 1.0);
        let press = v.press_more.clamp(0.0, 1.0);
        let cx = m.cx();
        let cy = m.cy();
        let sc = 1.0 - 0.06 * press + 0.05 * hov;
        let xf_m = xf_mul(xf_ui, xf_scale_about(sc, cx, cy));
        // At rest the affordance is just the three dots — no circle or ring
        // around them, so it reads as a quiet glyph next to the title. On
        // hover / press a soft rounded-square ghost chip fades in behind the
        // dots (the same 7 % ink-wash + hairline as the Clear / Open ghost
        // pills), and the dots take the accent colour.
        let chip_a = hov * more_a;
        if chip_a > 0.004 {
            let ch = 11.0;
            let (bg, line) = if dark_ink {
                (
                    Rgba::hex(0x17202E, 0.07 + 0.05 * hov),
                    Rgba::hex(0x17202E, 0.14 + 0.10 * hov),
                )
            } else {
                (
                    Rgba::new(1.0, 1.0, 1.0, 0.13 + 0.07 * hov),
                    Rgba::new(1.0, 1.0, 1.0, 0.24 + 0.10 * hov),
                )
            };
            fill_rrect(
                pix,
                cx - ch,
                cy - ch,
                ch * 2.0,
                ch * 2.0,
                9.0,
                &solid_paint(bg.with_a(bg.a * chip_a)),
                xf_m,
            );
            stroke_rrect(
                pix,
                cx - ch + 0.5,
                cy - ch + 0.5,
                ch * 2.0 - 1.0,
                ch * 2.0 - 1.0,
                8.5,
                1.0,
                &solid_paint(line.with_a(line.a * chip_a)),
                xf_m,
            );
        }
        let dot = ink2.lerp(accent.solid, hov).with_a((0.70 + 0.28 * hov) * more_a);
        crate::gfx::ui_icons::draw(
            pix,
            crate::gfx::ui_icons::UiIcon::Ellipsis,
            cx,
            cy,
            21.0,
            dot,
            xf_m,
        );
    }

    // ---- hover buttons: Clear / Open ----------------------------------------
    let disabled = busy_e > 0.35;
    let idle_btn_w = (1.0 - confirm_e) * (1.0 - drop_e) * (1.0 - busy_e) * reveal;
    if idle_btn_w > 0.004 {
        let y_off = (1.0 - reveal) * 5.0;
        let sc = (1.0 - 0.045 * drop_e) * (0.94 + 0.06 * reveal);
        let empty_a = idle_btn_w * if disabled { 0.45 } else { 1.0 };
        let open_a = idle_btn_w * if disabled { 0.55 } else { 1.0 };
        draw_button(
            &mut ui,
            pix,
            lay.empty,
            v.tr.empty(),
            BtnKind::Danger,
            if disabled { 0.0 } else { v.hover_empty },
            v.press_empty,
            empty_a,
            y_off,
            sc,
            st.theme,
            v.count == 0 && !disabled,
            dark_ink,
        );
        draw_button(
            &mut ui,
            pix,
            lay.open,
            v.tr.open(),
            BtnKind::Accent,
            if disabled { 0.0 } else { v.hover_open },
            v.press_open,
            open_a,
            y_off,
            sc,
            st.theme,
            false,
            dark_ink,
        );
    }

    // ---- confirmation buttons -----------------------------------------------
    let confirm_btn_w = confirm_e * (1.0 - drop_e);
    if confirm_btn_w > 0.004 {
        let in_a = Ease::OutCubic.apply(v.confirm.clamp(0.0, 1.0));
        draw_button(
            &mut ui,
            pix,
            lay.cancel,
            v.tr.cancel(),
            BtnKind::Ghost,
            v.hover_cancel,
            v.press_cancel,
            confirm_btn_w * in_a,
            (1.0 - in_a) * 6.0,
            0.94 + 0.06 * in_a,
            st.theme,
            false,
            dark_ink,
        );
        let del_s = Ease::OutBack
            .apply(v.confirm.clamp(0.0, 1.0))
            .clamp(0.0, 1.12);
        draw_button(
            &mut ui,
            pix,
            lay.delete,
            v.tr.delete_forever(),
            BtnKind::Danger,
            v.hover_delete,
            v.press_delete,
            confirm_btn_w * in_a.min(1.0),
            (1.0 - in_a) * 7.0,
            0.93 + 0.07 * del_s.min(1.0),
            st.theme,
            false,
            dark_ink,
        );
    }
}

fn draw_toast(
    ui: &mut Ui,
    pix: &mut Pixmap,
    toast: &ToastView,
    x: f32,
    center_y: f32,
    pal: &crate::theme::Palette,
    theme: &Theme,
) {
    let te = Ease::OutCubic.apply(toast.t.clamp(0.0, 1.0));
    let alpha = te;
    if alpha <= 0.004 {
        return;
    }
    let sc = 0.92 + 0.08 * Ease::OutBack.apply(toast.t.clamp(0.0, 1.0)).min(1.05);
    let off_y = (1.0 - te) * 4.0;
    let cx = x;
    let tw = ui.width(&toast.text, FontId::Regular, 10.5);
    let h = 21.0;
    let icon_w = 11.0;
    let pad = 7.0;
    let gap = 4.0;
    let w = pad + icon_w + gap + tw + pad + 1.0;
    let local = xf_scale_about(sc, cx, center_y + off_y);
    let xf_t = xf_mul(ui.xf, local);

    // inverse pill: maximum legibility over any backdrop
    let bg = if theme.is_dark() {
        Rgba::new(0.97, 0.98, 1.0, 0.95 * alpha)
    } else {
        Rgba::hex(0x141B27, 0.90 * alpha)
    };
    let fg = if theme.is_dark() {
        Rgba::hex(0x141B27, 1.0 * alpha)
    } else {
        Rgba::new(1.0, 1.0, 1.0, 1.0 * alpha)
    };
    fill_rrect(
        pix,
        cx,
        center_y + off_y - h * 0.5,
        w,
        h,
        h * 0.5,
        &solid_paint(bg),
        xf_t,
    );
    let c_pt = mp(xf_t, cx + pad + icon_w * 0.5, center_y + off_y);
    match toast.kind {
        ToastKind::Ok => icon::check(
            pix,
            c_pt.x,
            c_pt.y,
            10.0 * xf_t.sx,
            theme
                .accent
                .solid
                .lerp(fg, if theme.is_dark() { 0.0 } else { 0.15 })
                .with_a(alpha),
        ),
        ToastKind::Warn => icon::alert(
            pix,
            c_pt.x,
            c_pt.y,
            10.0 * xf_t.sx,
            pal.danger.with_a(alpha),
        ),
        ToastKind::Info => {
            icon::alert(pix, c_pt.x, c_pt.y, 11.0 * xf_t.sx, fg.with_a(alpha * 0.85))
        }
    }
    let p = mp(
        xf_t,
        cx + pad + icon_w + gap,
        ui.base_center(FontId::Regular, 10.5, center_y + off_y),
    );
    ui.text.draw_fade(
        pix,
        &toast.text,
        p.x,
        p.y,
        FontId::Regular,
        10.5 * xf_t.sx,
        fg,
        alpha,
    );
}

enum BtnKind {
    Ghost,
    Accent,
    Danger,
}

#[allow(clippy::too_many_arguments)]
fn draw_button(
    ui: &mut Ui,
    pix: &mut Pixmap,
    r: Hit,
    label: &str,
    kind: BtnKind,
    hover: f32,
    press: f32,
    alpha: f32,
    y_off: f32,
    scale: f32,
    theme: &Theme,
    subtle: bool,
    dark_ink: bool,
) {
    if alpha <= 0.004 {
        return;
    }
    let pal = &theme.pal;
    let cx = r.cx();
    let cy = r.cy() + y_off;
    let sc = scale * (1.0 + 0.035 * hover - 0.06 * press);
    let xf_b = xf_mul(ui.xf, xf_scale_about(sc, cx, cy));
    let (x, y, w, h) = (r.x, r.y + y_off, r.w, r.h);
    let font_px = 11.0;
    match kind {
        BtnKind::Ghost => {
            let a = alpha * if subtle { 0.55 } else { 1.0 };
            let hov = hover.clamp(0.0, 1.0);
            // Ghost pill adapts to the ink polarity: a dark translucent pill on
            // bright glass, a light one on dark glass, with a hairline border.
            let (bg, line) = if dark_ink {
                (
                    Rgba::hex(0x17202E, 0.07 + 0.07 * hov),
                    Rgba::hex(0x17202E, 0.15 + 0.10 * hov),
                )
            } else {
                (
                    Rgba::new(1.0, 1.0, 1.0, 0.14 + 0.10 * hov),
                    Rgba::new(1.0, 1.0, 1.0, 0.26 + 0.12 * hov),
                )
            };
            fill_rrect(
                pix,
                x,
                y,
                w,
                h,
                h * 0.5,
                &solid_paint(bg.with_a(bg.a * a)),
                xf_b,
            );
            stroke_rrect(
                pix,
                x + 0.5,
                y + 0.5,
                w - 1.0,
                h - 1.0,
                (h - 1.0) * 0.5,
                1.0,
                &solid_paint(line.with_a(line.a * a)),
                xf_b,
            );
            let p = mp(xf_b, cx, ui.base_center(FontId::Regular, font_px * scale, cy));
            let tw = ui
                .text
                .width(label, FontId::Regular, font_px * xf_b.sx);
            let label_col = if dark_ink {
                Rgba::hex(0x17202E, 0.92)
            } else {
                Rgba::new(1.0, 1.0, 1.0, 0.95)
            };
            ui.text.draw_fade(
                pix,
                label,
                p.x - tw * 0.5,
                p.y,
                FontId::Regular,
                font_px * xf_b.sx,
                label_col,
                a,
            );
        }
        BtnKind::Accent | BtnKind::Danger => {
            // Clear / Delete share the accent pill's construction (gradient,
            // top gloss, hairline rim, outer glow) — only the palette is the
            // fixed danger red, so the glow reads the same in every theme.
            let (from, to, glow, glow_a) = match kind {
                BtnKind::Accent => (
                    theme.accent.from,
                    theme.accent.to,
                    theme.accent.glow,
                    0.30,
                ),
                _ => {
                    let (f, t, g) = if theme.is_dark() {
                        (0xFF5A64u32, 0xFF8A73u32, 0xFF4655u32)
                    } else {
                        (0xF2434Cu32, 0xFF6F5Eu32, 0xFF3D4Au32)
                    };
                    (Rgba::hex(f, 1.0), Rgba::hex(t, 1.0), Rgba::hex(g, 1.0), 0.46)
                }
            };
            let c_phys = mp(xf_b, cx, cy);
            let hw = w * 0.5 * xf_b.sx;
            let hh = h * 0.5 * xf_b.sy;
            soft_shadow(
                pix,
                c_phys.x - hw,
                c_phys.y - hh + 3.0 * xf_b.sy,
                hw * 2.0,
                hh * 2.0,
                hh,
                4.5 * xf_b.sx,
                0.0,
                glow.with_a(glow_a * alpha * (0.82 + 0.36 * hover)),
            );

            let hov = hover.clamp(0.0, 1.0);
            let f = from.lerp(Rgba::WHITE, 0.10 * hov).fade(alpha);
            let t = to.lerp(Rgba::WHITE, 0.14 * hov).fade(alpha);
            if let Some(p) = gradient_paint(x, y, x + w * 0.9, y + h, &[(0.0, f), (1.0, t)]) {
                fill_rrect(pix, x, y, w, h, h * 0.5, &p, xf_b);
            }
            if let Some(p) = gradient_paint(
                x,
                y,
                x,
                y + h * 0.62,
                &[
                    (0.0, Rgba::new(1.0, 1.0, 1.0, 0.30 * alpha)),
                    (1.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
                ],
            ) {
                fill_rrect(
                    pix,
                    x + 1.0,
                    y + 1.0,
                    w - 2.0,
                    h - 2.0,
                    (h - 2.0) * 0.5,
                    &p,
                    xf_b,
                );
            }
            stroke_rrect(
                pix,
                x + 0.5,
                y + 0.5,
                w - 1.0,
                h - 1.0,
                (h - 1.0) * 0.5,
                1.0,
                &solid_paint(Rgba::new(1.0, 1.0, 1.0, 0.34 * alpha)),
                xf_b,
            );
            let p = mp(xf_b, cx, ui.base_center(FontId::Bold, font_px * scale, cy));
            let tw = ui.text.width(label, FontId::Bold, font_px * xf_b.sx);
            ui.text.draw_fade(
                pix,
                label,
                p.x - tw * 0.5,
                p.y,
                FontId::Bold,
                font_px * xf_b.sx,
                pal.on_accent.with_a(0.98),
                alpha,
            );
        }
    }
}

fn ring_path(cx: f32, cy: f32, r: f32) -> Option<Path> {
    let n = 72;
    let mut pb = PathBuilder::new();
    for i in 0..=n {
        let a = i as f32 / n as f32 * std::f32::consts::TAU;
        let (x, y) = (cx + r * a.cos(), cy + r * a.sin());
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    pb.close();
    pb.finish()
}

/// Open arc from `start` sweeping `sweep` radians (clockwise in y-down space).
fn arc_path(cx: f32, cy: f32, r: f32, start: f32, sweep: f32) -> Option<Path> {
    let n = ((sweep.abs() * r * 0.6).ceil() as usize).clamp(8, 160);
    let mut pb = PathBuilder::new();
    for i in 0..=n {
        let a = start + sweep * i as f32 / n as f32;
        let (x, y) = (cx + r * a.cos(), cy + r * a.sin());
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    pb.finish()
}

// ---------------------------------------------------------------------------
// Dock-attached form: the recycle widget snapped to the dock becomes a small
// round bubble showing only the bin mark; hovering replaces the mark with two
// round actions (open / empty), and emptying asks for confirmation with a
// cancel / delete pair.
// ---------------------------------------------------------------------------

/// Logical hit rectangles of the dock-attached bin bubble (`d` = diameter).
#[derive(Clone, Copy, Debug)]
pub struct BinBubbleLayout {
    pub open: Hit,
    pub empty: Hit,
    pub cancel: Hit,
    pub delete: Hit,
}

pub fn bin_bubble_layout(d: f32) -> BinBubbleLayout {
    let size = d * 0.36;
    let gap = d * 0.055;
    let total = size * 2.0 + gap;
    let x0 = (d - total) * 0.5;
    let y0 = (d - size) * 0.5;
    let a = Hit {
        x: x0,
        y: y0,
        w: size,
        h: size,
    };
    let b = Hit {
        x: x0 + size + gap,
        y: y0,
        w: size,
        h: size,
    };
    BinBubbleLayout {
        open: a,
        empty: b,
        cancel: a,
        delete: b,
    }
}

/// State for the dock-attached bin bubble UI pass.
pub struct BinBubbleView {
    pub d: f32,
    pub hover: f32,
    pub hover_open: f32,
    pub hover_empty: f32,
    pub hover_cancel: f32,
    pub hover_delete: f32,
    pub press_open: f32,
    pub press_empty: f32,
    pub press_cancel: f32,
    pub press_delete: f32,
    pub confirm: f32,
    pub busy: f32,
    pub progress: f32,
    pub time: f32,
    pub count: u64,
    pub pal: Pal,
}

#[allow(clippy::too_many_arguments)]
pub fn paint_bin_bubble(
    mut pix: Pixmap,
    v: &BinBubbleView,
    text: &mut TextSystem,
    brand: Option<&BrandMark>,
    scale: f32,
) -> Pixmap {
    let d = v.d;
    let cx = d * 0.5;
    let cy = d * 0.5;
    let reveal = Ease::OutCubic.apply(v.hover.clamp(0.0, 1.0));
    let confirm = Ease::OutCubic.apply(v.confirm.clamp(0.0, 1.0));
    let busy = v.busy.clamp(0.0, 1.0);
    // The bin mark fades out while the hover actions (or confirmation /
    // emptying UI) are showing.
    let icon_a = (1.0 - reveal) * (1.0 - confirm) * (1.0 - busy);
    if icon_a > 0.01 {
        if let Some(m) = brand {
            let sz = d * 0.52 * scale * (1.0 - 0.12 * reveal).clamp(0.86, 1.0);
            let x = (d * scale - sz) * 0.5;
            let y = (d * scale - sz) * 0.5;
            m.draw(&mut pix, x, y, sz, icon_a, Transform::identity());
        }
    }
    let mut c = Canvas::new(pix, text, scale);
    c.now_ms = v.time as f64 * 1000.0;
    if brand.is_none() && icon_a > 0.01 {
        let g = d * 0.24;
        c.icon(
            UiIcon::Trash,
            cx - g,
            cy - g,
            cx + g,
            cy + g,
            v.pal.text.with_a(icon_a),
        );
    }
    if busy > 0.02 {
        // Emptying: progress arc around the middle with the bin mark inside.
        let r = d * 0.30;
        let w = (d * 0.055).max(2.2);
        c.arc(cx, cy, r, -90.0, 270.0, v.pal.track.with_a(0.65 * busy), w);
        let (a0, a1) = if v.progress >= 0.0 {
            (-90.0, -90.0 + 360.0 * v.progress.clamp(0.0, 1.0))
        } else {
            let ang = -180.0 + (v.time * 210.0) % 360.0;
            (ang, ang + 110.0)
        };
        if a1 - a0 > 1.0 {
            c.arc(cx, cy, r, a0, a1, v.pal.accent.with_a(0.95 * busy), w);
        }
        let g = d * 0.17;
        c.icon(
            UiIcon::Trash,
            cx - g,
            cy - g,
            cx + g,
            cy + g,
            v.pal.text.with_a(0.85 * busy),
        );
        return c.finish();
    }
    let lay = bin_bubble_layout(d);
    // Idle hover actions: open / empty.
    let idle_a = reveal * (1.0 - confirm);
    if idle_a > 0.01 {
        let specs: [(Hit, UiIcon, f32, f32, bool); 2] = [
            (lay.open, UiIcon::FolderOpen, v.hover_open, v.press_open, false),
            (lay.empty, UiIcon::Trash, v.hover_empty, v.press_empty, true),
        ];
        for (hit, icon, hov, press, danger) in specs {
            paint_bubble_button(
                &mut c, hit, icon, hov, press, danger, idle_a, v.count > 0, &v.pal,
            );
        }
    }
    // Confirmation: cancel / delete forever.
    if confirm > 0.01 {
        let specs: [(Hit, UiIcon, f32, f32, bool); 2] = [
            (lay.cancel, UiIcon::Close, v.hover_cancel, v.press_cancel, false),
            (lay.delete, UiIcon::Trash, v.hover_delete, v.press_delete, true),
        ];
        for (hit, icon, hov, press, danger) in specs {
            paint_bubble_button(&mut c, hit, icon, hov, press, danger, confirm, true, &v.pal);
        }
    }
    c.finish()
}

#[allow(clippy::too_many_arguments)]
fn paint_bubble_button(
    c: &mut Canvas,
    hit: Hit,
    icon: UiIcon,
    hover: f32,
    press: f32,
    danger: bool,
    alpha: f32,
    enabled: bool,
    pal: &Pal,
) {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.01 {
        return;
    }
    let hov = hover.clamp(0.0, 1.0);
    let pr = press.clamp(0.0, 1.0);
    let grow = 0.80 + 0.20 * a + 0.10 * hov - 0.09 * pr;
    let (bcx, bcy) = (hit.cx(), hit.cy());
    let r = hit.w * 0.5 * grow;
    // Neutral chip contrasts with the ink: dark chip under white ink on dark
    // glass, light chip under dark ink on bright glass.
    let base = if pal.icon_light {
        Rgba::new(0.0, 0.0, 0.0, 0.46)
    } else {
        Rgba::new(1.0, 1.0, 1.0, 0.78)
    };
    let hi = if danger {
        pal.red
    } else {
        Rgba::new(0.12, 0.52, 1.0, 1.0)
    };
    let tint = hov * if enabled { 0.92 } else { 0.22 };
    let bg = base
        .lerp(hi, tint)
        .with_a(a * if enabled { 0.95 } else { 0.45 });
    c.circle(bcx, bcy, r, bg);
    if hov > 0.05 && enabled {
        c.arc(
            bcx,
            bcy,
            r,
            0.0,
            359.9,
            Rgba::new(1.0, 1.0, 1.0, 0.30 * a * hov),
            1.0,
        );
    }
    let isz = hit.w * 0.46;
    let col = if !enabled {
        pal.faint.with_a(a * 0.62)
    } else if hov > 0.45 {
        Rgba::new(1.0, 1.0, 1.0, a * 0.98)
    } else if danger {
        pal.red.with_a(a * 0.95)
    } else {
        pal.text.with_a(a * 0.95)
    };
    c.icon(
        icon,
        bcx - isz * 0.5,
        bcy - isz * 0.5,
        bcx + isz * 0.5,
        bcy + isz * 0.5,
        col,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_boxes_stay_inside_the_card() {
        let l = layout();
        for h in [l.chip, l.more, l.empty, l.open, l.cancel, l.delete] {
            assert!(
                h.x >= 0.0 && h.y >= 0.0 && h.x + h.w <= CARD_W && h.y + h.h <= CARD_H,
                "{h:?}"
            );
        }
        // Clear / Open and Cancel / Delete share one width and sit on one row.
        assert_eq!(l.open.w, l.empty.w);
        assert_eq!(l.open.y, l.empty.y);
        assert_eq!(l.delete.w, l.cancel.w);
        assert_eq!(l.delete.y, l.cancel.y);
        assert!(l.empty.x + l.empty.w <= l.open.x, "buttons must not overlap");
        assert!(l.cancel.x + l.cancel.w <= l.delete.x, "buttons must not overlap");
        assert!((l.open.x + l.open.w - (CARD_W - 16.0)).abs() < 0.01);
        assert!(l.more.y + l.more.h <= l.empty.y, "menu button must sit above the action row");
        assert_eq!((l.open.x, l.open.y, l.open.w, l.open.h), (l.delete.x, l.delete.y, l.delete.w, l.delete.h));
        assert_eq!((l.empty.x, l.empty.y, l.empty.w, l.empty.h), (l.cancel.x, l.cancel.y, l.cancel.w, l.cancel.h));
        // The menu button lives in the top-right corner, clear of the buttons.
        assert!(l.more.x > CARD_W * 0.7 && l.more.y < l.cancel.y);
        assert!(l.more.y + l.more.h <= l.cancel.y, "menu button must not overlap the button row");
        assert!(l.cancel.contains(l.cancel.cx(), l.cancel.cy()));
        assert!(!l.card.contains(CARD_W + 1.0, 10.0));
    }

    #[test]
    fn card_radius_matches_the_reference_proportions() {
        // 228×88 → 2.59:1 and a default radius of 0.33·H, like the reference.
        assert!((CARD_W / CARD_H - 2.59).abs() < 0.03);
        let r = radius(29.0);
        assert!((r / CARD_H - 0.33).abs() < 0.02, "radius {r}");
        assert_eq!(radius(5.0), 10.0);
        assert_eq!(radius(80.0), CARD_H * 0.5);
    }
}
