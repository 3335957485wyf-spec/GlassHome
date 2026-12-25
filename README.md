<p align="center">
  <img src="docs/banner.svg" alt="Glass Home — Live glass desktop suite for Windows 11" width="100%">
</p>

<p align="center">
  <img alt="Windows 11" src="https://img.shields.io/badge/Windows-11%20x64-0078D6?logo=windows11&logoColor=white">
  <img alt="Rust 2021" src="https://img.shields.io/badge/Rust-2021-DEA584?logo=rust&logoColor=white">
  <img alt="D3D11" src="https://img.shields.io/badge/Render-D3D11%20%7C%20DirectComposition-16A085">
  <img alt="GPU Live Glass" src="https://img.shields.io/badge/Glass-GPU%20Live%20Pipeline-7ED957">
  <img alt="License MIT" src="https://img.shields.io/badge/License-MIT-2EA44F">
  <a href="https://github.com/3335957485wyf-spec/GlassHome/actions/workflows/release.yml"><img alt="Release workflow" src="https://github.com/3335957485wyf-spec/GlassHome/actions/workflows/release.yml/badge.svg"></a>
  <a href="https://3335957485wyf-spec.github.io/GlassHome/"><img alt="Official Website" src="https://img.shields.io/badge/Website-3335957485wyf--spec.github.io%2FGlassHome-7ED957?logo=googlechrome&logoColor=white"></a>
</p>

> **Glass Home 1.0.1** 是一套用 Rust 从零编写的 Windows 11 实时毛玻璃桌面套件：回收站卡片、14 种桌面小组件、Dock、顶部状态栏、Atrium 风格控制中心与应用库，共享同一条 **D3D11 + DirectComposition 实时玻璃渲染管线**。它不是静态壁纸叠加，而是把桌面像素实时抓取、反混合、模糊、折射与着色，再以原生合成窗口呈现。

<p align="center">
  <img src="docs/images/hero.jpg" alt="Glass Home desktop overview" width="100%">
</p>

---

## 设计美学 · Aesthetics

| 维度 | 设计语言 |
| --- | --- |
| **玻璃材质** | 同一套物理启发的玻璃着色模型覆盖卡片、Dock、小组件、状态栏与弹层：实时背景模糊、边缘折射、内描边、柔和顶部高光与自适应墨色（自动根据背景明暗切换文字极性）。大模糊半径时 CPU 与 GPU 管线统一先做 **4× 预滤波（链式两次 2× 降采样）再跑三次盒式高斯**，文字与图标的轮廓被彻底化成柔和色块，不再出现「文字描边透出」。支持 **晶体 / 薄雾** 两种玻璃风格（原极光效果已彻底移除，旧配置自动迁移到晶体）。 |
| **克制的光** | 移除左上角斜向高光条纹与极光流动，保留低饱和主题色光边；主题色光边可全局开关。默认「青柠」强调色，另有 6 组精选配色，亮/暗主题与强调色全局联动。 |
| **几何与排版** | 大圆角胶囊与超椭圆气质，统一的 4/8/12px 栅格与留白；数字时钟使用高对比粗体，辅助信息退后为次级墨色；桌面组件网格与状态栏左右边缘严格对齐。 |
| **图标体系** | 全部界面小图标采用开源 **Lucide**（ISC）24px 网格线性图标，以 128px alpha mask 内嵌、按主题色实时着色，风格一致、无手绘拼凑感。 |
| **动效节奏** | 全部运动由固定子步长的阻尼弹簧驱动：Dock 悬停放大、图标弹跳、面板淡入淡出、窗口切换器与小组件吸附滑行都遵循同一套物理参数；开始菜单应用网格为**无极滚动**（滚轮/拖拽、惯性、上下越界回弹），日历支持左右翻月与日期选择。弹层淡入淡出使用预乘 alpha 烘焙（DWM 不忽略逐像素透明），稳定 60fps。 |
| **细节体验** | Dock 预览停留 170ms 防闪烁、离开 140ms 宽限；桌面浅色/深色自动切换；全屏时顶部状态栏可在「覆盖 / 边缘唤出 / 预留空间 / 全屏保持」四种行为间切换，其中**全屏保持**让状态栏常驻顶栏、窗口自动贴到其下方；Dock 边缘唤出以锁存与固定保持区消除临界抖动；任务胶囊用绿色进度条与完成对勾融入整体玻璃语言。 |

