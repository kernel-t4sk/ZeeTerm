//! 界面设置的持久化：主题、字号、行高、光标样式。
//!
//! 设置写在数据目录下的 `ui-settings.json`；文件缺失或损坏时按默认值启动，
//! 不阻塞界面。写入先写临时文件再改名，避免中途崩溃留下半截 JSON。

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::highlight::HighlightRule;
use crate::translucency::{OPACITY_DEFAULT, WindowBackdrop};
use crate::typography::UiTextSize;

// 范围和默认值取 0.2.14 的设置（`stores/settings.ts` 的默认值、设置页滑块的范围，同步校验也是这个范围）。
pub const MIN_FONT_SIZE: f32 = 10.0;
pub const MAX_FONT_SIZE: f32 = 24.0;
pub const MIN_LINE_HEIGHT: f32 = 1.0;
pub const MAX_LINE_HEIGHT: f32 = 1.6;
pub const DEFAULT_FONT_SIZE: f32 = 12.0;
pub const DEFAULT_LINE_HEIGHT: f32 = 1.3;
/// 回滚行数：1000～100000，默认 10000；设置页滑块的步长是 1000。上限是硬的——回滚按行占内存，
/// 不能让一个设置值把它撑到没边。
pub const MIN_SCROLLBACK: usize = 1_000;
pub const MAX_SCROLLBACK: usize = 100_000;
pub const DEFAULT_SCROLLBACK: usize = 10_000;
pub const SCROLLBACK_STEP: usize = 1_000;
/// 终端字体栈（CSS 写法，逗号隔开，靠前的优先）。GPUI 一次只认一个字体名，所以实际用的是栈里
/// 第一个本机装了的（见 `fonts`），一个都没有就退回主题自带的等宽字体。
#[cfg(windows)]
pub const DEFAULT_FONT_FAMILY: &str = "JetBrains Mono, Cascadia Mono, Consolas, monospace";
/// Linux 上没有 Cascadia / Consolas：JetBrains Mono 之后依次是发行版常见的等宽字体，最后交给 `monospace`。
/// 已经保存的字体栈不会被改写，只有全新安装（或点了「恢复默认」）才用这个默认值。
#[cfg(not(windows))]
pub const DEFAULT_FONT_FAMILY: &str =
    "JetBrains Mono, DejaVu Sans Mono, Noto Sans Mono, Liberation Mono, Ubuntu Mono, monospace";
/// 字体栈最长这么多个字符（同步校验的上限）。
pub const MAX_FONT_FAMILY_CHARS: usize = 200;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CursorShape {
    Block,
    /// 新装默认（V2-U32）；已经存过设置的用户保持自己存下的值。
    #[default]
    Underline,
    /// 竖线（0.2.14 的 `bar`）。
    Bar,
}

/// 括号粘贴：自动跟随远端终端模式，或强制开/关。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BracketedPaste {
    #[default]
    Auto,
    On,
    Off,
}

/// 括号粘贴三态在设置页上的名字。
#[derive(Clone, Copy, Debug)]
enum BracketedMsg {
    Auto,
    On,
    Off,
}

impl crate::i18n::Msg for BracketedMsg {
    fn zh(&self) -> &'static str {
        match self {
            Self::Auto => "自动",
            Self::On => "开",
            Self::Off => "关",
        }
    }

    fn en(&self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::On => "On",
            Self::Off => "Off",
        }
    }
}

impl BracketedPaste {
    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::On,
            Self::On => Self::Off,
            Self::Off => Self::Auto,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => crate::i18n::t(BracketedMsg::Auto),
            Self::On => crate::i18n::t(BracketedMsg::On),
            Self::Off => crate::i18n::t(BracketedMsg::Off),
        }
    }

    /// 远端终端是否已经开了括号粘贴。
    pub fn wraps(self, terminal_mode: bool) -> bool {
        match self {
            Self::Auto => terminal_mode,
            Self::On => true,
            Self::Off => false,
        }
    }
}

/// 文件面板默认开在哪（「设置 → 文件传输 → 文件面板 → 打开位置」）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SftpOpenIn {
    /// 终端右侧并排（停靠面板）。
    #[default]
    Dock,
    /// 主窗口里的新标签页。
    Tab,
    /// 独立的文件窗口。
    Window,
}

/// 「打开位置」是并排（停靠）时，文件面板放在哪（「设置 → 文件传输 → 文件面板 → 停靠位置」，V2-U46）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SftpDockSide {
    /// 终端右侧的双栏文件面板（出厂默认，和以前一样）。
    #[default]
    Right,
    /// 左侧边栏里的单栏文件列表（边看终端边用的紧凑模式）。
    Sidebar,
}

/// 文件视图里本地栏和远端栏怎么排。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SftpLocalLayout {
    /// 视图够宽左右排，否则上下排。
    #[default]
    Auto,
    /// 左边本地、右边远端。
    Side,
    /// 上面本地、下面远端。
    Stacked,
}

/// 新开文件视图时，本地栏从哪个目录开始。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SftpLocalDir {
    /// Windows 的「下载」文件夹。
    #[default]
    Downloads,
    /// 这台主机上次用到的本地目录。
    Last,
    /// 用户自己选的目录（[`UiSettings::sftp_local_dir_custom`]）。
    Custom,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiSettings {
    /// 深色主题；`follow_system` 开着时只当作读不到系统值时的回退（新装默认深色）。
    pub dark: bool,
    /// 跟随系统主题（V2-U17 起新装默认开）；`dark` 作为读不到系统值时的回退。
    pub follow_system: bool,
    /// 浅色、深色各用哪个皮肤（`app_theme::SKINS` 的 id）。
    pub skin_light: String,
    pub skin_dark: String,
    /// 终端配色：`skin` = 跟随皮肤（默认），或某个皮肤的 id。
    pub terminal_theme: String,
    /// 终端背景不透明度（V2-U60），百分数 50～100、步长 5，默认 100（窗口保持不透明，和没有这个功能时一样）。
    /// 缺失 / 不是数字 / 超出范围按 100，不连累别的设置（见 [`lenient_terminal_opacity`]）。本机设置，不进同步：
    /// 透不透、透出什么取决于这台电脑的系统和桌面。
    #[serde(deserialize_with = "lenient_terminal_opacity")]
    pub terminal_opacity: u8,
    /// 不透明度低于 100% 时窗口用的背景效果：模糊 / 透明 / Mica。缺失 / 读不懂按这台电脑的默认
    /// （Windows 11 是 Mica，其他是模糊，见 [`WindowBackdrop::platform_default`]）。本机设置，不进同步。
    #[serde(deserialize_with = "lenient_window_backdrop")]
    pub window_backdrop: WindowBackdrop,
    /// 界面字号三档（只管界面文字，终端字号是下面的 `font_size`）。老文件没有这个字段、值读不懂、
    /// 类型不对时只有它退回「标准」，不连累别的设置（见 [`lenient_ui_text_size`]）。
    #[serde(deserialize_with = "lenient_ui_text_size")]
    pub ui_text_size: UiTextSize,
    /// 终端字体栈，见 [`DEFAULT_FONT_FAMILY`]。
    pub font_family: String,
    pub font_size: f32,
    pub line_height: f32,
    /// 回滚行数（新开的和已开的窗格都用它）。
    pub scrollback: usize,
    /// 在备用屏幕（`screen` / `tmux` / `less` 等全屏程序）里也保留顶部滚出的历史以便上滑与搜索。
    /// 默认开；缺失 / 坏值按「开」（见 [`lenient_true`]）。
    #[serde(deserialize_with = "lenient_true")]
    pub alt_screen_scrollback: bool,
    pub cursor: CursorShape,
    /// 光标闪烁（0.2.14 `terminal_cursor_blink`，默认开）。
    pub cursor_blink: bool,
    /// 焦点进终端时自动切到英文输入（0.2.14 `terminal_ime_english`，默认开）。
    pub ime_english: bool,
    /// 选中即复制。
    pub copy_on_select: bool,
    /// 右键直接粘贴。新用户默认关：关着时右键弹终端菜单（V2-U25）；在链接上右键不论开关都弹链接菜单。
    pub right_click_paste: bool,
    /// 允许远端程序用 OSC 52 往本机剪贴板写入（V2-U51）：Codex、vim、tmux 的复制靠它。只写不读，远端读不到本机剪贴板。
    /// 默认开；缺失 / 坏值按「开」（见 [`lenient_true`]）。本机设置，不进同步。
    #[serde(deserialize_with = "lenient_true")]
    pub osc52_write: bool,
    /// 多行粘贴先确认。
    pub confirm_multiline: bool,
    /// 高亮总开关。
    pub highlight_enabled: bool,
    /// 终端右上角显示延迟徽标（SSH 往返 / Telnet 的 TCP 连接）。默认开；关着时也不发测量请求。
    pub show_latency: bool,
    /// 手动关闭正在使用的连接（标签 / 分屏窗格 / 独立终端窗口）前先确认（V2-U44）。默认开；
    /// 老文件没有这个字段、值不是布尔时按「开」，不连累别的设置（见 [`lenient_true`]）。
    #[serde(deserialize_with = "lenient_true")]
    pub confirm_close_tab: bool,
    /// SSH 会话意外断开时自动重新连接（V2-U44）。默认开；缺失 / 坏值同样按「开」。
    #[serde(deserialize_with = "lenient_true")]
    pub auto_reconnect: bool,
    /// 终端窗格左侧显示行号栏（V2-U49）。默认关；缺失 / 坏值（不是布尔）一律按关，不连累别的设置
    /// （见 [`lenient_false`]）。
    #[serde(deserialize_with = "lenient_false")]
    pub show_line_numbers: bool,
    /// 终端窗格左侧显示时间戳栏（每行第一次收到输出的本机时间 `HH:MM:SS`）。默认关，坏值同上。
    #[serde(deserialize_with = "lenient_false")]
    pub show_timestamps: bool,
    /// 在终端里标出 AI 执行的命令（V2-U50）：命令回显前一行开头标记、输出后一行退出码和耗时，只在本地显示。
    /// 默认开；关掉时终端显示和以前完全一样。缺失 / 坏值按「开」（见 [`lenient_true`]）。
    #[serde(deserialize_with = "lenient_true")]
    pub mark_ai_commands: bool,
    /// 启动时直接隐藏到托盘。
    pub start_hidden: bool,
    /// 高亮规则；`None` 表示用默认那一组。
    pub highlight_rules: Option<Vec<HighlightRule>>,
    /// 括号粘贴模式。
    pub bracketed_paste: BracketedPaste,
    /// 界面语言偏好：`system` / `zh` / `en`。没选过（全新安装、老设置文件里没有这个字段）
    /// 一律跟随系统：系统主语言是中文（简体、繁体都算）用中文，其他语言一律英文。
    pub language: String,
    /// 「文件传输 → 文件面板」：快捷键 / 标题栏「文件」默认把文件视图开在哪。
    pub sftp_open_in: SftpOpenIn,
    /// 新开的文件视图显示本地栏吗（视图里的「本地」按钮只管当前这一个视图，不改这里）。
    pub sftp_show_local: bool,
    /// 本地栏和远端栏的排列。
    pub sftp_local_layout: SftpLocalLayout,
    /// 本地栏的起始目录来源。
    pub sftp_local_dir: SftpLocalDir,
    /// [`SftpLocalDir::Custom`] 用的目录；空 = 还没选。
    pub sftp_local_dir_custom: String,
    /// 新开的文件视图默认「跟随终端目录」。
    pub sftp_follow_cwd: bool,
    /// 并排时文件面板放在终端右侧还是左侧边栏（V2-U46）。老文件缺字段、值写错时按「右侧」，
    /// 不连累别的设置（见 [`lenient_sftp_dock_side`]）。
    #[serde(deserialize_with = "lenient_sftp_dock_side")]
    pub sftp_dock_side: SftpDockSide,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            dark: true,
            follow_system: true,
            skin_light: crate::app_theme::DEFAULT_LIGHT_SKIN.to_owned(),
            skin_dark: crate::app_theme::DEFAULT_DARK_SKIN.to_owned(),
            terminal_theme: crate::app_theme::DEFAULT_TERMINAL_THEME.to_owned(),
            terminal_opacity: OPACITY_DEFAULT,
            window_backdrop: WindowBackdrop::platform_default(),
            ui_text_size: UiTextSize::Normal,
            font_family: DEFAULT_FONT_FAMILY.to_owned(),
            font_size: DEFAULT_FONT_SIZE,
            line_height: DEFAULT_LINE_HEIGHT,
            scrollback: DEFAULT_SCROLLBACK,
            alt_screen_scrollback: true,
            cursor: CursorShape::default(),
            cursor_blink: true,
            ime_english: true,
            copy_on_select: false,
            right_click_paste: false,
            osc52_write: true,
            confirm_multiline: true,
            highlight_enabled: true,
            show_latency: true,
            confirm_close_tab: true,
            auto_reconnect: true,
            show_line_numbers: false,
            show_timestamps: false,
            mark_ai_commands: true,
            start_hidden: false,
            highlight_rules: None,
            bracketed_paste: BracketedPaste::Auto,
            language: "system".to_owned(),
            sftp_open_in: SftpOpenIn::Dock,
            sftp_show_local: true,
            sftp_local_layout: SftpLocalLayout::Auto,
            sftp_local_dir: SftpLocalDir::Downloads,
            sftp_local_dir_custom: String::new(),
            sftp_follow_cwd: false,
            sftp_dock_side: SftpDockSide::Right,
        }
    }
}

