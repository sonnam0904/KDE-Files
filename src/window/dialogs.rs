//! Các hộp thoại bổ sung của cửa sổ chính: biểu mẫu nhiều ô nhập (đổi tên hàng loạt, kết nối máy
//! chủ), xem nhanh (phím cách) và phân tích dung lượng.

use super::*;

type DialogParts = (String, AnyElement, Vec<AnyElement>);

// ───────────────────────── Biểu mẫu nhiều ô nhập ─────────────────────────

#[derive(Clone)]
pub(super) enum FormKind {
    /// Ô 0 = "Tìm", ô 1 = "Thay bằng / mẫu tên".
    BatchRename(Vec<PathBuf>),
    /// Ô 0 = địa chỉ máy chủ, ô 1 = mật khẩu.
    Connect,
    /// Ô 0 = mật khẩu xác minh hai bước của Telegram.
    TgPassword,
}

pub(super) struct FormState {
    pub kind: FormKind,
    pub inputs: Vec<Entity<TextInput>>,
    pub needs_focus: bool,
    pub error: Option<String>,
    pub busy: bool,
    _subs: Vec<Subscription>,
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
}

impl MainWindow {
    /// Mở biểu mẫu; mỗi ô: (chữ gợi ý, giá trị đầu, là ô mật khẩu).
    pub(super) fn open_form(&mut self, kind: FormKind, fields: Vec<(&str, String, bool)>, window: &mut Window, cx: &mut Context<Self>) {
        let mut inputs = Vec::new();
        let mut subs = Vec::new();
        for (i, (placeholder, initial, masked)) in fields.into_iter().enumerate() {
            let input = cx.new(|cx| {
                let mut t = TextInput::new(cx, placeholder.to_string(), &initial);
                t.masked = masked;
                t
            });
            subs.push(cx.subscribe_in(&input, window, move |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::Confirm => this.submit_form(window, cx),
                InputEvent::Cancel => {
                    window.focus(&this.focus);
                    this.close_dialog(cx);
                }
                InputEvent::Tab => {
                    if let Some(Dialog::Form(f)) = &this.dialog {
                        let next = &f.inputs[(i + 1) % f.inputs.len()];
                        let fh = next.read(cx).focus_handle.clone();
                        window.focus(&fh);
                    }
                }
                InputEvent::Changed => {
                    if let Some(Dialog::Form(f)) = &mut this.dialog {
                        f.error = None;
                    }
                    cx.notify();
                }
            }));
            inputs.push(input);
        }
        self.dialog = Some(Dialog::Form(FormState { kind, inputs, needs_focus: true, error: None, busy: false, _subs: subs }));
        cx.notify();
    }

    fn form_error(&mut self, msg: String, cx: &mut Context<Self>) {
        if let Some(Dialog::Form(f)) = &mut self.dialog {
            f.error = Some(msg);
            f.busy = false;
        }
        cx.notify();
    }

    pub(super) fn submit_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::Form(f)) = &self.dialog else { return };
        if f.busy {
            return;
        }
        let vals: Vec<String> = f.inputs.iter().map(|i| i.read(cx).value()).collect();
        match f.kind.clone() {
            FormKind::BatchRename(paths) => {
                let old: Vec<String> = paths.iter().map(|p| file_name(p)).collect();
                let new = crate::rename::new_names(&old, &vals[0], &vals[1]);
                match crate::rename::apply(&paths, &new) {
                    Ok(pairs) if pairs.is_empty() => self.form_error("Chưa có tên nào thay đổi".into(), cx),
                    Ok(pairs) => {
                        for (from, to) in &pairs {
                            crate::tags::path_moved(from, to);
                        }
                        let n = pairs.len();
                        let created: Vec<PathBuf> = paths.iter().zip(&new).map(|(p, name)| p.with_file_name(name)).collect();
                        self.dialog = None;
                        window.focus(&self.focus);
                        self.push_undo(UndoOp::BatchRename { pairs });
                        self.notify_msg(format!("Đã đổi tên {n} mục (Ctrl+Z để hoàn tác)"), cx);
                        self.for_all_panes(cx, |p, cx| p.reload(cx));
                        self.pane().update(cx, |p, cx| p.select_paths(created, cx));
                    }
                    Err(e) => self.form_error(e, cx),
                }
            }
            FormKind::Connect => self.connect_server(vals[0].clone(), vals[1].clone(), false, window, cx),
            FormKind::TgPassword => {
                if vals[0].is_empty() {
                    return self.form_error("Cần nhập mật khẩu".into(), cx);
                }
                self.dialog = None;
                window.focus(&self.focus);
                crate::tg::submit_password(vals[0].clone());
                cx.notify();
            }
        }
    }

    /// Gắn máy chủ ở nền rồi mở thư mục của nó. `accept_host` = người dùng đã xác nhận máy chủ SSH lạ.
    pub(super) fn connect_server(&mut self, addr: String, password: String, accept_host: bool, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "linux")]
        {
            let uri = match crate::net::normalize(&addr) {
                Ok(u) => u,
                Err(e) => return self.form_error(e, cx),
            };
            if let Some(Dialog::Form(f)) = &mut self.dialog {
                f.busy = true;
                f.error = None;
            } else {
                self.dialog = None;
            }
            window.focus(&self.focus);
            self.notify_msg(format!("Đang kết nối {uri}…"), cx);
            let task = cx.background_executor().spawn({
                let (uri, password) = (uri.clone(), password.clone());
                async move { crate::net::mount(&uri, &password, accept_host) }
            });
            let handle = window.window_handle();
            self._tasks.push(cx.spawn(async move |this, cx| {
                let result = task.await;
                let _ = cx.update_window(handle, |_, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        match result {
                            Ok(path) => {
                                if matches!(this.dialog, Some(Dialog::Form(_))) {
                                    this.dialog = None;
                                }
                                this.notify_msg(format!("Đã kết nối {uri}"), cx);
                                this.pane().update(cx, |p, cx| p.navigate(path, cx));
                            }
                            Err(crate::net::MountError::HostKey(question)) => {
                                this.dialog = Some(Dialog::Confirm {
                                    title: "Máy chủ chưa từng kết nối".into(),
                                    message: format!("{question}\n\nChỉ tiếp tục nếu bạn tin máy chủ này."),
                                    label: "Vẫn kết nối".into(),
                                    cmd: Cmd::Connect(uri.clone(), password.clone()),
                                });
                            }
                            Err(crate::net::MountError::Other(e)) => {
                                if matches!(this.dialog, Some(Dialog::Form(_))) {
                                    this.form_error(e, cx);
                                    if let Some(Dialog::Form(f)) = &mut this.dialog {
                                        f.needs_focus = true;
                                    }
                                } else {
                                    this.pane().update(cx, |p, cx| p.show_message(e, true, cx));
                                }
                            }
                        }
                        let _ = window;
                        cx.notify();
                    });
                });
            }));
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (addr, password, accept_host, window);
            self.form_error("Chỉ hỗ trợ trên Linux (GVfs)".into(), cx);
        }
    }

    pub(super) fn render_form(&self, f: &FormState, cx: &mut Context<Self>) -> DialogParts {
        let th = theme(cx).clone();
        let vals: Vec<String> = f.inputs.iter().map(|i| i.read(cx).value()).collect();
        let label = |s: &str| div().text_color(th.text_muted).text_size(px(12.)).child(s.to_string());
        let mut col = div().flex().flex_col().gap(px(6.)).w(px(520.));
        let (title, ok_label, mut error) = match &f.kind {
            FormKind::BatchRename(paths) => {
                let old: Vec<String> = paths.iter().map(|p| file_name(p)).collect();
                let new = crate::rename::new_names(&old, &vals[0], &vals[1]);
                let changed = old.iter().zip(&new).filter(|(a, b)| a != b).count();
                let err = if changed > 0 { crate::rename::check(paths, &new).err() } else { None };
                let mut preview = div()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .mt(px(6.))
                    .p(px(8.))
                    .rounded(px(crate::theme::RADIUS))
                    .bg(th.input_bg)
                    .border_1()
                    .border_color(th.border)
                    .text_size(px(12.));
                for (a, b) in old.iter().zip(&new).take(8) {
                    let same = a == b;
                    preview = preview.child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(div().flex_1().min_w_0().truncate().text_color(th.text_muted).child(a.clone()))
                            .child(div().flex_none().text_color(th.text_muted).child("→"))
                            .child(div().flex_1().min_w_0().truncate().when(same, |d| d.text_color(th.text_muted)).child(b.clone())),
                    );
                }
                if old.len() > 8 {
                    preview = preview.child(div().text_color(th.text_muted).child(format!("… và {} mục nữa", old.len() - 8)));
                }
                col = col
                    .child(label("Tìm đoạn chữ trong tên (để trống nếu muốn đặt tên mới theo mẫu):"))
                    .child(f.inputs[0].clone())
                    .child(label("Thay bằng — hoặc mẫu tên mới, dùng # để đánh số (vd. \"Đà Lạt ##\"):").mt(px(4.)))
                    .child(f.inputs[1].clone())
                    .child(preview)
                    .child(label(&format!("{changed}/{} tên sẽ thay đổi. Phần mở rộng được giữ nguyên khi đặt theo mẫu.", old.len())));
                (format!("Đổi tên {} mục", paths.len()), "Đổi tên", err)
            }
            FormKind::Connect => {
                col = col
                    .child(label("Địa chỉ máy chủ:"))
                    .child(f.inputs[0].clone())
                    .child(label("Mật khẩu (để trống nếu dùng khoá SSH hoặc truy cập ẩn danh):").mt(px(4.)))
                    .child(f.inputs[1].clone())
                    .child(
                        label("Ví dụ:  sftp://ten@may-chu/duong/dan   ·   smb://ten@may-chu/thu-muc-chia-se   ·   ftp://may-chu   ·   davs://may-chu/duong/dan")
                            .mt(px(6.)),
                    )
                    .child(label("Tên đăng nhập đặt trước dấu @. Gõ \"ten@may-chu\" không có tiền tố sẽ được hiểu là SFTP."));
                ("Kết nối máy chủ".to_string(), if f.busy { "Đang kết nối…" } else { "Kết nối" }, None)
            }
            FormKind::TgPassword => {
                let hint = match crate::tg::status() {
                    crate::tg::Status::Password { hint, .. } if !hint.is_empty() => format!(" (gợi ý: {hint})"),
                    _ => String::new(),
                };
                col = col
                    .child(label(&format!("Tài khoản Telegram này bật xác minh hai bước. Nhập mật khẩu{hint}:")))
                    .child(f.inputs[0].clone())
                    .child(label("Mật khẩu chỉ dùng để xác minh với Telegram, không được lưu lại.").mt(px(4.)));
                ("Xác minh hai bước".to_string(), "Đăng nhập", None)
            }
        };
        if f.error.is_some() {
            error = f.error.clone();
        }
        col = col.children(error.map(|e| div().mt(px(4.)).text_color(th.danger).child(e)));
        let (this, this2) = (cx.entity(), cx.entity());
        (
            title,
            col.into_any_element(),
            vec![
                ui::dialog_button("dlg-ok", ok_label, true, cx, move |_, window, cx| this.update(cx, |w, cx| w.submit_form(window, cx))),
                ui::dialog_button("dlg-cancel", "Huỷ", false, cx, move |_, window, cx| {
                    this2.update(cx, |w, cx| {
                        window.focus(&w.focus);
                        w.close_dialog(cx)
                    })
                }),
            ],
        )
    }
}

