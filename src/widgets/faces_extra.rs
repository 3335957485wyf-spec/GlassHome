//! The music widget (the now-playing card in a cell) and the desktop
//! organizers (DeskFiles, DeskApps).
//!
//! Ported from Atrium's `widget_extra_faces.cpp` (PaintMusicFace,
//! PaintSmallMusic, PaintShelfFace and the shelf model helpers) with the
//! content drawn on RecycleGlass's glass through `Pal` (no face or veil).

use std::collections::hash_map::Entry;

use crate::color::Rgba;
use crate::gfx::ui_icons::UiIcon;
use crate::i18n::format_size;
use crate::sys::shelf::{shelf_kind_of, ShelfItem, ShelfKind, ShelfPin};
use crate::widgets::canvas::{self, Canvas, Weight};
use crate::widgets::{
    Pal, State, WidgetContent, WidgetHit, WidgetKind, WidgetSize, WidgetWorld, PAD, RADIUS,
    RADIUS_M, TYPE_BODY, TYPE_BODY_LINE, TYPE_CAPTION,
};

// --- Desktop organizers (DeskFiles, DeskApps) ---

const SHELF_PAD: f32 = 12.0;
const HEADER_H: f32 = 26.0; // compact title strip (icon tile + name + buttons)
/// Only this top strip of a file shelf drags the whole widget; the grid below
/// is reserved for clicking files, rubber-band selection and dragging files out.
pub const SHELF_HEADER_BAND: f32 = SHELF_PAD + HEADER_H + 2.0;
const NAME_H: f32 = 20.0; // one-line name under a medium icon
const NAME_H_LARGE: f32 = 50.0; // two-line name under a large icon
const LIST_ROW_M: f32 = 36.0;
const LIST_ROW_L: f32 = 44.0;

/// The files box's kinds: tag stored in `content.text`, English and Chinese labels.
pub const FILTERS: [(&str, &str, &str); 5] = [
    ("", "All", "全部"),
    ("doc", "Documents", "文档"),
    ("pic", "Pictures", "图片"),
    ("folder", "Folders", "文件夹"),
    ("other", "Others", "其他"),
];

fn tr(english: bool, en: &'static str, zh: &'static str) -> &'static str {
    if english {
        en
    } else {
        zh
    }
}

/// The layout of a box: a 3-column icon grid (DeskBox-style cards) or a
/// detailed one-column list. Both share the same header strip and scrolling.
#[derive(Clone, Copy, Debug)]
struct ShelfGrid {
    cols: usize,
    rows: usize,
    top: f32,
    cell_w: f32,
    cell_h: f32,
    icon: f32,
    names: bool,
    list: bool,
    name_h: f32,
    name_lines: usize,
}

impl ShelfGrid {
    fn bottom(&self) -> f32 {
        self.top + self.rows as f32 * self.cell_h
    }
}

fn shelf_grid(kind: WidgetKind, size: WidgetSize, content: &WidgetContent, fw: f32, fh: f32) -> ShelfGrid {
    let files = kind == WidgetKind::DeskFiles;
    let list = files && content.view_list;
    let top = if files {
        SHELF_HEADER_BAND
    } else {
        PAD
    };
    let bottom_pad = if files { SHELF_PAD - 4.0 } else { PAD };
    let room = (fh - bottom_pad - top).max(1.0);
    let inner_w = fw - 2.0 * (if files { SHELF_PAD } else { PAD });
    if list {
        let row_h = if size == WidgetSize::Large {
            LIST_ROW_L
        } else {
            LIST_ROW_M
        };
        let rows = ((room / row_h) as i32).max(1) as usize;
        let icon = if size == WidgetSize::Large { 30.0 } else { 24.0 };
        return ShelfGrid {
            cols: 1,
            rows,
            top,
            cell_w: inner_w,
            cell_h: row_h,
            icon,
            names: true,
            list: true,
            name_h: row_h,
            name_lines: 1,
        };
    }
    let names = !content.hide_names && !(!files && size == WidgetSize::Small);
    let (cols, rows, icon, name_h, name_lines) = if !files && size == WidgetSize::Small {
        (3, 3, 36.0, 0.0, 0) // nine, as a folder's icon shows its apps
    } else if files {
        let large = size == WidgetSize::Large;
        // Large: 3 × 2 big cards with two-line names (DeskBox-style);
        // Medium: 3 × 2 compact cards with one-line names.
        let rows = 2;
        let name_h = if large { NAME_H_LARGE } else { NAME_H };
        let name_lines = if large { 2 } else { 1 };
        let cell_h = room / rows as f32;
        let icon = if names {
            (cell_h - name_h - 4.0).clamp(24.0, if large { 64.0 } else { 34.0 })
        } else {
            (cell_h - 8.0).clamp(24.0, if large { 88.0 } else { 44.0 })
        };
        (3, rows, icon, name_h, name_lines)
    } else {
        let icon = if size == WidgetSize::Large { 48.0 } else { 40.0 };
        let row_h = icon + if names { NAME_H + 4.0 } else { 12.0 };
        let rows = ((room / row_h) as i32).max(1) as usize;
        (4, rows, icon, NAME_H, if names { 1 } else { 0 })
    };
    let cell_h = room / rows as f32;
    ShelfGrid {
        cols,
        rows,
        top,
        cell_w: inner_w / cols as f32,
        cell_h,
        icon,
        names,
        list: false,
        name_h,
        name_lines,
    }
}

/// Canonical key of the folder a box shows (see `shelf::folder_key`).
pub fn shelf_source<'a>(kind: WidgetKind, content: &WidgetContent, world: &'a WidgetWorld) -> Option<&'a [ShelfItem]> {
    if kind == WidgetKind::DeskFiles {
        let folder = content.folder.trim();
        if !folder.is_empty() {
            let key = crate::sys::shelf::folder_key(folder);
            return Some(
                world
                    .shelf_folders
                    .get(&key)
                    .map(|v| v.as_slice())
                    .unwrap_or(&[]),
            );
        }
    }
    world.shelf.as_deref()
}

fn in_filter(it: &ShelfItem, filter: &str) -> bool {
    match filter {
        "doc" => it.kind == ShelfKind::Document,
        "pic" => it.kind == ShelfKind::Picture,
        "folder" => it.kind == ShelfKind::Folder,
        "other" => matches!(it.kind, ShelfKind::Archive | ShelfKind::Other | ShelfKind::App),
        _ => true,
    }
}

/// A box's items: the desktop's of its kind (minus removed ones), plus pinned
/// items in custom order.
pub fn shelf_visible_items(kind: WidgetKind, content: &WidgetContent, shelf: &[ShelfItem]) -> Vec<usize> {
    let apps = kind == WidgetKind::DeskApps;
    let mut out = Vec::new();
    for (i, it) in shelf.iter().enumerate() {
        if content.hidden.iter().any(|h| shelf_path_equal(h, &it.path)) {
            continue;
        }
        let pinned_here = content.pins.iter().any(|pin| shelf_path_equal(&pin.path, &it.path));
        let shown = if pinned_here {
            apps || in_filter(it, &content.text)
        } else {
            !it.pinned
                && if apps {
                    it.kind == ShelfKind::App
                } else {
                    it.kind != ShelfKind::App && in_filter(it, &content.text)
                }
        };
        if shown {
            out.push(i);
        }
    }
    if !content.order.is_empty() {
        let rank_of = |path: &str| {
            content
                .order
                .iter()
                .position(|o| shelf_path_equal(o, path))
                .unwrap_or(usize::MAX)
        };
        out.sort_by_key(|&i| rank_of(&shelf[i].path));
    } else {
        let by_name = |a: &ShelfItem, b: &ShelfItem| {
            let al = a.name.to_lowercase();
            let bl = b.name.to_lowercase();
            al.cmp(&bl).then_with(|| a.name.cmp(&b.name))
        };
        match content.sort_mode.min(3) {
            1 => out.sort_by(|&a, &b| {
                shelf[b]
                    .modified
                    .cmp(&shelf[a].modified)
                    .then_with(|| by_name(&shelf[a], &shelf[b]))
            }),
            2 => out.sort_by(|&a, &b| {
                shelf[b]
                    .size
                    .cmp(&shelf[a].size)
                    .then_with(|| by_name(&shelf[a], &shelf[b]))
            }),
            3 => out.sort_by(|&a, &b| {
                shelf_kind_rank(shelf[a].kind)
                    .cmp(&shelf_kind_rank(shelf[b].kind))
                    .then_with(|| by_name(&shelf[a], &shelf[b]))
            }),
            _ => out.sort_by(|&a, &b| by_name(&shelf[a], &shelf[b])),
        }
        if content.sort_desc {
            out.reverse();
        }
    }
    out
}

