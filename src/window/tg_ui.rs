//! Phần Telegram drive của cửa sổ chính: đăng nhập bằng mã QR, cất phiên vào kho khoá của hệ điều
//! hành, tải lên / tải về / mở / xoá file trong Saved Messages.

use super::*;
use crate::tg::{self, Status};

/// Lệnh không áp dụng được cho thư mục ảo của Telegram drive (không có file thật trên đĩa).
pub(super) fn unsupported(cmd: &Cmd) -> bool {
    matches!(
        cmd,
        Cmd::Copy
            | Cmd::Cut
            | Cmd::CopyPath
            | Cmd::Duplicate
            | Cmd::Rename
            | Cmd::Restore
            | Cmd::Properties
            | Cmd::NewFolder
            | Cmd::NewFile
            | Cmd::OpenTerminal(None)
            | Cmd::OpenWith(_)
            | Cmd::Run(..)
            | Cmd::QuickLook
            | Cmd::DiskUsage(_)
            | Cmd::Search
            | Cmd::Git(_)
            | Cmd::Compress(..)
            | Cmd::AskCompressTo(_)
            | Cmd::CompressTo(..)
            | Cmd::Extract(..)
            | Cmd::ToggleTag(..)
            | Cmd::AskNewTag(_)
            | Cmd::Share(..)
            | Cmd::MoveToOther
    )
}

fn in_progress(s: &Status) -> bool {
    matches!(s, Status::Connecting | Status::Qr(_) | Status::Password { .. })
}

impl MainWindow {
    /// Vẽ lại / nạp lại mọi pane đang xem Telegram drive.
    fn refresh_tg_panes(&mut self, reload: bool, cx: &mut Context<Self>) {
        self.for_all_panes(cx, |p, cx| {
            if tg::is_path(&p.path) {
                if reload { p.reload(cx) } else { cx.notify() }
            }
        });
    }

