//! Pane: một vùng xem thư mục (tương ứng DolphinViewContainer).
//! - Đọc thư mục trên luồng nền, tự cập nhật khi có thay đổi (inotify qua `notify`).
//! - Ba chế độ xem: Biểu tượng (lưới), Thu gọn, Chi tiết — đều ảo hoá bằng `uniform_list`
//!   nên chỉ các mục nhìn thấy được dựng, thư mục 100k file vẫn mượt.
//! - Chọn nhiều (Ctrl/Shift), kéo-thả, đổi tên tại chỗ, lọc, tìm kiếm đệ quy.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    AnyElement, App, ClickEvent, DispatchPhase, ScrollDelta, ScrollWheelEvent, Context, Entity, EventEmitter, ExternalPaths, FocusHandle, Focusable,
    FontWeight, MouseButton, MouseDownEvent, NavigationDirection, Pixels, Point, Render, ScrollStrategy,
    SharedString, Subscription, Task, UniformListScrollHandle, Window, canvas, div, img, prelude::*, px,
    uniform_list,
};
use notify::Watcher;

use crate::fsmodel::{self, Entry, SortKey};
use crate::icons;
use crate::ops::{self, UndoOp};
use crate::places;
use crate::settings::{Settings, ViewMode, icon_size_for_zoom};
use crate::text_input::{InputEvent, TextInput};
use crate::tg;
use crate::theme::theme;
use crate::thumbs;
use crate::ui;

/// Dữ liệu kéo-thả nội bộ.
#[derive(Clone)]
pub struct DraggedFiles {
    pub paths: Vec<PathBuf>,
    pub icon: SharedString,
    pub label: SharedString,
}

pub struct DragPreview {
    icon: SharedString,
    label: SharedString,
    /// Cửa sổ bắt đầu kéo. Trạng thái kéo của gpui dùng chung mọi cửa sổ nên cửa sổ khác cũng vẽ hình
    /// kéo (đứng yên ở vị trí chuột cũ của nó) — chỉ vẽ trong cửa sổ nguồn.
    src: gpui::WindowId,
}

impl Render for DragPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if window.window_handle().window_id() != self.src {
            return div().into_any_element();
        }
        let th = theme(cx);
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(8.))
            .py(px(4.))
            .rounded(px(crate::theme::RADIUS))
            .bg(th.menu_bg)
            .border_1()
            .border_color(th.border)
            .text_color(th.text)
            .text_size(px(12.))
            .opacity(0.9)
            .child(ui::icon(self.icon.clone(), 32.))
            .child(self.label.clone())
            .into_any_element()
    }
}

pub enum PaneEvent {
    /// Người dùng tương tác với pane này → trở thành pane hoạt động.
    Activated,
    /// Vị trí thay đổi (cập nhật tiêu đề, tab, panel).
    Navigated,
    ContextMenu { position: Point<Pixels>, on_item: bool },
    /// Thả file → cửa sổ hiện menu Di chuyển/Sao chép/Liên kết.
    Drop { paths: Vec<PathBuf>, dest: PathBuf, position: Point<Pixels> },
    OpenInNewTab(PathBuf),
    /// Bấm mũi tên trên breadcrumb → menu thư mục con.
    SubdirMenu { dir: PathBuf, position: Point<Pixels> },
    Undoable(UndoOp),
    /// Yêu cầu trả focus về cửa sổ (sau khi đóng ô nhập).
    ReturnFocus,
    /// Mở file nén mà ứng dụng mặc định là trình quản lý file → giải nén tại chỗ.
    Extract { path: PathBuf, mime: String },
    /// Bấm nút "Kết nối máy chủ…" trong thư mục Mạng còn trống.
    AskConnect,
    /// Telegram drive cần đăng nhập: thử dùng lại phiên đã cất trong kho khoá.
    TgAuth,
    /// Bấm "Đăng nhập bằng mã QR".
    TgSignIn,
    /// Bấm "Huỷ" khi đang đăng nhập.
    TgCancel,
    /// Bấm "Nhập mật khẩu" (xác minh hai bước).
    TgPassword,
    /// Bấm đúp một file trên Telegram drive: tải về bộ nhớ đệm rồi mở.
    TgOpen(PathBuf),
}

impl EventEmitter<PaneEvent> for Pane {}

#[derive(Default, Clone)]
pub struct Stats {
    pub folders: usize,
    pub files: usize,
    pub bytes: u64,
    pub sel_count: usize,
    pub sel_bytes: u64,
    pub sel_folders: usize,
}

/// Các thiết lập quyết định danh sách hiển thị (lọc + sắp xếp). Dùng để tính sẵn thứ tự trên
/// luồng nền rồi chỉ nhận kết quả nếu thiết lập không đổi trong lúc chờ.
#[derive(Clone, PartialEq)]
pub struct ViewSpec {
    filter: String,
    show_hidden: bool,
    searching: bool,
    sort_key: SortKey,
    sort_desc: bool,
    folders_first: bool,
}

/// Lọc + sắp xếp `entries` theo `spec` (thuần, chạy được trên luồng nền).
pub fn compute_visible(entries: &[Entry], spec: &ViewSpec) -> (Vec<u32>, Stats) {
    let f = spec.filter.as_str();
    let mut v: Vec<u32> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| (spec.show_hidden || !e.is_hidden || spec.searching) && (f.is_empty() || crate::search::name_matches(&e.key, f)))
        .map(|(i, _)| i as u32)
        .collect();
    fsmodel::sort_indices(entries, &mut v, spec.sort_key, spec.sort_desc, spec.folders_first);
    let mut st = Stats::default();
    for &i in &v {
        let e = &entries[i as usize];
        if e.is_dir {
            st.folders += 1;
        } else {
            st.files += 1;
            st.bytes += e.size;
        }
    }
    (v, st)
}

struct RenameState {
    entry: u32,
    input: Entity<TextInput>,
    needs_focus: bool,
    _subs: Vec<Subscription>,
}

pub struct SearchState {
    pub input: Entity<TextInput>,
    pub query: String,
    pub opts: crate::search::Opts,
    cancel: Arc<AtomicBool>,
    pub running: bool,
    needs_focus: bool,
    _sub: Subscription,
    _task: Option<Task<()>>,
}

pub struct FilterState {
    pub input: Entity<TextInput>,
    needs_focus: bool,
    _sub: Subscription,
}

pub struct Pane {
    pub path: PathBuf,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    pub entries: Vec<Entry>,
    pub visible: Vec<u32>,
    selected: Vec<bool>,
    cursor: Option<u32>,
    anchor: Option<u32>,
    pub stats: Stats,
    pub view_mode: ViewMode,
    pub zoom: u8,
    zoom_accum: f32,
    pub sort_key: SortKey,
    pub sort_desc: bool,
    pub folders_first: bool,
    pub show_hidden: bool,
    pub show_preview: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub message: Option<(String, bool)>,
    generation: u64,
    load_task: Option<Task<()>>,
    count_task: Option<Task<()>>,
    scroll: UniformListScrollHandle,
    viewport_w: Pixels,
    rename: Option<RenameState>,
    location_edit: Option<(Entity<TextInput>, bool, Subscription)>,
    pub search: Option<SearchState>,
    pub filter: Option<FilterState>,
    filter_text: String,
    watcher: Option<notify::RecommendedWatcher>,
    watch_task: Option<Task<()>>,
    type_ahead: (String, Instant),
    /// Chữ đang soạn trong bộ gõ (preedit), chưa xác nhận.
    type_ahead_marked: String,
    /// Số ký tự đầu của preedit thuộc lần gõ trước (bỏ qua khi tìm).
    type_ahead_skip: usize,
    pending_select: Vec<PathBuf>,
    pending_rename: Option<PathBuf>,
    pub hovered: Option<u32>,
    /// Trạng thái git của thư mục đang xem (None = không phải kho git).
    pub git: Option<Arc<crate::git::RepoState>>,
    /// Đang xem "mọi file có thẻ X" (như tags:/ của Dolphin) thay vì một thư mục.
    pub tag_view: Option<String>,
    git_task: Option<Task<()>>,
    /// Hiển thị thanh địa chỉ bên trong pane (khi chia đôi).
    pub embedded_nav: bool,
    /// Vị trí (toạ độ cửa sổ) của các thư mục đang hiển thị, ghi lại mỗi khung hình — để tìm thư mục
    /// dưới chuột khi kéo từ cửa sổ KDE Files khác sang (cửa sổ này không nhận sự kiện chuột lúc đó).
    dir_bounds: std::rc::Rc<std::cell::RefCell<Vec<(u32, gpui::Bounds<Pixels>)>>>,
    list_bounds: std::rc::Rc<std::cell::Cell<gpui::Bounds<Pixels>>>,
    /// Thư mục đang được kéo qua từ cửa sổ khác (tô sáng như kéo-thả nội bộ).
    ext_hover: Option<u32>,
    pub is_active: bool,
    focus: FocusHandle,
}

impl Focusable for Pane {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Pane {
    pub fn new(path: PathBuf, cx: &mut Context<Self>) -> Self {
        let s = cx.global::<Settings>().clone();
        let mut p = Self {
            path: path.clone(),
            back: Vec::new(),
            forward: Vec::new(),
            entries: Vec::new(),
            visible: Vec::new(),
            selected: Vec::new(),
            cursor: None,
            anchor: None,
            stats: Stats::default(),
            view_mode: s.view_mode,
            zoom: s.zoom(s.view_mode),
            zoom_accum: 0.,
            sort_key: s.sort_key,
            sort_desc: s.sort_desc,
            folders_first: s.folders_first,
            show_hidden: s.show_hidden,
            show_preview: s.show_preview,
            loading: false,
            error: None,
            message: None,
            generation: 0,
            load_task: None,
            count_task: None,
            scroll: UniformListScrollHandle::new(),
            viewport_w: px(800.),
            rename: None,
            location_edit: None,
            search: None,
            filter: None,
            filter_text: String::new(),
            watcher: None,
            watch_task: None,
            type_ahead: (String::new(), Instant::now()),
            type_ahead_marked: String::new(),
            type_ahead_skip: 0,
            pending_select: Vec::new(),
            pending_rename: None,
            hovered: None,
            git: None,
            git_task: None,
            tag_view: None,
            embedded_nav: false,
            dir_bounds: Default::default(),
            list_bounds: Default::default(),
            ext_hover: None,
            is_active: true,
            focus: cx.focus_handle(),
        };
        p.load(true, cx);
        p
    }

    // ───────────────────────── Điều hướng ─────────────────────────

    pub fn title(&self) -> String {
        if let Some(t) = &self.tag_view {
            return format!("Thẻ: {t}");
        }
        if let Some(s) = &self.search {
            if !s.query.is_empty() {
                return format!("Tìm kiếm: {}", s.query);
            }
        }
        display_name(&self.path)
    }

