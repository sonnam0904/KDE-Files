//! Chia sẻ (menu "Share" của Dolphin/Purpose). Chỉ liệt kê dịch vụ thực sự có trên máy:
//! - Email: `xdg-email --attach` (mở trình thư mặc định, vd. Thunderbird)
//! - Telegram Desktop: `-sendpath` (mở hộp chọn cuộc trò chuyện)
//! - KDE Connect: `kdeconnect-cli --share` tới từng thiết bị đang kết nối
//! - Bluetooth: `bluetooth-sendto` (GNOME) hoặc `bluedevil-sendfile` (KDE)

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Email,
    Telegram(PathBuf),
    KdeConnect { id: String, name: String },
    Bluetooth(&'static str),
}

impl Target {
    pub fn label(&self) -> String {
        match self {
            Target::Email => "Gửi qua email…".into(),
            Target::Telegram(_) => "Gửi qua Telegram…".into(),
            Target::KdeConnect { name, .. } => format!("Gửi tới \"{name}\" qua KDE Connect"),
            Target::Bluetooth(_) => "Gửi qua Bluetooth…".into(),
        }
    }

    /// Tên icon (thử lần lượt).
    pub fn icons(&self) -> &'static [&'static str] {
        match self {
            Target::Email => &["mail-message-new", "internet-mail", "mail-send"],
            Target::Telegram(_) => &["telegram", "org.telegram.desktop", "telegram-desktop", "send-to-symbolic"],
            Target::KdeConnect { .. } => &["kdeconnect", "smartphone", "phone"],
            Target::Bluetooth(_) => &["preferences-system-bluetooth", "bluetooth", "network-bluetooth"],
        }
    }
}

fn which(bin: &str) -> Option<PathBuf> {
    if bin.starts_with('/') {
        return Path::new(bin).is_file().then(|| PathBuf::from(bin));
    }
    std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join(bin)).find(|f| f.is_file()))
}

/// Tìm Telegram Desktop: trong PATH, rồi trong các file .desktop (bản tải tay, flatpak…).
fn find_telegram() -> Option<PathBuf> {
    for b in ["telegram-desktop", "Telegram", "telegram"] {
        if let Some(p) = which(b) {
            return Some(p);
        }
    }
    let mut dirs = vec![crate::places::data_home().join("applications"), PathBuf::from("/usr/share/applications"), PathBuf::from("/usr/local/share/applications")];
    dirs.push(PathBuf::from("/var/lib/flatpak/exports/share/applications"));
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(s) = std::fs::read_to_string(e.path()) else { continue };
            if !s.lines().any(|l| l.starts_with("Name=") && l.to_lowercase().contains("telegram")) {
                continue;
            }
            for l in s.lines().filter_map(|l| l.strip_prefix("Exec=")) {
                if l.contains("-quit") {
                    continue;
                }
                // Exec='/đường dẫn có dấu cách/Telegram' -- %u
                let bin = if let Some(rest) = l.strip_prefix('\'') {
                    rest.split('\'').next().unwrap_or("")
                } else if let Some(rest) = l.strip_prefix('"') {
                    rest.split('"').next().unwrap_or("")
                } else {
                    l.split_whitespace().next().unwrap_or("")
                };
                if let Some(p) = which(bin) {
                    return Some(p);
                }
            }
        }
    }
    None
}

fn kdeconnect_devices() -> Vec<(String, String)> {
    if which("kdeconnect-cli").is_none() {
        return Vec::new();
    }
    let Ok(o) = Command::new("kdeconnect-cli").args(["-a", "--id-name-only"]).output() else { return Vec::new() };
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter_map(|l| l.split_once(' ').map(|(id, name)| (id.to_string(), name.to_string())))
        .collect()
}

/// Dịch vụ cố định (tra một lần); thiết bị KDE Connect tra mỗi lần mở menu vì thay đổi liên tục.
pub fn targets() -> Vec<Target> {
    static FIXED: OnceLock<Vec<Target>> = OnceLock::new();
    let mut v = FIXED
        .get_or_init(|| {
            let mut v = Vec::new();
            if which("xdg-email").is_some() {
                v.push(Target::Email);
            }
            if let Some(t) = find_telegram() {
                v.push(Target::Telegram(t));
            }
            if which("bluetooth-sendto").is_some() {
                v.push(Target::Bluetooth("bluetooth-sendto"));
            } else if which("bluedevil-sendfile").is_some() {
                v.push(Target::Bluetooth("bluedevil-sendfile"));
            }
            v
        })
        .clone();
    for (id, name) in kdeconnect_devices() {
        v.insert(v.len().min(2), Target::KdeConnect { id, name });
    }
    v
}

/// Nạp trước danh sách (gọi lúc khởi động trên luồng nền).
pub fn warm() {
    std::thread::spawn(|| {
        let _ = targets();
    });
}

fn spawn(mut c: Command) -> Result<(), String> {
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    c.spawn().map(|_| ()).map_err(|e| e.to_string())
}

pub fn share(target: &Target, files: &[PathBuf]) -> Result<(), String> {
    if files.is_empty() {
        return Err("Chưa chọn file".into());
    }
    if files.iter().any(|f| f.is_dir()) {
        return Err("Chỉ chia sẻ được file (hãy nén thư mục trước — menu Nén)".into());
    }
    match target {
        Target::Email => {
            let mut c = Command::new("xdg-email");
            for f in files {
                c.arg("--attach").arg(f);
            }
            spawn(c)
        }
        Target::Telegram(bin) => {
            let mut c = Command::new(bin);
            for f in files {
                c.arg("-sendpath").arg(f);
            }
            spawn(c)
        }
        Target::KdeConnect { id, .. } => {
            for f in files {
                let st = Command::new("kdeconnect-cli").args(["-d", id, "--share"]).arg(f).status().map_err(|e| e.to_string())?;
                if !st.success() {
                    return Err(format!("KDE Connect không gửi được {}", f.display()));
                }
            }
            Ok(())
        }
        Target::Bluetooth(bin) => {
            let mut c = Command::new(bin);
            c.args(files);
            spawn(c)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_installed_targets_and_rejects_folders() {
        let t = targets();
        // Trên máy phát triển: xdg-email + Telegram + bluetooth-sendto đều có.
        eprintln!("share targets: {t:?}");
        if which("xdg-email").is_some() {
            assert!(t.contains(&Target::Email));
        }
        assert!(share(&Target::Email, &[]).is_err());
        assert!(share(&Target::Email, &[std::env::temp_dir()]).is_err(), "thư mục không chia sẻ trực tiếp");
    }
}