// ───────────────────────── Xem nhanh ─────────────────────────

pub(super) enum PreviewKind {
    /// Ảnh, kèm kích thước gốc (0 = không rõ).
    Image(f32, f32),
    Text(String),
    None,
}

pub(super) struct QuickPreview {
    pub path: PathBuf,
    name: String,
    icon: SharedString,
    info: String,
    kind: PreviewKind,
}

/// Đọc phần đầu file nếu nó là văn bản.
fn read_text_head(path: &Path, known_text: bool) -> Option<String> {
    use std::io::Read;
    let mut buf = Vec::new();
    std::fs::File::open(path).ok()?.take(96 * 1024).read_to_end(&mut buf).ok()?;
    if buf.is_empty() || buf.contains(&0) {
        return None;
    }
    let s = String::from_utf8_lossy(&buf);
    let bad = s.chars().filter(|c| *c == '\u{fffd}').count();
    (known_text || bad * 100 <= s.chars().count()).then(|| s.into_owned())
}

impl MainWindow {
    /// Cập nhật nội dung xem nhanh theo mục đang ở con trỏ (gọi mỗi lần vẽ hộp thoại).
    pub(super) fn refresh_quicklook(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::QuickLook(cur)) = &self.dialog else { return };
        let pane = self.pane();
        let icon_theme = theme(cx).icon_theme;
        let target = {
            let p = pane.read(cx);
            p.cursor_entry().or_else(|| p.selected_entries().first().copied()).map(|e| {
                let info = if e.is_dir {
                    format!("{} · {}", e.type_text(), fsmodel::format_full_date(e.mtime))
                } else {
                    format!("{} · {} · {}", e.type_text(), fsmodel::format_size(e.size), fsmodel::format_full_date(e.mtime))
                };
                (e.path.clone(), e.name.to_string(), e.icon(icon_theme, 64), info, e.is_dir, e.mime, e.size)
            })
        };
        let Some((path, name, icon, info, is_dir, mime, size)) = target else {
            self.dialog = None;
            return;
        };
        if cur.as_ref().is_some_and(|c| c.path == path) {
            return;
        }
        let kind = if is_dir {
            PreviewKind::None
        } else if thumbs::supported(mime.name) || mime.name == "image/svg+xml" {
            let (w, h) = image::image_dimensions(&path).unwrap_or((0, 0));
            PreviewKind::Image(w as f32, h as f32)
        } else if size > 0 && !mime.is_image() {
            read_text_head(&path, mime.is_text()).map(PreviewKind::Text).unwrap_or(PreviewKind::None)
        } else {
            PreviewKind::None
        };
        self.dialog = Some(Dialog::QuickLook(Some(QuickPreview { path, name, icon, info, kind })));
    }

    pub(super) fn render_quicklook(&self, q: &QuickPreview, window: &mut Window, cx: &mut Context<Self>) -> DialogParts {
        let th = theme(cx).clone();
        let win = window.bounds().size;
        let max_w = (f32::from(win.width) - 140.).clamp(320., 780.);
        let max_h = (f32::from(win.height) * 0.62).max(200.);
        let preview: AnyElement = match &q.kind {
            PreviewKind::Image(w, h) => {
                let (w, h) = if *w > 0. && *h > 0. {
                    let s = (max_w / w).min(max_h / h).min(1.);
                    ((w * s).max(48.), (h * s).max(48.))
                } else {
                    (max_w.min(420.), max_h.min(420.))
                };
                div()
                    .flex()
                    .justify_center()
                    .w(px(max_w))
                    .child(img(q.path.clone()).w(px(w)).h(px(h)).object_fit(gpui::ObjectFit::Contain))
                    .into_any_element()
            }
            PreviewKind::Text(text) => {
                let mut lines = div().flex().flex_col().font_family("Noto Sans Mono").text_size(px(12.));
                for l in text.lines().take(400) {
                    let l: String = l.chars().take(400).collect();
                    lines = lines.child(div().whitespace_nowrap().child(if l.is_empty() { " ".to_string() } else { l.replace('\t', "    ") }));
                }
                div()
                    .id("ql-text")
                    .w(px(max_w))
                    .max_h(px(max_h))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .p(px(10.))
                    .rounded(px(crate::theme::RADIUS))
                    .bg(th.input_bg)
                    .border_1()
                    .border_color(th.border)
                    .child(lines)
                    .into_any_element()
            }
            PreviewKind::None => div().flex().justify_center().w(px(max_w.min(420.))).py(px(24.)).child(ui::icon(q.icon.clone(), 96.)).into_any_element(),
        };
        let dims = match &q.kind {
            PreviewKind::Image(w, h) if *w > 0. => format!(" · {}×{} px", *w as u32, *h as u32),
            _ => String::new(),
        };
        let body = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(10.))
            .child(preview)
            .child(div().text_color(th.text_muted).text_size(px(12.)).child(format!("{}{dims}", q.info)))
            .child(div().text_color(th.text_muted).text_size(px(11.5)).child("Phím mũi tên: chuyển mục  ·  Phím cách / Esc: đóng  ·  Enter: mở"))
            .into_any_element();
        let (this, this2) = (cx.entity(), cx.entity());
        (
            q.name.clone(),
            body,
            vec![
                ui::dialog_button("dlg-open", "Mở", false, cx, move |_, w, cx| this.update(cx, |t, cx| t.run(Cmd::Open, w, cx))),
                ui::dialog_button("dlg-ok", "Đóng", true, cx, move |_, _, cx| this2.update(cx, |w, cx| w.close_dialog(cx))),
            ],
        )
    }
}