---

## 核心功能 · Features

### 回收站卡片
- 桌面玻璃回收站：拖入文件即移入回收站，支持清空确认、尺寸切换、悬停操作与数量/容量展示。
- 可自由放置或磁吸到 Dock 上方/左右两侧，与 Dock 气泡共享圆角与玻璃材质。
- 支持从文件收纳盒直接拖入回收站（OLE 拖放，私有格式识别本应用拖放源）。

### 14 种桌面小组件
时钟、数字时钟、日历、系统占用、网络、蓝牙、电量、天气、音乐、照片、备忘、提醒事项、**文件收纳盒（DeskFiles）**、**应用收纳盒（DeskApps）**。
- 网格拖放、磁吸对齐、实时让位预览、吸附到 Dock 成为圆形气泡；Dock 气泡可拖到上方或左右排列。
- 文件收纳盒支持多个独立实例、文件夹切换、图标/列表视图、排序与类型筛选、内联重命名、右键文件菜单、鼠标左键橡皮筋框选多选、拖出文件（真实移动而非复制）。
- 桌面组件只允许从顶部边缘/标题条拖动整体，内容区域用于操作与框选；全屏时严格位于应用窗口之下，不会置顶泄漏。

### Dock
- 最多固定 30 个应用，超宽自动缩小图标；运行中应用自动入 Dock，固定/运行图标间以等距小竖线分隔。
- 前台应用横线指示、后台运行圆点、任务进度/完成亮点徽标。
- 悬停缩略图预览：后台 `PrintWindow` 抓取窗口画面，停留 170ms 出现，原地切换不重建窗口；多窗口右键菜单可单独关闭。
- 可选隐藏 Windows 原生任务栏，并启动独立 watchdog 守护进程；主程序退出、崩溃或被强杀时立即恢复原生任务栏。

### 顶部状态栏（学习 Atrium 任务栏的交互）
- **Atrium 风格入口**：左侧依次为 **开始**（打开自绘 Atrium 风格开始菜单）、**启动台**（打开应用库）、**搜索**（打开应用库搜索框）、天气胶囊与任务胶囊；中间时间/日期/农历；右侧控制中心、**通知铃铛**（未读数量徽标，点击打开通知中心并标记已读）、隐藏托盘入口、媒体、电池、**蓝牙实时开关状态**、**Wi-Fi 当前连接名称（SSID）** 与系统占用。底部 Dock 保持原样。
- **自绘开始菜单**：参考 Atrium 开源实现用 Rust 重写——独立玻璃面板 + 底部胶囊；9 列连续应用网格（优先显示 Dock 固定应用），**无极滚动**：滚轮带惯性、按住拖拽跟手、滚动到顶/底有阻尼回弹，视口裁剪并显示滚动条；原生 EDIT 搜索框支持中文输入法与即时过滤；「全部应用」切换 A–Z 字母分组列表（同样无极滚动）；底部胶囊含账户头像、Wi-Fi、音量、电量、托盘与电源；电源按钮展开 锁定 / 睡眠 / 关机 / 重启 / 注销 面板。点击面板外或第 2 次 `Esc` 关闭。面板与托盘/控制中心共用后台**实时玻璃**线程：约 18fps 跟随真实桌面、静态时用原始抓屏粗块门控跳过反混合开销。
- **真实系统托盘宿主**：在独立线程创建隐藏的 `Shell_TrayWnd` 托盘宿主，直接接收应用的 `Shell_NotifyIcon`（图标位图、提示文字、回调消息与协议版本），同时把每次调用原样转发给 Explorer。面板中点击图标向应用发送标准左键回调；**右键直接弹出应用自己的原生菜单**，不显示替代菜单、不移动鼠标、不切换前台窗口。
- **任务胶囊**：实时扫描应用窗口标题与原生进度条，展示下载/上传/安装/更新/复制/压缩/解压/传输进度（如 `下载中 45% · Chrome`）与约 12 秒的完成提醒（如 `✓ 下载完成 · Chrome`、`已移入回收站 N 项`）；支持多任务切换与点击清除。任务完成与提醒事件同时写入通知中心（最多保留 30 条，最近在前）。
- **更顺手的自动隐藏呼出**：四种触发方式可在设置中选择——顶部边缘 / 左上角 / 右上角（默认）/ 左右两角。热角模式下只有鼠标移到角落小区域并停留约 180ms 才滑出，不再因日常点击屏幕顶部中央而误触；滑出后在顶部区域或热角内保持展开，离开即收起。
- 三种显示模式：桌面常显 / 置顶常显 / 自动隐藏；全屏/最大化应用下可选 **覆盖 / 边缘唤出 / 预留空间 / 全屏保持** 四种行为。**全屏保持**同时保持状态栏置顶显示并注册 AppBar 工作区：最大化窗口贴在状态栏下方，忽略工作区的无边框全屏应用上方仍保留状态栏（如截图场景）。
- 圆角、材质浓度、模糊独立可调；材质与 Dock/小组件同源。
- 点击天气/时间/系统/电池/媒体分别弹出专属详情面板（天气、日历、系统、电池、媒体控制），点击铃铛打开通知中心面板。**日历面板**支持上/下月左右翻页、滚轮翻月、「今天」回到当月、点击日期选中、农历/节气/节日两行标注，星期与日期不一致时给出提示。

