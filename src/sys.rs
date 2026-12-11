//! Lớp mỏng che khác biệt giữa các hệ điều hành.
//!
//! Ứng dụng được thiết kế cho Linux (freedesktop); trên macOS/Windows các hàm ở đây trả về giá trị
//! hợp lý để ứng dụng vẫn biên dịch và chạy được (một số tính năng như thẻ xattr, reflink bị tắt).

use std::fs::Metadata;
use std::io;
use std::path::Path;

// ───────────────────────── Metadata ─────────────────────────

#[cfg(unix)]
mod meta {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    pub fn mode(md: &Metadata) -> u32 {
        md.mode()
    }
    pub fn uid(md: &Metadata) -> u32 {
        md.uid()
    }
    pub fn gid(md: &Metadata) -> u32 {
        md.gid()
    }
    pub fn atime(md: &Metadata) -> i64 {
        md.atime()
    }
    pub fn mtime(md: &Metadata) -> i64 {
        md.mtime()
    }
    pub fn dev(md: &Metadata) -> u64 {
        md.dev()
    }
}

#[cfg(not(unix))]
mod meta {
    use super::*;
    use std::time::UNIX_EPOCH;
    /// Windows không có quyền kiểu Unix: suy ra từ cờ chỉ-đọc.
    pub fn mode(md: &Metadata) -> u32 {
        let base = if md.is_dir() { 0o040755 } else { 0o100644 };
        if md.permissions().readonly() { base & !0o222 } else { base }
    }
    pub fn uid(_: &Metadata) -> u32 {
        0
    }
    pub fn gid(_: &Metadata) -> u32 {
        0
    }
    fn secs(t: io::Result<std::time::SystemTime>) -> i64 {
        t.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0)
    }
    pub fn atime(md: &Metadata) -> i64 {
        secs(md.accessed())
    }
    pub fn mtime(md: &Metadata) -> i64 {
        secs(md.modified())
    }
    pub fn dev(_: &Metadata) -> u64 {
        0
    }
}

pub use meta::*;

/// Đặt quyền kiểu Unix (Windows: chỉ ánh xạ bit ghi → cờ chỉ-đọc).
pub fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & 0o7777))
    }
    #[cfg(not(unix))]
    {
        let mut p = std::fs::metadata(path)?.permissions();
        p.set_readonly(mode & 0o200 == 0);
        std::fs::set_permissions(path, p)
    }
}

/// Đặt thời gian truy cập/sửa đổi (giây Unix).
pub fn set_times(path: &Path, atime: i64, mtime: i64) {
    use std::time::{Duration, UNIX_EPOCH};
    let t = |s: i64| UNIX_EPOCH + Duration::from_secs(s.max(0) as u64);
    let times = std::fs::FileTimes::new().set_accessed(t(atime)).set_modified(t(mtime));
    // Thư mục trên Windows cần mở với quyền ghi; bỏ qua nếu không được.
    if let Ok(f) = std::fs::File::options().write(!path.is_dir()).read(true).open(path) {
        let _ = f.set_times(times);
    }
}

// ───────────────────────── Người dùng ─────────────────────────

#[cfg(unix)]
pub fn user_name(uid: u32) -> String {
    unsafe {
        let pw = libc::getpwuid(uid);
        if pw.is_null() {
            return uid.to_string();
        }
        std::ffi::CStr::from_ptr((*pw).pw_name).to_string_lossy().into_owned()
    }
}

#[cfg(unix)]
pub fn group_name(gid: u32) -> String {
    unsafe {
        let gr = libc::getgrgid(gid);
        if gr.is_null() {
            return gid.to_string();
        }
        std::ffi::CStr::from_ptr((*gr).gr_name).to_string_lossy().into_owned()
    }
}

#[cfg(not(unix))]
pub fn user_name(_: u32) -> String {
    std::env::var("USERNAME").unwrap_or_default()
}

#[cfg(not(unix))]
pub fn group_name(_: u32) -> String {
    String::new()
}

pub fn current_uid() -> u32 {
    #[cfg(unix)]
    {
        unsafe { libc::getuid() }
    }
    #[cfg(not(unix))]
    {
        0
    }
}

// ───────────────────────── Đường dẫn & file ─────────────────────────

/// Byte thô của đường dẫn (Unix) hoặc UTF-8 (Windows).
pub fn path_bytes(p: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        p.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        p.to_string_lossy().replace('\\', "/").into_bytes()
    }
}

pub fn symlink(target: &Path, link: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        let abs = link.parent().map(|p| p.join(target)).unwrap_or_else(|| target.to_path_buf());
        if abs.is_dir() { std::os::windows::fs::symlink_dir(target, link) } else { std::os::windows::fs::symlink_file(target, link) }
    }
}

/// Lỗi "khác thiết bị" khi rename (cần sao chép + xoá).
pub fn is_cross_device(e: &io::Error) -> bool {
    #[cfg(unix)]
    {
        e.raw_os_error() == Some(libc::EXDEV)
    }
    #[cfg(windows)]
    {
        e.raw_os_error() == Some(17) // ERROR_NOT_SAME_DEVICE
    }
}

/// (tổng, trống) của filesystem chứa `path`.
pub fn fs_stats(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        let c = std::ffi::CString::new(path_bytes(path)).ok()?;
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
            return None;
        }
        let bs = st.f_frsize as u64;
        Some((st.f_blocks as u64 * bs, st.f_bavail as u64 * bs))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// Lệnh mở file bằng ứng dụng mặc định.
pub fn open_command(path: &Path) -> std::process::Command {
    #[cfg(target_os = "macos")]
    {
        let mut c = std::process::Command::new("open");
        c.arg(path);
        c
    }
    #[cfg(windows)]
    {
        let mut c = std::process::Command::new("explorer");
        c.arg(path);
        c
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(path);
        c
    }
}

/// Thư mục dữ liệu/cấu hình khi không có biến XDG (Windows: %APPDATA%).
pub fn fallback_home() -> std::path::PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(Into::into)
        .unwrap_or_else(|| "/".into())
}

// ───────────────────────── Bộ nhớ ─────────────────────────

/// Trả phần heap đã free về hệ điều hành. glibc giữ lại bộ nhớ của các arena (mỗi luồng rayon
/// một arena) sau khi danh sách cũ bị bỏ — với thư mục 100k mục là ~20 MB RSS. Chạy trên luồng nền.
pub fn release_free_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::malloc_trim(0);
    }
}
