//! Cửa sổ chính (tương ứng DolphinMainWindow): thanh công cụ, thẻ, chia đôi,
//! panel Địa điểm / Thông tin, thanh trạng thái, menu ngữ cảnh, hộp thoại, tác vụ nền.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, AnyWindowHandle, App, Bounds, ClipboardItem, Context, DragMoveEvent, ElementInputHandler, Entity, EntityInputHandler,
    ExternalPaths, FocusHandle, Focusable, FontWeight, KeyBinding, MouseButton, MouseDownEvent, Pixels, Point,
    Render, SharedString, Subscription, Task, UTF16Selection, Window, actions, anchored, canvas, deferred, div, img,
    prelude::*, px,
};

use crate::archive;
use crate::clipboard;
use crate::git::{self, Status as GitStatus};
use crate::text_input::{InputEvent, TextInput};
use crate::fsmodel::{self, SortKey};
use crate::icons;
use crate::ops::{self, AppInfo, ConflictPolicy, Progress, TransferKind, UndoOp};
use crate::pane::{DraggedFiles, Pane, PaneEvent, display_name, server_label};
use crate::places::{self, Place, PlaceSection};
use crate::settings::{Settings, ViewMode, ZOOM_MAX};
use crate::theme::{FONT_FAMILY, FONT_SIZE, Theme, ThemeMode, theme};
use crate::thumbs;
use crate::ui;

mod dialogs;
mod tg_ui;
use dialogs::{FormKind, FormState, QuickPreview, UsageState};

actions!(
    file_manager,
    [
        Back, Forward, Up, GoHome, Reload, NewTab, CloseTab, NextTab, PrevTab, ToggleSplit,
        TogglePlaces, ToggleInfo, TogglePreview, ToggleHidden, EditLocation, Search, Filter,
        ViewIcons, ViewCompact, ViewDetails, ZoomIn, ZoomOut, ZoomReset, SelectAll, InvertSelection,
        CopyFiles, CutFiles, PasteFiles, CopyPath, Duplicate, Rename, Trash, DeleteFiles, Properties,
        NewFolder, NewFile, OpenTerminal, Undo, Quit, Escape, Activate, MoveUp, MoveDown, MoveLeft,
        MoveRight, SelectUp, SelectDown, SelectLeft, SelectRight, PageUp, PageDown, SelectPageUp,
        SelectPageDown, First, Last, SelectFirst, SelectLast, ToggleSelect, CopyToOther, MoveToOther,
        FocusPlaces, Redo
    ]
);

/// Mở một cửa sổ chính mới tại `start`.
/// Cửa sổ KDE Files khác (không phải `src`) đang nằm dưới chuột khi kéo. Nhiều cửa sổ thì chọn
/// cửa sổ có cỡ khớp với cửa sổ X dưới chuột.
#[cfg(target_os = "linux")]
fn other_window_at(src: gpui::AnyWindowHandle, at: crate::xdnd::OwnTarget, cx: &mut App) -> Option<gpui::WindowHandle<MainWindow>> {
    let others: Vec<gpui::WindowHandle<MainWindow>> = cx
        .windows()
        .into_iter()
        .filter(|h| h.window_id() != src.window_id())
        .filter_map(|h| h.downcast::<MainWindow>())
        .collect();
    if others.len() <= 1 {
        return others.first().copied();
    }
    others
        .iter()
        .copied()
        .find(|h| {
            h.update(cx, |_, window, _| {
                let s = window.scale_factor();
                let v = window.viewport_size();
                (f32::from(v.width) * s - at.width as f32).abs() <= 2. && (f32::from(v.height) * s - at.height as f32).abs() <= 2.
            })
            .unwrap_or(false)
        })
        .or(others.first().copied())
}

#[cfg(target_os = "linux")]
thread_local! {
    /// Cửa sổ đang được "giả" chuột kéo qua (để xoá tô sáng khi chuột rời đi).
    static DRAG_PEER: std::cell::Cell<Option<gpui::AnyWindowHandle>> = const { std::cell::Cell::new(None) };
}

/// Kéo từ cửa sổ `src` qua cửa sổ KDE Files khác: gpui chỉ gửi sự kiện chuột cho cửa sổ nguồn (đang
/// giữ chuột), nên cửa sổ dưới chuột được báo vị trí để tự tô sáng thư mục đích.
#[cfg(target_os = "linux")]
fn forward_drag_move(src: gpui::AnyWindowHandle, cx: &mut App) {
    let target = crate::xdnd::own_hover().and_then(|at| Some((other_window_at(src, at, cx)?, at)));
    let prev = DRAG_PEER.with(|p| p.get());
    // Rời cửa sổ cũ: bỏ tô sáng.
    if let Some(prev) = prev.filter(|p| target.is_none_or(|(h, _)| AnyWindowHandle::from(h) != *p)) {
        if let Some(h) = prev.downcast::<MainWindow>() {
            let _ = h.update(cx, |this, _, cx| this.external_drag_over(None, cx));
        }
    }
    DRAG_PEER.with(|p| p.set(target.map(|(h, _)| h.into())));
    if let Some((h, at)) = target {
        let _ = h.update(cx, |this, window, cx| {
            let s = window.scale_factor();
            this.external_drag_over(Some(gpui::point(px(at.x / s), px(at.y / s))), cx);
        });
    }
}

/// Nhả chuột trên cửa sổ KDE Files khác: thả vào thư mục dưới chuột (hoặc thư mục đang mở của khung
/// dưới chuột) trong cửa sổ đó — hiện menu Di chuyển / Sao chép / Liên kết.
#[cfg(target_os = "linux")]
fn drop_into_other_window(src: gpui::AnyWindowHandle, paths: Vec<PathBuf>, at: crate::xdnd::OwnTarget, cx: &mut App) {
    DRAG_PEER.with(|p| p.set(None));
    let Some(h) = other_window_at(src, at, cx) else { return };
    let _ = h.update(cx, |this, window, cx| {
        window.activate_window();
        let s = window.scale_factor();
        this.external_drop(paths, gpui::point(px(at.x / s), px(at.y / s)), window, cx);
    });
}

pub fn open_main_window(start: PathBuf, select: Vec<PathBuf>, cx: &mut App) {
    let (w, h) = {
        let s = cx.global::<Settings>();
        (s.window_w.max(640.), s.window_h.max(400.))
    };
    let bounds = gpui::Bounds::centered(None, gpui::size(px(w), px(h)), cx);
    let opened = cx.open_window(
        gpui::WindowOptions {
            window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
            titlebar: Some(gpui::TitlebarOptions { title: Some("KDE Files".into()), ..Default::default() }),
            app_id: Some("kde-files".into()),
            window_min_size: Some(gpui::size(px(560.), px(360.))),
            ..Default::default()
        },
        |window, cx| {
            crate::single::watch_close(window, cx);
            cx.new(|cx| {
                let mut w = MainWindow::new(start, window, cx);
                w.select_initial(select, cx);
                w
            })
        },
    );
    if let Err(e) = opened {
        eprintln!("không mở được cửa sổ: {e}");
        if cx.windows().is_empty() {
            crate::single::quit(cx);
        }
    }
}

pub fn bind_keys(cx: &mut App) {
    let c = Some("FileManager");
    cx.bind_keys([
        KeyBinding::new("alt-left", Back, c),
        KeyBinding::new("backspace", Back, c),
        KeyBinding::new("alt-right", Forward, c),
        KeyBinding::new("alt-up", Up, c),
        KeyBinding::new("alt-home", GoHome, c),
        KeyBinding::new("f5", Reload, c),
        KeyBinding::new("ctrl-r", Reload, c),
        KeyBinding::new("ctrl-t", NewTab, c),
        KeyBinding::new("ctrl-w", CloseTab, c),
        KeyBinding::new("ctrl-tab", NextTab, c),
        KeyBinding::new("ctrl-pagedown", NextTab, c),
        KeyBinding::new("ctrl-shift-tab", PrevTab, c),
        KeyBinding::new("ctrl-pageup", PrevTab, c),
        KeyBinding::new("f3", ToggleSplit, c),
        KeyBinding::new("f9", TogglePlaces, c),
        KeyBinding::new("f11", ToggleInfo, c),
        KeyBinding::new("f12", TogglePreview, c),
        KeyBinding::new("ctrl-h", ToggleHidden, c),
        KeyBinding::new("alt-.", ToggleHidden, c),
        KeyBinding::new("ctrl-l", EditLocation, c),
        KeyBinding::new("alt-d", EditLocation, c),
        KeyBinding::new("f6", EditLocation, c),
        KeyBinding::new("ctrl-f", Search, c),
        KeyBinding::new("ctrl-i", Filter, c),
        KeyBinding::new("ctrl-1", ViewIcons, c),
        KeyBinding::new("ctrl-2", ViewCompact, c),
        KeyBinding::new("ctrl-3", ViewDetails, c),
        KeyBinding::new("ctrl-=", ZoomIn, c),
        KeyBinding::new("ctrl-+", ZoomIn, c),
        KeyBinding::new("ctrl-shift-=", ZoomIn, c),
        KeyBinding::new("ctrl--", ZoomOut, c),
        KeyBinding::new("ctrl-0", ZoomReset, c),
        KeyBinding::new("ctrl-a", SelectAll, c),
        KeyBinding::new("ctrl-shift-a", InvertSelection, c),
        KeyBinding::new("ctrl-c", CopyFiles, c),
        KeyBinding::new("ctrl-x", CutFiles, c),
        KeyBinding::new("ctrl-v", PasteFiles, c),
        KeyBinding::new("ctrl-alt-c", CopyPath, c),
        KeyBinding::new("ctrl-d", Duplicate, c),
        KeyBinding::new("f2", Rename, c),
        KeyBinding::new("delete", Trash, c),
        KeyBinding::new("shift-delete", DeleteFiles, c),
        KeyBinding::new("alt-enter", Properties, c),
        KeyBinding::new("f10", NewFolder, c),
        KeyBinding::new("ctrl-shift-n", NewFolder, c),
        KeyBinding::new("shift-f4", OpenTerminal, c),
        KeyBinding::new("ctrl-z", Undo, c),
        KeyBinding::new("ctrl-shift-z", Redo, c),
        KeyBinding::new("ctrl-y", Redo, c),
        KeyBinding::new("ctrl-q", Quit, c),
        KeyBinding::new("escape", Escape, c),
        KeyBinding::new("enter", Activate, c),
        KeyBinding::new("up", MoveUp, c),
        KeyBinding::new("down", MoveDown, c),
        KeyBinding::new("left", MoveLeft, c),
        KeyBinding::new("right", MoveRight, c),
        KeyBinding::new("shift-up", SelectUp, c),
        KeyBinding::new("shift-down", SelectDown, c),
        KeyBinding::new("shift-left", SelectLeft, c),
        KeyBinding::new("shift-right", SelectRight, c),
        KeyBinding::new("pageup", PageUp, c),
        KeyBinding::new("pagedown", PageDown, c),
        KeyBinding::new("shift-pageup", SelectPageUp, c),
        KeyBinding::new("shift-pagedown", SelectPageDown, c),
        KeyBinding::new("home", First, c),
        KeyBinding::new("end", Last, c),
        KeyBinding::new("shift-home", SelectFirst, c),
        KeyBinding::new("shift-end", SelectLast, c),
        KeyBinding::new("ctrl-space", ToggleSelect, c),
        KeyBinding::new("shift-f5", CopyToOther, c),
        KeyBinding::new("shift-f6", MoveToOther, c),
        KeyBinding::new("ctrl-p", FocusPlaces, c),
    ]);
}

/// Điểm gắn GVfs (máy chủ đã kết nối) chứa `path`, nếu có.
fn gvfs_mount_of(path: &Path) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let root = crate::net::gvfs_root();
        let first = path.strip_prefix(&root).ok()?.components().next()?;
        Some(root.join(first))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        None
    }
}

// ───────────────────────── Lệnh & menu ─────────────────────────

#[derive(Clone)]
pub enum Cmd {
    Back,
    Forward,
    Up,
    Home,
    Reload,
    NewTab,
    CloseTab(Option<usize>),
    NextTab,
    PrevTab,
    ActivateTab(usize),
    ToggleSplit,
    TogglePlaces,
    ToggleInfo,
    TogglePreview,
    ToggleHidden,
    EditLocation,
    Search,
    Filter,
    View(ViewMode),
    ZoomIn,
    ZoomOut,
    ZoomReset,
    SetZoom(u8),
    SelectAll,
    InvertSelection,
    Copy,
    Cut,
    Paste,
    PasteInto(PathBuf),
    CopyPath,
    Duplicate,
    Rename,
    Trash,
    Delete,
    Restore,
    EmptyTrash,
    ConfirmEmptyTrash,
    Properties,
    NewFolder,
    NewFile,
    OpenTerminal(Option<PathBuf>),
    Undo,
    Redo,
    Quit,
    Open,
    OpenWith(Arc<AppInfo>),
    /// Chạy một chương trình (trực tiếp / trong terminal / bằng Wine).
    Run(PathBuf, ops::RunVia),
    /// Đặt ứng dụng mặc định cho loại MIME.
    SetDefaultApp(String, Arc<AppInfo>),
    /// Bật/tắt một bit quyền trong hộp Thuộc tính.
    PermToggle(u32),
    PermRecursive,
    PermApply,
    /// Xem nhanh mục đang chọn (phím cách).
    QuickLook,
    DiskUsage(PathBuf),
    AskConnect,
    /// Kết nối lại sau khi người dùng chấp nhận máy chủ SSH lạ: (địa chỉ, mật khẩu).
    Connect(String, String),
    /// Chọn cách xử lý trùng tên cho một mục (`None` = tất cả).
    ConflictSet(Option<usize>, ConflictPolicy),
    ConflictApply,
    /// Hỏi GitHub ngay và báo kết quả bằng hộp thoại.
    CheckUpdate,
    ToggleUpdateCheck,
    /// Hỏi xác nhận cài bản mới (số phiên bản).
    AskUpdate(String),
    InstallUpdate(String),
    RestartApp,
    OpenInNewTab(PathBuf),
    Navigate(PathBuf),
    SortBy(SortKey),
    SortDesc(bool),
    FoldersFirst,
    ToggleTheme,
    ToggleKeepRunning,
    /// Đặt (true) / bỏ (false) KDE Files làm trình quản lý file mặc định.
    SetDefault(bool),
    AddToPlaces(PathBuf),
    RemovePlace(PathBuf),
    Unmount(String, PathBuf),
    /// Gắn phân vùng chưa mount rồi mở nó.
    Mount(String),
    /// Ngắt kết nối máy chủ (điểm gắn GVfs).
    Disconnect(PathBuf),
    Transfer(TransferKind, Vec<PathBuf>, PathBuf),
    CopyToOther,
    MoveToOther,
    About,
    Git(GitOp),
    Compress(archive::Format, Vec<PathBuf>),
    /// (file nén, mime, "giải nén thông minh tại đây")
    /// (file nén, MIME, smart = "Giải nén tại đây", mở cửa sổ mới cho thư mục kết quả)
    Extract(PathBuf, String, bool, bool),
    AskCompressTo(Vec<PathBuf>),
    CompressTo(archive::Format, Vec<PathBuf>, String),
    SetCompressFormat(archive::Format),
    /// Gán (true) / gỡ (false) một thẻ.
    ToggleTag(Vec<PathBuf>, String, bool),
    AskNewTag(Vec<PathBuf>),
    ShowTag(String),
    AskDeleteTag(String),
    DeleteTag(String),
    Share(crate::share::Target, Vec<PathBuf>),
    /// Telegram drive: đăng nhập bằng mã QR.
    TgSignIn,
    TgCancelSignIn,
    TgSignOut,
    /// Mở hộp nhập mật khẩu xác minh hai bước.
    TgAskPassword,
    /// Chọn file (`false`) hoặc thư mục (`true`) để tải lên Telegram drive.
    TgUpload(bool),
    /// Tải các mục đang chọn về thư mục cho sẵn (`None` = hỏi thư mục).
    TgDownload(Option<PathBuf>),
}

/// Thao tác git từ menu chuột phải.
#[derive(Clone)]
pub enum GitOp {
    Add(Vec<PathBuf>),
    Unstage(Vec<PathBuf>),
    /// Hỏi xác nhận trước khi huỷ thay đổi.
    AskDiscard(Vec<PathBuf>),
    Discard(Vec<PathBuf>),
    Untrack(Vec<PathBuf>),
    Diff(Vec<PathBuf>),
    Log(Option<PathBuf>),
    Status,
    AskCommit,
    Commit(String),
    Pull,
    Push,
    Fetch,
    Checkout(String),
    AskNewBranch,
    NewBranch(String),
    Init(PathBuf),
    /// Hỏi địa chỉ kho rồi clone vào thư mục này.
    AskClone(PathBuf),
    Clone(PathBuf, String),
}

#[derive(Clone)]
enum PromptKind {
    Commit,
    NewBranch,
    /// Địa chỉ kho cần clone vào thư mục này.
    Clone(PathBuf),
    /// Tạo thẻ mới và gán cho các file này.
    NewTag(Vec<PathBuf>),
    /// "Nén thành…": tên file nén, định dạng đang chọn nằm trong `compress_fmt`.
    CompressTo(Vec<PathBuf>),
}

#[derive(Clone)]
struct MenuItem {
    label: SharedString,
    icon: Option<SharedString>,
    shortcut: Option<&'static str>,
    cmd: Option<Cmd>,
    enabled: bool,
    checked: Option<bool>,
    submenu: Vec<MenuItem>,
    separator: bool,
}

impl MenuItem {
    fn new(label: impl Into<SharedString>, icon: Option<&str>, cmd: Cmd, cx: &App) -> Self {
        Self {
            label: label.into(),
            icon: icon.map(|i| icons::action(theme(cx).icon_theme, i)),
            shortcut: None,
            cmd: Some(cmd),
            enabled: true,
            checked: None,
            submenu: Vec::new(),
            separator: false,
        }
    }
    fn sep() -> Self {
        Self {
            label: "".into(),
            icon: None,
            shortcut: None,
            cmd: None,
            enabled: false,
            checked: None,
            submenu: Vec::new(),
            separator: true,
        }
    }
    fn sub(label: impl Into<SharedString>, icon: Option<&str>, items: Vec<MenuItem>, cx: &App) -> Self {
        Self {
            label: label.into(),
            icon: icon.map(|i| icons::action(theme(cx).icon_theme, i)),
            shortcut: None,
            cmd: None,
            enabled: true,
            checked: None,
            submenu: items,
            separator: false,
        }
    }
    fn key(mut self, k: &'static str) -> Self {
        self.shortcut = Some(k);
        self
    }
    fn checked(mut self, c: bool) -> Self {
        self.checked = Some(c);
        self
    }
    fn enabled(mut self, e: bool) -> Self {
        self.enabled = e;
        self
    }
    fn icon_path(mut self, p: SharedString) -> Self {
        self.icon = Some(p);
        self
    }
}

struct MenuState {
    position: Point<Pixels>,
    items: Vec<MenuItem>,
    open_sub: Option<usize>,
    /// Menu ☰ (để tô nút đang bật).
    hamburger: bool,
}

/// Phần sửa quyền trong hộp Thuộc tính.
struct PermEdit {
    mode: u32,
    orig: u32,
    /// Các mục đang chọn không cùng quyền.
    mixed: bool,
    has_dir: bool,
    recursive: bool,
    busy: bool,
}

struct PropsState {
    perm: Option<PermEdit>,
    paths: Vec<PathBuf>,
    title: String,
    icon: SharedString,
    rows: Vec<(String, String)>,
    size: Arc<Mutex<Option<String>>>,
    cancel: Arc<AtomicBool>,
    _task: Option<Task<()>>,
}

enum Dialog {
    ConfirmDelete(Vec<PathBuf>),
    ConfirmEmptyTrash,
    Conflict { kind: TransferKind, sources: Vec<PathBuf>, dest: PathBuf, items: Vec<dialogs::ConflictItem> },
    Properties(PropsState),
    About,
    /// Kết quả lệnh (git log/diff/status, lỗi…).
    Text { title: String, body: String },
    /// Hộp nhập một dòng (commit message, tên nhánh).
    Prompt { title: String, label: String, input: Entity<TextInput>, kind: PromptKind, needs_focus: bool, _sub: Subscription },
    Confirm { title: String, message: String, label: String, cmd: Cmd },
    /// Biểu mẫu nhiều ô nhập (đổi tên hàng loạt, kết nối máy chủ).
    Form(FormState),
    /// Xem nhanh; `None` = chưa nạp mục nào.
    QuickLook(Option<QuickPreview>),
    Usage(UsageState),
}

struct Job {
    id: u64,
    label: String,
    progress: Arc<Progress>,
    cancel: Arc<AtomicBool>,
}

struct Tab {
    panes: Vec<Entity<Pane>>,
    active: usize,
}

#[derive(Clone)]
struct ResizePanel(bool);

