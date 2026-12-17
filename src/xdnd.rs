//! Kéo file từ KDE Files thả sang ứng dụng khác (trình duyệt, Telegram, VS Code, desktop…) — nguồn
//! kéo XDND trên X11.
//!
//! gpui chỉ là *đích* XDND (nhận file thả vào), không làm *nguồn*. Khi bắt đầu kéo file trong
//! danh sách, `start` mở một kết nối X riêng trên luồng phụ:
//! - theo dõi chuột bằng QueryPointer (gpui đang giữ implicit grab của nút chuột nên không grab được);
//! - chuột ở trên cửa sổ có `XdndAware` của tiến trình khác → gửi XdndEnter/Position/Leave;
//!   trên cửa sổ của chính KDE Files → để gpui xử lý kéo-thả nội bộ như cũ;
//! - nhả chuột trên đích đã chấp nhận → XdndDrop, rồi phục vụ yêu cầu lấy dữ liệu (`text/uri-list`)
//!   cho tới khi đích báo XdndFinished.
//!
//! Chỉ chạy khi gpui dùng X11 (trên Wayland gpui giữ kết nối, không làm được từ ngoài).

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ColormapAlloc, ConfigureWindowAux, ConnectionExt,
    CreateGCAux, CreateWindowAux, EventMask, ImageFormat, KeyButMask, PropMode, SELECTION_NOTIFY_EVENT, Screen,
    SelectionNotifyEvent, SelectionRequestEvent, VisualClass, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{CURRENT_TIME, NONE};

/// Đang có phiên kéo ra ngoài (mỗi lúc chỉ một).
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Chuột đang ở trên cửa sổ khác cửa sổ bắt đầu kéo (ứng dụng khác hoặc cửa sổ KDE Files khác).
static OVER_OTHER: AtomicBool = AtomicBool::new(false);

/// Đang kéo trên một cửa sổ KDE Files khác (cùng tiến trình): vị trí chuột trong cửa sổ đó (px vật
/// lý) và cỡ cửa sổ — để tìm đúng cửa sổ gpui. Không dùng XDND cho trường hợp này vì hai cửa sổ chung
/// một trạng thái kéo của gpui: cửa sổ nguồn nhận nhả chuột trước và xoá nó trước khi XdndDrop tới.
#[derive(Clone, Copy, Debug)]
pub struct OwnTarget {
    pub x: f32,
    pub y: f32,
    pub width: u16,
    pub height: u16,
}

static OWN_HOVER: Mutex<Option<OwnTarget>> = Mutex::new(None);
static PATHS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Đang kéo trên cửa sổ KDE Files khác? (không lấy ra — dùng khi chuột di chuyển).
pub fn own_hover() -> Option<OwnTarget> {
    *OWN_HOVER.lock().ok()?
}

/// Lúc nhả chuột: nếu đang ở trên cửa sổ KDE Files khác → (các file đang kéo, vị trí thả).
pub fn take_own_drop() -> Option<(Vec<PathBuf>, OwnTarget)> {
    let t = OWN_HOVER.lock().ok()?.take()?;
    Some((PATHS.lock().ok()?.clone(), t))
}

/// Log chẩn đoán khi đặt biến môi trường `KDE_FILES_DEBUG_DND=1`.
pub fn debug(msg: impl FnOnce() -> String) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("KDE_FILES_DEBUG_DND").is_some()) {
        eprintln!("[dnd] {}", msg());
    }
}

/// Nhả chuột lúc này là thả vào cửa sổ khác → cửa sổ nguồn không được tự xử lý thả (gpui vẫn nhận
/// sự kiện nhả chuột do implicit grab, và nếu cửa sổ đích đè lên nó thì sẽ thả nhầm vào nó).
pub fn released_elsewhere() -> bool {
    OVER_OTHER.load(Ordering::Acquire)
}

const XDND_VERSION: u32 = 5;
const TICK: Duration = Duration::from_millis(12);

