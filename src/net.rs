//! Kết nối máy chủ (SFTP, SMB, FTP, WebDAV…) qua GVfs: `gio mount <địa chỉ>`. Sau khi gắn, nội dung
//! hiện ra dưới `/run/user/<uid>/gvfs/…` nên duyệt được như thư mục thường.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub enum MountError {
    /// Máy chủ SSH chưa từng gặp: cần người dùng xác nhận dấu vân tay (nội dung câu hỏi của gio).
    HostKey(String),
    Other(String),
}

/// Thư mục gốc nơi GVfs gắn các máy chủ.
pub fn gvfs_root() -> PathBuf {
    PathBuf::from("/run/user").join(crate::sys::current_uid().to_string()).join("gvfs")
}

/// Tên dễ đọc của điểm gắn `path` (thư mục con trực tiếp của `gvfs_root`), ví dụ `son@10.0.0.5`.
pub fn mount_label(path: &Path) -> Option<String> {
    if path.parent()? != gvfs_root() {
        return None;
    }
    label_of(path.file_name()?.to_str()?)
}

/// `sftp:host=10.0.0.5,user=son` → `son@10.0.0.5`; `smb-share:server=nas,share=chung` → `nas/chung`.
/// `None` nếu tên không theo dạng GVfs có máy chủ.
fn label_of(name: &str) -> Option<String> {
    let (_, spec) = name.split_once(':')?;
    let get = |key: &str| {
        spec.split(',')
            .filter_map(|kv| kv.split_once('='))
            .find(|(k, v)| *k == key && !v.is_empty())
            .map(|(_, v)| percent_decode(v))
    };
    let mut out = get("host").or_else(|| get("server"))?;
    if let Some(user) = get("user") {
        out = format!("{user}@{out}");
    }
    if let Some(port) = get("port") {
        out = format!("{out}:{port}");
    }
    if let Some(dir) = get("share").or_else(|| get("prefix")) {
        let dir = dir.trim_matches('/');
        if !dir.is_empty() {
            out = format!("{out}/{dir}");
        }
    }
    Some(out)
}