    /// Chạy một tác vụ Telegram ở nền, có thanh tiến độ và nút huỷ; `done` chạy khi xong.
    fn tg_job<T: Send + 'static>(
        &mut self,
        label: String,
        cx: &mut Context<Self>,
        work: impl FnOnce(&AtomicBool, &Progress) -> T + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        let id = self.next_job;
        self.next_job += 1;
        let progress = Arc::new(Progress::default());
        let cancel = Arc::new(AtomicBool::new(false));
        self.jobs.push(Job { id, label, progress: progress.clone(), cancel: cancel.clone() });
        self.ensure_ticker(cx);
        let task = cx.background_executor().spawn(async move { work(&cancel, &progress) });
        self._tasks.push(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.jobs.retain(|j| j.id != id);
                done(this, result, cx);
                // Tải file có thể tạo khoá cho trung tâm dữ liệu khác: cất lại phiên nếu nó đổi.
                this.tg_persist(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Báo kết quả một tác vụ: lỗi (trừ "đã huỷ") hiện trong pane, còn lại hiện thông báo ngắn.
    fn tg_report(&mut self, ok: String, errors: Vec<String>, cx: &mut Context<Self>) {
        if errors.is_empty() {
            self.notify_msg(ok, cx);
        } else if errors.iter().any(|e| e == crate::copier::CANCELLED) {
            self.notify_msg("Đã huỷ", cx);
        } else {
            self.pane().update(cx, |p, cx| p.show_message(errors.join("\n"), true, cx));
        }
    }

    /// Cất phiên đăng nhập vào kho khoá của hệ điều hành nếu nó vừa thay đổi.
    fn tg_persist(&mut self, cx: &mut Context<Self>) {
        let Some(bytes) = tg::export() else { return };
        let save = crate::keystore::save(tg::SESSION_KEY, bytes, cx);
        self._tasks.push(cx.spawn(async move |this, cx| {
            if let Err(e) = save.await {
                let _ = this.update(cx, |this, cx| {
                    this.pane().update(cx, |p, cx| p.show_message(format!("{e}. Lần mở sau cần đăng nhập Telegram lại."), true, cx))
                });
            }
        }));
    }

    /// Pane báo cần đăng nhập: thử dùng lại phiên đã cất trong kho khoá.
    pub(super) fn tg_restore(&mut self, cx: &mut Context<Self>) {
        if tg::status() != Status::Unknown {
            return;
        }
        tg::set_status(Status::Restoring);
        let load = crate::keystore::load(tg::SESSION_KEY, cx);
        let executor = cx.background_executor().clone();
        self._tasks.push(cx.spawn(async move |this, cx| {
            let stored = load.await.ok().flatten();
            let restored = match stored {
                Some(bytes) => executor.spawn(async move { tg::restore(&bytes) }).await,
                None => {
                    tg::set_status(Status::SignedOut);
                    Ok(false)
                }
            };
            let _ = this.update(cx, |this, cx| {
                // Đăng nhập được thì nạp danh sách; mất mạng thì nạp lại để pane hiện lỗi.
                this.refresh_tg_panes(!matches!(restored, Ok(false)), cx);
            });
        }));
    }

    /// Bắt đầu đăng nhập bằng mã QR. Trạng thái từng bước nằm ở `tg::status()`, pane tự vẽ theo.
    pub(super) fn tg_sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if in_progress(&tg::status()) {
            return;
        }
        tg::set_status(Status::Connecting);
        self.refresh_tg_panes(false, cx);
        let login = cx.background_executor().spawn(async { tg::login() });
        self._tasks.push(cx.spawn(async move |this, cx| {
            let result = login.await;
            let _ = this.update(cx, |this, cx| {
                if matches!(this.dialog, Some(Dialog::Form(FormState { kind: FormKind::TgPassword, .. }))) {
                    this.dialog = None;
                }
                match result {
                    Ok(()) => {
                        this.tg_persist(cx);
                        this.notify_msg(format!("Đã đăng nhập Telegram: {}", tg::account()), cx);
                        this.refresh_tg_panes(true, cx);
                    }
                    Err(e) => {
                        this.refresh_tg_panes(false, cx);
                        if e != crate::copier::CANCELLED {
                            this.pane().update(cx, |p, cx| p.show_message(e, true, cx));
                        }
                    }
                }
            });
        }));
        // Trong lúc đăng nhập: vẽ lại pane khi trạng thái đổi (mã QR mới…) và mở hộp nhập mật khẩu
        // hai bước mỗi khi Telegram hỏi (lại).
        let handle = window.window_handle();
        let executor = cx.background_executor().clone();
        let mut seen_round = tg::password_round();
        let mut last = Status::Connecting;
        self._tasks.push(cx.spawn(async move |this, cx| {
            loop {
                executor.timer(Duration::from_millis(200)).await;
                let status = tg::status();
                let round = tg::password_round();
                let ask = matches!(status, Status::Password { .. }) && round != seen_round;
                seen_round = round;
                if status != last || ask {
                    last = status.clone();
                    let alive = cx.update_window(handle, |_, window, cx| {
                        this.update(cx, |this, cx| {
                            this.refresh_tg_panes(false, cx);
                            if ask {
                                this.tg_ask_password(window, cx);
                            }
                        })
                        .is_ok()
                    });
                    if !matches!(alive, Ok(true)) {
                        break;
                    }
                }
                if !in_progress(&status) {
                    break;
                }
            }
        }));
    }

    /// Mở hộp nhập mật khẩu xác minh hai bước.
    pub(super) fn tg_ask_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Status::Password { error, .. } = tg::status() {
            self.open_form(FormKind::TgPassword, vec![("Mật khẩu xác minh hai bước", String::new(), true)], window, cx);
            if let (Some(Dialog::Form(f)), Some(e)) = (&mut self.dialog, error) {
                f.error = Some(e);
            }
        }
    }

    pub(super) fn tg_cancel_sign_in(&mut self, cx: &mut Context<Self>) {
        tg::login_cancel().store(true, Ordering::Relaxed);
        if matches!(self.dialog, Some(Dialog::Form(FormState { kind: FormKind::TgPassword, .. }))) {
            self.dialog = None;
        }
        cx.notify();
    }