### 控制中心、应用库与系统集成
- **Atrium 风格控制中心**：Wi-Fi/蓝牙磁贴直接显示当前 SSID、已连接/未连接与蓝牙开关状态（点击一键直达系统设置）、投屏、台前调度、深色模式、通知、截图、隐藏桌面图标、显示器亮度与音量滑块。
- **应用库**：分类启动器、固定到 Dock、以管理员身份运行、打开文件位置等右键操作。
- **隐藏托盘面板**：自绘毛玻璃面板列出系统托盘应用图标，优先来自真实托盘宿主（实时位图）；尚未被宿主捕获的旧图标回退到注册表发现并保留应用内菜单。悬停显示名称提示，左右键行为随图标来源切换。
- **`Alt + ` 窗口切换器**：方向键选择、`Enter` 切换、`Esc` 取消，不替换系统 `Alt + Tab`。
- **设置控制台（全新改版，六页）**：左侧柔和主题色渐变侧栏，按「外观 / 界面 / 更多」分组导航（外观、桌面组件、状态栏、Dock 栏、小组件库、系统），底部显示「实时生效 · 自动保存」状态卡；右侧固定**实时预览**栏随当前页面与设置同步变化（状态栏开关反映到迷你状态栏、Dock 页显示迷你 Dock 与真实图标、外观页显示玻璃材质样张与强调色、桌面页显示回收站与组件磁贴、系统页显示迷你状态栏）。页面按逻辑重排：桌面组件页回收站尺寸 + 组件总开关；状态栏页触发方式 + 13 项元素开关（两列 7 行，手机/紧凑布局不溢出）；Dock 页显示/行为/全屏顶栏四模式/底边距离/状态栏显示方式/固定应用分页管理；外观页玻璃风格/卡片参数/主题强调色/主题色光边/恢复默认；系统页实时背景、平滑过渡、总在最前、开机自启与关于。所有开关、分段控件、滑块、悬停高亮、分段滑块动画 60fps 即时生效并自动持久化。

---

## 界面一览 · Gallery

<table>
  <tr>
    <td width="50%"><img src="docs/images/settings-appearance.jpg" alt="Appearance settings"></td>
    <td width="50%"><img src="docs/images/widget-gallery.jpg" alt="Widget gallery"></td>
  </tr>
  <tr>
    <td align="center"><sub>外观设置：玻璃风格、材质/模糊/圆角/折射与主题强调色</sub></td>
    <td align="center"><sub>小组件库：全部 14 种组件、桌面样式与 Dock 吸附预览</sub></td>
  </tr>
</table>

<table>
  <tr>
    <td width="42%"><img src="docs/images/control-center.jpg" alt="Atrium style Control Center"></td>
    <td width="58%">
      <img src="docs/images/status-bar.jpg" alt="Top status bar" width="100%"><br><br>
      <img src="docs/images/dock.jpg" alt="Dock with pinned bubbles" width="100%">
    </td>
  </tr>
  <tr>
    <td align="center"><sub>控制中心：统一磨砂材质与光感状态表达</sub></td>
    <td align="center"><sub>顶部状态栏与 Dock：实时背景玻璃、胶囊气泡与任务进度</sub></td>
  </tr>
