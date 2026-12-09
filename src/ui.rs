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
        .rounded(px(4.))
        .border_1()
        .border_color(gpui::transparent_black())
        .child(action_icon(icon_name, cx).when(!enabled, |i| i.opacity(0.4)));
    if let Some(l) = label {
        b = b.child(
            div()
                .text_color(if enabled { th.text } else { th.text_disabled })
                .child(SharedString::from(l.to_string())),
        );
    }
    if active {
        b = b.bg(th.button_pressed).border_color(th.sel_border);
    }
    if enabled {
        let hover = th.button_hover;
        let border = th.hover_border;
        b = b.hover(move |s| s.bg(hover).border_color(border)).cursor_pointer();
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
    let hover = th.button_hover;
    div()
        .id(id)
        .px(px(14.))
        .py(px(5.))
        .min_w(px(80.))
        .flex()
        .justify_center()
        .rounded(px(4.))
        .border_1()
        .border_color(if primary { th.accent } else { th.border_strong })
        .bg(if primary { th.sel_bg } else { th.window_bg })
        .text_color(th.text)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .on_click(on_click)
        .child(label.into())
        .into_any_element()
}

pub fn separator_v(cx: &App) -> Div {
    div().w(px(1.)).h(px(20.)).mx(px(3.)).bg(theme(cx).border)
}
