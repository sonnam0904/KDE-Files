//! Bảng màu flat hiện đại — sáng & tối. Lưu dưới dạng Global để mọi view đọc.

use gpui::{App, Global, Hsla, Rgba, rgb, rgba};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ThemeMode {
    Light,
    Dark,
}

#[derive(Clone)]
pub struct Theme {
    pub mode: ThemeMode,
    /// Nền cửa sổ (panel Places, status bar).
    pub window_bg: Rgba,
    /// Nền vùng xem file.
    pub view_bg: Rgba,
    /// Nền xen kẽ hàng ở chế độ Chi tiết.
    pub view_alt_bg: Rgba,
    /// Nền thanh công cụ / tiêu đề (Header color group của Plasma 6).
    pub header_bg: Rgba,
    pub text: Rgba,
    pub text_muted: Rgba,
    pub text_disabled: Rgba,
    pub border: Rgba,
    pub border_strong: Rgba,
    pub accent: Rgba,
    pub accent_text: Rgba,
    /// Nền mục được chọn.
    pub sel_bg: Rgba,
    pub sel_border: Rgba,
    /// Nền mục được hover.
    pub hover_bg: Rgba,
    pub hover_border: Rgba,
    pub button_hover: Rgba,
    pub button_pressed: Rgba,
    pub input_bg: Rgba,
    pub menu_bg: Rgba,
    pub shadow: Hsla,
    pub danger: Rgba,
    pub overlay: Rgba,
    /// Thư mục icon theme (breeze / breeze-dark).
    pub icon_theme: &'static str,
}

impl Global for Theme {}

impl Theme {
    pub fn light() -> Self {
        Self {
            mode: ThemeMode::Light,
            window_bg: rgb(0xf4f5f7),
            view_bg: rgb(0xffffff),
            view_alt_bg: rgb(0xf9fafb),
            header_bg: rgb(0xf4f5f7),
            text: rgb(0x1f2329),
            text_muted: rgb(0x687180),
            text_disabled: rgb(0xa6adb8),
            border: rgba(0x0f172a14),
            border_strong: rgba(0x0f172a26),
            accent: rgb(0x3b82f6),
            accent_text: rgb(0xffffff),
            sel_bg: rgba(0x3b82f629),
            sel_border: rgba(0x3b82f666),
            hover_bg: rgba(0x0f172a0b),
            hover_border: rgba(0x0f172a00),
            button_hover: rgba(0x0f172a0f),
            button_pressed: rgba(0x3b82f62b),
            input_bg: rgb(0xffffff),
            menu_bg: rgb(0xffffff),
            shadow: gpui::hsla(220. / 360., 0.3, 0.1, 0.16),
            danger: rgb(0xef4444),
            overlay: rgba(0x0f172a4d),
            icon_theme: "breeze",
        }
    }

    pub fn dark() -> Self {
        Self {
            mode: ThemeMode::Dark,
            window_bg: rgb(0x1b1c20),
            view_bg: rgb(0x141518),
            view_alt_bg: rgb(0x18191c),
            header_bg: rgb(0x1b1c20),
            text: rgb(0xe8eaed),
            text_muted: rgb(0x9aa1ab),
            text_disabled: rgb(0x5f6670),
            border: rgba(0xffffff14),
            border_strong: rgba(0xffffff26),
            accent: rgb(0x3b82f6),
            accent_text: rgb(0xffffff),
            sel_bg: rgba(0x3b82f64d),
            sel_border: rgba(0x3b82f680),
            hover_bg: rgba(0xffffff0d),
            hover_border: rgba(0xffffff00),
            button_hover: rgba(0xffffff12),
            button_pressed: rgba(0x3b82f63d),
            input_bg: rgb(0x111215),
            menu_bg: rgb(0x23252a),
            shadow: gpui::hsla(0., 0., 0., 0.5),
            danger: rgb(0xf87171),
            overlay: rgba(0x00000080),
            icon_theme: "breeze-dark",
        }
    }

    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Light => Self::light(),
            ThemeMode::Dark => Self::dark(),
        }
    }
}

pub fn theme(cx: &App) -> &Theme {
    cx.global::<Theme>()
}

/// Kích thước chữ chuẩn.
pub const FONT_SIZE: f32 = 13.0;
/// Inter (nhúng sẵn trong binary — giao diện giống nhau trên mọi máy, đủ dấu tiếng Việt).
pub const FONT_FAMILY: &str = "Inter";
/// Bo góc chuẩn (nút, ô nhập, mục chọn) và bo góc lớn (menu, hộp thoại).
pub const RADIUS: f32 = 6.0;
pub const RADIUS_LG: f32 = 10.0;

/// Nạp font Inter nhúng trong binary (giấy phép OFL — assets/fonts/OFL.txt).
pub fn load_fonts(cx: &App) {
    let fonts: Vec<std::borrow::Cow<'static, [u8]>> = vec![
        std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/Inter-Regular.ttf")),
        std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/Inter-Medium.ttf")),
        std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/Inter-SemiBold.ttf")),
        std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/Inter-Bold.ttf")),
    ];
    if let Err(e) = cx.text_system().add_fonts(fonts) {
        eprintln!("kde-files: không nạp được font Inter: {e}");
    }
}
