//! Tự cập nhật: hỏi GitHub bản phát hành mới nhất, tải gói về và cài đặt.
//!
//! - Kiểm tra: `https://github.com/<kho>/releases/latest` chuyển hướng tới `…/releases/tag/vX.Y.Z`,
//!   nên chỉ cần đọc địa chỉ chuyển hướng (không dùng API → không dính giới hạn số lần gọi).
//! - Cài đặt tuỳ cách KDE Files đang được cài:
//!   - file chạy nằm ở chỗ người dùng ghi được (vd. `~/.local/bin`): lấy file chạy từ gói `.deb`
//!     rồi thay thế tại chỗ, bản cũ giữ lại thành `kde-files.old`;
//!   - cài bằng gói hệ thống: `pkexec dpkg -i` / `pkexec rpm -U` (hệ thống tự hỏi mật khẩu);
//!   - còn lại: mở trang tải về.
//!
//! Mọi kết nối đều qua `curl` chỉ với HTTPS tới github.com; không gửi thông tin gì của người dùng.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::ops::Progress;

pub const REPO: &str = "sonnam0904/KDE-Files";

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub fn releases_page() -> String {
    format!("https://github.com/{REPO}/releases/latest")
}

/// Trạng thái cập nhật dùng chung cho mọi cửa sổ.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    /// Đã có bản mới (số phiên bản, không có chữ "v").
    Available(String),
    Installing(String),
    /// Đã cài xong, chờ khởi động lại.
    Installed(String),
}

static STATUS: Mutex<Status> = Mutex::new(Status::Idle);
static AUTO_CHECKED: AtomicBool = AtomicBool::new(false);

pub fn status() -> Status {
    STATUS.lock().map(|s| s.clone()).unwrap_or(Status::Idle)
}

pub fn set_status(s: Status) {
    if let Ok(mut cur) = STATUS.lock() {
        *cur = s;
    }
}

/// Lần đầu gọi trong tiến trình trả về `true` (để chỉ tự kiểm tra một lần dù mở nhiều cửa sổ).
pub fn claim_auto_check() -> bool {
    !AUTO_CHECKED.swap(true, Ordering::AcqRel)
}

/// "v1.4.0" / "1.4.0-rc1" → (1, 4, 0).
pub fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let s = s.trim().trim_start_matches('v');
    let core = s.split(['-', '+']).next()?;
    let mut it = core.split('.');
    let v = (it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next().unwrap_or("0").parse().ok()?);
    it.next().is_none().then_some(v)
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

/// Lấy số phiên bản từ địa chỉ `…/releases/tag/v1.4.0`.
pub fn version_from_redirect(url: &str) -> Option<String> {
    let tag = url.trim().rsplit_once("/releases/tag/")?.1;
    let v = tag.trim_start_matches('v');
    (parse_version(v).is_some() && v.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))).then(|| v.to_string())
}

fn curl() -> Command {
    let mut c = Command::new("curl");
    c.args(["--proto", "=https", "--proto-redir", "=https", "-sS", "-A", "kde-files-updater"]).stdin(Stdio::null());
    c
}

/// Số phiên bản của bản phát hành mới nhất trên GitHub.
pub fn latest_version() -> Result<String, String> {
    let out = curl()
        .args(["--max-time", "15", "-o", "/dev/null", "-w", "%{redirect_url}"])
        .arg(releases_page())
        .output()
        .map_err(|e| format!("Không chạy được curl: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() { "Không kết nối được GitHub".into() } else { err });
    }
    version_from_redirect(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| "Chưa có bản phát hành nào trên GitHub".to_string())
}

/// `Some(phiên bản)` nếu GitHub có bản mới hơn bản đang chạy.
pub fn check() -> Result<Option<String>, String> {
    let latest = latest_version()?;
    Ok(is_newer(&latest, current_version()).then_some(latest))
}

/// Cách cài bản mới trên máy này.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Method {
    /// Thay file chạy tại chỗ (người dùng ghi được vào thư mục chứa nó).
    Replace(PathBuf),
    Deb,
    Rpm,
    /// Không tự cài được: mở trang tải về.
    Manual,
}

fn has(bin: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
}

fn dir_writable(dir: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::CString::new(dir.as_os_str().as_bytes()).is_ok_and(|c| unsafe { libc::access(c.as_ptr(), libc::W_OK) } == 0)
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        false
    }
}

