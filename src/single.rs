//! Một instance duy nhất + chạy nền.
//!
//! - Instance đầu tiên nghe trên Unix socket (`$XDG_RUNTIME_DIR/kde-files.sock`). Các lần chạy
//!   `kde-files <thư mục>` sau chỉ gửi đường dẫn qua socket rồi thoát ngay — không khởi tạo GPUI —
//!   và instance đang chạy mở cửa sổ.
//! - Tuỳ chọn "Chạy nền khi đóng cửa sổ" (chỉ Linux X11): đóng cửa sổ cuối thì *ẩn* nó (withdraw)
//!   và bỏ toàn bộ nội dung, process vẫn sống. Lần mở sau dùng lại chính cửa sổ đó, nên bỏ qua cả
//!   khởi tạo GPUI (~100 ms) lẫn tạo cửa sổ/GPU (~120 ms).
//!   GPUI trên Linux tự dừng vòng lặp sự kiện khi cửa sổ cuối bị đóng, nên phải ẩn chứ không đóng.
//! - `kde-files --quit`: thoát hẳn instance đang chạy nền.
//! - `kde-files --restart`: thay instance đang chạy, giữ tên D-Bus trong lúc chuyển.
//! - `kde-files --daemon`: khởi động không mở cửa sổ và luôn chạy nền (autostart lúc đăng nhập), để
//!   giữ tên D-Bus `org.freedesktop.FileManager1` — "Mở thư mục chứa" của Firefox/Chrome/VS Code
//!   gọi tới đây thay vì Nautilus.

use std::path::PathBuf;

use gpui::{AnyWindowHandle, App, Global, IntoElement, Render, Window, div};

use crate::settings::Settings;

pub enum Request {
    Open(PathBuf),
    /// Mở thư mục cha của các mục và chọn sẵn chúng (FileManager1.ShowItems).
    Reveal(Vec<PathBuf>),
    Quit,
}

static DAEMON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Chế độ `--daemon`: luôn chạy nền (không phụ thuộc tuỳ chọn trong Settings).
pub fn set_daemon() {
    DAEMON.store(true, std::sync::atomic::Ordering::Relaxed);
}

fn daemon() -> bool {
    DAEMON.load(std::sync::atomic::Ordering::Relaxed)
}