    /// Đăng xuất: huỷ phiên ở Telegram và xoá khỏi kho khoá.
    pub(super) fn tg_sign_out(&mut self, cx: &mut Context<Self>) {
        let delete = crate::keystore::delete(tg::SESSION_KEY, cx);
        let task = cx.background_executor().spawn(async move {
            tg::sign_out();
            delete.await;
        });
        self._tasks.push(cx.spawn(async move |this, cx| {
            task.await;
            let _ = this.update(cx, |this, cx| {
                this.notify_msg("Đã đăng xuất Telegram", cx);
                this.refresh_tg_panes(true, cx);
            });
        }));
    }

    /// Gửi các file cục bộ vào Saved Messages.
    pub(super) fn tg_upload(&mut self, sources: Vec<PathBuf>, cx: &mut Context<Self>) {
        if sources.iter().any(|p| tg::is_path(p)) {
            return;
        }
        let label = format!("Đang tải {} mục lên {}", sources.len(), tg::LABEL);
        self.tg_job(label, cx, move |cancel, prog| tg::upload(&sources, cancel, prog), |this, (done, errors), cx| {
            this.tg_report(format!("Đã tải {done} file lên {}", tg::LABEL), errors, cx);
            this.refresh_tg_panes(true, cx);
        });
    }

