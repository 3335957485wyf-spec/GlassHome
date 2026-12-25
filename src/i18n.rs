//! Tiny bilingual string table (简体中文 / English).

use crate::config::{Accent, GlassStyle, Lang, SizePreset, ThemeMode};

#[derive(Clone, Copy)]
pub struct Tr {
    pub zh: bool,
}

impl Tr {
    pub fn resolve(lang: Lang) -> Self {
        let zh = match lang {
            Lang::Zh => true,
            Lang::En => false,
            Lang::Auto => system_is_chinese(),
        };
        Self { zh }
    }

    fn pick(&self, zh: &'static str, en: &'static str) -> &'static str {
        if self.zh {
            zh
        } else {
            en
        }
    }

    // ---- recycle widget ----
    pub fn app_title(&self) -> &'static str {
        self.pick("回收站", "Recycle Bin")
    }
    pub fn open(&self) -> &'static str {
        self.pick("打开", "Open")
    }
    pub fn empty(&self) -> &'static str {
        self.pick("清空", "Empty")
    }
    pub fn cancel(&self) -> &'static str {
        self.pick("取消", "Cancel")
    }
    pub fn delete_forever(&self) -> &'static str {
        self.pick("永久删除", "Delete")
    }
    pub fn confirm_title(&self) -> &'static str {
        self.pick("确认清空？", "Empty the bin?")
    }
    pub fn word_empty(&self) -> &'static str {
        self.pick("空", "Empty")
    }
    pub fn drop_release_any(&self) -> &'static str {
        self.pick("松开以回收", "Release to recycle")
    }
    pub fn drop_release(&self, n: usize) -> String {
        if self.zh {
            format!("松开以回收 {n} 项")
        } else if n == 1 {
            "Release to recycle 1 item".to_string()
        } else {
            format!("Release to recycle {n} items")
        }
    }
    pub fn drop_size(&self, size: &str) -> String {
        if self.zh {
            format!("共 {size}")
        } else {
            format!("{size} in total")
        }
    }
    pub fn items_line(&self, count: u64, size: &str) -> String {
        if self.zh {
            format!("{count} 项 · {size}")
        } else if count == 1 {
            format!("1 item · {size}")
        } else {
            format!("{count} items · {size}")
        }
    }
    pub fn toast_recycled(&self, n: usize) -> String {
        if self.zh {
            format!("已回收 {n} 项")
        } else if n == 1 {
            "Recycled 1 item".to_string()
        } else {
            format!("Recycled {n} items")
        }
    }
    pub fn toast_emptied(&self) -> &'static str {
        self.pick("回收站已清空", "Recycle bin emptied")
    }
    pub fn toast_already_empty(&self) -> &'static str {
        self.pick("回收站已经是空的", "Recycle bin is already empty")
    }
    pub fn toast_failed(&self) -> &'static str {
        self.pick("操作失败，请重试", "Operation failed, try again")
    }
    pub fn toast_reset(&self) -> &'static str {
        self.pick("已恢复默认外观", "Appearance reset to defaults")
    }
    pub fn busy_emptying(&self, removed: u64) -> String {
        if self.zh {
            format!("正在清空… 已删 {removed} 项")
        } else {
            format!("Emptying… {removed} removed")
        }
    }
    pub fn busy_starting(&self) -> &'static str {
        self.pick("正在清空…", "Emptying…")
    }
    pub fn toast_dock_full(&self) -> &'static str {
        self.pick("Dock 已满，先移除一个应用再添加", "The dock is full — remove an app first")
    }
    pub fn toast_dock_unsupported(&self) -> &'static str {
        self.pick(
            "只能把 .exe、.lnk 或 .url 添加到 Dock",
            "Only .exe, .lnk or .url files can be added to the dock",
        )
    }

    // ---- option names ----
    // ---- launcher (app library) ----
    pub fn launcher_title(&self) -> &'static str {
        self.pick("应用库", "Apps")
    }
    pub fn launcher_cue(&self) -> &'static str {
        self.pick("搜索应用…", "Search apps…")
    }
    pub fn launcher_empty(&self) -> &'static str {
        self.pick("没有找到匹配的应用", "No matching apps")
    }
    pub fn launcher_empty_hint(&self) -> &'static str {
        self.pick("换个关键词，或从文件添加", "Try another keyword, or add from a file")
    }
    pub fn launcher_hint(&self) -> &'static str {
        self.pick(
            "拖动排序 · 双击或右键分类重命名 · 单击打开 · Esc 关闭",
            "Drag to reorder · double/right-click a category to rename · Esc closes",
        )
    }
    pub fn launcher_count(&self, n: usize) -> String {
        if self.zh {
            format!("{n} 个应用")
        } else {
            format!("{n} apps")
        }
    }
    pub fn dock_full(&self) -> &'static str {
        self.pick("Dock 已满（最多 10 个应用）", "The dock is full (max 10 apps)")
    }
    pub fn launcher_browse(&self) -> &'static str {
        self.pick("从文件添加…", "Add from file…")
    }
    /// Label of the app-library category filter chip (`i` = AppCategory::index).
    pub fn category_name(&self, cat: crate::render::launcher::AppCategory) -> &'static str {
        use crate::render::launcher::AppCategory as C;
        match cat {
            C::All => self.pick("全部", "All"),
            C::System => self.pick("系统工具", "System"),
            C::Social => self.pick("社交", "Social"),
            C::Media => self.pick("媒体", "Media"),
            C::Office => self.pick("办公", "Office"),
            C::Dev => self.pick("开发", "Dev"),
            C::Web => self.pick("网络", "Web"),
            C::Games => self.pick("游戏", "Games"),
            C::Other => self.pick("其他", "Other"),
        }
    }

    pub fn glass_name(&self, s: GlassStyle) -> &'static str {
        match s {
            GlassStyle::Crystal => self.pick("晶体", "Crystal"),
            GlassStyle::Mist => self.pick("薄雾", "Mist"),
        }
    }
    pub fn accent_name(&self, a: Accent) -> &'static str {
        match a {
            Accent::Blue => self.pick("蔚蓝", "Blue"),
            Accent::Violet => self.pick("紫罗兰", "Violet"),
            Accent::Mint => self.pick("薄荷", "Mint"),
            Accent::Peach => self.pick("蜜桃", "Peach"),
            Accent::Amber => self.pick("琥珀", "Amber"),
            Accent::Lime => self.pick("青柠", "Lime"),
        }
    }
    pub fn theme_name(&self, t: ThemeMode) -> &'static str {
        match t {
            ThemeMode::Auto => self.pick("自动", "Auto"),
            ThemeMode::Light => self.pick("浅色", "Light"),
            ThemeMode::Dark => self.pick("深色", "Dark"),
        }
    }
    pub fn size_name(&self, s: SizePreset) -> &'static str {
        match s {
            SizePreset::Small => self.pick("小", "S"),
            SizePreset::Normal => self.pick("标准", "M"),
            SizePreset::Large => self.pick("大", "L"),
        }
    }

    // ---- settings window chrome ----
    pub fn console_caption(&self) -> &'static str {
        self.pick("设置", "Settings")
    }
    pub fn version_label(&self) -> String {
        if self.zh {
            format!("版本 {}", crate::config::VERSION)
        } else {
            format!("Version {}", crate::config::VERSION)
        }
    }
    pub fn console_nav(&self, i: usize) -> &'static str {
        match i {
            0 => self.pick("桌面", "Desktop"),
            1 => self.pick("Dock 栏", "Dock"),
            2 => self.pick("状态栏", "Status bar"),
            3 => self.pick("外观", "Appearance"),
            4 => self.pick("系统", "System"),
            _ => self.pick("小组件库", "Widget library"),
        }
    }
    pub fn console_title_widgets(&self) -> &'static str {
        self.pick("桌面", "Desktop")
    }
    pub fn console_sub_widgets(&self) -> &'static str {
        self.pick(
            "管理回收站与桌面小组件的显示和尺寸；外观参数在「外观」页调整",
            "Manage recycle bin and desktop widget visibility and size; appearance parameters live in Appearance",
        )
    }
    pub fn console_title_dock(&self) -> &'static str {
        self.pick("Dock 栏", "Dock")
    }
    pub fn console_sub_dock(&self) -> &'static str {
        self.pick(
            "显示、行为与固定应用；图标、圆角、材质和位置在「外观 → Dock 栏」调整",
            "Visibility, behaviour and pinned apps; icon size, corners, material and bottom gap are in Appearance → Dock",
        )
    }
    pub fn console_title_status(&self) -> &'static str {
        self.pick("状态栏", "Status bar")
    }
    pub fn console_sub_status(&self) -> &'static str {
        self.pick(
            "系统托盘式状态栏：开始、搜索、Wi-Fi、蓝牙、日历、通知及各显示项；材质与圆角在「外观 → 状态栏」调整",
            "System-tray style bar: Start, Search, Wi-Fi, Bluetooth, calendar, notifications and items; material and corner are in Appearance → Status bar",
        )
    }
    pub fn status_trigger_title(&self) -> &'static str {
        self.pick("自动隐藏 / 全屏唤出", "Auto-hide / fullscreen reveal")
    }
    pub fn status_trigger_name_title(&self) -> &'static str {
        self.pick("鼠标移到此处呼出状态栏", "Move pointer here to reveal")
    }
    pub fn status_trigger_desc(&self) -> &'static str {
        self.pick(
            "角落需停留约 0.2 秒，避免点击窗口按钮时误触",
            "Corners require a ~0.2s dwell so window buttons do not trigger it",
        )
    }
    pub fn status_trigger_name(&self, i: usize) -> &'static str {
        match i {
            0 => self.pick("顶部边缘", "Top edge"),
            1 => self.pick("左上角", "Top-left"),
            2 => self.pick("右上角", "Top-right"),
            _ => self.pick("左右两角", "Either corner"),
        }
    }
    pub fn status_items_title(&self) -> &'static str {
        self.pick("状态栏显示项目", "Status bar items")
    }
    pub fn status_row_title(&self, i: usize) -> &'static str {
        match i {
            0 => self.pick("开始按钮", "Start button"),
            1 => self.pick("启动台", "Launchpad"),
            2 => self.pick("搜索", "Search"),
            3 => self.pick("天气", "Weather"),
            4 => self.pick("任务胶囊", "Task capsule"),
            5 => self.pick("系统占用", "System usage"),
            6 => self.pick("Wi-Fi", "Wi-Fi"),
            7 => self.pick("蓝牙", "Bluetooth"),
            8 => self.pick("电量", "Battery"),
            9 => self.pick("媒体信息", "Media"),
            10 => self.pick("托盘展开", "Tray overflow"),
            11 => self.pick("通知", "Notifications"),
            _ => self.pick("控制中心", "Control Center"),
        }
    }
    pub fn status_row_desc(&self, i: usize) -> &'static str {
        match i {
            0 => self.pick("打开 Atrium 风格开始菜单（搜索 / 全部应用 / 电源）", "Open the Atrium-style Start menu (search, all apps, power)"),
            1 => self.pick("打开应用库（Launchpad）", "Open the app library (Launchpad)"),
            2 => self.pick("打开应用搜索（应用库搜索框）", "Open app search (library search)"),
            3 => self.pick("天气与温度胶囊", "Weather and temperature pill"),
            4 => self.pick("下载 / 安装等后台任务进度与完成提醒", "Background task progress and completion reminders"),
            5 => self.pick("CPU 与内存占用", "CPU and memory usage"),
            6 => self.pick("显示当前 Wi-Fi 名称", "Show the current Wi-Fi network"),
            7 => self.pick("显示蓝牙开关状态", "Show Bluetooth radio state"),
            8 => self.pick("电量与充电状态", "Battery level and charging"),
            9 => self.pick("正在播放的媒体", "Now playing media"),
            10 => self.pick("后台托盘应用图标（原生右键菜单）", "Background tray app icons (native right-click menu)"),
            11 => self.pick("最近的任务完成与回收站通知", "Recent task and recycle notifications"),
            _ => self.pick("打开快捷控制面板", "Open quick controls"),
        }
    }
    pub fn status_footer_hint(&self) -> &'static str {
        self.pick(
            "点击 Wi-Fi / 蓝牙打开控制中心 · 点击通知查看最近提醒 · 隐藏状态栏后把鼠标移到所选热区即可呼出",
            "Click Wi-Fi / Bluetooth for Control Center · click the bell for notifications · reveal a hidden bar from the chosen hot zone",
        )
    }
    pub fn console_title_studio(&self) -> &'static str {
        self.pick("外观", "Appearance")
    }
    pub fn console_sub_studio(&self) -> &'static str {
        self.pick(
            "按回收站卡片、Dock 栏、小组件与顶部状态栏四类调整参数；玻璃风格与颜色主题全局生效",
            "Tune card parameters by category — Recycle Bin, Dock, Widgets and Top bar; glass style and colour apply globally",
        )
    }
    pub fn console_title_system(&self) -> &'static str {
        self.pick("系统", "System")
    }
    pub fn console_sub_system(&self) -> &'static str {
        self.pick(
            "行为、动效与开机启动",
            "Behaviour, motion and startup",
        )
    }
    pub fn console_title_gallery(&self) -> &'static str {
        self.pick("小组件库", "Widget library")
    }
    pub fn console_sub_gallery(&self) -> &'static str {
        self.pick(
            "浏览全部小组件、桌面样式，以及吸附到 Dock 后的样子",
            "Browse every widget, its desktop style and how it looks on the dock",
        )
    }
    pub fn console_about(&self) -> String {
        format!("Glass Home {}", crate::config::VERSION)
    }

    // ---- widgets page ----
    pub fn widget_recycle_title(&self) -> &'static str {
        self.pick("回收站组件", "Recycle Bin widget")
    }
    pub fn widget_recycle_desc(&self) -> &'static str {
        self.pick("桌面玻璃回收站", "Glass recycle bin on the desktop")
    }
    pub fn widget_hint(&self) -> &'static str {
        self.pick(
            "拖动小组件移动位置 · 拖到 Dock 上方或两侧可吸附 · 右键打开菜单",
            "Drag widgets to move them · drop above or beside the dock to attach · right-click for the menu",
        )
    }
    pub fn desk_widgets_manage_hint(&self) -> &'static str {
        self.pick(
            "组件大小、圆角、材质与距底边距离可在「外观 → 小组件」中调整",
            "Scale, corners, material and bottom gap live in Appearance → Widgets",
        )
    }

    // ---- dock page ----
    pub fn dock_opts_title(&self) -> &'static str {
        self.pick("Dock 行为", "Dock behaviour")
    }
    pub fn dock_slider_label(&self, i: usize) -> &'static str {
        match i {
            0 => self.pick("图标大小", "Icon size"),
            1 => self.pick("放大强度", "Magnify"),
            2 => self.pick("Dock 圆角", "Dock corner"),
            3 => self.pick("Dock 材质", "Dock material"),
            4 => self.pick("模糊半径", "Blur radius"),
            _ => self.pick("距底边距离", "Bottom gap"),
        }
    }
    pub fn dock_labels_title(&self) -> &'static str {
        self.pick("悬停显示名称", "Names on hover")
    }
    pub fn dock_autohide_title(&self) -> &'static str {
        self.pick("自动隐藏", "Auto-hide")
    }
    pub fn dock_topmost_title(&self) -> &'static str {
        self.pick("始终显示在最前面", "Always on top")
    }
    pub fn dock_labels_desc(&self) -> &'static str {
        self.pick("悬停图标时显示应用名称", "Show the app name on hover")
    }
    pub fn dock_autohide_desc(&self) -> &'static str {
        self.pick("空闲时滑到边缘，靠近时滑出", "Hide at the edge; reveal on approach")
    }
    pub fn dock_topmost_desc(&self) -> &'static str {
        self.pick("位于普通窗口上方；关闭为桌面层", "Above normal windows; off = desktop layer")
    }
    pub fn dock_hide_taskbar_title(&self) -> &'static str {
        self.pick("隐藏 Windows 原始任务栏", "Hide Windows taskbar")
    }
    pub fn dock_hide_taskbar_desc(&self) -> &'static str {
        self.pick("隐藏系统任务栏；退出程序时恢复", "Hide native taskbar; restored on exit")
    }
    pub fn dock_fullscreen_topbar_title(&self) -> &'static str {
        self.pick("全屏 / 最大化时顶栏", "Top bar in fullscreen")
    }
    pub fn dock_fullscreen_topbar_modes(&self) -> [&'static str; 3] {
        if self.zh {
            ["覆盖", "边缘唤出", "预留空间"]
        } else {
            ["Overlay", "Top reveal", "Reserve"]
        }
    }
    pub fn dock_fullscreen_dock_title(&self) -> &'static str {
        self.pick("全屏时隐藏 Dock 栏", "Hide Dock in fullscreen")
    }
    pub fn dock_fullscreen_dock_desc(&self) -> &'static str {
        self.pick(
            "全屏应用时移开 Dock，鼠标移到屏幕最下方时滑出",
            "Hide the Dock during fullscreen; reveal at the bottom edge",
        )
    }
    pub fn dock_top_bar_title(&self) -> &'static str {
        self.pick("显示顶部状态栏", "Show top status bar")
    }
    pub fn dock_top_bar_desc(&self) -> &'static str {
        self.pick(
            "显示天气、时间日期、系统占用、电量和媒体信息",
            "Show weather, date/time, CPU/RAM, battery and media",
        )
    }
    pub fn dock_top_bar_mode_title(&self) -> &'static str {
        self.pick("顶部状态栏显示方式", "Top status bar mode")
    }
    pub fn dock_top_bar_mode_desc(&self) -> &'static str {
        self.pick(
            "常显 / 置顶 / 自动隐藏（移近屏幕顶边滑出）",
            "Always visible / Always on top / Auto-hide (reveal at top edge)",
        )
    }
    pub fn dock_top_bar_modes(&self) -> [&'static str; 3] {
        if self.zh {
            ["常显", "置顶", "自动隐藏"]
        } else {
            ["Desktop", "Topmost", "Auto-hide"]
        }
    }
    pub fn dock_switcher_hint(&self) -> &'static str {
        self.pick(
            "窗口切换器：Alt + ` 打开，方向键选择，Enter 切换，Esc 取消（不替换系统 Alt+Tab）",
            "Window switcher: Alt + ` open, arrows select, Enter switch, Esc cancel (native Alt+Tab kept)",
        )
    }
    pub fn dock_appearance_hint(&self) -> &'static str {
        self.pick(
            "图标大小、放大、圆角、材质与模糊：外观 → Dock",
            "Icon size, magnify, corners, material, blur: Appearance → Dock",
        )
    }
    pub fn dock_control_center_hint(&self) -> &'static str {
        self.pick(
            "控制中心：点击顶部状态栏最右侧按钮，开关 Wi-Fi、蓝牙、投屏、亮度/音量等",
            "Control Center: click the far-right top-bar button for Wi-Fi, Bluetooth, Cast, brightness/volume and more",
        )
    }
    pub fn dock_show_title(&self) -> &'static str {
        self.pick("在桌面显示 Dock", "Show the dock on the desktop")
    }
    pub fn dock_show_desc(&self) -> &'static str {
        self.pick(
            "关闭后 Dock 隐藏，已固定的应用不会丢失",
            "Hide the dock; your pinned apps are kept",
        )
    }
    pub fn dock_pinned_title(&self, n: usize, max: usize) -> String {
        if self.zh {
            format!("Dock 上的应用（{n}/{max}）")
        } else {
            format!("Apps on the dock ({n}/{max})")
        }
    }
    pub fn dock_add_app(&self) -> &'static str {
        self.pick("应用库", "App Library")
    }
    pub fn dock_page_hint(&self) -> &'static str {
        self.pick(
            "把 .exe 或快捷方式拖到 Dock 上添加 · 按住图标拖动可调整顺序",
            "Drop .exe files or shortcuts onto the dock · drag icons to reorder them",
        )
    }

    // ---- appearance page ----
    pub fn slider_label(&self, i: usize) -> &'static str {
        match i {
            0 => self.pick("材质浓度", "Material"),
            1 => self.pick("模糊半径", "Blur radius"),
            2 => self.pick("圆角", "Corners"),
            _ => self.pick("折射强度", "Refraction"),
        }
    }
    pub fn label_glass_style(&self) -> &'static str {
        self.pick("玻璃风格（全局）", "Glass style (global)")
    }
    pub fn label_card_params(&self) -> &'static str {
        self.pick("卡片参数", "Card parameters")
    }
    pub fn studio_tab_name(&self, i: usize) -> &'static str {
        match i {
            0 => self.pick("回收站卡片", "Recycle Bin"),
            1 => self.pick("Dock 栏", "Dock"),
            2 => self.pick("小组件", "Widgets"),
            _ => self.pick("状态栏", "Top bar"),
        }
    }
    pub fn studio_tab_hint(&self, i: usize) -> &'static str {
        match i {
            0 => self.pick(
                "调整回收站卡片的玻璃材质、模糊半径、圆角与折射强度",
                "Material, blur radius, corner radius and refraction for the recycle bin card",
            ),
            1 => self.pick(
                "调整 Dock 的图标大小、悬停放大、圆角、材质与独立模糊半径",
                "Icon size, hover magnification, corners, material and blur radius for the Dock",
            ),
            2 => self.pick(
                "调整桌面小组件的缩放、圆角、材质、独立模糊半径与网格底边留白",
                "Scale, corners, material, blur radius and the grid's bottom clearance for desktop widgets",
            ),
            _ => self.pick(
                "调整顶部状态栏的圆角、材质浓度与模糊半径（与 Dock、小组件同一套玻璃原理与参数范围，数值独立）；显示内容与显示方式在「Dock 栏」中设置",
                "Corner radius, material density and blur radius for the top bar (same glass pipeline and ranges as Dock/widgets, tuned independently); visibility/mode live on the Dock page",
            ),
        }
    }
    pub fn top_bar_slider_label(&self, i: usize) -> &'static str {
        match i {
            0 => self.pick("圆角", "Corner radius"),
            1 => self.pick("材质浓度", "Material"),
            _ => self.pick("模糊半径", "Blur radius"),
        }
    }
    pub fn label_color_theme(&self) -> &'static str {
        self.pick("颜色与主题（全局）", "Colour & theme (global)")
    }
    pub fn label_theme(&self) -> &'static str {
        self.pick("主题", "Theme")
    }
    pub fn label_accent(&self) -> &'static str {
        self.pick("强调色", "Accent")
    }
    pub fn glass_accent_rim_label(&self) -> &'static str {
        self.pick("主题色玻璃光边", "Theme-coloured glass rim")
    }
    pub fn glass_accent_rim_desc(&self) -> &'static str {
        self.pick(
            "在回收站、桌面小组件与 Dock 气泡等玻璃边缘显示主题色光边",
            "Show the accent-coloured rim around the recycle card, desktop widgets and Dock bubbles",
        )
    }
    pub fn reset_defaults(&self) -> &'static str {
        self.pick("恢复默认外观", "Reset appearance")
    }
    pub fn auto_save_note(&self) -> &'static str {
        self.pick("更改会即时生效并自动保存", "Changes apply live and are saved automatically")
    }

    // ---- system page ----
    pub fn system_behavior_title(&self) -> &'static str {
        self.pick("窗口与行为", "Window & behaviour")
    }
    pub fn system_row_title(&self, i: usize) -> &'static str {
        match i {
            1 => self.pick("实时背景", "Live backdrop"),
            2 => self.pick("平滑过渡动效", "Smooth transitions"),
            3 => self.pick("总在最前", "Always on top"),
            _ => self.pick("开机自启", "Start with Windows"),
        }
    }
    pub fn system_row_desc(&self, i: usize) -> &'static str {
        match i {
            1 => self.pick(
                "开启：60 fps 实时跟随背景，约 1 帧延迟；关闭省电，仅在组件变化时刷新",
                "On: backdrop follows at 60 fps (~1 frame lag); off saves power, refreshes on changes",
            ),
            2 => self.pick(
                "主题与强调色切换时平滑过渡；关闭后立即切换（不影响背景刷新速度）",
                "Animate theme & accent colour changes; off switches instantly (no effect on backdrop speed)",
            ),
            3 => self.pick("始终浮在普通窗口之上", "Keep widgets above normal windows"),
            _ => self.pick(
                "登录 Windows 后自动启动",
                "Launch automatically when you sign in",
            ),
        }
    }
    pub fn label_about(&self) -> &'static str {
        self.pick("关于", "About")
    }
    pub fn about_line1(&self) -> &'static str {
        self.pick(
            "Rust 原生内核 · 实时桌面背景与同步 60 fps 玻璃合成",
            "Native Rust core · live desktop backdrop with vsync-locked 60 fps glass",
        )
    }
    pub fn about_line2(&self) -> &'static str {
        self.pick(
            "回收站、Dock 与设置窗口共享同一套玻璃引擎",
            "Recycle bin, dock and settings share one glass engine",
        )
    }
    pub fn open_config_dir(&self) -> &'static str {
        self.pick("打开配置文件夹", "Open config folder")
    }
    pub fn sys_footer_note(&self) -> &'static str {
        self.pick(
            "所有设置即时生效，并自动保存到本机配置",
            "Every setting applies immediately and is saved to your local config",
        )
    }

    // ---- dock labels & menus ----
    pub fn dock_recycle(&self) -> &'static str {
        self.pick("回收站", "Recycle Bin")
    }
    pub fn dock_this_pc(&self) -> &'static str {
        self.pick("此电脑", "This PC")
    }
    pub fn dock_settings(&self) -> &'static str {
        self.pick("设置", "Settings")
    }
    pub fn dock_console(&self) -> &'static str {
        self.pick("Glass Home 设置", "Glass Home Settings")
    }
    pub fn dock_drop_hint(&self) -> &'static str {
        self.pick("松开以添加到 Dock", "Release to add to the dock")
    }
    pub fn dock_open_item(&self) -> &'static str {
        self.pick("打开", "Open")
    }
    pub fn dock_remove_item(&self) -> &'static str {
        self.pick("从 Dock 移除", "Remove from dock")
    }
    pub fn dock_menu_hide(&self) -> &'static str {
        self.pick("隐藏 Dock", "Hide dock")
    }

    // ---- tray ----
    pub fn tray_open(&self) -> &'static str {
        self.pick("打开回收站", "Open Recycle Bin")
    }
    pub fn tray_empty(&self) -> &'static str {
        self.pick("清空回收站", "Empty Recycle Bin")
    }
    pub fn tray_panel(&self) -> &'static str {
        self.pick("设置…", "Settings…")
    }
    pub fn dock_reveal_item(&self) -> &'static str {
        self.pick("打开文件所在位置", "Open file location")
    }
    pub fn dock_menu_topmost_on(&self) -> &'static str {
        self.pick("始终显示在最前面", "Always on top")
    }
    pub fn dock_menu_topmost_off(&self) -> &'static str {
        self.pick("取消始终置顶", "Stop always on top")
    }
    pub fn dock_menu_autohide_on(&self) -> &'static str {
        self.pick("自动隐藏", "Auto-hide")
    }
    pub fn dock_menu_autohide_off(&self) -> &'static str {
        self.pick("取消自动隐藏", "Stop auto-hide")
    }
    pub fn tray_autostart(&self) -> &'static str {
        self.pick("开机自启", "Start with Windows")
    }
    pub fn tray_center(&self) -> &'static str {
        self.pick("移回屏幕中央", "Move to screen centre")
    }
    pub fn tray_exit(&self) -> &'static str {
        self.pick("退出", "Exit")
    }
    pub fn desk_widgets_title(&self) -> &'static str {
        self.pick("桌面组件", "Desktop widgets")
    }
    pub fn desk_widgets_desc(&self) -> &'static str {
        self.pick("显示在桌面上的小组件，拖动或右键可调整", "Widgets on the desktop; drag or right-click to arrange")
    }
    pub fn desk_size_label(&self) -> &'static str {
        self.pick("组件大小", "Widget size")
    }
    pub fn desk_corner_label(&self) -> &'static str {
        self.pick("组件圆角", "Widget corner")
    }
    pub fn desk_material_label(&self) -> &'static str {
        self.pick("组件材质", "Widget material")
    }
    pub fn desk_blur_label(&self) -> &'static str {
        self.pick("组件模糊", "Blur radius")
    }
    pub fn desk_bottom_label(&self) -> &'static str {
        self.pick("距底边距离", "Bottom gap")
    }
}

fn system_is_chinese() -> bool {
    // LANGID primary language id 4 == Chinese.
    let langid = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
    (langid & 0x3FF) == 4
}

/// Human readable byte size: `17.14 MB`, `968 B`, `1.5 GB`.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let text = format!("{value:.2}");
    let trimmed = if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        text
    };
    format!("{trimmed} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_formatting() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(968), "968 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(17_972_000), "17.14 MB");
        assert_eq!(format_size(2_147_483_648), "2 GB");
    }

    #[test]
    fn english_plurals() {
        let en = Tr { zh: false };
        assert_eq!(en.items_line(1, "1 KB"), "1 item · 1 KB");
        assert_eq!(en.items_line(2, "1 KB"), "2 items · 1 KB");
        assert_eq!(en.drop_release(1), "Release to recycle 1 item");
        let zh = Tr { zh: true };
        assert_eq!(zh.items_line(968, "17.14 MB"), "968 项 · 17.14 MB");
        assert_eq!(zh.drop_release(3), "松开以回收 3 项");
    }
}
