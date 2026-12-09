//! Thẻ file (Assign Tags của Dolphin).
//!
//! Lưu theo đúng chuẩn Baloo/KFileMetaData: xattr `user.xdg.tags`, các thẻ cách nhau bằng dấu phẩy
//! → thẻ gán ở đây hiện trong Dolphin và ngược lại.
//!
//! Để liệt kê "mọi file có thẻ X" mà không phải quét toàn ổ đĩa, ứng dụng giữ một chỉ mục nhỏ
//! (~/.local/share/kde-files/tags.index). Chỉ mục tự bổ sung khi duyệt thư mục gặp file có thẻ
//! (kể cả thẻ do Dolphin gán) và luôn được kiểm chứng lại với xattr thật khi hiển thị.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const XATTR: &str = "user.xdg.tags";

/// Đọc thẻ của một file (không theo symlink). Rỗng nếu không có / FS không hỗ trợ xattr.
pub fn read(path: &Path) -> Vec<String> {
    match xattr_impl::get(path) {
        Some(v) => parse(&String::from_utf8_lossy(&v)),
        None => Vec::new(),
    }
}

fn parse(s: &str) -> Vec<String> {
    let mut v: Vec<String> = s.split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
    v.sort_by_key(|t| t.to_lowercase());
    v.dedup();
    v
}