// ───────────────────────── Phân tích dung lượng ─────────────────────────

#[derive(Clone)]
pub(super) struct UsageRow {
    name: String,
    path: PathBuf,
    size: u64,
    is_dir: bool,
    /// Thư mục chưa tính xong.
    pending: bool,
}

#[derive(Default)]
pub(super) struct UsageData {
    rows: Vec<UsageRow>,
    pub done: bool,
    error: Option<String>,
}

pub(super) struct UsageState {
    dir: PathBuf,
    pub data: Arc<Mutex<UsageData>>,
    pub cancel: Arc<AtomicBool>,
    _task: Task<()>,
}

/// Tính dung lượng từng mục con trực tiếp của `dir`, cập nhật dần vào `data`.
pub(super) fn scan_usage(dir: &Path, data: &Mutex<UsageData>, cancel: &AtomicBool) {
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) => {
            let mut d = data.lock().unwrap();
            d.error = Some(e.to_string());
            d.done = true;
            return;
        }
    };
    let mut rows = Vec::new();
    for e in rd.flatten() {
        let Ok(md) = e.metadata() else { continue }; // không đi theo liên kết
        let is_dir = md.is_dir();
        rows.push(UsageRow {
            name: e.file_name().to_string_lossy().to_string(),
            path: e.path(),
            size: if is_dir { 0 } else { md.len() },
            is_dir,
            pending: is_dir,
        });
    }
    let dirs: Vec<PathBuf> = rows.iter().filter(|r| r.is_dir).map(|r| r.path.clone()).collect();
    data.lock().unwrap().rows = rows;
    use rayon::prelude::*;
    dirs.par_iter().for_each(|p| {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let (bytes, _, _) = fsmodel::dir_size(p, cancel);
        let mut d = data.lock().unwrap();
        if let Some(r) = d.rows.iter_mut().find(|r| r.path == *p) {
            r.size = bytes;
            r.pending = false;
        }
    });
    data.lock().unwrap().done = true;
}

