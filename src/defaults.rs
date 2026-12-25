//! Đặt / bỏ KDE Files làm trình quản lý file mặc định của người dùng
//! (`kde-files --set-default`, `--unset-default`, hoặc mục trong menu ☰).
//!
//! Gói .deb/.rpm không làm được việc này: mặc định là lựa chọn của từng người dùng, và file dịch vụ
//! D-Bus `org.freedesktop.FileManager1` ở mức hệ thống trùng tên với file của Nautilus. Nên mọi thứ
//! ghi vào thư mục nhà, kèm bản sao lưu để `--unset-default` khôi phục đúng như cũ:
//!
//! 1. `inode/directory` → `kde-files.desktop` trong `~/.config/mimeapps.list` (và các file
//!    `<desktop>-mimeapps.list` nếu chúng đang ghi đè mục này).
//! 2. Autostart `kde-files --daemon` lúc đăng nhập: mở thư mục tức thì + giữ tên D-Bus.
//! 3. File kích hoạt D-Bus `org.freedesktop.FileManager1` trong `~/.local/share/dbus-1/services`:
//!    "Mở thư mục chứa" của Firefox/Chrome/VS Code… gọi tới KDE Files.
//! 4. GNOME/Ubuntu: thay "Files" (Nautilus) trên Dock bằng KDE Files.

use std::path::{Path, PathBuf};

use crate::places::{config_home, data_home};

pub const DESKTOP_ID: &str = "kde-files.desktop";
const MIME: &str = "inode/directory";
const NAUTILUS_ID: &str = "org.gnome.Nautilus.desktop";
/// Dấu nhận biết file do KDE Files tạo (chỉ xoá file có dấu này).
const MARK: &str = "X-KDE-Files-Generated=true";

fn backup_path() -> PathBuf {
    config_home().join("kde-files/default-backup.conf")
}
fn autostart_path() -> PathBuf {
    config_home().join("autostart/kde-files-daemon.desktop")
}
fn dbus_service_path() -> PathBuf {
    data_home().join("dbus-1/services/org.freedesktop.FileManager1.service")
}
fn user_desktop_path() -> PathBuf {
    data_home().join("applications").join(DESKTOP_ID)
}

/// Các file mimeapps.list của người dùng theo thứ tự ưu tiên của chuẩn: `<desktop>-mimeapps.list`
/// trước, `mimeapps.list` cuối.
fn mimeapps_files() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .filter(|d| !d.is_empty())
        .map(|d| config_home().join(format!("{}-mimeapps.list", d.to_lowercase())))
        .collect();
    v.push(config_home().join("mimeapps.list"));
    v
}

// ───────────────────────── mimeapps.list ─────────────────────────

/// Đặt ứng dụng mặc định cho một loại MIME: ghi `mimeapps.list` của người dùng, và cả
/// `<desktop>-mimeapps.list` nếu file đó đang có khoá này (vì nó được ưu tiên hơn).
pub fn set_default_app(mime: &str, desktop_id: &str) -> Result<(), String> {
    let files = mimeapps_files();
    let last = files.len().saturating_sub(1);
    for (i, f) in files.iter().enumerate() {
        let text = std::fs::read_to_string(f).unwrap_or_default();
        if i != last && ini_get(&text, mime).is_none() {
            continue;
        }
        if let Some(dir) = f.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(f, ini_set(&text, mime, Some(desktop_id))).map_err(|e| format!("{}: {e}", f.display()))?;
    }
    Ok(())
}

/// Giá trị của `key` trong nhóm `[Default Applications]`.
fn ini_get(text: &str, key: &str) -> Option<String> {
    let mut in_group = false;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_group = t == "[Default Applications]";
        } else if in_group {
            if let Some((k, v)) = t.split_once('=') {
                if k.trim() == key {
                    return Some(v.trim().to_string());
                }
            }
        }
    }
    None
}

/// Đặt (`Some`) hoặc xoá (`None`) `key` trong `[Default Applications]`, giữ nguyên phần còn lại.
fn ini_set(text: &str, key: &str, value: Option<&str>) -> String {
    let mut out: Vec<String> = Vec::new();
    let (mut in_group, mut seen_group, mut done) = (false, false, false);
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            if in_group && !done {
                if let Some(v) = value {
                    out.push(format!("{key}={v}"));
                }
                done = true;
            }
            in_group = t == "[Default Applications]";
            seen_group |= in_group;
            out.push(line.to_string());
            continue;
        }
        if in_group && t.split_once('=').is_some_and(|(k, _)| k.trim() == key) {
            if !done {
                if let Some(v) = value {
                    out.push(format!("{key}={v}"));
                }
                done = true;
            }
            continue;
        }
        out.push(line.to_string());
    }
    if !done {
        if let Some(v) = value {
            if !seen_group {
                if out.last().is_some_and(|l| !l.trim().is_empty()) {
                    out.push(String::new());
                }
                out.push("[Default Applications]".into());
            }
            out.push(format!("{key}={v}"));
        }
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
}