impl UiSettings {
    /// 当前的界面语言偏好。
    pub fn language_pref(&self) -> crate::i18n::LangPref {
        crate::i18n::LangPref::parse(&self.language)
    }

    /// 把越界/非有限值收回到可用范围。
    pub fn sanitized(mut self) -> Self {
        if !self.font_size.is_finite() {
            self.font_size = DEFAULT_FONT_SIZE;
        }
        if !self.line_height.is_finite() {
            self.line_height = DEFAULT_LINE_HEIGHT;
        }
        self.font_size = self.font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        self.line_height = self.line_height.clamp(MIN_LINE_HEIGHT, MAX_LINE_HEIGHT);
        self.scrollback = self.scrollback.clamp(MIN_SCROLLBACK, MAX_SCROLLBACK);
        self.font_family = sanitize_font_family(&self.font_family);
        // 认不得的皮肤 id（文件被改过、皮肤表以后删了一套）退回默认；明暗对不上的 id 由
        // `skin_for` 在用的时候兜底，这里只管完全不存在的。
        if crate::app_theme::skin(&self.skin_light).is_none_or(|skin| skin.dark) {
            self.skin_light = crate::app_theme::DEFAULT_LIGHT_SKIN.to_owned();
        }
        if crate::app_theme::skin(&self.skin_dark).is_none_or(|skin| !skin.dark) {
            self.skin_dark = crate::app_theme::DEFAULT_DARK_SKIN.to_owned();
        }
        self.terminal_theme =
            crate::app_theme::normalize_terminal_theme(&self.terminal_theme).to_owned();
        self.terminal_opacity = crate::translucency::snap_opacity(f64::from(self.terminal_opacity))
            .unwrap_or(OPACITY_DEFAULT);
        self
    }

    /// 「外观」页「恢复本页默认设置」负责的字段：明暗模式、跟随系统、浅色 / 深色皮肤、终端配色、界面字号、
    /// 终端背景不透明度和背景效果。
    /// 逐个字段显式写出来（不用整份 `Self::default()` 覆盖），别的页的值、高亮规则一律不碰；
    /// 以后给 [`UiSettings`] 加了字段，要在这里或 [`Self::reset_terminal_page`] 里认领，
    /// 测试 `every_field_has_an_owner_or_is_deliberately_left_alone` 会逼着你做这个决定。
    pub fn reset_appearance_page(&mut self) {
        let d = Self::default();
        self.dark = d.dark;
        self.follow_system = d.follow_system;
        self.skin_light = d.skin_light;
        self.skin_dark = d.skin_dark;
        self.terminal_theme = d.terminal_theme;
        self.terminal_opacity = d.terminal_opacity;
        self.window_backdrop = d.window_backdrop;
        self.ui_text_size = d.ui_text_size;
    }

    /// 「终端」页「恢复本页默认设置」负责的字段：字体、字号、行高、回滚行数、延迟徽标、光标、
    /// 输入与剪贴板、括号粘贴、高亮总开关。高亮规则是用户自己的数据，不在其中。
    /// 「关闭标签前确认」「自动重连」已经挪到「常规」「连接与网络」页，不归这里管。
    pub fn reset_terminal_page(&mut self) {
        let d = Self::default();
        self.font_family = d.font_family;
        self.font_size = d.font_size;
        self.line_height = d.line_height;
        self.scrollback = d.scrollback;
        self.alt_screen_scrollback = d.alt_screen_scrollback;
        self.show_latency = d.show_latency;
        self.show_line_numbers = d.show_line_numbers;
        self.show_timestamps = d.show_timestamps;
        self.mark_ai_commands = d.mark_ai_commands;
        self.cursor = d.cursor;
        self.cursor_blink = d.cursor_blink;
        self.ime_english = d.ime_english;
        self.copy_on_select = d.copy_on_select;
        self.right_click_paste = d.right_click_paste;
        self.osc52_write = d.osc52_write;
        self.confirm_multiline = d.confirm_multiline;
        self.bracketed_paste = d.bracketed_paste;
        self.highlight_enabled = d.highlight_enabled;
    }

    /// 「文件传输」页「恢复本页默认设置」负责的字段：只有存在 `ui-settings.json` 里的「文件面板」七项。
    /// 同时传输数、保留修改时间 / 权限、默认显示隐藏文件存在数据库设置表里，不在这里。
    /// 「上次用过的」本地目录是各主机的使用记录，也不算设置，不清。
    pub fn reset_sftp_page(&mut self) {
        let d = Self::default();
        self.sftp_open_in = d.sftp_open_in;
        self.sftp_show_local = d.sftp_show_local;
        self.sftp_local_layout = d.sftp_local_layout;
        self.sftp_local_dir = d.sftp_local_dir;
        self.sftp_local_dir_custom = d.sftp_local_dir_custom;
        self.sftp_follow_cwd = d.sftp_follow_cwd;
        self.sftp_dock_side = d.sftp_dock_side;
    }

    /// 这份设置对应的外观选择（给 `app_theme::set_look`）。
    pub fn look(&self) -> crate::app_theme::Look {
        crate::app_theme::Look {
            skin_light: self.skin_light.clone(),
            skin_dark: self.skin_dark.clone(),
            terminal_theme: self.terminal_theme.clone(),
        }
    }

    pub fn load() -> Self {
        Self::load_from(&settings_path())
            .map(Self::sanitized)
            .unwrap_or_default()
    }

    /// 读不到、解析失败都返回 `None`，由调用方用默认值。
    pub fn load_from(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        let tmp = path.with_extension("json.tmp");
        {
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
        }
        std::fs::rename(&tmp, path)
    }
}

/// `sftp_dock_side` 的宽容读法：读不懂的值（未知名字、数字、`null`……）都当「右侧」，理由同 [`lenient_ui_text_size`]。
fn lenient_sftp_dock_side<'de, D>(deserializer: D) -> Result<SftpDockSide, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

/// `ui_text_size` 的宽容读法：任何读不懂的值（未知档位、数字、`null`……）都当「标准」。
/// 整份设置用 `#[serde(default)]` 只管「字段缺失」；字段在但值不对时，默认的派生读法会让整份文件读失败、
/// 所有设置回到默认——这一个字段不值得为它连累别的设置。
fn lenient_ui_text_size<'de, D>(deserializer: D) -> Result<UiTextSize, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

/// `terminal_opacity` 的宽容读法：数字（整数或小数）收到步长的整数倍；不是数字、超出 50～100 的一律当 100（不透明）。
/// 理由同 [`lenient_ui_text_size`]：一个字段写坏了不能让整份设置读失败，也不能让终端莫名变得几乎看不见。
fn lenient_terminal_opacity<'de, D>(deserializer: D) -> Result<u8, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value
        .as_f64()
        .and_then(crate::translucency::snap_opacity)
        .unwrap_or(OPACITY_DEFAULT))
}

/// `window_backdrop` 的宽容读法：认不得的值（未知名字、数字、`null`……）按这台电脑的默认；
/// 写的是 Mica 但这台电脑用不了时保留原值，真正套用时才退回模糊（见 [`crate::translucency::effective_backdrop`]）。
fn lenient_window_backdrop<'de, D>(deserializer: D) -> Result<WindowBackdrop, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value
        .as_str()
        .and_then(WindowBackdrop::parse)
        .unwrap_or_else(WindowBackdrop::platform_default))
}

/// 默认开的布尔设置的宽容读法：只有明确写了 `false` 才算关，缺失 / `null` / 字符串 / 数字都按「开」。
/// 理由同 [`lenient_ui_text_size`]：字段值不对时不能让整份设置读失败。
fn lenient_true<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value.as_bool().unwrap_or(true))
}

/// 默认关的布尔设置的宽容读法：只有明确写了 `true` 才算开，缺失 / `null` / 字符串 / 数字都按「关」。
/// 理由同 [`lenient_true`]。
fn lenient_false<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value.as_bool().unwrap_or(false))
}

/// 字体栈：去掉首尾空白；空的、太长的、带控制字符的都退回默认（同步校验也是这三条）。
pub fn sanitize_font_family(raw: &str) -> String {
    let trimmed = raw.trim();
    let usable = !trimmed.is_empty()
        && trimmed.chars().count() <= MAX_FONT_FAMILY_CHARS
        && !trimmed.chars().any(char::is_control);
    if usable {
        trimmed.to_owned()
    } else {
        DEFAULT_FONT_FAMILY.to_owned()
    }
}

/// `ZEETERM_DATA_DIR` 优先；其次 Windows 免安装版（程序旁边有 `portable` 标记，见 `portable`）是 `<程序所在目录>\data`；
/// 再其次 Windows 是 `%APPDATA%\ZeeTerm`（与 Tauri 版 Z-SSH 的数据目录分开），
/// Linux 是 `$XDG_DATA_HOME/ZeeTerm`（没设或不是绝对路径时用 `~/.local/share/ZeeTerm`）。
///
/// Windows 上环境变量里的 `APPDATA` 被清掉（某些启动器、计划任务、精简过的环境）时，问系统要「漫游应用数据」
/// 已知文件夹，落点和平时一样。两样都拿不到就**不再退回临时目录**——临时目录随时会被清理，凭据库、
/// 主机库放进去等于悄悄丢数据。启动时 [`ensure_data_dir_or_exit`] 已经把这种情况拦下来并提示退出；
/// 万一别的地方先走到这里，也一样提示后退出。
pub fn data_dir() -> PathBuf {
    try_data_dir().unwrap_or_else(|| exit_without_data_dir())
}