</table>

---

## 技术架构 · Engineering

```text
                 ┌──────────────────── GPU Live Glass Pipeline ────────────────────┐
  Desktop pixels │  GDI grabber  ──►  delta upload  ──►  self-unblend (frame ring)  │
  (screen)       │                                   │                            │
                 │                                   ▼                            │
                 │   hole fill  ◄──  adaptive ink   ──► GPU blur ──► glass.hlsl    │
                 │                                                     │          │
                 │   UI overlay (tiny-skia → texture) ──► composite ──► DirectComposition
                 └─────────────────────────────────────────────────────────────────┘
```

### 1. 实时玻璃渲染管线（GPU 主路径）
- **`src/gfx/gpu/`**：完整 D3D11 + DirectComposition 管线。窗口使用 `WS_EX_NOREDIRECTIONBITMAP`，通过 `Presenter` 双缓冲交换链直接提交合成纹理，无传统 GDI 重绘闪烁。
- **后台抓屏线程 `grabber.rs`**：按目标矩形（卡片、Dock、状态栏、每个桌面组件一个槽位）循环 GDI 抓屏，只上传变化矩形；桌面组件共享相邻区域抓取以降低带宽。
- **自反混合 `capture.rs` + `capture.hlsl`**：抓屏会包含本应用自己的半透明窗口。管线保存最近呈现帧的环形缓冲（ring），在新抓取的屏幕上做 GPU 反混合还原窗口后的真实桌面，再做空洞修补；随后经过 GPU 模糊与 **`glass.hlsl`** 玻璃着色器（折射、圆角、边缘光、材质浓度、主题色 tint），最后叠加 UI 纹理。
- **不闪烁的关键工程**：沿用「呈现帧 ring + 位置标记」处理窗口移动；Dock 动画期间 `defer_publish` 只消费增量上传、推迟反混合发布，静止后再用与当前画面帧一致的抓屏发布，避免图标后方白色光环；状态栏抓屏矩形固定在顶部静止锚点，窗口滑动时 ring 仍跟踪真实位置，因此唤出过程不会出现白色 fallback 闪帧。
- **低内存占用**：反混合的误差/变化掩码使用 RGBA16F（误差在着色器内 1/4 缩放、读取统计时还原），并复用两个未选中的候选估计作为补洞 ping-pong 缓冲，不再保留独立 fill 纹理；抓屏上传直接把 `0xAARRGGBB` 字缓冲按 BGRA 字节提交，GPU 合成窗口释放分层窗口的 GDI DIB 与 BGRA 缓冲。在 2560×1600 @150% 缩放、7 个桌面组件 + 3 个 Dock 固定应用的实测配置下，GPU 专用显存由 257 MB 降至 179 MB，工作集由 275 MB 降至 205 MB，提交内存由 473 MB 降至 329 MB。
- **CPU 降级路径**：GPU 不可用或连续报错时自动回退到 `render/glass_fx.rs` + `glass/capture.rs` + 分层窗口（tiny-skia 软件渲染），保证功能可用。
- **弹层实时玻璃 `render/live_glass.rs`**：开始菜单、隐藏托盘面板与控制中心由独立工作线程驱动——每 55ms 抓取面板矩形、用最近呈现帧反混合自身、经共享 `BlurCache`（4× 预滤波高斯）模糊并执行 `paint_glass` 生成整层玻璃，再交回 UI 线程只合成文字/图标（悬停、滚动、滑块保持 60fps 重绘缓存玻璃层）。工作线程先比较**原始抓屏**的 16×16 块签名作为廉价门控，静止时完全跳过昂贵的反混合与模糊；打开前隐藏被遮挡的 GPU 桌面组件以保证抓屏干净。大模糊半径下 CPU 与 GPU 预滤波路径按链式 2× 降采样实现并保持像素级一致。

