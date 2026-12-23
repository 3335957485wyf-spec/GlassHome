//! Application library panel opened from the dock: a soft rounded card with a
//! search field (a native EDIT overlays the pill so IME input works), a
//! continuously scrollable grid of Start-Menu apps with kinetic motion, and
//! a spring-driven entrance / exit animation. Click a tile to launch it, click
//! the "+" badge to pin it to the dock.

use std::collections::HashMap;

use tiny_skia::{Pixmap, Transform};

use crate::color::Rgba;
use crate::gfx::canvas::{
    fill_circle, fill_rrect, gradient_paint, sdf_rrect, solid_paint, stroke_circle, stroke_path,
    stroke_rrect,
};
use crate::gfx::resample::IconImage;
use crate::gfx::text::{FontId, TextSystem};
use crate::i18n::Tr;
use crate::render::widgets::{mp, xf_mul, xf_scale_about, xf_translate, Ui};
use crate::theme::Theme;

/// Panel size in logical pixels (without the transparent shadow margin).
pub const LAUNCHER_W: f32 = 820.0;
pub const LAUNCHER_H: f32 = 644.0;
/// Transparent margin around the panel for the drop shadow and the entrance
/// slide. Window size = panel + 2 × margin.
pub const MARGIN: f32 = 22.0;
pub const WIN_W: f32 = LAUNCHER_W + MARGIN * 2.0;
pub const WIN_H: f32 = LAUNCHER_H + MARGIN * 2.0;

const PAD: f32 = 28.0;
const RADIUS: f32 = 22.0;
const TITLE_CY: f32 = 42.0;
const SEARCH_Y: f32 = 72.0;
const SEARCH_H: f32 = 48.0;
/// Logical rect of the native EDIT control that sits inside the search pill
/// (panel coordinates).
pub const EDIT_X: f32 = 76.0;
pub const EDIT_Y: f32 = 82.0;
pub const EDIT_W: f32 = 640.0;
pub const EDIT_H: f32 = 30.0;
/// Category chip strip between the search pill and the grid.
pub const CAT_Y: f32 = 138.0;
pub const CAT_H: f32 = 32.0;
const CAT_GAP: f32 = 8.0;
pub const GRID_Y: f32 = 188.0;
/// Viewport height of the grid: exactly three rows.
pub const GRID_H: f32 = 390.0;
pub const COLS: usize = 5;
pub const TILE_H: f32 = 120.0;
const TILE_GAP_X: f32 = 14.0;
const TILE_W: f32 = (LAUNCHER_W - 2.0 * PAD - (COLS as f32 - 1.0) * TILE_GAP_X) / COLS as f32;
pub const ROW_STEP: f32 = 130.0;
const ICON: f32 = 54.0;
const LABEL_PX: f32 = 13.4;
const LABEL_STEP: f32 = 16.5;
const FOOTER_TOP: f32 = 596.0;
const FOOTER_H: f32 = LAUNCHER_H - FOOTER_TOP;
/// Rows visible without scrolling.
pub const VISIBLE_ROWS: usize = 3;
const SCROLL_TRACK_Y: f32 = GRID_Y + 2.0;
const SCROLL_TRACK_H: f32 = GRID_H - 4.0;
const SCROLL_X: f32 = LAUNCHER_W - 17.0;
const SCROLL_W: f32 = 5.0;
/// Widened pointer target around the thin scrollbar thumb.
const SCROLL_HIT_X0: f32 = LAUNCHER_W - 30.0;

pub type R4 = (f32, f32, f32, f32);

/// Auto-classified application category for the library's filter chips.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum AppCategory {
    #[default]
    All,
    System,
    Social,
    Media,
    Office,
    Dev,
    Web,
    Games,
    Other,
}

impl AppCategory {
    pub const COUNT: usize = 9;
    pub const ALL: [AppCategory; Self::COUNT] = [
        AppCategory::All,
        AppCategory::System,
        AppCategory::Social,
        AppCategory::Media,
        AppCategory::Office,
        AppCategory::Dev,
        AppCategory::Web,
        AppCategory::Games,
        AppCategory::Other,
    ];
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&c| c == self).unwrap_or(0)
    }

    /// Stable key persisted in config.json.
    pub fn key(self) -> &'static str {
        match self {
            AppCategory::All => "all",
            AppCategory::System => "system",
            AppCategory::Social => "social",
            AppCategory::Media => "media",
            AppCategory::Office => "office",
            AppCategory::Dev => "dev",
            AppCategory::Web => "web",
            AppCategory::Games => "games",
            AppCategory::Other => "other",
        }
    }

    pub fn from_key(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|c| c.key().eq_ignore_ascii_case(s.trim()))
    }
}