/// 同 [`data_dir`]，拿不到时返回 `None`。
pub fn try_data_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        resolve_data_dir_portable_aware(
            std::env::var_os("ZEETERM_DATA_DIR"),
            crate::portable::data_dir(),
            std::env::var_os("APPDATA"),
            known_roaming_appdata,
        )
    }
    #[cfg(target_os = "macos")]
    {
        resolve_data_dir_macos(std::env::var_os("ZEETERM_DATA_DIR"), std::env::home_dir())
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        resolve_data_dir_xdg(
            std::env::var_os("ZEETERM_DATA_DIR"),
            std::env::var_os("XDG_DATA_HOME"),
            std::env::home_dir(),
        )
    }
}

/// 启动第一件事：确认有正式的数据目录，没有就弹框说明后退出（不建窗口、不写任何文件）。
///
/// Linux 上默认位置（不是 `ZEETERM_DATA_DIR` 指定的）在这里建好，并保证只有自己能进（0700）：
/// 里面是凭据库和主机库。用户用 `ZEETERM_DATA_DIR` 指定的目录是他自己的选择，权限不替他改。
pub fn ensure_data_dir_or_exit() {
    let Some(dir) = try_data_dir() else {
        exit_without_data_dir();
    };
    // 免安装版的数据目录在程序旁边：程序放在只读位置（Program Files、只读盘）时建不出来，
    // 不然要等到第一次写库才报一个看不懂的错，所以启动时就说清楚再退出。
    #[cfg(windows)]
    if crate::portable::data_dir().as_deref() == Some(dir.as_path())
        && let Err(err) = std::fs::create_dir_all(&dir)
    {
        tracing::error!(%err, "免安装版建不了数据目录");
        show_fatal(&portable_data_dir_message(&dir, &err));
        std::process::exit(1);
    }
    #[cfg(unix)]
    if std::env::var_os("ZEETERM_DATA_DIR").is_none_or(|dir| dir.is_empty()) {
        match secure_private_dir(&dir) {
            Ok(Tightened::Created) => tracing::info!("已创建数据目录，权限 0700"),
            Ok(Tightened::Narrowed { from }) => {
                tracing::warn!("数据目录的权限是 {from:04o}，已收紧到 0700");
            }
            Ok(Tightened::Unchanged) => {}
            // 建不了就让后面各处照常报自己的错；这里不替用户决定退出。
            Err(err) => tracing::error!("没能建好数据目录或设置权限：{err}"),
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
}

fn exit_without_data_dir() -> ! {
    #[cfg(windows)]
    tracing::error!("找不到数据目录：APPDATA 和系统的漫游应用数据文件夹都不可用");
    #[cfg(target_os = "macos")]
    tracing::error!("找不到数据目录：家目录不可用");
    #[cfg(all(not(windows), not(target_os = "macos")))]
    tracing::error!("找不到数据目录：XDG_DATA_HOME 和家目录都不可用");
    show_fatal(no_data_dir_message());
    std::process::exit(1);
}

/// 免安装版建不出程序旁边的数据目录。同样按系统语言二选一（设置还没读）。
#[cfg(windows)]
fn portable_data_dir_message(dir: &Path, err: &std::io::Error) -> String {
    if zeeterm_platform_windows::locale::system_is_chinese() {
        format!(
            "免安装版需要能在程序所在的文件夹里保存数据，但 {} 建不出来：{err}\n\n请把 ZeeTerm 解压到可以写入的位置（比如桌面或 D 盘的文件夹），不要放在 Program Files 或只读的光盘、U 盘里。", // i18n-allow: 设置还没读、按系统语言二选一，启动前的致命提示
            dir.display()
        )
    } else {
        format!(
            "The portable version needs to keep its data in the folder it runs from, but {} could not be created: {err}\n\nExtract ZeeTerm to a location you can write to (for example the desktop or a folder on another drive), not to Program Files or a read-only disc or USB drive.",
            dir.display()
        )
    }
}

/// 这时设置还没读，界面语言按系统语言挑：中文系统中文，其他英文。
#[cfg(windows)]
fn no_data_dir_message() -> &'static str {
    if zeeterm_platform_windows::locale::system_is_chinese() {
        "ZeeTerm 找不到保存数据的位置（%APPDATA% 和系统的「应用数据」文件夹都不可用），为避免把凭据和主机写进会被清理的临时目录，程序已退出。\n\n请从开始菜单或桌面快捷方式正常启动；如果需要指定位置，可以设置环境变量 ZEETERM_DATA_DIR。" // i18n-allow: 设置还没读、按系统语言二选一，启动前的致命提示
    } else {
        "ZeeTerm cannot find a place to keep its data (neither %APPDATA% nor the system Application Data folder is available). To avoid putting credentials and hosts in a temporary folder that may be cleaned up, ZeeTerm has exited.\n\nStart it normally from the Start menu or a desktop shortcut, or set the ZEETERM_DATA_DIR environment variable to choose a location."
    }
}

#[cfg(target_os = "macos")]
fn no_data_dir_message() -> &'static str {
    if zeeterm_platform_windows::locale::system_is_chinese() {
        "ZeeTerm 找不到保存数据的位置（找不到当前用户的家目录，~/Library/Application Support 不可用），为避免把凭据和主机写进会被清理的临时目录，程序已退出。\n\n请确认当前用户的家目录可用；如果需要指定位置，可以设置环境变量 ZEETERM_DATA_DIR。" // i18n-allow: 设置还没读、按系统语言二选一，启动前的致命提示
    } else {
        "ZeeTerm cannot find a place to keep its data (the home folder of the current user cannot be found, so ~/Library/Application Support is unavailable). To avoid putting credentials and hosts in a temporary folder that may be cleaned up, ZeeTerm has exited.\n\nCheck that your home folder is available, or set the ZEETERM_DATA_DIR environment variable to choose a location."
    }
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn no_data_dir_message() -> &'static str {
    if zeeterm_platform_windows::locale::system_is_chinese() {
        "ZeeTerm 找不到保存数据的位置（XDG_DATA_HOME 没有设置，也找不到当前用户的家目录），为避免把凭据和主机写进会被清理的临时目录，程序已退出。\n\n请从应用菜单正常启动，或检查 HOME 环境变量；如果需要指定位置，可以设置环境变量 ZEETERM_DATA_DIR。" // i18n-allow: 设置还没读、按系统语言二选一，启动前的致命提示
    } else {
        "ZeeTerm cannot find a place to keep its data (XDG_DATA_HOME is not set and the home directory of the current user cannot be found). To avoid putting credentials and hosts in a temporary folder that may be cleaned up, ZeeTerm has exited.\n\nStart it from the application menu, check the HOME environment variable, or set the ZEETERM_DATA_DIR environment variable to choose a location."
    }
}

#[cfg(windows)]
fn show_fatal(text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    use windows::core::HSTRING;
    // SAFETY: 两个字符串在调用期间都活着；没有父窗口。
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(text),
            &HSTRING::from(crate::product::NAME),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// 先写到标准错误（从终端启动能看到），再尽量弹一个对话框：有 `zenity` / `kdialog` 就用，
/// 都没有就算了——这时窗口系统还没建，不能指望图形库。
#[cfg(not(windows))]
fn show_fatal(text: &str) {
    eprintln!("{text}");
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    for (program, args) in fatal_dialog_commands(text, &desktop) {
        // 没有图形会话时这些程序会马上失败退出；弹出来的会等用户点掉再返回。
        let mut command = std::process::Command::new(program);
        command
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        // 非 Windows 上这是空操作；留着是为了让「子进程都隐藏控制台窗口」的守卫一视同仁。
        zeeterm_core::process_util::hide_console(&mut command);
        let shown = command.status();
        if shown.is_ok_and(|status| status.success()) {
            return;
        }
    }
}

/// 弹对话框的候选命令，按优先顺序：KDE 桌面先试 `kdialog`，其他先试 `zenity`。
/// 文字作为独立参数传，不经过 shell。
#[cfg(not(windows))]
fn fatal_dialog_commands(text: &str, desktop: &str) -> Vec<(&'static str, Vec<String>)> {
    let name = crate::product::NAME.to_owned();
    let zenity = (
        "zenity",
        vec![
            "--error".to_owned(),
            "--no-markup".to_owned(),
            "--title".to_owned(),
            name.clone(),
            "--text".to_owned(),
            text.to_owned(),
        ],
    );
    let kdialog = (
        "kdialog",
        vec![
            "--title".to_owned(),
            name,
            "--error".to_owned(),
            text.to_owned(),
        ],
    );
    if desktop.to_ascii_lowercase().contains("kde") {
        vec![kdialog, zenity]
    } else {
        vec![zenity, kdialog]
    }
}

/// Windows 的「漫游应用数据」已知文件夹（就是平时 `%APPDATA%` 指向的地方）。
#[cfg(windows)]
fn known_roaming_appdata() -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{
        FOLDERID_RoamingAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
    };
    // SAFETY: 返回的字符串由 shell 分配，复制出来之后立刻用 `CoTaskMemFree` 释放。
    unsafe {
        let raw = SHGetKnownFolderPath(&FOLDERID_RoamingAppData, KF_FLAG_DEFAULT, None).ok()?;
        let text = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0 as *const _));
        text.filter(|text| !text.is_empty()).map(PathBuf::from)
    }
}

/// 选数据目录（Windows，认免安装版）：`ZEETERM_DATA_DIR` 最优先（产品功能，空串当没设）；
/// 其次是免安装版（程序旁边有 `portable` 标记）的 `<程序所在目录>\data`，不碰 `%APPDATA%`；
/// 都没有就是安装版的 `%APPDATA%\ZeeTerm`（见 [`resolve_data_dir`]，行为不变）。
#[cfg(windows)]
fn resolve_data_dir_portable_aware(
    override_dir: Option<std::ffi::OsString>,
    portable_dir: Option<PathBuf>,
    appdata: Option<std::ffi::OsString>,
    known_appdata: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    let overridden = override_dir.as_ref().is_some_and(|dir| !dir.is_empty());
    if !overridden && let Some(dir) = portable_dir {
        return Some(dir);
    }
    resolve_data_dir(override_dir, appdata, known_appdata)
}

/// 选数据目录（Windows）。空字符串当作没设（空的 `APPDATA` 拼出来是相对路径 `ZeeTerm`，会落到当前目录）；
/// `APPDATA` 和系统文件夹都必须是绝对路径。
#[cfg(windows)]
fn resolve_data_dir(
    override_dir: Option<std::ffi::OsString>,
    appdata: Option<std::ffi::OsString>,
    known_appdata: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(dir) = override_dir.filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let usable = |dir: PathBuf| dir.is_absolute().then_some(dir);
    appdata
        .map(PathBuf::from)
        .and_then(usable)
        .or_else(|| known_appdata().and_then(usable))
        .map(|base| base.join(crate::product::DATA_DIR_NAME))
}