/// Bắt đầu theo dõi một lần kéo `paths` (gọi lúc gpui bắt đầu kéo). Không làm gì nếu không phải X11.
/// `icon` = đường dẫn icon (SVG/PNG) của mục được kéo, để vẽ hình đi theo chuột ngoài cửa sổ.
pub fn start(paths: Vec<PathBuf>, icon: String) {
    if paths.is_empty() || gpui::guess_compositor() != "X11" || ACTIVE.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Ok(mut p) = PATHS.lock() {
        *p = paths.clone();
    }
    let spawned = std::thread::Builder::new().name("kde-files-xdnd".into()).spawn(move || {
        if let Err(e) = run(&paths, &icon) {
            eprintln!("kde-files: kéo thả ra ngoài lỗi: {e}");
        }
        OVER_OTHER.store(false, Ordering::Release);
        if let Ok(mut h) = OWN_HOVER.lock() {
            *h = None;
        }
        ACTIVE.store(false, Ordering::Release);
    });
    if spawned.is_err() {
        ACTIVE.store(false, Ordering::Release);
    }
}

struct Atoms {
    aware: Atom,
    proxy: Atom,
    selection: Atom,
    enter: Atom,
    position: Atom,
    status: Atom,
    leave: Atom,
    drop: Atom,
    finished: Atom,
    action_copy: Atom,
    type_list: Atom,
    uri_list: Atom,
    text_plain: Atom,
    utf8: Atom,
    targets: Atom,
    wm_pid: Atom,
    stamp: Atom,
    wm_type: Atom,
    wm_type_dnd: Atom,
}

impl Atoms {
    fn new(c: &RustConnection) -> Result<Self, Box<dyn std::error::Error>> {
        let a = |n: &str| -> Result<Atom, Box<dyn std::error::Error>> { Ok(c.intern_atom(false, n.as_bytes())?.reply()?.atom) };
        Ok(Self {
            aware: a("XdndAware")?,
            proxy: a("XdndProxy")?,
            selection: a("XdndSelection")?,
            enter: a("XdndEnter")?,
            position: a("XdndPosition")?,
            status: a("XdndStatus")?,
            leave: a("XdndLeave")?,
            drop: a("XdndDrop")?,
            finished: a("XdndFinished")?,
            action_copy: a("XdndActionCopy")?,
            type_list: a("XdndTypeList")?,
            uri_list: a("text/uri-list")?,
            text_plain: a("text/plain")?,
            utf8: a("UTF8_STRING")?,
            targets: a("TARGETS")?,
            wm_pid: a("_NET_WM_PID")?,
            stamp: a("_KDE_FILES_XDND_STAMP")?,
            wm_type: a("_NET_WM_WINDOW_TYPE")?,
            wm_type_dnd: a("_NET_WM_WINDOW_TYPE_DND")?,
        })
    }
}

/// Thứ nằm dưới chuột.
#[derive(Clone, Copy, PartialEq)]
enum Hover {
    /// Cửa sổ của chính tiến trình này (cửa sổ nguồn thì gpui tự xử lý; cửa sổ khác thì gửi XDND).
    Own(Target),
    Foreign(Target),
    Nothing,
}

/// Đích hiện tại: cửa sổ có XdndAware, cửa sổ nhận tin (proxy nếu có), phiên bản giao thức.
#[derive(Clone, Copy, PartialEq)]
struct Target {
    window: Window,
    send_to: Window,
    version: u32,
}

struct Session {
    conn: RustConnection,
    root: Window,
    src: Window,
    atoms: Atoms,
    time: u32,
    uri_list: Vec<u8>,
    plain: Vec<u8>,
    pid: u32,
    accepted: bool,
    finished: bool,
    image: Option<DragImage>,
}

fn run(paths: &[PathBuf], icon: &str) -> Result<(), Box<dyn std::error::Error>> {
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;
    let screen_info = conn.setup().roots[screen].clone();
    let atoms = Atoms::new(&conn)?;
    let src = conn.generate_id()?;
    conn.create_window(
        0,
        src,
        root,
        -10,
        -10,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )?;
    let uris: Vec<String> = paths.iter().map(|p| crate::clipboard::file_uri(p)).collect();
    let mut s = Session {
        time: 0,
        uri_list: format!("{}\r\n", uris.join("\r\n")).into_bytes(),
        plain: paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("\n").into_bytes(),
        pid: std::process::id(),
        accepted: false,
        finished: false,
        image: None,
        conn,
        root,
        src,
        atoms,
    };
    debug(|| format!("bắt đầu kéo {} mục", paths.len()));
    s.time = s.server_time()?;
    s.conn.set_selection_owner(s.src, s.atoms.selection, s.time)?;
    let types = [s.atoms.uri_list, s.atoms.utf8, s.atoms.text_plain];
    s.conn.change_property32(PropMode::REPLACE, s.src, s.atoms.type_list, AtomEnum::ATOM, &types)?;
    s.conn.flush()?;
    s.image = DragImage::new(&s.conn, &screen_info, &s.atoms, icon, paths.len()).ok().flatten();

    let result = s.track();
    if let Some(img) = s.image.take() {
        img.destroy(&s.conn);
    }
    let _ = s.conn.destroy_window(s.src);
    let _ = s.conn.flush();
    result
}