/// KDE Files có đang là ứng dụng mặc định cho thư mục không (theo file người dùng ưu tiên nhất).
pub fn is_default() -> bool {
    for f in mimeapps_files() {
        if let Some(v) = std::fs::read_to_string(&f).ok().and_then(|t| ini_get(&t, MIME)) {
            return v.split(';').find(|s| !s.is_empty()) == Some(DESKTOP_ID);
        }
    }
    false
}

/// Người dùng đã đặt làm mặc định và vẫn giữ mục tự chạy nền (do KDE Files tạo)?
pub fn background_enabled() -> bool {
    cfg!(target_os = "linux") && std::fs::read_to_string(autostart_path()).is_ok_and(|t| t.contains(MARK))
}

// ───────────────────────── Sao lưu ─────────────────────────

#[derive(Default)]
struct Backup {
    /// (file mimeapps, giá trị cũ của inode/directory — None = không có dòng nào).
    mime: Vec<(PathBuf, Option<String>)>,
    dock_replaced: bool,
    created_desktop: bool,
}

impl Backup {
    fn load() -> Option<Self> {
        let text = std::fs::read_to_string(backup_path()).ok()?;
        let mut b = Backup::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k {
                "mime" => {
                    let (file, old) = v.split_once('\t').unwrap_or((v, ""));
                    b.mime.push((PathBuf::from(file), (!old.is_empty()).then(|| old.to_string())));
                }
                "dock_replaced" => b.dock_replaced = v == "true",
                "created_desktop" => b.created_desktop = v == "true",
                _ => {}
            }
        }
        Some(b)
    }

    fn save(&self) -> std::io::Result<()> {
        let mut s = String::from("# Trạng thái trước khi đặt KDE Files làm mặc định (dùng cho --unset-default).\n");
        for (f, old) in &self.mime {
            s.push_str(&format!("mime={}\t{}\n", f.display(), old.as_deref().unwrap_or("")));
        }
        s.push_str(&format!("dock_replaced={}\ncreated_desktop={}\n", self.dock_replaced, self.created_desktop));
        write_file(&backup_path(), &s)
    }
}

fn write_file(p: &Path, content: &str) -> std::io::Result<()> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(p, content)
}

/// Chỉ xoá file do KDE Files tạo.
fn remove_ours(p: &Path) -> bool {
    match std::fs::read_to_string(p) {
        Ok(t) if t.contains(MARK) => std::fs::remove_file(p).is_ok(),
        _ => false,
    }
}

// ───────────────────────── Đặt / bỏ mặc định ─────────────────────────

/// File .desktop của KDE Files đã được cài ở đâu đó trong XDG_DATA_DIRS / XDG_DATA_HOME chưa.
fn desktop_installed() -> bool {
    let dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    std::iter::once(data_home())
        .chain(dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from))
        .any(|d| d.join("applications").join(DESKTOP_ID).is_file())
}

fn exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("kde-files"))
}