/// Tham số dòng lệnh / URI D-Bus → đường dẫn. `file:///…` (ký tự đặc biệt mã hoá %XX) được giải mã;
/// đường dẫn thường giữ nguyên.
pub fn uri_to_path(a: &std::ffi::OsStr) -> PathBuf {
    let bytes = a.as_encoded_bytes();
    let Some(rest) = bytes.strip_prefix(b"file://") else { return PathBuf::from(a) };
    let rest = rest.strip_prefix(b"localhost").unwrap_or(rest);
    let mut out = Vec::with_capacity(rest.len());
    let mut i = 0;
    while i < rest.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if rest[i] == b'%' && i + 2 < rest.len() {
            if let (Some(h), Some(l)) = (hex(rest[i + 1]), hex(rest[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(rest[i]);
        i += 1;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(std::ffi::OsString::from_vec(out))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(&out).into_owned())
    }
}

/// Cửa sổ đang ẩn chờ dùng lại (X11 window id kèm theo).
#[derive(Default)]
pub struct Background {
    hidden: Option<(AnyWindowHandle, u32)>,
}

impl Global for Background {}

/// Nội dung thay thế khi cửa sổ bị ẩn: giải phóng mọi pane/mục/watcher của cửa sổ cũ.
struct Idle;

impl Render for Idle {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Chế độ chạy nền dùng được không (Linux X11 và đang giữ socket).
pub fn supported() -> bool {
    #[cfg(target_os = "linux")]
    {
        ipc::serving() && gpui::guess_compositor() == "X11"
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

fn keep_running(cx: &App) -> bool {
    supported() && (daemon() || cx.global::<Settings>().keep_running)
}

fn hidden_count(cx: &App) -> usize {
    cx.try_global::<Background>().map_or(0, |b| b.hidden.is_some() as usize)
}

/// Đăng ký cho mỗi cửa sổ chính: nút đóng của trình quản lý cửa sổ cũng đi qua `close_window`.
pub fn watch_close(window: &mut Window, cx: &mut App) {
    window.on_window_should_close(cx, |window, cx| {
        let h = window.window_handle();
        if should_hide(h, cx) {
            cx.defer(move |cx| hide(h, cx));
            false
        } else {
            true
        }
    });
}

fn should_hide(h: AnyWindowHandle, cx: &App) -> bool {
    keep_running(cx) && hidden_count(cx) == 0 && cx.windows().len() == 1 && cx.windows()[0] == h
}

/// Đóng một cửa sổ chính; nếu là cửa sổ cuối và đang bật chạy nền thì ẩn nó.
pub fn close_window(h: AnyWindowHandle, cx: &mut App) {
    cx.defer(move |cx| {
        if should_hide(h, cx) {
            hide(h, cx);
        } else {
            let _ = h.update(cx, |_, window, _| window.remove_window());
        }
    });
}

/// Ctrl+Q: đang bật chạy nền thì đóng mọi cửa sổ (cửa sổ `current` được ẩn), không thì thoát hẳn.
pub fn quit_command(current: AnyWindowHandle, cx: &mut App) {
    if !keep_running(cx) {
        quit(cx);
        return;
    }
    for h in cx.windows() {
        if h != current {
            cx.defer(move |cx| {
                let _ = h.update(cx, |_, window, _| window.remove_window());
            });
        }
    }
    close_window(current, cx);
}

fn hide(h: AnyWindowHandle, cx: &mut App) {
    #[cfg(target_os = "linux")]
    if let Some(xid) = x11::own_client_window() {
        use std::cell::Cell;
        use std::rc::Rc;
        cx.global::<Settings>().save();
        crate::thumbs::clear(cx);
        cx.global_mut::<Background>().hidden = Some((h, xid));
        // Thay nội dung bằng `Idle` rồi đợi vẽ xong một frame mới unmap: frame đã vẽ trước đó giữ
        // tham chiếu mạnh tới MainWindow/Pane (closure của element), unmap ngay thì không có frame
        // mới nào thay nó → cả danh sách cũ bị giữ lại trong bộ nhớ.
        let done = Rc::new(Cell::new(false));
        let d = done.clone();
        let _ = h.update(cx, |_, window, cx| {
            window.replace_root(cx, |_, _| Idle);
            window.on_next_frame(move |window, _| {
                window.on_next_frame(move |_, cx| finish_hide(h, xid, &d, cx));
            });
        });
        // Dự phòng khi không có frame nào được vẽ (vd. cửa sổ đang thu nhỏ).
        cx.spawn(async move |cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(300)).await;
            let _ = cx.update(|cx| finish_hide(h, xid, &done, cx));
            // Trả heap đã free về hệ điều hành (glibc giữ lại).
            cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
            cx.background_executor().spawn(async { crate::sys::release_free_memory() }).await;
        })
        .detach();
        return;
    }
    // Không tìm được cửa sổ X11 của mình: đóng bình thường.
    let _ = h.update(cx, |_, window, _| window.remove_window());
}

#[cfg(target_os = "linux")]
fn finish_hide(h: AnyWindowHandle, xid: u32, done: &std::cell::Cell<bool>, cx: &mut App) {
    // Chỉ unmap một lần, và không unmap nếu cửa sổ đã được mở lại trong lúc chờ.
    if done.replace(true) || cx.global::<Background>().hidden != Some((h, xid)) {
        return;
    }
    x11::withdraw(xid);
}

/// Mở `path` (chọn sẵn `select` sau khi nạp): dùng lại cửa sổ đang ẩn nếu có, không thì mở cửa sổ mới.
pub fn open(path: PathBuf, select: Vec<PathBuf>, cx: &mut App) {
    let path = if path.is_dir() { path } else { crate::places::home_dir() };
    if let Some((h, xid)) = cx.try_global::<Background>().and_then(|b| b.hidden) {
        cx.global_mut::<Background>().hidden = None;
        let (p, sel) = (path.clone(), select.clone());
        let ok = h
            .update(cx, |_, window, cx| {
                window.replace_root(cx, |window, cx| {
                    let mut w = crate::window::MainWindow::new(p, window, cx);
                    w.select_initial(sel, cx);
                    w
                });
            })
            .is_ok();
        if ok {
            #[cfg(target_os = "linux")]
            x11::show(xid);
            let _ = h.update(cx, |_, window, _| window.activate_window());
            cx.activate(true);
            return;
        }
        let _ = xid;
    }
    crate::window::open_main_window(path, select, cx);
    cx.activate(true);
}

pub fn handle(req: Request, cx: &mut App) {
    match req {
        Request::Open(p) => open(p, Vec::new(), cx),
        Request::Reveal(items) => {
            // Gom theo thư mục cha (giữ thứ tự): mỗi thư mục một cửa sổ, chọn sẵn các mục của nó.
            let mut groups: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
            for item in items {
                let Some(parent) = item.parent().map(PathBuf::from) else { continue };
                match groups.iter_mut().find(|(p, _)| *p == parent) {
                    Some((_, v)) => v.push(item),
                    None => groups.push((parent, vec![item])),
                }
            }
            for (parent, sel) in groups {
                open(parent, sel, cx);
            }
        }
        Request::Quit => quit(cx),
    }
}

/// Sau khi một cửa sổ đóng: không còn cửa sổ hiện nào và không giữ cửa sổ ẩn để chạy nền → thoát.
pub fn on_window_closed(cx: &mut App) {
    let hidden = hidden_count(cx);
    if cx.windows().len() > hidden {
        return;
    }
    if hidden > 0 && keep_running(cx) {
        return;
    }
    // Callback này chạy khi client X11/Wayland của GPUI còn đang mượn trạng thái: gọi
    // `cx.quit()` ngay sẽ panic "RefCell already borrowed" → lưu/dọn ngay, thoát ở tick sau.
    cx.global::<Settings>().save();
    ipc::cleanup();
    cx.spawn(async move |cx| {
        let _ = cx.update(|cx| cx.quit());
    })
    .detach();
}

/// Thoát hẳn: lưu cấu hình, gỡ socket.
pub fn quit(cx: &mut App) {
    cx.global::<Settings>().save();
    ipc::cleanup();
    cx.quit();
}

pub use ipc::{instance_running, listen, try_forward};
pub use dbus::serve as serve_dbus;
pub use dbus::{hold as hold_dbus_name, keep as keep_dbus_name};

/// Cờ nội bộ: tiến trình phụ giữ tên D-Bus trong lúc khởi động lại.
pub const HOLD_NAME_ARG: &str = "--hold-dbus-name";

#[cfg(unix)]
mod ipc {
    use std::io::{Read, Write};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use futures::channel::mpsc;

    use super::Request;

    static SERVING: AtomicBool = AtomicBool::new(false);

    pub fn serving() -> bool {
        SERVING.load(Ordering::Relaxed)
    }

    fn socket_path() -> PathBuf {
        match std::env::var_os("XDG_RUNTIME_DIR") {
            Some(d) if !d.is_empty() => PathBuf::from(d).join("kde-files.sock"),
            _ => std::env::temp_dir().join(format!("kde-files-{}.sock", unsafe { libc::getuid() })),
        }
    }

    // Gói tin: 1 byte loại ('O' mở / 'Q' thoát) + đường dẫn dạng byte; trả lời 'K' khi đã nhận.
    fn encode(req: &Request) -> Vec<u8> {
        match req {
            Request::Open(p) => {
                let mut v = vec![b'O'];
                v.extend_from_slice(p.as_os_str().as_bytes());
                v
            }
            Request::Reveal(items) => {
                let mut v = vec![b'R'];
                for p in items {
                    v.extend_from_slice(p.as_os_str().as_bytes());
                    v.push(0);
                }
                v
            }
            Request::Quit => vec![b'Q'],
        }
    }

    fn decode(buf: &[u8]) -> Option<Request> {
        match buf.split_first()? {
            (b'O', rest) if !rest.is_empty() => Some(Request::Open(PathBuf::from(std::ffi::OsStr::from_bytes(rest)))),
            (b'R', rest) => Some(Request::Reveal(
                rest.split(|&b| b == 0).filter(|p| !p.is_empty()).map(|p| PathBuf::from(std::ffi::OsStr::from_bytes(p))).collect(),
            )),
            (b'Q', _) => Some(Request::Quit),
            _ => None,
        }
    }

    /// Có instance nào đang nghe socket không.
    pub fn instance_running() -> bool {
        UnixStream::connect(socket_path()).is_ok()
    }

    /// Giao yêu cầu cho instance đang chạy. `true` = đã giao (process này nên thoát).
    pub fn try_forward(req: &Request) -> bool {
        let Ok(mut s) = UnixStream::connect(socket_path()) else { return false };
        let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
        let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
        if s.write_all(&encode(req)).is_err() || s.shutdown(std::net::Shutdown::Write).is_err() {
            return false;
        }
        let mut ack = [0u8; 1];
        matches!(s.read_exact(&mut ack), Ok(()) if ack[0] == b'K')
    }

    /// Trở thành instance chính: nghe socket trên một luồng riêng. `None` nếu không giành được.
    /// Trả kèm `Sender` để nguồn yêu cầu khác (D-Bus) dùng chung một hàng đợi.
    pub fn listen() -> Option<(mpsc::UnboundedSender<Request>, mpsc::UnboundedReceiver<Request>)> {
        let path = socket_path();
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                if UnixStream::connect(&path).is_ok() {
                    return None; // instance khác vừa giành trước
                }
                // Socket cũ sau khi crash.
                let _ = std::fs::remove_file(&path);
                UnixListener::bind(&path).ok()?
            }
            Err(_) => return None,
        };
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        SERVING.store(true, Ordering::Relaxed);
        let (tx, rx) = mpsc::unbounded();
        let tx_out = tx.clone();
        std::thread::Builder::new()
            .name("kde-files-ipc".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut s) = stream else { continue };
                    if !same_user(&s) {
                        continue;
                    }
                    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = Vec::new();
                    if (&mut s).take(64 * 1024).read_to_end(&mut buf).is_err() {
                        continue;
                    }
                    let Some(req) = decode(&buf) else { continue };
                    if tx.unbounded_send(req).is_err() {
                        break;
                    }
                    let _ = s.write_all(b"K");
                }
            })
            .ok()?;
        Some((tx_out, rx))
    }

    #[cfg(target_os = "linux")]
    fn same_user(s: &UnixStream) -> bool {
        use std::os::fd::AsRawFd;
        let mut cred = libc::ucred { pid: 0, uid: u32::MAX, gid: 0 };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let r = unsafe {
            libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut cred as *mut libc::ucred).cast(), &mut len)
        };
        r == 0 && cred.uid == unsafe { libc::getuid() }
    }

    #[cfg(not(target_os = "linux"))]
    fn same_user(s: &UnixStream) -> bool {
        use std::os::fd::AsRawFd;
        let (mut uid, mut gid) = (0, 0);
        unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) == 0 && uid == libc::getuid() }
    }

    pub fn cleanup() {
        if SERVING.swap(false, Ordering::Relaxed) {
            let _ = std::fs::remove_file(socket_path());
        }
    }
}

