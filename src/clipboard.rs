//! Clipboard X11 tự quản lý.
//!
//! Lý do: clipboard X11 của gpui 0.2.2 quảng cáo target `text/plain;charset=utf-8` nhưng trả lỗi
//! khi được yêu cầu, và không có STRING/TEXT/text/plain → nhiều ứng dụng (Chrome/Electron, GTK4…)
//! dán ra rỗng. Nó cũng không hỗ trợ dữ liệu file (`text/uri-list`, `x-special/gnome-copied-files`)
//! nên không dán được file sang Nautilus/Dolphin.
//!
//! Module này giữ quyền sở hữu CLIPBOARD bằng một luồng nền với kết nối X riêng, phục vụ mọi target
//! văn bản phổ biến + target file. Khi ứng dụng khác sao chép, luồng nhận SelectionClear và tự thoát.
//! Trên phiên Wayland thuần (không có DISPLAY) thì dùng clipboard của gpui làm dự phòng.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt, CreateWindowAux, EventMask, PropMode, SelectionNotifyEvent,
    SELECTION_NOTIFY_EVENT, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::CURRENT_TIME;

/// Nội dung đưa lên clipboard.
#[derive(Clone, Debug)]
pub struct Content {
    pub text: String,
    /// Danh sách file (khi Sao chép/Cắt file) và cờ cắt.
    pub files: Option<(Vec<PathBuf>, bool)>,
}

pub fn available() -> bool {
    std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty())
}