struct Empty;
impl Render for Empty {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

pub struct MainWindow {
    focus: FocusHandle,
    tabs: Vec<Tab>,
    active_tab: usize,
    places: Vec<Place>,
    devices: Vec<Place>,
    menu: Option<MenuState>,
    dialog: Option<Dialog>,
    undo: Vec<UndoOp>,
    redo: Vec<ops::RedoOp>,
    jobs: Vec<Job>,
    next_job: u64,
    clipboard: Option<(Vec<PathBuf>, bool, String)>,
    notice: Option<(String, Instant)>,
    space: Option<(PathBuf, u64, u64, Instant)>,
    info_cache: Option<(PathBuf, Option<fsmodel::Details>)>,
    title: String,
    trash_empty: bool,
    _subs: Vec<Subscription>,
    _tasks: Vec<Task<()>>,
    ticker: Option<Task<()>>,
    /// Định dạng đang chọn trong hộp "Nén thành…".
    compress_fmt: archive::Format,
}

impl Focusable for MainWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl MainWindow {
    pub fn new(start: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::flaticons::set_scale(window.scale_factor());
        let focus = cx.focus_handle();
        window.focus(&focus);
        let mut this = Self {
            focus,
            tabs: Vec::new(),
            active_tab: 0,
            places: places::standard_places(),
            devices: places::devices_quick(),
            menu: None,
            dialog: None,
            undo: Vec::new(),
            redo: Vec::new(),
            jobs: Vec::new(),
            next_job: 1,
            clipboard: None,
            notice: None,
            space: None,
            info_cache: None,
            title: String::new(),
            trash_empty: ops::trash_is_empty(),
            _subs: Vec::new(),
            _tasks: Vec::new(),
            ticker: None,
            compress_fmt: archive::Format::Zip,
        };
        let pane = this.new_pane(start, window, cx);
        this.tabs.push(Tab { panes: vec![pane], active: 0 });
        // Tự kiểm tra bản mới: một lần mỗi tiến trình, cách lần trước ít nhất 20 giờ.
        {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
            let s = cx.global::<Settings>();
            if s.check_updates && now - s.last_update_check > 20 * 3600 && crate::update::claim_auto_check() {
                this.check_update(false, cx);
            }
        }
        // Làm mới danh sách ổ đĩa & trạng thái thùng rác định kỳ (chạy nền).
        this._tasks.push(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let (devs, trash_empty) = cx
                    .background_executor()
                    .spawn(async { (places::all_devices(), ops::trash_is_empty()) })
                    .await;
                let ok = this
                    .update(cx, |this, cx| {
                        let changed = devs.len() != this.devices.len()
                            || devs.iter().zip(&this.devices).any(|(a, b)| a.path != b.path || a.usage != b.usage || a.unmounted != b.unmounted)
                            || trash_empty != this.trash_empty;
                        if changed {
                            this.devices = devs;
                            this.trash_empty = trash_empty;
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !ok {
                    break;
                }
            }
        }));
        this
    }

    /// Chọn sẵn các mục này khi thư mục đầu tiên nạp xong ("Mở thư mục chứa").
    pub fn select_initial(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if !paths.is_empty() {
            self.pane().update(cx, |p, _| p.set_pending_select(paths));
        }
    }

    fn new_pane(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Entity<Pane> {
        let pane = cx.new(|cx| Pane::new(path, cx));
        let sub = cx.subscribe_in(&pane, window, Self::on_pane_event);
        self._subs.push(sub);
        let obs = cx.observe(&pane, |_, _, cx| cx.notify());
        self._subs.push(obs);
        pane
    }

    fn tab(&self) -> &Tab {
        &self.tabs[self.active_tab]
    }

    fn pane(&self) -> Entity<Pane> {
        let t = self.tab();
        t.panes[t.active].clone()
    }

    fn other_pane(&self) -> Option<Entity<Pane>> {
        let t = self.tab();
        (t.panes.len() == 2).then(|| t.panes[1 - t.active].clone())
    }

    fn on_pane_event(&mut self, pane: &Entity<Pane>, ev: &PaneEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            PaneEvent::Activated => {
                self.menu = None;
                let t = &mut self.tabs[self.active_tab];
                if let Some(i) = t.panes.iter().position(|p| p == pane) {
                    if t.active != i {
                        t.active = i;
                        self.sync_active_flags(cx);
                    }
                }
                if !pane.read(cx).is_renaming() {
                    window.focus(&self.focus);
                }
                cx.notify();
            }
            PaneEvent::Navigated => {
                self.info_cache = None;
                cx.notify();
            }
            PaneEvent::ContextMenu { position, on_item } => {
                let items = if *on_item { self.item_menu(cx) } else { self.background_menu(cx) };
                self.open_menu(*position, items, cx);
            }
            PaneEvent::Drop { paths, dest, position } => {
                self.drop_files(paths.clone(), dest.clone(), *position, window, cx);
            }
            PaneEvent::OpenInNewTab(p) => self.open_tab(p.clone(), false, window, cx),
            PaneEvent::SubdirMenu { dir, position } => {
                let items = self.subdir_menu(dir, cx);
                self.open_menu(*position, items, cx);
            }
            PaneEvent::Undoable(op) => self.push_undo(op.clone()),
            PaneEvent::ReturnFocus => window.focus(&self.focus),
            PaneEvent::AskConnect => self.run(Cmd::AskConnect, window, cx),
            PaneEvent::TgAuth => self.tg_restore(cx),
            PaneEvent::TgSignIn => self.run(Cmd::TgSignIn, window, cx),
            PaneEvent::TgCancel => self.run(Cmd::TgCancelSignIn, window, cx),
            PaneEvent::TgPassword => self.run(Cmd::TgAskPassword, window, cx),
            PaneEvent::TgOpen(path) => self.tg_open(path.clone(), cx),
            PaneEvent::Extract { path, mime } => self.run(Cmd::Extract(path.clone(), mime.clone(), true, true), window, cx),
        }
    }

    fn sync_active_flags(&mut self, cx: &mut Context<Self>) {
        let t = &self.tabs[self.active_tab];
        let split = t.panes.len() > 1;
        for (i, p) in t.panes.iter().enumerate() {
            let active = i == t.active;
            p.update(cx, |p, cx| {
                p.is_active = active;
                p.embedded_nav = split;
                cx.notify();
            });
        }
    }

    fn push_undo(&mut self, op: UndoOp) {
        self.redo.clear();
        self.push_undo_keep(op);
    }

    /// Như `push_undo` nhưng giữ ngăn xếp "làm lại" (dùng khi chính thao tác làm lại sinh ra nó).
    fn push_undo_keep(&mut self, op: UndoOp) {
        self.undo.push(op);
        if self.undo.len() > 50 {
            self.undo.remove(0);
        }
    }

    fn notify_msg(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.notice = Some((msg.into(), Instant::now()));
        cx.notify();
    }

    fn open_menu(&mut self, position: Point<Pixels>, items: Vec<MenuItem>, cx: &mut Context<Self>) {
        self.menu = Some(MenuState { position, items, open_sub: None, hamburger: false });
        cx.notify();
    }

    fn open_tab(&mut self, path: PathBuf, activate: bool, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.new_pane(path, window, cx);
        self.tabs.insert(self.active_tab + 1, Tab { panes: vec![pane], active: 0 });
        if activate {
            self.active_tab += 1;
        }
        self.sync_active_flags(cx);
        cx.notify();
    }

    // ───────────────────────── Thực thi lệnh ─────────────────────────

    fn run(&mut self, cmd: Cmd, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let pane = self.pane();
        if crate::tg::is_path(&pane.read(cx).path) && tg_ui::unsupported(&cmd) {
            return self.notify_msg("Thao tác này chưa hỗ trợ trên Telegram drive", cx);
        }
        match cmd {
            Cmd::TgSignIn => self.tg_sign_in(window, cx),
            Cmd::TgCancelSignIn => self.tg_cancel_sign_in(cx),
            Cmd::TgSignOut => self.tg_sign_out(cx),
            Cmd::TgAskPassword => self.tg_ask_password(window, cx),
            Cmd::TgUpload(folders) => self.tg_pick_upload(folders, cx),
            Cmd::TgDownload(dest) => self.tg_download_selected(dest, cx),
            Cmd::Back => pane.update(cx, |p, cx| p.go_back(cx)),
            Cmd::Forward => pane.update(cx, |p, cx| p.go_forward(cx)),
            Cmd::Up => pane.update(cx, |p, cx| p.go_up(cx)),
            Cmd::Home => pane.update(cx, |p, cx| p.navigate(places::home_dir(), cx)),
            Cmd::Reload => pane.update(cx, |p, cx| p.reload(cx)),
            Cmd::Navigate(path) => pane.update(cx, |p, cx| p.navigate(path, cx)),
            Cmd::NewTab => {
                let path = pane.read(cx).path.clone();
                self.open_tab(path, true, window, cx);
            }
            Cmd::OpenInNewTab(path) => self.open_tab(path, false, window, cx),
            Cmd::CloseTab(idx) => {
                let idx = idx.unwrap_or(self.active_tab);
                if self.tabs.len() <= 1 {
                    if idx == self.active_tab {
                        crate::single::close_window(window.window_handle(), cx);
                    }
                    return;
                }
                self.tabs.remove(idx);
                if self.active_tab >= self.tabs.len() || idx < self.active_tab {
                    self.active_tab = self.active_tab.saturating_sub(1);
                }
                self.sync_active_flags(cx);
            }
            Cmd::NextTab => {
                self.active_tab = (self.active_tab + 1) % self.tabs.len();
                self.sync_active_flags(cx);
            }
            Cmd::PrevTab => {
                self.active_tab = (self.active_tab + self.tabs.len() - 1) % self.tabs.len();
                self.sync_active_flags(cx);
            }
            Cmd::ActivateTab(i) => {
                if i < self.tabs.len() {
                    self.active_tab = i;
                    self.sync_active_flags(cx);
                }
            }
            Cmd::ToggleSplit => {
                let t = &self.tabs[self.active_tab];
                if t.panes.len() == 2 {
                    let t = &mut self.tabs[self.active_tab];
                    let keep = t.panes[t.active].clone();
                    t.panes = vec![keep];
                    t.active = 0;
                } else {
                    let path = pane.read(cx).path.clone();
                    let p = self.new_pane(path, window, cx);
                    let t = &mut self.tabs[self.active_tab];
                    t.panes.push(p);
                    t.active = 1;
                }
                self.sync_active_flags(cx);
            }
            Cmd::TogglePlaces => {
                let s = cx.global_mut::<Settings>();
                s.show_places = !s.show_places;
            }
            Cmd::ToggleInfo => {
                let s = cx.global_mut::<Settings>();
                s.show_info = !s.show_info;
            }
            Cmd::TogglePreview => {
                let v = !pane.read(cx).show_preview;
                self.for_all_panes(cx, |p, cx| p.set_show_preview(v, cx));
            }
            Cmd::ToggleHidden => {
                let v = !pane.read(cx).show_hidden;
                pane.update(cx, |p, cx| p.set_show_hidden(v, cx));
            }
            Cmd::EditLocation => pane.update(cx, |p, cx| p.edit_location(cx)),
            Cmd::Search => pane.update(cx, |p, cx| p.toggle_search(cx)),
            Cmd::Filter => pane.update(cx, |p, cx| p.toggle_filter(cx)),
            Cmd::View(m) => pane.update(cx, |p, cx| p.set_view_mode(m, cx)),
            Cmd::ZoomIn => pane.update(cx, |p, cx| {
                let z = p.zoom.saturating_add(1);
                p.set_zoom(z, cx)
            }),
            Cmd::ZoomOut => pane.update(cx, |p, cx| {
                let z = p.zoom.saturating_sub(1);
                p.set_zoom(z, cx)
            }),
            Cmd::ZoomReset => pane.update(cx, |p, cx| {
                let z = match p.view_mode {
                    ViewMode::Icons => 4,
                    _ => 1,
                };
                p.set_zoom(z, cx)
            }),
            Cmd::SetZoom(z) => pane.update(cx, |p, cx| p.set_zoom(z, cx)),
            Cmd::SelectAll => pane.update(cx, |p, cx| p.select_all(cx)),
            Cmd::InvertSelection => pane.update(cx, |p, cx| p.invert_selection(cx)),
            Cmd::Copy | Cmd::Cut => {
                let paths = pane.read(cx).selected_paths();
                if paths.is_empty() {
                    return;
                }
                let cut = matches!(cmd, Cmd::Cut);
                let text = paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("\n");
                self.set_clipboard(clipboard::Content { text: text.clone(), files: Some((paths.clone(), cut)) }, cx);
                let n = paths.len();
                self.clipboard = Some((paths, cut, text));
                self.notify_msg(
                    format!("Đã {} {} mục vào bộ nhớ tạm", if cut { "cắt" } else { "sao chép" }, n),
                    cx,
                );
            }
            Cmd::Paste => {
                let p = pane.read(cx);
                // Dán vào thư mục đang chọn nếu chọn đúng một thư mục (như Dolphin).
                let sel = p.selected_entries();
                let dest = if sel.len() == 1 && sel[0].is_dir { sel[0].path.clone() } else { p.path.clone() };
                self.paste_into(dest, window, cx);
            }
            Cmd::PasteInto(dest) => self.paste_into(dest, window, cx),
            Cmd::CopyPath => {
                let paths = pane.read(cx).selected_paths();
                let text = if paths.is_empty() {
                    pane.read(cx).path.to_string_lossy().to_string()
                } else {
                    paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("\n")
                };
                let shown = text.clone();
                self.set_clipboard(clipboard::Content { text, files: None }, cx);
                self.notify_msg(format!("Đã sao chép đường dẫn: {shown}"), cx);
            }
            Cmd::Duplicate => {
                let paths = pane.read(cx).selected_paths();
                if let Some(dir) = paths.first().and_then(|p| p.parent()).map(Path::to_path_buf) {
                    self.start_transfer(TransferKind::Copy, paths, dir, ConflictPolicy::Rename, cx);
                }
            }
            Cmd::Rename => {
                let paths = pane.read(cx).selected_paths();
                if paths.len() > 1 {
                    self.open_form(
                        FormKind::BatchRename(paths),
                        vec![("Đoạn chữ cần tìm", String::new(), false), ("Chữ thay thế hoặc mẫu tên, vd. Ảnh ##", String::new(), false)],
                        window,
                        cx,
                    );
                } else {
                    pane.update(cx, |p, cx| p.begin_rename(cx))
                }
            }
            Cmd::QuickLook => {
                if pane.read(cx).cursor_entry().is_some() || !pane.read(cx).selected_paths().is_empty() {
                    self.dialog = Some(Dialog::QuickLook(None));
                }
            }
            Cmd::DiskUsage(dir) => self.start_usage(dir, cx),
            Cmd::CheckUpdate => self.check_update(true, cx),
            Cmd::ToggleUpdateCheck => {
                let s = cx.global_mut::<Settings>();
                s.check_updates = !s.check_updates;
                s.save();
            }
            Cmd::AskUpdate(version) => {
                let method = crate::update::method();
                self.dialog = Some(Dialog::Confirm {
                    title: "Cập nhật KDE Files".into(),
                    message: format!(
                        "Đã có bản {version} (bạn đang dùng {}).\n\n{}",
                        crate::update::current_version(),
                        method.describe()
                    ),
                    label: if method == crate::update::Method::Manual { "Mở trang tải về".into() } else { "Tải và cài đặt".into() },
                    cmd: Cmd::InstallUpdate(version),
                });
            }
            Cmd::InstallUpdate(version) => {
                self.dialog = None;
                self.install_update(version, cx);
            }
            Cmd::RestartApp => {
                self.dialog = None;
                let dir = pane.read(cx).path.clone();
                match crate::update::spawn_after_exit(&dir) {
                    Ok(()) => crate::single::quit(cx),
                    Err(e) => pane.update(cx, |p, cx| p.show_message(e, true, cx)),
                }
            }
            Cmd::ConflictSet(idx, policy) => {
                if let Some(Dialog::Conflict { items, .. }) = &mut self.dialog {
                    for (i, it) in items.iter_mut().enumerate() {
                        if idx.is_none_or(|x| x == i) {
                            it.choice = policy;
                        }
                    }
                }
            }
            Cmd::ConflictApply => {
                if let Some(Dialog::Conflict { kind, sources, dest, items }) = self.dialog.take() {
                    let choices = items.into_iter().map(|it| (it.src, it.choice)).collect();
                    self.start_transfer_with(kind, sources, dest, ConflictPolicy::Rename, choices, cx);
                }
            }
            Cmd::AskConnect => self.open_form(
                FormKind::Connect,
                vec![("sftp://ten@may-chu/duong/dan", String::new(), false), ("Mật khẩu", String::new(), true)],
                window,
                cx,
            ),
            Cmd::Connect(addr, password) => {
                self.dialog = None;
                self.connect_server(addr, password, true, window, cx);
            }
            Cmd::Trash => {
                let p = pane.read(cx);
                let paths = p.selected_paths();
                if paths.is_empty() {
                    return;
                }
                // Telegram không có thùng rác: luôn hỏi xác nhận trước khi xoá.
                if ops::is_in_trash(&p.path) || crate::tg::is_path(&p.path) {
                    self.dialog = Some(Dialog::ConfirmDelete(paths));
                } else {
                    self.trash_paths(paths, cx);
                }
            }
            Cmd::Delete => {
                let paths = pane.read(cx).selected_paths();
                if !paths.is_empty() {
                    self.dialog = Some(Dialog::ConfirmDelete(paths));
                }
            }
            Cmd::Restore => {
                let paths = pane.read(cx).selected_paths();
                let mut errs = Vec::new();
                for p in &paths {
                    if let Err(e) = ops::restore_from_trash(p) {
                        errs.push(e);
                    }
                }
                if errs.is_empty() {
                    self.notify_msg(format!("Đã khôi phục {} mục", paths.len()), cx);
                } else {
                    pane.update(cx, |p, cx| p.show_message(errs.join("; "), true, cx));
                }
            }
            Cmd::ConfirmEmptyTrash => self.dialog = Some(Dialog::ConfirmEmptyTrash),
            Cmd::EmptyTrash => {
                self.dialog = None;
                let task = cx.background_executor().spawn(async { ops::empty_trash() });
                self._tasks.push(cx.spawn(async move |this, cx| {
                    let _ = task.await;
                    let _ = this.update(cx, |this, cx| {
                        this.trash_empty = true;
                        this.notify_msg("Đã dọn sạch Thùng rác", cx);
                    });
                }));
            }
            Cmd::Properties => self.show_properties(cx),
            Cmd::NewFolder => pane.update(cx, |p, cx| p.create_new(true, cx)),
            Cmd::NewFile => pane.update(cx, |p, cx| p.create_new(false, cx)),
            Cmd::OpenTerminal(dir) => {
                let dir = dir.unwrap_or_else(|| pane.read(cx).path.clone());
                if let Err(e) = ops::open_terminal(&dir) {
                    pane.update(cx, |p, cx| p.show_message(e, true, cx));
                }
            }
            Cmd::Undo => {
                if let Some(op) = self.undo.pop() {
                    let label = op.label();
                    match op.undo() {
                        Ok(redo) => {
                            self.redo.push(redo);
                            self.notify_msg(format!("{label} (Ctrl+Shift+Z để làm lại)"), cx)
                        }
                        Err(e) => pane.update(cx, |p, cx| p.show_message(format!("Không thể hoàn tác: {e}"), true, cx)),
                    }
                    self.for_all_panes(cx, |p, cx| p.reload(cx));
                }
            }
            Cmd::Redo => {
                if let Some(op) = self.redo.pop() {
                    let label = op.label();
                    match op.redo() {
                        Ok(undo) => {
                            self.push_undo_keep(undo);
                            self.notify_msg(label, cx)
                        }
                        Err(e) => pane.update(cx, |p, cx| p.show_message(format!("Không thể làm lại: {e}"), true, cx)),
                    }
                    self.for_all_panes(cx, |p, cx| p.reload(cx));
                }
            }
            Cmd::SetDefaultApp(mime, app) => match ops::set_default_app(&mime, &app) {
                Ok(()) => self.notify_msg(format!("Đã đặt {} làm ứng dụng mặc định cho {mime}", app.name), cx),
                Err(e) => pane.update(cx, |p, cx| p.show_message(e, true, cx)),
            },
            Cmd::PermToggle(bit) => {
                if let Some(Dialog::Properties(PropsState { perm: Some(pe), .. })) = &mut self.dialog {
                    pe.mode ^= bit;
                    pe.mixed = false;
                }
            }
            Cmd::PermRecursive => {
                if let Some(Dialog::Properties(PropsState { perm: Some(pe), .. })) = &mut self.dialog {
                    pe.recursive = !pe.recursive;
                }
            }
            Cmd::PermApply => self.apply_permissions(cx),
            Cmd::Quit => crate::single::quit_command(window.window_handle(), cx),
            Cmd::SetDefault(set) => {
                let title = if set { "Đặt làm trình quản lý file mặc định" } else { "Bỏ làm trình quản lý file mặc định" };
                let task = cx.background_executor().spawn(async move {
                    if set { crate::defaults::set_default() } else { crate::defaults::unset_default() }
                });
                self._tasks.push(cx.spawn(async move |this, cx| {
                    let result = task.await;
                    let _ = this.update(cx, |this, cx| {
                        if set && result.is_ok() && crate::single::supported() {
                            crate::single::set_daemon(); // ở lại nền ngay từ bây giờ
                        }
                        this.dialog = Some(match result {
                            Ok(lines) => Dialog::Text { title: title.into(), body: lines.join("\n") },
                            Err(e) => Dialog::Text { title: format!("{title} — lỗi"), body: e },
                        });
                        cx.notify();
                    });
                }));
            }
            Cmd::ToggleKeepRunning => {
                let s = cx.global_mut::<Settings>();
                s.keep_running = !s.keep_running;
                s.save();
            }
            Cmd::Open => {
                if matches!(self.dialog, Some(Dialog::QuickLook(_))) {
                    self.dialog = None;
                }
                pane.update(cx, |p, cx| p.activate_selection(cx))
            }
            Cmd::Run(path, via) => pane.update(cx, |p, cx| p.run_program(path, via, cx)),
            Cmd::OpenWith(app) => {
                let files = pane.read(cx).selected_paths();
                if let Err(e) = ops::launch_app(&app, &files) {
                    pane.update(cx, |p, cx| p.show_message(e, true, cx));
                }
            }
            Cmd::SortBy(k) => pane.update(cx, |p, cx| p.set_sort(k, Some(p.sort_desc), cx)),
            Cmd::SortDesc(d) => pane.update(cx, |p, cx| {
                let k = p.sort_key;
                p.set_sort(k, Some(d), cx)
            }),
            Cmd::FoldersFirst => pane.update(cx, |p, cx| {
                let v = !p.folders_first;
                p.set_folders_first(v, cx)
            }),
            Cmd::ToggleTheme => {
                let mode = if theme(cx).mode == ThemeMode::Light { ThemeMode::Dark } else { ThemeMode::Light };
                cx.set_global(Theme::for_mode(mode));
                cx.global_mut::<Settings>().theme = mode;
                self.for_all_panes(cx, |p, cx| p.theme_changed(cx));
            }
            Cmd::AddToPlaces(path) => {
                let s = cx.global_mut::<Settings>();
                if !s.bookmarks.iter().any(|(_, p)| *p == path) {
                    s.bookmarks.push((display_name(&path), path));
                    s.save();
                }
            }
            Cmd::RemovePlace(path) => {
                let s = cx.global_mut::<Settings>();
                s.bookmarks.retain(|(_, p)| *p != path);
                s.save();
            }
            Cmd::Unmount(dev, mnt) => {
                let task = cx.background_executor().spawn(async move {
                    let ok = std::process::Command::new("udisksctl")
                        .args(["unmount", "-b", &dev])
                        .output()
                        .map(|o| o.status.success())
                        .unwrap_or(false);
                    let ok = ok || std::process::Command::new("umount").arg(&mnt).status().map(|s| s.success()).unwrap_or(false);
                    (ok, places::all_devices_now())
                });
                self._tasks.push(cx.spawn(async move |this, cx| {
                    let (ok, devices) = task.await;
                    let _ = this.update(cx, |this, cx| {
                        this.devices = devices;
                        this.notify_msg(if ok { "Đã tháo thiết bị" } else { "Không thể tháo thiết bị" }, cx);
                    });
                }));
            }
            Cmd::Mount(dev) => {
                self.notify_msg(format!("Đang gắn {dev}…"), cx);
                let task = cx.background_executor().spawn(async move { (places::mount_device(&dev), places::all_devices_now()) });
                self._tasks.push(cx.spawn(async move |this, cx| {
                    let (result, devices) = task.await;
                    let _ = this.update(cx, |this, cx| {
                        this.devices = devices;
                        match result {
                            Ok(path) => {
                                this.notify_msg(format!("Đã gắn tại {}", path.display()), cx);
                                this.pane().update(cx, |p, cx| p.navigate(path, cx));
                            }
                            Err(e) => this.pane().update(cx, |p, cx| p.show_message(format!("Không gắn được ổ: {e}"), true, cx)),
                        }
                        cx.notify();
                    });
                }));
            }
            Cmd::Disconnect(mount) => {
                #[cfg(target_os = "linux")]
                {
                    pane.update(cx, |p, cx| p.navigate(places::home_dir(), cx));
                    let task = cx.background_executor().spawn(async move { crate::net::unmount(&mount) });
                    self._tasks.push(cx.spawn(async move |this, cx| {
                        let r = task.await;
                        let _ = this.update(cx, |this, cx| match r {
                            Ok(()) => this.notify_msg("Đã ngắt kết nối máy chủ", cx),
                            Err(e) => this.pane().update(cx, |p, cx| p.show_message(e, true, cx)),
                        });
                    }));
                }
                #[cfg(not(target_os = "linux"))]
                let _ = mount;
            }
            Cmd::Transfer(kind, paths, dest) => self.begin_transfer(kind, paths, dest, cx),
            Cmd::CopyToOther | Cmd::MoveToOther => {
                if let Some(other) = self.other_pane() {
                    let dest = other.read(cx).path.clone();
                    let paths = pane.read(cx).selected_paths();
                    let kind = if matches!(cmd, Cmd::CopyToOther) { TransferKind::Copy } else { TransferKind::Move };
                    if !paths.is_empty() {
                        self.begin_transfer(kind, paths, dest, cx);
                    }
                }
            }
            Cmd::About => self.dialog = Some(Dialog::About),
            Cmd::Git(op) => self.git_op(op, window, cx),
            Cmd::Compress(fmt, sources) => {
                let Some(dir) = sources.first().and_then(|p| p.parent()).map(Path::to_path_buf) else { return };
                let dest = ops::unique_name(&dir, &archive::suggested_name(&sources, fmt));
                let label = format!("Đang nén \"{}\"", dest.file_name().unwrap_or_default().to_string_lossy());
                self.start_job(label, cx, move |cancel, prog| {
                    archive::compress(&sources, &dest, fmt, cancel, prog).map(|_| vec![dest])
                });
            }
            Cmd::AskCompressTo(sources) => {
                let suggested = archive::suggested_name(&sources, self.compress_fmt);
                let stem = suggested.trim_end_matches(&format!(".{}", self.compress_fmt.ext())).to_string();
                self.open_prompt_with(
                    "Nén thành…".into(),
                    format!("Nén {} mục. Tên file nén (phần mở rộng tự thêm theo định dạng):", sources.len()),
                    "Tên file nén",
                    &stem,
                    PromptKind::CompressTo(sources),
                    window,
                    cx,
                );
            }
            Cmd::SetCompressFormat(f) => self.compress_fmt = f,
            Cmd::CompressTo(fmt, sources, name) => {
                let Some(dir) = sources.first().and_then(|p| p.parent()).map(Path::to_path_buf) else { return };
                if let Err(e) = ops::validate_name(&name) {
                    pane.update(cx, |p, cx| p.show_message(e, true, cx));
                    return;
                }
                let dest = ops::unique_name(&dir, &name);
                let label = format!("Đang nén \"{}\"", dest.file_name().unwrap_or_default().to_string_lossy());
                self.start_job(label, cx, move |cancel, prog| {
                    archive::compress(&sources, &dest, fmt, cancel, prog).map(|_| vec![dest])
                });
            }
            Cmd::ToggleTag(paths, tag, on) => {
                match crate::tags::set_tag(&paths, &tag, on) {
                    Ok(()) => self.notify_msg(
                        if on { format!("Đã gán thẻ \"{tag}\" cho {} mục", paths.len()) } else { format!("Đã gỡ thẻ \"{tag}\"") },
                        cx,
                    ),
                    Err(e) => pane.update(cx, |p, cx| p.show_message(e, true, cx)),
                }
                self.for_all_panes(cx, |p, cx| p.reload(cx));
            }
            Cmd::AskNewTag(paths) => self.open_prompt(
                "Tạo thẻ mới".into(),
                if paths.is_empty() { "Tên thẻ:".into() } else { format!("Tên thẻ (sẽ gán cho {} mục):", paths.len()) },
                "vd. Công việc",
                PromptKind::NewTag(paths),
                window,
                cx,
            ),
            Cmd::ShowTag(tag) => {
                pane.update(cx, |p, cx| p.show_tag(tag, cx));
                window.focus(&self.focus);
            }
            Cmd::AskDeleteTag(tag) => {
                self.dialog = Some(Dialog::Confirm {
                    title: "Xoá thẻ".into(),
                    message: format!("Xoá thẻ \"{tag}\" khỏi mọi file đang mang nó? Bản thân các file không bị xoá."),
                    label: "Xoá thẻ".into(),
                    cmd: Cmd::DeleteTag(tag),
                });
            }
            Cmd::DeleteTag(tag) => {
                self.dialog = None;
                if let Err(e) = crate::tags::delete(&tag) {
                    pane.update(cx, |p, cx| p.show_message(e, true, cx));
                }
                let viewing = pane.read(cx).tag_view.as_deref() == Some(tag.as_str());
                if viewing {
                    pane.update(cx, |p, cx| p.go_back(cx));
                }
                self.for_all_panes(cx, |p, cx| p.reload(cx));
            }
            Cmd::Share(target, files) => {
                let label = target.label();
                let task = cx.background_executor().spawn(async move { crate::share::share(&target, &files) });
                self._tasks.push(cx.spawn(async move |this, cx| {
                    let r = task.await;
                    let _ = this.update(cx, |this, cx| match r {
                        Ok(()) => this.notify_msg(format!("{}: đã mở", label.trim_end_matches('…')), cx),
                        Err(e) => this.pane().update(cx, |p, cx| p.show_message(e, true, cx)),
                    });
                }));
            }
            Cmd::Extract(path, mime, smart, open) => {
                let label = format!("Đang giải nén \"{}\"", path.file_name().unwrap_or_default().to_string_lossy());
                // Mở bằng click đúp: giải nén xong thì mở thư mục kết quả trong cửa sổ mới.
                let then: Option<Box<dyn FnOnce(&[PathBuf], &mut App)>> = open.then(|| {
                    Box::new(|created: &[PathBuf], cx: &mut App| {
                        if let Some(dir) = created.first().filter(|p| p.is_dir()).cloned() {
                            cx.defer(move |cx| open_main_window(dir, Vec::new(), cx));
                        }
                    }) as Box<dyn FnOnce(&[PathBuf], &mut App)>
                });
                self.start_job_then(label, cx, move |cancel, prog| {
                    archive::extract(&path, &mime, smart, cancel, prog).map(|p| vec![p])
                }, then);
            }
        }
        cx.notify();
    }

