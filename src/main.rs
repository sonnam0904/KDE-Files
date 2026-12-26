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
mod defaults;
mod flaticons;
mod glyphs;
mod fsmodel;
mod git;
mod icons;
mod keystore;
mod mime;
#[cfg(target_os = "linux")]
mod net;
mod ops;
mod perms;
mod pane;
mod places;
mod rename;
mod search;
mod settings;
mod share;
mod single;
mod sys;
mod tags;
mod text_input;
mod tg;
mod theme;
mod thumbs;
mod ui;
mod update;
mod window;
#[cfg(target_os = "linux")]
mod xdnd;

use std::path::PathBuf;

use gpui::{App, Application};

fn main() {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let quit = args.iter().any(|a| a == "--quit");
    let daemon = args.iter().any(|a| a == "--daemon");
    if args.iter().any(|a| a == "--check-update") {
        std::process::exit(update::cli_check());
    }
    if args.iter().any(|a| a == single::HOLD_NAME_ARG) {
        single::hold_dbus_name();
        return;
    }
    let set_default = args.iter().any(|a| a == "--set-default");
    if set_default || args.iter().any(|a| a == "--unset-default") {
        std::process::exit(run_default_command(set_default));
    }
    let arg = args
        .iter()
        .find(|a| !a.as_encoded_bytes().starts_with(b"--"))
        .map(|a| single::uri_to_path(a))
        .map(|p| if p.is_absolute() { p } else { std::env::current_dir().unwrap_or_default().join(p) });
    // Được giao một file (vd. "Mở thư mục chứa"): mở thư mục cha và chọn sẵn file đó.
    let select: Vec<PathBuf> = arg.iter().filter(|p| p.is_file()).cloned().collect();
    let start = arg
        .map(|p| if p.is_file() { p.parent().map(PathBuf::from).unwrap_or(p) } else { p })
        .filter(|p| p.is_dir() || tg::is_path(p))
        .unwrap_or_else(places::home_dir);

    if args.iter().any(|a| a == "--restart") {
        std::process::exit(restart(&start));
    }

    // Đã có instance đang chạy (kể cả chạy nền): giao việc cho nó rồi thoát, không khởi tạo GPUI.
    // `--daemon` mà đã có instance thì không làm gì.
    if !daemon {
        let req = if quit {
            single::Request::Quit
        } else if !select.is_empty() {
            single::Request::Reveal(select.clone())
        } else {
            single::Request::Open(start.clone())
        };
        if single::try_forward(&req) || quit {
            return;
        }
    }
    let requests = single::listen();
    if daemon {
        if requests.is_none() {
            return;
        }
        single::set_daemon();
    } else if requests.is_some() && defaults::background_enabled() {
        // Đang là trình quản lý file mặc định: mở tay (vd. sau `--quit`) cũng phải ở lại nền, nếu
        // không đóng cửa sổ cuối là mất "Mở thư mục chứa".
        single::set_daemon();
    }
    if let Some((tx, _)) = &requests {
        single::serve_dbus(tx.clone());
    }

    // Nạp trước CSDL MIME và chỉ mục ứng dụng trên luồng nền.
    std::thread::spawn(|| {
        let _ = mime::db();
    });
    ops::warm_app_index();
    share::warm();

    Application::new().run(move |cx: &mut App| {
        let settings = settings::Settings::load();
        theme::load_fonts(cx);
        cx.set_global(theme::Theme::for_mode(settings.theme));
        cx.set_global(settings);
        cx.set_global(single::Background::default());
        thumbs::init(cx);
        text_input::bind_keys(cx);
        window::bind_keys(cx);

        if !daemon {
            window::open_main_window(start.clone(), select.clone(), cx);
        }
        cx.on_window_closed(single::on_window_closed).detach();
        if let Some((_, mut rx)) = requests {
            cx.spawn(async move |cx| {
                use futures::StreamExt;
                while let Some(req) = rx.next().await {
                    if cx.update(|cx| single::handle(req, cx)).is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
        cx.activate(true);
    });
}

/// `--restart [thư mục]`: thay instance đang chạy (vd. sau khi cài bản mới) mà không để trình quản
/// lý file khác chiếm mất "Mở thư mục chứa" trong lúc chuyển.
fn restart(start: &std::path::Path) -> i32 {
    if single::instance_running() {
        single::keep_dbus_name();
        single::try_forward(&single::Request::Quit);
        let t = std::time::Instant::now();
        while single::instance_running() {
            if t.elapsed() > std::time::Duration::from_secs(8) {
                eprintln!("Lỗi: KDE Files đang chạy không chịu thoát.");
                return 1;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    let spawned = std::env::current_exe().and_then(|exe| {
        let mut c = std::process::Command::new(exe);
        c.arg(start)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut c, 0);
        c.spawn()
    });
    match spawned {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("Lỗi: {e}");
            1
        }
    }
}

/// `--set-default` / `--unset-default`: in báo cáo ra terminal. Đặt mặc định mà chưa có instance nào
/// chạy thì khởi động luôn chế độ chạy nền (không phải đợi đăng nhập lại).
fn run_default_command(set: bool) -> i32 {
    let result = if set { defaults::set_default() } else { defaults::unset_default() };
    match result {
        Ok(lines) => {
            for l in lines {
                println!("{l}");
            }
            if set && !single::instance_running() {
                let spawned = std::env::current_exe().and_then(|exe| {
                    let mut c = std::process::Command::new(exe);
                    c.arg("--daemon")
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null());
                    #[cfg(unix)]
                    std::os::unix::process::CommandExt::process_group(&mut c, 0);
                    c.spawn()
                });
                if spawned.is_ok() {
                    println!("✓ Đã khởi động KDE Files chạy nền");
                }
            }
            0
        }
        Err(e) => {
            eprintln!("Lỗi: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::single::uri_to_path;
    use std::path::PathBuf;

    #[test]
    fn file_uri_args() {
        let p = |s: &str| uri_to_path(std::ffi::OsStr::new(s));
        assert_eq!(p("/tmp/a b"), PathBuf::from("/tmp/a b"));
        assert_eq!(p("file:///tmp/a%20b"), PathBuf::from("/tmp/a b"));
        assert_eq!(p("file://localhost/tmp/x"), PathBuf::from("/tmp/x"));
        assert_eq!(p("file:///home/s/T%E1%BA%A3i%20v%E1%BB%81"), PathBuf::from("/home/s/Tải về"));
        assert_eq!(p("file:///tmp/100%"), PathBuf::from("/tmp/100%"));
        assert_eq!(p("file:///tmp/%zz"), PathBuf::from("/tmp/%zz"));
    }
}