pub fn file_uri(p: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut out = String::from("file://");
    for &b in p.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

struct Atoms {
    clipboard: Atom,
    targets: Atom,
    utf8: Atom,
    text: Atom,
    text_plain: Atom,
    text_plain_utf8: Atom,
    text_plain_utf8_up: Atom,
    uri_list: Atom,
    gnome_files: Atom,
    kde_cut: Atom,
    timestamp: Atom,
    property: Atom,
}

fn intern(conn: &RustConnection) -> Option<Atoms> {
    let get = |name: &str| -> Option<Atom> { Some(conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom) };
    Some(Atoms {
        clipboard: get("CLIPBOARD")?,
        targets: get("TARGETS")?,
        utf8: get("UTF8_STRING")?,
        text: get("TEXT")?,
        text_plain: get("text/plain")?,
        text_plain_utf8: get("text/plain;charset=utf-8")?,
        text_plain_utf8_up: get("text/plain;charset=UTF-8")?,
        uri_list: get("text/uri-list")?,
        gnome_files: get("x-special/gnome-copied-files")?,
        kde_cut: get("application/x-kde-cutselection")?,
        timestamp: get("TIMESTAMP")?,
        property: get("KDE_FILES_CLIP")?,
    })
}

/// Ghi lên clipboard hệ thống. Trả về false nếu không làm được (để dùng dự phòng).
pub fn write(content: Content) -> bool {
    if !available() {
        return false;
    }
    let (tx, rx) = std::sync::mpsc::channel::<bool>();
    std::thread::Builder::new()
        .name("clipboard-owner".into())
        .spawn(move || serve(content, tx))
        .ok();
    // Chờ xác nhận đã giành quyền sở hữu (rất nhanh, giới hạn 1 giây).
    rx.recv_timeout(Duration::from_secs(1)).unwrap_or(false)
}

fn serve(content: Content, ready: std::sync::mpsc::Sender<bool>) {
    let Ok((conn, screen)) = x11rb::connect(None) else {
        let _ = ready.send(false);
        return;
    };
    let Some(a) = intern(&conn) else {
        let _ = ready.send(false);
        return;
    };
    let root = conn.setup().roots[screen].root;
    let Ok(win) = conn.generate_id() else {
        let _ = ready.send(false);
        return;
    };
    let ok = conn
        .create_window(0, win, root, 0, 0, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &CreateWindowAux::new())
        .is_ok()
        && conn.set_selection_owner(win, a.clipboard, CURRENT_TIME).is_ok()
        && conn.flush().is_ok();
    let owned = ok
        && conn
            .get_selection_owner(a.clipboard)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.owner == win);
    let _ = ready.send(owned);
    if !owned {
        return;
    }

    // Chuẩn bị dữ liệu cho từng target.
    let uri_list = content
        .files
        .as_ref()
        .map(|(f, _)| f.iter().map(|p| file_uri(p)).collect::<Vec<_>>().join("\r\n") + "\r\n");
    let gnome = content.files.as_ref().map(|(f, cut)| {
        let mut s = String::from(if *cut { "cut" } else { "copy" });
        for p in f {
            s.push('\n');
            s.push_str(&file_uri(p));
        }
        s
    });
    let cut_flag = content.files.as_ref().map(|(_, cut)| if *cut { "1" } else { "0" });
    let mut targets = vec![a.targets, a.timestamp, a.utf8, AtomEnum::STRING.into(), a.text, a.text_plain, a.text_plain_utf8, a.text_plain_utf8_up];
    if content.files.is_some() {
        targets.extend([a.uri_list, a.gnome_files, a.kde_cut]);
    }

    loop {
        let Ok(event) = conn.wait_for_event() else { return };
        match event {
            Event::SelectionClear(e) if e.selection == a.clipboard => return,
            Event::SelectionRequest(req) => {
                // ICCCM: property None → dùng target làm property (client cũ).
                let prop = if req.property == x11rb::NONE { req.target } else { req.property };
                let t = req.target;
                let data: Option<(Atom, u8, Vec<u8>)> = if t == a.targets {
                    let bytes = targets.iter().flat_map(|x| x.to_ne_bytes()).collect();
                    Some((AtomEnum::ATOM.into(), 32, bytes))
                } else if t == a.timestamp {
                    Some((AtomEnum::INTEGER.into(), 32, 0u32.to_ne_bytes().to_vec()))
                } else if t == a.utf8 || t == a.text_plain_utf8 || t == a.text_plain_utf8_up || t == a.text {
                    Some((if t == a.text { a.utf8 } else { t }, 8, content.text.as_bytes().to_vec()))
                } else if t == Atom::from(AtomEnum::STRING) || t == a.text_plain {
                    // Latin-1: ký tự ngoài bảng thay bằng '?'.
                    let latin: Vec<u8> = content.text.chars().map(|c| if (c as u32) < 256 { c as u8 } else { b'?' }).collect();
                    Some((t, 8, latin))
                } else if t == a.uri_list {
                    uri_list.as_ref().map(|s| (t, 8, s.as_bytes().to_vec()))
                } else if t == a.gnome_files {
                    gnome.as_ref().map(|s| (t, 8, s.as_bytes().to_vec()))
                } else if t == a.kde_cut {
                    cut_flag.map(|s| (t, 8, s.as_bytes().to_vec()))
                } else {
                    None
                };
                let property = match data {
                    Some((ty, format, bytes)) => {
                        let len = (bytes.len() / (format as usize / 8)) as u32;
                        let r = conn.change_property(PropMode::REPLACE, req.requestor, prop, ty, format, len, &bytes);
                        if r.is_ok() { prop } else { x11rb::NONE }
                    }
                    None => x11rb::NONE,
                };
                let notify = SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: req.time,
                    requestor: req.requestor,
                    selection: req.selection,
                    target: req.target,
                    property,
                };
                let _ = conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify);
                let _ = conn.flush();
            }
            _ => {}
        }
    }
}