### 2. 窗口、层级与系统集成
- **桌面组件层级**：`sys/stacking.rs` 通过哨兵窗口、topmost floor 与 WinEvent 钩子计算 z-order 计划；普通桌面组件始终位于壁纸之上、应用窗口之下；Show Desktop 时临时提升；全屏应用下不置顶泄漏。
- **全屏检测与边缘唤出**：`sys/fullscreen.rs` 基于前景窗口矩形与显示器矩形判断真全屏；顶部状态栏与 Dock 使用「触边锁存 + 固定保持区」机制——只有屏幕最顶/最底一行触发，随后在固定几何区域（而非随动画移动的窗口位置）内保持，消除一上一下的临界抖动。全屏顶栏四模式：`Overlay` 浮在全屏应用上方、`AutoHide` 触顶唤出、`Reserve` 预留工作区并在真全屏时让位、`Docked`（全屏保持）同时置顶常显与预留工作区。
- **工作区预留**：`sys/appbar.rs` 在「预留空间 / 全屏保持」模式向系统注册 AppBar 工作区（`4px + 状态栏高 + 3px`），最大化/分屏应用自动停在状态栏下方；全屏退出或模式切换时自动注销并恢复原工作区。
- **原生任务栏隐藏**：`sys/taskbar.rs` 隐藏 `Shell_TrayWnd` / `Shell_SecondaryTrayWnd`，由独立 `--taskbar-watchdog` 进程守护；主进程 panic hook、退出与异常终止都会恢复任务栏。
- **OLE 拖放**：`sys/dnd.rs` 同时实现 `IDropSource` 与 `IDropTarget`；文件收纳盒拖出使用 `CF_HDROP` + `Preferred DropEffect=MOVE` + 私有剪贴板格式 `GlassHome.ShelfDrag`，拖到桌面/资源管理器/回收站都按移动语义处理。
- **窗口与媒体数据**：`sys/window_list.rs` 后台窗口观察器（标题、进程、UWP 真实进程解析、标准进度条读取），为 Dock 磁贴、预览与状态栏任务胶囊提供数据；另有 SMTC 媒体信息、系统资源监控、`sys/netinfo.rs` 后台 Wi-Fi/蓝牙状态轮询（WLAN API 读取当前连接 SSID，WinRT `Windows.Devices.Radios` 读取蓝牙射频开关并带注册表回退）、农历与天气缓存。

### 3. 自绘 UI 与动效引擎
- **`src/render/`**：卡片、Dock、控制中心、顶部面板、托盘面板、应用库、窗口切换器、设置控制台、菜单与状态栏全部自绘；几何布局与命中测试共享同一 `plan/layout` 结果，绘制区域与可点击区域一致。
- **`src/widgets/`**：14 种小组件正面绘制、Dock 气泡紧凑面、连接光效与圆角缩略图；`Canvas` 统一裁剪、圆角、渐变与文本排版。
- **`src/anim.rs`**：阻尼弹簧采用 240Hz 固定子步长积分，任意帧率下轨迹一致；交互动画按 60fps 节流呈现，后台空闲时只做必要的截屏与数据刷新。

---

## 快速开始 · Quick Start