    pub fn navigate(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let path = normalize(&path);
        if path == self.path && self.search.is_none() && self.tag_view.is_none() {
            self.reload(cx);
            return;
        }
        if !tg::is_path(&path) && !path.is_dir() {
            if path.exists() {
                self.open_file(path, "", cx);
            } else {
                self.show_message(format!("Không tìm thấy \"{}\"", path.display()), true, cx);
            }
            return;
        }
        let old = std::mem::replace(&mut self.path, path);
        self.back.push(old.clone());
        if self.back.len() > 100 {
            self.back.remove(0);
        }
        self.forward.clear();
        self.after_location_change(Some(old), cx);
    }

    fn after_location_change(&mut self, came_from: Option<PathBuf>, cx: &mut Context<Self>) {
        self.close_search(false, cx);
        self.tag_view = None;
        self.git = None;
        self.filter = None;
        self.filter_text.clear();
        self.rename = None;
        self.location_edit = None;
        self.message = None;
        // Khi đi lên thư mục cha, chọn sẵn thư mục vừa rời (như Dolphin).
        if let Some(from) = came_from {
            let mut f = from.as_path();
            while let Some(parent) = f.parent() {
                if parent == self.path {
                    self.pending_select = vec![f.to_path_buf()];
                    break;
                }
                f = parent;
            }
        }
        self.scroll.0.borrow().base_handle.set_offset(Point::default());
        self.load(true, cx);
        cx.emit(PaneEvent::Navigated);
        cx.notify();
    }

    /// Hiển thị mọi file mang thẻ `tag` (Places → Thẻ).
    pub fn show_tag(&mut self, tag: String, cx: &mut Context<Self>) {
        self.close_search(false, cx);
        self.filter = None;
        self.filter_text.clear();
        self.location_edit = None;
        self.message = None;
        self.git = None;
        self.tag_view = Some(tag);
        self.reset_items();
        self.scroll.0.borrow().base_handle.set_offset(Point::default());
        self.load(true, cx);
        cx.emit(PaneEvent::Navigated);
        cx.notify();
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty() || self.tag_view.is_some()
    }
    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    pub fn go_back(&mut self, cx: &mut Context<Self>) {
        if self.tag_view.is_some() {
            self.tag_view = None;
            self.reset_items();
            self.load(true, cx);
            cx.emit(PaneEvent::Navigated);
            return;
        }
        if self.search.is_some() {
            self.close_search(true, cx);
            return;
        }
        if let Some(p) = self.back.pop() {
            let old = std::mem::replace(&mut self.path, p);
            self.forward.push(old.clone());
            self.after_location_change(Some(old), cx);
        }
    }

    pub fn go_forward(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.forward.pop() {
            let old = std::mem::replace(&mut self.path, p);
            self.back.push(old.clone());
            self.after_location_change(Some(old), cx);
        }
    }

    pub fn go_up(&mut self, cx: &mut Context<Self>) {
        // Telegram drive là thư mục ảo: không có thư mục cha.
        if self.path == tg::root() {
            return;
        }
        if let Some(parent) = self.path.parent() {
            let parent = parent.to_path_buf();
            self.navigate(parent, cx);
        }
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.search.as_ref().is_some_and(|s| !s.query.is_empty() || s.opts.filtering()) {
            self.restart_search(cx);
        } else {
            self.load(false, cx);
        }
    }

    /// Đọc thư mục trên luồng nền. `fresh` = vào thư mục mới (khởi động lại watcher).
    fn load(&mut self, fresh: bool, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let path = self.path.clone();
        self.loading = true;
        if self.tag_view.is_some() || tg::is_path(&path) {
            self.watcher = None;
            self.watch_task = None;
        } else if fresh {
            self.start_watcher(cx);
        }
        // Giữ lựa chọn cũ khi tải lại cùng thư mục.
        if !fresh && self.pending_select.is_empty() {
            self.pending_select = self.selected_paths();
        }
        let keep_cursor = if fresh { None } else { self.cursor_entry().map(|e| e.path.clone()) };
        let tag = self.tag_view.clone();
        let spec = self.view_spec();
        let task = cx.background_executor().spawn(async move {
            let listed = match tag {
                Some(tag) => Ok(tag_entries(&tag)),
                None if tg::is_path(&path) => tg::list(),
                None => fsmodel::read_dir(&path).inspect(|entries| {
                    // Chỉ mục thẻ: đọc xattr trên luồng riêng, sau khi danh sách đã có.
                    let paths: Vec<PathBuf> = entries.iter().map(|e| e.path.clone()).collect();
                    let _ = std::thread::Builder::new()
                        .name("kde-files-tags".into())
                        .spawn(move || fsmodel::observe_tags(&paths));
                }),
            };
            // Sắp xếp ở đây để luồng UI không phải sắp 100k mục.
            listed.map(|entries| {
                let (v, st) = compute_visible(&entries, &spec);
                (entries, Some((spec, v, st)))
            })
        });
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.loading = false;
                match result {
                    Ok((entries, sorted)) => {
                        this.error = None;
                        this.set_entries(entries, sorted, keep_cursor, cx);
                        // Danh sách cũ vừa được bỏ: trả heap thừa cho hệ điều hành (nền).
                        cx.background_executor().spawn(async { crate::sys::release_free_memory() }).detach();
                    }
                    Err(e) => {
                        if e == tg::NEED_SIGN_IN {
                            cx.emit(PaneEvent::TgAuth);
                        }
                        this.error = Some(e);
                        this.set_entries(Vec::new(), None, None, cx);
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn set_entries(
        &mut self,
        entries: Vec<Entry>,
        sorted: Option<(ViewSpec, Vec<u32>, Stats)>,
        keep_cursor: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        // Đang đổi tên mà thư mục tải lại: chỉ số cũ có thể trỏ sang file khác → tìm lại theo đường dẫn.
        let renaming = self.rename.as_ref().and_then(|r| self.entries.get(r.entry as usize)).map(|e| e.path.clone());
        self.entries = entries;
        match renaming.and_then(|p| self.entries.iter().position(|e| e.path == p)) {
            Some(i) => {
                if let Some(r) = &mut self.rename {
                    r.entry = i as u32;
                }
            }
            None => {
                if self.rename.take().is_some() {
                    cx.emit(PaneEvent::ReturnFocus);
                }
            }
        }
        self.selected = vec![false; self.entries.len()];
        self.cursor = None;
        self.anchor = None;
        self.hovered = None;
        match sorted {
            // Thứ tự tính sẵn trên luồng nền — chỉ dùng nếu thiết lập lọc/sắp xếp không đổi.
            Some((spec, v, st)) if spec == self.view_spec() => self.install_visible(v, st),
            _ => self.rebuild_visible(),
        }
        let pending = std::mem::take(&mut self.pending_select);
        if !pending.is_empty() {
            let set: HashSet<&Path> = pending.iter().map(|p| p.as_path()).collect();
            let mut first = None;
            for (i, e) in self.entries.iter().enumerate() {
                if set.contains(e.path.as_path()) {
                    self.selected[i] = true;
                    if first.is_none() || keep_cursor.as_deref() == Some(e.path.as_path()) {
                        first = Some(i as u32);
                    }
                }
            }
            self.cursor = first;
            self.anchor = first;
            if keep_cursor.is_none() {
                self.scroll_to_cursor();
            }
        }
        if let Some(kc) = keep_cursor {
            if let Some(i) = self.entries.iter().position(|e| e.path == kc) {
                self.cursor = Some(i as u32);
            }
        }
        if let Some(p) = self.pending_rename.take() {
            if let Some(i) = self.entries.iter().position(|e| e.path == p) {
                self.select_only(i as u32);
                self.scroll_to_cursor();
                self.begin_rename_entry(i as u32, cx);
            }
        }
        self.recompute_selection_stats();
        self.start_counting(cx);
        self.refresh_git(cx);
    }

    /// Đọc lại trạng thái git ở nền (sau khi tải thư mục hoặc sau một lệnh git).
    pub fn refresh_git(&mut self, cx: &mut Context<Self>) {
        if self.search.is_some() || self.tag_view.is_some() || !crate::git::available() {
            self.git = None;
            return;
        }
        let path = self.path.clone();
        let task = cx.background_executor().spawn(async move { crate::git::status(&path) });
        self.git_task = Some(cx.spawn(async move |this, cx| {
            let st = task.await;
            let _ = this.update(cx, |this, cx| {
                this.git = st.map(Arc::new);
                cx.notify();
            });
        }));
    }

    /// Đếm số mục con của các thư mục ở nền (cột Kích thước).
    fn start_counting(&mut self, cx: &mut Context<Self>) {
        let dirs: Vec<(u32, PathBuf)> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.is_dir)
            .map(|(i, e)| (i as u32, e.path.clone()))
            .collect();
        if dirs.is_empty() {
            self.count_task = None;
            return;
        }
        let generation = self.generation;
        let show_hidden = self.show_hidden;
        let task = cx.background_executor().spawn(async move {
            let paths: Vec<PathBuf> = dirs.iter().map(|(_, p)| p.clone()).collect();
            let counts = fsmodel::count_children(&paths, show_hidden);
            dirs.into_iter().map(|(i, _)| i).zip(counts).collect::<Vec<_>>()
        });
        self.count_task = Some(cx.spawn(async move |this, cx| {
            let counts = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                for (i, c) in counts {
                    if let Some(e) = this.entries.get_mut(i as usize) {
                        e.child_count = match c {
                            Some(n) => fsmodel::ChildCount::Count(n),
                            None => fsmodel::ChildCount::Failed,
                        };
                    }
                }
                if this.sort_key == SortKey::Size {
                    this.rebuild_visible();
                }
                cx.notify();
            });
        }));
    }