#[cfg(not(unix))]
mod ipc {
    use super::Request;

    pub fn serving() -> bool {
        false
    }
    pub fn try_forward(_: &Request) -> bool {
        false
    }
    pub fn instance_running() -> bool {
        false
    }
    pub fn listen() -> Option<(futures::channel::mpsc::UnboundedSender<Request>, futures::channel::mpsc::UnboundedReceiver<Request>)> {
        None
    }
    pub fn cleanup() {}
}

/// `org.freedesktop.FileManager1` trên session bus — giao diện chuẩn mà trình duyệt, IDE… gọi cho
/// "Mở thư mục chứa" / "Show in folder" (không đi qua xdg-mime).
#[cfg(target_os = "linux")]
mod dbus {
    use futures::channel::mpsc::UnboundedSender;
    use zbus::fdo::RequestNameFlags;

    use super::{Request, uri_to_path};

    const NAME: &str = "org.freedesktop.FileManager1";
    const PATH: &str = "/org/freedesktop/FileManager1";

    struct FileManager1 {
        tx: UnboundedSender<Request>,
    }

    fn paths(uris: &[String]) -> Vec<std::path::PathBuf> {
        uris.iter().map(|u| uri_to_path(std::ffi::OsStr::new(u))).filter(|p| p.is_absolute()).collect()
    }

