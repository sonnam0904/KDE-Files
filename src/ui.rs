//! Các thành phần giao diện nhỏ dùng chung.

use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, Img, IntoElement, ParentElement, SharedString, Stateful,
    Styled, Window, div, img, prelude::*, px,
};

use crate::icons;
use crate::theme::theme;

/// Ảnh icon từ đường dẫn file (SVG/PNG), cỡ cố định.
pub fn icon(path: SharedString, size: f32) -> Img {
    // Phải truyền Path: chuỗi "/usr/..." sẽ bị gpui hiểu nhầm là URI (tải qua HTTP).
    img(std::path::Path::new(path.as_ref())).size(px(size)).flex_none()
}

/// Icon hành động theo tên (thanh công cụ, menu), theo theme hiện hành.
pub fn action_icon(name: &str, cx: &App) -> Img {
    icon(icons::action(theme(cx).icon_theme, name), 16.)
}

/// Nút phẳng trên thanh công cụ (kiểu Breeze).
pub fn tool_button(
    id: impl Into<ElementId>,
    icon_name: &str,
    label: Option<&str>,
    active: bool,
    enabled: bool,
    cx: &App,
) -> Stateful<Div> {
    let th = theme(cx);
    let mut b = div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .h(px(30.))
        .px(px(7.))
        .rounded(px(crate::theme::RADIUS))
        .child(action_icon(icon_name, cx).when(!enabled, |i| i.opacity(0.4)));
    if let Some(l) = label {
        b = b.child(
            div()
                .text_color(if enabled { th.text } else { th.text_disabled })
                .child(SharedString::from(l.to_string())),
        );
    }
    if active {
        b = b.bg(th.button_pressed);
    }
    if enabled {
        let hover = if active { th.button_pressed } else { th.button_hover };
        b = b.hover(move |s| s.bg(hover)).cursor_pointer();
    }
    b
}

/// Nút chữ trong hộp thoại.
pub fn dialog_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    primary: bool,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let th = theme(cx);
    // Nút chính: nền accent đặc; nút phụ: nền xám nhạt, không viền.
    let (bg, fg) = if primary { (th.accent, th.accent_text) } else { (th.button_hover, th.text) };
    let hover_op = 0.85;
    div()
        .id(id)
        .px(px(16.))
        .py(px(6.))
        .min_w(px(84.))
        .flex()
        .justify_center()
        .rounded(px(crate::theme::RADIUS))
        .bg(bg)
        .text_color(fg)
        .font_weight(gpui::FontWeight::MEDIUM)
        .cursor_pointer()
        .hover(move |s| s.opacity(hover_op))
        .on_click(on_click)
        .child(label.into())
        .into_any_element()
}

pub fn separator_v(cx: &App) -> Div {
    div().w(px(1.)).h(px(20.)).mx(px(3.)).bg(theme(cx).border)
}