    fn start_watcher(&mut self, cx: &mut Context<Self>) {
        self.watcher = None;
        self.watch_task = None;
        let (tx, mut rx) = mpsc::unbounded::<()>();
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(ev) = res {
                if !matches!(ev.kind, notify::EventKind::Access(_)) {
                    let _ = tx.unbounded_send(());
                }
            }
        });
        let Ok(mut watcher) = watcher else { return };
        if watcher.watch(&self.path, notify::RecursiveMode::NonRecursive).is_err() {
            return;
        }
        self.watcher = Some(watcher);
        self.watch_task = Some(cx.spawn(async move |this, cx| {
            while rx.next().await.is_some() {
                // Gộp các sự kiện dồn dập (debounce).
                cx.background_executor().timer(Duration::from_millis(300)).await;
                while rx.try_recv().is_ok() {}
                let ok = this
                    .update(cx, |this, cx| {
                        if this.search.as_ref().is_none_or(|s| s.query.is_empty() && !s.opts.filtering()) {
                            this.load(false, cx);
                        }
                    })
                    .is_ok();
                if !ok {
                    break;
                }
            }
        }));
    }

    // ───────────────────────── Danh sách hiển thị ─────────────────────────

    fn view_spec(&self) -> ViewSpec {
        ViewSpec {
            filter: self.filter_text.clone(),
            show_hidden: self.show_hidden,
            searching: self.search.is_some() || self.tag_view.is_some(),
            sort_key: self.sort_key,
            sort_desc: self.sort_desc,
            folders_first: self.folders_first,
        }
    }

    /// Thư mục (chỉ số mục) dưới điểm `pos` (toạ độ cửa sổ), theo khung hình vừa vẽ.
    pub fn dir_at(&self, pos: Point<Pixels>) -> Option<u32> {
        if !self.list_bounds.get().contains(&pos) {
            return None;
        }
        self.dir_bounds.borrow().iter().find(|(_, b)| b.contains(&pos)).map(|(e, _)| *e)
    }

    /// Điểm `pos` nằm trong vùng danh sách file?
    pub fn list_contains(&self, pos: Point<Pixels>) -> bool {
        self.list_bounds.get().contains(&pos)
    }

    /// Tô sáng thư mục đang được kéo qua từ cửa sổ khác.
    pub fn set_ext_hover(&mut self, entry: Option<u32>, cx: &mut Context<Self>) {
        if self.ext_hover != entry {
            self.ext_hover = entry;
            cx.notify();
        }
    }

    pub fn rebuild_visible(&mut self) {
        let (v, st) = compute_visible(&self.entries, &self.view_spec());
        self.install_visible(v, st);
    }

    fn install_visible(&mut self, v: Vec<u32>, st: Stats) {
        self.visible = v;
        let (sc, sb, sf) = (self.stats.sel_count, self.stats.sel_bytes, self.stats.sel_folders);
        self.stats = Stats { sel_count: sc, sel_bytes: sb, sel_folders: sf, ..st };
    }

    /// Xoá danh sách và mọi trạng thái trỏ vào chỉ số cũ (lựa chọn, con trỏ, hover, đổi tên).
    /// Bắt buộc gọi mỗi khi thay `entries` bằng tập khác — chỉ số cũ không còn hợp lệ.
    fn reset_items(&mut self) {
        self.entries.clear();
        self.selected.clear();
        self.visible.clear();
        self.cursor = None;
        self.anchor = None;
        self.hovered = None;
        self.rename = None;
        self.stats = Stats::default();
    }

    fn recompute_selection_stats(&mut self) {
        let (mut n, mut b, mut f) = (0, 0, 0);
        for &i in &self.visible {
            if self.selected[i as usize] {
                n += 1;
                let e = &self.entries[i as usize];
                if e.is_dir {
                    f += 1;
                } else {
                    b += e.size;
                }
            }
        }
        self.stats.sel_count = n;
        self.stats.sel_bytes = b;
        self.stats.sel_folders = f;
    }

    pub fn set_sort(&mut self, key: SortKey, desc: Option<bool>, cx: &mut Context<Self>) {
        if let Some(d) = desc {
            self.sort_desc = d;
        } else if self.sort_key == key {
            self.sort_desc = !self.sort_desc;
        } else {
            self.sort_desc = false;
        }
        self.sort_key = key;
        let s = cx.global_mut::<Settings>();
        s.sort_key = key;
        s.sort_desc = self.sort_desc;
        self.rebuild_visible();
        cx.notify();
    }

    pub fn set_folders_first(&mut self, v: bool, cx: &mut Context<Self>) {
        self.folders_first = v;
        cx.global_mut::<Settings>().folders_first = v;
        self.rebuild_visible();
        cx.notify();
    }

    pub fn set_show_hidden(&mut self, v: bool, cx: &mut Context<Self>) {
        self.show_hidden = v;
        cx.global_mut::<Settings>().show_hidden = v;
        self.rebuild_visible();
        self.recompute_selection_stats();
        self.start_counting(cx);
        cx.notify();
    }

    pub fn set_show_preview(&mut self, v: bool, cx: &mut Context<Self>) {
        self.show_preview = v;
        cx.global_mut::<Settings>().show_preview = v;
        cx.notify();
    }

    pub fn set_view_mode(&mut self, m: ViewMode, cx: &mut Context<Self>) {
        self.view_mode = m;
        let s = cx.global_mut::<Settings>();
        s.view_mode = m;
        self.zoom = s.zoom(m);
        self.scroll_to_cursor();
        cx.notify();
    }

    /// Zoom bằng bánh xe chuột: cộng dồn delta (touchpad gửi nhiều delta nhỏ), mỗi 40px = 1 mức.
    pub fn wheel_zoom(&mut self, dy: f32, cx: &mut Context<Self>) {
        if self.zoom_accum.signum() != dy.signum() {
            self.zoom_accum = 0.;
        }
        self.zoom_accum += dy;
        let steps = (self.zoom_accum / 40.).trunc();
        if steps != 0. {
            self.zoom_accum -= steps * 40.;
            let z = (self.zoom as i32 + steps as i32).clamp(0, crate::settings::ZOOM_MAX as i32);
            if z as u8 != self.zoom {
                self.set_zoom(z as u8, cx);
            }
        }
    }

    pub fn set_zoom(&mut self, level: u8, cx: &mut Context<Self>) {
        let level = level.min(crate::settings::ZOOM_MAX);
        self.zoom = level;
        let s = cx.global_mut::<Settings>();
        match self.view_mode {
            ViewMode::Icons => s.zoom_icons = level,
            ViewMode::Compact => s.zoom_compact = level,
            ViewMode::Details => s.zoom_details = level,
        }
        self.scroll_to_cursor();
        cx.notify();
    }

    /// Tải lại icon (khi đổi theme sáng/tối).
    pub fn theme_changed(&mut self, cx: &mut Context<Self>) {
        // Icon tra lúc vẽ theo theme hiện tại → chỉ cần vẽ lại.
        cx.notify();
    }

    // ───────────────────────── Lựa chọn ─────────────────────────

    pub fn selected_entries(&self) -> Vec<&Entry> {
        self.visible
            .iter()
            .filter(|&&i| self.selected[i as usize])
            .map(|&i| &self.entries[i as usize])
            .collect()
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.selected_entries().into_iter().map(|e| e.path.clone()).collect()
    }

    pub fn cursor_entry(&self) -> Option<&Entry> {
        self.cursor.and_then(|c| self.entries.get(c as usize))
    }

    /// Mục để hiển thị ở panel Thông tin: mục đang hover, hoặc mục được chọn duy nhất.
    pub fn info_entry(&self) -> Option<&Entry> {
        if let Some(h) = self.hovered {
            return self.entries.get(h as usize);
        }
        if self.stats.sel_count == 1 {
            return self.selected_entries().into_iter().next();
        }
        None
    }

    fn is_selected(&self, entry: u32) -> bool {
        self.selected.get(entry as usize).copied().unwrap_or(false)
    }

    fn visible_pos(&self, entry: u32) -> Option<usize> {
        self.visible.iter().position(|&i| i == entry)
    }

    fn clear_selection(&mut self) {
        self.selected.iter_mut().for_each(|s| *s = false);
    }

    fn select_only(&mut self, entry: u32) {
        self.clear_selection();
        if let Some(s) = self.selected.get_mut(entry as usize) {
            *s = true;
        }
        self.cursor = Some(entry);
        self.anchor = Some(entry);
    }

    fn select_range(&mut self, to: u32, additive: bool) {
        let Some(anchor) = self.anchor.or(self.cursor) else {
            self.select_only(to);
            return;
        };
        let (Some(a), Some(b)) = (self.visible_pos(anchor), self.visible_pos(to)) else {
            self.select_only(to);
            return;
        };
        if !additive {
            self.clear_selection();
        }
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        for &i in &self.visible[lo..=hi] {
            self.selected[i as usize] = true;
        }
        self.cursor = Some(to);
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        for &i in &self.visible {
            self.selected[i as usize] = true;
        }
        self.recompute_selection_stats();
        cx.notify();
    }

    pub fn invert_selection(&mut self, cx: &mut Context<Self>) {
        for &i in &self.visible {
            let s = &mut self.selected[i as usize];
            *s = !*s;
        }
        self.recompute_selection_stats();
        cx.notify();
    }

    pub fn deselect_all(&mut self, cx: &mut Context<Self>) {
        self.clear_selection();
        self.recompute_selection_stats();
        cx.notify();
    }

    /// Chọn các mục này khi lần nạp đang chạy xong (không nạp lại).
    pub fn set_pending_select(&mut self, paths: Vec<PathBuf>) {
        self.pending_select = paths;
    }

    pub fn select_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.pending_select = paths;
        self.load(false, cx);
    }

    /// Số cột hiện tại (để di chuyển con trỏ lên/xuống trong lưới).
    fn columns(&self) -> usize {
        match self.view_mode {
            ViewMode::Details => 1,
            ViewMode::Icons => {
                let (w, _) = self.icon_cell_size();
                ((f32::from(self.viewport_w) / w).floor() as usize).max(1)
            }
            ViewMode::Compact => {
                let (w, _) = self.compact_cell_size();
                ((f32::from(self.viewport_w) / w).floor() as usize).max(1)
            }
        }
    }

    /// Di chuyển con trỏ bằng bàn phím. `dx`: trái/phải, `dy`: lên/xuống (theo hàng).
    pub fn move_cursor(&mut self, dx: isize, dy: isize, shift: bool, cx: &mut Context<Self>) {
        if self.visible.is_empty() {
            return;
        }
        let cols = self.columns() as isize;
        let n = self.visible.len() as isize;
        let cur = self.cursor.and_then(|c| self.visible_pos(c)).map(|p| p as isize);
        let next = match cur {
            None => 0,
            Some(p) => {
                let (dx, dy) = if self.view_mode == ViewMode::Details { (0, dy + dx) } else { (dx, dy) };
                (p + dx + dy * cols).clamp(0, n - 1)
            }
        };
        self.cursor_to(next as usize, shift, cx);
    }

    pub fn cursor_to(&mut self, pos: usize, shift: bool, cx: &mut Context<Self>) {
        if self.visible.is_empty() {
            return;
        }
        let pos = pos.min(self.visible.len() - 1);
        let entry = self.visible[pos];
        if shift {
            self.select_range(entry, false);
        } else {
            self.select_only(entry);
        }
        self.recompute_selection_stats();
        self.scroll_to_cursor();
        cx.notify();
    }

    pub fn cursor_edge(&mut self, end: bool, shift: bool, cx: &mut Context<Self>) {
        let pos = if end { self.visible.len().saturating_sub(1) } else { 0 };
        self.cursor_to(pos, shift, cx);
    }

    pub fn page(&mut self, down: bool, shift: bool, cx: &mut Context<Self>) {
        let rows = 10isize;
        self.move_cursor(0, if down { rows } else { -rows }, shift, cx);
    }

    pub fn toggle_cursor_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = self.cursor.and_then(|c| self.selected.get_mut(c as usize)) {
            *s = !*s;
            self.recompute_selection_stats();
            cx.notify();
        }
    }

    fn scroll_to_cursor(&self) {
        if let Some(pos) = self.cursor.and_then(|c| self.visible_pos(c)) {
            let row = pos / self.columns();
            self.scroll.scroll_to_item(row, ScrollStrategy::Center);
        }
    }

    /// Tìm nhanh theo ký tự gõ (type-ahead) như Dolphin. `marked` = chữ đang soạn trong bộ gõ
    /// (preedit, chưa xác nhận): tìm ngay theo nó. So khớp không phân biệt dấu tiếng Việt:
    /// "tai" khớp "Tài liệu".
    ///
    /// Bộ gõ tiếng Việt (fcitx/ibus) giữ cả từ trong preedit tới khi gõ dấu cách, nên sau khi
    /// dừng gõ, lần gõ tiếp nối thêm vào từ cũ ("tai" → "taitep"): phần cũ được bỏ qua.
    pub fn type_ahead(&mut self, text: &str, marked: bool, cx: &mut Context<Self>) {
        if text.chars().any(char::is_control) {
            return;
        }
        let expired = self.type_ahead.1.elapsed() > Duration::from_millis(900);
        if expired {
            self.type_ahead.0.clear();
        }
        let text = text.to_lowercase();
        if marked {
            if expired {
                self.type_ahead_skip =
                    if text.starts_with(self.type_ahead_marked.as_str()) { self.type_ahead_marked.chars().count() } else { 0 };
            }
            self.type_ahead_marked = text;
        } else {
            // Xác nhận chữ đang soạn (hoặc phím thường khi không có preedit).
            let piece: String = if self.type_ahead_marked.is_empty() { text } else { text.chars().skip(self.type_ahead_skip).collect() };
            self.type_ahead_marked.clear();
            self.type_ahead_skip = 0;
            self.type_ahead.0.push_str(&piece);
        }
        self.type_ahead.1 = Instant::now();
        let q: String = self.type_ahead.0.chars().chain(self.type_ahead_marked.chars().skip(self.type_ahead_skip)).collect();
        // Chỉ dấu cách thì không tìm.
        if q.trim().is_empty() || self.visible.is_empty() {
            self.type_ahead.0.clear();
            return;
        }
        let start = self.cursor.and_then(|c| self.visible_pos(c)).unwrap_or(0);
        let n = self.visible.len();
        // Một ký tự đã xác nhận: nhảy tới mục kế tiếp; còn lại: tìm từ vị trí hiện tại.
        let next = !marked && q.chars().count() == 1;
        for k in 0..n {
            let pos = (start + k + usize::from(next)) % n;
            if starts_with_folded(&self.entries[self.visible[pos] as usize].key, &q) {
                self.cursor_to(pos, false, cx);
                return;
            }
        }
    }

    /// Đang gõ dở một chuỗi tìm nhanh (dấu cách lúc này là một phần của tên, không phải "xem nhanh").
    pub fn type_ahead_active(&self) -> bool {
        (!self.type_ahead.0.is_empty() || !self.type_ahead_marked.is_empty()) && self.type_ahead.1.elapsed() <= Duration::from_millis(900)
    }

    pub fn type_ahead_marked_len(&self) -> usize {
        self.type_ahead_marked.encode_utf16().count()
    }

    pub fn type_ahead_unmark(&mut self) {
        let m = std::mem::take(&mut self.type_ahead_marked);
        self.type_ahead.0.extend(m.chars().skip(std::mem::take(&mut self.type_ahead_skip)));
    }

    // ───────────────────────── Mở / kích hoạt ─────────────────────────

    pub fn open_entry(&mut self, entry: u32, cx: &mut Context<Self>) {
        let Some(e) = self.entries.get(entry as usize) else { return };
        let path = e.path.clone();
        if e.is_dir {
            self.navigate(path, cx);
        } else if tg::is_path(&path) {
            cx.emit(PaneEvent::TgOpen(path));
        } else {
            let mime = e.mime.name;
            self.open_file(path, mime, cx);
        }
    }

    /// Mở file bằng ứng dụng mặc định. Với file nén mà mặc định là một trình quản lý file
    /// (GNOME gán Nautilus cho .zip, .tar…), tự giải nén thay vì bật trình quản lý file đó.
    fn open_file(&mut self, path: PathBuf, mime: &str, cx: &mut Context<Self>) {
        if crate::archive::is_archive(mime) && ops::default_is_file_manager(mime) {
            cx.emit(PaneEvent::Extract { path, mime: mime.to_string() });
        } else {
            let mime = mime.to_string();
            self.report_launch(cx.background_executor().spawn(async move { ops::open_or_run(&path, &mime) }), cx);
        }
    }

    /// Chạy chương trình theo cách người dùng chọn ở menu.
    pub fn run_program(&mut self, path: PathBuf, via: ops::RunVia, cx: &mut Context<Self>) {
        self.report_launch(cx.background_executor().spawn(async move { ops::run_program(&path, via) }), cx);
    }

    /// Hiện lời nhắn / lỗi của việc mở file khi có kết quả.
    fn report_launch(&mut self, task: Task<Result<Option<String>, String>>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (msg, error) = match task.await {
                Ok(None) => return,
                Ok(Some(m)) => (m, false),
                Err(e) => (e, true),
            };
            let _ = this.update(cx, |this, cx| this.show_message(msg, error, cx));
        })
        .detach();
    }

    pub fn activate_selection(&mut self, cx: &mut Context<Self>) {
        let sel = self.selected_entries();
        if sel.len() == 1 || (sel.len() > 1 && sel.iter().any(|e| e.is_dir)) {
            if let Some(c) = self.cursor.filter(|c| self.is_selected(*c)) {
                self.open_entry(c, cx);
                return;
            }
        }
        let files: Vec<(PathBuf, &'static str)> = sel.iter().filter(|e| !e.is_dir).map(|e| (e.path.clone(), e.mime.name)).collect();
        for (f, mime) in files {
            self.open_file(f, mime, cx);
        }
    }

    pub fn show_message(&mut self, msg: impl Into<String>, error: bool, cx: &mut Context<Self>) {
        self.message = Some((msg.into(), error));
        cx.notify();
    }

    // ───────────────────────── Đổi tên / tạo mới ─────────────────────────

    pub fn begin_rename(&mut self, cx: &mut Context<Self>) {
        let target = self.cursor.filter(|c| self.is_selected(*c)).or_else(|| {
            self.visible.iter().copied().find(|&i| self.is_selected(i))
        });
        if let Some(t) = target {
            self.begin_rename_entry(t, cx);
        }
    }

    fn begin_rename_entry(&mut self, entry: u32, cx: &mut Context<Self>) {
        let Some(e) = self.entries.get(entry as usize) else { return };
        let name = e.name.to_string();
        let is_dir = e.is_dir;
        let input = cx.new(|cx| TextInput::new(cx, "", &name));
        // Chọn sẵn phần tên, bỏ phần mở rộng (như Dolphin).
        let stem_len = if is_dir { name.len() } else { ops::split_ext(&name).0.len() };
        input.update(cx, |i, cx| i.select_range(0..stem_len, cx));
        let sub = cx.subscribe(&input, |this, _, ev: &InputEvent, cx| match ev {
            InputEvent::Confirm => this.commit_rename(cx),
            InputEvent::Cancel => this.cancel_rename(cx),
            InputEvent::Changed | InputEvent::Tab => {}
        });
        self.rename = Some(RenameState { entry, input, needs_focus: true, _subs: vec![sub] });
        self.scroll_to_cursor();
        cx.notify();
    }

    pub fn is_renaming(&self) -> bool {
        self.rename.is_some()
    }

    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.rename.take() else { return };
        let new_name = r.input.read(cx).value().trim().to_string();
        if let Some(e) = self.entries.get(r.entry as usize) {
            if new_name != e.name.as_ref() {
                let from = e.path.clone();
                match ops::rename(&from, &new_name) {
                    Ok(to) => {
                        crate::tags::path_moved(&from, &to);
                        cx.emit(PaneEvent::Undoable(UndoOp::Rename { from, to: to.clone() }));
                        self.pending_select = vec![to];
                        self.load(false, cx);
                    }
                    Err(err) => self.show_message(err, true, cx),
                }
            }
        }
        cx.emit(PaneEvent::ReturnFocus);
        cx.notify();
    }

    fn cancel_rename(&mut self, cx: &mut Context<Self>) {
        self.rename = None;
        cx.emit(PaneEvent::ReturnFocus);
        cx.notify();
    }

    pub fn create_new(&mut self, folder: bool, cx: &mut Context<Self>) {
        let r = if folder {
            ops::create_folder(&self.path, "Thư mục mới")
        } else {
            ops::create_file(&self.path, "Tệp văn bản mới.txt")
        };
        match r {
            Ok(p) => {
                cx.emit(PaneEvent::Undoable(UndoOp::Create { path: p.clone() }));
                self.pending_rename = Some(p);
                self.load(false, cx);
            }
            Err(e) => self.show_message(format!("Không thể tạo: {e}"), true, cx),
        }
    }

    // ───────────────────────── Thanh địa chỉ ─────────────────────────

    pub fn edit_location(&mut self, cx: &mut Context<Self>) {
        let text = self.path.to_string_lossy().to_string();
        let input = cx.new(|cx| {
            let mut t = TextInput::new(cx, "Nhập đường dẫn…", &text);
            t.framed = false;
            t
        });
        input.update(cx, |i, cx| i.select_range(0..text.len(), cx));
        let sub = cx.subscribe(&input, |this, input, ev: &InputEvent, cx| match ev {
            InputEvent::Confirm => {
                let raw = input.read(cx).value();
                this.location_edit = None;
                let p = expand_path(raw.trim());
                this.navigate(p, cx);
                cx.emit(PaneEvent::ReturnFocus);
            }
            InputEvent::Cancel => {
                this.location_edit = None;
                cx.emit(PaneEvent::ReturnFocus);
                cx.notify();
            }
            InputEvent::Changed | InputEvent::Tab => {}
        });
        self.location_edit = Some((input, true, sub));
        cx.notify();
    }

    // ───────────────────────── Lọc & tìm kiếm ─────────────────────────

    pub fn toggle_filter(&mut self, cx: &mut Context<Self>) {
        if self.filter.is_some() {
            self.close_filter(cx);
            return;
        }
        let input = cx.new(|cx| TextInput::new(cx, "Lọc theo tên…", ""));
        let sub = cx.subscribe(&input, |this, input, ev: &InputEvent, cx| match ev {
            InputEvent::Changed => {
                this.filter_text = input.read(cx).value().to_lowercase();
                this.rebuild_visible();
                this.recompute_selection_stats();
                cx.notify();
            }
            InputEvent::Cancel => this.close_filter(cx),
            InputEvent::Confirm => cx.emit(PaneEvent::ReturnFocus),
            InputEvent::Tab => {}
        });
        self.filter = Some(FilterState { input, needs_focus: true, _sub: sub });
        cx.notify();
    }

    fn close_filter(&mut self, cx: &mut Context<Self>) {
        self.filter = None;
        self.filter_text.clear();
        self.rebuild_visible();
        self.recompute_selection_stats();
        cx.emit(PaneEvent::ReturnFocus);
        cx.notify();
    }

    pub fn toggle_search(&mut self, cx: &mut Context<Self>) {
        if self.search.is_some() {
            self.close_search(true, cx);
            return;
        }
        let input = cx.new(|cx| TextInput::new(cx, "Tìm trong thư mục này và thư mục con (gõ không dấu cũng được)…", ""));
        let sub = cx.subscribe(&input, |this, input, ev: &InputEvent, cx| match ev {
            InputEvent::Changed => {
                let q = input.read(cx).value();
                if let Some(s) = &mut this.search {
                    s.query = q;
                }
                this.restart_search(cx);
            }
            InputEvent::Cancel => this.close_search(true, cx),
            InputEvent::Confirm => cx.emit(PaneEvent::ReturnFocus),
            InputEvent::Tab => {}
        });
        self.search = Some(SearchState {
            input,
            query: String::new(),
            opts: Default::default(),
            cancel: Arc::new(AtomicBool::new(false)),
            running: false,
            needs_focus: true,
            _sub: sub,
            _task: None,
        });
        cx.notify();
    }

    fn close_search(&mut self, reload: bool, cx: &mut Context<Self>) {
        let Some(s) = self.search.take() else { return };
        s.cancel.store(true, Ordering::Relaxed);
        let had_query = !s.query.is_empty() || s.opts.filtering();
        if reload {
            if had_query {
                self.load(false, cx);
            }
            cx.emit(PaneEvent::ReturnFocus);
            cx.emit(PaneEvent::Navigated);
        }
        cx.notify();
    }

    fn restart_search(&mut self, cx: &mut Context<Self>) {
        let Some(s) = &mut self.search else { return };
        s.cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        s.cancel = cancel.clone();
        let query = s.query.trim().to_lowercase();
        let opts = s.opts;
        if query.is_empty() && !opts.filtering() {
            s.running = false;
            s._task = None;
            self.load(false, cx);
            cx.emit(PaneEvent::Navigated);
            return;
        }
        s.running = true;
        self.generation += 1;
        let generation = self.generation;
        let root = self.path.clone();
        let show_hidden = self.show_hidden;
        let (tx, mut rx) = mpsc::unbounded::<Vec<Entry>>();
        let first = Arc::new(AtomicBool::new(true));
        let task = cx.spawn(async move |this, cx| {
            // Debounce gõ phím.
            cx.background_executor().timer(Duration::from_millis(200)).await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let cancel2 = cancel.clone();
            std::thread::spawn(move || crate::search::worker(root, query, opts, show_hidden, cancel2, tx));
            while let Some(batch) = rx.next().await {
                let first = first.clone();
                let ok = this
                    .update(cx, |this, cx| {
                        if this.generation != generation {
                            return;
                        }
                        if first.swap(false, Ordering::Relaxed) {
                            this.reset_items();
                        }
                        this.selected.extend(std::iter::repeat_n(false, batch.len()));
                        this.entries.extend(batch);
                        this.rebuild_visible();
                        cx.notify();
                    })
                    .is_ok();
                if !ok {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                if first.load(Ordering::Relaxed) {
                    this.reset_items();
                    this.rebuild_visible();
                }
                if let Some(s) = &mut this.search {
                    s.running = false;
                }
                this.recompute_selection_stats();
                cx.notify();
            });
        });
        if let Some(s) = &mut self.search {
            s._task = Some(task);
        }
        self.watcher = None;
        cx.emit(PaneEvent::Navigated);
        cx.notify();
    }

    // ───────────────────────── Hình học ─────────────────────────

    pub fn icon_size(&self) -> f32 {
        icon_size_for_zoom(self.zoom)
    }

    fn icon_cell_size(&self) -> (f32, f32) {
        let s = self.icon_size();
        let w = (s + 56.).max(84.);
        let h = s + 12. + 2. * 17. + 6.;
        (w, h)
    }

    fn compact_cell_size(&self) -> (f32, f32) {
        let s = self.icon_size();
        let w = 220. + s;
        let h = (s.max(17. * if s >= 32. { 2. } else { 1. })) + 8.;
        (w, h)
    }

    fn details_row_h(&self) -> f32 {
        self.icon_size().max(18.) + 6.
    }

    // ───────────────────────── Sự kiện chuột trên mục ─────────────────────────

    fn on_item_mouse_down(&mut self, entry: u32, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        // Sự kiện có thể đến từ khung hình trước khi danh sách vừa bị thay (vd. đang tìm kiếm).
        if entry as usize >= self.entries.len() {
            return;
        }
        cx.emit(PaneEvent::Activated);
        if self.rename.as_ref().is_some_and(|r| r.entry != entry) {
            self.commit_rename(cx);
        }
        if ev.click_count >= 2 && !ev.modifiers.control && !ev.modifiers.shift {
            self.select_only(entry);
            self.recompute_selection_stats();
            self.open_entry(entry, cx);
            return;
        }
        if ev.modifiers.control && ev.modifiers.shift {
            // Ctrl+Shift+click: thêm cả đoạn từ mục neo tới mục này, giữ lựa chọn cũ.
            self.select_range(entry, true);
        } else if ev.modifiers.control {
            let s = &mut self.selected[entry as usize];
            *s = !*s;
            self.cursor = Some(entry);
            self.anchor = Some(entry);
        } else if ev.modifiers.shift {
            self.select_range(entry, false);
        } else if !self.selected[entry as usize] {
            self.select_only(entry);
        } else {
            self.cursor = Some(entry);
        }
        self.recompute_selection_stats();
        cx.notify();
    }

    fn on_item_click(&mut self, entry: u32, ev: &ClickEvent, cx: &mut Context<Self>) {
        // Sự kiện có thể đến từ khung hình trước khi danh sách vừa bị thay (vd. đang tìm kiếm).
        if entry as usize >= self.entries.len() {
            return;
        }
        let m = ev.modifiers();
        if !m.control && !m.shift && ev.click_count() == 1 && self.stats.sel_count > 1 {
            self.select_only(entry);
            self.recompute_selection_stats();
            cx.notify();
        }
    }

    fn on_item_right_down(&mut self, entry: u32, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        // Sự kiện có thể đến từ khung hình trước khi danh sách vừa bị thay (vd. đang tìm kiếm).
        if entry as usize >= self.entries.len() {
            return;
        }
        cx.emit(PaneEvent::Activated);
        if !self.selected[entry as usize] {
            self.select_only(entry);
            self.recompute_selection_stats();
        }
        cx.notify();
        cx.emit(PaneEvent::ContextMenu { position: ev.position, on_item: true });
    }

    fn on_item_middle_down(&mut self, entry: u32, cx: &mut Context<Self>) {
        if let Some(e) = self.entries.get(entry as usize) {
            if e.is_dir {
                cx.emit(PaneEvent::OpenInNewTab(e.path.clone()));
            }
        }
    }

    fn drag_payload(&self, entry: u32, icon_theme: &'static str) -> DraggedFiles {
        let mut paths = self.selected_paths();
        let e = &self.entries[entry as usize];
        if !self.selected[entry as usize] {
            paths = vec![e.path.clone()];
        }
        let label: SharedString = if paths.len() > 1 { format!("{} mục", paths.len()).into() } else { e.name.clone() };
        DraggedFiles { paths, icon: e.icon(icon_theme, 32), label }
    }

    fn handle_drop(&mut self, paths: Vec<PathBuf>, dest: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = paths.into_iter().filter(|p| *p != dest).collect();
        if paths.is_empty() || paths.iter().all(|p| p.parent() == Some(dest.as_path())) {
            return;
        }
        cx.emit(PaneEvent::Activated);
        cx.emit(PaneEvent::Drop { paths, dest, position: window.mouse_position() });
    }

    // ───────────────────────── Dựng giao diện mục ─────────────────────────

    fn item_icon(&self, e: &Entry, size: f32, cx: &mut App) -> AnyElement {
        let base = e.icon(theme(cx).icon_theme, size.round() as u32);
        let mut thumb: Option<AnyElement> = None;
        if self.show_preview && size >= 32. && e.is_image() && !tg::is_path(&e.path) {
            if e.mime.name == "image/svg+xml" {
                thumb = Some(img(e.path.clone()).size(px(size)).object_fit(gpui::ObjectFit::Contain).into_any_element());
            } else if thumbs::supported(e.mime.name) {
                if let Some(t) = thumbs::get(&e.path, e.mtime, e.size, cx) {
                    thumb = Some(img(t).size(px(size)).object_fit(gpui::ObjectFit::Contain).into_any_element());
                }
            }
        }
        let el = div()
            .relative()
            .size(px(size))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .child(thumb.unwrap_or_else(|| ui::icon(base, size).into_any_element()));
        let el = if e.is_hidden { el.opacity(0.55) } else { el };
        let emblem = (size / 3.).clamp(10., 32.);
        let th = theme(cx).icon_theme;
        // Emblem git (góc dưới-trái, như Dolphin) — chỉ khi đang xem thư mục, không phải kết quả tìm kiếm.
        let vcs = self
            .git
            .as_ref()
            .filter(|_| self.search.is_none())
            .and_then(|g| g.by_name.get(e.name.as_ref()))
            .and_then(|s| s.emblem())
            .and_then(|name| icons::lookup(th, name, 16));
        let el = match vcs {
            Some(p) => el.child(div().absolute().bottom_0().left_0().child(ui::icon(p, emblem))),
            None => el,
        };
        if e.is_symlink {
            let path = icons::lookup(th, "emblem-symbolic-link", 16).unwrap_or_default();
            el.child(div().absolute().bottom_0().right_0().child(ui::icon(path, emblem))).into_any_element()
        } else {
            el.into_any_element()
        }
    }

    fn name_element(&self, entry: u32, e: &Entry, centered: bool, lines: usize, cx: &App) -> AnyElement {
        if let Some(r) = self.rename.as_ref().filter(|r| r.entry == entry) {
            return div().w_full().child(r.input.clone()).into_any_element();
        }
        let th = theme(cx);
        let mut d = div()
            .w_full()
            .text_color(if e.is_hidden { th.text_muted } else { th.text })
            .child(e.name.clone());
        if centered {
            d = d.text_center();
        }
        if lines > 1 {
            d = d.line_clamp(lines).overflow_hidden();
        } else {
            d = d.truncate();
        }
        d.into_any_element()
    }

    /// Phần tử bọc một mục: xử lý chọn, hover, kéo-thả, menu chuột phải.
    fn item_shell(&self, entry: u32, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let th = theme(cx).clone();
        let e = &self.entries[entry as usize];
        let selected = self.selected[entry as usize];
        let is_cursor = self.cursor == Some(entry) && self.is_active;
        let is_dir = e.is_dir;
        let dest = e.path.clone();
        let dest2 = e.path.clone();
        let payload = self.drag_payload(entry, theme(cx).icon_theme);
        let mut d = div()
            .id(("item", entry as usize))
            .rounded(px(crate::theme::RADIUS))
            .border_1()
            .border_color(gpui::transparent_black())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.on_item_mouse_down(entry, ev, cx);
                }),
            )
            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| this.on_item_click(entry, ev, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.on_item_right_down(entry, ev, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.on_item_middle_down(entry, cx);
                }),
            )
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                let new = if *hovered { Some(entry) } else if this.hovered == Some(entry) { None } else { this.hovered };
                if new != this.hovered {
                    this.hovered = new;
                    cx.notify();
                }
            }))
            .on_drag(payload, |d, _, window, cx| {
                // Kéo ra ngoài cửa sổ → thả được vào ứng dụng khác (XDND, X11).
                #[cfg(target_os = "linux")]
                crate::xdnd::start(d.paths.clone(), d.icon.to_string());
                let src = window.window_handle().window_id();
                cx.new(|_| DragPreview { icon: d.icon.clone(), label: d.label.clone(), src })
            });
        if selected {
            d = d.bg(th.sel_bg);
        } else {
            let (hb, hbo) = (th.hover_bg, th.hover_border);
            d = d.hover(move |s| s.bg(hb).border_color(hbo));
            if is_cursor {
                d = d.border_color(th.sel_border);
            }
        }
        if is_dir {
            let (sb, sbo) = (th.sel_bg, th.accent);
            if self.ext_hover == Some(entry) {
                d = d.bg(sb).border_color(sbo);
            }
            let rec = self.dir_bounds.clone();
            d = d.relative().child(
                canvas(move |b, _, _| rec.borrow_mut().push((entry, b)), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            );
            d = d
                .drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(sb).border_color(sbo))
                .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(sb).border_color(sbo))
                .on_drop(cx.listener(move |this, d: &DraggedFiles, window, cx| {
                    cx.stop_propagation();
                    this.handle_drop(d.paths.clone(), dest.clone(), window, cx);
                }))
                .on_drop(cx.listener(move |this, d: &ExternalPaths, window, cx| {
                    cx.stop_propagation();
                    this.handle_drop(d.paths().to_vec(), dest2.clone(), window, cx);
                }));
        } else if self.search.is_none() && self.tag_view.is_none() {
            // Thả lên một file = thả vào thư mục đang mở (hàng file che nền danh sách; thư mục kín
            // file thì không còn chỗ trống để thả).
            let (here, here2) = (self.path.clone(), self.path.clone());
            d = d
                .on_drop(cx.listener(move |this, d: &DraggedFiles, window, cx| {
                    cx.stop_propagation();
                    this.handle_drop(d.paths.clone(), here.clone(), window, cx);
                }))
                .on_drop(cx.listener(move |this, d: &ExternalPaths, window, cx| {
                    cx.stop_propagation();
                    this.handle_drop(d.paths().to_vec(), here2.clone(), window, cx);
                }));
        }
        d
    }

    fn render_icons_row(&self, row: usize, cols: usize, cell_w: f32, cell_h: f32, cx: &mut Context<Self>) -> AnyElement {
        let size = self.icon_size();
        let start = row * cols;
        let end = (start + cols).min(self.visible.len());
        let mut r = div().flex().w_full().h(px(cell_h)).px(px(4.));
        for pos in start..end {
            let entry = self.visible[pos];
            let icon = {
                let e = &self.entries[entry as usize];
                self.item_icon(e, size, cx)
            };
            let e = &self.entries[entry as usize];
            let name = self.name_element(entry, e, true, 2, cx);
            let cell = self
                .item_shell(entry, cx)
                .w(px(cell_w - 4.))
                .h(px(cell_h - 4.))
                .m(px(2.))
                .flex()
                .flex_col()
                .items_center()
                .pt(px(5.))
                .px(px(3.))
                .gap(px(3.))
                .child(icon)
                .child(name);
            r = r.child(cell);
        }
        r.into_any_element()
    }

    fn render_compact_row(&self, row: usize, cols: usize, cell_w: f32, cell_h: f32, cx: &mut Context<Self>) -> AnyElement {
        let size = self.icon_size();
        let start = row * cols;
        let end = (start + cols).min(self.visible.len());
        let th = theme(cx).clone();
        let mut r = div().flex().w_full().h(px(cell_h)).px(px(4.));
        for pos in start..end {
            let entry = self.visible[pos];
            let icon = {
                let e = &self.entries[entry as usize];
                self.item_icon(e, size, cx)
            };
            let e = &self.entries[entry as usize];
            let name = self.name_element(entry, e, false, 1, cx);
            let sub = (size >= 32.).then(|| {
                div()
                    .text_size(px(11.))
                    .text_color(th.text_muted)
                    .truncate()
                    .child(e.size_text())
            });
            let cell = self
                .item_shell(entry, cx)
                .w(px(cell_w - 4.))
                .h(px(cell_h - 2.))
                .m(px(1.))
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(4.))
                .child(icon)
                .child(div().flex().flex_col().flex_1().min_w_0().child(name).children(sub));
            r = r.child(cell);
        }
        r.into_any_element()
    }

    fn render_details_row(&self, pos: usize, cx: &mut Context<Self>) -> AnyElement {
        let size = self.icon_size();
        let entry = self.visible[pos];
        let th = theme(cx).clone();
        let icon = {
            let e = &self.entries[entry as usize];
            self.item_icon(e, size, cx)
        };
        let e = &self.entries[entry as usize];
        let name = self.name_element(entry, e, false, 1, cx);
        let extra = self.has_extra_column().then(|| {
            div()
                .w(px(220.))
                .flex_none()
                .pl(px(4.))
                .truncate()
                .text_color(th.text_muted)
                .child(e.extra.clone().unwrap_or_default())
        });
        let row_h = self.details_row_h();
        let shell = self.item_shell(entry, cx)
            .flex_1()
            .min_w_0()
            .h(px(row_h - 2.))
            .my(px(1.))
            .flex()
            .items_center()
            .px(px(4.))
            .gap(px(6.))
            .child(icon)
            .child(div().flex_1().min_w_0().child(name))
            .children(extra)
            .child(
                div()
                    .w(px(90.))
                    .flex_none()
                    .text_right()
                    .pr(px(10.))
                    .text_color(th.text_muted)
                    .truncate()
                    .child(e.size_text()),
            )
            .child(
                div()
                    .w(px(160.))
                    .flex_none()
                    .pl(px(4.))
                    .text_color(th.text_muted)
                    .truncate()
                    .child(e.date_text()),
            )
            .child(
                div()
                    .w(px(150.))
                    .flex_none()
                    .pl(px(4.))
                    .text_color(th.text_muted)
                    .truncate()
                    .child(SharedString::from(e.type_text().to_string())),
            );
        div().w_full().flex().px(px(4.)).child(shell).into_any_element()
    }

    fn has_extra_column(&self) -> bool {
        self.search.is_some() || self.tag_view.is_some() || ops::is_in_trash(&self.path)
    }

    fn render_details_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let th = theme(cx).clone();
        let header_cell = |key: SortKey, label: &str, width: Option<f32>, right: bool, cx: &mut Context<Self>| {
            let active = self.sort_key == key;
            let arrow = if active { if self.sort_desc { " ▾" } else { " ▴" } } else { "" };
            let hover = th.button_hover;
            let mut d = div()
                .id(SharedString::from(format!("hdr-{label}")))
                .h_full()
                .flex()
                .items_center()
                .px(px(4.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .border_r_1()
                .border_color(th.border)
                .text_color(if active { th.text } else { th.text_muted })
                .when(active, |d| d.font_weight(FontWeight::MEDIUM))
                .on_click(cx.listener(move |this, _, _, cx| this.set_sort(key, None, cx)))
                .child(SharedString::from(format!("{label}{arrow}")));
            d = match width {
                Some(w) => d.w(px(w)).flex_none(),
                None => d.flex_1().min_w_0(),
            };
            if right {
                d = d.justify_end().pr(px(10.));
            }
            d
        };
        let icon_pad = self.icon_size() + 6.;
        let extra_label = if self.search.is_some() || self.tag_view.is_some() { "Đường dẫn" } else { "Vị trí gốc" };
        let extra = self.has_extra_column().then(|| {
            div()
                .w(px(220.))
                .flex_none()
                .h_full()
                .flex()
                .items_center()
                .px(px(4.))
                .border_r_1()
                .border_color(th.border)
                .text_color(th.text_muted)
                .child(extra_label)
        });
        let name = header_cell(SortKey::Name, "Tên", None, false, cx).pl(px(icon_pad));
        let size = header_cell(SortKey::Size, "Kích thước", Some(90.), true, cx);
        let date = header_cell(SortKey::Modified, "Ngày sửa đổi", Some(160.), false, cx);
        let ty = header_cell(SortKey::Type, "Loại", Some(150.), false, cx);
        div()
            .flex()
            .flex_none()
            .h(px(26.))
            .px(px(9.))
            .text_size(px(12.))
            .bg(th.view_bg)
            .border_b_1()
            .border_color(th.border)
            .child(name)
            .children(extra)
            .child(size)
            .child(date)
            .child(ty)
            .into_any_element()
    }

    fn render_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let th = theme(cx).clone();
        self.dir_bounds.borrow_mut().clear();
        let mode = self.view_mode;
        let w = f32::from(self.viewport_w).max(100.);
        let (count, cols, cell_w, cell_h) = match mode {
            ViewMode::Details => (self.visible.len(), 1, w, self.details_row_h()),
            ViewMode::Icons => {
                let (cw, ch) = self.icon_cell_size();
                let cols = ((w - 8.) / cw).floor().max(1.) as usize;
                let cw = (w - 8.) / cols as f32;
                (self.visible.len().div_ceil(cols), cols, cw, ch)
            }
            ViewMode::Compact => {
                let (cw, ch) = self.compact_cell_size();
                let cols = ((w - 8.) / cw).floor().max(1.) as usize;
                let cw = (w - 8.) / cols as f32;
                (self.visible.len().div_ceil(cols), cols, cw, ch)
            }
        };
        let list = uniform_list(
            "files",
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                range
                    .map(|row| match mode {
                        ViewMode::Details => this.render_details_row(row, cx),
                        ViewMode::Icons => this.render_icons_row(row, cols, cell_w, cell_h, cx),
                        ViewMode::Compact => this.render_compact_row(row, cols, cell_w, cell_h, cx),
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.scroll.clone())
        .flex_1()
        .pt(px(4.))
        .pb(px(8.));

        let this = cx.entity();
        // Đo bề rộng vùng xem để tính số cột của lưới.
        let this2 = this.clone();
        let list_bounds = self.list_bounds.clone();
        let measure = canvas(
            move |bounds, _window, cx| {
                list_bounds.set(bounds);
                this.update(cx, |p, cx| {
                    if (p.viewport_w - bounds.size.width).abs() > px(0.5) {
                        p.viewport_w = bounds.size.width;
                        cx.notify();
                    }
                });
            },
            move |bounds, _, window, _| {
                // Ctrl + cuộn chuột = zoom. Bắt ở pha Capture để chặn danh sách cuộn trước.
                window.on_mouse_event(move |ev: &ScrollWheelEvent, phase, _window, cx| {
                    if phase == DispatchPhase::Capture && ev.modifiers.control && bounds.contains(&ev.position) {
                        cx.stop_propagation();
                        let dy = match ev.delta {
                            // X11/Wayland: 1 nấc bánh xe = 3 dòng → quy về 1 mức zoom (40 đơn vị).
                            ScrollDelta::Lines(p) => p.y / 3. * 40.,
                            ScrollDelta::Pixels(p) => f32::from(p.y),
                        };
                        this2.update(cx, |p, cx| p.wheel_zoom(dy, cx));
                    }
                });
            },
        )
        .absolute()
        .size_full();

        let dest = self.path.clone();
        let dest2 = self.path.clone();
        let searching = self.search.is_some();
        let mut container = div()
            .id("view-area")
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .bg(th.view_bg)
            .child(measure)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    cx.emit(PaneEvent::Activated);
                    if this.rename.is_some() {
                        this.commit_rename(cx);
                    }
                    if !ev.modifiers.control && !ev.modifiers.shift {
                        this.clear_selection();
                        this.recompute_selection_stats();
                    }
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    cx.emit(PaneEvent::Activated);
                    this.clear_selection();
                    this.recompute_selection_stats();
                    cx.notify();
                    cx.emit(PaneEvent::ContextMenu { position: ev.position, on_item: false });
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, _, cx| this.go_back(cx)),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, _, cx| this.go_forward(cx)),
            );
        if !searching {
            container = container
                .on_drop(cx.listener(move |this, d: &DraggedFiles, window, cx| {
                    this.handle_drop(d.paths.clone(), dest.clone(), window, cx);
                }))
                .on_drop(cx.listener(move |this, d: &ExternalPaths, window, cx| {
                    this.handle_drop(d.paths().to_vec(), dest2.clone(), window, cx);
                }));
        }
        if mode == ViewMode::Details {
            container = container.child(self.render_details_header(cx));
        }
        if self.visible.is_empty() && !self.loading {
            // Thư mục "Mạng" chưa có máy chủ nào (hoặc GVfs chưa tạo thư mục gốc).
            let no_servers = self.tag_view.is_none()
                && self.search.is_none()
                && self.filter_text.is_empty()
                && is_network_root(&self.path)
                && (self.error.is_none() || !self.path.exists());
            // Telegram drive chưa đăng nhập: lời nhắn, mã QR và nút tuỳ bước đăng nhập.
            let tg_auth = (tg::is_path(&self.path) && self.error.as_deref() == Some(tg::NEED_SIGN_IN)).then(tg::status);
            let mut qr = None;
            let mut actions: Vec<(&'static str, bool, fn() -> PaneEvent)> = Vec::new();
            let tg_msg = tg_auth.as_ref().map(|st| match st {
                tg::Status::Qr(url) => {
                    qr = Some(url.clone());
                    actions.push(("Huỷ", false, || PaneEvent::TgCancel));
                    "Mở Telegram trên điện thoại → Cài đặt → Thiết bị → Liên kết thiết bị, rồi quét mã này".to_string()
                }
                tg::Status::Connecting => {
                    actions.push(("Huỷ", false, || PaneEvent::TgCancel));
                    "Đang kết nối Telegram…".to_string()
                }
                tg::Status::Password { .. } => {
                    actions.push(("Nhập mật khẩu", true, || PaneEvent::TgPassword));
                    actions.push(("Huỷ", false, || PaneEvent::TgCancel));
                    "Tài khoản bật xác minh hai bước: cần nhập mật khẩu".to_string()
                }
                tg::Status::Unknown | tg::Status::Restoring | tg::Status::Offline(_) => "Đang kiểm tra phiên đăng nhập…".to_string(),
                tg::Status::SignedOut | tg::Status::SignedIn => {
                    actions.push(("Đăng nhập bằng mã QR", true, || PaneEvent::TgSignIn));
                    tg::NEED_SIGN_IN.to_string()
                }
            });
            if no_servers {
                actions.push(("Kết nối máy chủ…", true, || PaneEvent::AskConnect));
            }
            let msg = if let Some(m) = tg_msg {
                m
            } else if no_servers {
                "Chưa kết nối máy chủ nào".into()
            } else if let Some(t) = &self.tag_view {
                format!("Chưa có file nào mang thẻ \"{t}\"")
            } else if let Some(e) = &self.error {
                format!("Không thể mở thư mục: {e}")
            } else if self.search.as_ref().is_some_and(|s| s.running) {
                "Đang tìm…".into()
            } else if self.search.as_ref().is_some_and(|s| !s.query.is_empty() || s.opts.filtering()) {
                "Không tìm thấy kết quả".into()
            } else if !self.filter_text.is_empty() {
                "Không có mục nào khớp bộ lọc".into()
            } else if self.search.is_some() {
                "Nhập từ khoá để tìm kiếm".into()
            } else {
                "Thư mục trống".into()
            };
            container = container.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .items_center()
                    .justify_center()
                    .text_size(px(16.))
                    .text_color(th.text_muted)
                    .children(qr.as_deref().and_then(qr_code))
                    .child(div().max_w(px(460.)).text_center().child(msg))
                    .when(!actions.is_empty(), |d| {
                        let mut row = div().flex().gap(px(8.)).text_size(px(crate::theme::FONT_SIZE));
                        for (i, (label, primary, event)) in actions.into_iter().enumerate() {
                            let pane = cx.entity().downgrade();
                            row = row.child(ui::dialog_button(("empty-action", i), label, primary, cx, move |_, _, cx| {
                                cx.stop_propagation();
                                let _ = pane.update(cx, |_, cx| {
                                    cx.emit(PaneEvent::Activated);
                                    cx.emit(event());
                                });
                            }));
                        }
                        d.child(row)
                    }),
            );
        } else {
            container = container.child(list);
        }
        container.into_any_element()
    }

    /// Thanh địa chỉ dạng breadcrumb (KUrlNavigator). Có thể nhúng vào thanh công cụ.
    pub fn render_location_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let th = theme(cx).clone();
        let frame = div()
            .id("location")
            .flex()
            .flex_1()
            .min_w(px(120.))
            .h(px(30.))
            .items_center()
            .px(px(4.))
            .rounded(px(crate::theme::RADIUS))
            .border_1()
            .overflow_hidden();
        if let Some((input, needs_focus, _)) = &mut self.location_edit {
            let fh = input.read(cx).focus_handle.clone();
            if *needs_focus {
                *needs_focus = false;
                window.focus(&fh);
            }
            return frame
                .bg(th.input_bg)
                .border_color(th.accent)
                .child(ui::icon(icons::for_folder(th.icon_theme, &self.path, 16), 16.))
                .child(div().flex_1().pl(px(6.)).child(input.clone()))
                .into_any_element();
        }
        if let Some(tag) = self.tag_view.clone() {
            let icon = icons::lookup_any(th.icon_theme, &["tag", "tag-symbolic", "bookmark"], 16).unwrap_or_default();
            let bg = if th.mode == crate::theme::ThemeMode::Light { th.view_bg } else { th.input_bg };
            return frame
                .bg(bg)
                .border_color(th.border)
                .gap(px(6.))
                .child(ui::icon(icon, 16.))
                .child(div().text_color(th.text_muted).child("Thẻ"))
                .child(div().text_color(th.text_muted).child("›"))
                .child(div().font_weight(FontWeight::SEMIBOLD).text_color(th.text).child(tag))
                .into_any_element();
        }
        let home = places::home_dir();
        let (root, rel): (PathBuf, Vec<PathBuf>) = {
            let base = if tg::is_path(&self.path) {
                tg::root()
            } else if self.path.starts_with(&home) {
                home.clone()
            } else {
                PathBuf::from("/")
            };
            let mut v = Vec::new();
            let mut p = self.path.as_path();
            while p != base {
                v.push(p.to_path_buf());
                match p.parent() {
                    Some(pp) => p = pp,
                    None => break,
                }
            }
            v.reverse();
            (base, v)
        };
        let hover = th.button_hover;
        let crumb = |id: usize, label: String, target: PathBuf, current: bool, cx: &mut Context<Self>| {
            let t = target.clone();
            let t2 = target.clone();
            div()
                .id(("crumb", id))
                .flex_none()
                .px(px(5.))
                .py(px(3.))
                .rounded(px(crate::theme::RADIUS))
                .cursor_pointer()
                .text_color(th.text)
                .when(current, |d| d.font_weight(FontWeight::SEMIBOLD))
                .hover(move |s| s.bg(hover))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.emit(PaneEvent::Activated);
                    this.navigate(t.clone(), cx);
                }))
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |_, _, _, cx| cx.emit(PaneEvent::OpenInNewTab(t2.clone()))),
                )
                .drag_over::<DraggedFiles>(move |s, _, _, _| s.bg(hover))
                .on_drop(cx.listener(move |this, d: &DraggedFiles, window, cx| {
                    this.handle_drop(d.paths.clone(), target.clone(), window, cx);
                }))
                .child(label)
        };
        let arrow = |id: usize, dir: PathBuf, cx: &mut Context<Self>| {
            div()
                .id(("crumb-arrow", id))
                .flex_none()
                .px(px(3.))
                .py(px(3.))
                .rounded(px(crate::theme::RADIUS))
                .cursor_pointer()
                .text_color(th.text_muted)
                .hover(move |s| s.bg(hover))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |_, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        cx.emit(PaneEvent::SubdirMenu { dir: dir.clone(), position: ev.position });
                    }),
                )
                .child("›")
        };
        let root_label = if root == home {
            "Nhà".to_string()
        } else if root == tg::root() {
            tg::LABEL.to_string()
        } else {
            "/".to_string()
        };
        let mut row = div().flex().items_center().flex_1().min_w_0().overflow_hidden().gap(px(1.));
        row = row.child(ui::icon(icons::for_folder(th.icon_theme, &root, 16), 16.)).child(div().w(px(3.)));
        row = row.child(crumb(0, root_label, root.clone(), rel.is_empty(), cx));
        let mut prev = root;
        for (i, p) in rel.iter().enumerate() {
            row = row.child(arrow(i, prev.clone(), cx));
            let label = server_label(p).or_else(|| p.file_name().map(|n| n.to_string_lossy().to_string())).unwrap_or_default();
            row = row.child(crumb(i + 1, label, p.clone(), i + 1 == rel.len(), cx));
            prev = p.clone();
        }
        row = row.child(arrow(rel.len(), prev, cx));
        let bg = if th.mode == crate::theme::ThemeMode::Light { th.view_bg } else { th.input_bg };
        frame
            .bg(bg)
            .border_color(th.border)
            .cursor_text()
            .on_click(cx.listener(|this, _, _, cx| {
                cx.emit(PaneEvent::Activated);
                this.edit_location(cx);
            }))
            .child(row)
            .into_any_element()
    }

    fn render_bars(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let th = theme(cx).clone();
        let mut bars = Vec::new();
        if let Some((msg, err)) = self.message.clone() {
            bars.push(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .mx(px(6.))
                    .my(px(4.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(crate::theme::RADIUS))
                    .bg(if err { gpui::rgba(0xef44441f) } else { th.sel_bg })
                    .text_color(th.text)
                    .child(ui::action_icon(if err { "dialog-error" } else { "dialog-information" }, cx))
                    .child(div().flex_1().child(msg))
                    .child(
                        ui::tool_button("msg-close", "window-close", None, false, true, cx)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.message = None;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
        if let Some(s) = &mut self.search {
            let fh = s.input.read(cx).focus_handle.clone();
            if s.needs_focus {
                s.needs_focus = false;
                window.focus(&fh);
            }
            let running = s.running;
            let input = s.input.clone();
            let root = display_name(&self.path);
            let opts = s.opts;
            let chip = |id: &'static str, label: String, on: bool| {
                let hover = th.button_hover;
                div()
                    .id(id)
                    .flex_none()
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(px(crate::theme::RADIUS))
                    .border_1()
                    .cursor_pointer()
                    .text_size(px(12.))
                    .border_color(if on { th.accent } else { th.border_strong })
                    .when(on, |d| d.bg(th.sel_bg))
                    .hover(move |s| s.bg(hover))
                    .child(label)
            };
            let set = |f: fn(&mut crate::search::Opts)| {
                cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, window, cx| {
                    if let Some(s) = &mut this.search {
                        f(&mut s.opts);
                        // Giữ con trỏ trong ô tìm để gõ tiếp được ngay.
                        let fh = s.input.read(cx).focus_handle.clone();
                        window.focus(&fh);
                    }
                    this.restart_search(cx);
                })
            };
            use crate::search::{AGES, KINDS, SIZES};
            let chips = [
                chip("search-content", "Cả nội dung".into(), opts.content).on_click(set(|o| o.content = !o.content)),
                chip("search-kind", KINDS[opts.kind].into(), opts.kind != 0).on_click(set(|o| o.kind = (o.kind + 1) % KINDS.len())),
                chip("search-age", AGES[opts.age].0.into(), opts.age != 0).on_click(set(|o| o.age = (o.age + 1) % AGES.len())),
                chip("search-size", SIZES[opts.size].0.into(), opts.size != 0).on_click(set(|o| o.size = (o.size + 1) % SIZES.len())),
            ];
            bars.push(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(6.))
                    .py(px(5.))
                    .bg(th.window_bg)
                    .border_b_1()
                    .border_color(th.border)
                    .child(ui::action_icon("edit-find", cx))
                    .child(div().flex_1().min_w(px(120.)).child(input))
                    .children(chips)
                    .child(
                        div()
                            .flex_none()
                            .text_color(th.text_muted)
                            .text_size(px(12.))
                            .child(if running { format!("Đang tìm trong \"{root}\"…") } else { format!("Từ \"{root}\"") }),
                    )
                    .child(
                        ui::tool_button("search-close", "window-close", None, false, true, cx)
                            .on_click(cx.listener(|this, _, _, cx| this.close_search(true, cx))),
                    )
                    .into_any_element(),
            );
        }
        if let Some(rn) = &mut self.rename {
            if rn.needs_focus {
                rn.needs_focus = false;
                let fh = rn.input.read(cx).focus_handle.clone();
                window.focus(&fh);
                let sub = cx.on_blur(&fh, window, |this, _, cx| {
                    if this.rename.is_some() {
                        this.commit_rename(cx);
                    }
                });
                rn._subs.push(sub);
            }
        }
        bars
    }

    fn render_filter_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let th = theme(cx).clone();
        let f = self.filter.as_mut()?;
        let fh = f.input.read(cx).focus_handle.clone();
        if f.needs_focus {
            f.needs_focus = false;
            window.focus(&fh);
        }
        let input = f.input.clone();
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(6.))
                .py(px(4.))
                .bg(th.window_bg)
                .border_t_1()
                .border_color(th.border)
                .child(ui::action_icon("view-filter", cx))
                .child(div().text_color(th.text_muted).child("Lọc:"))
                .child(div().flex_1().child(input))
                .child(
                    ui::tool_button("filter-close", "window-close", None, false, true, cx)
                        .on_click(cx.listener(|this, _, _, cx| this.close_filter(cx))),
                )
                .into_any_element(),
        )
    }
}