fn shelf_kind_rank(kind: ShelfKind) -> u8 {
    match kind {
        ShelfKind::Folder => 0,
        ShelfKind::Document => 1,
        ShelfKind::Picture => 2,
        ShelfKind::Archive => 3,
        ShelfKind::App => 4,
        ShelfKind::Other => 5,
    }
}

/// Resets a shelf's smooth-scroll state (when the source/view/filter changes).
pub fn shelf_reset_scroll(content: &mut WidgetContent) {
    content.scroll = 0.0;
    content.scroll_target = 0.0;
    content.scroll_vel = 0.0;
    content.scroll_last_ms = 0.0;
    content.scroll_hold_ms = 0.0;
}

const SHELF_OVERSCROLL_MAX: f32 = 26.0;

/// Adds continuous wheel/trackpad input to the smooth-scroll target with
/// rubber-band resistance at the top/bottom edge.
pub fn shelf_scroll_by(content: &mut WidgetContent, notches: f32, row_h: f32, max: f32) {
    let max = max.max(0.0);
    // Start from the current animated position if the target was stale.
    if content.scroll_last_ms == 0.0 && content.scroll_target == 0.0 && content.scroll != 0.0 {
        content.scroll_target = content.scroll;
    }
    let step = row_h.max(24.0) * 1.15;
    let mut next = content.scroll_target - notches * step;
    if next < 0.0 {
        let over = -next;
        next = -SHELF_OVERSCROLL_MAX * (1.0 - (-over / 180.0).exp());
    } else if next > max {
        let over = next - max;
        next = max + SHELF_OVERSCROLL_MAX * (1.0 - (-over / 180.0).exp());
    }
    content.scroll_target = next;
    content.scroll_hold_ms = 0.0;
}

/// Advances the smooth-scroll spring one frame; returns true while it still
/// needs another frame. Overscrolled targets hold briefly and then spring
/// back into range, producing the rubber-band bounce.
fn step_shelf_scroll(content: &mut WidgetContent, now_ms: f64, max: f32) -> bool {
    let max = max.max(0.0);
    let dt = if content.scroll_last_ms > 0.0 {
        ((now_ms - content.scroll_last_ms) / 1000.0).clamp(0.0, 0.05) as f32
    } else {
        1.0 / 60.0
    };
    content.scroll_last_ms = now_ms;
    let overscrolled = content.scroll_target < 0.0 || content.scroll_target > max;
    if overscrolled {
        content.scroll_hold_ms += dt * 1000.0;
        if content.scroll_hold_ms > 70.0 {
            content.scroll_target = content.scroll_target.clamp(0.0, max);
        }
    } else {
        content.scroll_hold_ms = 0.0;
    }
    let goal = content.scroll_target;
    let k = 320.0;
    let damp = 30.0;
    let acc = (goal - content.scroll) * k - content.scroll_vel * damp;
    content.scroll_vel += acc * dt;
    content.scroll += content.scroll_vel * dt;
    let still = (content.scroll - goal).abs() < 0.04
        && content.scroll_vel.abs() < 0.4
        && content.scroll_target == goal.clamp(0.0, max);
    if still {
        content.scroll = goal;
        content.scroll_vel = 0.0;
        false
    } else {
        true
    }
}

/// A wheel notch scrolls one row.
pub fn shelf_row_height(kind: WidgetKind, size: WidgetSize, content: &WidgetContent) -> f32 {
    shelf_grid(kind, size, content, size.width(), size.height()).cell_h
}

/// How far a box's content goes past the widget.
pub fn shelf_scroll_max(kind: WidgetKind, size: WidgetSize, content: &WidgetContent, world: &WidgetWorld) -> f32 {
    let g = shelf_grid(kind, size, content, size.width(), size.height());
    let n = shelf_source(kind, content, world)
        .map(|shelf| shelf_visible_items(kind, content, shelf).len())
        .unwrap_or(0)
        + usize::from(kind == WidgetKind::DeskApps);
    let rows = (n as f32 / g.cols.max(1) as f32).ceil();
    ((rows - g.rows as f32) * g.cell_h).max(0.0)
}