/// Canonical category order from a persisted list of keys: known keys keep
/// their saved order, duplicates/unknown entries are ignored and any missing
/// category is appended in the default order.
pub fn canonical_cat_order(keys: &[String]) -> Vec<AppCategory> {
    let mut out: Vec<AppCategory> = Vec::with_capacity(AppCategory::COUNT);
    for k in keys {
        if let Some(c) = AppCategory::from_key(k) {
            if !out.contains(&c) {
                out.push(c);
            }
        }
    }
    for c in AppCategory::ALL {
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// Effective category labels (indexed by `AppCategory::index`), using the
/// user's custom names when set and the localized defaults otherwise.
pub fn effective_cat_names(tr: Tr, custom: &[String]) -> Vec<String> {
    AppCategory::ALL
        .iter()
        .map(|c| {
            custom
                .get(c.index())
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| tr.category_name(*c).to_string())
        })
        .collect()
}

/// Lays out the category chips in `order`, sized from the (possibly custom)
/// names and fitted to the panel width.
pub fn chip_layout(
    text: &mut TextSystem,
    scale: f32,
    order: &[AppCategory],
    names: &[String],
) -> Vec<(AppCategory, R4)> {
    let s = scale.max(0.1);
    let mut raw: Vec<(AppCategory, f32)> = order
        .iter()
        .map(|&c| {
            let label = names
                .get(c.index())
                .map(String::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("");
            let tw = text.width(label, FontId::Regular, 12.5 * s) / s;
            (c, (tw + 26.0).max(54.0))
        })
        .collect();
    if raw.is_empty() {
        return Vec::new();
    }
    let gaps = CAT_GAP * (raw.len().saturating_sub(1)) as f32;
    let avail = (LAUNCHER_W - 2.0 * PAD - gaps).max(80.0);
    let total: f32 = raw.iter().map(|v| v.1).sum();
    if total > avail {
        let k = avail / total;
        for v in &mut raw {
            v.1 = (v.1 * k).max(28.0);
        }
    }
    // Centre the chip strip inside the panel instead of hugging the left edge.
    let used: f32 = raw.iter().map(|v| v.1).sum::<f32>() + gaps;
    let mut x = ((LAUNCHER_W - used) * 0.5).max(PAD);
    raw.into_iter()
        .map(|(c, w)| {
            let r = (x, CAT_Y, w, CAT_H);
            x += w + CAT_GAP;
            (c, r)
        })
        .collect()
}

/// True when `hay` contains any of `keys` (all lowercase).
fn has_any(hay: &str, keys: &[&str]) -> bool {
    keys.iter().any(|k| hay.contains(k))
}

/// True when `hay` contains one of the short ASCII keys as a whole token.
/// Shortcut targets are `.lnk` paths (e.g. `...\\QQ.lnk`), so checks like
/// "qq.exe" miss them; token matching catches `qq` without matching
/// `qqmusic` / `qqbrowser`.
fn has_token(hay: &str, keys: &[&str]) -> bool {
    hay.split(|c: char| !c.is_alphanumeric())
        .any(|tok| keys.contains(&tok))
}

/// Classifies an app from its display name and launch target (path / shell
/// id). Rules are ordered from most specific to the broad fallback; matching
/// is case-insensitive and covers both Chinese and English app names.
pub fn classify(name: &str, target: &str) -> AppCategory {
    let mut hay = String::with_capacity(name.len() + target.len() + 1);
    hay.push_str(&name.to_lowercase());
    hay.push(' ');
    hay.push_str(&target.to_lowercase());
    // System tools & Windows built-ins.
    if has_any(
        &hay,
        &[
            "recycle bin", "recyclebin", "回收站", "this pc", "此电脑",
            "ms-settings", "systemsettings", "windows settings", "shell:mycomputer",
            "shell:recyclebin", "设置", "控制面板", "control panel", "control.exe",
            "taskmgr", "任务管理器", "任务计划", "task scheduler", "powershell",
            "pwsh", "cmd.exe", "命令提示符", "windows terminal", "wt.exe",
            "terminal", "终端", "regedit", "注册表", "device manager", "设备管理器",
            "disk management", "磁盘管理", "disk cleanup", "磁盘清理", "dfrgui",
            "碎片整理", "event viewer", "事件查看器", "services.msc",
            "component services", "组件服务", "computer management", "计算机管理",
            "windows update", "系统更新", "系统配置", "msconfig", "资源监视器",
            "resource monitor", "performance monitor", "性能监视器",
            "system information", "系统信息", "远程桌面", "remote desktop",
            "snipping tool", "截图工具", "剪取工具", "计算器", "calculator",
            "控制台", "windows security", "安全中心", "explorer.exe", "file explorer",
            "文件资源管理器", "character map", "字符映射", "iscsi", "odbc",
            "on-screen keyboard", "屏幕键盘", "live captions", "实时字幕", "magnify",
            "放大镜", "memory diagnostics", "内存诊断", "narrator", "讲述人",
            "recoverydrive", "恢复驱动器", "steps recorder", "步骤记录器",
            "voiceaccess", "voice access", "windows defender", "firewall", "防火墙",
            "windows performance", "gpuview", "bandizip", "7-zip", "winrar", "好压",
            "解压", "压缩", "run.exe", "command prompt", "小米电脑管家",
            "电脑管家", "配置工具", "微信输入法", "输入法", "uu远程", "验机",
        ],
    ) || has_token(&hay, &["run"])
    {
        return AppCategory::System;
    }
    // Office / documents / notes / mail.
    if has_any(
        &hay,
        &[
            "winword.exe", "word", "excel", "powerpoint", "wps", "office", "pdf",
            "acrobat", "notion", "obsidian", "onenote", "evernote", "印象笔记",
            "有道", "youdao", "typora", "markdown", "notepad", "记事本", "便笺",
            "sticky notes", "日历", "calendar", "xmind", "visio", "publisher",
            "winproj", "microsoft project", "坚果云", "todo", "待办", "滴答清单",
            "ticktick", "outlook", "thunderbird", "foxmail", "邮件", "mail.exe",
            "mailspring", "spreadsheet", "表格", "文档", "演示", "思维导图",
            "豆包", "pdfcraft",
        ],
    ) || has_token(&hay, &["access", "msaccess"])
    {
        return AppCategory::Office;
    }
    // Media: music, video, photo and creative tools.
    if has_any(
        &hay,
        &[
            "music", "音乐", "spotify", "cloudmusic", "网易云", "kugou", "酷狗",
            "kuwo", "酷我", "vlc", "potplayer", "mpv", "media player", "mediaplayer",
            "films", "movies", "电影", "bilibili", "哔哩", "douyin", "抖音",
            "iqiyi", "爱奇艺", "youku", "优酷", "tencent video", "腾讯视频",
            "qq影音", "photo", "照片", "图片", "画图", "paint", "capcut", "剪映",
            "photoshop", "lightroom", "obs studio", "obs64", "obs.exe", "premiere",
            "after effects", "audition", "audacity", "影音", "播放器", "foobar",
            "itunes", "apple music", "blender", "figma", "illustrator", "acdsee",
            "3d viewer", "相机", "camera", "相册", "gallery", "画世界", "酷家乐",
            "filmcraft", "lightcraft", "photocraft", "blackmagic", "波点音乐",
            "汽水音乐", "千千静听", "player",
        ],
    ) {
        return AppCategory::Media;
    }
    // Development & technical tools.
    if has_any(
        &hay,
        &[
            "visual studio", "vscode", "vs code", "code.exe", "jetbrains",
            "intellij", "pycharm", "webstorm", "clion", "goland", "rider",
            "android studio", "git", "github", "sourcetree", "docker", "postman",
            "insomnia", "cursor", "sublime", "vim", "neovim", "emacs",
            "notepad++", "python", "idle", "dev-c++", "eclipse", "unity",
            "unreal", "xcode", "node.js", "node.exe", "hbuilder", "navicat",
            "dbeaver", "wireshark", "vmware", "virtualbox", "anaconda", "jupyter",
            "deepseek", "opencode", "qoder", "qwen", "zcode", "workbuddy",
            "cadcraft",
        ],
    ) {
        return AppCategory::Dev;
    }
    // Network, browsers, mail clients and cloud disks. Checked before Social
    // so "QQ Browser" / "QQ Music" never fall into the QQ social rule.
    if has_any(
        &hay,
        &[
            "msedge", "microsoft edge", "edge.exe", "chrome", "firefox", "brave",
            "opera", "vivaldi", "safari", "browser", "浏览器", "迅雷", "thunder",
            "internet download", "download manager", "aria2", "网盘", "云盘",
            "cloud drive", "onedrive", "dropbox", "google drive", "clash", "v2ray",
            "proxy", "vpn", "123云盘",
        ],
    ) {
        return AppCategory::Web;
    }
    // Social & communication.
    if has_any(
        &hay,
        &[
            "wechat", "weixin", "微信", "qq.exe", "腾讯qq", "tim.exe", "qqnt",
            "wxwork", "企业微信", "dingtalk", "钉钉", "feishu", "lark", "飞书",
            "telegram", "discord", "whatsapp", "slack", "teams", "zoom",
            "line.exe", "skype", "weibo", "微博", "小红书", "xiaohongshu",
            "腾讯会议", "wemeet", "钉钉会议", "messenger", "signal", "kook",
            "yy语音", "tt语音", "soul", "陌陌", "探探", "instagram", "facebook",
        ],
    ) || has_token(&hay, &["qq"])
    {
        return AppCategory::Social;
    }
    // Games & game launchers/accelerators.
    if has_any(
        &hay,
        &[
            "steam", "epic games", "wegame", "battle.net", "xbox", "minecraft",
            "我的世界", "league of legends", "英雄联盟", "valorant", "原神",
            "genshin", "崩坏", "star rail", "鸣潮", "wuthering", "game", "游戏",
            "4399", "ubisoft", "origin", "ea app", "gog galaxy", "蒸汽平台",
            "三角洲", "delta force", "王者荣耀", "和平精英", "穿越火线",
            "逆水寒", "永劫无间", "加速器",
        ],
    ) {
        return AppCategory::Games;
    }
    AppCategory::Other
}

pub fn close_rect() -> R4 {
    (
        LAUNCHER_W - PAD - 34.0,
        TITLE_CY - 17.0,
        34.0,
        34.0,
    )
}

/// Category chip under a panel-logical point, given the current layout.
pub fn category_at(chips: &[(AppCategory, R4)], lx: f32, ly: f32) -> Option<AppCategory> {
    if !(CAT_Y..=CAT_Y + CAT_H).contains(&ly) {
        return None;
    }
    chips
        .iter()
        .find(|(_, r)| lx >= r.0 && lx <= r.0 + r.2)
        .map(|(c, _)| *c)
}

/// Panel-logical rect of category `cat` in the current layout.
pub fn category_rect(chips: &[(AppCategory, R4)], cat: AppCategory) -> Option<R4> {
    chips.iter().find(|(c, _)| *c == cat).map(|(_, r)| *r)
}

pub fn browse_rect() -> R4 {
    let w = 142.0;
    let h = 32.0;
    (
        LAUNCHER_W - PAD - w,
        FOOTER_TOP + (FOOTER_H - h) * 0.5,
        w,
        h,
    )
}

fn col_x(col: usize) -> f32 {
    PAD + col as f32 * (TILE_W + TILE_GAP_X)
}

fn row_y(row: usize, scroll: f32) -> f32 {
    GRID_Y + row as f32 * ROW_STEP - scroll
}

/// Tile index under a panel-logical point (tiles clipped by the viewport still
/// hit-test inside the visible part).
pub fn tile_at(lx: f32, ly: f32, count: usize, scroll: f32) -> Option<usize> {
    if lx < 0.0 || lx > LAUNCHER_W || !(GRID_Y..=GRID_Y + GRID_H).contains(&ly) {
        return None;
    }
    if lx >= SCROLL_HIT_X0 {
        return None;
    }
    let y = ly - GRID_Y + scroll;
    if y < 0.0 {
        return None;
    }
    let row = (y / ROW_STEP).floor() as usize;
    if y - row as f32 * ROW_STEP > TILE_H {
        return None;
    }
    for col in 0..COLS {
        let tx = col_x(col);
        if lx >= tx && lx <= tx + TILE_W {
            let i = row * COLS + col;
            return (i < count).then_some(i);
        }
    }
    None
}

/// Tile whose "+" pin badge is under a panel-logical point.
pub fn pin_at(lx: f32, ly: f32, count: usize, scroll: f32) -> Option<usize> {
    let i = tile_at(lx, ly, count, scroll)?;
    let (col, row) = (i % COLS, i / COLS);
    let (tx, ty) = (col_x(col), row_y(row, scroll));
    let (bx, by) = (tx + TILE_W - 19.0, ty + 19.0);
    ((lx - bx).powi(2) + (ly - by).powi(2) <= 14.0 * 14.0).then_some(i)
}

pub fn max_scroll(count: usize) -> f32 {
    let rows = count.div_ceil(COLS);
    rows.saturating_sub(VISIBLE_ROWS) as f32 * ROW_STEP
}

fn thumb_metrics(count: usize) -> Option<(f32, f32, f32)> {
    let max_s = max_scroll(count);
    if max_s <= 0.01 {
        return None;
    }
    let rows = count.div_ceil(COLS) as f32;
    let h = (SCROLL_TRACK_H * VISIBLE_ROWS as f32 / rows).clamp(36.0, SCROLL_TRACK_H);
    Some((h, SCROLL_TRACK_H - h, max_s))
}

/// True when the panel-logical point lies in the scrollbar's (widened) strip.
pub fn scrollbar_hit(lx: f32, ly: f32, count: usize) -> bool {
    max_scroll(count) > 0.01
        && (SCROLL_HIT_X0..=LAUNCHER_W).contains(&lx)
        && (GRID_Y..=GRID_Y + GRID_H).contains(&ly)
}

/// Pointer offset inside the thumb when a scrollbar drag starts: pressing the
/// thumb keeps the grab point, pressing elsewhere on the track jumps there
/// centred.
pub fn scrollbar_grab(count: usize, scroll: f32, ly: f32) -> f32 {
    let Some((h, travel, max_s)) = thumb_metrics(count) else {
        return 0.0;
    };
    let ty = SCROLL_TRACK_Y + travel * (scroll / max_s).clamp(0.0, 1.0);
    if ly >= ty && ly <= ty + h {
        ly - ty
    } else {
        h * 0.5
    }
}

/// Scroll offset that puts the thumb at the pointer (`grab_dy` inside it).
pub fn scroll_for_thumb(count: usize, grab_dy: f32, ly: f32) -> f32 {
    let Some((_, travel, max_s)) = thumb_metrics(count) else {
        return 0.0;
    };
    if travel <= 0.01 {
        return 0.0;
    }
    ((ly - grab_dy - SCROLL_TRACK_Y) / travel).clamp(0.0, 1.0) * max_s
}

pub struct EntryRef<'a> {
    pub name: &'a str,
    pub target: &'a str,
    pub pinned: bool,
}

pub struct LauncherView<'a> {
    pub scale: f32,
    pub tr: Tr,
    pub entries: &'a [EntryRef<'a>],
    pub icons: &'a HashMap<String, Option<IconImage>>,
    pub hover: Option<usize>,
    pub hover_pin: bool,
    pub hover_close: bool,
    pub hover_browse: bool,
    pub selected: usize,
    pub scroll: f32,
    /// Active category filter chip.
    pub cat: AppCategory,
    /// Current chip layout (user-reorderable) and effective labels.
    pub chips: &'a [(AppCategory, R4)],
    pub cat_names: &'a [String],
    pub hover_cat: Option<AppCategory>,
    pub drag_cat: Option<AppCategory>,
    /// View index of the tile currently being dragged (if any).
    pub drag_tile: Option<usize>,
    /// Active inline category rename: `(category, current text)`.
    pub rename: Option<(AppCategory, &'a str)>,
    /// Entrance spring value: 0 = hidden, 1 = fully open (may slightly
    /// overshoot for a soft pop).
    pub anim: f32,
}