impl Render for Pane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let th = theme(cx).clone();
        let nav = if self.embedded_nav {
            Some(
                div()
                    .flex()
                    .px(px(4.))
                    .py(px(3.))
                    .bg(th.window_bg)
                    .child(self.render_location_bar(window, cx))
                    .into_any_element(),
            )
        } else {
            None
        };
        let bars = self.render_bars(window, cx);
        let list = self.render_list(cx);
        let filter = self.render_filter_bar(window, cx);
        let loading = self.loading && self.entries.is_empty();
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .children(nav)
            .children(bars)
            .child(list)
            .children(filter)
            .when(loading, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(60.))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .text_color(th.text_muted)
                        .child("Đang tải…"),
                )
            })
    }
}

// ───────────────────────── Tiện ích ─────────────────────────

/// Mã QR (ô đen trên nền trắng, có viền trống) cho `text`; `None` nếu không mã hoá được.
fn qr_code(text: &str) -> Option<AnyElement> {
    let code = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium).ok()?;
    let n = code.size();
    // Cạnh ô là số nguyên điểm ảnh để các ô liền nhau không hở vạch.
    let cell = (220 / n).max(2) as f32;
    let side = px(cell * n as f32);
    let cells = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            for y in 0..n {
                for x in 0..n {
                    if code.get_module(x, y) {
                        let origin = gpui::point(bounds.origin.x + px(cell * x as f32), bounds.origin.y + px(cell * y as f32));
                        window.paint_quad(gpui::fill(gpui::Bounds::new(origin, gpui::size(px(cell), px(cell))), gpui::black()));
                    }
                }
            }
        },
    )
    .size(side);
    Some(div().p(px(cell * 4.)).rounded(px(8.)).bg(gpui::white()).child(cells).into_any_element())
}