    fn for_all_panes(&mut self, cx: &mut Context<Self>, f: impl Fn(&mut Pane, &mut Context<Pane>)) {
        let panes: Vec<_> = self.tabs.iter().flat_map(|t| t.panes.clone()).collect();
        for p in panes {
            p.update(cx, |p, cx| f(p, cx));
        }
    }

    /// Đưa nội dung lên clipboard hệ thống; nếu không có X11 thì dùng clipboard của gpui.
    fn set_clipboard(&mut self, content: clipboard::Content, cx: &mut Context<Self>) {
        let text = content.text.clone();
        if !clipboard::write(content) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste_into(&mut self, dest: PathBuf, _window: &mut Window, cx: &mut Context<Self>) {
        // Ưu tiên dữ liệu file chuẩn (Nautilus/Dolphin/chính ứng dụng này).
        let (paths, cut) = if let Some((files, cut)) = clipboard::read_files() {
            (files.into_iter().filter(|p| std::fs::symlink_metadata(p).is_ok()).collect::<Vec<_>>(), cut)
        } else if !clipboard::available() {
            // Wayland thuần: dùng trạng thái nội bộ hoặc đường dẫn dạng văn bản.
            let sys = cx.read_from_clipboard().and_then(|c| c.text()).unwrap_or_default();
            match &self.clipboard {
                Some((paths, cut, text)) if *text == sys || sys.is_empty() => (paths.clone(), *cut),
                _ => (ops::parse_clipboard_paths(&sys), false),
            }
        } else {
            (Vec::new(), false)
        };
        if paths.is_empty() {
            self.notify_msg("Bộ nhớ tạm không có file để dán", cx);
            return;
        }
        if cut {
            // Như Dolphin: sau khi dán, nội dung "cắt" không còn hiệu lực.
            self.clipboard = None;
            let text = paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("\n");
            self.set_clipboard(clipboard::Content { text, files: None }, cx);
        }
        self.begin_transfer(if cut { TransferKind::Move } else { TransferKind::Copy }, paths, dest, cx);
    }

    /// Kiểm tra trùng tên trước; nếu có thì hỏi người dùng.
    fn begin_transfer(&mut self, kind: TransferKind, sources: Vec<PathBuf>, dest: PathBuf, cx: &mut Context<Self>) {
        // Telegram drive: đích là drive → tải lên; nguồn là drive → tải về thư mục đích.
        if crate::tg::is_path(&dest) {
            return self.tg_upload(sources, cx);
        }
        if sources.iter().any(|p| crate::tg::is_path(p)) {
            return self.tg_download(sources, dest, cx);
        }
        let conflicts = if kind == TransferKind::Link { Vec::new() } else { ops::conflicts(&sources, &dest) };
        if conflicts.is_empty() {
            self.start_transfer(kind, sources, dest, ConflictPolicy::Rename, cx);
        } else {
            let items = dialogs::conflict_items(&sources, &dest);
            self.dialog = Some(Dialog::Conflict { kind, sources, dest, items });
            cx.notify();
        }
    }

    fn start_transfer(
        &mut self,
        kind: TransferKind,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        policy: ConflictPolicy,
        cx: &mut Context<Self>,
    ) {
        self.start_transfer_with(kind, sources, dest, policy, Vec::new(), cx);
    }

    /// Như `start_transfer`; `choices` = cách xử lý trùng tên riêng cho từng mục nguồn.
    fn start_transfer_with(
        &mut self,
        kind: TransferKind,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        policy: ConflictPolicy,
        choices: Vec<(PathBuf, ConflictPolicy)>,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_job;
        self.next_job += 1;
        let progress = Arc::new(Progress::default());
        let cancel = Arc::new(AtomicBool::new(false));
        let verb = match kind {
            TransferKind::Copy => "Đang sao chép",
            TransferKind::Move => "Đang di chuyển",
            TransferKind::Link => "Đang tạo liên kết",
        };
        self.jobs.push(Job {
            id,
            label: format!("{verb} {} mục tới \"{}\"", sources.len(), display_name(&dest)),
            progress: progress.clone(),
            cancel: cancel.clone(),
        });
        self.ensure_ticker(cx);
        let task = cx.background_executor().spawn({
            let (progress, cancel, dest) = (progress.clone(), cancel.clone(), dest.clone());
            async move {
                let pick = |p: &Path| choices.iter().find(|(s, _)| s == p).map_or(policy, |(_, c)| *c);
                ops::transfer_with(kind, &sources, &dest, &pick, &cancel, &progress)
            }
        });
        let pane = self.pane();
        self._tasks.push(cx.spawn(async move |this, cx| {
            let (done, errors) = task.await;
            let _ = this.update(cx, |this, cx| {
                this.jobs.retain(|j| j.id != id);
                let created: Vec<PathBuf> = done.iter().map(|(_, d)| d.clone()).collect();
                match kind {
                    TransferKind::Copy | TransferKind::Link if !created.is_empty() => {
                        this.push_undo(UndoOp::Copy { created: created.clone() })
                    }
                    TransferKind::Move if !done.is_empty() => {
                        for (from, to) in &done {
                            crate::tags::path_moved(from, to);
                        }
                        this.push_undo(UndoOp::Move { pairs: done.clone() })
                    }
                    _ => {}
                }
                if !errors.is_empty() {
                    pane.update(cx, |p, cx| p.show_message(errors.join("\n"), true, cx));
                } else {
                    let n = created.len();
                    this.notify_msg(format!("Hoàn tất: {n} mục"), cx);
                }
                // Chọn các mục mới nếu đang xem thư mục đích.
                if pane.read(cx).path == dest && !created.is_empty() {
                    pane.update(cx, |p, cx| p.select_paths(created, cx));
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Chạy một tác vụ nền có tiến độ/huỷ (nén, giải nén). Kết quả: các đường dẫn mới tạo.
    fn start_job(
        &mut self,
        label: String,
        cx: &mut Context<Self>,
        work: impl FnOnce(&AtomicBool, &Progress) -> Result<Vec<PathBuf>, String> + Send + 'static,
    ) {
        self.start_job_then(label, cx, work, None);
    }

    /// Như `start_job`, thêm `then` chạy với các đường dẫn đã tạo khi thành công.
    fn start_job_then(
        &mut self,
        label: String,
        cx: &mut Context<Self>,
        work: impl FnOnce(&AtomicBool, &Progress) -> Result<Vec<PathBuf>, String> + Send + 'static,
        then: Option<Box<dyn FnOnce(&[PathBuf], &mut App)>>,
    ) {
        let id = self.next_job;
        self.next_job += 1;
        let progress = Arc::new(Progress::default());
        let cancel = Arc::new(AtomicBool::new(false));
        self.jobs.push(Job { id, label, progress: progress.clone(), cancel: cancel.clone() });
        self.ensure_ticker(cx);
        let task = cx.background_executor().spawn(async move { work(&cancel, &progress) });
        let pane = self.pane();
        self._tasks.push(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.jobs.retain(|j| j.id != id);
                match result {
                    Ok(created) => {
                        let name = created.first().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        this.push_undo(UndoOp::Copy { created: created.clone() });
                        this.notify_msg(format!("Hoàn tất: \"{name}\""), cx);
                        let in_view = created.first().and_then(|p| p.parent()) == Some(pane.read(cx).path.as_path());
                        if let Some(then) = then {
                            then(&created, cx);
                        }
                        if in_view {
                            pane.update(cx, |p, cx| p.select_paths(created, cx));
                        }
                    }
                    Err(e) if e == crate::copier::CANCELLED => this.notify_msg("Đã huỷ", cx),
                    Err(e) => pane.update(cx, |p, cx| p.show_message(e, true, cx)),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn git_root(&self, cx: &App) -> Option<PathBuf> {
        self.pane().read(cx).git.as_ref().map(|g| g.root.clone())
    }

    /// Chạy git ở nền. `show` = luôn hiện kết quả trong hộp thoại; ngược lại chỉ hiện khi lỗi.
    fn run_git(&mut self, root: PathBuf, args: Vec<String>, title: String, show: bool, cx: &mut Context<Self>) {
        self.notify_msg(format!("git {}…", args.first().cloned().unwrap_or_default()), cx);
        let task = cx.background_executor().spawn({
            let root = root.clone();
            async move { git::run_owned(&root, args) }
        });
        let pane = self.pane();
        self._tasks.push(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(out) if show => {
                        let body = if out.trim().is_empty() { "(không có nội dung)".to_string() } else { out };
                        this.dialog = Some(Dialog::Text { title, body });
                    }
                    Ok(out) => {
                        let first = out.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
                        this.notify_msg(if first.is_empty() { format!("{title}: xong") } else { format!("{title}: {first}") }, cx);
                    }
                    Err(e) => this.dialog = Some(Dialog::Text { title: format!("{title} — lỗi"), body: e }),
                }
                pane.update(cx, |p, cx| p.reload(cx));
                cx.notify();
            });
        }));
    }

    fn git_op(&mut self, op: GitOp, window: &mut Window, cx: &mut Context<Self>) {
        if let GitOp::Init(dir) = &op {
            let dir = dir.clone();
            self.run_git(dir, vec!["init".into()], "Khởi tạo kho Git".into(), false, cx);
            return;
        }
        if let GitOp::AskClone(dir) = &op {
            let clip = cx.read_from_clipboard().and_then(|c| c.text()).unwrap_or_default();
            let initial = if git::looks_like_url(&clip) { clip.trim().to_string() } else { String::new() };
            let label = format!("Địa chỉ kho (HTTPS hoặc SSH) — sẽ tải về \"{}\":", display_name(dir));
            self.open_prompt_with("Clone kho Git".into(), label, "https://github.com/nguoi-dung/kho.git", &initial, PromptKind::Clone(dir.clone()), window, cx);
            return;
        }
        if let GitOp::Clone(dir, url) = &op {
            self.dialog = None;
            let (dir, url) = (dir.clone(), url.clone());
            let label = format!("Đang clone \"{}\"", git::clone_dir_name(&url));
            self.start_job(label, cx, move |cancel, prog| git::clone(&dir, &url, cancel, prog).map(|p| vec![p]));
            return;
        }
        let Some(root) = self.git_root(cx) else { return };
        let specs = |paths: &[PathBuf]| -> Vec<String> { paths.iter().map(|p| git::rel(&root, p)).collect() };
        let with = |base: &[&str], paths: &[PathBuf]| -> Vec<String> {
            let mut v: Vec<String> = base.iter().map(|s| s.to_string()).collect();
            v.push("--".into());
            v.extend(specs(paths));
            v
        };
        match op {
            GitOp::Add(p) => self.run_git(root.clone(), with(&["add"], &p), "Git: Thêm".into(), false, cx),
            GitOp::Unstage(p) => self.run_git(root.clone(), with(&["restore", "--staged"], &p), "Git: Bỏ stage".into(), false, cx),
            GitOp::AskDiscard(p) => {
                let what = if p.len() == 1 {
                    format!("\"{}\"", p[0].file_name().unwrap_or_default().to_string_lossy())
                } else {
                    format!("{} mục", p.len())
                };
                self.dialog = Some(Dialog::Confirm {
                    title: "Hoàn tác thay đổi".into(),
                    message: format!("Huỷ mọi thay đổi chưa commit của {what}? Không thể hoàn tác."),
                    label: "Huỷ thay đổi".into(),
                    cmd: Cmd::Git(GitOp::Discard(p)),
                });
            }
            GitOp::Discard(p) => {
                self.dialog = None;
                self.run_git(root.clone(), with(&["restore", "--staged", "--worktree"], &p), "Git: Hoàn tác".into(), false, cx)
            }
            GitOp::Untrack(p) => self.run_git(root.clone(), with(&["rm", "-r", "--cached", "-q"], &p), "Git: Ngừng theo dõi".into(), false, cx),
            GitOp::Diff(p) => self.run_git(root.clone(), with(&["diff", "HEAD", "--stat", "-p"], &p), "Git: Thay đổi".into(), true, cx),
            GitOp::Log(p) => {
                let mut a: Vec<String> = ["log", "--graph", "--date=short", "--format=%h %ad %an  %s%d", "-n", "200"].iter().map(|s| s.to_string()).collect();
                if let Some(p) = p {
                    a.push("--".into());
                    a.push(git::rel(&root, &p));
                }
                self.run_git(root.clone(), a, "Git: Lịch sử".into(), true, cx)
            }
            GitOp::Status => self.run_git(root.clone(), vec!["status".into()], "Git: Trạng thái".into(), true, cx),
            GitOp::AskCommit => {
                let staged = self.pane().read(cx).git.as_ref().map(|g| g.staged).unwrap_or(0);
                let label = if staged == 0 {
                    "Chưa có thay đổi nào được stage — sẽ commit TẤT CẢ file đã theo dõi có thay đổi (git commit -a).".to_string()
                } else {
                    format!("Commit {staged} thay đổi đã stage.")
                };
                self.open_prompt("Git Commit".into(), label, "Nội dung commit…", PromptKind::Commit, window, cx);
            }
            GitOp::Commit(msg) => {
                self.dialog = None;
                let staged = self.pane().read(cx).git.as_ref().map(|g| g.staged).unwrap_or(0);
                let mut a = vec!["commit".to_string()];
                if staged == 0 {
                    a.push("-a".into());
                }
                a.push("-m".into());
                a.push(msg);
                self.run_git(root.clone(), a, "Git: Commit".into(), false, cx)
            }
            GitOp::Pull => self.run_git(root.clone(), vec!["pull".into(), "--ff-only".into()], "Git: Pull".into(), false, cx),
            GitOp::Push => self.run_git(root.clone(), vec!["push".into()], "Git: Push".into(), false, cx),
            GitOp::Fetch => self.run_git(root.clone(), vec!["fetch".into(), "--all".into(), "--prune".into()], "Git: Fetch".into(), false, cx),
            GitOp::Checkout(b) => self.run_git(root.clone(), vec!["switch".into(), b.clone()], format!("Git: Chuyển sang {b}"), false, cx),
            GitOp::AskNewBranch => self.open_prompt("Tạo nhánh mới".into(), "Tên nhánh (sẽ chuyển sang nhánh này):".into(), "ten-nhanh", PromptKind::NewBranch, window, cx),
            GitOp::NewBranch(name) => {
                self.dialog = None;
                self.run_git(root.clone(), vec!["switch".into(), "-c".into(), name.clone()], format!("Git: Tạo nhánh {name}"), false, cx)
            }
            GitOp::Init(_) | GitOp::AskClone(_) | GitOp::Clone(..) => {}
        }
    }

    fn submit_prompt(&mut self, kind: PromptKind, v: String, window: &mut Window, cx: &mut Context<Self>) {
        match kind {
            PromptKind::Commit => self.run(Cmd::Git(GitOp::Commit(v)), window, cx),
            PromptKind::NewBranch => self.run(Cmd::Git(GitOp::NewBranch(v)), window, cx),
            PromptKind::Clone(dir) => self.run(Cmd::Git(GitOp::Clone(dir, v)), window, cx),
            PromptKind::NewTag(paths) => {
                self.dialog = None;
                if paths.is_empty() {
                    crate::tags::create(&v);
                    cx.notify();
                } else {
                    self.run(Cmd::ToggleTag(paths, v, true), window, cx);
                }
            }
            PromptKind::CompressTo(sources) => {
                self.dialog = None;
                let fmt = self.compress_fmt;
                let ext = format!(".{}", fmt.ext());
                let name = if v.to_lowercase().ends_with(&ext) { v } else { format!("{v}{ext}") };
                self.run(Cmd::CompressTo(fmt, sources, name), window, cx);
            }
        }
    }

    fn open_prompt(&mut self, title: String, label: String, placeholder: &str, kind: PromptKind, window: &mut Window, cx: &mut Context<Self>) {
        self.open_prompt_with(title, label, placeholder, "", kind, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn open_prompt_with(&mut self, title: String, label: String, placeholder: &str, initial: &str, kind: PromptKind, _window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| TextInput::new(cx, placeholder.to_string(), initial));
        if matches!(kind, PromptKind::Clone(_)) {
            input.update(cx, |i, cx| i.select_range(0..initial.len(), cx));
        } else if let Some(stem_end) = initial.find('.').filter(|i| *i > 0) {
            input.update(cx, |i, cx| i.select_range(0..stem_end, cx));
        }
        let k = kind.clone();
        let sub = cx.subscribe_in(&input, _window, move |this, input, ev: &InputEvent, window, cx| match ev {
            InputEvent::Confirm => {
                let v = input.read(cx).value().trim().to_string();
                if v.is_empty() {
                    return;
                }
                window.focus(&this.focus);
                this.submit_prompt(k.clone(), v, window, cx);
            }
            InputEvent::Cancel => {
                window.focus(&this.focus);
                this.close_dialog(cx);
            }
            InputEvent::Changed | InputEvent::Tab => {}
        });
        self.dialog = Some(Dialog::Prompt { title, label, input, kind, needs_focus: true, _sub: sub });
        cx.notify();
    }

    fn ensure_ticker(&mut self, cx: &mut Context<Self>) {
        if self.ticker.is_some() {
            return;
        }
        self.ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                let keep = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        let keep = !this.jobs.is_empty() || this.dialog_has_pending_size();
                        if !keep {
                            this.ticker = None;
                        }
                        keep
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
    }

    fn dialog_has_pending_size(&self) -> bool {
        match &self.dialog {
            Some(Dialog::Properties(p)) => p.size.lock().unwrap().is_none(),
            Some(Dialog::Usage(u)) => !u.data.lock().unwrap().done,
            _ => false,
        }
    }

    fn trash_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let task = cx.background_executor().spawn(async move {
            let mut ok = Vec::new();
            let mut errs = Vec::new();
            for p in &paths {
                match ops::move_to_trash(p) {
                    Ok(t) => ok.push(t),
                    Err(e) => errs.push(format!("{}: {e}", p.display())),
                }
            }
            (ok, errs)
        });
        let pane = self.pane();
        self._tasks.push(cx.spawn(async move |this, cx| {
            let (ok, errs) = task.await;
            let _ = this.update(cx, |this, cx| {
                let n = ok.len();
                if !ok.is_empty() {
                    this.push_undo(UndoOp::Trash { items: ok });
                    this.trash_empty = false;
                }
                if errs.is_empty() {
                    this.notify_msg(format!("Đã chuyển {n} mục vào Thùng rác (Ctrl+Z để hoàn tác)"), cx);
                } else {
                    pane.update(cx, |p, cx| p.show_message(errs.join("\n"), true, cx));
                }
                pane.update(cx, |p, cx| p.reload(cx));
            });
        }));
    }

    fn delete_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.first().is_some_and(|p| crate::tg::is_path(p)) {
            return self.tg_remove(paths, cx);
        }
        self.dialog = None;
        let task = cx.background_executor().spawn(async move {
            let in_trash_info = places::data_home().join("Trash/info");
            let mut errs = Vec::new();
            for p in &paths {
                if let Err(e) = ops::remove_recursive(p) {
                    errs.push(format!("{}: {e}", p.display()));
                } else if ops::is_in_trash(p) {
                    if let Some(n) = p.file_name() {
                        let _ = std::fs::remove_file(in_trash_info.join(format!("{}.trashinfo", n.to_string_lossy())));
                    }
                }
            }
            (paths.len(), errs)
        });
        let pane = self.pane();
        self._tasks.push(cx.spawn(async move |this, cx| {
            let (n, errs) = task.await;
            let _ = this.update(cx, |this, cx| {
                if errs.is_empty() {
                    this.notify_msg(format!("Đã xoá vĩnh viễn {n} mục"), cx);
                } else {
                    pane.update(cx, |p, cx| p.show_message(errs.join("\n"), true, cx));
                }
                pane.update(cx, |p, cx| p.reload(cx));
            });
        }));
    }

    /// Đang kéo file từ cửa sổ khác qua cửa sổ này (`None` = đã rời đi): tô sáng thư mục dưới chuột.
    fn external_drag_over(&mut self, pos: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        for p in self.tab().panes.clone() {
            p.update(cx, |p, cx| {
                let e = pos.and_then(|pos| p.dir_at(pos));
                p.set_ext_hover(e, cx);
            });
        }
    }

    /// Thả file kéo từ cửa sổ khác tại `pos`: vào thư mục dưới chuột, nếu không thì vào thư mục đang
    /// mở của khung dưới chuột (hoặc khung đang hoạt động).
    fn external_drop(&mut self, paths: Vec<PathBuf>, pos: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.external_drag_over(None, cx);
        let mut dest = None;
        for p in self.tab().panes.clone() {
            let p = p.read(cx);
            if let Some(e) = p.dir_at(pos) {
                dest = p.entries.get(e as usize).map(|e| e.path.clone());
                break;
            }
            if p.list_contains(pos) {
                dest = Some(p.path.clone());
                break;
            }
        }
        let dest = dest.unwrap_or_else(|| self.pane().read(cx).path.clone());
        let paths: Vec<PathBuf> = paths.into_iter().filter(|p| *p != dest && p.parent() != Some(dest.as_path())).collect();
        if !paths.is_empty() {
            self.drop_files(paths, dest, pos, window, cx);
        }
    }

    fn drop_files(&mut self, paths: Vec<PathBuf>, dest: PathBuf, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        // Thả vào / kéo từ Telegram drive: luôn là sao chép (tải lên / tải về).
        if crate::tg::is_path(&dest) || paths.iter().any(|p| crate::tg::is_path(p)) {
            return self.begin_transfer(TransferKind::Copy, paths, dest, cx);
        }
        let m = window.modifiers();
        if m.shift && m.control {
            return self.begin_transfer(TransferKind::Link, paths, dest, cx);
        } else if m.shift {
            return self.begin_transfer(TransferKind::Move, paths, dest, cx);
        } else if m.control {
            return self.begin_transfer(TransferKind::Copy, paths, dest, cx);
        }
        let items = vec![
            MenuItem::new("Di chuyển vào đây", Some("go-jump"), Cmd::Transfer(TransferKind::Move, paths.clone(), dest.clone()), cx).key("Shift"),
            MenuItem::new("Sao chép vào đây", Some("edit-copy"), Cmd::Transfer(TransferKind::Copy, paths.clone(), dest.clone()), cx).key("Ctrl"),
            MenuItem::new("Liên kết tới đây", Some("edit-link"), Cmd::Transfer(TransferKind::Link, paths, dest), cx).key("Ctrl+Shift"),
            MenuItem::sep(),
            MenuItem::new("Huỷ", Some("process-stop"), Cmd::Reload, cx).key("Esc"),
        ];
        self.open_menu(position, items, cx);
    }

    fn show_properties(&mut self, cx: &mut Context<Self>) {
        let pane = self.pane();
        let p = pane.read(cx);
        let sel = p.selected_entries();
        let th = theme(cx).icon_theme;
        let (paths, title, icon, mut rows, dir_paths): (Vec<PathBuf>, String, SharedString, Vec<(String, String)>, Vec<PathBuf>) =
            if sel.is_empty() {
                let path = p.path.clone();
                let rows = vec![
                    ("Loại".into(), "Thư mục".into()),
                    ("Vị trí".into(), fsmodel::parent_label(&path)),
                    ("Nội dung".into(), format!("{} thư mục, {} tệp", p.stats.folders, p.stats.files)),
                ];
                (vec![path.clone()], display_name(&path), icons::for_folder(th, &path, 64), rows, vec![path])
            } else if sel.len() == 1 {
                let e = sel[0];
                let mut rows = vec![
                    ("Loại".into(), e.type_text().to_string()),
                    ("Vị trí".into(), fsmodel::parent_label(&e.path)),
                ];
                if !e.is_dir {
                    rows.push(("Kích thước".into(), format!("{} ({} byte)", fsmodel::format_size(e.size), e.size)));
                }
                rows.push(("Sửa đổi".into(), fsmodel::format_full_date(e.mtime)));
                let dirs = if e.is_dir { vec![e.path.clone()] } else { vec![] };
                (vec![e.path.clone()], e.name.to_string(), e.icon(theme(cx).icon_theme, 64), rows, dirs)
            } else {
                let files_size: u64 = sel.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();
                let rows = vec![
                    ("Loại".into(), "Nhiều mục".into()),
                    ("Vị trí".into(), p.path.to_string_lossy().to_string()),
                ];
                let dirs = sel.iter().filter(|e| e.is_dir).map(|e| e.path.clone()).collect::<Vec<_>>();
                let _ = files_size;
                (
                    sel.iter().map(|e| e.path.clone()).collect(),
                    format!("{} mục", sel.len()),
                    icons::lookup(th, "document-multiple", 64).unwrap_or_default(),
                    rows,
                    dirs,
                )
            };
        if paths.len() == 1 {
            if let Some(d) = fsmodel::details(&paths[0]) {
                if let Some(t) = d.link_target {
                    rows.push(("Trỏ tới".into(), t.to_string_lossy().to_string()));
                }
                if let Some(c) = d.created {
                    rows.push(("Tạo lúc".into(), fsmodel::format_full_date(c)));
                }
                rows.push(("Truy cập".into(), fsmodel::format_full_date(d.accessed)));
                rows.push(("Chủ sở hữu".into(), format!("{} : {}", d.owner, d.group)));
                rows.push(("Quyền".into(), d.perms));
            }
            if let Some((total, free)) = places::fs_stats(&paths[0]) {
                rows.push(("Ổ đĩa".into(), format!("{} trống / {}", fsmodel::format_size(free), fsmodel::format_size(total))));
            }
        }
        let perm = (cfg!(unix) && !ops::is_in_trash(&paths[0])).then(|| {
            let modes: Vec<u32> = paths
                .iter()
                .filter_map(|p| std::fs::metadata(p).ok())
                .map(|m| crate::sys::mode(&m) & 0o777)
                .collect();
            let first = modes.first().copied().unwrap_or(0o644);
            PermEdit {
                mode: first,
                orig: first,
                mixed: modes.iter().any(|m| *m != first),
                has_dir: paths.iter().any(|p| p.is_dir()),
                recursive: false,
                busy: false,
            }
        });
        let size = Arc::new(Mutex::new(None));
        let cancel = Arc::new(AtomicBool::new(false));
        let needs_size = !dir_paths.is_empty();
        let task = needs_size.then(|| {
            let (size, cancel) = (size.clone(), cancel.clone());
            let all_paths = paths.clone();
            let bg = cx.background_executor().spawn(async move {
                let (mut b, mut f, mut d) = (0u64, 0u64, 0u64);
                for p in &all_paths {
                    let md = std::fs::symlink_metadata(p);
                    if md.as_ref().is_ok_and(|m| m.is_dir()) {
                        let (bb, ff, dd) = fsmodel::dir_size(p, &cancel);
                        b += bb;
                        f += ff;
                        d += dd + 1;
                    } else if let Ok(m) = md {
                        b += m.len();
                        f += 1;
                    }
                }
                *size.lock().unwrap() =
                    Some(format!("{} ({} tệp, {} thư mục)", fsmodel::format_size(b), f, d));
            });
            cx.spawn(async move |this, cx| {
                bg.await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
        if !needs_size {
            *size.lock().unwrap() = Some(String::new());
        }
        self.dialog = Some(Dialog::Properties(PropsState { perm, paths, title, icon, rows, size, cancel, _task: task }));
        self.ensure_ticker(cx);
    }

    /// Áp quyền đang chọn trong hộp Thuộc tính; mục không thuộc về mình thì hỏi quyền quản trị.
    fn apply_permissions(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Properties(PropsState { perm: Some(pe), paths, .. })) = &mut self.dialog else { return };
        if pe.busy {
            return;
        }
        pe.busy = true;
        let (paths, mode, recursive) = (paths.clone(), pe.mode, pe.recursive);
        let shown = paths.clone();
        let task = cx.background_executor().spawn(async move {
            let mut out = crate::perms::apply(&paths, mode, recursive);
            if !out.denied.is_empty() {
                match crate::perms::apply_as_root(&out.denied, mode, recursive) {
                    Ok(()) => out.changed += out.denied.len() as u64,
                    Err(e) => out.errors.push(format!("Không đủ quyền để đổi {} mục: {e}", out.denied.len())),
                }
            }
            out
        });
        self._tasks.push(cx.spawn(async move |this, cx| {
            let out = task.await;
            let _ = this.update(cx, |this, cx| {
                // Hộp Thuộc tính còn mở cho đúng các mục này → đọc lại quyền thật từ đĩa tại chỗ
                // (không dựng lại theo lựa chọn hiện tại, vốn có thể đã đổi trong lúc chờ).
                if let Some(Dialog::Properties(ps)) = &mut this.dialog {
                    if ps.paths == shown {
                        let modes: Vec<u32> =
                            shown.iter().filter_map(|p| std::fs::metadata(p).ok()).map(|m| crate::sys::mode(&m) & 0o777).collect();
                        if let Some(pe) = &mut ps.perm {
                            let first = modes.first().copied().unwrap_or(pe.mode);
                            pe.mode = first;
                            pe.orig = first;
                            pe.mixed = modes.iter().any(|m| *m != first);
                            pe.busy = false;
                        }
                        if shown.len() == 1 {
                            if let (Some(d), Some(row)) = (fsmodel::details(&shown[0]), ps.rows.iter_mut().find(|r| r.0 == "Quyền")) {
                                row.1 = d.perms;
                            }
                        }
                    }
                }
                if out.errors.is_empty() {
                    this.notify_msg(format!("Đã đổi quyền {} mục", out.changed), cx);
                } else {
                    this.pane().update(cx, |p, cx| p.show_message(out.errors.join("\n"), true, cx));
                }
                this.for_all_panes(cx, |p, cx| p.reload(cx));
                cx.notify();
            });
        }));
    }

    /// Hỏi GitHub có bản mới không. `manual` = người dùng bấm (luôn báo kết quả); tự động thì chỉ
    /// hiện nút ở thanh trạng thái khi có bản mới và im lặng nếu lỗi mạng.
    fn check_update(&mut self, manual: bool, cx: &mut Context<Self>) {
        use crate::update::{self, Status};
        if manual {
            self.notify_msg("Đang kiểm tra bản mới…", cx);
        }
        let task = cx.background_executor().spawn(async { update::check() });
        self._tasks.push(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if result.is_ok() {
                    // Chỉ ghi mốc khi hỏi được GitHub; lỗi mạng thì lần mở sau thử lại.
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
                    let s = cx.global_mut::<Settings>();
                    s.last_update_check = now;
                    s.save();
                }
                // Không đè lên hộp thoại người dùng đang mở dở.
                let free = this.dialog.is_none();
                match result {
                    Ok(Some(v)) => {
                        if !matches!(update::status(), Status::Installing(_) | Status::Installed(_)) {
                            update::set_status(Status::Available(v.clone()));
                        }
                        if manual && free {
                            let method = update::method();
                            this.dialog = Some(Dialog::Confirm {
                                title: "Cập nhật KDE Files".into(),
                                message: format!("Đã có bản {v} (bạn đang dùng {}).\n\n{}", update::current_version(), method.describe()),
                                label: if method == update::Method::Manual { "Mở trang tải về".into() } else { "Tải và cài đặt".into() },
                                cmd: Cmd::InstallUpdate(v),
                            });
                        } else {
                            this.notify_msg(format!("Đã có KDE Files {v} — bấm \"Cập nhật\" ở thanh trạng thái"), cx);
                        }
                    }
                    Ok(None) if manual && free => {
                        this.dialog = Some(Dialog::Text {
                            title: "Cập nhật KDE Files".into(),
                            body: format!("Bạn đang dùng bản mới nhất ({}).", update::current_version()),
                        })
                    }
                    Ok(None) if manual => this.notify_msg(format!("Bạn đang dùng bản mới nhất ({})", update::current_version()), cx),
                    Err(e) if manual && free => this.dialog = Some(Dialog::Text { title: "Không kiểm tra được bản mới".into(), body: e }),
                    Err(e) if manual => this.notify_msg(format!("Không kiểm tra được bản mới: {e}"), cx),
                    _ => {}
                }
                cx.notify();
            });
        }));
    }

    /// Tải và cài bản `version` ở nền (hiện tiến độ ở thanh trạng thái), xong thì mời khởi động lại.
    fn install_update(&mut self, version: String, cx: &mut Context<Self>) {
        use crate::update::{self, Method, Status};
        let method = update::method();
        if method == Method::Manual {
            if let Err(e) = ops::open_default(Path::new(&update::releases_page())) {
                self.pane().update(cx, |p, cx| p.show_message(e, true, cx));
            }
            return;
        }
        if matches!(update::status(), Status::Installing(_)) {
            return;
        }
        update::set_status(Status::Installing(version.clone()));
        let id = self.next_job;
        self.next_job += 1;
        let progress = Arc::new(Progress::default());
        let cancel = Arc::new(AtomicBool::new(false));
        self.jobs.push(Job { id, label: format!("Đang tải KDE Files {version}"), progress: progress.clone(), cancel: cancel.clone() });
        self.ensure_ticker(cx);
        let task = cx.background_executor().spawn({
            let version = version.clone();
            async move { update::install(&version, &method, &cancel, &progress) }
        });
        self._tasks.push(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.jobs.retain(|j| j.id != id);
                match result {
                    Ok(()) => {
                        update::set_status(Status::Installed(version.clone()));
                        if this.dialog.is_none() {
                            this.dialog = Some(Dialog::Confirm {
                                title: "Đã cài bản mới".into(),
                                message: format!("KDE Files {version} đã được cài. Khởi động lại để dùng bản mới? Các cửa sổ đang mở sẽ đóng."),
                                label: "Khởi động lại".into(),
                                cmd: Cmd::RestartApp,
                            });
                        } else {
                            // Đang có hộp thoại khác: không đè lên, nút ở thanh trạng thái vẫn chờ sẵn.
                            this.notify_msg(format!("Đã cài KDE Files {version} — bấm \"Khởi động lại\" ở thanh trạng thái"), cx);
                        }
                    }
                    Err(e) => {
                        update::set_status(Status::Available(version.clone()));
                        if e == crate::copier::CANCELLED {
                            this.notify_msg("Đã huỷ cập nhật", cx);
                        } else if this.dialog.is_none() {
                            this.dialog = Some(Dialog::Text { title: "Cập nhật thất bại".into(), body: e });
                        } else {
                            this.pane().update(cx, |p, cx| p.show_message(format!("Cập nhật thất bại: {e}"), true, cx));
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn close_dialog(&mut self, cx: &mut Context<Self>) {
        match &self.dialog {
            Some(Dialog::Properties(p)) => p.cancel.store(true, Ordering::Relaxed),
            Some(Dialog::Usage(u)) => u.cancel.store(true, Ordering::Relaxed),
            _ => {}
        }
        self.dialog = None;
        cx.notify();
    }

    // ───────────────────────── Menu ngữ cảnh ─────────────────────────

    fn item_menu(&self, cx: &App) -> Vec<MenuItem> {
        let pane = self.pane();
        let p = pane.read(cx);
        if crate::tg::is_path(&p.path) {
            return self.tg_item_menu(cx);
        }
        let sel = p.selected_entries();
        let in_trash = ops::is_in_trash(&p.path);
        let n = sel.len();
        let single_dir = (n == 1 && sel[0].is_dir).then(|| sel[0].path.clone());
        let mut v = Vec::new();
        if in_trash {
            v.push(MenuItem::new("Khôi phục", Some("edit-undo"), Cmd::Restore, cx));
            v.push(MenuItem::new("Xoá vĩnh viễn", Some("edit-delete"), Cmd::Delete, cx).key("Shift+Del"));
            v.push(MenuItem::sep());
            v.push(MenuItem::new("Thuộc tính", Some("document-properties"), Cmd::Properties, cx).key("Alt+Enter"));
            return v;
        }
        if let Some(dir) = &single_dir {
            v.push(MenuItem::new("Mở trong thẻ mới", Some("tab-new"), Cmd::OpenInNewTab(dir.clone()), cx));
            v.push(MenuItem::new("Mở Terminal tại đây", Some("utilities-terminal"), Cmd::OpenTerminal(Some(dir.clone())), cx));
            v.push(MenuItem::sep());
        } else if n >= 1 && sel.iter().all(|e| !e.is_dir) {
            let first = sel[0];
            let apps = ops::apps_for_mime(first.mime.name, first.mime.parent);
            let th = theme(cx).icon_theme;
            let kind = if n == 1 { ops::exec_kind(&first.path) } else { None };
            let runnable = matches!(kind, Some(ops::ExecKind::Native | ops::ExecKind::Script)) && ops::can_execute(&first.path);
            if runnable {
                let path = first.path.clone();
                v.push(MenuItem::new("Chạy", Some("system-run"), Cmd::Run(path.clone(), ops::RunVia::Direct), cx));
                v.push(MenuItem::new("Chạy trong Terminal", Some("utilities-terminal"), Cmd::Run(path, ops::RunVia::Terminal), cx));
            } else if kind == Some(ops::ExecKind::Windows) && ops::has_wine() {
                v.push(MenuItem::new("Chạy bằng Wine", Some("system-run"), Cmd::Run(first.path.clone(), ops::RunVia::Wine), cx));
            }
            if runnable && apps.is_empty() {
                // Đã có "Chạy", không cần thêm "Mở".
            } else if let Some(def) = apps.first() {
                let icon = icons::lookup(th, &def.icon, 16).unwrap_or_default();
                v.push(MenuItem::new(format!("Mở bằng {}", def.name), None, Cmd::OpenWith(def.clone()), cx).icon_path(icon));
            } else {
                v.push(MenuItem::new("Mở", Some("document-open"), Cmd::Open, cx));
            }
            if apps.len() > 1 {
                let others = apps
                    .iter()
                    .skip(1)
                    .take(12)
                    .map(|a| {
                        let icon = icons::lookup(th, &a.icon, 16).unwrap_or_default();
                        MenuItem::new(a.name.clone(), None, Cmd::OpenWith(a.clone()), cx).icon_path(icon)
                    })
                    .collect();
                v.push(MenuItem::sub("Mở bằng", Some("document-open"), others, cx));
                // Menu chỉ có một cấp con nên đặt mục này ngang hàng với "Mở bằng".
                let mime = first.mime.name.to_string();
                let defaults: Vec<MenuItem> = apps
                    .iter()
                    .take(13)
                    .enumerate()
                    .map(|(i, a)| {
                        let icon = icons::lookup(th, &a.icon, 16).unwrap_or_default();
                        let item = MenuItem::new(a.name.clone(), None, Cmd::SetDefaultApp(mime.clone(), a.clone()), cx);
                        if i == 0 { item.checked(true) } else { item.icon_path(icon) }
                    })
                    .collect();
                v.push(MenuItem::sub("Ứng dụng mặc định cho loại này", Some("starred"), defaults, cx));
            }
            v.push(MenuItem::sep());
        }
        v.push(MenuItem::new("Cắt", Some("edit-cut"), Cmd::Cut, cx).key("Ctrl+X"));
        v.push(MenuItem::new("Sao chép", Some("edit-copy"), Cmd::Copy, cx).key("Ctrl+C"));
        v.push(MenuItem::new("Sao chép đường dẫn", Some("edit-copy-path"), Cmd::CopyPath, cx).key("Ctrl+Alt+C"));
        if let Some(dir) = &single_dir {
            v.push(MenuItem::new("Dán vào thư mục", Some("edit-paste"), Cmd::PasteInto(dir.clone()), cx));
        }
        v.push(MenuItem::new("Nhân bản tại đây", Some("edit-duplicate"), Cmd::Duplicate, cx).key("Ctrl+D"));
        v.push(MenuItem::new(if n > 1 { format!("Đổi tên {n} mục…") } else { "Đổi tên…".to_string() }, Some("edit-rename"), Cmd::Rename, cx).key("F2"));
        if n == 1 {
            v.push(MenuItem::new("Xem nhanh", Some("view-preview"), Cmd::QuickLook, cx).key("Phím cách"));
        }
        if let Some(dir) = &single_dir {
            v.push(MenuItem::new("Phân tích dung lượng", Some("disk-usage"), Cmd::DiskUsage(dir.clone()), cx));
        }
        if let Some(dir) = &single_dir {
            v.push(MenuItem::new("Thêm vào Địa điểm", Some("bookmark-new"), Cmd::AddToPlaces(dir.clone()), cx));
        }
        v.push(MenuItem::sep());
        v.push(MenuItem::new("Chuyển vào Thùng rác", Some("user-trash"), Cmd::Trash, cx).key("Del"));
        v.push(MenuItem::new("Xoá", Some("edit-delete"), Cmd::Delete, cx).key("Shift+Del"));
        if self.other_pane().is_some() {
            v.push(MenuItem::sep());
            v.push(MenuItem::new("Sao chép sang khung bên kia", Some("edit-copy"), Cmd::CopyToOther, cx).key("Shift+F5"));
            v.push(MenuItem::new("Di chuyển sang khung bên kia", Some("go-jump"), Cmd::MoveToOther, cx).key("Shift+F6"));
        }
        // Nén / giải nén (như Ark).
        v.push(MenuItem::sep());
        let paths: Vec<PathBuf> = sel.iter().map(|e| e.path.clone()).collect();
        if n == 1 && !sel[0].is_dir && archive::is_archive(sel[0].mime.name) {
            let e = sel[0];
            let stem = ops::split_ext(&e.name).0.trim_end_matches(".tar").to_string();
            v.push(MenuItem::sub(
                "Giải nén",
                Some("archive-extract"),
                vec![
                    MenuItem::new("Giải nén tại đây", Some("archive-extract"), Cmd::Extract(e.path.clone(), e.mime.name.to_string(), true, false), cx),
                    MenuItem::new(format!("Giải nén vào \"{stem}/\""), Some("folder-new"), Cmd::Extract(e.path.clone(), e.mime.name.to_string(), false, false), cx),
                ],
                cx,
            ));
        }
        // Gán thẻ (xattr user.xdg.tags — tương thích Dolphin).
        // Thẻ chung của mọi mục đang chọn (đọc xattr lúc mở menu; dừng sớm khi giao đã rỗng).
        let common_tags: Vec<String> = {
            let mut it = sel.iter();
            let mut common = it.next().map(|e| e.tags()).unwrap_or_default();
            for e in it {
                if common.is_empty() {
                    break;
                }
                let t = e.tags();
                common.retain(|x| t.contains(x));
            }
            common
        };
        let mut tag_items: Vec<MenuItem> = crate::tags::all()
            .into_iter()
            .map(|t| {
                let all_have = common_tags.contains(&t);
                MenuItem::new(t.clone(), None, Cmd::ToggleTag(paths.clone(), t, !all_have), cx).checked(all_have)
            })
            .collect();
        if !tag_items.is_empty() {
            tag_items.push(MenuItem::sep());
        }
        tag_items.push(MenuItem::new("Tạo mới…", Some("tag-new"), Cmd::AskNewTag(paths.clone()), cx));
        v.push(MenuItem::sub("Gán thẻ", Some("tag"), tag_items, cx));
        // Nén — cấu trúc giống Ark: "Tại đây (dạng …)" + "Nén thành…".
        let mut compress: Vec<MenuItem> = archive::Format::available()
            .into_iter()
            .map(|f| MenuItem::new(format!("Tại đây (dạng {})", f.ext().to_uppercase()), Some("archive-insert"), Cmd::Compress(f, paths.clone()), cx))
            .collect();
        compress.push(MenuItem::sep());
        compress.push(MenuItem::new("Nén thành…", Some("archive-insert"), Cmd::AskCompressTo(paths.clone()), cx));
        v.push(MenuItem::sub("Nén", Some("archive-insert"), compress, cx));
        // Chia sẻ.
        let any_dir = sel.iter().any(|e| e.is_dir);
        let th_icons = theme(cx).icon_theme;
        let mut share_items: Vec<MenuItem> = crate::share::targets()
            .into_iter()
            .map(|t| {
                let icon = icons::lookup_any(th_icons, t.icons(), 16).unwrap_or_default();
                MenuItem::new(t.label(), None, Cmd::Share(t, paths.clone()), cx).icon_path(icon).enabled(!any_dir)
            })
            .collect();
        if share_items.is_empty() {
            share_items.push(MenuItem::new("Không tìm thấy dịch vụ chia sẻ", None, Cmd::Reload, cx).enabled(false));
        }
        share_items.push(MenuItem::sep());
        share_items.push(MenuItem::new("Sao chép đường dẫn", Some("edit-copy-path"), Cmd::CopyPath, cx).key("Ctrl+Alt+C"));
        v.push(MenuItem::sub("Chia sẻ", Some("document-share"), share_items, cx));
        // Git (chỉ khi thư mục đang xem nằm trong kho git).
        if let Some(g) = p.git.clone() {
            let statuses: Vec<GitStatus> = sel.iter().map(|e| g.by_name.get(e.name.as_ref()).copied().unwrap_or(GitStatus::Untracked)).collect();
            let any = |f: &dyn Fn(GitStatus) -> bool| statuses.iter().any(|s| f(*s));
            let changed = any(&|s| matches!(s, GitStatus::Modified | GitStatus::Untracked | GitStatus::Conflict));
            let staged = any(&|s| matches!(s, GitStatus::Staged | GitStatus::Added | GitStatus::Removed));
            let tracked = any(&|s| s != GitStatus::Untracked);
            let dirty = any(&|s| !matches!(s, GitStatus::Normal | GitStatus::Untracked));
            let mut gm = vec![
                MenuItem::new("Thêm vào stage (git add)", Some("list-add"), Cmd::Git(GitOp::Add(paths.clone())), cx).enabled(changed),
                MenuItem::new("Bỏ khỏi stage", Some("list-remove"), Cmd::Git(GitOp::Unstage(paths.clone())), cx).enabled(staged),
                MenuItem::new("Hoàn tác thay đổi…", Some("edit-undo"), Cmd::Git(GitOp::AskDiscard(paths.clone())), cx).enabled(dirty && tracked),
                MenuItem::new("Ngừng theo dõi (git rm --cached)", Some("edit-delete-remove"), Cmd::Git(GitOp::Untrack(paths.clone())), cx).enabled(tracked),
                MenuItem::sep(),
                MenuItem::new("Xem thay đổi (diff)", Some("vcs-diff"), Cmd::Git(GitOp::Diff(paths.clone())), cx).enabled(dirty),
            ];
            if n == 1 {
                gm.push(MenuItem::new("Lịch sử của mục này", Some("vcs-commit"), Cmd::Git(GitOp::Log(Some(paths[0].clone()))), cx).enabled(tracked));
            }
            gm.push(MenuItem::sep());
            gm.push(MenuItem::new("Commit…", Some("vcs-commit"), Cmd::Git(GitOp::AskCommit), cx).enabled(g.changed > 0));
            v.push(MenuItem::sub(format!("Git ({})", statuses.first().map(|s| s.label()).unwrap_or("")), Some("vcs-branch"), gm, cx));
        }
        v.push(MenuItem::sep());
        v.push(MenuItem::new("Thuộc tính", Some("document-properties"), Cmd::Properties, cx).key("Alt+Enter"));
        v
    }

    /// Menu Git cho cả kho (menu nền, menu ☰).
    fn repo_git_menu(&self, cx: &App) -> Option<MenuItem> {
        let p = self.pane();
        let p = p.read(cx);
        if let Some(g) = p.git.clone() {
            let mut branches: Vec<MenuItem> = git::branches(&g.root)
                .into_iter()
                .map(|(b, cur)| MenuItem::new(b.clone(), None, Cmd::Git(GitOp::Checkout(b)), cx).checked(cur).enabled(!cur))
                .collect();
            branches.push(MenuItem::sep());
            branches.push(MenuItem::new("Tạo nhánh mới…", Some("vcs-branch"), Cmd::Git(GitOp::AskNewBranch), cx));
            let items = vec![
                MenuItem::new(format!("Commit… ({} thay đổi)", g.changed), Some("vcs-commit"), Cmd::Git(GitOp::AskCommit), cx).enabled(g.changed > 0),
                MenuItem::new(if g.ahead > 0 { format!("Push (↑{})", g.ahead) } else { "Push".into() }, Some("vcs-push"), Cmd::Git(GitOp::Push), cx),
                MenuItem::new(if g.behind > 0 { format!("Pull (↓{})", g.behind) } else { "Pull".into() }, Some("vcs-pull"), Cmd::Git(GitOp::Pull), cx),
                MenuItem::new("Fetch", Some("download"), Cmd::Git(GitOp::Fetch), cx),
                MenuItem::sep(),
                MenuItem::sub(format!("Nhánh: {}", g.branch), Some("vcs-branch"), branches, cx),
                MenuItem::new("Trạng thái", Some("vcs-status"), Cmd::Git(GitOp::Status), cx),
                MenuItem::new("Lịch sử", Some("vcs-commit"), Cmd::Git(GitOp::Log(None)), cx),
                MenuItem::new("Xem thay đổi (diff)", Some("vcs-diff"), Cmd::Git(GitOp::Diff(vec![p.path.clone()])), cx).enabled(g.changed > 0),
            ];
            Some(MenuItem::sub("Git", Some("vcs-branch"), items, cx))
        } else if git::available() && !ops::is_in_trash(&p.path) {
            Some(MenuItem::new("Khởi tạo kho Git tại đây", Some("vcs-branch"), Cmd::Git(GitOp::Init(p.path.clone())), cx))
        } else {
            None
        }
    }

    fn sort_menu(&self, cx: &App) -> Vec<MenuItem> {
        let p = self.pane();
        let p = p.read(cx);
        let mut v: Vec<MenuItem> = [SortKey::Name, SortKey::Size, SortKey::Modified, SortKey::Type]
            .into_iter()
            .map(|k| MenuItem::new(k.label(), None, Cmd::SortBy(k), cx).checked(p.sort_key == k))
            .collect();
        v.push(MenuItem::sep());
        v.push(MenuItem::new("Tăng dần", Some("view-sort-ascending"), Cmd::SortDesc(false), cx).checked(!p.sort_desc));
        v.push(MenuItem::new("Giảm dần", Some("view-sort-descending"), Cmd::SortDesc(true), cx).checked(p.sort_desc));
        v.push(MenuItem::sep());
        v.push(MenuItem::new("Thư mục lên trước", None, Cmd::FoldersFirst, cx).checked(p.folders_first));
        v
    }

    fn view_menu(&self, cx: &App) -> Vec<MenuItem> {
        let mode = self.pane().read(cx).view_mode;
        [ViewMode::Icons, ViewMode::Compact, ViewMode::Details]
            .into_iter()
            .enumerate()
            .map(|(i, m)| {
                let key = ["Ctrl+1", "Ctrl+2", "Ctrl+3"][i];
                MenuItem::new(m.label(), Some(m.icon()), Cmd::View(m), cx).checked(mode == m).key(key)
            })
            .collect()
    }

    fn background_menu(&self, cx: &App) -> Vec<MenuItem> {
        let pane = self.pane();
        let p = pane.read(cx);
        let path = p.path.clone();
        if crate::tg::is_path(&path) {
            return self.tg_background_menu(cx);
        }
        if p.tag_view.is_some() {
            return vec![
                MenuItem::sub("Sắp xếp theo", Some("view-sort"), self.sort_menu(cx), cx),
                MenuItem::sub("Chế độ xem", Some("view-list-icons"), self.view_menu(cx), cx),
            ];
        }
        if ops::is_in_trash(&path) {
            return vec![
                MenuItem::new("Dọn sạch Thùng rác", Some("edit-delete"), Cmd::ConfirmEmptyTrash, cx).enabled(!self.trash_empty),
                MenuItem::sep(),
                MenuItem::sub("Sắp xếp theo", Some("view-sort"), self.sort_menu(cx), cx),
                MenuItem::sub("Chế độ xem", Some("view-list-icons"), self.view_menu(cx), cx),
            ];
        }
        let create = vec![
            MenuItem::new("Thư mục…", Some("folder-new"), Cmd::NewFolder, cx).key("F10"),
            MenuItem::new("Tệp văn bản…", Some("text-plain"), Cmd::NewFile, cx),
        ];
        vec![
            MenuItem::sub("Tạo mới", Some("document-new"), create, cx),
            MenuItem::new("Dán", Some("edit-paste"), Cmd::Paste, cx).key("Ctrl+V"),
            MenuItem::new("Thêm vào Địa điểm", Some("bookmark-new"), Cmd::AddToPlaces(path.clone()), cx),
            MenuItem::sep(),
            MenuItem::sub("Sắp xếp theo", Some("view-sort"), self.sort_menu(cx), cx),
            MenuItem::sub("Chế độ xem", Some("view-list-icons"), self.view_menu(cx), cx),
            MenuItem::new("Hiện file ẩn", Some("view-hidden"), Cmd::ToggleHidden, cx).checked(p.show_hidden).key("Ctrl+H"),
            MenuItem::sep(),
            MenuItem::new("Mở Terminal tại đây", Some("utilities-terminal"), Cmd::OpenTerminal(Some(path)), cx).key("Shift+F4"),
        ]
        .into_iter()
        .chain([MenuItem::new("Phân tích dung lượng", Some("disk-usage"), Cmd::DiskUsage(p.path.clone()), cx)])
        .chain(gvfs_mount_of(&p.path).map(|m| MenuItem::new("Ngắt kết nối máy chủ này", Some("media-eject"), Cmd::Disconnect(m), cx)))
        .chain(self.repo_git_menu(cx))
        .chain(git::available().then(|| MenuItem::new("Clone kho Git về đây…", Some("download"), Cmd::Git(GitOp::AskClone(p.path.clone())), cx)))
        .chain([MenuItem::sep(), MenuItem::new("Thuộc tính", Some("document-properties"), Cmd::Properties, cx).key("Alt+Enter")])
        .collect()
    }

    fn hamburger_menu(&self, cx: &App) -> Vec<MenuItem> {
        let p = self.pane();
        let p = p.read(cx);
        let s = cx.global::<Settings>();
        let undo_label = self.undo.last().map(|u| u.label()).unwrap_or("Hoàn tác");
        let create = vec![
            MenuItem::new("Thư mục…", Some("folder-new"), Cmd::NewFolder, cx).key("F10"),
            MenuItem::new("Tệp văn bản…", Some("text-plain"), Cmd::NewFile, cx),
        ];
        let mut v = vec![
            MenuItem::sub("Tạo mới", Some("document-new"), create, cx),
            MenuItem::new("Thẻ mới", Some("tab-new"), Cmd::NewTab, cx).key("Ctrl+T"),
            MenuItem::new(undo_label, Some("edit-undo"), Cmd::Undo, cx).key("Ctrl+Z").enabled(!self.undo.is_empty()),
            MenuItem::new(self.redo.last().map(|r| r.label()).unwrap_or("Làm lại"), Some("edit-redo"), Cmd::Redo, cx).key("Ctrl+Shift+Z").enabled(!self.redo.is_empty()),
            MenuItem::sep(),
            MenuItem::new("Chọn tất cả", Some("edit-select-all"), Cmd::SelectAll, cx).key("Ctrl+A"),
            MenuItem::new("Đảo lựa chọn", Some("edit-select-invert"), Cmd::InvertSelection, cx).key("Ctrl+Shift+A"),
            MenuItem::sep(),
            MenuItem::sub("Chế độ xem", Some("view-list-icons"), self.view_menu(cx), cx),
            MenuItem::sub("Sắp xếp theo", Some("view-sort"), self.sort_menu(cx), cx),
            MenuItem::new("Phóng to", Some("zoom-in"), Cmd::ZoomIn, cx).key("Ctrl++"),
            MenuItem::new("Thu nhỏ", Some("zoom-out"), Cmd::ZoomOut, cx).key("Ctrl+-"),
            MenuItem::new("Hiện file ẩn", Some("view-hidden"), Cmd::ToggleHidden, cx).checked(p.show_hidden).key("Ctrl+H"),
            MenuItem::new("Hiện ảnh xem trước", Some("view-preview"), Cmd::TogglePreview, cx).checked(p.show_preview).key("F12"),
            MenuItem::sep(),
            MenuItem::new("Bảng Địa điểm", Some("compass"), Cmd::TogglePlaces, cx).checked(s.show_places).key("F9"),
            MenuItem::new("Bảng Thông tin", Some("documentinfo"), Cmd::ToggleInfo, cx).checked(s.show_info).key("F11"),
            MenuItem::new("Thanh lọc", Some("view-filter"), Cmd::Filter, cx).checked(p.filter.is_some()).key("Ctrl+I"),
            MenuItem::new("Chia đôi khung xem", Some("view-split-left-right"), Cmd::ToggleSplit, cx).checked(self.tab().panes.len() > 1).key("F3"),
            MenuItem::new("Giao diện tối", Some("color-management"), Cmd::ToggleTheme, cx).checked(theme(cx).mode == ThemeMode::Dark),
        ];
        if cfg!(target_os = "linux") {
            v.push(if crate::defaults::is_default() {
                MenuItem::new("Bỏ làm trình quản lý file mặc định", Some("edit-undo"), Cmd::SetDefault(false), cx)
            } else {
                MenuItem::new("Đặt làm trình quản lý file mặc định", Some("starred"), Cmd::SetDefault(true), cx)
            });
        }
        if crate::single::supported() {
            v.push(
                MenuItem::new("Chạy nền khi đóng cửa sổ", Some("system-run"), Cmd::ToggleKeepRunning, cx)
                    .checked(cx.global::<Settings>().keep_running),
            );
        }
        // Gom vào một menu con để menu ☰ không dài quá chiều cao cửa sổ.
        let mut tools = Vec::new();
        if cfg!(target_os = "linux") {
            tools.push(MenuItem::new("Kết nối máy chủ…", Some("network-server"), Cmd::AskConnect, cx));
        }
        tools.push(MenuItem::new("Phân tích dung lượng", Some("disk-usage"), Cmd::DiskUsage(p.path.clone()), cx));
        tools.push(MenuItem::new("Mở Terminal", Some("utilities-terminal"), Cmd::OpenTerminal(None), cx).key("Shift+F4"));
        tools.push(MenuItem::sep());
        tools.push(match crate::update::status() {
            crate::update::Status::Available(v) => MenuItem::new(format!("Cập nhật lên bản {v}…"), Some("download"), Cmd::AskUpdate(v), cx),
            crate::update::Status::Installed(v) => MenuItem::new(format!("Khởi động lại để dùng bản {v}"), Some("edit-redo"), Cmd::RestartApp, cx),
            crate::update::Status::Installing(_) => MenuItem::new("Đang cập nhật…", Some("download"), Cmd::CheckUpdate, cx).enabled(false),
            crate::update::Status::Idle => MenuItem::new("Kiểm tra cập nhật", Some("download"), Cmd::CheckUpdate, cx),
        });
        tools.push(MenuItem::new("Tự kiểm tra bản mới", None, Cmd::ToggleUpdateCheck, cx).checked(s.check_updates));
        v.extend([
            MenuItem::sep(),
            MenuItem::sub("Công cụ", Some("utilities-terminal"), tools, cx),
            MenuItem::new("Giới thiệu", Some("help-about"), Cmd::About, cx),
            MenuItem::new("Thoát", Some("application-exit"), Cmd::Quit, cx).key("Ctrl+Q"),
        ]);
        v
    }

    fn subdir_menu(&self, dir: &Path, cx: &App) -> Vec<MenuItem> {
        let show_hidden = self.pane().read(cx).show_hidden;
        let th = theme(cx).icon_theme;
        let mut dirs: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| e.path().is_dir())
                    .map(|e| (server_label(&e.path()).unwrap_or_else(|| e.file_name().to_string_lossy().to_string()), e.path()))
                    .filter(|(n, _)| show_hidden || !n.starts_with('.'))
                    .collect()
            })
            .unwrap_or_default();
        dirs.sort_by(|a, b| fsmodel::natural_cmp(&a.0.to_lowercase(), &b.0.to_lowercase()));
        let total = dirs.len();
        let mut v: Vec<MenuItem> = dirs
            .into_iter()
            .take(40)
            .map(|(n, p)| {
                let icon = icons::for_folder(th, &p, 16);
                MenuItem::new(n, None, Cmd::Navigate(p), cx).icon_path(icon)
            })
            .collect();
        if total > 40 {
            v.push(MenuItem::new(format!("… và {} thư mục khác", total - 40), None, Cmd::Navigate(dir.to_path_buf()), cx));
        }
        if v.is_empty() {
            v.push(MenuItem::new("(Không có thư mục con)", None, Cmd::Reload, cx).enabled(false));
        }
        v
    }

    fn place_menu(&self, place: &Place, cx: &App) -> Vec<MenuItem> {
        if place.path == crate::tg::root() {
            return self.tg_place_menu(cx);
        }
        if let (true, Some(dev)) = (place.unmounted, &place.device) {
            return vec![MenuItem::new("Gắn và mở", Some("drive-harddisk"), Cmd::Mount(dev.clone()), cx)];
        }
        let mut v = vec![
            MenuItem::new("Mở trong thẻ mới", Some("tab-new"), Cmd::OpenInNewTab(place.path.clone()), cx),
            MenuItem::new("Mở Terminal tại đây", Some("utilities-terminal"), Cmd::OpenTerminal(Some(place.path.clone())), cx),
        ];
        if place.section == PlaceSection::Remote && cfg!(target_os = "linux") {
            v.push(MenuItem::sep());
            v.push(MenuItem::new("Kết nối máy chủ…", Some("network-server"), Cmd::AskConnect, cx));
        }
        if place.path == places::trash_files_dir() {
            v.push(MenuItem::sep());
            v.push(MenuItem::new("Dọn sạch Thùng rác", Some("edit-delete"), Cmd::ConfirmEmptyTrash, cx).enabled(!self.trash_empty));
        }
        if let (true, Some(dev)) = (place.removable, &place.device) {
            v.push(MenuItem::sep());
            v.push(MenuItem::new("Tháo an toàn", Some("media-eject"), Cmd::Unmount(dev.clone(), place.path.clone()), cx));
        }
        if cx.global::<Settings>().bookmarks.iter().any(|(_, p)| *p == place.path) {
            v.push(MenuItem::sep());
            v.push(MenuItem::new("Xoá khỏi Địa điểm", Some("edit-delete-remove"), Cmd::RemovePlace(place.path.clone()), cx));
        }
        v
    }

    // ───────────────────────── Dựng giao diện ─────────────────────────

    fn render_toolbar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let th = theme(cx).clone();
        let pane = self.pane();
        let (can_back, can_fwd, mode, searching) = {
            let p = pane.read(cx);
            (p.can_go_back() || p.search.is_some(), p.can_go_forward(), p.view_mode, p.search.is_some())
        };
        let split = self.tab().panes.len() > 1;
        let location = if split {
            div().flex_1().into_any_element()
        } else {
            pane.update(cx, |p, cx| p.render_location_bar(window, cx))
        };
        let view_btn = |m: ViewMode, cx: &mut Context<Self>| {
            ui::tool_button(SharedString::from(format!("view-{}", m.as_str())), m.icon(), None, mode == m, true, cx)
                .on_click(cx.listener(move |this, _, w, cx| this.run(Cmd::View(m), w, cx)))
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .h(px(42.))
            .px(px(6.))
            .bg(th.header_bg)
            .border_b_1()
            .border_color(th.border)
            .child(
                ui::tool_button("back", "go-previous", Some("Lùi"), false, can_back, cx)
                    .on_click(cx.listener(|this, _, w, cx| this.run(Cmd::Back, w, cx))),
            )
            .child(
                ui::tool_button("fwd", "go-next", None, false, can_fwd, cx)
                    .on_click(cx.listener(|this, _, w, cx| this.run(Cmd::Forward, w, cx))),
            )
            .child(ui::separator_v(cx))
            .child(view_btn(ViewMode::Icons, cx))
            .child(view_btn(ViewMode::Compact, cx))
            .child(view_btn(ViewMode::Details, cx))
            .child(div().w(px(4.)))
            .child(location)
            .child(div().w(px(4.)))
            .child(
                ui::tool_button("split", if split { "view-right-close" } else { "view-split-left-right" }, Some(if split { "Đóng" } else { "Chia đôi" }), split, true, cx)
                    .on_click(cx.listener(|this, _, w, cx| this.run(Cmd::ToggleSplit, w, cx))),
            )
            .child(
                ui::tool_button("search", "edit-find", Some("Tìm kiếm"), searching, true, cx)
                    .on_click(cx.listener(|this, _, w, cx| this.run(Cmd::Search, w, cx))),
            )
            .child(
                ui::tool_button("menu", "application-menu", None, self.menu.as_ref().is_some_and(|m| m.hamburger), true, cx).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        if this.menu.is_some() {
                            this.menu = None;
                            cx.notify();
                            return;
                        }
                        let items = this.hamburger_menu(cx);
                        let pos = Point::new(ev.position.x - px(260.), ev.position.y + px(16.));
                        this.open_menu(pos, items, cx);
                        if let Some(m) = &mut this.menu {
                            m.hamburger = true;
                        }
                    }),
                ),
            )
            .into_any_element()
    }

    fn render_tabbar(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.tabs.len() < 2 {
            return None;
        }
        let th = theme(cx).clone();
        let mut bar = div()
            .id("tabbar")
            .flex()
            .flex_none()
            .h(px(32.))
            .bg(th.window_bg)
            .border_b_1()
            .border_color(th.border)
            .overflow_x_scroll();
        for (i, t) in self.tabs.iter().enumerate() {
            let p = t.panes[t.active].read(cx);
            let title = p.title();
            let icon = icons::for_folder(th.icon_theme, &p.path, 16);
            let active = i == self.active_tab;
            let hover = th.button_hover;
            bar = bar.child(
                div()
                    .id(("tab", i))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w(px(120.))
                    .max_w(px(240.))
                    .flex_1()
                    .px(px(10.))
                    .border_r_1()
                    .border_color(th.border)
                    .cursor_pointer()
                    .when(active, |d| d.bg(th.view_bg).border_t_2().border_color(th.accent))
                    .when(!active, move |d| d.hover(move |s| s.bg(hover)))
                    .on_click(cx.listener(move |this, _, w, cx| this.run(Cmd::ActivateTab(i), w, cx)))
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, w, cx| this.run(Cmd::CloseTab(Some(i)), w, cx)),
                    )
                    .drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(hover))
                    .on_drop(cx.listener({
                        let dest = p.path.clone();
                        move |this, d: &DraggedFiles, w, cx| {
                            let pos = w.mouse_position();
                            this.drop_files(d.paths.clone(), dest.clone(), pos, w, cx);
                        }
                    }))
                    .child(ui::icon(icon, 16.))
                    .child(div().flex_1().truncate().text_color(th.text).child(title))
                    .child(
                        ui::tool_button(("tab-close", i), "tab-close", None, false, true, cx)
                            .h(px(20.))
                            .px(px(2.))
                            .on_click(cx.listener(move |this, _, w, cx| {
                                cx.stop_propagation();
                                this.run(Cmd::CloseTab(Some(i)), w, cx)
                            })),
                    ),
            );
        }
        bar = bar.child(
            ui::tool_button("tab-new", "tab-new", None, false, true, cx)
                .m(px(2.))
                .on_click(cx.listener(|this, _, w, cx| this.run(Cmd::NewTab, w, cx))),
        );
        Some(bar.into_any_element())
    }