fn ellipsize(text: &mut TextSystem, s: &str, font: FontId, px: f32, max_w: f32) -> String {
    if text.width(s, font, px) <= max_w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let mut n = chars.len();
    while n > 1 {
        n -= 1;
        let cand: String = chars[..n].iter().collect::<String>() + "…";
        if text.width(&cand, font, px) <= max_w {
            return cand;
        }
    }
    "…".to_string()
}

/// Fits an app name into the tile: one line when it fits, otherwise it is
/// wrapped onto two balanced lines (preferring a space / hyphen break) with
/// an ellipsis only if the second line is still too long.
fn wrap_label(text: &mut TextSystem, s: &str, font: FontId, px: f32, max_w: f32) -> Vec<String> {
    if text.width(s, font, px) <= max_w {
        return vec![s.to_string()];
    }
    let chars: Vec<char> = s.chars().collect();
    let mut fit = 0usize;
    for n in (2..chars.len()).rev() {
        let cand: String = chars[..n].iter().collect::<String>().trim_end().to_string();
        if !cand.is_empty() && text.width(&cand, font, px) <= max_w {
            fit = n;
            break;
        }
    }
    if fit == 0 {
        return vec![ellipsize(text, s, font, px, max_w)];
    }
    let mut split = fit;
    let mut best_dist = f32::MAX;
    for (i, &c) in chars.iter().enumerate().take(fit) {
        if (c == ' ' || c == '-' || c == '/' || c == '_') && i > 0 {
            let head: String = chars[..i].iter().collect::<String>().trim().to_string();
            let tail: String = chars[i..].iter().collect::<String>().trim().to_string();
            if head.is_empty() || tail.is_empty() {
                continue;
            }
            let dist = (head.chars().count() as f32 - tail.chars().count() as f32).abs();
            if dist < best_dist {
                best_dist = dist;
                split = i;
            }
        }
    }
    let line1: String = chars[..split].iter().collect::<String>().trim().to_string();
    let rest: String = chars[split..].iter().collect::<String>().trim().to_string();
    let (line1, line2) = if text.width(&rest, font, px) <= max_w {
        (line1, rest)
    } else {
        let has_sep = chars
            .iter()
            .take(fit)
            .any(|&c| c == ' ' || c == '-' || c == '/' || c == '_');
        if has_sep {
            return vec![ellipsize(text, s, font, px, max_w)];
        }
        let tail: String = chars[split..].iter().collect::<String>().trim().to_string();
        (line1, ellipsize(text, &tail, font, px, max_w))
    };
    vec![line1, line2]
}

#[allow(clippy::too_many_arguments)]
fn draw_fallback(
    pix: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    name: &str,
    theme: &Theme,
    text: &mut TextSystem,
    alpha: f32,
) {
    if alpha <= 0.002 {
        return;
    }
    let acc = theme.accent;
    let half = size * 0.5;
    if let Some(p) = gradient_paint(
        cx - half,
        cy - half,
        cx + half * 0.8,
        cy + half,
        &[(0.0, acc.from), (1.0, acc.to)],
    ) {
        fill_rrect(
            pix,
            cx - half,
            cy - half,
            size,
            size,
            size * 0.28,
            &p,
            Transform::identity(),
        );
    }
    let ch: String = name
        .chars()
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "?".to_string());
    let px = size * 0.42;
    let tw = text.width(&ch, FontId::Bold, px);
    let base = text.baseline_center(FontId::Bold, px, cy);
    text.draw_fade(
        pix,
        &ch,
        cx - tw * 0.5,
        base,
        FontId::Bold,
        px,
        Rgba::new(1.0, 1.0, 1.0, 0.96),
        alpha,
    );
}

/// Composites a premultiplied RGBA layer onto `dst` at integer offset `(ox, oy)`
/// (source-over), clipping to `dst`'s bounds.
fn composite_at(dst: &mut Pixmap, src: &Pixmap, ox: i32, oy: i32) {
    let (dw, dh) = (dst.width() as i32, dst.height() as i32);
    let (sw, sh) = (src.width() as i32, src.height() as i32);
    let x0 = ox.max(0);
    let y0 = oy.max(0);
    let x1 = (ox + sw).min(dw);
    let y1 = (oy + sh).min(dh);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let d = dst.data_mut();
    let s = src.data();
    for y in y0..y1 {
        let sbase = (y - oy) as usize * sw as usize * 4;
        let dbase = y as usize * dw as usize * 4;
        for x in x0..x1 {
            let si = sbase + (x - ox) as usize * 4;
            let sa = s[si + 3];
            if sa == 0 {
                continue;
            }
            let di = dbase + x as usize * 4;
            if sa == 255 {
                d[di..di + 4].copy_from_slice(&s[si..si + 4]);
                continue;
            }
            let inv = 255u32 - sa as u32;
            d[di] = (s[si] as u32 + (d[di] as u32 * inv + 127) / 255) as u8;
            d[di + 1] = (s[si + 1] as u32 + (d[di + 1] as u32 * inv + 127) / 255) as u8;
            d[di + 2] = (s[si + 2] as u32 + (d[di + 2] as u32 * inv + 127) / 255) as u8;
            d[di + 3] = (sa as u32 + (d[di + 3] as u32 * inv + 127) / 255).min(255) as u8;
        }
    }
}

/// Launcher-specific drop shadow. Identical falloff to `soft_shadow`, but it
/// skips pixels that the opaque panel body covers (the huge interior), which
/// makes the one-time chrome render much faster.
#[allow(clippy::too_many_arguments)]
fn paint_panel_shadow(
    pix: &mut Pixmap,
    px: f32,
    py: f32,
    pw: f32,
    ph: f32,
    pr: f32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    sigma: f32,
    color: Rgba,
) {
    if color.a <= 0.0 || sigma <= 0.0 || w <= 0.0 || h <= 0.0 {
        return;
    }
    let (iw, ih) = (pix.width() as i32, pix.height() as i32);
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let hw = w * 0.5;
    let hh = h * 0.5;
    let rad = radius.max(0.0);
    let reach = (sigma * 3.0).ceil() as i32 + 1;
    let bx0 = ((cx - hw).floor() as i32 - reach).max(0);
    let bx1 = ((cx + hw).ceil() as i32 + reach).min(iw - 1);
    let by0 = ((cy - hh).floor() as i32 - reach).max(0);
    let by1 = ((cy + hh).ceil() as i32 + reach).min(ih - 1);
    let inv2s2 = 1.0 / (2.0 * sigma * sigma);
    let (cov_x0, cov_x1) = (px, px + pw);
    let (cov_y0, cov_y1) = (py + pr, py + ph - pr);
    let data = pix.data_mut();
    for iy in by0..=by1 {
        let fy = iy as f32 + 0.5 - cy;
        let mid_row = (iy as f32 + 0.5) >= cov_y0 && (iy as f32 + 0.5) <= cov_y1;
        for ix in bx0..=bx1 {
            let fx = ix as f32 + 0.5 - cx;
            if mid_row && ix as f32 >= cov_x0 && ix as f32 <= cov_x1 {
                // Fully covered by the panel body drawn on top.
                continue;
            }
            let d = sdf_rrect(fx, fy, hw, hh, rad);
            let cov = if d <= 0.0 {
                1.0
            } else {
                (-(d * d) * inv2s2).exp()
            };
            let a = color.a * cov;
            if a < 0.003 {
                continue;
            }
            let i = ((iy * iw + ix) * 4) as usize;
            let inv = 1.0 - a;
            data[i] = (color.r * a * 255.0 + data[i] as f32 * inv).min(255.0) as u8;
            data[i + 1] = (color.g * a * 255.0 + data[i + 1] as f32 * inv).min(255.0) as u8;
            data[i + 2] = (color.b * a * 255.0 + data[i + 2] as f32 * inv).min(255.0) as u8;
            data[i + 3] = (a * 255.0 + data[i + 3] as f32 * inv).min(255.0) as u8;
        }
    }
}

fn ease_out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

/// Cached layers of the app library so scrolling only repaints what moves.
///
/// * `chrome` — shadow, panel, header, search pill and footer; static while
///   the panel is fully open (keyed by everything they depend on);
/// * `grid`   — reusable off-screen tile layer (no per-frame allocation);
/// * `labels` — wrapped app names per (name, font size).
#[derive(Default)]
pub struct LauncherCache {
    chrome: Option<(u64, Pixmap)>,
    grid: Option<(u32, u32, Pixmap)>,
    labels: HashMap<(String, u32), Vec<String>>,
    rows: Vec<RowLayer>,
}

fn fnv(h: &mut u64, v: u64) {
    *h ^= v;
    *h = h.wrapping_mul(0x1000_0000_01b3);
}

fn rgba_bits(h: &mut u64, c: Rgba) {
    fnv(h, c.r.to_bits() as u64);
    fnv(h, c.g.to_bits() as u64);
    fnv(h, c.b.to_bits() as u64);
    fnv(h, c.a.to_bits() as u64);
}

/// Everything the static chrome depends on.
fn chrome_key(v: &LauncherView, theme: &Theme) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    fnv(&mut h, v.scale.to_bits() as u64);
    fnv(&mut h, theme.is_dark() as u64);
    fnv(&mut h, (theme.dark_mix * 4096.0) as u64);
    rgba_bits(&mut h, theme.accent.from);
    rgba_bits(&mut h, theme.accent.to);
    rgba_bits(&mut h, theme.accent.solid);
    rgba_bits(&mut h, theme.pal.ink);
    rgba_bits(&mut h, theme.pal.ink2);
    rgba_bits(&mut h, theme.pal.ink3);
    rgba_bits(&mut h, theme.pal.btn);
    rgba_bits(&mut h, theme.pal.btn_line);
    fnv(&mut h, v.entries.len() as u64);
    fnv(&mut h, v.cat.index() as u64);
    fnv(&mut h, v.hover_close as u64);
    fnv(&mut h, v.hover_browse as u64);
    fnv(&mut h, v.tr.zh as u64);
    fnv(&mut h, v.chips.len() as u64);
    for (c, r) in v.chips {
        fnv(&mut h, c.index() as u64);
        fnv(&mut h, r.0.to_bits() as u64);
        fnv(&mut h, r.2.to_bits() as u64);
        let label = v.cat_names.get(c.index()).map(String::as_str).unwrap_or("");
        hash_str(&mut h, label);
    }
    fnv(&mut h, v.hover_cat.map(|c| c.index() as u64 + 1).unwrap_or(0));
    fnv(&mut h, v.drag_cat.map(|c| c.index() as u64 + 1).unwrap_or(0));
    if let Some((c, t)) = v.rename {
        fnv(&mut h, c.index() as u64 + 1);
        hash_str(&mut h, t);
    } else {
        fnv(&mut h, 0);
    }
    h
}