    #[zbus::interface(name = "org.freedesktop.FileManager1")]
    impl FileManager1 {
        fn show_folders(&self, uris: Vec<String>, _startup_id: String) {
            for p in paths(&uris) {
                let _ = self.tx.unbounded_send(Request::Open(p));
            }
        }

        fn show_items(&self, uris: Vec<String>, _startup_id: String) {
            let _ = self.tx.unbounded_send(Request::Reveal(paths(&uris)));
        }

        /// Chưa có hộp thoại Thuộc tính mở từ ngoài: mở thư mục chứa và chọn sẵn mục.
        fn show_item_properties(&self, uris: Vec<String>, _startup_id: String) {
            let _ = self.tx.unbounded_send(Request::Reveal(paths(&uris)));
        }
    }

    /// Đăng ký dịch vụ trên luồng riêng. Nếu tên đang thuộc Nautilus thì xếp hàng: nhận tên ngay khi
    /// Nautilus nhả ra (`nautilus -q`), và cho phép bị thay thế để không chặn ai.
    pub fn serve(tx: UnboundedSender<Request>) {
        let _ = std::thread::Builder::new().name("kde-files-dbus".into()).spawn(move || {
            let Ok(conn) = zbus::blocking::Connection::session() else { return };
            if conn.object_server().at(PATH, FileManager1 { tx }).is_err() {
                return;
            }
            if conn.request_name_with_flags(NAME, RequestNameFlags::AllowReplacement | RequestNameFlags::ReplaceExisting).is_err() {
                return;
            }
            // Giữ kết nối sống; zbus xử lý lời gọi trên luồng nội bộ của nó.
            loop {
                std::thread::park();
            }
        });
    }