impl MainWindow {
    pub(super) fn start_usage(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if let Some(Dialog::Usage(u)) = &self.dialog {
            u.cancel.store(true, Ordering::Relaxed);
        }
        let data = Arc::new(Mutex::new(UsageData::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let bg = cx.background_executor().spawn({
            let (dir, data, cancel) = (dir.clone(), data.clone(), cancel.clone());
            async move { scan_usage(&dir, &data, &cancel) }
        });
        let task = cx.spawn(async move |this, cx| {
            bg.await;
            let _ = this.update(cx, |_, cx| cx.notify());
        });
        self.dialog = Some(Dialog::Usage(UsageState { dir, data, cancel, _task: task }));
        self.ensure_ticker(cx);
        cx.notify();
    }

    pub(super) fn render_usage(&self, u: &UsageState, window: &mut Window, cx: &mut Context<Self>) -> DialogParts {
        let th = theme(cx).clone();
        let (mut rows, done, error) = {
            let d = u.data.lock().unwrap();
            (d.rows.clone(), d.done, d.error.clone())
        };
        rows.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
        let total: u64 = rows.iter().map(|r| r.size).sum();
        let biggest = rows.first().map(|r| r.size).unwrap_or(0).max(1);
        let count = rows.len();
        let max_h = (f32::from(window.bounds().size.height) * 0.55).max(180.);
        let mut list = div().id("usage-list").flex().flex_col().gap(px(1.)).w(px(640.)).max_h(px(max_h)).overflow_y_scroll();
        for (i, r) in rows.into_iter().take(200).enumerate() {
            let frac = r.size as f32 / biggest as f32;
            let pct = if total > 0 { r.size as f64 * 100. / total as f64 } else { 0. };
            let hover = th.hover_bg;
            let icon = if r.is_dir { icons::for_folder(th.icon_theme, &r.path, 16) } else { icons::lookup(th.icon_theme, "unknown", 16).unwrap_or_default() };
            let mut row = div()
                .id(("usage", i))
                .flex()
                .items_center()
                .gap(px(8.))
                .h(px(26.))
                .px(px(6.))
                .rounded(px(crate::theme::RADIUS))
                .child(ui::icon(icon, 16.))
                .child(div().flex_1().min_w_0().truncate().child(r.name.clone()))
                .child(
                    div()
                        .w(px(150.))
                        .h(px(6.))
                        .flex_none()
                        .rounded(px(3.))
                        .bg(th.border)
                        .child(div().h_full().rounded(px(3.)).w(px(150. * frac.clamp(0., 1.))).bg(if pct > 50. { th.danger } else { th.accent })),
                )
                .child(div().w(px(46.)).flex_none().text_right().text_color(th.text_muted).text_size(px(12.)).child(format!("{pct:.0}%")))
                .child(
                    div()
                        .w(px(84.))
                        .flex_none()
                        .text_right()
                        .child(if r.pending { "…".to_string() } else { fsmodel::format_size(r.size) }),
                );
            if r.is_dir {
                let path = r.path.clone();
                row = row
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, w, cx| this.run(Cmd::DiskUsage(path.clone()), w, cx)));
            }
            list = list.child(row);
        }
        let status = match (&error, done) {
            (Some(e), _) => format!("Không đọc được thư mục: {e}"),
            (None, false) => format!("Đang tính… tạm tính {} trong {count} mục", fsmodel::format_size(total)),
            (None, true) if count > 200 => format!("Tổng {} trong {count} mục (hiện 200 mục lớn nhất)", fsmodel::format_size(total)),
            (None, true) => format!("Tổng {} trong {count} mục", fsmodel::format_size(total)),
        };
        let body = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().text_color(th.text_muted).text_size(px(12.)).child(u.dir.to_string_lossy().to_string()))
            .child(div().font_weight(FontWeight::MEDIUM).child(status))
            .child(list)
            .child(div().text_color(th.text_muted).text_size(px(11.5)).child("Bấm vào một thư mục để xem bên trong nó."))
            .into_any_element();
        let (this, this2, this3) = (cx.entity(), cx.entity(), cx.entity());
        let dir = u.dir.clone();
        let mut buttons = Vec::new();
        if let Some(parent) = u.dir.parent().map(Path::to_path_buf) {
            buttons.push(ui::dialog_button("dlg-up", "Lên một cấp", false, cx, move |_, w, cx| {
                let parent = parent.clone();
                this3.update(cx, |t, cx| t.run(Cmd::DiskUsage(parent), w, cx))
            }));
        }
        buttons.push(ui::dialog_button("dlg-open", "Mở thư mục này", false, cx, move |_, w, cx| {
            let dir = dir.clone();
            this.update(cx, |t, cx| {
                t.close_dialog(cx);
                t.run(Cmd::Navigate(dir), w, cx)
            })
        }));
        buttons.push(ui::dialog_button("dlg-ok", "Đóng", true, cx, move |_, _, cx| this2.update(cx, |w, cx| w.close_dialog(cx))));
        (format!("Phân tích dung lượng — {}", display_name(&u.dir)), body, buttons)
    }
}