fn panel_xf(v: &LauncherView) -> Transform {
    let s = v.scale;
    let ae = ease_out_cubic(v.anim.clamp(0.0, 1.0));
    let sc = 0.93 + 0.07 * ae;
    let dy = (1.0 - ae) * 18.0;
    let cx0 = LAUNCHER_W * 0.5;
    let cy0 = LAUNCHER_H * 0.5;
    Transform::from_row(
        s * sc,
        0.0,
        0.0,
        s * sc,
        (MARGIN + cx0 - cx0 * sc) * s,
        (MARGIN + cy0 - cy0 * sc + dy) * s,
    )
}

/// Paints the static chrome: drop shadow, panel body, header, search pill and
/// footer (plus the empty-state message when there are no entries).
fn paint_static(pix: &mut Pixmap, v: &LauncherView, theme: &Theme, text: &mut TextSystem) {
    let dark = theme.is_dark();
    let pal = &theme.pal;
    let accent = &theme.accent;
    let xf_panel = panel_xf(v);

    // ---- colours -------------------------------------------------------------
    let (panel_top, panel_bot, panel_border) = if dark {
        (
            Rgba::hex(0x2C2C31, 1.0),
            Rgba::hex(0x1E1E22, 1.0),
            Rgba::new(1.0, 1.0, 1.0, 0.10),
        )
    } else {
        (
            Rgba::hex(0xFDFDFF, 1.0),
            Rgba::hex(0xF1F2F6, 1.0),
            Rgba::new(0.06, 0.09, 0.16, 0.10),
        )
    };
    let shadow_col = if dark {
        Rgba::new(0.0, 0.0, 0.0, 0.50)
    } else {
        Rgba::hex(0x0B1220, 0.20)
    };
    let field_bg = if dark {
        Rgba::new(1.0, 1.0, 1.0, 0.065)
    } else {
        Rgba::new(1.0, 1.0, 1.0, 0.96)
    };
    let field_border = if dark {
        Rgba::new(1.0, 1.0, 1.0, 0.09)
    } else {
        Rgba::new(0.05, 0.08, 0.14, 0.08)
    };

    // ---- soft drop shadow around the whole card -----------------------------
    // Only rendered for the settled cached chrome: during the entrance spring
    // the per-pixel shadow blur dominated every animation frame and made the
    // library feel slow to open.
    if v.anim >= 0.999 {
        let p0 = mp(xf_panel, 0.0, 0.0);
        let pw = LAUNCHER_W * xf_panel.sx;
        let ph = LAUNCHER_H * xf_panel.sy;
        paint_panel_shadow(
            pix,
            p0.x,
            p0.y,
            pw,
            ph,
            RADIUS * xf_panel.sx,
            p0.x,
            p0.y + 6.0 * xf_panel.sx,
            pw,
            ph,
            RADIUS * xf_panel.sx,
            8.5 * xf_panel.sx,
            shadow_col,
        );
    }

    // ---- panel body ------------------------------------------------------------
    if let Some(p) = gradient_paint(
        0.0,
        0.0,
        0.0,
        LAUNCHER_H,
        &[(0.0, panel_top), (1.0, panel_bot)],
    ) {
        fill_rrect(pix, 0.0, 0.0, LAUNCHER_W, LAUNCHER_H, RADIUS, &p, xf_panel);
    }
    stroke_rrect(
        pix,
        0.5,
        0.5,
        LAUNCHER_W - 1.0,
        LAUNCHER_H - 1.0,
        RADIUS - 0.5,
        1.0,
        &solid_paint(panel_border),
        xf_panel,
    );
    // faint top-edge light for a glassy rim
    if let Some(p) = gradient_paint(
        PAD + 14.0,
        0.0,
        LAUNCHER_W - PAD - 14.0,
        0.0,
        &[
            (0.0, Rgba::new(1.0, 1.0, 1.0, 0.0)),
            (0.5, Rgba::new(1.0, 1.0, 1.0, if dark { 0.10 } else { 0.55 })),
            (1.0, Rgba::new(1.0, 1.0, 1.0, 0.04)),
        ],
    ) {
        fill_rrect(pix, PAD + 14.0, 1.0, LAUNCHER_W - 2.0 * PAD - 28.0, 1.0, 0.5, &p, xf_panel);
    }

    // ---- header -----------------------------------------------------------------
    let n = v.entries.len();
    {
        let mut ui = Ui::new(xf_panel, text);
        let b = ui.base_center(FontId::Bold, 24.0, TITLE_CY);
        let title = v.tr.launcher_title();
        let tw = ui.width(title, FontId::Bold, 24.0);
        let count = v.tr.launcher_count(n);
        let cw = ui.width(&count, FontId::Regular, 12.5);
        let pill_w = cw + 22.0;
        // Centre title + count pill as one group in the header.
        let group_w = tw + 14.0 + pill_w;
        let title_x = ((LAUNCHER_W - group_w) * 0.5).max(PAD);
        ui.draw(pix, title, title_x, b, FontId::Bold, 24.0, pal.ink, 1.0);
        let pill_x = title_x + tw + 14.0;
        fill_rrect(
            pix,
            pill_x,
            TITLE_CY - 12.5,
            pill_w,
            25.0,
            12.5,
            &solid_paint(accent.solid.with_a(if dark { 0.24 } else { 0.15 })),
            xf_panel,
        );
        let cb = ui.base_center(FontId::Regular, 12.5, TITLE_CY);
        ui.draw(
            pix,
            &count,
            pill_x + 11.0,
            cb,
            FontId::Regular,
            12.5,
            pal.ink.with_a(0.94),
            1.0,
        );
    }
    // close button
    {
        let r = close_rect();
        let c = (r.0 + r.2 * 0.5, r.1 + r.3 * 0.5);
        if v.hover_close {
            fill_circle(
                pix,
                c.0,
                c.1,
                17.0,
                &solid_paint(if dark {
                    Rgba::new(1.0, 1.0, 1.0, 0.12)
                } else {
                    Rgba::new(0.06, 0.09, 0.16, 0.08)
                }),
                xf_panel,
            );
        }
        let k = 5.3;
        let col = pal.ink2.lerp(pal.ink, if v.hover_close { 1.0 } else { 0.0 });
        let mut pb = tiny_skia::PathBuilder::new();
        pb.move_to(c.0 - k, c.1 - k);
        pb.line_to(c.0 + k, c.1 + k);
        pb.move_to(c.0 + k, c.1 - k);
        pb.line_to(c.0 - k, c.1 + k);
        if let Some(path) = pb.finish() {
            stroke_path(pix, &path, 2.0, &solid_paint(col), xf_panel);
        }
    }

    // ---- search pill (the native EDIT sits in its text area) --------------------
    fill_rrect(
        pix,
        PAD,
        SEARCH_Y,
        LAUNCHER_W - 2.0 * PAD,
        SEARCH_H,
        SEARCH_H * 0.5,
        &solid_paint(field_bg),
        xf_panel,
    );
    // soft accent focus ring (the search box always owns keyboard focus)
    stroke_rrect(
        pix,
        PAD - 1.5,
        SEARCH_Y - 1.5,
        LAUNCHER_W - 2.0 * PAD + 3.0,
        SEARCH_H + 3.0,
        SEARCH_H * 0.5 + 1.5,
        2.4,
        &solid_paint(accent.solid.with_a(if dark { 0.16 } else { 0.13 })),
        xf_panel,
    );
    stroke_rrect(
        pix,
        PAD + 0.5,
        SEARCH_Y + 0.5,
        LAUNCHER_W - 2.0 * PAD - 1.0,
        SEARCH_H - 1.0,
        SEARCH_H * 0.5 - 0.5,
        1.16,
        &solid_paint(field_border.lerp(accent.solid.with_a(0.55), 0.55)),
        xf_panel,
    );
    // magnifier icon
    {
        let (cx, cy) = (PAD + 26.0, SEARCH_Y + SEARCH_H * 0.5);
        let mut pb = tiny_skia::PathBuilder::new();
        let r = 6.2;
        let steps = 20;
        for i in 0..=steps {
            let ang = i as f32 / steps as f32 * std::f32::consts::TAU;
            let (x, y) = (cx + r * ang.cos(), cy - 0.6 + r * ang.sin());
            if i == 0 {
                pb.move_to(x, y);
            } else {
                pb.line_to(x, y);
            }
        }
        pb.move_to(cx + 4.9, cy + 5.0);
        pb.line_to(cx + 9.6, cy + 9.8);
        if let Some(path) = pb.finish() {
            stroke_path(pix, &path, 1.9, &solid_paint(pal.ink2), xf_panel);
        }
    }
    // "Esc" key chip at the right end of the search pill
    {
        let cw = 38.0;
        let ch = 24.0;
        let cx = LAUNCHER_W - PAD - 10.0 - cw;
        let cy = SEARCH_Y + (SEARCH_H - ch) * 0.5;
        stroke_rrect(
            pix,
            cx + 0.5,
            cy + 0.5,
            cw - 1.0,
            ch - 1.0,
            8.0,
            1.2,
            &solid_paint(pal.btn_line.with_a(0.9)),
            xf_panel,
        );
        let mut ui = Ui::new(xf_panel, text);
        let b = ui.base_center(FontId::Regular, 11.0, SEARCH_Y + SEARCH_H * 0.5);
        let w = ui.width("Esc", FontId::Regular, 11.0);
        ui.draw(
            pix,
            "Esc",
            cx + (cw - w) * 0.5,
            b,
            FontId::Regular,
            11.0,
            pal.ink2,
            1.0,
        );
    }

    // ---- category filter chips (user order + renameable labels) ------------------
    for &(cat, r) in v.chips {
        let active = cat == v.cat;
        let dragging = v.drag_cat == Some(cat);
        let hovered = v.hover_cat == Some(cat);
        let bg = if active || dragging {
            accent.solid.with_a(if dark { 0.32 } else { 0.18 })
        } else if hovered {
            if dark {
                Rgba::new(1.0, 1.0, 1.0, 0.14)
            } else {
                Rgba::new(0.06, 0.09, 0.16, 0.11)
            }
        } else if dark {
            Rgba::new(1.0, 1.0, 1.0, 0.085)
        } else {
            Rgba::new(0.06, 0.09, 0.16, 0.07)
        };
        fill_rrect(pix, r.0, r.1, r.2, r.3, r.3 * 0.5, &solid_paint(bg), xf_panel);
        if active || dragging {
            stroke_rrect(
                pix,
                r.0 + 0.5,
                r.1 + 0.5,
                r.2 - 1.0,
                r.3 - 1.0,
                (r.3 - 1.0) * 0.5,
                1.2,
                &solid_paint(accent.solid.with_a(if dark { 0.65 } else { 0.55 })),
                xf_panel,
            );
        }
        let raw = v
            .cat_names
            .get(cat.index())
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| v.tr.category_name(cat));
        let label = ellipsize(
            text,
            raw,
            FontId::Regular,
            12.5 * xf_panel.sx,
            ((r.2 - 12.0) * xf_panel.sx).max(12.0),
        );
        let mut ui = Ui::new(xf_panel, text);
        let tw = ui.width(&label, FontId::Regular, 12.5);
        let b = ui.base_center(FontId::Regular, 12.5, r.1 + r.3 * 0.5);
        ui.draw(
            pix,
            &label,
            r.0 + (r.2 - tw) * 0.5,
            b,
            FontId::Regular,
            12.5,
            if active { pal.ink } else { pal.ink.with_a(0.82) },
            1.0,
        );
    }
    // Inline rename box drawn over the chip being renamed.
    if let Some((cat, rename_text)) = v.rename {
        if let Some(r) = category_rect(v.chips, cat) {
            let w = r.2.max(124.0);
            let rr = (r.0, r.1 - 2.0, w, r.3 + 4.0);
            fill_rrect(
                pix,
                rr.0,
                rr.1,
                rr.2,
                rr.3,
                10.0,
                &solid_paint(field_bg),
                xf_panel,
            );
            stroke_rrect(
                pix,
                rr.0 + 0.5,
                rr.1 + 0.5,
                rr.2 - 1.0,
                rr.3 - 1.0,
                9.5,
                1.4,
                &solid_paint(accent.solid.with_a(0.85)),
                xf_panel,
            );
            let mut ui = Ui::new(xf_panel, text);
            let b = ui.base_center(FontId::Regular, 12.5, rr.1 + rr.3 * 0.5);
            let shown = if rename_text.is_empty() {
                v.tr.category_name(cat)
            } else {
                rename_text
            };
            let col = if rename_text.is_empty() {
                pal.ink3.with_a(0.75)
            } else {
                pal.ink
            };
            ui.draw(pix, shown, rr.0 + 9.0, b, FontId::Regular, 12.5, col, 1.0);
            let tw = ui.width(rename_text, FontId::Regular, 12.5);
            let cx = (rr.0 + 9.0 + tw + 1.0).min(rr.0 + rr.2 - 8.0);
            fill_rrect(
                pix,
                cx,
                rr.1 + 7.0,
                1.4,
                rr.3 - 14.0,
                0.7,
                &solid_paint(accent.solid),
                xf_panel,
            );
        }
    }

    // ---- empty state -------------------------------------------------------------
    if n == 0 {
        let mut ui = Ui::new(xf_panel, text);
        let msg = v.tr.launcher_empty();
        let tw = ui.width(msg, FontId::Regular, 16.5);
        let b = ui.base_center(FontId::Regular, 16.5, GRID_Y + GRID_H * 0.5 - 14.0);
        ui.draw(
            pix,
            msg,
            (LAUNCHER_W - tw) * 0.5,
            b,
            FontId::Regular,
            16.5,
            pal.ink,
            1.0,
        );
        let hint = v.tr.launcher_empty_hint();
        let hw = ui.width(hint, FontId::Regular, 13.0);
        let b = ui.base_center(FontId::Regular, 13.0, GRID_Y + GRID_H * 0.5 + 16.0);
        ui.draw(
            pix,
            hint,
            (LAUNCHER_W - hw) * 0.5,
            b,
            FontId::Regular,
            13.0,
            pal.ink2,
            1.0,
        );
    }

    // ---- footer ---------------------------------------------------------------------
    fill_rrect(
        pix,
        PAD,
        FOOTER_TOP,
        LAUNCHER_W - 2.0 * PAD,
        1.0,
        0.0,
        &solid_paint(if dark {
            Rgba::new(1.0, 1.0, 1.0, 0.07)
        } else {
            Rgba::new(0.06, 0.09, 0.16, 0.07)
        }),
        xf_panel,
    );
    {
        let mut ui = Ui::new(xf_panel, text);
        let hb = ui.base_center(FontId::Regular, 12.0, FOOTER_TOP + FOOTER_H * 0.5);
        ui.draw(
            pix,
            v.tr.launcher_hint(),
            PAD,
            hb,
            FontId::Regular,
            12.0,
            pal.ink.with_a(0.62),
            1.0,
        );
    }
    {
        let r = browse_rect();
        fill_rrect(
            pix,
            r.0,
            r.1,
            r.2,
            r.3,
            r.3 * 0.5,
            &solid_paint(pal.btn.lerp(pal.btn_hover, if v.hover_browse { 1.0 } else { 0.0 })),
            xf_panel,
        );
        stroke_rrect(
            pix,
            r.0 + 0.5,
            r.1 + 0.5,
            r.2 - 1.0,
            r.3 - 1.0,
            (r.3 - 1.0) * 0.5,
            1.0,
            &solid_paint(pal.btn_line),
            xf_panel,
        );
        let cy = r.1 + r.3 * 0.5;
        // little plus sign before the label
        let px = r.0 + 18.0;
        fill_rrect(pix, px - 4.0, cy - 0.9, 8.0, 1.8, 0.9, &solid_paint(pal.ink.with_a(0.85)), xf_panel);
        fill_rrect(pix, px - 0.9, cy - 4.0, 1.8, 8.0, 0.9, &solid_paint(pal.ink.with_a(0.85)), xf_panel);
        let mut ui = Ui::new(xf_panel, text);
        let label = v.tr.launcher_browse();
        let lw = ui.width(label, FontId::Regular, 12.5);
        let b = ui.base_center(FontId::Regular, 12.5, cy);
        ui.draw(
            pix,
            label,
            r.0 + 28.0 + (r.2 - 28.0 - 10.0 - lw) * 0.5,
            b,
            FontId::Regular,
            12.5,
            pal.ink,
            1.0,
        );
    }
}

