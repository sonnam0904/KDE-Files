#![allow(dead_code)]
// Windows: không mở cửa sổ console kèm theo ứng dụng GUI.
#![cfg_attr(windows, windows_subsystem = "windows")]
//! KDE Files — trình quản lý file phong cách KDE Dolphin, viết bằng Rust + GPUI.
//!
//! Kiến trúc:
//! - `window`  : cửa sổ chính (toolbar, thẻ, chia đôi, panel, menu, hộp thoại, tác vụ nền)
//! - `pane`    : vùng xem một thư mục (3 chế độ xem ảo hoá, chọn, đổi tên, lọc, tìm kiếm)
//! - `fsmodel` : đọc thư mục song song, sắp xếp tự nhiên, định dạng
//! - `ops`     : sao chép/di chuyển/thùng rác/hoàn tác/mở bằng ứng dụng
//! - `mime`, `icons` : cơ sở dữ liệu MIME + icon theme freedesktop (Breeze)
//! - `thumbs`  : ảnh thu nhỏ giải mã nền, có giới hạn bộ nhớ

mod archive;
#[cfg(target_os = "linux")]
mod clipboard;
#[cfg(not(target_os = "linux"))]
#[path = "clipboard_stub.rs"]
mod clipboard;
mod copier;
mod fsmodel;
mod git;
mod icons;
mod mime;
mod ops;
mod pane;
mod places;
mod settings;
mod share;
mod sys;
mod tags;
mod text_input;
mod theme;
mod thumbs;
mod ui;
mod window;

use std::path::PathBuf;

use gpui::{App, AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};

fn main() {
    let start = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .map(|p| if p.is_absolute() { p } else { std::env::current_dir().unwrap_or_default().join(p) })
        .filter(|p| p.is_dir())
        .unwrap_or_else(places::home_dir);

    // Nạp trước CSDL MIME và chỉ mục ứng dụng trên luồng nền.
    std::thread::spawn(|| {
        let _ = mime::db();
    });
    ops::warm_app_index();
    share::warm();

    Application::new().run(move |cx: &mut App| {
        let settings = settings::Settings::load();
        cx.set_global(theme::Theme::for_mode(settings.theme));
        let (w, h) = (settings.window_w.max(640.), settings.window_h.max(400.));
        cx.set_global(settings);
        thumbs::init(cx);
        text_input::bind_keys(cx);
        window::bind_keys(cx);

        let bounds = Bounds::centered(None, size(px(w), px(h)), cx);
        let win = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions { title: Some("KDE Files".into()), ..Default::default() }),
                    app_id: Some("kde-files".into()),
                    window_min_size: Some(size(px(560.), px(360.))),
                    ..Default::default()
                },
                |window, cx| cx.new(|cx| window::MainWindow::new(start.clone(), window, cx)),
            )
            .expect("không mở được cửa sổ");
        let _ = win;
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.global::<settings::Settings>().save();
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}