/// Đặt KDE Files làm mặc định. Trả về các dòng báo cáo cho người dùng.
pub fn set_default() -> Result<Vec<String>, String> {
    if !cfg!(target_os = "linux") {
        return Err("Chỉ hỗ trợ Linux.".into());
    }
    let exe = exe();
    let exe_s = exe.display().to_string();
    let mut report = Vec::new();
    // Giữ bản sao lưu gốc nếu đặt lại lần nữa.
    let first_time = Backup::load().is_none();
    let mut backup = Backup::load().unwrap_or_default();

    // 0. Chạy từ bản build chưa cài: tạo file .desktop cho người dùng.
    if !desktop_installed() {
        let content = format!(
            "[Desktop Entry]\nType=Application\nName=KDE Files\nGenericName=File Manager\nGenericName[vi]=Trình quản lý file\n\
             Exec={exe_s} %U\nIcon=kde-files\nTerminal=false\nStartupWMClass=kde-files\nMimeType=inode/directory;\n\
             Categories=System;FileTools;FileManager;Utility;Core;\n{MARK}\n"
        );
        write_file(&user_desktop_path(), &content).map_err(|e| format!("Không tạo được {}: {e}", user_desktop_path().display()))?;
        if first_time {
            backup.created_desktop = true;
        }
        report.push(format!("✓ Đã tạo {}", user_desktop_path().display()));
    }

    // 1. Mặc định cho thư mục.
    for f in mimeapps_files() {
        let text = std::fs::read_to_string(&f).unwrap_or_default();
        let old = ini_get(&text, MIME);
        let is_main = f.file_name().is_some_and(|n| n == "mimeapps.list");
        // File theo desktop chỉ sửa khi nó đang ghi đè mục này.
        if !is_main && old.is_none() {
            continue;
        }
        if first_time && !backup.mime.iter().any(|(p, _)| *p == f) {
            backup.mime.push((f.clone(), old.clone()));
        }
        write_file(&f, &ini_set(&text, MIME, Some(&format!("{DESKTOP_ID};")))).map_err(|e| format!("Không ghi được {}: {e}", f.display()))?;
    }
    report.push("✓ Thư mục được mở bằng KDE Files".into());

    // 2. Autostart chạy nền.
    let autostart = format!(
        "[Desktop Entry]\nType=Application\nName=KDE Files (chạy nền)\n\
         Comment=Giữ KDE Files chạy nền để mở thư mục tức thì và nhận \"Mở thư mục chứa\"\n\
         Exec={exe_s} --daemon\nIcon=kde-files\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n{MARK}\n"
    );
    write_file(&autostart_path(), &autostart).map_err(|e| e.to_string())?;
    report.push("✓ Tự chạy nền khi đăng nhập".into());

    // 3. Kích hoạt D-Bus FileManager1.
    let service = format!("[D-BUS Service]\nName=org.freedesktop.FileManager1\nExec={exe_s} --daemon\n# {MARK}\n");
    write_file(&dbus_service_path(), &service).map_err(|e| e.to_string())?;
    report.push("✓ \"Mở thư mục chứa\" (Firefox, Chrome, VS Code…) dùng KDE Files".into());

    // 4. Dock GNOME.
    match dock::replace(NAUTILUS_ID, DESKTOP_ID) {
        Some(true) => {
            if first_time {
                backup.dock_replaced = true;
            }
            report.push("✓ Đã thay \"Files\" trên Dock bằng KDE Files".into());
        }
        Some(false) => {}
        None => report.push("• Hãy tự ghim KDE Files vào thanh tác vụ/Dock của môi trường desktop".into()),
    }

    backup.save().map_err(|e| e.to_string())?;

    // Ai đang giữ tên D-Bus?
    match dbus_owner_comm().as_deref() {
        Some("nautilus") => report.push(
            "! Nautilus đang chạy và giữ \"Mở thư mục chứa\". KDE Files sẽ nhận lại khi Nautilus thoát: \
             chạy `nautilus -q` (đóng các cửa sổ Nautilus) hoặc đăng nhập lại."
                .into(),
        ),
        _ => {}
    }
    if !crate::single::supported() && std::env::var_os("WAYLAND_DISPLAY").is_some() {
        report.push("! Đang dùng Wayland: chế độ chạy nền chỉ hoạt động trên X11 — mở thư mục sẽ chậm hơn một chút.".into());
    }
    Ok(report)
}

/// Bỏ KDE Files làm mặc định, khôi phục trạng thái trước đó.
pub fn unset_default() -> Result<Vec<String>, String> {
    let mut report = Vec::new();
    let backup = Backup::load();
    let b = backup.as_ref();

    // 1. mimeapps.list: trả giá trị cũ; không có bản sao lưu thì chỉ gỡ dòng trỏ tới KDE Files.
    let entries: Vec<(PathBuf, Option<String>)> = match b {
        Some(b) => b.mime.clone(),
        None => mimeapps_files().into_iter().map(|f| (f, None)).collect(),
    };
    for (f, old) in entries {
        let Ok(text) = std::fs::read_to_string(&f) else { continue };
        let cur = ini_get(&text, MIME);
        // Người dùng đã tự đổi sang ứng dụng khác sau đó: để yên.
        if !cur.as_deref().is_some_and(|v| v.contains(DESKTOP_ID)) {
            continue;
        }
        write_file(&f, &ini_set(&text, MIME, old.as_deref())).map_err(|e| e.to_string())?;
    }
    report.push("✓ Thư mục được mở lại bằng ứng dụng trước đây".into());

    if remove_ours(&autostart_path()) {
        report.push("✓ Bỏ tự chạy nền khi đăng nhập".into());
    }
    if remove_ours(&dbus_service_path()) {
        report.push("✓ Trả \"Mở thư mục chứa\" cho trình quản lý file của hệ thống".into());
    }
    if b.is_some_and(|b| b.dock_replaced) && dock::replace(DESKTOP_ID, NAUTILUS_ID) == Some(true) {
        report.push("✓ Đưa \"Files\" trở lại Dock".into());
    }
    if b.is_some_and(|b| b.created_desktop) {
        remove_ours(&user_desktop_path());
    }
    let _ = std::fs::remove_file(backup_path());
    if dbus_owner_comm().as_deref() == Some("kde-files") {
        report.push("• KDE Files đang chạy nền vẫn giữ \"Mở thư mục chứa\" tới khi thoát (`kde-files --quit`) hoặc đăng nhập lại.".into());
    }
    Ok(report)
}