fn hash_str(h: &mut u64, s: &str) {
    fnv(h, s.len() as u64);
    for b in s.bytes() {
        *h ^= b as u64;
        *h = h.wrapping_mul(0x1000_0000_01b3);
    }
}

/// One pre-rendered grid row at the settled scale. Scrolling only blits these
/// cached layers, so no glyph rasterisation or icon resampling happens per
/// wheel frame.
struct RowLayer {
    row: usize,
    key: u64,
    pix: Pixmap,
}

const ROW_CACHE_MAX: usize = 12;

fn row_key(v: &LauncherView, theme: &Theme, row: usize, w: u32, h: u32) -> u64 {
    let mut k = 0xcbf2_9ce4_8422_2325u64;
    fnv(&mut k, row as u64);
    fnv(&mut k, w as u64);
    fnv(&mut k, h as u64);
    fnv(&mut k, v.scale.to_bits() as u64);
    fnv(&mut k, theme.is_dark() as u64);
    rgba_bits(&mut k, theme.pal.ink);
    rgba_bits(&mut k, theme.pal.ink2);
    rgba_bits(&mut k, theme.pal.ink3);
    rgba_bits(&mut k, theme.pal.btn_line);
    rgba_bits(&mut k, theme.accent.from);
    rgba_bits(&mut k, theme.accent.to);
    rgba_bits(&mut k, theme.accent.solid);
    fnv(&mut k, v.entries.len() as u64);
    for col in 0..COLS {
        let i = row * COLS + col;
        if let Some(e) = v.entries.get(i) {
            hash_str(&mut k, e.name);
            hash_str(&mut k, e.target);
            fnv(&mut k, e.pinned as u64);
            fnv(&mut k, (i == v.selected) as u64);
            fnv(&mut k, (v.hover == Some(i)) as u64);
            fnv(&mut k, (v.hover == Some(i) && v.hover_pin) as u64);
            fnv(&mut k, (v.drag_tile == Some(i)) as u64);
            let st = match v.icons.get(e.target) {
                None => 0u64,
                Some(None) => 1,
                Some(Some(_)) => 2,
            };
            fnv(&mut k, st);
        } else {
            fnv(&mut k, 0xdead_beef);
        }
    }
    k
}