impl Session {
    /// Thời gian server hiện tại (đổi một thuộc tính rồi đọc thời điểm của PropertyNotify).
    fn server_time(&self) -> Result<u32, Box<dyn std::error::Error>> {
        self.conn.change_property8(PropMode::APPEND, self.src, self.atoms.stamp, AtomEnum::STRING, &[])?;
        self.conn.flush()?;
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            match self.conn.poll_for_event()? {
                Some(Event::PropertyNotify(e)) if e.window == self.src => return Ok(e.time),
                Some(_) => {}
                None => std::thread::sleep(Duration::from_millis(2)),
            }
        }
        Ok(CURRENT_TIME)
    }

    fn send(&self, to: Window, ty: Atom, data: [u32; 5]) -> Result<(), Box<dyn std::error::Error>> {
        let ev = ClientMessageEvent::new(32, to, ty, data);
        self.conn.send_event(false, to, EventMask::NO_EVENT, ev)?;
        self.conn.flush()?;
        Ok(())
    }

    fn prop32(&self, w: Window, prop: Atom, ty: impl Into<Atom>) -> Option<u32> {
        let r = self.conn.get_property(false, w, prop, ty, 0, 1).ok()?.reply().ok()?;
        r.value32()?.next()
    }

    /// Cửa sổ XdndAware dưới chuột (đi từ root xuống các cửa sổ con).
    fn hover(&self) -> Hover {
        let mut w = self.root;
        for _ in 0..16 {
            let Some(child) = self.conn.query_pointer(w).ok().and_then(|c| c.reply().ok()).map(|r| r.child) else {
                return Hover::Nothing;
            };
            if child == NONE {
                return Hover::Nothing;
            }
            // Kiểu ANY: gpui ghi XdndAware với kiểu "XA_ATOM" (atom tự intern) thay vì ATOM chuẩn.
            if let Some(version) = self.prop32(child, self.atoms.aware, AtomEnum::ANY) {
                if version < 3 {
                    return Hover::Nothing;
                }
                let send_to = self.prop32(child, self.atoms.proxy, AtomEnum::WINDOW).unwrap_or(child);
                let t = Target { window: child, send_to, version: version.min(XDND_VERSION) };
                if self.prop32(child, self.atoms.wm_pid, AtomEnum::CARDINAL) == Some(self.pid) {
                    return Hover::Own(t);
                }
                return Hover::Foreign(t);
            }
            w = child;
        }
        Hover::Nothing
    }

    /// Vị trí chuột trong cửa sổ `w` của mình và cỡ cửa sổ.
    fn own_target(&self, w: Window, x: i16, y: i16) -> Option<OwnTarget> {
        let tr = self.conn.translate_coordinates(self.root, w, x, y).ok()?.reply().ok()?;
        let g = self.conn.get_geometry(w).ok()?.reply().ok()?;
        Some(OwnTarget { x: tr.dst_x as f32, y: tr.dst_y as f32, width: g.width, height: g.height })
    }

    fn enter(&self, t: Target) -> Result<(), Box<dyn std::error::Error>> {
        let a = &self.atoms;
        self.send(t.send_to, a.enter, [self.src, t.version << 24, a.uri_list, a.utf8, a.text_plain])
    }

    fn position(&self, t: Target, x: i16, y: i16) -> Result<(), Box<dyn std::error::Error>> {
        let xy = ((x as u16 as u32) << 16) | (y as u16 as u32);
        self.send(t.send_to, self.atoms.position, [self.src, 0, xy, self.time, self.atoms.action_copy])
    }

    fn leave(&self, t: Target) -> Result<(), Box<dyn std::error::Error>> {
        self.send(t.send_to, self.atoms.leave, [self.src, 0, 0, 0, 0])
    }

    /// Xử lý sự kiện đang chờ: XdndStatus, XdndFinished, yêu cầu lấy dữ liệu.
    fn pump(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        while let Some(ev) = self.conn.poll_for_event()? {
            match ev {
                Event::ClientMessage(m) if m.type_ == self.atoms.status => {
                    self.accepted = m.data.as_data32()[1] & 1 == 1;
                }
                Event::ClientMessage(m) if m.type_ == self.atoms.finished => self.finished = true,
                Event::SelectionRequest(r) => self.answer(&r)?,
                _ => {}
            }
        }
        Ok(())
    }

    /// Trả dữ liệu cho đích (TARGETS, text/uri-list, text/plain).
    fn answer(&self, r: &SelectionRequestEvent) -> Result<(), Box<dyn std::error::Error>> {
        let a = &self.atoms;
        let mut prop = if r.property == NONE { r.target } else { r.property };
        if r.selection != a.selection {
            prop = NONE;
        } else if r.target == a.targets {
            let list = [a.targets, a.uri_list, a.utf8, a.text_plain, AtomEnum::STRING.into()];
            self.conn.change_property32(PropMode::REPLACE, r.requestor, prop, AtomEnum::ATOM, &list)?;
        } else if r.target == a.uri_list {
            self.conn.change_property8(PropMode::REPLACE, r.requestor, prop, r.target, &self.uri_list)?;
        } else if r.target == a.utf8 || r.target == a.text_plain || r.target == Atom::from(AtomEnum::STRING) {
            self.conn.change_property8(PropMode::REPLACE, r.requestor, prop, r.target, &self.plain)?;
        } else {
            prop = NONE;
        }
        let ev = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: r.time,
            requestor: r.requestor,
            selection: r.selection,
            target: r.target,
            property: prop,
        };
        self.conn.send_event(false, r.requestor, EventMask::NO_EVENT, ev)?;
        self.conn.flush()?;
        Ok(())
    }

    fn track(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let mut current: Option<Target> = None;
        // Cửa sổ bắt đầu kéo = cửa sổ của mình đầu tiên thấy dưới chuột.
        let mut source: Option<Window> = None;
        let mut last_hover = Hover::Nothing;
        let mut last: (i16, i16) = (i16::MIN, i16::MIN);
        let mut last_sent = Instant::now();
        let started = Instant::now();
        loop {
            self.pump()?;
            let p = self.conn.query_pointer(self.root)?.reply()?;
            let held = p.mask.contains(KeyButMask::BUTTON1);
            if !held {
                debug(|| format!("nút chuột không còn giữ sau {:?}, mask={:?}", started.elapsed(), p.mask));
            }
            if !held {
                if let Some(img) = &mut self.image {
                    img.hide(&self.conn);
                }
                // Nhả chuột ngay sau khi bắt đầu (click, không kéo) thì thôi.
                if started.elapsed() < Duration::from_millis(30) && current.is_none() {
                    return Ok(());
                }
                break;
            }
            let hover = self.hover();
            if hover != last_hover {
                debug(|| format!("dưới chuột: {} tại ({}, {})", match hover {
                    Hover::Own(t) => format!("cửa sổ mình {:#x}", t.window),
                    Hover::Foreign(t) => format!("ứng dụng khác {:#x}", t.window),
                    Hover::Nothing => "không có đích".into(),
                }, p.root_x, p.root_y));
                last_hover = hover;
            }
            if let Hover::Own(t) = hover {
                source.get_or_insert(t.window);
            }
            // Trên cửa sổ nguồn: gpui lo. Cửa sổ KDE Files khác: thả như từ ứng dụng ngoài (XDND).
            let in_source = matches!(hover, Hover::Own(t) if Some(t.window) == source);
            OVER_OTHER.store(!in_source, Ordering::Release);
            // Ngoài cửa sổ nguồn: tự vẽ hình kéo đi theo chuột (gpui chỉ vẽ trong cửa sổ của nó).
            if let Some(img) = &mut self.image {
                if in_source {
                    img.hide(&self.conn);
                } else {
                    img.show_at(&self.conn, p.root_x, p.root_y);
                }
            }
            let own = match hover {
                Hover::Own(t) if !in_source => self.own_target(t.window, p.root_x, p.root_y),
                _ => None,
            };
            if let Ok(mut h) = OWN_HOVER.lock() {
                if h.is_some() != own.is_some() {
                    debug(|| format!("cửa sổ KDE Files khác dưới chuột: {own:?}"));
                }
                *h = own;
            }
            let t = match hover {
                Hover::Foreign(t) => Some(t),
                _ => None,
            };
            if t != current {
                debug(|| format!("đích XDND: {:?} (nguồn {source:?})", t.map(|t| t.window)));
                if let Some(old) = current {
                    self.leave(old)?;
                }
                if let Some(new) = t {
                    self.enter(new)?;
                }
                current = t;
                self.accepted = false;
                last = (i16::MIN, i16::MIN);
            }
            if let Some(t) = current {
                // Gửi vị trí khi chuột đổi chỗ, và định kỳ để đích cập nhật trạng thái.
                if (p.root_x, p.root_y) != last || last_sent.elapsed() > Duration::from_millis(250) {
                    self.position(t, p.root_x, p.root_y)?;
                    last = (p.root_x, p.root_y);
                    last_sent = Instant::now();
                }
            }
            std::thread::sleep(TICK);
        }

        debug(|| format!("nhả chuột; đích XDND {:?}, chấp nhận={}", current.map(|t| t.window), self.accepted));
        let Some(t) = current else { return Ok(()) };
        // Chờ thêm chút trạng thái chấp nhận cho vị trí cuối.
        let wait = Instant::now() + Duration::from_millis(200);
        while !self.accepted && Instant::now() < wait {
            self.pump()?;
            std::thread::sleep(Duration::from_millis(5));
        }
        if !self.accepted {
            return self.leave(t);
        }
        self.send(t.send_to, self.atoms.drop, [self.src, 0, self.time, 0, 0])?;
        // Giữ quyền sở hữu selection, trả dữ liệu tới khi đích xong (tối đa 10 giây).
        let deadline = Instant::now() + Duration::from_secs(10);
        while !self.finished && Instant::now() < deadline {
            self.pump()?;
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }
}