/// Giải mã `%XX` (GVfs mã hoá ký tự đặc biệt trong tên điểm gắn).
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |j: usize| b.get(j).and_then(|c| (*c as char).to_digit(16));
        if let (b'%', Some(h), Some(l)) = (b[i], hex(i + 1), hex(i + 2)) {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Thêm `sftp://` nếu người dùng chỉ gõ `user@host`; cắt khoảng trắng.
pub fn normalize(addr: &str) -> Result<String, String> {
    let a = addr.trim();
    if a.is_empty() || a.starts_with('-') || a.contains(char::is_whitespace) {
        return Err("Địa chỉ không hợp lệ".into());
    }
    let uri = if a.contains("://") { a.to_string() } else { format!("sftp://{a}") };
    let (_, host, _) = split(&uri).ok_or("Địa chỉ không hợp lệ")?;
    if host.is_empty() {
        return Err("Thiếu tên máy chủ".into());
    }
    Ok(uri)
}

/// Tách `scheme://[user@]host[:port]/path` → (scheme, host, path).
pub fn split(uri: &str) -> Option<(&str, &str, &str)> {
    let (scheme, rest) = uri.split_once("://")?;
    let (auth, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let host = auth.rsplit('@').next().unwrap_or(auth);
    let host = if host.starts_with('[') { host } else { host.split(':').next().unwrap_or(host) };
    Some((scheme, host, path))
}

/// Địa chỉ có ghi tên đăng nhập (`sftp://ten@may-chu`)?
fn has_user(uri: &str) -> bool {
    let rest = uri.split_once("://").map(|x| x.1).unwrap_or(uri);
    rest.split('/').next().unwrap_or("").contains('@')
}

fn list_mounts() -> Vec<String> {
    std::fs::read_dir(gvfs_root())
        .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default()
}

/// Thư mục cục bộ ứng với `uri` trong số các điểm gắn GVfs (`before` = danh sách trước khi gắn).
fn local_path(uri: &str, before: &[String]) -> PathBuf {
    let root = gvfs_root();
    let Some((scheme, host, path)) = split(uri) else { return root };
    let now = list_mounts();
    let by_host = |n: &&String| n.contains(&format!("host={host}")) || n.contains(&format!("server={host}"));
    let found = now.iter().find(|n| !before.contains(n)).or_else(|| now.iter().find(by_host));
    let Some(name) = found else { return root };
    let base = root.join(name);
    // SMB: phần đầu của đường dẫn là tên share (đã nằm trong tên điểm gắn).
    let rel = if scheme == "smb" { path.trim_start_matches('/').split_once('/').map(|x| x.1).unwrap_or("") } else { path.trim_start_matches('/') };
    let full = base.join(rel);
    if full.is_dir() { full } else { base }
}

/// Gắn `uri`. `password` gửi khi gio hỏi; `accept_host` = chấp nhận máy chủ SSH chưa biết.
pub fn mount(uri: &str, password: &str, accept_host: bool) -> Result<PathBuf, MountError> {
    let other = |s: String| MountError::Other(s);
    let before = list_mounts();
    // Không mật khẩu và không ghi tên đăng nhập → đăng nhập ẩn danh nếu máy chủ cho phép
    // (gio bỏ qua cờ này khi máy chủ không hỗ trợ ẩn danh, ví dụ SFTP dùng khoá SSH).
    let mut cmd = Command::new("gio");
    cmd.arg("mount");
    if password.is_empty() && !has_user(uri) {
        cmd.arg("--anonymous");
    }
    let mut child = cmd
        .arg("--")
        .arg(uri)
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| other(format!("Không chạy được gio (cần gói gvfs): {e}")))?;
    let mut stdin = child.stdin.take().ok_or_else(|| other("Không mở được stdin của gio".into()))?;
    let mut stdout = child.stdout.take().ok_or_else(|| other("Không đọc được đầu ra của gio".into()))?;
    let mut stderr = child.stderr.take().ok_or_else(|| other("Không đọc được đầu ra của gio".into()))?;
    // Lời nhắc của gio không kết thúc bằng xuống dòng → đọc từng byte ở luồng riêng.
    let (tx, rx) = std::sync::mpsc::channel::<u8>();
    std::thread::spawn(move || {
        let mut b = [0u8; 1];
        while let Ok(1) = stdout.read(&mut b) {
            if tx.send(b[0]).is_err() {
                break;
            }
        }
    });
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let started = Instant::now();
    let mut out = String::new();
    let mut answered = 0usize; // vị trí trong `out` đã xử lý lời nhắc
    let mut password_sent = false;
    let kill = |child: &mut std::process::Child| {
        let _ = child.kill();
        let _ = child.wait();
    };
    let status = loop {
        while let Ok(b) = rx.try_recv() {
            out.push(b as char);
        }
        let pending = &out[answered..];
        let reply: Option<String> = if pending.ends_with("Password: ") {
            if password_sent || password.is_empty() {
                kill(&mut child);
                return Err(other(if password.is_empty() { "Máy chủ yêu cầu mật khẩu".into() } else { "Sai tên đăng nhập hoặc mật khẩu".into() }));
            }
            password_sent = true;
            Some(password.to_string())
        } else if pending.ends_with("]: ") && (pending.contains("User") || pending.contains("Domain")) {
            Some(String::new()) // dùng giá trị mặc định
        } else if pending.ends_with("Choice: ") {
            if accept_host {
                Some("1".into())
            } else {
                kill(&mut child);
                let q = pending.trim_end_matches("Choice: ").trim().to_string();
                return Err(MountError::HostKey(q));
            }
        } else {
            None
        };
        if let Some(r) = reply {
            answered = out.len();
            if writeln!(stdin, "{r}").and_then(|_| stdin.flush()).is_err() {
                kill(&mut child);
                return Err(other("gio đã đóng trước khi nhận trả lời".into()));
            }
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {}
            Err(e) => return Err(other(e.to_string())),
        }
        if started.elapsed() > Duration::from_secs(45) {
            kill(&mut child);
            return Err(other("Hết thời gian chờ máy chủ trả lời".into()));
        }
        std::thread::sleep(Duration::from_millis(40));
    };
    let err = err_thread.join().unwrap_or_default();
    if status.success() || err.contains("already mounted") {
        Ok(local_path(uri, &before))
    } else {
        let msg = err.trim().trim_start_matches("gio: ").to_string();
        Err(other(if msg.is_empty() { "Không kết nối được".into() } else { msg }))
    }
}

/// Ngắt kết nối một điểm gắn GVfs (thư mục con trực tiếp của `gvfs_root`).
pub fn unmount(path: &Path) -> Result<(), String> {
    let out = Command::new("gio").arg("mount").arg("-u").arg(path).output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_labels() {
        let l = |s: &str| label_of(s);
        assert_eq!(l("sftp:host=10.0.0.5,user=son").as_deref(), Some("son@10.0.0.5"));
        assert_eq!(l("sftp:host=vps,port=2222,user=son").as_deref(), Some("son@vps:2222"));
        assert_eq!(l("smb-share:server=nas,share=t%C3%A0i%20li%E1%BB%87u").as_deref(), Some("nas/tài liệu"));
        assert_eq!(l("dav:host=cloud,ssl=true,prefix=%2Fremote.php%2Fdav").as_deref(), Some("cloud/remote.php/dav"));
        assert_eq!(l("ftp:host=100%").as_deref(), Some("100%"));
        assert_eq!(l("thư mục"), None);
        assert_eq!(l("cdda:"), None);
        assert_eq!(mount_label(&gvfs_root().join("ftp:host=a")).as_deref(), Some("a"));
        assert_eq!(mount_label(&gvfs_root().join("ftp:host=a/ftp:host=b")), None);
    }

    #[test]
    fn addresses() {
        assert_eq!(normalize(" son@10.0.0.5 ").unwrap(), "sftp://son@10.0.0.5");
        assert_eq!(normalize("smb://nas/chung").unwrap(), "smb://nas/chung");
        assert!(normalize("").is_err());
        assert!(has_user("sftp://son@10.0.0.5/home"));
        assert!(!has_user("ftp://may-chu/thu-muc@x"));
        assert!(normalize("--help").is_err());
        assert!(normalize("sftp:///tmp").is_err());
        assert!(normalize("a b").is_err());
        assert_eq!(split("sftp://son@host:2222/home/son"), Some(("sftp", "host", "/home/son")));
        assert_eq!(split("smb://nas/chung/tài liệu"), Some(("smb", "nas", "/chung/tài liệu")));
        assert_eq!(split("ftp://host"), Some(("ftp", "host", "")));
    }
}