/// 选数据目录（Linux 等）：`ZEETERM_DATA_DIR` 优先（空串当没设）；其次 `$XDG_DATA_HOME/ZeeTerm`，
/// 规范要求它是绝对路径，空的或相对的一律忽略；最后 `~/.local/share/ZeeTerm`。
/// 家目录也不是绝对路径（`HOME` 被设成怪东西）就没有数据目录，不退回临时目录。
#[cfg(any(all(not(windows), not(target_os = "macos")), all(unix, test)))]
fn resolve_data_dir_xdg(
    override_dir: Option<std::ffi::OsString>,
    xdg_data_home: Option<std::ffi::OsString>,
    home: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(dir) = override_dir.filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let usable = |dir: PathBuf| dir.is_absolute().then_some(dir);
    xdg_data_home
        .map(PathBuf::from)
        .and_then(usable)
        .or_else(|| {
            home.and_then(usable)
                .map(|home| home.join(".local").join("share"))
        })
        .map(|base| base.join(crate::product::DATA_DIR_NAME))
}

/// 选数据目录（macOS）：`ZEETERM_DATA_DIR` 优先（空字符串当没设），否则
/// `~/Library/Application Support/ZeeTerm`；家目录必须是绝对路径，拿不到就是 `None`（不退回临时目录）。
#[cfg(any(target_os = "macos", all(unix, test)))]
fn resolve_data_dir_macos(
    override_dir: Option<std::ffi::OsString>,
    home: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(dir) = override_dir.filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    home.filter(|home| home.is_absolute()).map(|home| {
        home.join("Library")
            .join("Application Support")
            .join(crate::product::DATA_DIR_NAME)
    })
}

/// [`secure_private_dir`] 做了什么。
#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
enum Tightened {
    /// 目录原来不存在，新建（权限 0700）。
    Created,
    /// 目录已经存在，权限比 0700 宽，已收紧；`from` 是原来的权限位。
    Narrowed { from: u32 },
    /// 已经是只有所有者能访问（或者根本不是目录），没动。
    Unchanged,
}

/// 保证 `dir` 存在，并且只有所有者能访问（0700）。
///
/// 新建时连缺的上级目录一起建（XDG 规范要求自己建的基础目录是 0700）；已经存在的只处理 `dir` 本身，
/// 它的上级（比如 `~/.local/share`）是别的程序共用的，不动。
#[cfg(unix)]
fn secure_private_dir(dir: &Path) -> std::io::Result<Tightened> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    match std::fs::metadata(dir) {
        Ok(meta) => {
            let mode = meta.permissions().mode() & 0o777;
            if !meta.is_dir() || mode & 0o077 == 0 {
                return Ok(Tightened::Unchanged);
            }
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
            Ok(Tightened::Narrowed { from: mode })
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            // umask 只会让结果更严，不会更宽。
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
            Ok(Tightened::Created)
        }
        Err(err) => Err(err),
    }
}

pub fn settings_path() -> PathBuf {
    data_dir().join("ui-settings.json")
}