// ───────────────────────── Hình kéo ngoài cửa sổ ─────────────────────────

/// Cỡ icon trong hình kéo (px).
const IMAGE_ICON: u32 = 40;
/// Hình kéo nằm lệch xuống-phải con trỏ để chuột không đè lên nó (không che cửa sổ đích).
const IMAGE_OFFSET: i16 = 10;

/// Cửa sổ ARGB không viền (override-redirect) hiện icon file, đi theo chuột.
struct DragImage {
    win: Window,
    pixmap: u32,
    colormap: u32,
    shown: bool,
    pos: (i16, i16),
}

impl DragImage {
    fn new(conn: &RustConnection, screen: &Screen, atoms: &Atoms, icon: &str, count: usize) -> Result<Option<Self>, Box<dyn std::error::Error>> {
        // Cần visual 32-bit (có kênh alpha) để nền trong suốt.
        let Some(visual) = screen
            .allowed_depths
            .iter()
            .filter(|d| d.depth == 32)
            .flat_map(|d| d.visuals.iter())
            .find(|v| v.class == VisualClass::TRUE_COLOR)
            .map(|v| v.visual_id)
        else {
            return Ok(None);
        };
        let Some(img) = compose(icon, count) else { return Ok(None) };
        let (w, h) = (img.width() as u16, img.height() as u16);
        let colormap = conn.generate_id()?;
        conn.create_colormap(ColormapAlloc::NONE, colormap, screen.root, visual)?;
        let win = conn.generate_id()?;
        conn.create_window(
            32,
            win,
            screen.root,
            -1000,
            -1000,
            w,
            h,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &CreateWindowAux::new().background_pixel(0).border_pixel(0).colormap(colormap).override_redirect(1),
        )?;
        conn.change_property32(PropMode::REPLACE, win, atoms.wm_type, AtomEnum::ATOM, &[atoms.wm_type_dnd])?;
        // Ảnh nằm trên pixmap làm nền cửa sổ → X tự vẽ lại, không cần xử lý Expose.
        let pixmap = conn.generate_id()?;
        conn.create_pixmap(32, pixmap, win, w, h)?;
        let gc = conn.generate_id()?;
        conn.create_gc(gc, pixmap, &CreateGCAux::new())?;
        // tiny-skia: RGBA đã nhân alpha; X (ARGB little-endian): BGRA.
        let mut data = img.data().to_vec();
        for px in data.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        conn.put_image(ImageFormat::Z_PIXMAP, pixmap, gc, w, h, 0, 0, 0, 32, &data)?;
        conn.free_gc(gc)?;
        conn.change_window_attributes(win, &ChangeWindowAttributesAux::new().background_pixmap(pixmap))?;
        conn.flush()?;
        Ok(Some(Self { win, pixmap, colormap, shown: false, pos: (i16::MIN, i16::MIN) }))
    }