    fn render_places(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let th = theme(cx).clone();
        let current = self.pane().read(cx).path.clone();
        let tag_view = self.pane().read(cx).tag_view.clone();
        let width = cx.global::<Settings>().places_width;
        let mut all: Vec<Place> = self.places.clone();
        for (label, p) in cx.global::<Settings>().bookmarks.clone() {
            all.insert(
                all.iter().position(|x| x.section != PlaceSection::Places).unwrap_or(all.len()),
                Place { label, path: p, icon: "folder", section: PlaceSection::Places, removable: false, device: None, usage: None, unmounted: false },
            );
        }
        all.extend(self.devices.iter().cloned());
        let mut col = div()
            .id("places")
            .flex()
            .flex_col()
            .w(px(width))
            .flex_none()
            .h_full()
            .py(px(4.))
            .bg(th.window_bg)
            .overflow_y_scroll();
        let mut last_section = None;
        for (i, place) in all.into_iter().enumerate() {
            if last_section != Some(place.section) {
                last_section = Some(place.section);
                let title = match place.section {
                    PlaceSection::Places => "Địa điểm",
                    PlaceSection::Remote => "Từ xa",
                    PlaceSection::Devices => "Thiết bị",
                };
                col = col.child(
                    div()
                        .px(px(10.))
                        .pt(px(if i == 0 { 4. } else { 12. }))
                        .pb(px(3.))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(th.text_muted)
                        .child(title),
                );
            }
            let active = tag_view.is_none() && current == place.path;
            let icon_name = if place.path == places::trash_files_dir() && !self.trash_empty { "user-trash-full" } else { place.icon };
            let icon = icons::lookup_any(th.icon_theme, &[icon_name, "folder"], 16).unwrap_or_default();
            let (hover, hover_b, sel, sel_b) = (th.hover_bg, th.hover_border, th.sel_bg, th.hover_border);
            let path = place.path.clone();
            let path2 = place.path.clone();
            let path3 = place.path.clone();
            let place2 = place.clone();
            let unmounted = place.unmounted;
            let eject = (place.removable && place.device.is_some()).then(|| {
                let dev = place.device.clone().unwrap();
                let mnt = place.path.clone();
                ui::tool_button(("eject", i), "media-eject", None, false, true, cx)
                    .h(px(20.))
                    .px(px(2.))
                    .on_click(cx.listener(move |this, _, w, cx| {
                        cx.stop_propagation();
                        this.run(Cmd::Unmount(dev.clone(), mnt.clone()), w, cx)
                    }))
            });
            col = col.child(
                div()
                    .id(("place", i))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .mx(px(4.))
                    .h(px(if place.usage.is_some() { 38. } else { 28. }))
                    .px(px(8.))
                    .rounded(px(crate::theme::RADIUS))
                    .border_1()
                    .cursor_pointer()
                    .text_color(th.text)
                    .when(active, |d| d.bg(sel).border_color(sel_b).font_weight(FontWeight::MEDIUM))
                    .when(!active, |d| d.border_color(gpui::transparent_black()).hover(move |s| s.bg(hover).border_color(hover_b)))
                    .when(unmounted, |d| d.text_color(th.text_muted))
                    .on_click(cx.listener(move |this, _, w, cx| {
                        if unmounted {
                            this.run(Cmd::Mount(path.to_string_lossy().to_string()), w, cx);
                        } else {
                            this.run(Cmd::Navigate(path.clone()), w, cx);
                        }
                        w.focus(&this.focus);
                    }))
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, w, cx| {
                            if !unmounted {
                                this.run(Cmd::OpenInNewTab(path2.clone()), w, cx)
                            }
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            let items = this.place_menu(&place2, cx);
                            this.open_menu(ev.position, items, cx);
                        }),
                    )
                    .drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(sel).border_color(sel_b))
                    .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(sel).border_color(sel_b))
                    .on_drop(cx.listener({
                        let dest = path3.clone();
                        move |this, d: &DraggedFiles, w, cx| {
                            let pos = w.mouse_position();
                            if unmounted {
                                return;
                            }
                            if dest == places::trash_files_dir() {
                                this.trash_paths(d.paths.clone(), cx);
                            } else {
                                this.drop_files(d.paths.clone(), dest.clone(), pos, w, cx);
                            }
                        }
                    }))
                    .on_drop(cx.listener({
                        let dest = path3;
                        move |this, d: &ExternalPaths, w, cx| {
                            let pos = w.mouse_position();
                            if unmounted {
                                return;
                            }
                            this.drop_files(d.paths().to_vec(), dest.clone(), pos, w, cx);
                        }
                    }))
                    .child(ui::icon(icon, 16.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(3.))
                            .child(div().truncate().child(if unmounted { format!("{} (chưa gắn)", place.label) } else { place.label.clone() }))
                            .children(place.usage.map(|(total, free)| {
                                // Thanh mức sử dụng (giống Dolphin): đỏ khi dùng > 90%.
                                let used = if total > 0 { (1.0 - free as f32 / total as f32).clamp(0., 1.) } else { 0. };
                                let fill = if used > 0.9 { th.danger } else { th.accent };
                                div()
                                    .w_full()
                                    .h(px(4.))
                                    .rounded(px(2.))
                                    .bg(th.border_strong)
                                    .child(div().h_full().rounded(px(2.)).w(gpui::relative(used)).bg(fill))
                            })),
                    )
                    .children(eject),
            );
        }
        // Mục "Thẻ": bấm để xem mọi file mang thẻ, thả file vào để gán thẻ.
        let all_tags = crate::tags::all();
        col = col.child(
            div()
                .flex()
                .items_center()
                .px(px(10.))
                .pt(px(12.))
                .pb(px(3.))
                .child(div().flex_1().text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(th.text_muted).child("Thẻ"))
                .child(
                    ui::tool_button("tag-add", "tag-new", None, false, true, cx)
                        .h(px(18.))
                        .px(px(2.))
                        .on_click(cx.listener(|this, _, w, cx| this.run(Cmd::AskNewTag(Vec::new()), w, cx))),
                ),
        );
        let tag_icon = icons::lookup_any(th.icon_theme, &["tag", "bookmark"], 16).unwrap_or_default();
        for (i, tag) in all_tags.into_iter().enumerate() {
            let active = tag_view.as_deref() == Some(tag.as_str());
            let (hover, hover_b, sel, sel_b) = (th.hover_bg, th.hover_border, th.sel_bg, th.hover_border);
            let (t1, t2, t3) = (tag.clone(), tag.clone(), tag.clone());
            col = col.child(
                div()
                    .id(("tagplace", i))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .mx(px(4.))
                    .h(px(28.))
                    .px(px(8.))
                    .rounded(px(crate::theme::RADIUS))
                    .border_1()
                    .cursor_pointer()
                    .text_color(th.text)
                    .when(active, |d| d.bg(sel).border_color(sel_b).font_weight(FontWeight::MEDIUM))
                    .when(!active, |d| d.border_color(gpui::transparent_black()).hover(move |s| s.bg(hover).border_color(hover_b)))
                    .on_click(cx.listener(move |this, _, w, cx| this.run(Cmd::ShowTag(t1.clone()), w, cx)))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            let items = vec![
                                MenuItem::new("Mở", Some("document-open"), Cmd::ShowTag(t2.clone()), cx),
                                MenuItem::sep(),
                                MenuItem::new("Xoá thẻ…", Some("tag-delete"), Cmd::AskDeleteTag(t2.clone()), cx),
                            ];
                            this.open_menu(ev.position, items, cx);
                        }),
                    )
                    .drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(sel).border_color(sel_b))
                    .on_drop(cx.listener(move |this, d: &DraggedFiles, w, cx| {
                        this.run(Cmd::ToggleTag(d.paths.clone(), t3.clone(), true), w, cx);
                    }))
                    .child(ui::icon(tag_icon.clone(), 16.))
                    .child(div().flex_1().truncate().child(tag.clone())),
            );
        }
        // Thả thư mục vào vùng trống của panel → thêm vào Địa điểm.
        col = col.child(
            div()
                .id("places-drop")
                .flex_1()
                .min_h(px(40.))
                .drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(th.hover_bg))
                .on_drop(cx.listener(|this, d: &DraggedFiles, w, cx| {
                    for p in d.paths.iter().filter(|p| p.is_dir()) {
                        this.run(Cmd::AddToPlaces(p.clone()), w, cx);
                    }
                })),
        );
        col.into_any_element()
    }

    fn render_splitter(&self, right: bool, cx: &mut Context<Self>) -> AnyElement {
        let th = theme(cx);
        div()
            .id(if right { "split-info" } else { "split-places" })
            .w(px(5.))
            .h_full()
            .flex_none()
            .cursor_col_resize()
            .flex()
            .justify_center()
            .bg(th.window_bg)
            .child(div().w(px(1.)).h_full().bg(th.border))
            .on_drag(ResizePanel(right), |_, _, _, cx| cx.new(|_| Empty))
            .into_any_element()
    }

    fn render_info(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let th = theme(cx).clone();
        let width = cx.global::<Settings>().info_width;
        let pane = self.pane();
        let (icon, title, mut rows, preview_path, path_for_details): (SharedString, String, Vec<(String, String)>, Option<(PathBuf, i64, u64, &'static str)>, Option<PathBuf>) = {
            let p = pane.read(cx);
            if let Some(e) = p.info_entry() {
                let mut rows = vec![("Loại".to_string(), e.type_text().to_string())];
                rows.push(("Kích thước".into(), e.size_text().to_string()));
                rows.push(("Sửa đổi".into(), e.date_text().to_string()));
                let tags = e.tags();
                if !tags.is_empty() {
                    rows.push(("Thẻ".into(), tags.join(", ")));
                }
                if let Some(x) = &e.extra {
                    rows.push(("Vị trí".into(), x.to_string()));
                }
                let preview = (e.is_image() && p.show_preview).then(|| (e.path.clone(), e.mtime, e.size, e.mime.name));
                (e.icon(theme(cx).icon_theme, 96), e.name.to_string(), rows, preview, Some(e.path.clone()))
            } else if p.stats.sel_count > 1 {
                let rows = vec![
                    ("Đã chọn".into(), format!("{} mục ({} thư mục)", p.stats.sel_count, p.stats.sel_folders)),
                    ("Tổng kích thước".into(), fsmodel::format_size(p.stats.sel_bytes)),
                ];
                (icons::lookup(th.icon_theme, "document-multiple", 96).unwrap_or_default(), format!("{} mục được chọn", p.stats.sel_count), rows, None, None)
            } else {
                let rows = vec![
                    ("Loại".into(), "Thư mục".into()),
                    ("Nội dung".into(), format!("{} thư mục, {} tệp", p.stats.folders, p.stats.files)),
                    ("Kích thước tệp".into(), fsmodel::format_size(p.stats.bytes)),
                ];
                (icons::for_folder(th.icon_theme, &p.path, 96), display_name(&p.path), rows, None, Some(p.path.clone()))
            }
        };
        if let Some(path) = path_for_details {
            let fresh = self.info_cache.as_ref().is_none_or(|(p, _)| *p != path);
            if fresh {
                self.info_cache = Some((path.clone(), fsmodel::details(&path)));
            }
            if let Some((_, Some(d))) = &self.info_cache {
                rows.push(("Quyền".into(), d.perms.clone()));
                rows.push(("Chủ sở hữu".into(), d.owner.clone()));
                if let Some(t) = &d.link_target {
                    rows.push(("Trỏ tới".into(), t.to_string_lossy().to_string()));
                }
            }
        }
        let preview: AnyElement = match preview_path {
            Some((p, _, _, "image/svg+xml")) => img(p).size(px(160.)).object_fit(gpui::ObjectFit::Contain).into_any_element(),
            Some((p, mtime, size, mime)) if thumbs::supported(mime) => match thumbs::get(&p, mtime, size, cx) {
                Some(t) => img(t).w(px(width - 32.)).h(px(180.)).object_fit(gpui::ObjectFit::Contain).into_any_element(),
                None => ui::icon(icon, 128.).into_any_element(),
            },
            _ => ui::icon(icon, 128.).into_any_element(),
        };
        let mut col = div()
            .id("info-panel")
            .w(px(width))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(8.))
            .p(px(12.))
            .bg(th.window_bg)
            .overflow_y_scroll()
            .child(div().flex().justify_center().py(px(8.)).child(preview))
            .child(
                div()
                    .w_full()
                    .text_center()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(th.text)
                    .child(title),
            )
            .child(div().w_full().h(px(1.)).bg(th.border));
        for (k, v) in rows {
            col = col.child(
                div()
                    .w_full()
                    .flex()
                    .gap(px(8.))
                    .text_size(px(12.))
                    .child(div().w(px(90.)).flex_none().text_right().text_color(th.text_muted).child(k))
                    .child(div().flex_1().min_w_0().text_color(th.text).child(v)),
            );
        }
        col.into_any_element()
    }

    fn render_statusbar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let th = theme(cx).clone();
        let pane = self.pane();
        let (text, path, zoom) = {
            let p = pane.read(cx);
            let s = &p.stats;
            let text = if let Some(e) = p.hovered.and_then(|h| p.entries.get(h as usize)) {
                if e.is_dir {
                    {
                        let st = e.size_text();
                        if st.is_empty() { e.name.to_string() } else { format!("{} ({})", e.name, st) }
                    }
                } else {
                    format!("{} ({}, {})", e.name, e.type_text(), fsmodel::format_size(e.size))
                }
            } else if let (1, Some(e)) = (s.sel_count, p.selected_entries().first()) {
                if e.is_dir { format!("\"{}\" được chọn", e.name) } else { format!("\"{}\" được chọn ({})", e.name, fsmodel::format_size(e.size)) }
            } else if s.sel_count > 1 {
                format!("{} mục được chọn ({})", s.sel_count, fsmodel::format_size(s.sel_bytes))
            } else if p.loading {
                "Đang tải…".into()
            } else {
                format!("{} thư mục, {} tệp ({})", s.folders, s.files, fsmodel::format_size(s.bytes))
            };
            (text, p.path.clone(), p.zoom)
        };
        let notice = self
            .notice
            .as_ref()
            .filter(|(_, t)| t.elapsed() < Duration::from_secs(4))
            .map(|(m, _)| m.clone());
        if notice.is_some() && self.ticker.is_none() {
            // Hẹn giờ ẩn thông báo.
            self._tasks.push(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(4100)).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            }));
        }
        // Dung lượng trống (cache 5 giây).
        let need = self.space.as_ref().is_none_or(|(p, _, _, t)| *p != path || t.elapsed() > Duration::from_secs(5));
        if need {
            if let Some((total, free)) = places::fs_stats(&path) {
                self.space = Some((path.clone(), total, free, Instant::now()));
            }
        }
        let space = self.space.as_ref().map(|(_, total, free, _)| {
            let used = if *total > 0 { 1.0 - (*free as f32 / *total as f32) } else { 0. };
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(div().child(format!("{} trống", fsmodel::format_size(*free))))
                .child(
                    div()
                        .w(px(90.))
                        .h(px(8.))
                        .rounded(px(crate::theme::RADIUS))
                        .bg(th.border)
                        .child(div().h_full().rounded(px(crate::theme::RADIUS)).w(px(90. * used)).bg(if used > 0.9 { th.danger } else { th.accent })),
                )
        });
        // Nút cập nhật: chỉ hiện khi có bản mới hoặc đã cài xong chờ khởi động lại.
        let update_chip = match crate::update::status() {
            crate::update::Status::Available(v) => Some((format!("Cập nhật {v}"), Cmd::AskUpdate(v))),
            crate::update::Status::Installed(v) => Some((format!("Khởi động lại để dùng {v}"), Cmd::RestartApp)),
            _ => None,
        }
        .map(|(label, cmd)| {
            div()
                .id("update-chip")
                .flex_none()
                .mx(px(6.))
                .px(px(8.))
                .py(px(1.))
                .rounded(px(crate::theme::RADIUS))
                .bg(th.accent)
                .text_color(th.accent_text)
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .hover(|s| s.opacity(0.85))
                .child(label)
                .on_click(cx.listener(move |this, _, w, cx| this.run(cmd.clone(), w, cx)))
        });
        let job = self.jobs.first().map(|j| {
            let total = j.progress.total_bytes.load(Ordering::Relaxed);
            let done = j.progress.done_bytes.load(Ordering::Relaxed);
            let (tf, df) = (j.progress.total_files.load(Ordering::Relaxed), j.progress.done_files.load(Ordering::Relaxed));
            let frac = if total > 0 { done as f32 / total as f32 } else if tf > 0 { df as f32 / tf as f32 } else { 0. };
            let cancel = j.cancel.clone();
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(div().child(if tf > 0 { format!("{} — {}/{} tệp", j.label, df, tf) } else if total == 100 { format!("{} — {}%", j.label, done.min(100)) } else { j.label.clone() }))
                .child(
                    div()
                        .w(px(140.))
                        .h(px(8.))
                        .rounded(px(crate::theme::RADIUS))
                        .bg(th.border)
                        .child(div().h_full().rounded(px(crate::theme::RADIUS)).w(px(140. * frac.min(1.))).bg(th.accent)),
                )
                .child(
                    ui::tool_button("job-cancel", "process-stop", None, false, true, cx)
                        .h(px(20.))
                        .on_click(move |_, _, _| cancel.store(true, Ordering::Relaxed)),
                )
        });
        // Nhánh git (bấm để mở menu Git).
        let branch = pane.read(cx).git.as_ref().map(|g| {
            let mut t = format!("⎇ {}", g.branch);
            if g.ahead > 0 {
                t.push_str(&format!(" ↑{}", g.ahead));
            }
            if g.behind > 0 {
                t.push_str(&format!(" ↓{}", g.behind));
            }
            if g.changed > 0 {
                t.push_str(&format!(" •{}", g.changed));
            }
            let hover = th.button_hover;
            div()
                .id("git-branch")
                .px(px(6.))
                .py(px(2.))
                .rounded(px(crate::theme::RADIUS))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .child(t)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        if let Some(MenuItem { submenu, .. }) = this.repo_git_menu(cx) {
                            let pos = Point::new(ev.position.x, ev.position.y - px(300.));
                            this.open_menu(pos, submenu, cx);
                        }
                    }),
                )
        });
        // Thanh zoom: các vạch bấm được.
        let mut zoom_bar = div().flex().items_center().gap(px(1.)).h(px(16.));
        for z in 0..=ZOOM_MAX {
            let on = z <= zoom;
            zoom_bar = zoom_bar.child(
                div()
                    .id(("zoom", z as usize))
                    .w(px(5.))
                    .h(px(4. + z as f32 * 0.6))
                    .rounded(px(1.))
                    .cursor_pointer()
                    .bg(if on { th.accent } else { th.border_strong })
                    .on_click(cx.listener(move |this, _, w, cx| this.run(Cmd::SetZoom(z), w, cx))),
            );
        }
        let left: AnyElement = if let Some(j) = job {
            j.into_any_element()
        } else {
            div().truncate().child(notice.unwrap_or(text)).into_any_element()
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.))
            .h(px(28.))
            .px(px(10.))
            .bg(th.window_bg)
            .border_t_1()
            .border_color(th.border)
            .text_size(px(12.))
            .text_color(th.text)
            .child(div().flex_1().min_w_0().child(left))
            .children(update_chip)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(ui::tool_button("zoom-out", "zoom-out", None, false, zoom > 0, cx).h(px(22.)).on_click(cx.listener(|this, _, w, cx| this.run(Cmd::ZoomOut, w, cx))))
                    .child(zoom_bar)
                    .child(ui::tool_button("zoom-in", "zoom-in", None, false, zoom < ZOOM_MAX, cx).h(px(22.)).on_click(cx.listener(|this, _, w, cx| this.run(Cmd::ZoomIn, w, cx)))),
            )
            .children(branch)
            .children(space)
            .into_any_element()
    }

    fn render_menu_list(&self, items: &[MenuItem], top: bool, sub_left: bool, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let th = theme(cx).clone();
        let open_sub = self.menu.as_ref().and_then(|m| m.open_sub);
        let mut list = div()
            .id(if top { "menu" } else { "submenu" })
            .flex()
            .flex_col()
            .min_w(px(230.))
            .py(px(5.))
            .bg(th.menu_bg)
            .border_1()
            .border_color(th.border)
            .rounded(px(crate::theme::RADIUS_LG))
            .shadow_lg()
            .text_color(th.text)
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());
        for (i, it) in items.iter().enumerate() {
            if it.separator {
                list = list.child(div().h(px(1.)).mx(px(6.)).my(px(4.)).bg(th.border));
                continue;
            }
            let has_sub = !it.submenu.is_empty();
            let enabled = it.enabled;
            let cmd = it.cmd.clone();
            let (hover, hover_b) = (th.sel_bg, th.hover_border);
            let check: AnyElement = match it.checked {
                Some(true) => div().w(px(16.)).flex().justify_center().text_color(th.accent).child("✓").into_any_element(),
                Some(false) => div().w(px(16.)).into_any_element(),
                None => match &it.icon {
                    Some(p) => ui::icon(p.clone(), 16.).into_any_element(),
                    None => div().w(px(16.)).into_any_element(),
                },
            };
            let mut row = div()
                .id(("mi", i + if top { 0 } else { 1000 }))
                .relative()
                .flex()
                .items_center()
                .gap(px(10.))
                .h(px(28.))
                .mx(px(4.))
                .px(px(8.))
                .rounded(px(crate::theme::RADIUS))
                .border_1()
                .border_color(gpui::transparent_black())
                .when(!enabled, |d| d.text_color(th.text_disabled))
                .when(enabled, move |d| d.cursor_pointer().hover(move |s| s.bg(hover).border_color(hover_b)))
                .child(check)
                .child(div().flex_1().whitespace_nowrap().child(it.label.clone()))
                .children(it.shortcut.map(|s| div().text_color(th.text_muted).text_size(px(12.)).child(s)))
                .when(has_sub, |d| d.child(div().text_color(th.text_muted).child("›")));
            if top {
                row = row.on_hover(cx.listener(move |this, h: &bool, _, cx| {
                    if *h {
                        if let Some(m) = &mut this.menu {
                            let want = has_sub.then_some(i);
                            if m.open_sub != want {
                                m.open_sub = want;
                                cx.notify();
                            }
                        }
                    }
                }));
            }
            if enabled {
                if let Some(cmd) = cmd {
                    row = row.on_click(cx.listener(move |this, _, w, cx| {
                        this.run(cmd.clone(), w, cx);
                    }));
                }
            }
            if top && has_sub && open_sub == Some(i) {
                let sub = self.render_menu_list(&it.submenu, false, false, cx);
                // Nửa dưới menu → mở lên trên để không tràn khỏi cửa sổ.
                // Không đủ chỗ bên phải → mở sang trái.
                let pos = if sub_left { div().absolute().right_full() } else { div().absolute().left_full() };
                let pos = if i * 2 > items.len() { pos.bottom(px(-5.)) } else { pos.top(px(-5.)) };
                row = row.child(pos.child(sub));
            }
            list = list.child(row);
        }
        list
    }

    fn render_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let m = self.menu.as_ref()?;
        let pos = m.position;
        let items = m.items.clone();
        // Ước lượng: menu chính ~260px + menu con ~300px phải vừa bên phải điểm mở.
        let win_w = f32::from(window.viewport_size().width);
        let sub_left = f32::from(pos.x) + 560. > win_w;
        let list = self.render_menu_list(&items, true, sub_left, cx);
        Some(
            deferred(
                div()
                    .id("menu-backdrop")
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                        this.menu = None;
                        cx.notify();
                    }))
                    .on_mouse_down(MouseButton::Right, cx.listener(|this, _, _, cx| {
                        this.menu = None;
                        cx.notify();
                    }))
                    .child(anchored().position(pos).snap_to_window_with_margin(px(8.)).child(list)),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    fn render_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let th = theme(cx).clone();
        if let Some(Dialog::Prompt { input, needs_focus, .. }) = &mut self.dialog {
            if *needs_focus {
                *needs_focus = false;
                let fh = input.read(cx).focus_handle.clone();
                window.focus(&fh);
            }
        }
        if let Some(Dialog::Form(f)) = &mut self.dialog {
            if f.needs_focus {
                f.needs_focus = false;
                let fh = f.inputs[0].read(cx).focus_handle.clone();
                window.focus(&fh);
            }
        }
        self.refresh_quicklook(cx);
        let wide = matches!(self.dialog, Some(Dialog::Text { .. } | Dialog::QuickLook(_) | Dialog::Usage(_) | Dialog::Conflict { .. }));
        let dialog = self.dialog.as_ref()?;
        let (title, body, buttons): (String, AnyElement, Vec<AnyElement>) = match dialog {
            Dialog::ConfirmDelete(paths) => {
                let paths = paths.clone();
                let msg = if paths.len() == 1 {
                    format!("Bạn có chắc muốn xoá vĩnh viễn \"{}\"?", paths[0].file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default())
                } else {
                    format!("Bạn có chắc muốn xoá vĩnh viễn {} mục này?", paths.len())
                };
                let this = cx.entity();
                let this2 = cx.entity();
                (
                    "Xoá vĩnh viễn".into(),
                    div()
                        .flex()
                        .gap(px(12.))
                        .items_center()
                        .child(ui::icon(icons::lookup(th.icon_theme, "dialog-warning", 48).unwrap_or_default(), 48.))
                        .child(div().flex_col().child(msg).child(div().text_color(th.text_muted).text_size(px(12.)).child("Không thể hoàn tác thao tác này.")))
                        .into_any_element(),
                    vec![
                        ui::dialog_button("dlg-del", "Xoá", true, cx, move |_, _, cx| {
                            let paths = paths.clone();
                            this.update(cx, |w, cx| w.delete_paths(paths, cx));
                        }),
                        ui::dialog_button("dlg-cancel", "Huỷ", false, cx, move |_, _, cx| this2.update(cx, |w, cx| w.close_dialog(cx))),
                    ],
                )
            }
            Dialog::ConfirmEmptyTrash => {
                let this = cx.entity();
                let this2 = cx.entity();
                (
                    "Dọn sạch Thùng rác".into(),
                    div().child("Xoá vĩnh viễn toàn bộ các mục trong Thùng rác?").into_any_element(),
                    vec![
                        ui::dialog_button("dlg-empty", "Dọn sạch", true, cx, move |_, w, cx| this.update(cx, |t, cx| t.run(Cmd::EmptyTrash, w, cx))),
                        ui::dialog_button("dlg-cancel", "Huỷ", false, cx, move |_, _, cx| this2.update(cx, |w, cx| w.close_dialog(cx))),
                    ],
                )
            }
            Dialog::Conflict { dest, items, .. } => self.render_conflict(dest, items, window, cx),
            Dialog::Properties(p) => {
                let size = p.size.lock().unwrap().clone();
                let mut rows = p.rows.clone();
                match size {
                    Some(s) if !s.is_empty() => rows.insert(1.min(rows.len()), ("Tổng kích thước".into(), s)),
                    None => rows.insert(1.min(rows.len()), ("Tổng kích thước".into(), "Đang tính…".into())),
                    _ => {}
                }
                let mut grid = div().flex().flex_col().gap(px(6.)).min_w(px(380.));
                for (k, v) in rows {
                    grid = grid.child(
                        div()
                            .flex()
                            .gap(px(10.))
                            .child(div().w(px(120.)).flex_none().text_right().text_color(th.text_muted).child(k))
                            .child(div().flex_1().min_w_0().child(v)),
                    );
                }
                let perm_ui = p.perm.as_ref().map(|pe| {
                    let cell = |d: gpui::Div| d.w(px(64.)).flex().justify_center();
                    let mut tbl = div().flex().flex_col().gap(px(6.)).child(
                        div()
                            .flex()
                            .text_color(th.text_muted)
                            .text_size(px(12.))
                            .child(div().w(px(130.)))
                            .child(cell(div()).child("Đọc"))
                            .child(cell(div()).child("Ghi"))
                            .child(cell(div()).child("Chạy")),
                    );
                    for (r, (label, shift)) in [("Chủ sở hữu", 6u32), ("Nhóm", 3), ("Người khác", 0)].into_iter().enumerate() {
                        let mut row = div().flex().items_center().child(div().w(px(130.)).text_right().pr(px(10.)).text_color(th.text_muted).child(label));
                        for (c, bit) in [4u32, 2, 1].into_iter().enumerate() {
                            let bit = bit << shift;
                            let on = pe.mode & bit != 0;
                            row = row.child(cell(div()).child(
                                div()
                                    .id(("perm", r * 3 + c))
                                    .size(px(18.))
                                    .rounded(px(4.))
                                    .border_1()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .text_size(px(12.))
                                    .border_color(if on { th.accent } else { th.border_strong })
                                    .when(on, |d| d.bg(th.accent).text_color(th.accent_text).child("✓"))
                                    .on_click(cx.listener(move |this, _, w, cx| this.run(Cmd::PermToggle(bit), w, cx))),
                            ));
                        }
                        tbl = tbl.child(row);
                    }
                    let rec = pe.recursive;
                    let summary = format!(
                        "Dạng số: {:03o}   {}{}",
                        pe.mode,
                        &fsmodel::permissions_string(pe.mode, false, false)[1..],
                        if pe.mixed { "   (các mục đang chọn có quyền khác nhau)" } else { "" }
                    );
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(div().h(px(1.)).bg(th.border))
                        .child(div().font_weight(FontWeight::MEDIUM).child("Phân quyền"))
                        .child(tbl)
                        .child(div().pl(px(130.)).text_size(px(12.)).text_color(th.text_muted).child(summary))
                        .children(pe.has_dir.then(|| {
                            div()
                                .id("perm-rec")
                                .pl(px(130.))
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, w, cx| this.run(Cmd::PermRecursive, w, cx)))
                                .child(
                                    div()
                                        .size(px(18.))
                                        .rounded(px(4.))
                                        .border_1()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(12.))
                                        .border_color(if rec { th.accent } else { th.border_strong })
                                        .when(rec, |d| d.bg(th.accent).text_color(th.accent_text).child("✓")),
                                )
                                .child("Áp dụng cho mọi thứ bên trong thư mục")
                        }))
                });
                let perm_dirty = p.perm.as_ref().is_some_and(|pe| !pe.busy && (pe.mode != pe.orig || pe.mixed || pe.recursive));
                let this = cx.entity();
                let this_apply = cx.entity();
                let n = p.paths.len();
                (
                    format!("Thuộc tính — {}", p.title),
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(12.))
                                .child(ui::icon(p.icon.clone(), 48.))
                                .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(if n == 1 { p.title.clone() } else { format!("{n} mục") })),
                        )
                        .child(div().h(px(1.)).bg(th.border))
                        .child(grid)
                        .children(perm_ui)
                        .into_any_element(),
                    perm_dirty
                        .then(|| ui::dialog_button("dlg-perm", "Áp dụng quyền", true, cx, move |_, w, cx| this_apply.update(cx, |t, cx| t.run(Cmd::PermApply, w, cx))))
                        .into_iter()
                        .chain([ui::dialog_button("dlg-ok", "Đóng", !perm_dirty, cx, move |_, _, cx| this.update(cx, |w, cx| w.close_dialog(cx)))])
                        .collect(),
                )
            }
            Dialog::Text { title, body } => {
                let this = cx.entity();
                // Tô màu kiểu diff; giới hạn số dòng để render nhẹ.
                let mut lines = div().flex().flex_col().font_family("Noto Sans Mono").text_size(px(12.));
                let total = body.lines().count();
                for l in body.lines().take(3000) {
                    let color = if l.starts_with('+') && !l.starts_with("+++") {
                        gpui::rgb(0x27ae60)
                    } else if l.starts_with('-') && !l.starts_with("---") {
                        th.danger
                    } else if l.starts_with("@@") || l.starts_with("diff --git") {
                        th.accent
                    } else {
                        th.text
                    };
                    lines = lines.child(div().whitespace_nowrap().text_color(color).child(if l.is_empty() { " ".to_string() } else { l.replace('\t', "    ") }));
                }
                if total > 3000 {
                    lines = lines.child(div().text_color(th.text_muted).child(format!("… còn {} dòng", total - 3000)));
                }
                let copy_text = body.clone();
                let this2 = cx.entity();
                (
                    title.clone(),
                    div()
                        .id("text-dialog-body")
                        .w(px(760.))
                        .max_h(px(460.))
                        .overflow_scroll()
                        .p(px(8.))
                        .rounded(px(crate::theme::RADIUS))
                        .bg(th.view_bg)
                        .border_1()
                        .border_color(th.border)
                        .child(lines)
                        .into_any_element(),
                    vec![
                        ui::dialog_button("dlg-copy", "Sao chép", false, cx, move |_, _, cx| {
                            let t = copy_text.clone();
                            this2.update(cx, |w, cx| {
                                w.set_clipboard(clipboard::Content { text: t, files: None }, cx);
                                w.notify_msg("Đã sao chép nội dung", cx);
                            });
                        }),
                        ui::dialog_button("dlg-ok", "Đóng", true, cx, move |_, _, cx| this.update(cx, |w, cx| w.close_dialog(cx))),
                    ],
                )
            }
            Dialog::Prompt { title, label, input, kind, .. } => {
                let (this, this2) = (cx.entity(), cx.entity());
                let input2 = input.clone();
                let kind = kind.clone();
                // "Nén thành…": hàng nút chọn định dạng.
                let formats = matches!(kind, PromptKind::CompressTo(_)).then(|| {
                    let mut row = div().flex().gap(px(6.)).flex_wrap();
                    for f in archive::Format::available() {
                        let on = self.compress_fmt == f;
                        let hover = th.button_hover;
                        row = row.child(
                            div()
                                .id(SharedString::from(format!("fmt-{}", f.ext())))
                                .px(px(10.))
                                .py(px(4.))
                                .rounded(px(crate::theme::RADIUS))
                                .border_1()
                                .cursor_pointer()
                                .border_color(if on { th.accent } else { th.border_strong })
                                .when(on, |d| d.bg(th.sel_bg))
                                .hover(move |s| s.bg(hover))
                                .child(format!(".{}", f.ext()))
                                .on_click(cx.listener(move |this, _, w, cx| this.run(Cmd::SetCompressFormat(f), w, cx))),
                        );
                    }
                    row
                });
                (
                    title.clone(),
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .w(px(440.))
                        .child(div().text_color(th.text_muted).child(label.clone()))
                        .child(input.clone())
                        .children(formats)
                        .into_any_element(),
                    vec![
                        ui::dialog_button("dlg-ok", "OK", true, cx, move |_, window, cx| {
                            let v = input2.read(cx).value().trim().to_string();
                            if v.is_empty() {
                                return;
                            }
                            let kind = kind.clone();
                            this.update(cx, |w, cx| {
                                window.focus(&w.focus);
                                w.submit_prompt(kind, v, window, cx)
                            });
                        }),
                        ui::dialog_button("dlg-cancel", "Huỷ", false, cx, move |_, window, cx| {
                            this2.update(cx, |w, cx| {
                                window.focus(&w.focus);
                                w.close_dialog(cx)
                            })
                        }),
                    ],
                )
            }
            Dialog::Confirm { title, message, label, cmd } => {
                let (this, this2) = (cx.entity(), cx.entity());
                let cmd = cmd.clone();
                (
                    title.clone(),
                    div()
                        .flex()
                        .gap(px(12.))
                        .items_center()
                        .child(ui::icon(icons::lookup(th.icon_theme, "dialog-warning", 48).unwrap_or_default(), 48.))
                        .child(div().max_w(px(420.)).child(message.clone()))
                        .into_any_element(),
                    vec![
                        ui::dialog_button("dlg-ok", label.clone(), true, cx, move |_, window, cx| {
                            let cmd = cmd.clone();
                            this.update(cx, |w, cx| w.run(cmd, window, cx))
                        }),
                        ui::dialog_button("dlg-cancel", "Huỷ", false, cx, move |_, _, cx| this2.update(cx, |w, cx| w.close_dialog(cx))),
                    ],
                )
            }
            Dialog::Form(f) => self.render_form(f, cx),
            Dialog::QuickLook(None) => return None,
            Dialog::QuickLook(Some(q)) => self.render_quicklook(q, window, cx),
            Dialog::Usage(u) => self.render_usage(u, window, cx),
            Dialog::About => {
                let this = cx.entity();
                (
                    "Giới thiệu".into(),
                    div()
                        .flex()
                        .items_center()
                        .gap(px(16.))
                        .child(ui::icon(icons::lookup_any(th.icon_theme, &["system-file-manager", "folder"], 64).unwrap_or_default(), 64.))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(div().text_size(px(16.)).font_weight(FontWeight::BOLD).child("KDE Files"))
                                .child(format!("Phiên bản {}", env!("CARGO_PKG_VERSION")))
                                .child(div().text_color(th.text_muted).child("Trình quản lý file phong cách Dolphin, viết bằng Rust + GPUI.")),
                        )
                        .into_any_element(),
                    vec![ui::dialog_button("dlg-ok", "Đóng", true, cx, move |_, _, cx| this.update(cx, |w, cx| w.close_dialog(cx)))],
                )
            }
        };
        Some(
            deferred(
                div()
                    .id("dialog-backdrop")
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(th.overlay)
                    .occlude()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w(px(360.))
                            .max_w(px(if wide { 820. } else { 620. }))
                            .bg(th.window_bg)
                            .border_1()
                            .border_color(th.border_strong)
                            .rounded(px(crate::theme::RADIUS_LG))
                            .shadow_lg()
                            .text_color(th.text)
                            .child(
                                div()
                                    .px(px(14.))
                                    .py(px(9.))
                                    .bg(th.header_bg)
                                    .rounded_t(px(6.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .child(div().p(px(16.)).child(body))
                            .child(div().flex().justify_end().gap(px(8.)).px(px(14.)).pb(px(14.)).children(buttons)),
                    ),
            )
            .with_priority(3)
            .into_any_element(),
        )
    }

    /// Chữ gõ vào danh sách file (phím thường lẫn chữ từ bộ gõ fcitx/ibus) → tìm nhanh.
    fn type_ahead_input(&mut self, text: &str, marked: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) || self.menu.is_some() {
            return;
        }
        // Phím cách: đóng/mở xem nhanh (trừ khi đang gõ dở tên để tìm nhanh).
        if matches!(self.dialog, Some(Dialog::QuickLook(_))) {
            if text == " " && !marked {
                self.close_dialog(cx);
            }
            return;
        }
        if self.dialog.is_some() {
            return;
        }
        if text == " " && !marked && !self.pane().read(cx).type_ahead_active() {
            return self.run(Cmd::QuickLook, window, cx);
        }
        self.pane().update(cx, |p, cx| p.type_ahead(text, marked, cx));
    }
}