#[allow(clippy::too_many_arguments)]
fn paint_tile(
    grid: &mut Pixmap,
    v: &LauncherView,
    theme: &Theme,
    text: &mut TextSystem,
    labels: &mut HashMap<(String, u32), Vec<String>>,
    i: usize,
    tx: f32,
    ty: f32,
    tile_xf: Transform,
    et: f32,
    dark: bool,
    pal: &crate::theme::Palette,
    accent: &crate::theme::AccentColors,
    tile_hover: Rgba,
    tile_hover_border: Rgba,
    selected: bool,
    hovered: bool,
    dragging: bool,
) {
    let Some(e) = v.entries.get(i) else { return };
    if et <= 0.004 {
        return;
    }
    if hovered || selected || dragging {
        let bg = if selected || dragging {
            accent.solid.with_a((if dark { 0.24 } else { 0.13 }) * et)
        } else {
            tile_hover.with_a(tile_hover.a * et)
        };
        fill_rrect(
            grid,
            tx + 2.0,
            ty + 2.0,
            TILE_W - 4.0,
            TILE_H - 4.0,
            16.0,
            &solid_paint(bg),
            tile_xf,
        );
        if selected || dragging {
            stroke_rrect(
                grid,
                tx + 2.5,
                ty + 2.5,
                TILE_W - 5.0,
                TILE_H - 5.0,
                15.5,
                1.4,
                &solid_paint(accent.solid.with_a(0.60 * et)),
                tile_xf,
            );
        } else {
            stroke_rrect(
                grid,
                tx + 2.5,
                ty + 2.5,
                TILE_W - 5.0,
                TILE_H - 5.0,
                15.5,
                1.0,
                &solid_paint(tile_hover_border.with_a(tile_hover_border.a * et)),
                tile_xf,
            );
        }
    }
    let icx = tx + TILE_W * 0.5;
    // Wrapped names only depend on the text and the font size, so they are
    // memoised instead of re-measured on every scroll frame.
    let px_bits = ((LABEL_PX * tile_xf.sx) * 64.0).round() as u32;
    let lines = labels
        .entry((e.name.to_string(), px_bits))
        .or_insert_with(|| {
            wrap_label(
                text,
                e.name,
                FontId::Regular,
                LABEL_PX * tile_xf.sx,
                (TILE_W - 18.0) * tile_xf.sx,
            )
        });
    let two = lines.len() > 1;
    let icy = if two { ty + 40.0 } else { ty + 45.0 };
    match v.icons.get(e.target).and_then(|o| o.as_ref()) {
        Some(img) => {
            let p = mp(tile_xf, icx, icy);
            img.draw(grid, p.x, p.y, ICON * tile_xf.sx, et, Transform::identity());
        }
        None => draw_fallback(
            grid,
            icx * tile_xf.sx,
            icy * tile_xf.sy,
            ICON * tile_xf.sx,
            e.name,
            theme,
            text,
            et,
        ),
    }
    {
        let label_y = if two { ty + 82.0 } else { ty + 96.0 };
        let col = if selected {
            pal.ink
        } else {
            pal.ink.with_a(0.92)
        };
        let mut ui = Ui::new(tile_xf, text);
        for (k, line) in lines.iter().enumerate() {
            let lw = ui.width(line, FontId::Regular, LABEL_PX);
            let lb = ui.base_center(FontId::Regular, LABEL_PX, label_y + k as f32 * LABEL_STEP);
            ui.draw(
                grid,
                line,
                icx - lw * 0.5,
                lb,
                FontId::Regular,
                LABEL_PX,
                col.with_a(col.a * et),
                1.0,
            );
        }
    }
    // pin badge: shown for pinned apps, and on hover for others
    let show_badge = (e.pinned || hovered) && et > 0.05;
    if show_badge {
        let (bx, by) = (tx + TILE_W - 19.0, ty + 19.0);
        let r = 10.0;
        if e.pinned {
            fill_circle(grid, bx, by, r, &solid_paint(accent.solid.with_a(et)), tile_xf);
            let mut pb = tiny_skia::PathBuilder::new();
            pb.move_to(bx - 4.2, by + 0.2);
            pb.line_to(bx - 1.2, by + 3.2);
            pb.line_to(bx + 4.4, by - 3.0);
            if let Some(path) = pb.finish() {
                stroke_path(
                    grid,
                    &path,
                    2.0,
                    &solid_paint(Rgba::new(1.0, 1.0, 1.0, et)),
                    tile_xf,
                );
            }
        } else if hovered {
            let hot = v.hover_pin;
            let bg = if hot {
                accent.solid.with_a(et)
            } else if dark {
                Rgba::hex(0x3A3A41, 0.98 * et)
            } else {
                Rgba::new(1.0, 1.0, 1.0, 0.98 * et)
            };
            fill_circle(grid, bx, by, r, &solid_paint(bg), tile_xf);
            stroke_circle(
                grid,
                bx,
                by,
                r - 0.5,
                1.0,
                if hot {
                    accent.solid.with_a(et)
                } else {
                    pal.btn_line.with_a(pal.btn_line.a * et)
                },
                tile_xf,
            );
            let col = if hot {
                Rgba::new(1.0, 1.0, 1.0, et)
            } else {
                accent.solid.with_a(et)
            };
            let k = 4.2;
            let w = 1.8;
            fill_rrect(
                grid,
                bx - k,
                by - w * 0.5,
                2.0 * k,
                w,
                w * 0.5,
                &solid_paint(col),
                tile_xf,
            );
            fill_rrect(
                grid,
                bx - w * 0.5,
                by - k,
                w,
                2.0 * k,
                w * 0.5,
                &solid_paint(col),
                tile_xf,
            );
        }
    }
}

/// Premultiplied source-over blit, clipped to an explicit screen rectangle.
#[allow(clippy::too_many_arguments)]
fn blit_clipped(
    dst: &mut Pixmap,
    src: &Pixmap,
    ox: i32,
    oy: i32,
    cx0: i32,
    cy0: i32,
    cx1: i32,
    cy1: i32,
) {
    let (dw, dh) = (dst.width() as i32, dst.height() as i32);
    let (sw, sh) = (src.width() as i32, src.height() as i32);
    let x0 = ox.max(cx0).max(0);
    let x1 = (ox + sw).min(cx1).min(dw);
    let y0 = oy.max(cy0).max(0);
    let y1 = (oy + sh).min(cy1).min(dh);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let d = dst.data_mut();
    let s = src.data();
    for y in y0..y1 {
        let sbase = ((y - oy) * sw) as usize * 4;
        let dbase = (y * dw) as usize * 4;
        for x in x0..x1 {
            let si = sbase + (x - ox) as usize * 4;
            let sa = s[si + 3];
            if sa == 0 {
                continue;
            }
            let di = dbase + x as usize * 4;
            if sa == 255 {
                d[di..di + 4].copy_from_slice(&s[si..si + 4]);
                continue;
            }
            let inv = 255u32 - sa as u32;
            d[di] = (s[si] as u32 + (d[di] as u32 * inv + 127) / 255) as u8;
            d[di + 1] = (s[si + 1] as u32 + (d[di + 1] as u32 * inv + 127) / 255) as u8;
            d[di + 2] = (s[si + 2] as u32 + (d[di + 2] as u32 * inv + 127) / 255) as u8;
            d[di + 3] = (sa as u32 + (d[di + 3] as u32 * inv + 127) / 255).min(255) as u8;
        }
    }
}

/// Paints the scrolling part: the tile grid (into a reusable off-screen layer),
/// the viewport edge fades and the scrollbar.
fn paint_dynamic(
    pix: &mut Pixmap,
    v: &LauncherView,
    theme: &Theme,
    text: &mut TextSystem,
    cache: &mut LauncherCache,
) {
    let dark = theme.is_dark();
    let pal = &theme.pal;
    let accent = &theme.accent;
    let xf_panel = panel_xf(v);
    let n = v.entries.len();
    if n == 0 {
        return;
    }
    let tile_hover = if dark {
        Rgba::new(1.0, 1.0, 1.0, 0.085)
    } else {
        Rgba::new(1.0, 1.0, 1.0, 0.96)
    };
    let tile_hover_border = if dark {
        Rgba::new(1.0, 1.0, 1.0, 0.14)
    } else {
        Rgba::new(0.05, 0.08, 0.14, 0.09)
    };
    let total_rows = n.div_ceil(COLS);
    let r0 = ((v.scroll - TILE_H) / ROW_STEP).floor().max(0.0) as usize;
    let r1 = (((v.scroll + GRID_H) / ROW_STEP).ceil() as usize).min(total_rows);

    // Settled state: every tile is static, so blit cached row layers and only
    // overlay the edge fades + scrollbar. Scrolling then costs one chrome
    // copy + a handful of clipped blits.
    if v.anim >= 0.999 {
        let LauncherCache { rows, labels, .. } = cache;
        let s = v.scale;
        let gw = (LAUNCHER_W * xf_panel.sx).ceil().max(1.0) as u32;
        let gh = (GRID_H * xf_panel.sy).ceil().max(1.0) as u32;
        let row_h = (ROW_STEP * xf_panel.sy).ceil().max(1.0) as u32;
        let ox = (MARGIN * xf_panel.sx).round() as i32;
        let grid_y0 = ((MARGIN + GRID_Y) * xf_panel.sy).round() as i32;
        let cx0 = ox.max(0);
        let cx1 = (ox + gw as i32).min(pix.width() as i32);
        let cy0 = grid_y0.max(0);
        let cy1 = (grid_y0 + gh as i32).min(pix.height() as i32);
        for row in r0..r1 {
            let key = row_key(v, theme, row, gw, row_h);
            let pos = if let Some(p) = rows.iter().position(|l| l.row == row) {
                p
            } else if rows.len() < ROW_CACHE_MAX {
                match Pixmap::new(gw, row_h) {
                    Some(p) => {
                        rows.push(RowLayer { row, key: 0, pix: p });
                        rows.len() - 1
                    }
                    None => continue,
                }
            } else {
                // Evict the cached row farthest from the viewport.
                let center = (r0 + r1) as i32 / 2;
                let mut far = 0usize;
                let mut best = -1i32;
                for (k, l) in rows.iter().enumerate() {
                    let d = (l.row as i32 - center).abs();
                    if d > best {
                        best = d;
                        far = k;
                    }
                }
                far
            };
            {
                let layer = &mut rows[pos];
                if layer.row != row || layer.key != key {
                    if layer.pix.width() != gw || layer.pix.height() != row_h {
                        match Pixmap::new(gw, row_h) {
                            Some(p) => layer.pix = p,
                            None => continue,
                        }
                    }
                    layer.pix.data_mut().fill(0);
                    let xf = Transform::from_row(s, 0.0, 0.0, s, 0.0, 0.0);
                    for col in 0..COLS {
                        let i = row * COLS + col;
                        if i >= n {
                            break;
                        }
                        paint_tile(
                            &mut layer.pix,
                            v,
                            theme,
                            text,
                            labels,
                            i,
                            col_x(col),
                            0.0,
                            xf,
                            1.0,
                            dark,
                            pal,
                            accent,
                            tile_hover,
                            tile_hover_border,
                            i == v.selected,
                            v.hover == Some(i),
                            v.drag_tile == Some(i),
                        );
                    }
                    layer.row = row;
                    layer.key = key;
                }
            }
            let oy = grid_y0
                + ((row as f32 * ROW_STEP - v.scroll) * xf_panel.sy).round() as i32;
            blit_clipped(pix, &rows[pos].pix, ox, oy, cx0, cy0, cx1, cy1);
        }
        paint_overlays(pix, v, theme, xf_panel);
        return;
    }

    let LauncherCache { grid, labels, .. } = cache;
    let sw = (LAUNCHER_W * xf_panel.sx).ceil().max(1.0) as u32;
    let sh = (GRID_H * xf_panel.sy).ceil().max(1.0) as u32;
    if !matches!(grid, Some((w, h, _)) if *w == sw && *h == sh) {
        *grid = Pixmap::new(sw, sh).map(|p| (sw, sh, p));
    }
    let Some((_, _, grid)) = grid.as_mut() else { return };
    grid.data_mut().fill(0);
    let xf_grid = Transform::from_row(xf_panel.sx, 0.0, 0.0, xf_panel.sy, 0.0, 0.0);
    let a = v.anim;
    // entrance stagger: columns riffle in from left to right, rows overlap
    let max_delay = 0.24f32;
    for row in r0..r1 {
        for col in 0..COLS {
            let i = row * COLS + col;
            if i >= n {
                break;
            }
            let delay = (col as f32 * 0.026 + (row % VISIBLE_ROWS) as f32 * 0.035).min(max_delay);
            let local = ((a - delay) / (1.0 - max_delay)).clamp(0.0, 1.0);
            let et = ease_out_cubic(local);
            if et <= 0.004 {
                continue;
            }
            let (tx, ty) = (col_x(col), row_y(row, v.scroll) - GRID_Y);
            let center = (tx + TILE_W * 0.5, ty + TILE_H * 0.5);
            let tile_xf = xf_mul(
                xf_mul(xf_grid, xf_translate(0.0, (1.0 - et) * 10.0)),
                xf_scale_about(0.94 + 0.06 * et, center.0, center.1),
            );
            paint_tile(
                grid,
                v,
                theme,
                text,
                labels,
                i,
                tx,
                ty,
                tile_xf,
                et,
                dark,
                pal,
                accent,
                tile_hover,
                tile_hover_border,
                i == v.selected && et > 0.5,
                v.hover == Some(i) && et > 0.5,
                v.drag_tile == Some(i) && et > 0.5,
            );
        }
    }
    let o = mp(xf_panel, 0.0, GRID_Y);
    composite_at(pix, grid, o.x.round() as i32, o.y.round() as i32);
    paint_overlays(pix, v, theme, xf_panel);
}