/// Đọc một target từ CLIPBOARD (chờ tối đa 400 ms).
fn read_target(conn: &RustConnection, a: &Atoms, win: u32, target: Atom) -> Option<Vec<u8>> {
    conn.convert_selection(win, a.clipboard, target, a.property, CURRENT_TIME).ok()?;
    conn.flush().ok()?;
    let deadline = Instant::now() + Duration::from_millis(400);
    while Instant::now() < deadline {
        match conn.poll_for_event().ok()? {
            Some(Event::SelectionNotify(e)) => {
                if e.property == x11rb::NONE {
                    return None;
                }
                let reply = conn
                    .get_property(true, win, a.property, AtomEnum::ANY, 0, u32::MAX / 4)
                    .ok()?
                    .reply()
                    .ok()?;
                return Some(reply.value);
            }
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    None
}

fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 3 <= b.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_uris<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<PathBuf> {
    lines
        .map(str::trim)
        .filter_map(|l| l.strip_prefix("file://"))
        .map(|p| PathBuf::from(url_decode(p)))
        .collect()
}

/// Đọc danh sách file từ clipboard (do Nautilus/Dolphin/ứng dụng này sao chép).
/// Trả về (đường dẫn, là thao tác cắt).
pub fn read_files() -> Option<(Vec<PathBuf>, bool)> {
    if !available() {
        return None;
    }
    let (conn, screen) = x11rb::connect(None).ok()?;
    let a = intern(&conn)?;
    let root = conn.setup().roots[screen].root;
    let win = conn.generate_id().ok()?;
    conn.create_window(0, win, root, 0, 0, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &CreateWindowAux::new()).ok()?;
    // GNOME: dòng đầu là "copy"/"cut".
    if let Some(v) = read_target(&conn, &a, win, a.gnome_files) {
        let s = String::from_utf8_lossy(&v);
        let mut lines = s.lines();
        let cut = lines.next().map(str::trim) == Some("cut");
        let files = parse_uris(lines);
        if !files.is_empty() {
            return Some((files, cut));
        }
    }
    if let Some(v) = read_target(&conn, &a, win, a.uri_list) {
        let s = String::from_utf8_lossy(&v);
        let files = parse_uris(s.lines().filter(|l| !l.starts_with('#')));
        if !files.is_empty() {
            // KDE: cờ cắt nằm ở target riêng.
            let cut = read_target(&conn, &a, win, a.kde_cut).is_some_and(|v| v.first() == Some(&b'1'));
            return Some((files, cut));
        }
    }
    None
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn xclip(target: &str) -> String {
        let o = std::process::Command::new("xclip").args(["-o", "-selection", "clipboard", "-t", target]).output().unwrap();
        String::from_utf8_lossy(&o.stdout).into_owned()
    }

    /// Chạm vào clipboard thật của phiên X → để #[ignore], chạy tay:
    /// cargo test clipboard_x11 -- --ignored --test-threads=1
    #[test]
    #[ignore]
    fn clipboard_x11_roundtrip() {
        let files = vec![PathBuf::from("/tmp/a b/ảnh.txt"), PathBuf::from("/tmp/x.txt")];
        assert!(write(Content { text: "đường dẫn".into(), files: Some((files.clone(), true)) }));
        assert_eq!(xclip("UTF8_STRING"), "đường dẫn");
        assert_eq!(xclip("text/plain;charset=utf-8"), "đường dẫn");
        assert_eq!(xclip("text/uri-list"), "file:///tmp/a%20b/%C3%A1%BA%A3nh.txt\r\nfile:///tmp/x.txt\r\n".replace("%C3%A1%BA%A3", "%E1%BA%A3"));
        assert_eq!(xclip("x-special/gnome-copied-files"), "cut\nfile:///tmp/a%20b/%E1%BA%A3nh.txt\nfile:///tmp/x.txt");
        // Đọc lại bằng chính module (như khi dán).
        assert_eq!(read_files(), Some((files, true)));

        // Dữ liệu do ứng dụng khác đặt (giả lập Nautilus qua xclip).
        let mut child = std::process::Command::new("xclip")
            .args(["-selection", "clipboard", "-t", "x-special/gnome-copied-files", "-i"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        child.stdin.take().unwrap().write_all(b"copy\nfile:///home/u/T%C3%A0i%20li%E1%BB%87u/b.pdf").unwrap();
        child.wait().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(read_files(), Some((vec![PathBuf::from("/home/u/Tài liệu/b.pdf")], false)));
    }
}