    /// Gọi trước khi thoát để khởi động lại: nếu KDE Files đang giữ tên thì chuyển tên sang một tiến
    /// trình phụ. Không có nó, Nautilus đang xếp hàng sẽ nhận tên ngay khi ta thoát và không trả lại.
    pub fn keep() {
        use std::io::Read;
        if crate::defaults::dbus_owner_comm().as_deref() != Some("kde-files") {
            return;
        }
        let Some(exe) = crate::update::installed_exe() else { return };
        let mut c = std::process::Command::new(exe);
        c.arg(super::HOLD_NAME_ARG)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        std::os::unix::process::CommandExt::process_group(&mut c, 0);
        let Ok(mut child) = c.spawn() else { return };
        let Some(mut out) = child.stdout.take() else { return };
        // Tiến trình phụ in một byte khi đã giữ được tên; chờ tối đa 2 giây.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = out.read(&mut [0u8; 1]);
            let _ = tx.send(());
            let _ = child.wait();
        });
        let _ = rx.recv_timeout(std::time::Duration::from_secs(2));
    }

    /// Thân của tiến trình phụ: giữ tên tới khi instance mới thay thế, tối đa 20 giây.
    pub fn hold() {
        use std::io::Write;
        let Ok(conn) = zbus::blocking::Connection::session() else { return };
        let flags = RequestNameFlags::AllowReplacement | RequestNameFlags::ReplaceExisting;
        if !matches!(conn.request_name_with_flags(NAME, flags), Ok(zbus::fdo::RequestNameReply::PrimaryOwner)) {
            return;
        }
        let mut out = std::io::stdout();
        let _ = out.write_all(b"1").and_then(|_| out.flush());
        let (Ok(proxy), Ok(name)) = (zbus::blocking::fdo::DBusProxy::new(&conn), zbus::names::BusName::try_from(NAME)) else { return };
        let me = conn.unique_name().map(|n| n.to_string());
        let t = std::time::Instant::now();
        while t.elapsed() < std::time::Duration::from_secs(20) {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if proxy.get_name_owner(name.clone()).ok().map(|n| n.to_string()) != me {
                return;
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod dbus {
    pub fn keep() {}
    pub fn hold() {}
    pub fn serve(_: futures::channel::mpsc::UnboundedSender<super::Request>) {}
}

#[cfg(target_os = "linux")]
mod x11 {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt, EventMask, UnmapNotifyEvent, UNMAP_NOTIFY_EVENT};
    use x11rb::rust_connection::RustConnection;

    fn connect() -> Option<(RustConnection, u32)> {
        let (conn, screen) = x11rb::connect(None).ok()?;
        let root = conn.setup().roots.get(screen)?.root;
        Some((conn, root))
    }

    fn atom(conn: &RustConnection, name: &str) -> Option<u32> {
        Some(conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom)
    }

    /// Cửa sổ top-level (đang hiện) duy nhất của process này, tra qua `_NET_CLIENT_LIST` + `_NET_WM_PID`.
    /// GPUI không cho lấy X11 window id trực tiếp. Có 0 hoặc >1 cửa sổ → `None`.
    pub fn own_client_window() -> Option<u32> {
        let (conn, root) = connect()?;
        let list = atom(&conn, "_NET_CLIENT_LIST")?;
        let pid_atom = atom(&conn, "_NET_WM_PID")?;
        let me = std::process::id();
        let reply = conn.get_property(false, root, list, AtomEnum::WINDOW, 0, 16384).ok()?.reply().ok()?;
        let mut found = None;
        for w in reply.value32()? {
            let Ok(cookie) = conn.get_property(false, w, pid_atom, AtomEnum::CARDINAL, 0, 1) else { continue };
            let Ok(p) = cookie.reply() else { continue };
            if p.value32().and_then(|mut v| v.next()) == Some(me) {
                if found.is_some() {
                    return None;
                }
                found = Some(w);
            }
        }
        found
    }

    /// Ẩn hẳn cửa sổ (ICCCM withdraw: unmap + UnmapNotify tổng hợp gửi tới root).
    pub fn withdraw(xid: u32) {
        let Some((conn, root)) = connect() else { return };
        let _ = conn.unmap_window(xid);
        let ev = UnmapNotifyEvent { response_type: UNMAP_NOTIFY_EVENT, sequence: 0, event: root, window: xid, from_configure: false };
        let _ = conn.send_event(false, root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, ev);
        let _ = conn.flush();
        let _ = conn.get_input_focus().map(|c| c.reply());
    }

    /// Hiện lại và đưa lên trước (`_NET_ACTIVE_WINDOW`, nguồn = 2 để không bị chặn chống cướp focus).
    pub fn show(xid: u32) {
        let Some((conn, root)) = connect() else { return };
        let _ = conn.map_window(xid);
        if let Some(active) = atom(&conn, "_NET_ACTIVE_WINDOW") {
            let ev = ClientMessageEvent::new(32, xid, active, [2u32, x11rb::CURRENT_TIME, 0, 0, 0]);
            let _ = conn.send_event(false, root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, ev);
        }
        let _ = conn.flush();
        let _ = conn.get_input_focus().map(|c| c.reply());
    }
}