    /// Mở hộp chọn file (hoặc thư mục) của hệ thống rồi tải lên.
    pub(super) fn tg_pick_upload(&mut self, folders: bool, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(gpui::PathPromptOptions { files: !folders, directories: folders, multiple: true, prompt: Some("Tải lên".into()) });
        self._tasks.push(cx.spawn(async move |this, cx| {
            let result = picked.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(Ok(Some(paths))) if !paths.is_empty() => this.tg_upload(paths, cx),
                Ok(Err(e)) => {
                    let msg = format!("Không mở được hộp chọn file ({e}). Bạn có thể kéo-thả hoặc dán file vào đây.");
                    this.pane().update(cx, |p, cx| p.show_message(msg, true, cx));
                }
                _ => {}
            });
        }));
    }

    /// Tải các file trên Telegram drive về thư mục cục bộ `dest`.
    pub(super) fn tg_download(&mut self, paths: Vec<PathBuf>, dest: PathBuf, cx: &mut Context<Self>) {
        if tg::is_path(&dest) || paths.is_empty() {
            return;
        }
        let label = format!("Đang tải {} mục về \"{}\"", paths.len(), display_name(&dest));
        let dest2 = dest.clone();
        self.tg_job(label, cx, move |cancel, prog| tg::download(&paths, &dest, cancel, prog), move |this, (created, errors), cx| {
            this.tg_report(format!("Đã tải {} file về \"{}\"", created.len(), display_name(&dest2)), errors, cx);
            this.for_all_panes(cx, |p, cx| {
                if p.path == dest2 {
                    p.select_paths(created.clone(), cx);
                }
            });
        });
    }

    /// Tải các mục đang chọn về: `dest` cho sẵn, hoặc hỏi thư mục bằng hộp chọn của hệ thống.
    pub(super) fn tg_download_selected(&mut self, dest: Option<PathBuf>, cx: &mut Context<Self>) {
        let paths = self.pane().read(cx).selected_paths();
        if paths.is_empty() {
            return;
        }
        if let Some(dest) = dest {
            return self.tg_download(paths, dest, cx);
        }
        let picked = cx.prompt_for_paths(gpui::PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some("Tải về đây".into()) });
        self._tasks.push(cx.spawn(async move |this, cx| {
            let result = picked.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(Ok(Some(dirs))) if !dirs.is_empty() => this.tg_download(paths, dirs[0].clone(), cx),
                Ok(Err(e)) => {
                    let msg = format!("Không mở được hộp chọn thư mục ({e}). Bạn có thể kéo file sang một thư mục khác.");
                    this.pane().update(cx, |p, cx| p.show_message(msg, true, cx));
                }
                _ => {}
            });
        }));
    }

    /// Bấm đúp một file: tải về bộ nhớ đệm (nếu chưa có) rồi mở bằng ứng dụng mặc định.
    pub(super) fn tg_open(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let name = display_name(&path);
        self.tg_job(
            format!("Đang tải \"{name}\" để mở"),
            cx,
            move |cancel, prog| {
                let local = tg::fetch_cached(&path, cancel, prog)?;
                let mime = crate::mime::db().guess(&local, &name, 0, false).name;
                ops::open_or_run(&local, mime)
            },
            |this, result, cx| match result {
                Ok(None) => {}
                Ok(Some(msg)) => this.notify_msg(msg, cx),
                Err(e) if e == crate::copier::CANCELLED => this.notify_msg("Đã huỷ", cx),
                Err(e) => this.pane().update(cx, |p, cx| p.show_message(e, true, cx)),
            },
        );
    }

    /// Xoá file khỏi Saved Messages (không có thùng rác).
    pub(super) fn tg_remove(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.dialog = None;
        let task = cx.background_executor().spawn(async move { tg::remove(&paths) });
        self._tasks.push(cx.spawn(async move |this, cx| {
            let (n, errors) = task.await;
            let _ = this.update(cx, |this, cx| {
                this.tg_report(format!("Đã xoá {n} file khỏi {}", tg::LABEL), errors, cx);
                this.refresh_tg_panes(true, cx);
            });
        }));
    }

    fn tg_account_items(&self, cx: &App) -> Vec<MenuItem> {
        match tg::status() {
            Status::SignedIn => {
                let name = tg::account();
                let label = if name.is_empty() { "Đăng xuất Telegram".to_string() } else { format!("Đăng xuất ({name})") };
                vec![MenuItem::new(label, Some("application-exit"), Cmd::TgSignOut, cx)]
            }
            s if in_progress(&s) => vec![MenuItem::new("Huỷ đăng nhập", Some("process-stop"), Cmd::TgCancelSignIn, cx)],
            _ => vec![MenuItem::new("Đăng nhập bằng mã QR", Some("network-server"), Cmd::TgSignIn, cx)],
        }
    }

    /// Menu chuột phải trên vùng trống của Telegram drive.
    pub(super) fn tg_background_menu(&self, cx: &App) -> Vec<MenuItem> {
        if tg::status() != Status::SignedIn {
            return self.tg_account_items(cx);
        }
        let mut v = vec![
            MenuItem::new("Tải file lên…", Some("upload"), Cmd::TgUpload(false), cx),
            MenuItem::new("Tải thư mục lên…", Some("upload"), Cmd::TgUpload(true), cx),
            MenuItem::new("Dán", Some("edit-paste"), Cmd::Paste, cx).key("Ctrl+V"),
            MenuItem::sep(),
            MenuItem::new("Tải lại", Some("view-refresh"), Cmd::Reload, cx).key("F5"),
            MenuItem::sub("Sắp xếp theo", Some("view-sort"), self.sort_menu(cx), cx),
            MenuItem::sub("Chế độ xem", Some("view-list-icons"), self.view_menu(cx), cx),
            MenuItem::sep(),
        ];
        v.extend(self.tg_account_items(cx));
        v
    }

    /// Menu chuột phải trên các file đang chọn trong Telegram drive.
    pub(super) fn tg_item_menu(&self, cx: &App) -> Vec<MenuItem> {
        let mut v = Vec::new();
        if self.pane().read(cx).selected_entries().len() == 1 {
            v.push(MenuItem::new("Mở", Some("document-open"), Cmd::Open, cx));
        }
        if let Some(dir) = places::user_dir("DOWNLOAD").filter(|d| d.is_dir()) {
            v.push(MenuItem::new(format!("Tải về \"{}\"", display_name(&dir)), Some("download"), Cmd::TgDownload(Some(dir)), cx));
        }
        v.push(MenuItem::new("Tải về thư mục khác…", Some("download"), Cmd::TgDownload(None), cx));
        v.push(MenuItem::sep());
        v.push(MenuItem::new("Xoá khỏi Telegram", Some("edit-delete"), Cmd::Delete, cx).key("Del"));
        v
    }

    /// Menu chuột phải trên mục "Telegram drive" ở thanh bên.
    pub(super) fn tg_place_menu(&self, cx: &App) -> Vec<MenuItem> {
        let mut v = vec![MenuItem::new("Mở trong thẻ mới", Some("tab-new"), Cmd::OpenInNewTab(tg::root()), cx), MenuItem::sep()];
        v.extend(self.tg_account_items(cx));
        v
    }
}