/// 跟随系统时用系统值，读不到回退到已保存的 `dark`。
pub fn resolve_dark(follow_system: bool, fallback_dark: bool, system_light: Option<bool>) -> bool {
    if follow_system {
        system_light.map(|light| !light).unwrap_or(fallback_dark)
    } else {
        fallback_dark
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 每个字段都不是默认值的一份设置。故意不写 `..Default::default()`：以后给 `UiSettings` 加字段，
    /// 这里编译不过，逼着加字段的人决定它归哪一页重置（或明确不重置）。
    fn all_changed() -> UiSettings {
        UiSettings {
            dark: false,
            follow_system: false,
            skin_light: "x-light".to_owned(),
            skin_dark: "x-dark".to_owned(),
            terminal_theme: "x-term".to_owned(),
            terminal_opacity: 70,
            // 默认值只会是模糊或 Mica，「透明」一定和默认不同。
            window_backdrop: WindowBackdrop::Transparent,
            ui_text_size: UiTextSize::Large,
            font_family: "X Mono".to_owned(),
            font_size: 20.0,
            line_height: 1.5,
            scrollback: 12345,
            alt_screen_scrollback: false,
            cursor: CursorShape::Bar,
            cursor_blink: false,
            ime_english: false,
            copy_on_select: true,
            right_click_paste: true,
            osc52_write: false,
            confirm_multiline: false,
            highlight_enabled: false,
            show_latency: false,
            confirm_close_tab: false,
            auto_reconnect: false,
            show_line_numbers: true,
            show_timestamps: true,
            mark_ai_commands: false,
            start_hidden: true,
            highlight_rules: Some(Vec::new()),
            bracketed_paste: BracketedPaste::On,
            language: "en".to_owned(),
            sftp_open_in: SftpOpenIn::Window,
            sftp_show_local: false,
            sftp_local_layout: SftpLocalLayout::Stacked,
            sftp_local_dir: SftpLocalDir::Custom,
            sftp_local_dir_custom: "D:/x".to_owned(),
            sftp_follow_cwd: true,
            sftp_dock_side: SftpDockSide::Sidebar,
        }
    }

    #[test]
    fn resetting_the_appearance_page_only_touches_appearance_fields() {
        let mut s = all_changed();
        s.reset_appearance_page();
        let d = UiSettings::default();
        let mut expected = all_changed();
        expected.dark = d.dark;
        expected.follow_system = d.follow_system;
        expected.skin_light = d.skin_light;
        expected.skin_dark = d.skin_dark;
        expected.terminal_theme = d.terminal_theme;
        expected.terminal_opacity = d.terminal_opacity;
        expected.window_backdrop = d.window_backdrop;
        expected.ui_text_size = d.ui_text_size;
        assert_eq!(s, expected);
        // 语言、终端字体、启动行为、高亮规则都还是改过的值。
        assert_eq!(s.language, "en");
        assert_eq!(s.font_family, "X Mono");
        assert!(s.start_hidden);
        assert!(s.highlight_rules.is_some());
    }

    #[test]
    fn resetting_the_terminal_page_only_touches_terminal_fields() {
        let mut s = all_changed();
        s.reset_terminal_page();
        let d = UiSettings::default();
        let mut expected = all_changed();
        expected.font_family = d.font_family;
        expected.font_size = d.font_size;
        expected.line_height = d.line_height;
        expected.scrollback = d.scrollback;
        expected.alt_screen_scrollback = d.alt_screen_scrollback;
        expected.show_latency = d.show_latency;
        expected.show_line_numbers = d.show_line_numbers;
        expected.show_timestamps = d.show_timestamps;
        expected.mark_ai_commands = d.mark_ai_commands;
        expected.cursor = d.cursor;
        expected.cursor_blink = d.cursor_blink;
        expected.ime_english = d.ime_english;
        expected.copy_on_select = d.copy_on_select;
        expected.right_click_paste = d.right_click_paste;
        expected.osc52_write = d.osc52_write;
        expected.confirm_multiline = d.confirm_multiline;
        expected.bracketed_paste = d.bracketed_paste;
        expected.highlight_enabled = d.highlight_enabled;
        assert_eq!(s, expected);
        // 主题 / 皮肤 / 终端配色（外观页的）、语言、启动行为、高亮规则都没动。
        assert!(!s.dark && !s.follow_system);
        assert_eq!(s.terminal_theme, "x-term");
        assert_eq!(s.language, "en");
        assert!(s.start_hidden);
        assert!(s.highlight_rules.is_some());
    }

    #[test]
    fn every_field_has_an_owner_or_is_deliberately_left_alone() {
        // 三页都重置一遍之后，和默认值还不一样的字段，必须正是「故意不重置」的那几个：
        // 语言、启动时隐藏、关闭标签前确认（常规页，没有重置按钮）、自动重连（连接与网络页，
        // 没有重置按钮）、高亮规则（用户自己的数据）。
        let mut s = all_changed();
        s.reset_appearance_page();
        s.reset_terminal_page();
        s.reset_sftp_page();
        let d = UiSettings::default();
        let mut left = Vec::new();
        if s.language != d.language {
            left.push("language");
        }
        if s.start_hidden != d.start_hidden {
            left.push("start_hidden");
        }
        if s.confirm_close_tab != d.confirm_close_tab {
            left.push("confirm_close_tab");
        }
        if s.auto_reconnect != d.auto_reconnect {
            left.push("auto_reconnect");
        }
        if s.highlight_rules != d.highlight_rules {
            left.push("highlight_rules");
        }
        assert_eq!(
            left,
            [
                "language",
                "start_hidden",
                "confirm_close_tab",
                "auto_reconnect",
                "highlight_rules"
            ]
        );
        let mut rest = s.clone();
        rest.language = d.language.clone();
        rest.start_hidden = d.start_hidden;
        rest.confirm_close_tab = d.confirm_close_tab;
        rest.auto_reconnect = d.auto_reconnect;
        rest.highlight_rules = d.highlight_rules.clone();
        assert_eq!(rest, d, "其余字段两页合起来必须全部回到默认");
    }

    #[test]
    fn resetting_the_sftp_page_only_touches_the_file_panel_fields() {
        let mut s = all_changed();
        s.reset_sftp_page();
        let d = UiSettings::default();
        let mut expected = all_changed();
        expected.sftp_open_in = d.sftp_open_in;
        expected.sftp_show_local = d.sftp_show_local;
        expected.sftp_local_layout = d.sftp_local_layout;
        expected.sftp_local_dir = d.sftp_local_dir;
        expected.sftp_local_dir_custom = d.sftp_local_dir_custom;
        expected.sftp_follow_cwd = d.sftp_follow_cwd;
        expected.sftp_dock_side = d.sftp_dock_side;
        assert_eq!(s, expected);
        // 外观 / 终端 / 语言 / 启动行为 / 高亮规则都还是改过的值。
        assert!(!s.dark && !s.follow_system);
        assert_eq!(s.font_family, "X Mono");
        assert_eq!(s.cursor, CursorShape::Bar);
        assert_eq!(s.language, "en");
        assert!(s.start_hidden);
        assert!(s.highlight_rules.is_some());
        // 另外两页的重置也不碰文件面板的字段。
        let mut other = all_changed();
        other.reset_appearance_page();
        other.reset_terminal_page();
        assert_eq!(other.sftp_open_in, SftpOpenIn::Window);
        assert_eq!(other.sftp_dock_side, SftpDockSide::Sidebar);
        assert_eq!(other.sftp_local_dir_custom, "D:/x");
    }

    #[test]
    fn the_file_panel_defaults_match_the_card_and_old_files_get_them() {
        let d = UiSettings::default();
        assert_eq!(d.sftp_open_in, SftpOpenIn::Dock);
        assert!(d.sftp_show_local);
        assert_eq!(d.sftp_local_layout, SftpLocalLayout::Auto);
        assert_eq!(d.sftp_local_dir, SftpLocalDir::Downloads);
        assert_eq!(d.sftp_local_dir_custom, "");
        assert!(!d.sftp_follow_cwd);
        // 旧设置文件没有这几个字段：照常读，取默认值，别的字段不受影响。
        let old: UiSettings =
            serde_json::from_str(r#"{"font_size": 15.0, "cursor": "block"}"#).expect("旧文件");
        assert_eq!(old.sftp_open_in, SftpOpenIn::Dock);
        assert!(old.sftp_show_local);
        assert_eq!(old.sftp_local_layout, SftpLocalLayout::Auto);
        assert_eq!(old.sftp_local_dir, SftpLocalDir::Downloads);
        assert!(!old.sftp_follow_cwd);
        assert_eq!(old.cursor, CursorShape::Block);
        // 存下来的写法固定（小写单词），以后改名会弄坏已有的设置文件。
        let json = serde_json::to_string(&all_changed()).unwrap();
        for word in [
            "\"sftp_open_in\":\"window\"",
            "\"sftp_local_layout\":\"stacked\"",
            "\"sftp_local_dir\":\"custom\"",
        ] {
            assert!(json.contains(word), "{word} 不在 {json}");
        }
    }

    /// V2-U46：「停靠位置」默认右侧；老文件缺字段、值写成未知名字 / 数字 / null / 数组 / 对象都按右侧，
    /// 且坏值不连累同一份文件里的别的字段；存下来的写法固定；恢复本页默认回到右侧。
    #[test]
    fn the_dock_side_defaults_to_the_right_and_bad_values_fall_back_without_hurting_the_rest() {
        assert_eq!(UiSettings::default().sftp_dock_side, SftpDockSide::Right);
        let old: UiSettings = serde_json::from_str(r#"{"font_size": 15.0}"#).expect("旧文件");
        assert_eq!(old.sftp_dock_side, SftpDockSide::Right, "缺字段");
        for bad in [
            r#""left""#,
            r#""SIDEBAR""#,
            "7",
            "null",
            "true",
            "[]",
            r#"{"side":"sidebar"}"#,
            r#""""#,
        ] {
            let text =
                format!(r#"{{"font_size": 18.0, "sftp_open_in": "tab", "sftp_dock_side": {bad}}}"#);
            let loaded: UiSettings = serde_json::from_str(&text).unwrap_or_else(|err| {
                panic!("坏值 {bad} 不能让整份设置读失败：{err}");
            });
            assert_eq!(loaded.sftp_dock_side, SftpDockSide::Right, "{bad}");
            assert_eq!(loaded.font_size, 18.0, "{bad}：别的字段不受影响");
            assert_eq!(
                loaded.sftp_open_in,
                SftpOpenIn::Tab,
                "{bad}：别的字段不受影响"
            );
        }
        // 明确写了 sidebar 才是左侧边栏；存下来的写法是小写单词。
        let chosen: UiSettings =
            serde_json::from_str(r#"{"sftp_dock_side": "sidebar"}"#).expect("选了侧边栏");
        assert_eq!(chosen.sftp_dock_side, SftpDockSide::Sidebar);
        let json = serde_json::to_string(&all_changed()).unwrap();
        assert!(json.contains("\"sftp_dock_side\":\"sidebar\""), "{json}");
        let json = serde_json::to_string(&UiSettings::default()).unwrap();
        assert!(json.contains("\"sftp_dock_side\":\"right\""), "{json}");
        // 恢复本页默认：回到右侧，其余页的字段不动。
        let mut s = all_changed();
        s.reset_sftp_page();
        assert_eq!(s.sftp_dock_side, SftpDockSide::Right);
        let mut other = all_changed();
        other.reset_appearance_page();
        other.reset_terminal_page();
        assert_eq!(other.sftp_dock_side, SftpDockSide::Sidebar);
    }

    /// 读盘走的是 `load_from`：文件里这个字段写坏了，别的设置照常读出来。
    #[test]
    fn a_settings_file_with_a_bad_dock_side_still_loads_everything_else() {
        let (_dir_guard, dir) = temp_dir("bad-dock-side");
        let path = dir.join("ui-settings.json");
        std::fs::write(
            &path,
            br#"{"font_size": 16.0, "sftp_dock_side": "somewhere-else", "scrollback": 4000}"#,
        )
        .unwrap();
        let loaded = UiSettings::load_from(&path).expect("坏值不让整份读失败");
        assert_eq!(loaded.sftp_dock_side, SftpDockSide::Right);
        assert_eq!(loaded.font_size, 16.0);
        assert_eq!(loaded.scrollback, 4000);
    }

    /// 没选过语言（全新安装、老设置文件里没有这个字段）一律跟随系统；选过的照旧。
    #[test]
    fn language_follows_the_system_unless_chosen() {
        assert_eq!(
            UiSettings::default().language_pref(),
            crate::i18n::LangPref::System
        );
        let old: UiSettings = serde_json::from_str(r#"{"dark":true}"#).expect("老设置文件");
        assert_eq!(old.language_pref(), crate::i18n::LangPref::System);
        let chosen: UiSettings = serde_json::from_str(r#"{"language":"zh"}"#).expect("选过中文");
        assert_eq!(chosen.language_pref(), crate::i18n::LangPref::Zh);
        // 非中文系统一律英文。
        assert_eq!(
            crate::i18n::LangPref::System.resolve(false),
            crate::i18n::Lang::En
        );
        assert_eq!(
            crate::i18n::LangPref::System.resolve(true),
            crate::i18n::Lang::Zh
        );
    }

    #[test]
    fn the_ui_text_size_defaults_to_normal_and_is_stored_as_a_lowercase_word() {
        assert_eq!(UiSettings::default().ui_text_size, UiTextSize::Normal);
        for (size, word) in [
            (UiTextSize::Small, "small"),
            (UiTextSize::Normal, "normal"),
            (UiTextSize::Large, "large"),
        ] {
            let settings = UiSettings {
                ui_text_size: size,
                ..UiSettings::default()
            };
            let json = serde_json::to_string(&settings).unwrap();
            // 存下来的写法固定，以后改名会弄坏已有的设置文件。
            assert!(
                json.contains(&format!("\"ui_text_size\":\"{word}\"")),
                "{word} 不在 {json}"
            );
            let back: UiSettings = serde_json::from_str(&json).unwrap();
            assert_eq!(back.ui_text_size, size);
        }
    }

    #[test]
    fn an_old_file_without_the_ui_text_size_gets_normal_and_keeps_everything_else() {
        let old: UiSettings =
            serde_json::from_str(r#"{"font_size": 15.0, "cursor": "block"}"#).expect("老文件");
        assert_eq!(old.ui_text_size, UiTextSize::Normal);
        assert_eq!(old.font_size, 15.0);
        assert_eq!(old.cursor, CursorShape::Block);
    }

    /// 值读不懂（未知档位、大小写不对、数字、布尔、`null`、对象）时只有这个字段回「标准」，
    /// 其他字段照读；以前派生的读法会让整份文件读失败、所有设置回到默认。
    #[test]
    fn a_bad_ui_text_size_falls_back_to_normal_without_dropping_the_other_settings() {
        for bad in [
            r#""huge""#,
            r#""Large""#,
            r#""""#,
            "2",
            "1.5",
            "true",
            "null",
            "[]",
            r#"{"a":1}"#,
        ] {
            let text = format!(r#"{{"font_size": 17.0, "cursor": "bar", "ui_text_size": {bad}}}"#);
            let settings: UiSettings = serde_json::from_str(&text)
                .unwrap_or_else(|err| panic!("{bad} 不能让整份设置读失败：{err}"));
            assert_eq!(settings.ui_text_size, UiTextSize::Normal, "{bad}");
            assert_eq!(settings.font_size, 17.0, "{bad}");
            assert_eq!(settings.cursor, CursorShape::Bar, "{bad}");
        }
        // 读得懂的照常读。
        for (word, size) in [
            ("small", UiTextSize::Small),
            ("normal", UiTextSize::Normal),
            ("large", UiTextSize::Large),
        ] {
            let settings: UiSettings =
                serde_json::from_str(&format!(r#"{{"ui_text_size": "{word}"}}"#)).unwrap();
            assert_eq!(settings.ui_text_size, size);
        }
    }

    #[test]
    fn a_bad_ui_text_size_in_the_file_on_disk_keeps_the_rest_of_the_settings() {
        let (_dir_guard, dir) = temp_dir("bad-text-size");
        let path = dir.join("ui-settings.json");
        std::fs::write(
            &path,
            br#"{"font_size": 19.0, "scrollback": 4000, "ui_text_size": 7}"#,
        )
        .unwrap();
        let loaded = UiSettings::load_from(&path)
            .expect("坏的界面字号不能让文件读失败")
            .sanitized();
        assert_eq!(loaded.ui_text_size, UiTextSize::Normal);
        assert_eq!(loaded.font_size, 19.0);
        assert_eq!(loaded.scrollback, 4000);
    }

    #[test]
    fn resetting_the_appearance_page_puts_the_ui_text_size_back_to_normal() {
        let mut s = UiSettings {
            ui_text_size: UiTextSize::Large,
            ..all_changed()
        };
        s.reset_appearance_page();
        assert_eq!(s.ui_text_size, UiTextSize::Normal);
        // 终端字号不是它的事，别的页也不碰它。
        assert_eq!(s.font_size, 20.0);
        let mut other = all_changed();
        other.reset_terminal_page();
        other.reset_sftp_page();
        assert_eq!(other.ui_text_size, UiTextSize::Large);
    }

    #[cfg(windows)]
    #[test]
    fn the_default_data_dir_is_zeeterm_under_appdata() {
        let appdata = std::ffi::OsString::from(r"C:\data\roaming");
        let no_known = || None;
        assert_eq!(
            resolve_data_dir(None, Some(appdata.clone()), no_known),
            Some(PathBuf::from(r"C:\data\roaming").join("ZeeTerm"))
        );
        // 环境变量优先；也不再落到 Tauri 版 Z-SSH 的目录下。
        assert_eq!(
            resolve_data_dir(Some(r"D:\isolated".into()), Some(appdata.clone()), no_known),
            Some(PathBuf::from(r"D:\isolated"))
        );
        let default = resolve_data_dir(None, Some(appdata), no_known).unwrap();
        assert!(!default.to_string_lossy().contains("Z-SSH"));
    }

    #[cfg(windows)]
    #[test]
    fn a_portable_copy_keeps_its_data_beside_the_program_unless_zeeterm_data_dir_says_otherwise() {
        let appdata = std::ffi::OsString::from(r"C:\data\roaming");
        let known = || Some(PathBuf::from(r"C:\data\roaming"));
        let beside = PathBuf::from(r"D:\Tools\ZeeTerm").join("data");

        // 有标记（免安装版）、没设 ZEETERM_DATA_DIR：数据在程序旁边，不碰 %APPDATA%。
        assert_eq!(
            resolve_data_dir_portable_aware(
                None,
                Some(beside.clone()),
                Some(appdata.clone()),
                known
            ),
            Some(beside.clone())
        );
        // 空的 ZEETERM_DATA_DIR 当没设。
        assert_eq!(
            resolve_data_dir_portable_aware(
                Some("".into()),
                Some(beside.clone()),
                Some(appdata.clone()),
                known
            ),
            Some(beside.clone())
        );
        // 没有标记（安装版）：和以前完全一样，%APPDATA%\ZeeTerm。
        assert_eq!(
            resolve_data_dir_portable_aware(None, None, Some(appdata.clone()), known),
            Some(PathBuf::from(r"C:\data\roaming").join("ZeeTerm"))
        );
        // ZEETERM_DATA_DIR 仍然优先，免安装版也一样。
        assert_eq!(
            resolve_data_dir_portable_aware(
                Some(r"D:\isolated".into()),
                Some(beside),
                Some(appdata.clone()),
                known
            ),
            Some(PathBuf::from(r"D:\isolated"))
        );
        assert_eq!(
            resolve_data_dir_portable_aware(
                Some(r"D:\isolated".into()),
                None,
                Some(appdata),
                known
            ),
            Some(PathBuf::from(r"D:\isolated"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_missing_appdata_asks_the_system_folder_and_never_falls_back_to_temp() {
        let known = || Some(PathBuf::from(r"C:\Users\x\AppData\Roaming"));
        let expected = Some(PathBuf::from(r"C:\Users\x\AppData\Roaming").join("ZeeTerm"));
        // 没有 APPDATA、APPDATA 是空的、APPDATA 是相对路径：都去问系统文件夹。
        assert_eq!(resolve_data_dir(None, None, known), expected);
        assert_eq!(resolve_data_dir(None, Some("".into()), known), expected);
        assert_eq!(
            resolve_data_dir(None, Some("roaming".into()), known),
            expected
        );
        // 空的 ZEETERM_DATA_DIR 当作没设。
        assert_eq!(resolve_data_dir(Some("".into()), None, known), expected);
        // 系统文件夹也拿不到（或不是绝对路径）：没有数据目录，绝不退回临时目录。
        assert_eq!(resolve_data_dir(None, None, || None), None);
        assert_eq!(
            resolve_data_dir(None, Some("".into()), || Some(PathBuf::from("relative"))),
            None
        );
    }

    #[cfg(unix)]
    fn xdg(
        override_dir: Option<&str>,
        xdg_data_home: Option<&str>,
        home: Option<&str>,
    ) -> Option<PathBuf> {
        resolve_data_dir_xdg(
            override_dir.map(Into::into),
            xdg_data_home.map(Into::into),
            home.map(PathBuf::from),
        )
    }

    #[cfg(unix)]
    #[test]
    fn linux_data_dir_follows_xdg_data_home_then_the_home_dir() {
        let default = Some(PathBuf::from("/home/u/.local/share/ZeeTerm"));
        // 只有家目录：~/.local/share/ZeeTerm。
        assert_eq!(xdg(None, None, Some("/home/u")), default);
        // XDG_DATA_HOME 是绝对路径就用它，家目录不再参与。
        assert_eq!(
            xdg(None, Some("/data/xdg"), Some("/home/u")),
            Some(PathBuf::from("/data/xdg/ZeeTerm"))
        );
        assert_eq!(
            xdg(None, Some("/data/xdg"), None),
            Some(PathBuf::from("/data/xdg/ZeeTerm"))
        );
        // XDG_DATA_HOME 为空或不是绝对路径：规范要求忽略，退到家目录。
        assert_eq!(xdg(None, Some(""), Some("/home/u")), default);
        assert_eq!(xdg(None, Some("relative/dir"), Some("/home/u")), default);
        assert_eq!(xdg(None, Some("~/.data"), Some("/home/u")), default);
    }

    #[cfg(unix)]
    #[test]
    fn macos_data_dir_is_under_application_support() {
        assert_eq!(
            resolve_data_dir_macos(None, Some(PathBuf::from("/Users/u"))),
            Some(PathBuf::from(
                "/Users/u/Library/Application Support/ZeeTerm"
            ))
        );
        // 环境变量优先，空的当没设；家目录不是绝对路径或拿不到：没有数据目录。
        assert_eq!(
            resolve_data_dir_macos(Some("/isolated".into()), Some(PathBuf::from("/Users/u"))),
            Some(PathBuf::from("/isolated"))
        );
        assert_eq!(
            resolve_data_dir_macos(Some("".into()), Some(PathBuf::from("/Users/u"))),
            Some(PathBuf::from(
                "/Users/u/Library/Application Support/ZeeTerm"
            ))
        );
        assert_eq!(resolve_data_dir_macos(None, Some(PathBuf::from("u"))), None);
        assert_eq!(resolve_data_dir_macos(None, None), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_override_wins_and_an_empty_one_counts_as_unset() {
        assert_eq!(
            xdg(Some("/isolated"), Some("/data/xdg"), Some("/home/u")),
            Some(PathBuf::from("/isolated"))
        );
        assert_eq!(
            xdg(Some("/isolated"), None, None),
            Some(PathBuf::from("/isolated"))
        );
        assert_eq!(
            xdg(Some(""), None, Some("/home/u")),
            Some(PathBuf::from("/home/u/.local/share/ZeeTerm"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn linux_without_a_usable_home_has_no_data_dir_and_never_uses_temp() {
        assert_eq!(xdg(None, None, None), None);
        assert_eq!(xdg(None, Some(""), None), None);
        assert_eq!(xdg(None, Some("rel"), Some("rel-home")), None);
        assert_eq!(xdg(None, None, Some("")), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_default_data_dir_name_is_not_the_tauri_one() {
        let dir = xdg(None, None, Some("/home/u")).unwrap();
        assert!(!dir.to_string_lossy().contains("Z-SSH"));
        assert_eq!(dir.file_name().and_then(|n| n.to_str()), Some("ZeeTerm"));
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    #[test]
    fn a_new_data_dir_is_created_private_with_its_missing_parents() {
        let (_dir_base, base) = temp_dir("private-new");
        let dir = base.join(".local").join("share").join("ZeeTerm");
        assert_eq!(secure_private_dir(&dir).unwrap(), Tightened::Created);
        assert_eq!(mode_of(&dir), 0o700);
        // 缺的上级是跟着一起建的，同样不对外开放。
        assert_eq!(mode_of(&base.join(".local")), 0o700);
        // 再来一次什么都不用做。
        assert_eq!(secure_private_dir(&dir).unwrap(), Tightened::Unchanged);
    }

    #[cfg(unix)]
    #[test]
    fn an_existing_wide_data_dir_is_narrowed_but_its_parent_is_left_alone() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir_base, base) = temp_dir("private-wide");
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o755)).unwrap();
        let dir = base.join("ZeeTerm");
        std::fs::create_dir(&dir).unwrap();
        for wide in [0o755, 0o750, 0o770, 0o777, 0o705] {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(wide)).unwrap();
            assert_eq!(
                secure_private_dir(&dir).unwrap(),
                Tightened::Narrowed { from: wide }
            );
            assert_eq!(mode_of(&dir), 0o700, "原来是 {wide:o}");
        }
        assert_eq!(mode_of(&base), 0o755, "上级目录是别的程序共用的，不动");
        // 已经是 0700 或更严：不动。
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        assert_eq!(secure_private_dir(&dir).unwrap(), Tightened::Unchanged);
        assert_eq!(mode_of(&dir), 0o500);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_file_where_the_data_dir_should_be_is_left_untouched() {
        let (_dir_base, base) = temp_dir("private-file");
        let path = base.join("ZeeTerm");
        std::fs::write(&path, b"x").unwrap();
        assert_eq!(secure_private_dir(&path).unwrap(), Tightened::Unchanged);
        assert_eq!(std::fs::read(&path).unwrap(), b"x");
    }

    #[cfg(unix)]
    #[test]
    fn fatal_dialogs_try_kdialog_first_only_on_kde_and_pass_the_text_as_one_argument() {
        let text = "第一行\n第二行 & <b>不是标记</b> $(不执行)";
        let order = |desktop: &str| -> Vec<&'static str> {
            fatal_dialog_commands(text, desktop)
                .into_iter()
                .map(|(program, _)| program)
                .collect()
        };
        assert_eq!(order("GNOME"), ["zenity", "kdialog"]);
        assert_eq!(order("ubuntu:GNOME"), ["zenity", "kdialog"]);
        assert_eq!(order(""), ["zenity", "kdialog"]);
        assert_eq!(order("KDE"), ["kdialog", "zenity"]);
        assert_eq!(order("plasma:kde"), ["kdialog", "zenity"]);
        for (program, args) in fatal_dialog_commands(text, "GNOME") {
            assert_eq!(
                args.iter().filter(|arg| arg.as_str() == text).count(),
                1,
                "{program}：文字必须整段作为一个参数"
            );
            assert!(args.iter().any(|arg| arg == crate::product::NAME));
        }
        let zenity = fatal_dialog_commands(text, "GNOME").remove(0).1;
        assert!(zenity.iter().any(|arg| arg == "--no-markup"));
    }

    /// 随机唯一的临时目录；返回的 `TempDir` 要拿到用例结束，drop 时整棵删掉。
    fn temp_dir(name: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::Builder::new()
            .prefix(&format!("zeeterm-settings-{name}-"))
            .tempdir()
            .unwrap();
        let path = dir.path().to_path_buf();
        (dir, path)
    }

    #[test]
    fn round_trips_through_json() {
        let (_dir_guard, dir) = temp_dir("roundtrip");
        let path = dir.join("ui-settings.json");
        let settings = UiSettings {
            dark: false,
            follow_system: true,
            skin_light: "github-light".to_owned(),
            skin_dark: "nord".to_owned(),
            terminal_theme: "skin".to_owned(),
            terminal_opacity: 85,
            window_backdrop: WindowBackdrop::Transparent,
            ui_text_size: UiTextSize::Small,
            font_family: "Cascadia Code, monospace".to_owned(),
            font_size: 17.0,
            line_height: 1.5,
            scrollback: 25_000,
            alt_screen_scrollback: false,
            cursor: CursorShape::Bar,
            cursor_blink: false,
            ime_english: false,
            copy_on_select: true,
            right_click_paste: true,
            osc52_write: false,
            confirm_multiline: false,
            highlight_enabled: false,
            show_latency: false,
            confirm_close_tab: false,
            auto_reconnect: false,
            show_line_numbers: true,
            show_timestamps: true,
            mark_ai_commands: false,
            start_hidden: true,
            highlight_rules: Some(vec![HighlightRule::new(3, "err(or)?", true)]),
            bracketed_paste: BracketedPaste::On,
            language: "en".to_owned(),
            sftp_open_in: SftpOpenIn::Tab,
            sftp_show_local: false,
            sftp_local_layout: SftpLocalLayout::Side,
            sftp_local_dir: SftpLocalDir::Custom,
            sftp_local_dir_custom: "D:/work".to_owned(),
            sftp_follow_cwd: true,
            sftp_dock_side: SftpDockSide::Sidebar,
        };
        settings.save_to(&path).unwrap();
        assert_eq!(UiSettings::load_from(&path), Some(settings));
    }

    #[test]
    fn an_old_file_without_the_new_fields_gets_the_0_2_14_defaults() {
        let (_dir_guard, dir) = temp_dir("old-terminal");
        let path = dir.join("ui-settings.json");
        std::fs::write(&path, br#"{"font_size": 15.0, "cursor": "underline"}"#).unwrap();
        let loaded = UiSettings::load_from(&path)
            .expect("旧文件照常读")
            .sanitized();
        assert!(loaded.cursor_blink, "光标闪烁默认开");
        assert!(loaded.ime_english, "自动英文输入默认开");
        assert!(loaded.show_latency, "延迟徽标默认开");
        assert_eq!(loaded.cursor, CursorShape::Underline);
    }

    /// V2-U44：关闭前确认、自动重连都默认开；老文件没有这两个字段、值写坏了也按开，
    /// 而且坏值不连累同一份文件里的别的设置。只有明确的 `false` 才关。
    #[test]
    fn close_confirm_and_auto_reconnect_default_on_and_survive_old_or_bad_files() {
        let d = UiSettings::default();
        assert!(d.confirm_close_tab && d.auto_reconnect, "新装默认开");
        let (_dir_guard, dir) = temp_dir("u44-defaults");
        let path = dir.join("ui-settings.json");
        let read = |json: &str| {
            std::fs::write(&path, json.as_bytes()).unwrap();
            UiSettings::load_from(&path).expect("读得出来")
        };
        let old = read(r#"{"font_size": 15.0}"#);
        assert!(
            old.confirm_close_tab && old.auto_reconnect,
            "老文件没有字段"
        );
        for bad in ["\"no\"", "0", "null", "[]", "{}"] {
            let loaded = read(&format!(
                r#"{{"font_size": 15.0, "confirm_close_tab": {bad}, "auto_reconnect": {bad}}}"#
            ));
            assert!(
                loaded.confirm_close_tab && loaded.auto_reconnect,
                "坏值 {bad} 按开"
            );
            assert_eq!(loaded.font_size, 15.0, "坏值 {bad} 不连累别的字段");
        }
        let off = read(r#"{"confirm_close_tab": false, "auto_reconnect": false}"#);
        assert!(
            !off.confirm_close_tab && !off.auto_reconnect,
            "明确关掉的保持关"
        );
    }

    /// V2-U49：行号栏、时间戳栏默认关；老文件没有字段、值写坏了也按关，只有明确的 `true` 才开，
    /// 坏值不连累同一份文件里的别的设置；恢复本页默认会把它们关掉（见 `resetting_the_terminal_page...`）。
    #[test]
    fn gutter_switches_default_off_and_survive_old_or_bad_files() {
        let d = UiSettings::default();
        assert!(!d.show_line_numbers && !d.show_timestamps, "新装默认关");
        let (_dir_guard, dir) = temp_dir("u49-defaults");
        let path = dir.join("ui-settings.json");
        let read = |json: &str| {
            std::fs::write(&path, json.as_bytes()).unwrap();
            UiSettings::load_from(&path).expect("读得出来")
        };
        let old = read(r#"{"font_size": 15.0}"#);
        assert!(
            !old.show_line_numbers && !old.show_timestamps,
            "老文件没有字段"
        );
        for bad in ["\"yes\"", "1", "null", "[]", "{}"] {
            let loaded = read(&format!(
                r#"{{"font_size": 15.0, "show_line_numbers": {bad}, "show_timestamps": {bad}}}"#
            ));
            assert!(
                !loaded.show_line_numbers && !loaded.show_timestamps,
                "坏值 {bad} 按关"
            );
            assert_eq!(loaded.font_size, 15.0, "坏值 {bad} 不连累别的字段");
        }
        let on = read(r#"{"show_line_numbers": true, "show_timestamps": true}"#);
        assert!(
            on.show_line_numbers && on.show_timestamps,
            "明确开着的保持开"
        );
    }

    /// V2-U50：「标出 AI 执行的命令」默认开；老文件没有字段、值写坏了也按开，只有明确的 `false` 才关，
    /// 坏值不连累同一份文件里的别的设置。
    #[test]
    fn ai_command_marks_default_on_and_survive_old_or_bad_files() {
        assert!(UiSettings::default().mark_ai_commands, "新装默认开");
        let (_dir_guard, dir) = temp_dir("u50-defaults");
        let path = dir.join("ui-settings.json");
        let read = |json: &str| {
            std::fs::write(&path, json.as_bytes()).unwrap();
            UiSettings::load_from(&path).expect("读得出来")
        };
        assert!(
            read(r#"{"font_size": 15.0}"#).mark_ai_commands,
            "老文件没有字段"
        );
        for bad in ["\"no\"", "0", "null", "[]", "{}"] {
            let loaded = read(&format!(
                r#"{{"font_size": 15.0, "mark_ai_commands": {bad}}}"#
            ));
            assert!(loaded.mark_ai_commands, "坏值 {bad} 按开");
            assert_eq!(loaded.font_size, 15.0, "坏值 {bad} 不连累别的字段");
        }
        assert!(
            !read(r#"{"mark_ai_commands": false}"#).mark_ai_commands,
            "明确关掉的保持关"
        );
    }

    /// V2-U51：「允许远端程序写入剪贴板」默认开；老文件没有字段、值写坏了也按开，只有明确的 `false` 才关，
    /// 坏值不连累同一份文件里的别的设置。
    #[test]
    fn remote_clipboard_write_defaults_on_and_survives_old_or_bad_files() {
        assert!(UiSettings::default().osc52_write, "新装默认开");
        let (_dir_guard, dir) = temp_dir("u51-defaults");
        let path = dir.join("ui-settings.json");
        let read = |json: &str| {
            std::fs::write(&path, json.as_bytes()).unwrap();
            UiSettings::load_from(&path).expect("读得出来")
        };
        assert!(read(r#"{"font_size": 15.0}"#).osc52_write, "老文件没有字段");
        for bad in ["\"no\"", "0", "null", "[]", "{}"] {
            let loaded = read(&format!(r#"{{"font_size": 15.0, "osc52_write": {bad}}}"#));
            assert!(loaded.osc52_write, "坏值 {bad} 按开");
            assert_eq!(loaded.font_size, 15.0, "坏值 {bad} 不连累别的字段");
        }
        assert!(
            !read(r#"{"osc52_write": false}"#).osc52_write,
            "明确关掉的保持关"
        );
        // 关着的状态能存盘再读回来（不是每次启动都变回开）。
        let off = UiSettings {
            osc52_write: false,
            ..UiSettings::default()
        };
        off.save_to(&path).unwrap();
        assert!(!UiSettings::load_from(&path).unwrap().osc52_write);
    }

    #[test]
    fn alt_screen_scrollback_defaults_on_and_survives_old_or_bad_files() {
        assert!(UiSettings::default().alt_screen_scrollback, "新装默认开");
        let (_dir_guard, dir) = temp_dir("alt-scrollback-defaults");
        let path = dir.join("ui-settings.json");
        let read = |json: &str| {
            std::fs::write(&path, json.as_bytes()).unwrap();
            UiSettings::load_from(&path).expect("读得出来")
        };
        assert!(
            read(r#"{"font_size": 15.0}"#).alt_screen_scrollback,
            "老文件没有字段"
        );
        for bad in ["\"no\"", "0", "null", "[]", "{}"] {
            let loaded = read(&format!(
                r#"{{"font_size": 15.0, "alt_screen_scrollback": {bad}}}"#
            ));
            assert!(loaded.alt_screen_scrollback, "坏值 {bad} 按开");
            assert_eq!(loaded.font_size, 15.0, "坏值 {bad} 不连累别的字段");
        }
        assert!(
            !read(r#"{"alt_screen_scrollback": false}"#).alt_screen_scrollback,
            "明确关掉的保持关"
        );
        let off = UiSettings {
            alt_screen_scrollback: false,
            ..UiSettings::default()
        };
        off.save_to(&path).unwrap();
        assert!(!UiSettings::load_from(&path).unwrap().alt_screen_scrollback);
    }

    #[test]
    fn a_stored_cursor_shape_is_kept_and_a_missing_one_gets_the_new_default() {
        let (_dir_guard, dir) = temp_dir("cursor-default");
        let path = dir.join("ui-settings.json");
        std::fs::write(&path, br#"{"font_size": 15.0, "cursor": "block"}"#).unwrap();
        let kept = UiSettings::load_from(&path).expect("旧文件照常读");
        assert_eq!(kept.cursor, CursorShape::Block, "存过方块的用户不被改");
        std::fs::write(&path, br#"{"font_size": 15.0}"#).unwrap();
        let fresh = UiSettings::load_from(&path).expect("旧文件照常读");
        assert_eq!(
            fresh.cursor,
            CursorShape::Underline,
            "没存过光标样式的用下划线"
        );
    }

    #[test]
    fn the_bar_cursor_round_trips_as_bar() {
        let json = serde_json::to_string(&CursorShape::Bar).unwrap();
        assert_eq!(json, "\"bar\"");
        assert_eq!(
            serde_json::from_str::<CursorShape>(&json).unwrap(),
            CursorShape::Bar
        );
    }

    #[test]
    fn missing_file_falls_back() {
        let (_dir_guard, dir) = temp_dir("missing");
        assert_eq!(UiSettings::load_from(&dir.join("nope.json")), None);
        assert_eq!(
            UiSettings::load_from(&dir.join("nope.json")).unwrap_or_default(),
            UiSettings::default()
        );
    }

    #[test]
    fn corrupt_file_falls_back() {
        let (_dir_guard, dir) = temp_dir("corrupt");
        let path = dir.join("ui-settings.json");
        std::fs::write(&path, b"{ not json").unwrap();
        assert_eq!(UiSettings::load_from(&path), None);
    }

    #[test]
    fn a_leftover_external_editor_field_from_a_dev_build_is_ignored() {
        // 外部编辑器按 0.2.14 / R-8 已经移除；开发期写进 ui-settings.json 的字段必须能正常读，不报错。
        let (_dir_guard, dir) = temp_dir("leftover-external");
        let path = dir.join("ui-settings.json");
        std::fs::write(
            &path,
            br#"{"font_size": 15.0, "external_editor": "notepad"}"#,
        )
        .unwrap();
        let settings = UiSettings::load_from(&path).expect("多余字段不能让读取失败");
        assert_eq!(settings.font_size, 15.0);
    }

    #[test]
    fn unknown_fields_and_missing_fields_are_tolerated() {
        let (_dir_guard, dir) = temp_dir("partial");
        let path = dir.join("ui-settings.json");
        std::fs::write(&path, br#"{"font_size": 16.0, "future_field": 1}"#).unwrap();
        let settings = UiSettings::load_from(&path).unwrap();
        assert_eq!(settings.font_size, 16.0);
        assert_eq!(settings.line_height, DEFAULT_LINE_HEIGHT);
        // 没写过的字段取新用户默认：跟随系统（读不到时深色）、GitHub / 石墨、终端跟随皮肤，回滚 10000 行。
        assert!(settings.dark && settings.follow_system);
        assert_eq!(settings.skin_dark, "graphite");
        assert_eq!(settings.skin_light, "github-light");
        assert_eq!(settings.terminal_theme, "skin");
        assert_eq!(settings.scrollback, 10_000);
        assert_eq!(settings.font_family, DEFAULT_FONT_FAMILY);
        assert!(!settings.copy_on_select);
        assert!(!settings.right_click_paste, "右键默认弹菜单，不再直接粘贴");
        assert!(settings.confirm_multiline);
        assert!(settings.highlight_enabled);
        assert!(!settings.start_hidden);
        assert_eq!(settings.bracketed_paste, BracketedPaste::Auto);
    }

    #[test]
    fn system_theme_resolution() {
        assert!(!resolve_dark(true, false, Some(true)));
        assert!(resolve_dark(true, false, Some(false)));
        assert!(resolve_dark(true, true, None), "读不到系统值用已保存的回退");
        assert!(resolve_dark(false, true, Some(true)), "手动深色不听系统");
        assert!(!resolve_dark(false, false, Some(false)));
    }

    #[test]
    fn bracketed_paste_cycles_and_wraps() {
        assert_eq!(BracketedPaste::Auto.next(), BracketedPaste::On);
        assert_eq!(BracketedPaste::On.next(), BracketedPaste::Off);
        assert_eq!(BracketedPaste::Off.next(), BracketedPaste::Auto);

        assert!(BracketedPaste::Auto.wraps(true));
        assert!(!BracketedPaste::Auto.wraps(false));
        assert!(BracketedPaste::On.wraps(false));
        assert!(!BracketedPaste::Off.wraps(true));
    }

    #[test]
    fn the_new_install_defaults() {
        let s = UiSettings::default();
        assert!(s.follow_system, "新装默认跟随系统");
        assert!(s.dark, "读不到系统明暗时的回退是深色");
        assert_eq!(
            (s.skin_light.as_str(), s.skin_dark.as_str()),
            ("github-light", "graphite")
        );
        assert_eq!(s.terminal_theme, "skin", "终端配色默认跟随皮肤");
        assert_eq!(s.font_family, DEFAULT_FONT_FAMILY);
        #[cfg(windows)]
        assert_eq!(
            s.font_family,
            "JetBrains Mono, Cascadia Mono, Consolas, monospace"
        );
        #[cfg(not(windows))]
        assert!(
            s.font_family
                .starts_with("JetBrains Mono, DejaVu Sans Mono")
        );
        assert_eq!((s.font_size, s.line_height), (12.0, 1.3));
        assert_eq!(s.scrollback, 10_000);
        assert_eq!(s.cursor, CursorShape::Underline, "光标默认下划线");
        assert!(s.highlight_enabled);
        // 默认值本身不能被 sanitized 改掉。
        assert_eq!(s.clone().sanitized(), s);
    }

    #[test]
    fn a_saved_choice_is_not_replaced_by_the_new_defaults() {
        // 老文件里存过浅色：升级后仍然是浅色，不会被新的「默认深色」改掉。
        let (_dir_guard, dir) = temp_dir("keeps-saved-light");
        let path = dir.join("ui-settings.json");
        std::fs::write(
            &path,
            br#"{"dark": false, "font_size": 14.0, "line_height": 1.35}"#,
        )
        .unwrap();
        let settings = UiSettings::load_from(&path).unwrap().sanitized();
        assert!(!settings.dark);
        assert_eq!(settings.font_size, 14.0);
        assert_eq!(settings.line_height, 1.35);
    }

    #[test]
    fn a_saved_right_click_paste_choice_wins_over_the_new_default() {
        // V2-U25 把默认改成关：存过「开」的老用户仍是开，存过「关」的仍是关，只有从没写过这一项的才取新默认。
        let (_dir_guard, dir) = temp_dir("keeps-saved-right-click");
        let path = dir.join("ui-settings.json");
        std::fs::write(&path, br#"{"right_click_paste": true}"#).unwrap();
        let on = UiSettings::load_from(&path).unwrap().sanitized();
        assert!(on.right_click_paste);
        std::fs::write(&path, br#"{"right_click_paste": false}"#).unwrap();
        let off = UiSettings::load_from(&path).unwrap().sanitized();
        assert!(!off.right_click_paste);
        std::fs::write(&path, br#"{"font_size": 14.0}"#).unwrap();
        let unset = UiSettings::load_from(&path).unwrap().sanitized();
        assert!(!unset.right_click_paste);
        // 打开后存盘再读回来，还是开。
        let saved = UiSettings {
            right_click_paste: true,
            ..Default::default()
        };
        saved.save_to(&path).unwrap();
        assert!(UiSettings::load_from(&path).unwrap().right_click_paste);
    }

    #[test]
    fn scrollback_is_bounded_to_the_0_2_14_range() {
        let low = UiSettings {
            scrollback: 3,
            ..Default::default()
        }
        .sanitized();
        assert_eq!(low.scrollback, MIN_SCROLLBACK);
        let high = UiSettings {
            scrollback: usize::MAX,
            ..Default::default()
        }
        .sanitized();
        assert_eq!(high.scrollback, MAX_SCROLLBACK);
        let ok = UiSettings {
            scrollback: 25_000,
            ..Default::default()
        }
        .sanitized();
        assert_eq!(ok.scrollback, 25_000);
        // 范围和同步校验一致（0.2.14 的 terminal_scrollback：1000～100000）。
        assert_eq!((MIN_SCROLLBACK, MAX_SCROLLBACK), (1_000, 100_000));
    }

    #[test]
    fn appearance_choices_that_do_not_exist_fall_back() {
        let settings = UiSettings {
            skin_light: "nope".to_owned(),
            skin_dark: "paper".to_owned(), // 浅色皮肤放进深色位
            terminal_theme: "system-github-light".to_owned(),
            font_family: "  ".to_owned(),
            ..Default::default()
        }
        .sanitized();
        assert_eq!(settings.skin_light, "github-light");
        assert_eq!(settings.skin_dark, "graphite");
        assert_eq!(settings.terminal_theme, "skin");
        assert_eq!(settings.font_family, DEFAULT_FONT_FAMILY);
        // 存在的选择原样保留。
        let kept = UiSettings {
            skin_light: "ayu-light".to_owned(),
            skin_dark: "kanagawa".to_owned(),
            terminal_theme: "gruvbox-dark".to_owned(),
            font_family: " Consolas ".to_owned(),
            ..Default::default()
        }
        .sanitized();
        assert_eq!(kept.skin_light, "ayu-light");
        assert_eq!(kept.skin_dark, "kanagawa");
        assert_eq!(kept.terminal_theme, "gruvbox-dark");
        assert_eq!(kept.font_family, "Consolas");
    }

    #[test]
    fn font_family_must_be_plain_and_short() {
        assert_eq!(
            sanitize_font_family("Fira Code, monospace"),
            "Fira Code, monospace"
        );
        assert_eq!(sanitize_font_family(""), DEFAULT_FONT_FAMILY);
        let bad_control = String::from("Consolas") + &char::from(7u8).to_string();
        assert_eq!(sanitize_font_family(&bad_control), DEFAULT_FONT_FAMILY);
        assert_eq!(sanitize_font_family(&"x".repeat(201)), DEFAULT_FONT_FAMILY);
        assert_eq!(sanitize_font_family(&"x".repeat(200)), "x".repeat(200));
    }

    #[test]
    fn out_of_range_values_are_clamped() {
        let settings = UiSettings {
            font_size: 99.0,
            line_height: 0.2,
            ..Default::default()
        }
        .sanitized();
        assert_eq!(settings.font_size, MAX_FONT_SIZE);
        assert_eq!(settings.line_height, MIN_LINE_HEIGHT);
        // 0.2.14 的行高上限是 1.6、字号下限 10。
        let wide = UiSettings {
            font_size: 6.0,
            line_height: 2.0,
            ..Default::default()
        }
        .sanitized();
        assert_eq!(wide.font_size, MIN_FONT_SIZE);
        assert_eq!(wide.line_height, MAX_LINE_HEIGHT);

        let settings = UiSettings {
            font_size: f32::NAN,
            line_height: f32::INFINITY,
            ..Default::default()
        }
        .sanitized();
        assert_eq!(settings.font_size, DEFAULT_FONT_SIZE);
        assert_eq!(settings.line_height, DEFAULT_LINE_HEIGHT);
    }

    #[test]
    fn save_creates_parent_directory() {
        let (_dir_guard, dir) = temp_dir("nested");
        let path = dir.join("a").join("b").join("ui-settings.json");
        UiSettings::default().save_to(&path).unwrap();
        assert!(path.exists());
        assert!(!path.with_extension("json.tmp").exists());
    }

    /// V2-U60：终端背景不透明度默认 100%、背景效果默认按本机；老文件没有字段、值写坏了退回默认，
    /// 坏值不连累同一份文件里的别的设置。
    #[test]
    fn translucency_defaults_apply_to_old_and_bad_files() {
        let d = UiSettings::default();
        assert_eq!(d.terminal_opacity, 100, "新装默认完全不透明");
        assert_eq!(d.window_backdrop, WindowBackdrop::platform_default());
        let (_dir_guard, dir) = temp_dir("u60-defaults");
        let path = dir.join("ui-settings.json");
        let read = |json: &str| {
            std::fs::write(&path, json.as_bytes()).unwrap();
            UiSettings::load_from(&path).expect("读得出来")
        };
        let old = read(r#"{"font_size": 15.0}"#);
        assert_eq!(old.terminal_opacity, 100, "老文件没有字段");
        assert_eq!(old.window_backdrop, WindowBackdrop::platform_default());
        for bad in [
            "\"70\"", "true", "null", "[]", "{}", "0", "-5", "1000", "47.4",
        ] {
            let loaded = read(&format!(
                r#"{{"font_size": 15.0, "terminal_opacity": {bad}}}"#
            ));
            assert_eq!(loaded.terminal_opacity, 100, "坏值 {bad} 按 100");
            assert_eq!(loaded.font_size, 15.0, "坏值 {bad} 不连累别的字段");
        }
        for bad in ["\"acrylic\"", "\"\"", "1", "null", "[]", "true"] {
            let loaded = read(&format!(
                r#"{{"font_size": 15.0, "window_backdrop": {bad}}}"#
            ));
            assert_eq!(
                loaded.window_backdrop,
                WindowBackdrop::platform_default(),
                "坏值 {bad} 按本机默认"
            );
            assert_eq!(loaded.font_size, 15.0, "坏值 {bad} 不连累别的字段");
        }
    }

    #[test]
    fn translucency_values_are_kept_and_snapped_when_valid() {
        let (_dir_guard, dir) = temp_dir("u60-values");
        let path = dir.join("ui-settings.json");
        let read = |json: &str| {
            std::fs::write(&path, json.as_bytes()).unwrap();
            UiSettings::load_from(&path).expect("读得出来")
        };
        assert_eq!(read(r#"{"terminal_opacity": 70}"#).terminal_opacity, 70);
        assert_eq!(read(r#"{"terminal_opacity": 50}"#).terminal_opacity, 50);
        assert_eq!(read(r#"{"terminal_opacity": 100}"#).terminal_opacity, 100);
        // 小数、不在步长上的值：收到最近的 5 的倍数。
        assert_eq!(read(r#"{"terminal_opacity": 72}"#).terminal_opacity, 70);
        assert_eq!(read(r#"{"terminal_opacity": 82.5}"#).terminal_opacity, 85);
        assert_eq!(
            read(r#"{"window_backdrop": "transparent"}"#).window_backdrop,
            WindowBackdrop::Transparent
        );
        assert_eq!(
            read(r#"{"window_backdrop": "blur"}"#).window_backdrop,
            WindowBackdrop::Blur
        );
        // Mica 写在文件里就保留（可能是别的电脑拷来的）；用不了时由套用的地方退回模糊。
        assert_eq!(
            read(r#"{"window_backdrop": "mica"}"#).window_backdrop,
            WindowBackdrop::Mica
        );
        // 存盘再读回来不变。
        let custom = UiSettings {
            terminal_opacity: 65,
            window_backdrop: WindowBackdrop::Transparent,
            ..UiSettings::default()
        };
        custom.save_to(&path).unwrap();
        let back = UiSettings::load_from(&path).unwrap();
        assert_eq!(back.terminal_opacity, 65);
        assert_eq!(back.window_backdrop, WindowBackdrop::Transparent);
        // `sanitized` 把手工塞进来的越界值收回默认。
        let wild = UiSettings {
            terminal_opacity: 20,
            ..UiSettings::default()
        }
        .sanitized();
        assert_eq!(wild.terminal_opacity, 100);
    }

    /// V2-U60：这两个设置只存在本机，不进云同步。同步包按「设置键白名单」（`SETTINGS_SYNC_CLASS`）收发，
    /// `ui-settings.json` 本身不在同步范围里；这里再确认它们的键没有被登记成「同步」，以后谁把它们加进白名单会在这里失败。
    #[test]
    fn translucency_settings_are_never_synced() {
        let json = serde_json::to_value(UiSettings::default()).unwrap();
        for key in ["terminal_opacity", "window_backdrop"] {
            assert!(
                json.get(key).is_some(),
                "{key} 应该存在 ui-settings.json 里"
            );
            assert!(
                !zeeterm_core::sync::settings::is_synced(key),
                "{key} 不能进同步白名单"
            );
            assert_eq!(
                zeeterm_core::sync::settings::sync_mode(key),
                Some(zeeterm_core::sync::settings::SyncMode::LocalOnly),
                "{key} 要明确归类为只在本机"
            );
        }
    }
}