    fn show_at(&mut self, conn: &RustConnection, x: i16, y: i16) {
        let pos = (x.saturating_add(IMAGE_OFFSET), y.saturating_add(IMAGE_OFFSET));
        if pos != self.pos {
            let _ = conn.configure_window(self.win, &ConfigureWindowAux::new().x(pos.0 as i32).y(pos.1 as i32));
            self.pos = pos;
        }
        if !self.shown {
            let _ = conn.map_window(self.win);
            self.shown = true;
        }
        let _ = conn.flush();
    }

    fn hide(&mut self, conn: &RustConnection) {
        if self.shown {
            let _ = conn.unmap_window(self.win);
            let _ = conn.flush();
            self.shown = false;
        }
    }

    fn destroy(self, conn: &RustConnection) {
        let _ = conn.destroy_window(self.win);
        let _ = conn.free_pixmap(self.pixmap);
        let _ = conn.free_colormap(self.colormap);
        let _ = conn.flush();
    }
}

/// Vẽ icon (SVG hoặc ảnh) thành ảnh `size`×`size`, RGBA đã nhân alpha.
fn rasterize(path: &str, size: u32) -> Option<resvg::tiny_skia::Pixmap> {
    use resvg::tiny_skia::{IntSize, Pixmap, Transform};
    if path.ends_with(".svg") || path.ends_with(".svgz") {
        let data = std::fs::read(path).ok()?;
        let tree = resvg::usvg::Tree::from_data(&data, &resvg::usvg::Options::default()).ok()?;
        let s = tree.size();
        let k = size as f32 / s.width().max(s.height());
        let mut pm = Pixmap::new(size, size)?;
        let (dx, dy) = ((size as f32 - s.width() * k) / 2., (size as f32 - s.height() * k) / 2.);
        resvg::render(&tree, Transform::from_row(k, 0., 0., k, dx, dy), &mut pm.as_mut());
        Some(pm)
    } else {
        let img = image::open(path).ok()?.resize(size, size, image::imageops::FilterType::Triangle).to_rgba8();
        let (w, h) = img.dimensions();
        let mut data = img.into_raw();
        for px in data.chunks_exact_mut(4) {
            let a = px[3] as u32;
            for c in &mut px[..3] {
                *c = ((*c as u32 * a + 127) / 255) as u8;
            }
        }
        Pixmap::from_vec(data, IntSize::from_wh(w, h)?)
    }
}