/// Tên dễ đọc nếu `p` là gốc của một máy chủ đã kết nối.
pub fn server_label(p: &Path) -> Option<String> {
    #[cfg(target_os = "linux")]
    return crate::net::mount_label(p);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = p;
        None
    }
}

/// `p` là thư mục "Mạng" (nơi GVfs gắn các máy chủ)?
fn is_network_root(p: &Path) -> bool {
    #[cfg(target_os = "linux")]
    return p == crate::net::gvfs_root();
    #[cfg(not(target_os = "linux"))]
    {
        let _ = p;
        false
    }
}

pub fn display_name(p: &Path) -> String {
    if p == places::home_dir() {
        return "Nhà".into();
    }
    if p == places::trash_files_dir() {
        return "Thùng rác".into();
    }
    if p == Path::new(tg::ROOT) {
        return tg::LABEL.into();
    }
    if let Some(label) = server_label(p) {
        return label;
    }
    p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "/".into())
}

fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c),
        }
    }
    if out.as_os_str().is_empty() { PathBuf::from("/") } else { out }
}

fn expand_path(s: &str) -> PathBuf {
    let s = s.strip_prefix("file://").unwrap_or(s);
    if s == "~" {
        return places::home_dir();
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return places::home_dir().join(rest);
    }
    PathBuf::from(s)
}