### 下载
- [**GlassHome.exe**](https://github.com/3335957485wyf-spec/GlassHome/releases/latest/download/GlassHome.exe) — 单文件便携版（Windows 11 x64，无需安装）
- [**glass-home-1.0.1.zip**](https://github.com/3335957485wyf-spec/GlassHome/releases/latest/download/glass-home-1.0.1.zip) — 便携包（`GlassHome.exe` + `README.md` + `LICENSE`）

系统要求：Windows 11 x64；支持 Direct3D 11 / DirectComposition 的显卡可获得完整体验（GPU 不可用时自动回退 CPU 渲染）。配置、日志与天气缓存保存在 `%LOCALAPPDATA%\GlassHome\`，不写入程序目录。

### 常用操作
- 右键回收站卡片 / Dock / 状态栏 / 桌面组件可打开对应菜单。
- 状态栏最右侧按钮打开控制中心；左侧开始键打开自绘 Atrium 风格开始菜单，启动台键打开应用库，搜索键打开应用库并聚焦搜索；Wi-Fi/蓝牙块打开控制中心；铃铛打开通知中心；上箭头打开隐藏托盘面板（右键图标弹出应用原生菜单）；点击天气、时间、系统、电池、媒体块打开详情面板。
- 状态栏设为自动隐藏时：把鼠标移到右上角（或设置中改选的左上角/顶部边缘）停留约 0.18 秒即可滑出。
- 全屏/最大化应用时希望顶栏一直可见且窗口不压住它：在「设置 → Dock 栏 → 全屏 / 最大化时顶栏」选择 **全屏保持**（默认是「边缘唤出」）。
- <kbd>Alt</kbd> + <kbd>`</kbd> 呼出窗口切换器；<kbd>Esc</kbd> 关闭弹层。
- 设置入口：Dock 中的 Glass 图标、托盘菜单或卡片菜单。

---

## 从源码构建 · Build

```powershell
cargo clippy --all-targets
cargo test
cargo build --release

# 将任务栏图标嵌入可执行文件（需要 Python 3）
python tools\embed_icon.py target\release\GlassHome.exe assets\taskbar.ico dist\GlassHome.exe

Compress-Archive -Path dist\GlassHome.exe, dist\README.md, dist\LICENSE `
  -DestinationPath dist\glass-home-1.0.1.zip -Force
```

### 自动发布 · GitHub Actions

`.github/workflows/release.yml` 监听推送的 `vX.Y.Z` 标签（tag）：在 `windows-latest` 上校验标签与 `Cargo.toml` 的 `version` 一致后，自动执行 `cargo build --release --locked`、嵌入 `assets/taskbar.ico`、打包 `GlassHome.exe` + `glass-home-X.Y.Z.zip` 与 `SHA256SUMS.txt`，并创建附带全部产物的 GitHub Release（同时上传一份 Actions artifact）。

```powershell
# 先把 Cargo.toml 的 version 改成 X.Y.Z 并提交到 main
git tag vX.Y.Z
git push origin vX.Y.Z
```

### 工程结构
```text
src/
  main.rs / app.rs      应用生命周期、窗口管理与交互状态机
  anim.rs               阻尼弹簧与缓动
  config.rs / theme.rs  配置、主题与强调色
  gfx/                  tiny-skia 画布、文本、图标与 GPU 管线
    gpu/                D3D11 设备、抓屏、反混合、玻璃着色器、DirectComposition
  glass/                CPU 降级管线与共享抓屏/模糊/反混合
  render/               各界面纯绘制与布局（卡片、Dock、状态栏、控制中心…）
  sys/                  Win32 集成：窗口、层级、托盘、全屏、OLE、任务栏守护…
  widgets/              14 种桌面组件与 Dock 气泡绘制
assets/                 品牌图标、任务栏图标与 Lucide 图标掩码
docs/                   README 横幅与界面截图
tools/                  图标嵌入与生成脚本
```

### 质量验证
- **262 项**单元与集成测试通过（布局几何、颜色/绘制、抓屏反混合、CPU/GPU 4× 预滤波模糊一致性、状态栏新元素与热角/通知/状态栏设置页布局、开始菜单连续滚动/视口裁剪/越界回弹、日历翻月/日期格/农历标注、托盘宿主 wire 结构与回调协议、控制中心与设置页新布局、配置校验、全屏四模式判定等）
- `cargo clippy --all-targets` 无警告
- 实机验证覆盖：高 DPI（150%）、GPU 实时玻璃、CPU 4× 预滤波模糊（无文字轮廓）、开始菜单/托盘/控制中心实时背景（静态时原始抓屏块门控零重渲染）、开始菜单滚轮/拖拽无极滚动与越界回弹、日历左右翻月/今天/日期选择/农历节气、全屏保持模式（最大化窗口贴在状态栏下方、无边框全屏上状态栏仍置顶）、全新设置控制台六页与实时预览、自绘开始菜单搜索/全部应用/电源/中文输入法、真实托盘宿主原生右键菜单、启动台/搜索/通知/Wi-Fi SSID/蓝牙状态、设置页状态栏开关、拖拽回收/拖出移动、多实例文件收纳盒、任务进度与完成提醒

---

## 许可 · License

本项目采用 [MIT License](LICENSE)。界面图标来自 [Lucide](https://lucide.dev)（ISC License）。字体使用系统安装的 MiSans / Microsoft YaHei UI（不随程序分发）。顶部栏交互、自绘开始菜单与系统托盘宿主的设计与协议逻辑参考了开源项目 [Atrium Desktop](https://github.com/wynter-yaxley/atrium-desktop)（MIT License），并以 Rust 在本项目中独立实现。
