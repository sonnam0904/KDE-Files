//! Bảng màu Breeze (Plasma 6) — sáng & tối. Lưu dưới dạng Global để mọi view đọc.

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
            window_bg: rgb(0xeff0f1),
            view_bg: rgb(0xffffff),
            view_alt_bg: rgb(0xf7f7f8),
            header_bg: rgb(0xdee0e2),
            text: rgb(0x232629),
            text_muted: rgb(0x707d8a),
            text_disabled: rgb(0xa0a8b0),
            border: rgba(0x23262922),
            border_strong: rgba(0x23262940),
            accent: rgb(0x3daee9),
            accent_text: rgb(0xffffff),
            sel_bg: rgba(0x3daee955),
            sel_border: rgba(0x3daee9cc),
            hover_bg: rgba(0x3daee922),
            hover_border: rgba(0x3daee966),
            button_hover: rgba(0x3daee933),
            button_pressed: rgba(0x3daee966),
            input_bg: rgb(0xffffff),
            menu_bg: rgb(0xffffff),
            shadow: gpui::hsla(0., 0., 0., 0.25),
            danger: rgb(0xda4453),
            overlay: rgba(0x00000040),
            icon_theme: "breeze",
        }
    }

    pub fn dark() -> Self {
        Self {
            mode: ThemeMode::Dark,
            window_bg: rgb(0x202326),
            view_bg: rgb(0x141618),
            view_alt_bg: rgb(0x1b1d20),
            header_bg: rgb(0x292c30),
            text: rgb(0xfcfcfc),
            text_muted: rgb(0xa1a9b1),
            text_disabled: rgb(0x6e757c),
            border: rgba(0xfcfcfc1f),
            border_strong: rgba(0xfcfcfc3a),
            accent: rgb(0x3daee9),
            accent_text: rgb(0xffffff),
            sel_bg: rgba(0x3daee955),
            sel_border: rgba(0x3daee9cc),
            hover_bg: rgba(0x3daee926),
            hover_border: rgba(0x3daee966),
            button_hover: rgba(0x3daee933),
            button_pressed: rgba(0x3daee966),
            input_bg: rgb(0x141618),
            menu_bg: rgb(0x292c30),
            shadow: gpui::hsla(0., 0., 0., 0.5),
            danger: rgb(0xda4453),
            overlay: rgba(0x00000066),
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

/// Kích thước chữ chuẩn (≈10pt Noto Sans của KDE).
pub const FONT_SIZE: f32 = 13.0;
pub const FONT_FAMILY: &str = "Noto Sans";