/// Danh sách file nhận chữ qua input handler: GPUI chỉ chuyển chữ do bộ gõ (IME) gửi tới vùng có
/// input handler, nên thiếu nó thì gõ tìm nhanh không chạy khi bật fcitx/ibus.
impl EntityInputHandler for MainWindow {
    fn text_for_range(&mut self, _: std::ops::Range<usize>, _: &mut Option<std::ops::Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        None
    }
    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        None
    }
    fn marked_text_range(&self, _: &mut Window, cx: &mut Context<Self>) -> Option<std::ops::Range<usize>> {
        let n = self.pane().read(cx).type_ahead_marked_len();
        (n > 0).then_some(0..n)
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.pane().update(cx, |p, _| p.type_ahead_unmark());
    }
    fn replace_text_in_range(&mut self, _: Option<std::ops::Range<usize>>, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.type_ahead_input(text, false, window, cx);
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        text: &str,
        _: Option<std::ops::Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.type_ahead_input(text, true, window, cx);
    }
    fn bounds_for_range(&mut self, _: std::ops::Range<usize>, bounds: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        Some(bounds)
    }
    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}

macro_rules! bind_cmds {
    ($el:expr, $cx:expr, { $( $act:ident => $cmd:expr ),* $(,)? }) => {
        $el $( .on_action($cx.listener(|this, _: &$act, w, cx| this.run($cmd, w, cx))) )*
    };
}