/// Các mục cho chế độ xem thẻ (gọi trên luồng nền).
fn tag_entries(tag: &str) -> Vec<Entry> {
    crate::tags::files_with(tag)
        .into_iter()
        .filter_map(|p| {
            let name = p.file_name()?.to_string_lossy().to_string();
            let mut e = fsmodel::make_entry(p, name)?;
            e.extra = Some(fsmodel::parent_label(&e.path).into());
            Some(e)
        })
        .collect()
}

/// Bỏ dấu tiếng Việt của một chữ thường ("ằ" → 'a', "đ" → 'd').
pub(crate) fn fold_vi(c: char) -> char {
    const GROUPS: [(&str, char); 7] = [
        ("àáảãạăằắẳẵặâầấẩẫậ", 'a'),
        ("èéẻẽẹêềếểễệ", 'e'),
        ("ìíỉĩị", 'i'),
        ("òóỏõọôồốổỗộơờớởỡợ", 'o'),
        ("ùúủũụưừứửữự", 'u'),
        ("ỳýỷỹỵ", 'y'),
        ("đ", 'd'),
    ];
    if c.is_ascii() {
        return c;
    }
    GROUPS.iter().find(|(g, _)| g.contains(c)).map_or(c, |&(_, b)| b)
}

/// `name` bắt đầu bằng `prefix`, so sánh sau khi bỏ dấu (cả hai đã viết thường).
fn starts_with_folded(name: &str, prefix: &str) -> bool {
    // Bỏ cả dấu dạng tổ hợp (tên file NFD, vd. tạo trên macOS).
    let base = |c: &char| !('\u{300}'..='\u{36f}').contains(c);
    let mut it = name.chars().filter(base);
    prefix.chars().filter(base).all(|p| it.next().is_some_and(|c| fold_vi(c) == fold_vi(p)))
}

#[cfg(test)]
mod type_ahead_tests {
    use super::starts_with_folded;

    #[test]
    fn folded_prefix() {
        assert!(starts_with_folded("tài liệu", "tai"));
        assert!(starts_with_folded("tài liệu", "tài l"));
        assert!(starts_with_folded("đường", "duong"));
        assert!(starts_with_folded("ta\u{300}i", "tài"));
        assert!(starts_with_folded("setupplus.zip", "setup"));
        assert!(!starts_with_folded("tài", "tàix"));
        assert!(!starts_with_folded("sau", "su"));
    }
}