pub fn method() -> Method {
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) || !has("curl") {
        return Method::Manual;
    }
    let Some(exe) = std::env::current_exe().ok().and_then(|p| p.canonicalize().ok()) else { return Method::Manual };
    method_for(&exe)
}

pub fn method_for(exe: &Path) -> Method {
    // Bản tự build trong thư mục dự án: không đụng vào.
    if exe.components().any(|c| c.as_os_str() == "target") {
        return Method::Manual;
    }
    let owned_by = |cmd: &str, args: &[&str]| {
        has(cmd) && Command::new(cmd).args(args).arg(exe).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
    };
    if exe.parent().is_some_and(dir_writable) && (has("dpkg-deb") || has("ar")) {
        Method::Replace(exe.to_path_buf())
    } else if has("pkexec") && owned_by("dpkg", &["-S"]) {
        Method::Deb
    } else if has("pkexec") && owned_by("rpm", &["-qf"]) {
        Method::Rpm
    } else {
        Method::Manual
    }
}

impl Method {
    /// Mô tả ngắn cho hộp xác nhận.
    pub fn describe(&self) -> String {
        match self {
            Method::Replace(exe) => format!("File chạy {} sẽ được thay bằng bản mới; bản cũ giữ lại thành {}.old.", exe.display(), exe.display()),
            Method::Deb => "Gói .deb sẽ được cài bằng quyền quản trị (hệ thống sẽ hỏi mật khẩu).".into(),
            Method::Rpm => "Gói .rpm sẽ được cài bằng quyền quản trị (hệ thống sẽ hỏi mật khẩu).".into(),
            Method::Manual => "Không tự cài được trên máy này — sẽ mở trang tải về.".into(),
        }
    }
}

pub fn asset_name(version: &str, rpm: bool) -> String {
    if rpm { format!("kde-files-{version}-1.x86_64.rpm") } else { format!("kde-files_{version}_amd64.deb") }
}

pub fn asset_url(version: &str, rpm: bool) -> String {
    format!("https://github.com/{REPO}/releases/download/v{version}/{}", asset_name(version, rpm))
}

fn cache_dir() -> Result<PathBuf, String> {
    let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| crate::places::home_dir().join(".cache"));
    let dir = base.join("kde-files/update");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let _ = crate::sys::set_mode(&dir, 0o700);
    Ok(dir)
}

/// Tải `url` về `dest` (qua file tạm), cập nhật tiến độ theo byte, huỷ được.
pub fn download(url: &str, dest: &Path, cancel: &AtomicBool, prog: &Progress) -> Result<(), String> {
    // Kích thước để vẽ thanh tiến độ (không bắt buộc).
    if let Ok(out) = curl().args(["--max-time", "20", "-IL"]).arg(url).output() {
        let head = String::from_utf8_lossy(&out.stdout).to_lowercase();
        if let Some(len) = head.lines().rev().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse::<u64>().ok()) {
            prog.total_bytes.store(len, Ordering::Relaxed);
        }
    }
    let part = dest.with_extension("part");
    let _ = std::fs::remove_file(&part);
    let mut child = curl()
        .args(["-fL", "--max-time", "900", "-o"])
        .arg(&part)
        .arg(url)
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Không chạy được curl: {e}"))?;
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&part);
            return Err(crate::copier::CANCELLED.to_string());
        }
        if let Ok(md) = std::fs::metadata(&part) {
            prog.done_bytes.store(md.len(), Ordering::Relaxed);
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
            Err(e) => return Err(e.to_string()),
        }
    };
    if !status.success() {
        let mut err = String::new();
        if let Some(mut e) = child.stderr.take() {
            use std::io::Read;
            let _ = e.read_to_string(&mut err);
        }
        let _ = std::fs::remove_file(&part);
        return Err(format!("Tải về thất bại: {}", err.trim().trim_start_matches("curl: ")));
    }
    std::fs::rename(&part, dest).map_err(|e| e.to_string())
}