/// Windows paths compare as ordinals, case-insensitively, with either slash.
pub fn shelf_path_equal(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let norm = |ch: char| if ch == '/' { '\\' } else { ch };
    let mut ai = a.chars().map(norm);
    let mut bi = b.chars().map(norm);
    loop {
        match (ai.next(), bi.next()) {
            (None, None) => return true,
            (Some(x), Some(y)) => {
                let same = x == y || (x.is_ascii() && y.is_ascii() && x.eq_ignore_ascii_case(&y));
                if !same {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

pub fn shelf_add_paths(kind: WidgetKind, content: &mut WidgetContent, paths: &[String], max_entries: usize) -> bool {
    let mut changed = false;
    for path in paths {
        if path.is_empty() || path.encode_utf16().count() >= 32768 {
            continue;
        }
        let before = content.hidden.len();
        content.hidden.retain(|h| !shelf_path_equal(h, path));
        if content.hidden.len() != before {
            changed = true;
        }
        if content.pins.len() < max_entries
            && !content.pins.iter().any(|pin| shelf_path_equal(&pin.path, path))
        {
            content.pins.push(ShelfPin {
                path: path.clone(),
                name: String::new(),
            });
            changed = true;
        }
        if kind == WidgetKind::DeskFiles && !content.text.is_empty() {
            let is_dir = std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false);
            let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
            let tmp = ShelfItem {
                name: String::new(),
                path: path.clone(),
                pinned: true,
                kind: shelf_kind_of(file, is_dir),
                modified: 0,
                size: 0,
                icon: None,
                thumbnail: false,
            };
            if !in_filter(&tmp, &content.text) {
                content.text.clear();
                changed = true;
            }
        }
    }
    changed
}

// --- Shelf painting ---

fn state_moving(st: State, hovered: bool) -> bool {
    let target = if hovered { 1.0 } else { 0.0 };
    (st.hover - target).abs() > 0.005 || st.press > 0.005
}

fn paint_shelf_icon(c: &mut Canvas, pal: &Pal, it: &ShelfItem, r: [f32; 4]) {
    if let Some(icon) = &it.icon {
        if icon.width() > 0 && icon.height() > 0 {
            if it.thumbnail {
                c.image_rounded(icon, r[0], r[1], r[2], r[3], 8.0);
            } else {
                c.image(icon, r[0], r[1], r[2], r[3], 1.0);
            }
            return;
        }
    }
    let icon = match it.kind {
        ShelfKind::Folder => UiIcon::Folder,
        ShelfKind::Picture => UiIcon::Image,
        ShelfKind::App => UiIcon::AppWindow,
        ShelfKind::Document => UiIcon::FileText,
        ShelfKind::Archive => UiIcon::FileArchive,
        ShelfKind::Other => UiIcon::File,
    };
    c.icon_placeholder(pal, r[0], r[1], r[2], r[3], Some(icon), &it.name);
}

fn paint_rename_box(c: &mut Canvas, pal: &Pal, content: &WidgetContent, r: [f32; 4]) {
    let bg = if pal.light {
        Rgba::hex(0xFFFFFF, 0.96)
    } else {
        Rgba::hex(0x1D1F24, 0.96)
    };
    let ink = if pal.light {
        Rgba::hex(0x111317, 1.0)
    } else {
        Rgba::hex(0xF2F3F5, 1.0)
    };
    c.fill(r[0], r[1], r[2], r[3], 6.0, bg);
    c.stroke(r[0], r[1], r[2], r[3], 6.0, pal.accent, 1.2);
    let tx0 = r[0] + 5.0;
    let tx1 = r[2] - 5.0;
    let tw = c
        .text_width(&content.rename_text, TYPE_CAPTION, Weight::Normal)
        .min((tx1 - tx0).max(1.0));
    if content.rename_all && !content.rename_text.is_empty() {
        c.fill(
            tx0 - 1.0,
            r[1] + 3.0,
            (tx0 + tw + 1.0).min(tx1),
            r[3] - 3.0,
            3.0,
            pal.accent.with_a(0.35),
        );
    }
    c.text(
        &content.rename_text,
        tx0,
        r[1],
        tx1,
        r[3],
        TYPE_CAPTION,
        ink,
        Weight::Normal,
        0,
        false,
    );
    if !content.rename_all && content.caret_on {
        let cx = (tx0 + tw).min(tx1 - 1.0);
        c.fill(cx, r[1] + 3.0, cx + 1.0, r[3] - 3.0, 0.5, pal.accent);
    }
}

/// Where an icon is drawn: its cell's place (unscrolled), followed frame by
/// frame (about 60 ms to cover two thirds of the way) so neighbours slide
/// aside for a dragged icon as Launchpad's tiles do.
fn slide_to(content: &mut WidgetContent, path: &str, goal: (f32, f32), k: f32, moving: &mut bool) -> (f32, f32) {
    match content.slide.entry(path.to_string()) {
        Entry::Vacant(v) => {
            v.insert(goal);
            goal
        }
        Entry::Occupied(mut o) => {
            let at = o.get_mut();
            if (at.0 - goal.0).abs() < 0.4 && (at.1 - goal.1).abs() < 0.4 {
                *at = goal;
                return goal;
            }
            at.0 += (goal.0 - at.0) * k;
            at.1 += (goal.1 - at.1) * k;
            *moving = true;
            *at
        }
    }
}

/// Another frame while icons are still on their way.
fn keep_sliding(c: &mut Canvas, content: &mut WidgetContent, moving: bool) {
    content.slide_ms = if moving { c.now_ms } else { 0.0 };
    if moving {
        c.continue_();
    }
}

/// Let go: the icon glides home from where it was dropped.
fn take_shelf_drop(content: &mut WidgetContent, g: &ShelfGrid) {
    if !content.drop_path.is_empty() {
        if let Some(from) = content.drop_from {
            content.slide.insert(
                content.drop_path.clone(),
                (from.0 - g.cell_w * 0.5, from.1 + content.scroll - g.cell_h * 0.5),
            );
            content.slide_ms = 0.0;
        }
    }
    content.drop_path.clear();
    content.drop_from = None;
}

/// Lifted as Launchpad lifts a tile: a little larger, riding the pointer with
/// its name.
fn paint_lifted_shelf_icon(c: &mut Canvas, pal: &Pal, g: &ShelfGrid, it: &ShelfItem, at: (f32, f32)) {
    // Atrium scales the group 1.12 around the pointer and eases its opacity to
    // 0.92; the canvas has no group transform, so the icon box is enlarged here.
    let half = g.icon * 0.5 * 1.12;
    let icon = [at.0 - half, at.1 - half, at.0 + half, at.1 + half];
    paint_shelf_icon(c, pal, it, icon);
    if g.names && !g.list {
        c.text(
            &it.name,
            at.0 - g.cell_w * 0.5 + 3.0,
            icon[3] + 2.0,
            at.0 + g.cell_w * 0.5 - 3.0,
            icon[3] + 2.0 + g.name_h,
            TYPE_CAPTION,
            pal.text,
            Weight::Normal,
            1,
            g.name_lines > 1,
        );
    }
}

/// The name of the item under the pointer, when the box shows none: a
/// tooltip capsule over its cell.
fn paint_name_tip(c: &mut Canvas, pal: &Pal, name: &str, cell: [f32; 4], fw: f32) {
    let (w, h) = c.tooltip_size(name, fw - 8.0);
    let cx = (cell[0] + cell[2]) * 0.5;
    let l = (cx - w * 0.5).clamp(4.0, fw - 4.0 - w);
    let top = 4.0f32.max(cell[3] - h + 4.0);
    c.tooltip(pal, l, top, l + w, top + h, name);
}

/// The cell an item shows in while one is dragged: the dragged one's left
/// out, a gap at the target.
fn shelf_display_index(k: usize, from_idx: usize, target: i32) -> usize {
    if target < 0 {
        return k;
    }
    let rest = if k < from_idx { k } else { k - 1 };
    if rest >= target as usize {
        rest + 1
    } else {
        rest
    }
}

fn folder_title(folder: &str, english: bool) -> String {
    let f = folder.trim().trim_end_matches(['\\', '/']);
    if f.is_empty() {
        return tr(english, "Desktop", "桌面").to_string();
    }
    let base = f.rsplit(['\\', '/']).next().unwrap_or(f);
    if base.is_empty() {
        f.to_string()
    } else {
        base.to_string()
    }
}

fn paint_shelf_button(
    c: &mut Canvas,
    pal: &Pal,
    content: &mut WidgetContent,
    r: [f32; 4],
    id: &str,
    icon: UiIcon,
    hits: &mut Vec<WidgetHit>,
) {
    let on = content
        .pointer
        .is_some_and(|at| at.0 >= r[0] && at.0 < r[2] && at.1 >= r[1] && at.1 < r[3]);
    let st = content.states.of(c, id, on, false);
    if state_moving(st, on) {
        c.continue_();
    }
    if st.hover > 0.005 {
        c.fill(r[0], r[1], r[2], r[3], 8.0, canvas::alpha(pal.face, st.hover * 1.3));
    }
    let (cx, cy) = ((r[0] + r[2]) * 0.5, (r[1] + r[3]) * 0.5);
    let g = 7.0;
    c.icon(icon, cx - g, cy - g, cx + g, cy + g, pal.sub);
    hits.push(WidgetHit::new(r[0], r[1], r[2], r[3], id.to_string()));
}

#[allow(clippy::too_many_arguments)]
fn paint_shelf_header(
    c: &mut Canvas,
    kind: WidgetKind,
    content: &mut WidgetContent,
    world: &WidgetWorld,
    pal: &Pal,
    fw: f32,
    count: usize,
    hits: &mut Vec<WidgetHit>,
) {
    let english = world.english;
    let (icon, title) = if kind == WidgetKind::DeskApps {
        (UiIcon::AppWindow, tr(english, "Apps", "应用").to_string())
    } else {
        (UiIcon::FolderOpen, folder_title(&content.folder, english))
    };
    let tile = 26.0;
    let ty = SHELF_PAD - 1.0;
    c.fill(
        SHELF_PAD,
        ty,
        SHELF_PAD + tile,
        ty + tile,
        8.0,
        canvas::alpha(pal.accent, 0.20),
    );
    c.icon(
        icon,
        SHELF_PAD + 5.0,
        ty + 5.0,
        SHELF_PAD + tile - 5.0,
        ty + tile - 5.0,
        pal.accent,
    );
    let btn = 26.0;
    let gap = 4.0;
    let menu_x = fw - SHELF_PAD - btn;
    let add_x = menu_x - gap - btn;
    paint_shelf_button(
        c,
        pal,
        content,
        [add_x, ty, add_x + btn, ty + btn],
        "shelf-add",
        UiIcon::Plus,
        hits,
    );
    paint_shelf_button(
        c,
        pal,
        content,
        [menu_x, ty, menu_x + btn, ty + btn],
        "shelf-menu",
        UiIcon::Ellipsis,
        hits,
    );
    let count_text = count.to_string();
    let count_w = c.text_width(&count_text, TYPE_CAPTION, Weight::Normal).max(10.0);
    let count_x1 = add_x - 5.0;
    let count_x0 = count_x1 - count_w;
    if count_x0 > SHELF_PAD + tile + 28.0 {
        c.text(
            &count_text,
            count_x0,
            ty,
            count_x1,
            ty + tile,
            TYPE_CAPTION,
            pal.sub,
            Weight::Normal,
            2,
            false,
        );
    }
    let title_x = SHELF_PAD + tile + 8.0;
    let title_x1 = (count_x0 - 5.0).max(title_x + 20.0);
    c.text(
        &title,
        title_x,
        ty,
        title_x1,
        ty + tile,
        TYPE_BODY,
        pal.text,
        Weight::SemiBold,
        0,
        false,
    );
    if kind == WidgetKind::DeskFiles {
        hits.push(WidgetHit::new(
            SHELF_PAD,
            ty,
            title_x1,
            ty + tile,
            "shelf-choose",
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_empty_shelf(
    c: &mut Canvas,
    kind: WidgetKind,
    content: &WidgetContent,
    size: WidgetSize,
    english: bool,
    pal: &Pal,
    fw: f32,
    fh: f32,
    has_any: bool,
) {
    let (title, note) = if kind == WidgetKind::DeskApps {
        (
            tr(english, "No desktop apps", "没有桌面应用").to_string(),
            tr(english, "Right-click to add apps", "右键点击添加应用").to_string(),
        )
    } else if !content.folder.trim().is_empty() && has_any {
        (
            tr(english, "No matching files", "没有匹配的文件").to_string(),
            tr(english, "Right-click to change the filter", "右键更改筛选条件").to_string(),
        )
    } else if !content.folder.trim().is_empty() {
        (
            tr(english, "This folder is empty", "文件夹为空").to_string(),
            tr(english, "Right-click to choose another folder", "右键更换文件夹").to_string(),
        )
    } else if has_any {
        (
            tr(english, "No matching files", "没有匹配的文件").to_string(),
            tr(english, "Right-click to change the filter", "右键更改筛选条件").to_string(),
        )
    } else {
        (
            tr(english, "No desktop files", "没有桌面文件").to_string(),
            tr(english, "Right-click to add files or choose a folder", "右键添加文件或选择文件夹")
                .to_string(),
        )
    };
    let top = if kind == WidgetKind::DeskFiles {
        SHELF_PAD + HEADER_H + 4.0
    } else {
        0.0
    };
    let _ = size;
    c.empty_state(
        pal,
        SHELF_PAD,
        top,
        (fw - SHELF_PAD).max(SHELF_PAD + 16.0),
        fh,
        Some(UiIcon::FolderOpen),
        &title,
        &note,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn paint_shelf(
    c: &mut Canvas,
    kind: WidgetKind,
    size: WidgetSize,
    content: &mut WidgetContent,
    world: &WidgetWorld,
    pal: &Pal,
    fw: f32,
    fh: f32,
    hits: &mut Vec<WidgetHit>,
) {
    let source = shelf_source(kind, content, world);
    let shown: Vec<usize> = source
        .map(|shelf| shelf_visible_items(kind, content, shelf))
        .unwrap_or_default();
    if kind == WidgetKind::DeskFiles {
        paint_shelf_header(c, kind, content, world, pal, fw, shown.len(), hits);
    }
    let has_any = source.is_some_and(|shelf| !shelf.is_empty());
    let shelf = match source {
        Some(shelf) if !shown.is_empty() => shelf,
        _ => {
            paint_empty_shelf(c, kind, content, size, world.english, pal, fw, fh, has_any);
            return;
        }
    };
    let scroll_max = shelf_scroll_max(kind, size, content, world);
    if step_shelf_scroll(content, c.now_ms, scroll_max) {
        c.continue_();
    }
    let g = shelf_grid(kind, size, content, fw, fh);
    let pad_x = if kind == WidgetKind::DeskFiles {
        SHELF_PAD
    } else {
        PAD
    };
    let bottom = g.bottom();
    let mut tip: Option<(String, [f32; 4])> = None;
    let mut from_idx: Option<usize> = None;
    let mut dragged_item: Option<&ShelfItem> = None;
    if !content.drag_path.is_empty() {
        for (k, &idx) in shown.iter().enumerate() {
            let it = &shelf[idx];
            if shelf_path_equal(&it.path, &content.drag_path) {
                from_idx = Some(k);
                dragged_item = Some(it);
                break;
            }
        }
    }
    let gap: i32 = if dragged_item.is_some() {
        if content.drag_target >= 0 {
            content.drag_target
        } else {
            from_idx.unwrap_or(0) as i32
        }
    } else {
        -1
    };
    take_shelf_drop(content, &g);
    let dt = if content.slide_ms > 0.0 {
        (c.now_ms - content.slide_ms).min(50.0)
    } else {
        16.0
    };
    let follow = 1.0 - (-(dt as f32) / 60.0).exp();
    let mut moving = false;
    c.clip(0.0, g.top, fw, bottom);
    let total = shown.len() + usize::from(kind == WidgetKind::DeskApps);
    for k in 0..total {
        let place = if k == shown.len() {
            k
        } else {
            shelf_display_index(k, from_idx.unwrap_or(k), gap)
        };
        let col = (place % g.cols) as f32;
        let row = (place / g.cols) as f32;
        let mut x = pad_x + col * g.cell_w;
        let mut y = g.top + row * g.cell_h - content.scroll;
        if k < shown.len() && (dragged_item.is_none() || Some(k) != from_idx) {
            let it = &shelf[shown[k]];
            let at = slide_to(content, &it.path, (x, y + content.scroll), follow, &mut moving);
            x = at.0;
            y = at.1 - content.scroll;
        }
        if y + g.cell_h < g.top || y > bottom {
            continue;
        }
        let cell = [x + 2.0, y + 2.0, x + g.cell_w - 2.0, y + g.cell_h - 2.0];
        let lit = dragged_item.is_none()
            && content.pointer.is_some_and(|at| {
                at.0 >= cell[0]
                    && at.0 < cell[2]
                    && at.1 >= cell[1]
                    && at.1 < cell[3]
                    && at.1 >= g.top
            });
        // Slightly inset hit cells leave narrow gutters between tiles (and
        // the side/bottom shelf padding) where a left drag starts a marquee
        // instead of grabbing a file.
        let hit = [
            x + 3.0,
            y.max(g.top),
            x + g.cell_w - 3.0,
            (y + g.cell_h).min(bottom),
        ];
        if k == shown.len() {
            // Desktop-app organizer keeps its trailing "add" tile.
            let cx = x + g.cell_w * 0.5;
            let iy = y + (g.cell_h - g.icon) * 0.5;
            let icon = [cx - g.icon * 0.5, iy, cx + g.icon * 0.5, iy + g.icon];
            let st = content.states.of(c, "shelf-add", lit, false);
            if state_moving(st, lit) {
                c.continue_();
            }
            c.add_tile(pal, icon[0], icon[1], icon[2], icon[3], g.icon * 0.24, st.hover, st.press);
            hits.push(WidgetHit::new(hit[0], hit[1], hit[2], hit[3], "shelf-add"));
            continue;
        }
        let it = &shelf[shown[k]];
        if dragged_item.is_some() && Some(k) == from_idx {
            // Lifted: it rides the pointer, its cell left as the gap.
            hits.push(WidgetHit::new(hit[0], hit[1], hit[2], hit[3], format!("shelf:{}", it.path)));
            continue;
        }
        let cell_id = format!("cell:{}", it.path);
        let cs = content.states.of(c, &cell_id, lit, false);
        if state_moving(cs, lit) {
            c.continue_();
        }
        let selected = content
            .selected
            .iter()
            .any(|s| shelf_path_equal(s, &it.path));
        if g.list {
            let row_r = [x + 1.0, y + 1.0, x + g.cell_w - 1.0, y + g.cell_h - 1.0];
            if cs.hover > 0.005 {
                c.fill(row_r[0], row_r[1], row_r[2], row_r[3], 8.0, canvas::alpha(pal.face, cs.hover));
            }
            if selected {
                c.fill(row_r[0], row_r[1], row_r[2], row_r[3], 8.0, canvas::alpha(pal.accent, 0.20));
            }
            let cy = y + g.cell_h * 0.5;
            let icon = [x + 7.0, cy - g.icon * 0.5, x + 7.0 + g.icon, cy + g.icon * 0.5];
            paint_shelf_icon(c, pal, it, icon);
            let info = if it.kind == ShelfKind::Folder {
                tr(world.english, "Folder", "文件夹").to_string()
            } else if it.size > 0 {
                format_size(it.size)
            } else {
                String::new()
            };
            let info_w = if info.is_empty() { 0.0 } else { 62.0 };
            let nx0 = icon[2] + 8.0;
            let nx1 = (x + g.cell_w - 9.0 - info_w).max(nx0 + 16.0);
            let renaming = content.editing
                && !content.rename_path.is_empty()
                && shelf_path_equal(&content.rename_path, &it.path);
            if renaming {
                paint_rename_box(
                    c,
                    pal,
                    content,
                    [nx0, y + 4.0, x + g.cell_w - 8.0, y + g.cell_h - 4.0],
                );
            } else {
                c.text(
                    &it.name,
                    nx0,
                    y + 2.0,
                    nx1,
                    y + g.cell_h - 2.0,
                    TYPE_BODY,
                    pal.text,
                    Weight::Normal,
                    0,
                    false,
                );
            }
            if !info.is_empty() {
                c.text(
                    &info,
                    x + g.cell_w - 9.0 - info_w,
                    y + 2.0,
                    x + g.cell_w - 9.0,
                    y + g.cell_h - 2.0,
                    TYPE_CAPTION,
                    pal.sub,
                    Weight::Normal,
                    2,
                    false,
                );
            }
        } else {
            if cs.hover > 0.005 {
                c.fill(cell[0], cell[1], cell[2], cell[3], RADIUS_M, canvas::alpha(pal.face, cs.hover));
            }
            if selected {
                c.fill(cell[0], cell[1], cell[2], cell[3], RADIUS_M, canvas::alpha(pal.accent, 0.20));
            }
            let cx = x + g.cell_w * 0.5;
            let iy = y
                + (g.cell_h - g.icon - if g.names { g.name_h + 2.0 } else { 0.0 }) * 0.5;
            let icon = [cx - g.icon * 0.5, iy, cx + g.icon * 0.5, iy + g.icon];
            paint_shelf_icon(c, pal, it, icon);
            let renaming = content.editing
                && !content.rename_path.is_empty()
                && shelf_path_equal(&content.rename_path, &it.path);
            if renaming {
                let ny = icon[3] + 1.0;
                let nh = g.name_h.max(20.0);
                paint_rename_box(
                    c,
                    pal,
                    content,
                    [x + 3.0, ny, x + g.cell_w - 3.0, ny + nh],
                );
            } else if g.names {
                c.text(
                    &it.name,
                    x + 3.0,
                    icon[3] + 2.0,
                    x + g.cell_w - 3.0,
                    icon[3] + 2.0 + g.name_h,
                    TYPE_CAPTION,
                    pal.text,
                    Weight::Normal,
                    1,
                    g.name_lines > 1,
                );
            } else if lit {
                tip = Some((it.name.clone(), cell));
            }
        }
        hits.push(WidgetHit::new(hit[0], hit[1], hit[2], hit[3], format!("shelf:{}", it.path)));
    }
    if let Some(m) = content.marquee {
        let x0 = m[0].clamp(0.0, fw);
        let y0 = m[1].clamp(g.top, bottom);
        let x1 = m[2].clamp(0.0, fw);
        let y1 = m[3].clamp(g.top, bottom);
        if x1 - x0 > 0.5 && y1 - y0 > 0.5 {
            c.fill(x0, y0, x1, y1, 3.0, canvas::alpha(pal.accent, 0.16));
            c.stroke(x0, y0, x1, y1, 3.0, canvas::alpha(pal.accent, 0.85), 1.2);
        }
    }
    c.unclip();
    keep_sliding(c, content, moving);
    if let (Some(it), Some(at)) = (dragged_item, content.drag_at) {
        paint_lifted_shelf_icon(c, pal, &g, it, at);
    }
    let dh = content.states.hover(c, "drop", content.drop_hover);
    if state_moving(State::new(dh, 0.0), content.drop_hover) {
        c.continue_();
    }
    if dh > 0.005 {
        c.drop_target(pal, 2.0, 2.0, fw - 2.0, fh - 2.0, RADIUS - 2.0, dh);
    }
    if let Some((name, cell)) = tip {
        paint_name_tip(c, pal, &name, cell, fw);
    }
}

// --- Music ---

const MUSIC_ART_SMALL: f32 = 48.0;
const MUSIC_ART: f32 = 56.0;
const MUSIC_BARS_W: f32 = 20.0;
const MUSIC_BARS_H: f32 = 16.0;
/// The five visualiser bars' envelope weights (DESIGN_EN.md, Visualiser Bars).
const MUSIC_BAR_WEIGHTS: [f32; 5] = [0.58, 0.86, 1.0, 0.80, 0.52];
const MUSIC_SMALL_CONTROL_R: f32 = 14.0;
const MUSIC_SMALL_STEP: f32 = 44.0;
const MUSIC_PLAY_R: f32 = 20.0;
const MUSIC_PITCH: f32 = 56.0;

#[derive(Clone, Copy)]
struct NowPlayingLayout {
    pad: f32,
    w: f32,
    h: f32,
    art: [f32; 4],
    bars_right: f32,
    bars_w: f32,
    bars_y: f32,
    track_y: f32,
    body: f32,
    caption: f32,
    play_r: f32,
    pitch: f32,
}

impl NowPlayingLayout {
    fn control(&self, dir: f32) -> (f32, f32) {
        (self.w * 0.5 + dir * self.pitch, self.h - self.pad - self.play_r)
    }
}

/// The now-playing card's rows in the medium cell (336 × 160 at pad 16):
/// art on the left with the titles to its right and the bars top-right, the
/// scrubber row below the art, and the transport along the bottom.
fn now_playing_layout(w: f32, h: f32, pad: f32) -> NowPlayingLayout {
    NowPlayingLayout {
        pad,
        w,
        h,
        art: [pad, pad, pad + MUSIC_ART, pad + MUSIC_ART],
        bars_right: w - pad,
        bars_w: MUSIC_BARS_W,
        bars_y: pad + MUSIC_BARS_H * 0.5 + 2.0,
        track_y: h - pad - 2.0 * MUSIC_PLAY_R - 16.0,
        body: TYPE_BODY,
        caption: TYPE_CAPTION,
        play_r: MUSIC_PLAY_R,
        pitch: MUSIC_PITCH,
    }
}

fn paint_art(c: &mut Canvas, world: &WidgetWorld, pal: &Pal, r: [f32; 4]) {
    if let Some(art) = &world.media_art {
        if art.width() > 0 && art.height() > 0 {
            c.image(art, r[0], r[1], r[2], r[3], 1.0);
            return;
        }
    }
    c.icon_placeholder(pal, r[0], r[1], r[2], r[3], Some(UiIcon::Music), "");
}

fn paint_now_playing_title(c: &mut Canvas, l: &NowPlayingLayout, title: &str, artist: &str, right: f32, pal: &Pal) {
    let x0 = l.art[2] + 12.0;
    let top = l.pad;
    c.text(
        title,
        x0,
        top,
        right,
        top + TYPE_BODY_LINE,
        l.body,
        pal.text,
        Weight::SemiBold,
        0,
        false,
    );
    c.text(
        artist,
        x0,
        top + TYPE_BODY_LINE,
        right,
        top + 2.0 * TYPE_BODY_LINE,
        l.body,
        pal.sub,
        Weight::Normal,
        0,
        false,
    );
}

/// The five bars, width `l.bars_w` with bar width and gap equal to width / 9,
/// centred vertically on `bars_y`.
fn paint_now_playing_bars(c: &mut Canvas, l: &NowPlayingLayout, bars_y: f32, bars: &[f32; 5], color: Rgba) {
    let step = l.bars_w / 9.0;
    let top = bars_y - MUSIC_BARS_H * 0.5;
    let bottom = top + MUSIC_BARS_H;
    let x0 = l.bars_right - l.bars_w;
    for (i, &v) in bars.iter().enumerate() {
        let weight = MUSIC_BAR_WEIGHTS[i];
        // Resting at 22% height, the audio level rising towards the envelope.
        let frac = (0.22 + 0.78 * v.clamp(0.0, 1.0) * weight).clamp(0.22, 1.0);
        let h = (MUSIC_BARS_H * frac).max(step);
        let x = x0 + i as f32 * step * 2.0;
        c.fill(x, bottom - h, x + step, bottom, step * 0.5, color);
    }
}

/// The card's scrubber: a 4-tall track (6 while hovered), the played part in
/// `fill`.
#[allow(clippy::too_many_arguments)]
fn paint_scrubber(
    c: &mut Canvas,
    pal: &Pal,
    left: f32,
    right: f32,
    cy: f32,
    value: f32,
    seekable: bool,
    fill: Rgba,
    hover: f32,
) {
    let hot = if seekable { hover } else { 0.0 };
    let h = 4.0 + (6.0 - 4.0) * hot;
    let top = cy - h * 0.5;
    let bottom = cy + h * 0.5;
    c.fill(left, top, right, bottom, h * 0.5, pal.track);
    if seekable {
        let x = left + (right - left) * value.clamp(0.0, 1.0);
        c.fill(left, top, x, bottom, h * 0.5, fill);
        if hot > 0.01 {
            let r = 6.0 * hot;
            c.circle(x, cy, r, fill);
        }
    }
}

/// A transport control: the mark alone in its circle, dimmed while the player
/// cannot take it. `dir`: -1 previous, 0 play/pause, 1 next.
#[allow(clippy::too_many_arguments)]
fn paint_media_control(
    c: &mut Canvas,
    content: &mut WidgetContent,
    pal: &Pal,
    at: (f32, f32),
    r: f32,
    dir: i32,
    playing: bool,
    enabled: bool,
    id: &str,
    hits: &mut Vec<WidgetHit>,
) {
    let hit_rect = [at.0 - r - 4.0, at.1 - r - 4.0, at.0 + r + 4.0, at.1 + r + 4.0];
    let hovered = enabled
        && content.pointer.is_some_and(|p| {
            p.0 >= hit_rect[0] && p.0 < hit_rect[2] && p.1 >= hit_rect[1] && p.1 < hit_rect[3]
        });
    let st = content.states.of(c, id, hovered, false);
    if state_moving(st, hovered) {
        c.continue_();
    }
    if st.hover > 0.004 || st.press > 0.004 {
        c.circle(at.0, at.1, r, pal.sub.with_a(0.12 * st.hover + 0.16 * st.press));
    }
    let icon = if dir < 0 {
        UiIcon::SkipBack
    } else if dir > 0 {
        UiIcon::SkipForward
    } else if playing {
        UiIcon::Pause
    } else {
        UiIcon::Play
    };
    let color = if enabled { pal.text } else { pal.faint };
    let box_side = if r >= 18.0 { 20.0 } else { 16.0 };
    let g = box_side * 0.5 * (1.0 - 0.08 * st.press);
    c.icon(icon, at.0 - g, at.1 - g, at.0 + g, at.1 + g, color);
    if enabled {
        hits.push(WidgetHit::new(hit_rect[0], hit_rect[1], hit_rect[2], hit_rect[3], id));
    }
}

fn music_clock(seconds: f32) -> String {
    let s = seconds.max(0.0) as i64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_small_music(
    c: &mut Canvas,
    content: &mut WidgetContent,
    world: &WidgetWorld,
    pal: &Pal,
    fw: f32,
    fh: f32,
    title: &str,
    artist: &str,
    m: Option<&crate::widgets::MediaInfo>,
    playing: bool,
    hits: &mut Vec<WidgetHit>,
) {
    // The small widget: the art in its corner with the bars opposite, the
    // track and the artist under it, and the three controls along the bottom.
    let art = [PAD, PAD, PAD + MUSIC_ART_SMALL, PAD + MUSIC_ART_SMALL];
    paint_art(c, world, pal, art);
    hits.push(WidgetHit::new(art[0], art[1], art[2], art[3], "music:app"));
    let mut bars = now_playing_layout(fw, fh, PAD);
    bars.bars_right = fw - PAD;
    let beat = world.media_tint.unwrap_or(pal.text);
    paint_now_playing_bars(c, &bars, PAD + MUSIC_ART_SMALL * 0.5, &world.media_bars, beat);
    let text_top = PAD + MUSIC_ART_SMALL + 8.0;
    c.text(
        title,
        PAD,
        text_top,
        fw - PAD,
        text_top + 19.0,
        TYPE_BODY,
        pal.text,
        Weight::SemiBold,
        0,
        false,
    );
    c.text(
        artist,
        PAD,
        text_top + 19.0,
        fw - PAD,
        text_top + 38.0,
        TYPE_BODY,
        pal.sub,
        Weight::Normal,
        0,
        false,
    );
    let cy = fh - PAD - MUSIC_SMALL_CONTROL_R;
    let can_prev = matches!(m, Some(m) if m.can_prev);
    let can_play = matches!(m, Some(m) if m.can_play);
    let can_next = matches!(m, Some(m) if m.can_next);
    paint_media_control(
        c,
        content,
        pal,
        (fw * 0.5 - MUSIC_SMALL_STEP, cy),
        MUSIC_SMALL_CONTROL_R,
        -1,
        playing,
        can_prev,
        "music:prev",
        hits,
    );
    paint_media_control(
        c,
        content,
        pal,
        (fw * 0.5, cy),
        MUSIC_SMALL_CONTROL_R,
        0,
        playing,
        can_play,
        "music:play",
        hits,
    );
    paint_media_control(
        c,
        content,
        pal,
        (fw * 0.5 + MUSIC_SMALL_STEP, cy),
        MUSIC_SMALL_CONTROL_R,
        1,
        playing,
        can_next,
        "music:next",
        hits,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn paint_music(
    c: &mut Canvas,
    size: WidgetSize,
    content: &mut WidgetContent,
    world: &WidgetWorld,
    pal: &Pal,
    fw: f32,
    fh: f32,
    hits: &mut Vec<WidgetHit>,
) {
    let m = world.media.as_ref().filter(|m| m.active);
    let playing = matches!(m, Some(m) if m.playing);
    let title = match m {
        Some(m) if !m.title.is_empty() => m.title.clone(),
        _ => tr(world.english, "Not playing", "未在播放").to_string(),
    };
    let artist = match m {
        Some(m) if !m.artist.is_empty() => m.artist.clone(),
        Some(m) => m.app_name.clone(),
        None => String::new(),
    };
    if size == WidgetSize::Small {
        paint_small_music(
            c, content, world, pal, fw, fh, &title, &artist, m, playing, hits,
        );
        return;
    }
    let l = now_playing_layout(fw, fh, PAD);
    paint_art(c, world, pal, l.art);
    hits.push(WidgetHit::new(l.art[0], l.art[1], l.art[2], l.art[3], "music:app"));
    let right = l.bars_right - l.bars_w - 10.0;
    paint_now_playing_title(c, &l, &title, &artist, right, pal);
    let beat = world.media_tint.unwrap_or(pal.text);
    paint_now_playing_bars(c, &l, l.bars_y, &world.media_bars, beat);
    if let Some(m) = m {
        if m.duration > 0.0 {
            let pos = m.position.clamp(0.0, m.duration);
            let done = music_clock(pos);
            let left = format!("-{}", music_clock(m.duration - pos));
            let time_w = 40.0f32
                .max(c.text_width(&done, l.caption, Weight::Normal))
                .max(c.text_width(&left, l.caption, Weight::Normal))
                + 2.0;
            let from = l.pad + time_w + 6.0;
            let to = l.w - l.pad - time_w - 6.0;
            c.text(
                &done,
                l.pad,
                l.track_y - 8.0,
                from - 6.0,
                l.track_y + 8.0,
                l.caption,
                pal.sub,
                Weight::Normal,
                0,
                false,
            );
            c.text(
                &left,
                to + 6.0,
                l.track_y - 8.0,
                l.w - l.pad,
                l.track_y + 8.0,
                l.caption,
                pal.sub,
                Weight::Normal,
                2,
                false,
            );
            let played = if m.duration > 0.0 { pos / m.duration } else { 0.0 };
            paint_scrubber(c, pal, from, to, l.track_y, played, true, pal.text, 0.0);
        } else {
            paint_scrubber(c, pal, l.pad, l.w - l.pad, l.track_y, 0.0, false, pal.text, 0.0);
        }
    } else {
        paint_scrubber(c, pal, l.pad, l.w - l.pad, l.track_y, 0.0, false, pal.text, 0.0);
    }
    let can_prev = matches!(m, Some(m) if m.can_prev);
    let can_play = matches!(m, Some(m) if m.can_play);
    let can_next = matches!(m, Some(m) if m.can_next);
    let (px, py) = l.control(-1.0);
    paint_media_control(c, content, pal, (px, py), l.play_r, -1, playing, can_prev, "music:prev", hits);
    let (px, py) = l.control(0.0);
    paint_media_control(c, content, pal, (px, py), l.play_r, 0, playing, can_play, "music:play", hits);
    let (px, py) = l.control(1.0);
    paint_media_control(c, content, pal, (px, py), l.play_r, 1, playing, can_next, "music:next", hits);
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use crate::gfx::text::TextSystem;
    use tiny_skia::Pixmap;

    fn item(name: &str, path: &str, pinned: bool, kind: ShelfKind) -> ShelfItem {
        ShelfItem {
            name: name.to_string(),
            path: path.to_string(),
            pinned,
            kind,
            modified: 0,
            size: 0,
            icon: None,
            thumbnail: false,
        }
    }

    fn sample_shelf() -> Vec<ShelfItem> {
        vec![
            item("a.docx", "C:\\a.docx", false, ShelfKind::Document),
            item("b.png", "C:\\b.png", false, ShelfKind::Picture),
            item("c.lnk", "C:\\c.lnk", false, ShelfKind::App),
            item("x", "shell:AppsFolder\\x", true, ShelfKind::App),
            item("p.docx", "C:\\p.docx", true, ShelfKind::Document),
            item("F", "C:\\F", false, ShelfKind::Folder),
            item("o", "C:\\o.xyz", false, ShelfKind::Other),
        ]
    }

    #[test]
    fn path_equal_ignores_case_and_slashes() {
        assert!(shelf_path_equal("C:\\Users\\A\\File.txt", "c:/users/a/file.txt"));
        assert!(shelf_path_equal("C:\\a", "C:/A"));
        assert!(!shelf_path_equal("C:\\a", "C:\\b"));
        assert!(!shelf_path_equal("C:\\a", "C:\\a\\b"));
        assert!(!shelf_path_equal("", ""));
        assert!(!shelf_path_equal("a", ""));
    }

    #[test]
    fn visible_items_filter_pins_hidden_and_order() {
        let shelf = sample_shelf();
        let c = WidgetContent::default();
        assert_eq!(shelf_visible_items(WidgetKind::DeskFiles, &c, &shelf), vec![0, 1, 5, 6]);
        assert_eq!(shelf_visible_items(WidgetKind::DeskApps, &c, &shelf), vec![2]);

        let mut doc = WidgetContent::default();
        doc.text = "doc".to_string();
        assert_eq!(shelf_visible_items(WidgetKind::DeskFiles, &doc, &shelf), vec![0]);
        doc.text = "pic".to_string();
        assert_eq!(shelf_visible_items(WidgetKind::DeskFiles, &doc, &shelf), vec![1]);
        doc.text = "folder".to_string();
        assert_eq!(shelf_visible_items(WidgetKind::DeskFiles, &doc, &shelf), vec![5]);
        doc.text = "other".to_string();
        assert_eq!(shelf_visible_items(WidgetKind::DeskFiles, &doc, &shelf), vec![6]);

        // A pin belongs to this box: app pins show in apps, filtered pins in files.
        let mut apps = WidgetContent::default();
        apps.pins = vec![ShelfPin {
            path: "shell:appsFolder\\X".to_string(),
            name: "x".to_string(),
        }];
        assert_eq!(shelf_visible_items(WidgetKind::DeskApps, &apps, &shelf), vec![2, 3]);

        let mut files = WidgetContent::default();
        files.text = "doc".to_string();
        files.pins = vec![ShelfPin {
            path: "c:/P.DOCX".to_string(),
            name: "p".to_string(),
        }];
        assert_eq!(shelf_visible_items(WidgetKind::DeskFiles, &files, &shelf), vec![0, 4]);
        files.text = "pic".to_string();
        assert_eq!(shelf_visible_items(WidgetKind::DeskFiles, &files, &shelf), vec![1]);

        let mut hidden = WidgetContent::default();
        hidden.hidden = vec!["c:/A.DOCX".to_string()];
        assert_eq!(shelf_visible_items(WidgetKind::DeskFiles, &hidden, &shelf), vec![1, 5, 6]);

        let mut ordered = WidgetContent::default();
        ordered.order = vec!["C:\\o.xyz".to_string(), "C:\\a.docx".to_string()];
        assert_eq!(shelf_visible_items(WidgetKind::DeskFiles, &ordered, &shelf), vec![6, 0, 1, 5]);
    }

    #[test]
    fn smooth_scroll_animates_and_bounces_at_edges() {
        let mut c = WidgetContent::default();
        let row = 40.0;
        shelf_scroll_by(&mut c, 1.0, row, 0.0);
        // Scrolling at the top overscrolls with rubber-band resistance, then
        // springs back to 0.
        assert!(c.scroll_target < 0.0);
        assert!(c.scroll_target >= -SHELF_OVERSCROLL_MAX - 0.01);
        let mut now = 1000.0;
        for _ in 0..120 {
            step_shelf_scroll(&mut c, now, 0.0);
            now += 16.0;
        }
        assert!(c.scroll.abs() < 0.2, "spring back to top: {}", c.scroll);

        // Continuous scrolling in range is animated (not snapped immediately).
        shelf_scroll_by(&mut c, -1.0, row, 300.0);
        assert!(c.scroll_target > 0.0);
        step_shelf_scroll(&mut c, now, 300.0);
        assert!(c.scroll > 0.0 && c.scroll < c.scroll_target);
        for _ in 0..120 {
            now += 16.0;
            step_shelf_scroll(&mut c, now, 300.0);
        }
        assert!((c.scroll - c.scroll_target).abs() < 0.2);

        // Overscroll at the bottom is bounded and settles at max.
        shelf_scroll_by(&mut c, -20.0, row, 300.0);
        assert!(c.scroll_target > 300.0 && c.scroll_target <= 300.0 + SHELF_OVERSCROLL_MAX + 0.01);
        for _ in 0..160 {
            now += 16.0;
            step_shelf_scroll(&mut c, now, 300.0);
        }
        assert!((c.scroll - 300.0).abs() < 0.2, "settled at bottom: {}", c.scroll);
    }

    #[test]
    fn folder_source_and_item_sorting() {
        let mut world = WidgetWorld::default();
        world.shelf = Some(vec![item("desktop.txt", "C:\\desktop.txt", false, ShelfKind::Document)]);
        world.shelf_folders.insert(
            "c:\\chosen".to_string(),
            vec![
                item("b.txt", "C:\\chosen\\b.txt", false, ShelfKind::Document),
                item("a.png", "C:\\chosen\\a.png", false, ShelfKind::Picture),
            ],
        );
        let mut content = WidgetContent::default();
        content.folder = "C:/Chosen/".to_string();
        let source = shelf_source(WidgetKind::DeskFiles, &content, &world).expect("folder source");
        assert_eq!(shelf_visible_items(WidgetKind::DeskFiles, &content, source), vec![1, 0]);
        content.sort_desc = true;
        assert_eq!(shelf_visible_items(WidgetKind::DeskFiles, &content, source), vec![0, 1]);
        content.folder.clear();
        let desktop = shelf_source(WidgetKind::DeskFiles, &content, &world).expect("desktop source");
        assert_eq!(desktop.len(), 1);
        assert_eq!(desktop[0].name, "desktop.txt");
    }

    #[test]
    fn add_paths_dedups_and_clears_filter() {
        let mut content = WidgetContent::default();
        content.hidden = vec!["C:\\a.txt".to_string()];
        let changed = shelf_add_paths(
            WidgetKind::DeskFiles,
            &mut content,
            &["C:\\a.txt".to_string(), "c:/A.TXT".to_string(), "C:\\b.txt".to_string()],
            8,
        );
        assert!(changed);
        assert!(content.hidden.is_empty());
        assert_eq!(content.pins.len(), 2);
        assert_eq!(content.pins[0].path, "C:\\a.txt");
        assert_eq!(content.pins[1].path, "C:\\b.txt");
        // Already pinned: nothing changes.
        assert!(!shelf_add_paths(
            WidgetKind::DeskFiles,
            &mut content,
            &["c:/a.txt".to_string()],
            8
        ));

        // The cap limits the pins, not the hidden removals.
        let mut capped = WidgetContent::default();
        assert!(shelf_add_paths(
            WidgetKind::DeskApps,
            &mut capped,
            &["a".to_string(), "b".to_string(), "a".to_string()],
            1
        ));
        assert_eq!(capped.pins.len(), 1);
        assert_eq!(capped.pins[0].path, "a");

        // A new file outside the files box's filter resets it.
        let mut filtered = WidgetContent::default();
        filtered.text = "pic".to_string();
        assert!(shelf_add_paths(
            WidgetKind::DeskFiles,
            &mut filtered,
            &["C:\\notes.txt".to_string()],
            8
        ));
        assert!(filtered.text.is_empty());

        let mut empty = WidgetContent::default();
        assert!(!shelf_add_paths(
            WidgetKind::DeskFiles,
            &mut empty,
            &[String::new()],
            8
        ));
    }

    #[test]
    fn grid_layout_and_scroll_helpers() {
        let content = WidgetContent::default();
        // Files medium: 3 columns, two 56-tall rows under the compact header.
        assert!((shelf_row_height(WidgetKind::DeskFiles, WidgetSize::Medium, &content) - 56.0).abs() < 0.01);
        assert!((shelf_row_height(WidgetKind::DeskFiles, WidgetSize::Large, &content) - 144.0).abs() < 0.01);
        assert!((shelf_row_height(WidgetKind::DeskApps, WidgetSize::Medium, &content) - 64.0).abs() < 0.01);
        assert!((shelf_row_height(WidgetKind::DeskApps, WidgetSize::Small, &content) - 128.0 / 3.0).abs() < 0.01);
        // Hiding names lets the apps box fit another row.
        let mut hidden_names = WidgetContent::default();
        hidden_names.hide_names = true;
        assert!(shelf_row_height(WidgetKind::DeskApps, WidgetSize::Large, &hidden_names) < 76.0);

        let shelf: Vec<ShelfItem> = (0..7)
            .map(|i| item(&format!("f{i}.txt"), &format!("C:\\f{i}.txt"), false, ShelfKind::Document))
            .collect();
        let mut world = WidgetWorld::default();
        world.shelf = Some(shelf);
        // 7 items = 3 rows, one more than visible -> one 56-tall row of scroll.
        assert!((shelf_scroll_max(WidgetKind::DeskFiles, WidgetSize::Medium, &content, &world) - 56.0).abs() < 0.01);
        world.shelf = Some(Vec::new());
        assert_eq!(shelf_scroll_max(WidgetKind::DeskFiles, WidgetSize::Medium, &content, &world), 0.0);

        // List view: Medium fits three 36-tall rows, Large six 44-tall rows.
        let mut list = WidgetContent::default();
        list.view_list = true;
        assert!((shelf_row_height(WidgetKind::DeskFiles, WidgetSize::Medium, &list) - 36.0).abs() < 0.01);
        assert!((shelf_row_height(WidgetKind::DeskFiles, WidgetSize::Large, &list) - 44.0).abs() < 0.01);
    }

    fn run_paint(w: f32, h: f32, f: impl FnOnce(&mut Canvas, &mut Vec<WidgetHit>)) -> (Pixmap, Vec<WidgetHit>) {
        let mut ts = TextSystem::new();
        let pix = Pixmap::new((w * 2.0) as u32, (h * 2.0) as u32).expect("pixmap");
        let mut c = Canvas::new(pix, &mut ts, 2.0);
        c.now_ms = 1000.0;
        let mut hits = Vec::new();
        f(&mut c, &mut hits);
        (c.finish(), hits)
    }

    fn opaque_pixels(pix: &Pixmap) -> usize {
        pix.data().iter().skip(3).step_by(4).filter(|&&a| a > 0).count()
    }

    #[test]
    fn music_small_and_medium_paint_with_media() {
        let mut world = WidgetWorld::default();
        world.media = Some(crate::widgets::MediaInfo {
            active: true,
            title: "Test Track".to_string(),
            artist: "Test Artist".to_string(),
            app_name: "Player".to_string(),
            playing: true,
            position: 65.0,
            duration: 200.0,
            can_prev: true,
            can_play: true,
            can_next: true,
        });
        world.media_bars = [0.2, 0.6, 0.9, 0.5, 0.3];
        let pal = Pal::for_ink(1.0);

        for size in [WidgetSize::Small, WidgetSize::Medium] {
            let mut content = WidgetContent::default();
            content.pointer = Some((80.0, 130.0));
            let (w, h) = (size.width(), size.height());
            let (pix, hits) = run_paint(w, h, |c, hits| {
                paint_music(c, size, &mut content, &world, &pal, w, h, hits);
            });
            assert!(opaque_pixels(&pix) > 500, "{size:?} music painted nothing");
            let ids: Vec<&str> = hits.iter().map(|h| h.id.as_str()).collect();
            assert!(ids.contains(&"music:app"), "{size:?} ids: {ids:?}");
            assert!(ids.contains(&"music:play"), "{size:?} ids: {ids:?}");
            assert!(ids.contains(&"music:prev"), "{size:?} ids: {ids:?}");
            assert!(ids.contains(&"music:next"), "{size:?} ids: {ids:?}");
        }
    }

    #[test]
    fn music_paints_when_idle() {
        let world = WidgetWorld::default();
        let pal = Pal::for_ink(0.0);
        for size in [WidgetSize::Small, WidgetSize::Medium] {
            let mut content = WidgetContent::default();
            let (w, h) = (size.width(), size.height());
            let (pix, hits) = run_paint(w, h, |c, hits| {
                paint_music(c, size, &mut content, &world, &pal, w, h, hits);
            });
            assert!(opaque_pixels(&pix) > 200, "{size:?} idle music painted nothing");
            // Idle: only the art region is clickable, the transport is disabled.
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].id, "music:app");
        }
    }

    #[test]
    fn shelf_paints_medium_and_large() {
        let mut world = WidgetWorld::default();
        let mut shelf = sample_shelf();
        // One item with a real icon (premultiplied pixmap) exercises c.image.
        let mut icon = Pixmap::new(16, 16).expect("icon");
        icon.fill(tiny_skia::Color::from_rgba8(255, 160, 0, 255));
        shelf[0].icon = Some(std::sync::Arc::new(icon));
        world.shelf = Some(shelf);
        let pal = Pal::for_ink(1.0);

        for kind in [WidgetKind::DeskFiles, WidgetKind::DeskApps] {
            for size in [WidgetSize::Medium, WidgetSize::Large] {
                let mut content = WidgetContent::default();
                content.pointer = Some((60.0, 80.0));
                let (w, h) = (size.width(), size.height());
                let (pix, hits) = run_paint(w, h, |c, hits| {
                    paint_shelf(c, kind, size, &mut content, &world, &pal, w, h, hits);
                });
                assert!(opaque_pixels(&pix) > 500, "{kind:?} {size:?} painted nothing");
                let ids: Vec<&str> = hits.iter().map(|h| h.id.as_str()).collect();
                assert!(ids.contains(&"shelf-add"), "{kind:?} {size:?} ids: {ids:?}");
                assert!(
                    ids.iter().any(|id| id.starts_with("shelf:")),
                    "{kind:?} {size:?} has no item hits: {ids:?}"
                );
                if kind == WidgetKind::DeskFiles {
                    assert!(ids.contains(&"shelf-menu"), "{size:?} has no header menu: {ids:?}");
                    assert!(ids.contains(&"shelf-choose"), "{size:?} has no folder button: {ids:?}");
                }
            }
        }
    }

    #[test]
    fn shelf_paints_apps_small_and_empty_state() {
        let pal = Pal::for_ink(1.0);
        // Apps Small: 3 × 3 grid of icons without labels.
        let mut world = WidgetWorld::default();
        world.shelf = Some(sample_shelf());
        let mut content = WidgetContent::default();
        let (w, h) = (WidgetSize::Small.width(), WidgetSize::Small.height());
        let (pix, hits) = run_paint(w, h, |c, hits| {
            paint_shelf(c, WidgetKind::DeskApps, WidgetSize::Small, &mut content, &world, &pal, w, h, hits);
        });
        assert!(opaque_pixels(&pix) > 500);
        assert!(hits.iter().any(|h| h.id == "shelf:C:\\c.lnk"));
        assert!(hits.iter().any(|h| h.id == "shelf-add"));

        // Empty shelf (Some(vec![])) and unread shelf (None) show the empty state
        // without any item hit.
        for shelf in [Some(Vec::new()), None] {
            let mut world = WidgetWorld::default();
            world.shelf = shelf;
            let mut content = WidgetContent::default();
            let (pix, hits) = run_paint(w, h, |c, hits| {
                paint_shelf(c, WidgetKind::DeskFiles, WidgetSize::Small, &mut content, &world, &pal, w, h, hits);
            });
            assert!(opaque_pixels(&pix) > 100);
            assert!(hits.iter().all(|h| !h.id.starts_with("shelf:")));
        }
    }

    #[test]
    fn music_clock_formats_minutes_and_hours() {
        assert_eq!(music_clock(-1.0), "0:00");
        assert_eq!(music_clock(0.0), "0:00");
        assert_eq!(music_clock(65.9), "1:05");
        assert_eq!(music_clock(3600.0), "1:00:00");
        assert_eq!(music_clock(3723.4), "1:02:03");
    }
}