// ───────────────────────── Trùng tên khi chép / chuyển ─────────────────────────

/// Một mục nguồn bị trùng tên ở thư mục đích, kèm thông tin hai bên để so sánh.
pub(super) struct ConflictItem {
    pub src: PathBuf,
    dst: PathBuf,
    name: String,
    is_dir: bool,
    /// (kích thước, thời gian sửa) của nguồn và đích.
    src_info: (u64, i64),
    dst_info: (u64, i64),
    pub choice: ConflictPolicy,
}

fn size_mtime(p: &Path) -> (u64, i64) {
    std::fs::metadata(p)
        .map(|m| {
            let mtime = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
            (m.len(), mtime)
        })
        .unwrap_or((0, 0))
}

pub(super) fn conflict_items(sources: &[PathBuf], dest: &Path) -> Vec<ConflictItem> {
    sources
        .iter()
        .filter(|s| s.parent() != Some(dest))
        .filter_map(|s| {
            let name = s.file_name()?;
            let dst = dest.join(name);
            std::fs::symlink_metadata(&dst).ok()?;
            Some(ConflictItem {
                src: s.clone(),
                name: name.to_string_lossy().to_string(),
                is_dir: s.is_dir(),
                src_info: size_mtime(s),
                dst_info: size_mtime(&dst),
                dst,
                choice: ConflictPolicy::Rename,
            })
        })
        .collect()
}