fn run(cmd: &mut Command) -> Result<String, String> {
    let name = cmd.get_program().to_string_lossy().to_string();
    let out = cmd.stdin(Stdio::null()).output().map_err(|e| format!("Không chạy được {name}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!("{name}: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// Giải nén gói `.deb` vào `dir` (dpkg-deb, hoặc ar + tar khi máy không có dpkg).
fn unpack_deb(deb: &Path, dir: &Path) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    if has("dpkg-deb") {
        run(Command::new("dpkg-deb").arg("-x").arg(deb).arg(dir)).map(|_| ())
    } else {
        run(Command::new("ar").arg("x").arg(deb).current_dir(dir))?;
        let data = std::fs::read_dir(dir)
            .map_err(|e| e.to_string())?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("data.tar")))
            .ok_or("Gói .deb không có data.tar")?;
        run(Command::new("tar").arg("-xf").arg(&data).arg("-C").arg(dir)).map(|_| ())
    }
}

/// Thay file chạy `exe` bằng bản trong gói `.deb`. Bản cũ được đổi tên thành `<exe>.old`.
pub fn replace_from_deb(deb: &Path, exe: &Path) -> Result<(), String> {
    let work = deb.with_extension("unpack");
    let result = (|| {
        unpack_deb(deb, &work)?;
        let new = work.join("usr/bin/kde-files");
        // Phải là file ELF thật, không phải liên kết hay file rỗng.
        let md = std::fs::symlink_metadata(&new).map_err(|_| "Gói tải về không chứa file chạy kde-files".to_string())?;
        let mut magic = [0u8; 4];
        {
            use std::io::Read;
            std::fs::File::open(&new).and_then(|mut f| f.read_exact(&mut magic)).map_err(|e| e.to_string())?;
        }
        if !md.is_file() || md.len() < 1_000_000 || magic != *b"\x7fELF" {
            return Err("File chạy trong gói tải về không hợp lệ".to_string());
        }
        // Chép sang cùng thư mục với file đích rồi đổi tên (đổi tên là nguyên tử; tiến trình đang
        // chạy vẫn giữ file cũ nên không bị ảnh hưởng).
        let staged = exe.with_extension("new");
        std::fs::copy(&new, &staged).map_err(|e| format!("{}: {e}", staged.display()))?;
        crate::sys::set_mode(&staged, 0o755).map_err(|e| e.to_string())?;
        let old = exe.with_extension("old");
        if exe.exists() {
            let _ = std::fs::remove_file(&old);
            std::fs::rename(exe, &old).map_err(|e| format!("{}: {e}", exe.display()))?;
        }
        if let Err(e) = std::fs::rename(&staged, exe) {
            let _ = std::fs::rename(&old, exe); // trả lại bản cũ
            let _ = std::fs::remove_file(&staged);
            return Err(format!("{}: {e}", exe.display()));
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// Tải và cài bản `version` theo `method`.
pub fn install(version: &str, method: &Method, cancel: &AtomicBool, prog: &Progress) -> Result<(), String> {
    if parse_version(version).is_none() {
        return Err("Số phiên bản không hợp lệ".into());
    }
    let rpm = *method == Method::Rpm;
    let pkg = cache_dir()?.join(asset_name(version, rpm));
    download(&asset_url(version, rpm), &pkg, cancel, prog)?;
    let result = match method {
        Method::Replace(exe) => replace_from_deb(&pkg, exe),
        Method::Deb => {
            // Gói phải đúng là kde-files, đúng phiên bản vừa hỏi.
            let info = run(Command::new("dpkg-deb").args(["-f"]).arg(&pkg).args(["Package", "Version"]))?;
            if !info.contains("Package: kde-files") || !info.contains(version) {
                Err("Gói tải về không phải KDE Files bản mong đợi".to_string())
            } else {
                pkexec(Command::new("pkexec").arg("dpkg").arg("-i").arg(&pkg))
            }
        }
        Method::Rpm => pkexec(Command::new("pkexec").arg("rpm").arg("-U").arg(&pkg)),
        Method::Manual => Err("Không tự cài được trên máy này".to_string()),
    };
    let _ = std::fs::remove_file(&pkg);
    result
}

fn pkexec(cmd: &mut Command) -> Result<(), String> {
    let out = cmd.stdin(Stdio::null()).output().map_err(|e| format!("Không chạy được pkexec: {e}"))?;
    if out.status.success() {
        Ok(())
    } else if matches!(out.status.code(), Some(126) | Some(127)) {
        Err("Đã huỷ xác thực quản trị".into())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// File chạy hiện tại, kể cả khi nó vừa bị bản mới thay chỗ.
pub fn installed_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    // current_exe có thể mang hậu tố " (deleted)" sau khi file bị thay: bỏ đi.
    let exe = PathBuf::from(exe.to_string_lossy().trim_end_matches(" (deleted)").to_string());
    Some(if exe.extension().is_some_and(|e| e == "old") { exe.with_extension("") } else { exe })
}

/// Chạy lại KDE Files (tại `dir`) ngay sau khi tiến trình hiện tại thoát.
#[cfg(unix)]
pub fn spawn_after_exit(dir: &Path) -> Result<(), String> {
    let exe = installed_exe().ok_or("Không tìm thấy file chạy của KDE Files")?;
    crate::single::keep_dbus_name();
    Command::new("sh")
        .arg("-c")
        .arg(r#"while kill -0 "$1" 2>/dev/null; do sleep 0.2; done; exec "$2" "$3""#)
        .arg("kde-files-restart")
        .arg(std::process::id().to_string())
        .arg(&exe)
        .arg(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(not(unix))]
pub fn spawn_after_exit(_: &Path) -> Result<(), String> {
    Err("Hãy mở lại KDE Files".into())
}

/// `kde-files --check-update`: in kết quả ra terminal. Trả về mã thoát.
pub fn cli_check() -> i32 {
    println!("Đang dùng: {}", current_version());
    match latest_version() {
        Ok(latest) => {
            println!("Mới nhất:  {latest}");
            if is_newer(&latest, current_version()) {
                println!("Có bản mới. {}", method().describe());
            } else {
                println!("Bạn đang dùng bản mới nhất.");
            }
            0
        }
        Err(e) => {
            eprintln!("Không kiểm tra được: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(parse_version("v1.3.2"), Some((1, 3, 2)));
        assert_eq!(parse_version("2.0"), Some((2, 0, 0)));
        assert_eq!(parse_version("1.4.0-rc1"), Some((1, 4, 0)));
        assert_eq!(parse_version("1.2.3.4"), None);
        assert_eq!(parse_version("abc"), None);
        assert!(is_newer("1.10.0", "1.9.9"));
        assert!(is_newer("v2.0.0", "1.99.99"));
        assert!(!is_newer("1.3.1", "1.3.1"));
        assert!(!is_newer("1.3.0", "1.3.1"));
        assert!(!is_newer("rác", "1.3.1"));
    }

    #[test]
    fn redirect_and_assets() {
        assert_eq!(version_from_redirect("https://github.com/sonnam0904/KDE-Files/releases/tag/v1.3.2\n").as_deref(), Some("1.3.2"));
        assert_eq!(version_from_redirect("https://github.com/sonnam0904/KDE-Files/releases"), None);
        assert_eq!(version_from_redirect("https://x/releases/tag/v1.0.0/../../evil"), None);
        assert_eq!(version_from_redirect(""), None);
        assert_eq!(asset_url("1.3.2", false), "https://github.com/sonnam0904/KDE-Files/releases/download/v1.3.2/kde-files_1.3.2_amd64.deb");
        assert_eq!(asset_name("1.3.2", true), "kde-files-1.3.2-1.x86_64.rpm");
    }

    #[test]
    fn dev_build_is_never_replaced() {
        assert_eq!(method_for(Path::new("/home/a/du-an/target/release/kde-files")), Method::Manual);
    }

    /// Tải bản mới nhất thật từ GitHub và thay một file chạy giả trong thư mục tạm.
    /// Cần mạng: `cargo test --release -- --ignored live_download`.
    #[test]
    #[ignore]
    fn live_download_and_replace() {
        let latest = latest_version().expect("hỏi GitHub");
        let d = std::env::temp_dir().join(format!("kdefiles-update-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let exe = d.join("kde-files");
        std::fs::write(&exe, "bản cũ").unwrap();
        let deb = d.join(asset_name(&latest, false));
        let prog = Progress::default();
        download(&asset_url(&latest, false), &deb, &AtomicBool::new(false), &prog).expect("tải về");
        assert!(prog.total_bytes.load(Ordering::Relaxed) > 1_000_000, "phải biết kích thước gói");
        replace_from_deb(&deb, &exe).expect("thay file chạy");
        assert!(std::fs::metadata(&exe).unwrap().len() > 1_000_000);
        assert_eq!(std::fs::read_to_string(d.join("kde-files.old")).unwrap(), "bản cũ");
        let _ = std::fs::remove_dir_all(&d);
    }
}