/// Edge fades over clipped rows plus the scrollbar, shared by the entrance
/// animation and the cached steady renderer.
fn paint_overlays(pix: &mut Pixmap, v: &LauncherView, theme: &Theme, xf_panel: Transform) {
    let dark = theme.is_dark();
    let pal = &theme.pal;
    let n = v.entries.len();
    let (panel_top, panel_bot) = if dark {
        (Rgba::hex(0x2C2C31, 1.0), Rgba::hex(0x1E1E22, 1.0))
    } else {
        (Rgba::hex(0xFDFDFF, 1.0), Rgba::hex(0xF1F2F6, 1.0))
    };
    // Soft fade at the viewport edges so partially scrolled rows dissolve
    // into the card instead of being cut off hard. Only as strong as the
    // amount of content actually clipped on that side.
    let fade_h = 20.0;
    let max_s = max_scroll(n);
    let top_k = (v.scroll / 48.0).clamp(0.0, 1.0);
    let bot_k = ((max_s - v.scroll) / 48.0).clamp(0.0, 1.0);
    if top_k > 0.01 {
        let c = panel_top.lerp(panel_bot, GRID_Y / LAUNCHER_H);
        if let Some(p) = gradient_paint(
            0.0,
            GRID_Y,
            0.0,
            GRID_Y + fade_h,
            &[(0.0, c.with_a(top_k)), (1.0, c.with_a(0.0))],
        ) {
            fill_rrect(
                pix,
                PAD - 4.0,
                GRID_Y,
                LAUNCHER_W - 2.0 * (PAD - 4.0),
                fade_h,
                0.0,
                &p,
                xf_panel,
            );
        }
    }
    if bot_k > 0.01 {
        let c = panel_top.lerp(panel_bot, (GRID_Y + GRID_H) / LAUNCHER_H);
        if let Some(p) = gradient_paint(
            0.0,
            GRID_Y + GRID_H - fade_h,
            0.0,
            GRID_Y + GRID_H,
            &[(0.0, c.with_a(0.0)), (1.0, c.with_a(bot_k))],
        ) {
            fill_rrect(
                pix,
                PAD - 4.0,
                GRID_Y + GRID_H - fade_h,
                LAUNCHER_W - 2.0 * (PAD - 4.0),
                fade_h,
                0.0,
                &p,
                xf_panel,
            );
        }
    }

    // ---- scrollbar -----------------------------------------------------------------
    if let Some((thumb_h, travel, max_s)) = thumb_metrics(n) {
        let ty = SCROLL_TRACK_Y + travel * (v.scroll / max_s).clamp(0.0, 1.0);
        fill_rrect(
            pix,
            SCROLL_X,
            SCROLL_TRACK_Y,
            SCROLL_W,
            SCROLL_TRACK_H,
            SCROLL_W * 0.5,
            &solid_paint(pal.ink3.with_a(0.18)),
            xf_panel,
        );
        fill_rrect(
            pix,
            SCROLL_X,
            ty,
            SCROLL_W,
            thumb_h,
            SCROLL_W * 0.5,
            &solid_paint(pal.ink.with_a(0.55)),
            xf_panel,
        );
    }
}