/// Ghi thẻ (danh sách rỗng → xoá xattr).
pub fn write(path: &Path, tags: &[String]) -> Result<(), String> {
    xattr_impl::set(path, &tags.join(","))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod xattr_impl {
    use super::XATTR;
    use std::ffi::CString;
    use std::path::Path;

    fn cpath(p: &Path) -> Option<CString> {
        CString::new(crate::sys::path_bytes(p)).ok()
    }

    #[cfg(target_os = "linux")]
    unsafe fn lget(p: &CString, n: &CString, buf: &mut [u8]) -> isize {
        unsafe { libc::lgetxattr(p.as_ptr(), n.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) }
    }
    #[cfg(target_os = "macos")]
    unsafe fn lget(p: &CString, n: &CString, buf: &mut [u8]) -> isize {
        unsafe { libc::getxattr(p.as_ptr(), n.as_ptr(), buf.as_mut_ptr().cast(), buf.len(), 0, libc::XATTR_NOFOLLOW) }
    }
    #[cfg(target_os = "linux")]
    unsafe fn lset(p: &CString, n: &CString, v: &[u8]) -> i32 {
        unsafe { libc::lsetxattr(p.as_ptr(), n.as_ptr(), v.as_ptr().cast(), v.len(), 0) }
    }
    #[cfg(target_os = "macos")]
    unsafe fn lset(p: &CString, n: &CString, v: &[u8]) -> i32 {
        unsafe { libc::setxattr(p.as_ptr(), n.as_ptr(), v.as_ptr().cast(), v.len(), 0, libc::XATTR_NOFOLLOW) }
    }
    #[cfg(target_os = "linux")]
    unsafe fn lremove(p: &CString, n: &CString) -> i32 {
        unsafe { libc::lremovexattr(p.as_ptr(), n.as_ptr()) }
    }
    #[cfg(target_os = "macos")]
    unsafe fn lremove(p: &CString, n: &CString) -> i32 {
        unsafe { libc::removexattr(p.as_ptr(), n.as_ptr(), libc::XATTR_NOFOLLOW) }
    }
    #[cfg(target_os = "linux")]
    const NO_ATTR: i32 = libc::ENODATA;
    #[cfg(target_os = "macos")]
    const NO_ATTR: i32 = libc::ENOATTR;

    pub fn get(path: &Path) -> Option<Vec<u8>> {
        let (p, n) = (cpath(path)?, CString::new(XATTR).ok()?);
        let mut buf = [0u8; 1024];
        let len = unsafe { lget(&p, &n, &mut buf) };
        (len > 0).then(|| buf[..len as usize].to_vec())
    }

    pub fn set(path: &Path, value: &str) -> Result<(), String> {
        let p = cpath(path).ok_or("Đường dẫn không hợp lệ")?;
        let n = CString::new(XATTR).unwrap();
        let r = if value.is_empty() {
            let r = unsafe { lremove(&p, &n) };
            if r != 0 && std::io::Error::last_os_error().raw_os_error() == Some(NO_ATTR) { 0 } else { r }
        } else {
            unsafe { lset(&p, &n, value.as_bytes()) }
        };
        if r == 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        Err(match e.raw_os_error() {
            Some(libc::ENOTSUP) => format!("{}: hệ thống file không hỗ trợ thẻ (xattr)", path.display()),
            Some(libc::EPERM) if super::is_symlink(path) => format!("{}: không gán thẻ được cho liên kết tượng trưng", path.display()),
            _ => format!("{}: {e}", path.display()),
        })
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod xattr_impl {
    use std::path::Path;
    pub fn get(_: &Path) -> Option<Vec<u8>> {
        None
    }
    pub fn set(path: &Path, _: &str) -> Result<(), String> {
        Err(format!("{}: hệ điều hành này không hỗ trợ thẻ (xattr)", path.display()))
    }
}

fn is_symlink(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

// ───────────────────────── Chỉ mục ─────────────────────────

#[derive(Default)]
struct Index {
    /// thẻ → các file mang thẻ.
    files: BTreeMap<String, BTreeSet<PathBuf>>,
    /// Thẻ đã tạo (kể cả chưa gán cho file nào).
    known: BTreeSet<String>,
    dirty: bool,
}

fn index_path() -> PathBuf {
    crate::places::data_home().join("kde-files/tags.index")
}

fn index() -> &'static Mutex<Index> {
    static I: OnceLock<Mutex<Index>> = OnceLock::new();
    I.get_or_init(|| {
        let mut idx = Index::default();
        if let Ok(s) = std::fs::read_to_string(index_path()) {
            for line in s.lines() {
                match line.split_once('\t') {
                    Some((tag, path)) => {
                        idx.known.insert(tag.to_string());
                        idx.files.entry(tag.to_string()).or_default().insert(PathBuf::from(path));
                    }
                    None if !line.is_empty() => {
                        idx.known.insert(line.to_string());
                    }
                    None => {}
                }
            }
        }
        Mutex::new(idx)
    })
}

fn save(idx: &mut Index) {
    if !idx.dirty {
        return;
    }
    let mut out = String::new();
    for t in &idx.known {
        out.push_str(t);
        out.push('\n');
    }
    for (t, files) in &idx.files {
        for f in files {
            out.push_str(&format!("{t}\t{}\n", f.display()));
        }
    }
    let p = index_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    // Ghi file tạm rồi rename để không hỏng chỉ mục nếu bị ngắt giữa chừng.
    let tmp = p.with_extension("tmp");
    if std::fs::write(&tmp, out).is_ok() && std::fs::rename(&tmp, &p).is_ok() {
        idx.dirty = false;
    }
}

/// Mọi thẻ đã biết, sắp theo tên.
pub fn all() -> Vec<String> {
    let idx = index().lock().unwrap();
    let mut v: Vec<String> = idx.known.iter().cloned().collect();
    v.sort_by_key(|t| t.to_lowercase());
    v
}

/// Ghi nhận các file có thẻ gặp khi duyệt thư mục (thẻ do ứng dụng khác gán).
pub fn observe(found: &[(PathBuf, Vec<String>)]) {
    if found.is_empty() {
        return;
    }
    let mut idx = index().lock().unwrap();
    for (p, tags) in found {
        for t in tags {
            if idx.known.insert(t.clone()) {
                idx.dirty = true;
            }
            if idx.files.entry(t.clone()).or_default().insert(p.clone()) {
                idx.dirty = true;
            }
        }
    }
    save(&mut idx);
}

/// Bật/tắt một thẻ trên các file. `on = true` gán, `false` gỡ.
pub fn set_tag(paths: &[PathBuf], tag: &str, on: bool) -> Result<(), String> {
    let tag = tag.trim().replace(',', " ");
    if tag.is_empty() {
        return Err("Tên thẻ không được để trống".into());
    }
    let mut errors = Vec::new();
    let mut idx = index().lock().unwrap();
    idx.known.insert(tag.clone());
    idx.dirty = true;
    for p in paths {
        let mut tags = read(p);
        let has = tags.iter().any(|t| *t == tag);
        if on && !has {
            tags.push(tag.clone());
        } else if !on && has {
            tags.retain(|t| *t != tag);
        } else {
            continue;
        }
        match write(p, &parse(&tags.join(","))) {
            Ok(()) => {
                let set = idx.files.entry(tag.clone()).or_default();
                if on {
                    set.insert(p.clone());
                } else {
                    set.remove(p);
                }
            }
            Err(e) => errors.push(e),
        }
    }
    save(&mut idx);
    if errors.is_empty() { Ok(()) } else { Err(errors.join("\n")) }
}

/// Tạo thẻ mới (chưa gán file nào).
pub fn create(tag: &str) {
    let tag = tag.trim().replace(',', " ");
    if tag.is_empty() {
        return;
    }
    let mut idx = index().lock().unwrap();
    if idx.known.insert(tag) {
        idx.dirty = true;
        save(&mut idx);
    }
}

/// Xoá thẻ khỏi mọi file đã biết và khỏi danh sách.
pub fn delete(tag: &str) -> Result<(), String> {
    let files: Vec<PathBuf> = index().lock().unwrap().files.get(tag).map(|s| s.iter().cloned().collect()).unwrap_or_default();
    let r = set_tag(&files, tag, false);
    let mut idx = index().lock().unwrap();
    idx.known.remove(tag);
    idx.files.remove(tag);
    idx.dirty = true;
    save(&mut idx);
    r
}

/// Các file đang thực sự mang thẻ (kiểm chứng xattr; bỏ mục đã mất/không còn thẻ khỏi chỉ mục).
pub fn files_with(tag: &str) -> Vec<PathBuf> {
    let candidates: Vec<PathBuf> = index().lock().unwrap().files.get(tag).map(|s| s.iter().cloned().collect()).unwrap_or_default();
    let (keep, stale): (Vec<PathBuf>, Vec<PathBuf>) = candidates.into_iter().partition(|p| read(p).iter().any(|t| t == tag));
    if !stale.is_empty() {
        let mut idx = index().lock().unwrap();
        if let Some(set) = idx.files.get_mut(tag) {
            for p in &stale {
                set.remove(p);
            }
        }
        idx.dirty = true;
        save(&mut idx);
    }
    keep
}

/// Đổi đường dẫn trong chỉ mục sau khi đổi tên / di chuyển (xattr đi theo file, chỉ mục thì không).
pub fn path_moved(from: &Path, to: &Path) {
    let mut idx = index().lock().unwrap();
    let mut changed = false;
    for set in idx.files.values_mut() {
        let moved: Vec<PathBuf> = set.iter().filter(|p| p.starts_with(from)).cloned().collect();
        for p in moved {
            set.remove(&p);
            if let Ok(rest) = p.strip_prefix(from) {
                set.insert(to.join(rest));
            }
            changed = true;
        }
    }
    if changed {
        idx.dirty = true;
        save(&mut idx);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn xattr_roundtrip_dolphin_format() {
        // Dùng thư mục trong target/ (cùng FS với home, chắc chắn có user xattr).
        let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("target/tagtest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("báo cáo.pdf");
        std::fs::write(&f, b"x").unwrap();
        write(&f, &["Công việc".into(), "Quan trọng".into()]).unwrap();
        // Đúng định dạng Baloo: "a,b" trong user.xdg.tags.
        let raw = std::process::Command::new("getfattr").args(["--only-values", "-n", XATTR]).arg(&f).output();
        if let Ok(o) = raw {
            if o.status.success() {
                assert_eq!(String::from_utf8_lossy(&o.stdout), "Công việc,Quan trọng");
            }
        }
        assert_eq!(read(&f), vec!["Công việc", "Quan trọng"]);
        write(&f, &[]).unwrap();
        assert!(read(&f).is_empty());
        write(&f, &[]).unwrap(); // gỡ khi không có thẻ không lỗi
        assert_eq!(parse(" b, a ,,a"), vec!["a", "b"]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