macro_rules! bind_pane {
    ($el:expr, $cx:expr, { $( $act:ident => |$p:ident, $c:ident| $body:expr ),* $(,)? }) => {
        $el $( .on_action($cx.listener(|this, _: &$act, _, cx| {
            let pane = this.pane();
            pane.update(cx, |$p, $c| $body);
        })) )*
    };
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let th = theme(cx).clone();
        // Tiêu đề cửa sổ.
        let title = format!("{} — KDE Files", self.pane().read(cx).title());
        if title != self.title {
            window.set_window_title(&title);
            self.title = title;
        }
        // Lưu kích thước cửa sổ vào cấu hình.
        let size = window.bounds().size;
        {
            let s = cx.global_mut::<Settings>();
            s.window_w = f32::from(size.width);
            s.window_h = f32::from(size.height);
        }
        let (show_places, show_info) = {
            let s = cx.global::<Settings>();
            (s.show_places, s.show_info)
        };
        let toolbar = self.render_toolbar(window, cx);
        let tabbar = self.render_tabbar(cx);
        let places_panel = show_places.then(|| self.render_places(cx));
        let places_split = show_places.then(|| self.render_splitter(false, cx));
        let info_panel = show_info.then(|| self.render_info(cx));
        let info_split = show_info.then(|| self.render_splitter(true, cx));
        let status = self.render_statusbar(cx);
        let menu = self.render_menu(window, cx);
        let dialog = self.render_dialog(window, cx);

        let tab = self.tab();
        let split = tab.panes.len() > 1;
        let mut panes = div().flex().flex_1().min_w_0().h_full();
        for (i, p) in tab.panes.iter().enumerate() {
            let active = i == tab.active;
            if i > 0 {
                panes = panes.child(div().w(px(1.)).h_full().bg(th.border));
            }
            panes = panes.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .when(split, |d| d.border_t_2().border_color(if active { th.accent } else { gpui::transparent_black().into() }))
                    .child(p.clone()),
            );
        }

        let root = div()
            .id("root")
            .key_context("FileManager")
            .track_focus(&self.focus)
            // Thả vào cửa sổ khác (ứng dụng khác / cửa sổ KDE Files khác): huỷ thả nội bộ trước khi
            // các vùng nhận thả xử lý (pha capture chạy trước pha bubble của on_drop).
            .capture_any_mouse_up(|_, _window, _cx| {
                #[cfg(target_os = "linux")]
                if crate::xdnd::released_elsewhere() {
                    _cx.stop_active_drag(_window);
                }
            })
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(th.window_bg)
            .text_color(th.text)
            .font_family(FONT_FAMILY)
            .text_size(px(FONT_SIZE))
            .child({
                let (focus, this) = (self.focus.clone(), cx.entity());
                canvas(|_, _, _| {}, move |bounds, _, window, cx| {
                    window.handle_input(&focus, ElementInputHandler::new(bounds, this), cx);
                    // Kéo file thả sang cửa sổ KDE Files khác: cửa sổ nguồn giữ chuột (implicit grab)
                    // nên nhận sự kiện nhả chuột, dù chuột đang ở ngoài nó → chuyển file sang cửa sổ kia.
                    #[cfg(target_os = "linux")]
                    window.on_mouse_event(|_: &gpui::MouseUpEvent, phase, window, cx| {
                        if phase != gpui::DispatchPhase::Capture {
                            return;
                        }
                        if let Some((paths, at)) = crate::xdnd::take_own_drop() {
                            crate::xdnd::debug(|| format!("thả sang cửa sổ KDE Files khác tại {at:?}: {} mục", paths.len()));
                            cx.stop_active_drag(window);
                            let src = window.window_handle();
                            cx.defer(move |cx| drop_into_other_window(src, paths, at, cx));
                        }
                    });
                    #[cfg(target_os = "linux")]
                    window.on_mouse_event(|_: &gpui::MouseMoveEvent, phase, window, cx| {
                        if phase == gpui::DispatchPhase::Capture && cx.has_active_drag() {
                            let src = window.window_handle();
                            cx.defer(move |cx| forward_drag_move(src, cx));
                        }
                    });
                })
                .absolute()
                .size_full()
            })
            .on_drag_move(cx.listener(|this, ev: &DragMoveEvent<ResizePanel>, window, cx| {
                let right = ev.drag(cx).0;
                let x = f32::from(ev.event.position.x);
                let s = cx.global_mut::<Settings>();
                if right {
                    s.info_width = (f32::from(window.bounds().size.width) - x).clamp(180., 600.);
                } else {
                    s.places_width = x.clamp(120., 500.);
                }
                let _ = this;
                cx.notify();
            }));
        let root = bind_cmds!(root, cx, {
            Back => Cmd::Back,
            Forward => Cmd::Forward,
            Up => Cmd::Up,
            GoHome => Cmd::Home,
            Reload => Cmd::Reload,
            NewTab => Cmd::NewTab,
            CloseTab => Cmd::CloseTab(None),
            NextTab => Cmd::NextTab,
            PrevTab => Cmd::PrevTab,
            ToggleSplit => Cmd::ToggleSplit,
            TogglePlaces => Cmd::TogglePlaces,
            ToggleInfo => Cmd::ToggleInfo,
            TogglePreview => Cmd::TogglePreview,
            ToggleHidden => Cmd::ToggleHidden,
            EditLocation => Cmd::EditLocation,
            Search => Cmd::Search,
            Filter => Cmd::Filter,
            ViewIcons => Cmd::View(ViewMode::Icons),
            ViewCompact => Cmd::View(ViewMode::Compact),
            ViewDetails => Cmd::View(ViewMode::Details),
            ZoomIn => Cmd::ZoomIn,
            ZoomOut => Cmd::ZoomOut,
            ZoomReset => Cmd::ZoomReset,
            SelectAll => Cmd::SelectAll,
            InvertSelection => Cmd::InvertSelection,
            CopyFiles => Cmd::Copy,
            CutFiles => Cmd::Cut,
            PasteFiles => Cmd::Paste,
            CopyPath => Cmd::CopyPath,
            Duplicate => Cmd::Duplicate,
            Rename => Cmd::Rename,
            Trash => Cmd::Trash,
            DeleteFiles => Cmd::Delete,
            Properties => Cmd::Properties,
            NewFolder => Cmd::NewFolder,
            NewFile => Cmd::NewFile,
            OpenTerminal => Cmd::OpenTerminal(None),
            Undo => Cmd::Undo,
            Redo => Cmd::Redo,
            Quit => Cmd::Quit,
            Activate => Cmd::Open,
            CopyToOther => Cmd::CopyToOther,
            MoveToOther => Cmd::MoveToOther,
        });
        let root = bind_pane!(root, cx, {
            MoveUp => |p, cx| p.move_cursor(0, -1, false, cx),
            MoveDown => |p, cx| p.move_cursor(0, 1, false, cx),
            MoveLeft => |p, cx| p.move_cursor(-1, 0, false, cx),
            MoveRight => |p, cx| p.move_cursor(1, 0, false, cx),
            SelectUp => |p, cx| p.move_cursor(0, -1, true, cx),
            SelectDown => |p, cx| p.move_cursor(0, 1, true, cx),
            SelectLeft => |p, cx| p.move_cursor(-1, 0, true, cx),
            SelectRight => |p, cx| p.move_cursor(1, 0, true, cx),
            PageUp => |p, cx| p.page(false, false, cx),
            PageDown => |p, cx| p.page(true, false, cx),
            SelectPageUp => |p, cx| p.page(false, true, cx),
            SelectPageDown => |p, cx| p.page(true, true, cx),
            First => |p, cx| p.cursor_edge(false, false, cx),
            Last => |p, cx| p.cursor_edge(true, false, cx),
            SelectFirst => |p, cx| p.cursor_edge(false, true, cx),
            SelectLast => |p, cx| p.cursor_edge(true, true, cx),
            ToggleSelect => |p, cx| p.toggle_cursor_selection(cx),
        });
        let root = root
            .on_action(cx.listener(|this, _: &Escape, _, cx| {
                if this.menu.is_some() {
                    this.menu = None;
                } else if this.dialog.is_some() {
                    this.close_dialog(cx);
                } else {
                    let pane = this.pane();
                    pane.update(cx, |p, cx| {
                        if p.search.is_some() {
                            p.toggle_search(cx);
                        } else if p.filter.is_some() {
                            p.toggle_filter(cx);
                        } else {
                            p.deselect_all(cx);
                        }
                    });
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &FocusPlaces, _, cx| {
                cx.global_mut::<Settings>().show_places = true;
                let _ = this;
                cx.notify();
            }));

        root.child(toolbar)
            .children(tabbar)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .children(places_panel)
                    .children(places_split)
                    .child(panes)
                    .children(info_split)
                    .children(info_panel),
            )
            .child(status)
            .children(menu)
            .children(dialog)
    }
}