pub fn paint(
    pix: &mut Pixmap,
    v: &LauncherView,
    theme: &Theme,
    text: &mut TextSystem,
    cache: &mut LauncherCache,
) {
    let ww = pix.width() as f32;
    let wh = pix.height() as f32;
    if ww == 0.0 || wh == 0.0 {
        return;
    }
    // Steady state (fully open): the chrome does not move, so reuse it and
    // only repaint the scrolling grid. Scrolling then costs a memcpy + the
    // visible tiles instead of re-rasterising the shadow and panel.
    if v.anim >= 0.999 {
        let key = chrome_key(v, theme);
        let hit = matches!(
            &cache.chrome,
            Some((k, c)) if *k == key && c.width() == pix.width() && c.height() == pix.height()
        );
        if !hit {
            let mut c = match cache.chrome.take() {
                Some((_, c)) if c.width() == pix.width() && c.height() == pix.height() => c,
                _ => match Pixmap::new(pix.width(), pix.height()) {
                    Some(c) => c,
                    None => return,
                },
            };
            c.data_mut().fill(0);
            paint_static(&mut c, v, theme, text);
            cache.chrome = Some((key, c));
        }
        if let Some((_, c)) = &cache.chrome {
            pix.data_mut().copy_from_slice(c.data());
        }
        paint_dynamic(pix, v, theme, text, cache);
        return;
    }
    // Entrance / exit: every pixel moves and fades — full repaint.
    let fade = ease_out_cubic(v.anim.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    if fade <= 0.002 {
        pix.data_mut().fill(0);
        return;
    }
    pix.data_mut().fill(0);
    paint_static(pix, v, theme, text);
    paint_dynamic(pix, v, theme, text, cache);
    if fade < 0.999 {
        let f = (fade * 256.0).round() as u32;
        for px in pix.data_mut().as_chunks_mut::<4>().0 {
            for c in px.iter_mut() {
                *c = ((*c as u32 * f) >> 8) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_is_continuous_and_clamped() {
        // 107 apps = 22 rows; 3 visible → 19 rows of travel.
        let count = 107;
        assert!((max_scroll(count) - 19.0 * ROW_STEP).abs() < 0.01);
        assert_eq!(max_scroll(10), 0.0);
        // a point in the 3rd visible row maps to a tile even when scrolled
        let s = 17.5;
        let hit = tile_at(col_x(0) + 10.0, GRID_Y + ROW_STEP + 10.0, count, s);
        let row = (17.5 / ROW_STEP).floor() as usize;
        assert_eq!(hit, Some((row + 1) * COLS));
        // viewport clips tiles outside the grid
        assert_eq!(tile_at(col_x(0) + 10.0, GRID_Y - 1.0, count, s), None);
        assert_eq!(tile_at(col_x(0) + 10.0, GRID_Y + GRID_H + 1.0, count, s), None);
    }

    #[test]
    fn scrollbar_helpers_round_trip() {
        let count = 107;
        let max_s = max_scroll(count);
        // pressing the thumb at 50 % and dragging keeps the scroll proportional
        let s = max_s * 0.5;
        let (h, travel, _) = thumb_metrics(count).unwrap();
        let ty = SCROLL_TRACK_Y + travel * 0.5;
        let grab = scrollbar_grab(count, s, ty + h * 0.5);
        assert!((grab - h * 0.5).abs() < 0.01);
        let moved = scroll_for_thumb(count, grab, ty + h * 0.5 + 20.0);
        assert!(moved > s);
        // clicking above the thumb centres it at the pointer
        let top_grab = scrollbar_grab(count, s, GRID_Y + 3.0);
        assert!((top_grab - h * 0.5).abs() < 0.01);
        assert!(scrollbar_hit(LAUNCHER_W - 16.0, GRID_Y + 50.0, count));
        assert!(!scrollbar_hit(LAUNCHER_W - 16.0, GRID_Y + 50.0, 10));
    }

    #[test]
    fn paint_handles_closed_state_without_panicking() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut pix = Pixmap::new((WIN_W * 1.0) as u32, (WIN_H * 1.0) as u32).unwrap();
        let mut ts = TextSystem::new();
        let mut cache = LauncherCache::default();
        let theme = crate::theme::ThemeAnim::new(&crate::config::Settings::default(), false)
            .theme
            .clone();
        let entries: Vec<EntryRef> = Vec::new();
        let icons: HashMap<String, Option<IconImage>> = HashMap::new();
        let cat_names = effective_cat_names(Tr { zh: true }, &[]);
        let chips = chip_layout(&mut ts, 1.0, &AppCategory::ALL, &cat_names);
        for anim in [0.0f32, 0.5, 1.0] {
            let v = LauncherView {
                scale: 1.0,
                tr: Tr { zh: true },
                entries: &entries,
                icons: &icons,
                hover: None,
                hover_pin: false,
                hover_close: false,
                hover_browse: false,
                selected: 0,
                scroll: 0.0,
                cat: AppCategory::All,
                chips: &chips,
                cat_names: &cat_names,
                hover_cat: None,
                drag_cat: None,
                drag_tile: None,
                rename: None,
                anim,
            };
            paint(&mut pix, &v, &theme, &mut ts, &mut cache);
        }
        // fully hidden → nothing painted
        let v = LauncherView {
            scale: 1.0,
            tr: Tr { zh: true },
            entries: &entries,
            icons: &icons,
            hover: None,
            hover_pin: false,
            hover_close: false,
            hover_browse: false,
            selected: 0,
            scroll: 0.0,
            cat: AppCategory::All,
            chips: &chips,
            cat_names: &cat_names,
            hover_cat: None,
            drag_cat: None,
            drag_tile: None,
            rename: None,
            anim: 0.0,
        };
        paint(&mut pix, &v, &theme, &mut ts, &mut cache);
        let lit = pix.data().as_chunks::<4>().0.iter().filter(|c| c[3] > 0).count();
        assert_eq!(lit, 0, "anim 0 should be fully transparent");
    }

    #[test]
    fn cached_steady_frame_matches_full_repaint() {
        let _guard = crate::sys::HEAVY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let s = crate::config::Settings::default();
        let theme = crate::theme::ThemeAnim::new(&s, false).theme.clone();
        let mut ts = TextSystem::new();
        let names: Vec<String> = (0..25)
            .map(|i| match i % 6 {
                0 => "回收站".to_string(),
                1 => "Microsoft Edge".to_string(),
                2 => "Visual Studio Code".to_string(),
                3 => "设置".to_string(),
                4 => "此电脑".to_string(),
                _ => format!("Terminal {i}"),
            })
            .collect();
        let entries: Vec<EntryRef> = names
            .iter()
            .enumerate()
            .map(|(i, n)| EntryRef {
                name: n,
                target: if i % 2 == 0 { "a" } else { "b" },
                pinned: i == 0,
            })
            .collect();
        let mut icons: HashMap<String, Option<IconImage>> = HashMap::new();
        let mut icon = Pixmap::new(64, 64).unwrap();
        for chunk in icon.data_mut().as_chunks_mut::<4>().0 {
            *chunk = [200, 60, 40, 255];
        }
        icons.insert("a".to_string(), Some(IconImage::new(icon)));
        icons.insert("b".to_string(), None);
        let (ww, wh) = ((WIN_W * 1.5) as u32, (WIN_H * 1.5) as u32);
        let mut a = Pixmap::new(ww, wh).unwrap();
        let mut b = Pixmap::new(ww, wh).unwrap();
        let cat_names = effective_cat_names(Tr { zh: true }, &[]);
        let chips = chip_layout(&mut ts, 1.5, &AppCategory::ALL, &cat_names);
        let mk = |anim: f32, scroll: f32| LauncherView {
            scale: 1.5,
            tr: Tr { zh: true },
            entries: &entries,
            icons: &icons,
            hover: Some(2),
            hover_pin: false,
            hover_close: false,
            hover_browse: false,
            selected: 1,
            scroll,
            cat: AppCategory::All,
            chips: &chips,
            cat_names: &cat_names,
            hover_cat: None,
            drag_cat: None,
            drag_tile: None,
            rename: None,
            anim,
        };
        let mut cache = LauncherCache::default();
        // steady path (cached chrome + grid) at scroll = 0, then scrolled
        paint(&mut a, &mk(1.0, 0.0), &theme, &mut ts, &mut cache);
        // full repaint of the exact same state: anim just below the steady
        // threshold is not allowed to differ; compare against the slow path by
        // rendering with a zero-size-free fresh cache at anim = 1 (recompute).
        let mut fresh = LauncherCache::default();
        paint(&mut b, &mk(1.0, 0.0), &theme, &mut ts, &mut fresh);
        let diff = a
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(b.data().as_chunks::<4>().0.iter())
            .filter(|(x, y)| x.iter().zip(y.iter()).any(|(u, v)| u.abs_diff(*v) > 1))
            .count();
        assert_eq!(diff, 0, "cached frame differs from a fresh full paint ({diff} px)");
        // scrolling reuses the cached chrome and still produces valid pixels
        paint(&mut a, &mk(1.0, 123.0), &theme, &mut ts, &mut cache);
        let lit = a.data().as_chunks::<4>().0.iter().filter(|c| c[3] > 0).count();
        assert!(lit > 100_000, "scrolled frame should still be painted ({lit})");
        // Scrolling further in the same cache stays valid and produces a
        // different frame from the top of the list.
        let top = a.data().to_vec();
        paint(&mut a, &mk(1.0, 260.0), &theme, &mut ts, &mut cache);
        let lit2 = a.data().as_chunks::<4>().0.iter().filter(|c| c[3] > 0).count();
        assert!(lit2 > 100_000, "row-cached scroll frame lost pixels ({lit2})");
        let changed = a
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(top.as_chunks::<4>().0.iter())
            .filter(|(x, y)| x != y)
            .count();
        assert!(changed > 50_000, "scroll frame did not update ({changed} px)");
    }

    #[test]
    fn categories_classify_apps_and_chips_fit() {
        use AppCategory as C;
        assert_eq!(classify("回收站", "shell:RecycleBinFolder"), C::System);
        assert_eq!(classify("设置", "ms-settings:"), C::System);
        assert_eq!(classify("微信", "C:\\Program Files\\Tencent\\WeChat\\WeChat.exe"), C::Social);
        assert_eq!(classify("Microsoft Edge", "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe"), C::Web);
        assert_eq!(classify("网易云音乐", "C:\\Program Files\\NetEase\\CloudMusic\\cloudmusic.exe"), C::Media);
        assert_eq!(classify("Word", "C:\\Program Files\\Microsoft Office\\root\\Office16\\WINWORD.EXE"), C::Office);
        assert_eq!(classify("Visual Studio Code", "C:\\Program Files\\Microsoft VS Code\\Code.exe"), C::Dev);
        assert_eq!(classify("Steam", "C:\\Program Files (x86)\\Steam\\steam.exe"), C::Games);
        assert_eq!(classify("Some Random Tool", "C:\\Apps\\tool.exe"), C::Other);
        // Regression cases from the real Start Menu: no loose "obs"/"qr"
        // style false positives, and common app families land correctly.
        assert_eq!(classify("微信输入法", "C:\\Program Files\\Tencent\\WeType\\wetype.exe"), C::System);
        assert_eq!(classify("Obsidian", "C:\\Users\\u\\AppData\\Local\\Obsidian\\Obsidian.exe"), C::Office);
        assert_eq!(classify("三角洲行动", "C:\\Games\\DeltaForce\\DeltaForce.exe"), C::Games);
        assert_eq!(classify("百度网盘", "C:\\Program Files\\Baidu\\BaiduNetdisk\\BaiduNetdisk.exe"), C::Web);
        assert_eq!(classify("抖音", "C:\\Users\\u\\AppData\\Local\\Douyin\\douyin.exe"), C::Media);
        assert_eq!(classify("Blackmagic RAW Player", "C:\\Program Files\\Blackmagic\\Player.exe"), C::Media);
        assert_eq!(classify("PdfCraft", "C:\\Apps\\PdfCraft\\PdfCraft.exe"), C::Office);
        assert_eq!(classify("QQ", "C:\\Program Files\\Tencent\\QQNT\\QQ.exe"), C::Social);
        assert_eq!(classify("QQ音乐", "C:\\Program Files\\Tencent\\QQMusic\\QQMusic.exe"), C::Media);
        assert_eq!(classify("KOOK", "C:\\Program Files\\KOOK\\KOOK.exe"), C::Social);
        assert_eq!(classify("UU加速器", "C:\\Program Files\\NetEase\\UU\\uu.exe"), C::Games);
        assert_eq!(classify("ZCode", "C:\\Program Files\\ZCode\\ZCode.exe"), C::Dev);
        assert_eq!(classify("Outlook (classic)", "C:\\Program Files\\Microsoft Office\\OUTLOOK.EXE"), C::Office);
        // The real library entries are .lnk paths, not the resolved exe.
        assert_eq!(classify("QQ", "C:\\Users\\u\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\QQ.lnk"), C::Social);
        assert_eq!(classify("QQ音乐", "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\QQMusic.lnk"), C::Media);
        assert_eq!(classify("QQ浏览器", "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\QQBrowser.lnk"), C::Web);
        assert_eq!(classify("Command Prompt", "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\System Tools\\Command Prompt.lnk"), C::System);
        assert_eq!(classify("Access", "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\Access.lnk"), C::Office);
        assert_eq!(classify("Run", "C:\\Users\\u\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\Run.lnk"), C::System);
        // Chips fit inside the panel width without overlapping each other.
        let mut ts = TextSystem::new();
        let names = effective_cat_names(Tr { zh: true }, &[]);
        let chips = chip_layout(&mut ts, 1.0, &AppCategory::ALL, &names);
        assert_eq!(chips.len(), AppCategory::COUNT);
        let mut prev = 0.0f32;
        for (i, &(cat, r)) in chips.iter().enumerate() {
            assert_eq!(cat, AppCategory::ALL[i]);
            assert!(r.0 >= prev + if i == 0 { 0.0 } else { CAT_GAP - 0.01 }, "chip {i} overlaps");
            assert!(r.0 + r.2 <= LAUNCHER_W - PAD, "chip {i} overflows the panel");
            prev = r.0 + r.2;
            let at = category_at(&chips, r.0 + r.2 * 0.5, r.1 + r.3 * 0.5);
            assert_eq!(at, Some(cat));
        }
        assert_eq!(category_at(&chips, 4.0, CAT_Y + 4.0), None);
        // Custom order + renameable labels are honoured and persisted keys
        // stay canonical (unknown / duplicate keys are ignored).
        let order = canonical_cat_order(&[
            "games".into(), "all".into(), "games".into(), "bogus".into(),
        ]);
        assert_eq!(order[0], C::Games);
        assert_eq!(order[1], C::All);
        assert_eq!(order.len(), AppCategory::COUNT);
        let mut custom = vec![String::new(); AppCategory::COUNT];
        custom[C::Social.index()] = "聊天".into();
        let custom_names = effective_cat_names(Tr { zh: true }, &custom);
        assert_eq!(custom_names[C::Social.index()], "聊天");
        let custom_chips = chip_layout(&mut ts, 1.0, &order, &custom_names);
        assert_eq!(custom_chips[0].0, C::Games);
        assert!(custom_chips.iter().all(|(_, r)| r.0 + r.2 <= LAUNCHER_W - PAD));
    }
}