/// Tên process đang giữ `org.freedesktop.FileManager1` trên session bus.
#[cfg(target_os = "linux")]
pub fn dbus_owner_comm() -> Option<String> {
    let conn = zbus::blocking::Connection::session().ok()?;
    let proxy = zbus::blocking::fdo::DBusProxy::new(&conn).ok()?;
    let name = zbus::names::BusName::try_from("org.freedesktop.FileManager1").ok()?;
    let pid = proxy.get_connection_unix_process_id(name).ok()?;
    Some(std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?.trim().to_string())
}

#[cfg(not(target_os = "linux"))]
pub fn dbus_owner_comm() -> Option<String> {
    None
}

/// Dock của GNOME/Ubuntu (`org.gnome.shell favorite-apps`).
mod dock {
    use std::process::Command;

    /// Tách danh sách GVariant `['a.desktop', 'b.desktop']` / `@as []`.
    pub fn parse(s: &str) -> Vec<String> {
        s.split('\'').skip(1).step_by(2).map(str::to_string).collect()
    }

    pub fn format(items: &[String]) -> String {
        format!("[{}]", items.iter().map(|i| format!("'{i}'")).collect::<Vec<_>>().join(", "))
    }

    /// Thay `from` bằng `to` (giữ vị trí; nếu `to` đã có thì chỉ bỏ `from`).
    /// `None` = không phải GNOME / không có gsettings; `Some(false)` = không có gì để đổi.
    pub fn replace(from: &str, to: &str) -> Option<bool> {
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_lowercase();
        if !(desktop.contains("gnome") || desktop.contains("ubuntu") || desktop.contains("unity")) {
            return None;
        }
        let out = Command::new("gsettings").args(["get", "org.gnome.shell", "favorite-apps"]).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let mut items = parse(&String::from_utf8_lossy(&out.stdout));
        let Some(pos) = items.iter().position(|i| i == from) else { return Some(false) };
        if items.iter().any(|i| i == to) {
            items.remove(pos);
        } else {
            items[pos] = to.to_string();
        }
        let ok = Command::new("gsettings")
            .args(["set", "org.gnome.shell", "favorite-apps", &format(&items)])
            .status()
            .is_ok_and(|s| s.success());
        Some(ok)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ini_roundtrip() {
        let src = "[Added Associations]\ninode/directory=a.desktop;\n\n[Default Applications]\ntext/plain=gedit.desktop\ninode/directory=org.gnome.Nautilus.desktop\nimage/png=eog.desktop\n";
        let set = ini_set(src, MIME, Some("kde-files.desktop;"));
        assert_eq!(ini_get(&set, MIME).as_deref(), Some("kde-files.desktop;"));
        // Nhóm khác không bị đụng tới, các khoá khác giữ nguyên.
        assert!(set.contains("[Added Associations]\ninode/directory=a.desktop;"));
        assert!(set.contains("text/plain=gedit.desktop") && set.contains("image/png=eog.desktop"));
        let back = ini_set(&set, MIME, Some("org.gnome.Nautilus.desktop"));
        assert_eq!(back, src);
        let removed = ini_set(&set, MIME, None);
        assert_eq!(ini_get(&removed, MIME), None);
        assert!(removed.contains("text/plain=gedit.desktop"));
    }

    #[test]
    fn ini_creates_group() {
        let set = ini_set("", MIME, Some("kde-files.desktop;"));
        assert_eq!(set, "[Default Applications]\ninode/directory=kde-files.desktop;\n");
        let set = ini_set("[Added Associations]\nx=y\n", MIME, Some("k;"));
        assert_eq!(set, "[Added Associations]\nx=y\n\n[Default Applications]\ninode/directory=k;\n");
    }

    #[test]
    fn dock_list() {
        let v = dock::parse("['org.gnome.Nautilus.desktop', 'firefox.desktop']\n");
        assert_eq!(v, vec!["org.gnome.Nautilus.desktop", "firefox.desktop"]);
        assert_eq!(dock::format(&v), "['org.gnome.Nautilus.desktop', 'firefox.desktop']");
        assert!(dock::parse("@as []").is_empty());
    }
}