/// Hình kéo: một icon; nhiều mục thì thêm một icon mờ lệch phía sau (kiểu "chồng file").
fn compose(icon: &str, count: usize) -> Option<resvg::tiny_skia::Pixmap> {
    use resvg::tiny_skia::{Pixmap, PixmapPaint, Transform};
    let one = rasterize(icon, IMAGE_ICON)?;
    if count <= 1 {
        return Some(one);
    }
    let shift = 8;
    let mut pm = Pixmap::new(IMAGE_ICON + shift, IMAGE_ICON + shift)?;
    let back = PixmapPaint { opacity: 0.5, ..Default::default() };
    pm.draw_pixmap(shift as i32, shift as i32, one.as_ref(), &back, Transform::identity(), None);
    pm.draw_pixmap(0, 0, one.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
    Some(pm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composes_svg_icon() {
        let dir = std::env::temp_dir().join(format!("kdefiles-xdnd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let svg = dir.join("i.svg");
        std::fs::write(&svg, r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8" viewBox="0 0 64 64"><rect x="8" y="8" width="48" height="48" fill="#3b82f6"/></svg>"##).unwrap();
        let one = compose(svg.to_str().unwrap(), 1).unwrap();
        assert_eq!((one.width(), one.height()), (IMAGE_ICON, IMAGE_ICON));
        // Tâm có màu, góc trong suốt.
        let c = one.pixel(IMAGE_ICON / 2, IMAGE_ICON / 2).unwrap();
        assert_eq!(c.alpha(), 255);
        assert_eq!(one.pixel(0, 0).unwrap().alpha(), 0);
        let many = compose(svg.to_str().unwrap(), 3).unwrap();
        assert_eq!(many.width(), IMAGE_ICON + 8);
        std::fs::remove_dir_all(dir).ok();
    }
}