fn is_picture(p: &Path) -> bool {
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp")
}

impl MainWindow {
    pub(super) fn render_conflict(&self, dest: &Path, items: &[ConflictItem], window: &mut Window, cx: &mut Context<Self>) -> DialogParts {
        let th = theme(cx).clone();
        const CHOICES: [(ConflictPolicy, &str); 3] =
            [(ConflictPolicy::Rename, "Giữ cả hai"), (ConflictPolicy::Overwrite, "Ghi đè"), (ConflictPolicy::Skip, "Bỏ qua")];
        // Nhóm ba nút chọn; `idx` = None là hàng "áp dụng cho tất cả".
        let seg = |row: usize, idx: Option<usize>, current: Option<ConflictPolicy>, cx: &mut Context<Self>| {
            let mut g = div().flex().flex_none().gap(px(4.));
            for (k, (policy, label)) in CHOICES.into_iter().enumerate() {
                let on = current == Some(policy);
                let hover = th.button_hover;
                let danger = on && policy == ConflictPolicy::Overwrite;
                g = g.child(
                    div()
                        .id(("conflict-choice", row * 3 + k))
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(crate::theme::RADIUS))
                        .border_1()
                        .cursor_pointer()
                        .text_size(px(12.))
                        .border_color(if danger { th.danger } else if on { th.accent } else { th.border_strong })
                        .when(on, |d| d.bg(th.sel_bg))
                        .hover(move |s| s.bg(hover))
                        .child(label)
                        .on_click(cx.listener(move |this, _, w, cx| this.run(Cmd::ConflictSet(idx, policy), w, cx))),
                );
            }
            g
        };
        let thumbs_ok = items.len() <= 12;
        let max_h = (f32::from(window.bounds().size.height) * 0.5).max(160.);
        let mut list = div().id("conflict-list").flex().flex_col().gap(px(8.)).w(px(660.)).max_h(px(max_h)).overflow_y_scroll();
        for (i, it) in items.iter().enumerate().take(300) {
            let side = |who: &str, info: (u64, i64), other: (u64, i64)| {
                let mut notes = Vec::new();
                if info.1 > other.1 {
                    notes.push("mới hơn");
                }
                if !it.is_dir && info.0 > other.0 {
                    notes.push("lớn hơn");
                }
                let size = if it.is_dir { String::new() } else { format!("{} · ", fsmodel::format_size(info.0)) };
                let note = if notes.is_empty() { String::new() } else { format!("  ({})", notes.join(", ")) };
                div()
                    .flex()
                    .gap(px(6.))
                    .text_size(px(12.))
                    .child(div().w(px(44.)).flex_none().text_color(th.text_muted).child(who.to_string()))
                    .child(div().child(format!("{size}{}", fsmodel::format_full_date(info.1))))
                    .child(div().text_color(th.accent).child(note))
            };
            let same = !it.is_dir && it.src_info == it.dst_info;
            let pictures = (thumbs_ok && !it.is_dir && is_picture(&it.src)).then(|| {
                let pic = |p: &Path| img(p.to_path_buf()).size(px(44.)).rounded(px(4.)).object_fit(gpui::ObjectFit::Cover);
                div().flex().flex_none().gap(px(4.)).child(pic(&it.src)).child(pic(&it.dst))
            });
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .p(px(8.))
                    .rounded(px(crate::theme::RADIUS))
                    .border_1()
                    .border_color(th.border)
                    .children(pictures)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(div().truncate().font_weight(FontWeight::MEDIUM).child(if it.is_dir { format!("{}/", it.name) } else { it.name.clone() }))
                            .child(side("Nguồn", it.src_info, it.dst_info))
                            .child(side("Đích", it.dst_info, it.src_info))
                            .children(same.then(|| div().text_size(px(12.)).text_color(th.text_muted).child("Hai file cùng kích thước và thời gian sửa."))),
                    )
                    .child(seg(i + 1, Some(i), Some(it.choice), cx)),
            );
        }
        let all_same = items.first().map(|f| f.choice).filter(|c| items.iter().all(|it| it.choice == *c));
        let count = |p: ConflictPolicy| items.iter().filter(|it| it.choice == p).count();
        let summary = format!(
            "Giữ cả hai: {} · Ghi đè: {} · Bỏ qua: {}",
            count(ConflictPolicy::Rename),
            count(ConflictPolicy::Overwrite),
            count(ConflictPolicy::Skip)
        );
        let body = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(format!("{} mục đã tồn tại trong \"{}\". Chọn cách xử lý cho từng mục:", items.len(), display_name(dest)))
            .children((items.len() > 1).then(|| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(div().flex_1().text_color(th.text_muted).child("Áp dụng cho tất cả:"))
                    .child(seg(0, None, all_same, cx))
            }))
            .child(list)
            .child(div().text_size(px(12.)).text_color(th.text_muted).child(summary))
            .into_any_element();
        let (this, this2) = (cx.entity(), cx.entity());
        (
            "Mục đã tồn tại".into(),
            body,
            vec![
                ui::dialog_button("dlg-apply", "Tiếp tục", true, cx, move |_, w, cx| this.update(cx, |t, cx| t.run(Cmd::ConflictApply, w, cx))),
                ui::dialog_button("dlg-cancel", "Huỷ", false, cx, move |_, _, cx| this2.update(cx, |w, cx| w.close_dialog(cx))),
            ],
        )
    }
}
