//! Thao tác file: sao chép/di chuyển có tiến độ (chạy nền), Thùng rác theo chuẩn
//! freedesktop, xoá, tạo thư mục, đổi tên, mở file, "Mở bằng", mở terminal.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::places;

// ───────────────────────── Tên file ─────────────────────────

/// Tạo tên chưa tồn tại trong `dir`: "a.txt" → "a (1).txt".
pub fn unique_name(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if fs::symlink_metadata(&candidate).is_err() {
        return candidate;
    }
    let (stem, ext) = split_ext(name);
    for i in 1.. {
        let n = if ext.is_empty() { format!("{stem} ({i})") } else { format!("{stem} ({i}).{ext}") };
        let p = dir.join(n);
        if fs::symlink_metadata(&p).is_err() {
            return p;
        }
    }
    unreachable!()
}

/// Tách phần tên và phần mở rộng (giữ ".tar.gz" nguyên vẹn, bỏ qua file ẩn).
pub fn split_ext(name: &str) -> (&str, &str) {
    let body_start = if name.starts_with('.') { 1 } else { 0 };
    for compound in [".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst"] {
        if name.len() > compound.len() + body_start && name.ends_with(compound) {
            let i = name.len() - compound.len();
            return (&name[..i], &name[i + 1..]);
        }
    }
    match name[body_start..].rfind('.') {
        Some(i) if i > 0 => (&name[..body_start + i], &name[body_start + i + 1..]),
        _ => (name, ""),
    }
}

pub fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("Tên không được để trống".into());
    }
    if name == "." || name == ".." {
        return Err("Tên không hợp lệ".into());
    }
    if name.contains('/') {
        return Err("Tên không được chứa ký tự \"/\"".into());
    }
    Ok(())
}

pub fn rename(from: &Path, new_name: &str) -> Result<PathBuf, String> {
    validate_name(new_name)?;
    let to = from.with_file_name(new_name);
    if to != from && fs::symlink_metadata(&to).is_ok() {
        return Err(format!("\"{new_name}\" đã tồn tại"));
    }
    fs::rename(from, &to).map_err(|e| e.to_string())?;
    Ok(to)
}

pub fn create_folder(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let p = unique_name(dir, name);
    fs::create_dir(&p).map_err(|e| e.to_string())?;
    Ok(p)
}

pub fn create_file(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let p = unique_name(dir, name);
    fs::File::create_new(&p).map_err(|e| e.to_string())?;
    Ok(p)
}

pub fn create_link(target: &Path, dir: &Path) -> Result<PathBuf, String> {
    let name = target.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let p = unique_name(dir, &name);
    crate::sys::symlink(target, &p).map_err(|e| e.to_string())?;
    Ok(p)
}

// ───────────────────────── Thùng rác ─────────────────────────

fn trash_dirs() -> (PathBuf, PathBuf) {
    let base = places::data_home().join("Trash");
    (base.join("files"), base.join("info"))
}

fn url_encode_path(p: &Path) -> String {
    let mut out = String::new();
    for &b in &crate::sys::path_bytes(p) {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 3 <= b.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Một mục đã chuyển vào thùng rác (để hoàn tác).
#[derive(Clone, Debug)]
pub struct Trashed {
    pub original: PathBuf,
    pub trashed: PathBuf,
    pub info: PathBuf,
}

/// Chuyển một file/thư mục vào thùng rác (~/.local/share/Trash).
pub fn move_to_trash(path: &Path) -> Result<Trashed, String> {
    let (files, info) = trash_dirs();
    fs::create_dir_all(&files).map_err(|e| e.to_string())?;
    fs::create_dir_all(&info).map_err(|e| e.to_string())?;
    let abs = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().unwrap().join(path) };
    let name = abs.file_name().ok_or("Đường dẫn không hợp lệ")?.to_string_lossy().to_string();
    // Đặt chỗ file .trashinfo một cách nguyên tử để tránh trùng tên.
    let (stem, ext) = split_ext(&name);
    let mut i = 0;
    let (target, info_path) = loop {
        let n = match (i, ext.is_empty()) {
            (0, _) => name.clone(),
            (_, true) => format!("{stem}.{i}"),
            (_, false) => format!("{stem}.{i}.{ext}"),
        };
        let ip = info.join(format!("{n}.trashinfo"));
        match fs::OpenOptions::new().write(true).create_new(true).open(&ip) {
            Ok(mut f) => {
                let date = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S");
                let _ = write!(f, "[Trash Info]\nPath={}\nDeletionDate={}\n", url_encode_path(&abs), date);
                break (files.join(&n), ip);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => i += 1,
            Err(e) => return Err(e.to_string()),
        }
    };
    if let Err(e) = fs::rename(&abs, &target) {
        if crate::sys::is_cross_device(&e) {
            // Khác phân vùng: sao chép rồi xoá.
            let cancel = AtomicBool::new(false);
            let prog = Progress::default();
            if let Err(err) = copy_recursive(&abs, &target, &cancel, &prog) {
                let _ = fs::remove_file(&info_path);
                return Err(err);
            }
            remove_recursive(&abs).map_err(|e| e.to_string())?;
        } else {
            let _ = fs::remove_file(&info_path);
            return Err(e.to_string());
        }
    }
    Ok(Trashed { original: abs, trashed: target, info: info_path })
}

pub fn trash_original_path(info_dir: &Path, name: &str) -> Option<PathBuf> {
    let s = fs::read_to_string(info_dir.join(format!("{name}.trashinfo"))).ok()?;
    s.lines()
        .find_map(|l| l.strip_prefix("Path="))
        .map(|p| PathBuf::from(url_decode(p)))
}

/// Khôi phục file từ thùng rác về vị trí gốc.
pub fn restore_from_trash(trashed: &Path) -> Result<PathBuf, String> {
    let (_, info) = trash_dirs();
    let name = trashed.file_name().ok_or("?")?.to_string_lossy().to_string();
    let orig = trash_original_path(&info, &name).ok_or("Không tìm thấy thông tin vị trí gốc")?;
    let dest = if fs::symlink_metadata(&orig).is_ok() {
        unique_name(orig.parent().unwrap_or(Path::new("/")), &orig.file_name().unwrap().to_string_lossy())
    } else {
        orig
    };
    if let Some(parent) = dest.parent() {
        let _ = fs::create_dir_all(parent);
    }
    move_path(trashed, &dest)?;
    let _ = fs::remove_file(info.join(format!("{name}.trashinfo")));
    Ok(dest)
}

pub fn undo_trash(t: &Trashed) -> Result<(), String> {
    if let Some(parent) = t.original.parent() {
        let _ = fs::create_dir_all(parent);
    }
    move_path(&t.trashed, &t.original)?;
    let _ = fs::remove_file(&t.info);
    Ok(())
}

pub fn empty_trash() -> Result<(), String> {
    let (files, info) = trash_dirs();
    for d in [&files, &info] {
        if let Ok(rd) = fs::read_dir(d) {
            for e in rd.flatten() {
                let _ = remove_recursive(&e.path());
            }
        }
    }
    Ok(())
}

pub fn trash_is_empty() -> bool {
    fs::read_dir(trash_dirs().0).map(|mut r| r.next().is_none()).unwrap_or(true)
}

pub fn is_in_trash(p: &Path) -> bool {
    p.starts_with(trash_dirs().0)
}

// ───────────────────────── Xoá ─────────────────────────

pub fn remove_recursive(p: &Path) -> std::io::Result<()> {
    let md = fs::symlink_metadata(p)?;
    if md.is_dir() {
        fs::remove_dir_all(p)
    } else {
        fs::remove_file(p)
    }
}

// ───────────────────────── Sao chép / di chuyển ─────────────────────────

/// Tiến độ một tác vụ, chia sẻ giữa luồng nền và UI.
#[derive(Default)]
pub struct Progress {
    pub total_bytes: AtomicU64,
    pub done_bytes: AtomicU64,
    pub total_files: AtomicU64,
    pub done_files: AtomicU64,
    pub current: Mutex<String>,
}

fn move_path(from: &Path, to: &Path) -> Result<(), String> {
    move_path_with(from, to, &AtomicBool::new(false), &Progress::default())
}

/// Đổi tên (tức thì nếu cùng phân vùng); khác phân vùng thì sao chép nhanh rồi xoá nguồn.
fn move_path_with(from: &Path, to: &Path, cancel: &AtomicBool, prog: &Progress) -> Result<(), String> {
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(e) if crate::sys::is_cross_device(&e) => {
            copy_recursive(from, to, cancel, prog)?;
            remove_recursive(from).map_err(|e| e.to_string())
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Sao chép đệ quy bằng bộ máy tốc độ cao (xem `copier`).
pub fn copy_recursive(from: &Path, to: &Path, cancel: &AtomicBool, prog: &Progress) -> Result<(), String> {
    crate::copier::copy_tree(from, to, cancel, prog).map_err(|errs| {
        if errs.iter().any(|e| e == crate::copier::CANCELLED) {
            crate::copier::CANCELLED.to_string()
        } else {
            errs.join("\n")
        }
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TransferKind {
    Copy,
    Move,
    Link,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConflictPolicy {
    /// Giữ cả hai (đổi tên mục mới).
    Rename,
    Overwrite,
    Skip,
}

/// Kết quả: các cặp (nguồn, đích) đã thực hiện — dùng cho hoàn tác.
pub fn transfer(
    kind: TransferKind,
    sources: &[PathBuf],
    dest_dir: &Path,
    policy: ConflictPolicy,
    cancel: &AtomicBool,
    prog: &Progress,
) -> (Vec<(PathBuf, PathBuf)>, Vec<String>) {
    transfer_with(kind, sources, dest_dir, &|_| policy, cancel, prog)
}

/// Như `transfer`, nhưng cách xử lý trùng tên được chọn riêng cho từng mục nguồn.
pub fn transfer_with(
    kind: TransferKind,
    sources: &[PathBuf],
    dest_dir: &Path,
    policy_for: &dyn Fn(&Path) -> ConflictPolicy,
    cancel: &AtomicBool,
    prog: &Progress,
) -> (Vec<(PathBuf, PathBuf)>, Vec<String>) {
    let mut done = Vec::new();
    let mut errors = Vec::new();
    if kind != TransferKind::Copy {
        prog.total_files.store(sources.len() as u64, Ordering::Relaxed);
    }
    for src in sources {
        if cancel.load(Ordering::Relaxed) {
            errors.push("Đã huỷ".into());
            break;
        }
        let Some(name) = src.file_name() else { continue };
        let name = name.to_string_lossy().to_string();
        let mut dest = dest_dir.join(&name);
        let same_dir = src.parent() == Some(dest_dir);
        if kind == TransferKind::Move && same_dir {
            continue;
        }
        if fs::symlink_metadata(&dest).is_ok() {
            match policy_for(src) {
                ConflictPolicy::Skip if !same_dir => continue,
                ConflictPolicy::Overwrite if !same_dir => {
                    if let Err(e) = remove_recursive(&dest) {
                        errors.push(format!("{name}: {e}"));
                        continue;
                    }
                }
                _ => dest = unique_name(dest_dir, &name),
            }
        }
        let r = match kind {
            TransferKind::Copy => copy_recursive(src, &dest, cancel, prog),
            TransferKind::Move => {
                if dest.starts_with(src) {
                    Err("Không thể di chuyển thư mục vào chính nó".into())
                } else {
                    let r = move_path_with(src, &dest, cancel, prog);
                    prog.done_files.fetch_add(1, Ordering::Relaxed);
                    r
                }
            }
            TransferKind::Link => {
                crate::sys::symlink(src, &dest).map_err(|e| e.to_string())
            }
        };
        match r {
            Ok(()) => done.push((src.clone(), dest)),
            Err(e) => {
                if e == crate::copier::CANCELLED {
                    let _ = remove_recursive(&dest);
                }
                errors.push(format!("{name}: {e}"));
            }
        }
    }
    (done, errors)
}

/// Các mục nguồn sẽ bị trùng tên tại thư mục đích.
pub fn conflicts(sources: &[PathBuf], dest_dir: &Path) -> Vec<PathBuf> {
    sources
        .iter()
        .filter(|s| s.parent() != Some(dest_dir))
        .filter_map(|s| s.file_name().map(|n| dest_dir.join(n)))
        .filter(|d| fs::symlink_metadata(d).is_ok())
        .collect()
}

// ───────────────────────── Hoàn tác ─────────────────────────

#[derive(Clone, Debug)]
pub enum UndoOp {
    Rename { from: PathBuf, to: PathBuf },
    Create { path: PathBuf },
    Copy { created: Vec<PathBuf> },
    Move { pairs: Vec<(PathBuf, PathBuf)> },
    Trash { items: Vec<Trashed> },
    /// Đổi tên hàng loạt: các cặp (cũ, mới).
    BatchRename { pairs: Vec<(PathBuf, PathBuf)> },
}

impl UndoOp {
    pub fn label(&self) -> &'static str {
        match self {
            UndoOp::Rename { .. } => "Hoàn tác: Đổi tên",
            UndoOp::Create { .. } => "Hoàn tác: Tạo mới",
            UndoOp::Copy { .. } => "Hoàn tác: Sao chép",
            UndoOp::Move { .. } => "Hoàn tác: Di chuyển",
            UndoOp::Trash { .. } => "Hoàn tác: Chuyển vào Thùng rác",
            UndoOp::BatchRename { .. } => "Hoàn tác: Đổi tên hàng loạt",
        }
    }

    /// Hoàn tác; trả về thao tác "làm lại" tương ứng.
    pub fn undo(&self) -> Result<RedoOp, String> {
        match self {
            UndoOp::Rename { from, to } => {
                fs::rename(to, from).map_err(|e| e.to_string())?;
                Ok(RedoOp::Rename { from: from.clone(), to: to.clone() })
            }
            UndoOp::Create { path } => {
                let t = move_to_trash(path)?;
                Ok(RedoOp::Untrash { items: vec![t], op: Box::new(self.clone()) })
            }
            UndoOp::Copy { created } => {
                let mut items = Vec::new();
                for p in created {
                    items.push(move_to_trash(p)?);
                }
                Ok(RedoOp::Untrash { items, op: Box::new(self.clone()) })
            }
            UndoOp::Move { pairs } => {
                for (src, dst) in pairs.iter().rev() {
                    move_path(dst, src)?;
                }
                Ok(RedoOp::Move { pairs: pairs.clone() })
            }
            UndoOp::Trash { items } => {
                for t in items {
                    undo_trash(t)?;
                }
                Ok(RedoOp::Trash { paths: items.iter().map(|t| t.original.clone()).collect() })
            }
            UndoOp::BatchRename { pairs } => {
                let back: Vec<(PathBuf, PathBuf)> = pairs.iter().map(|(a, b)| (b.clone(), a.clone())).collect();
                crate::rename::apply_pairs(&back)?;
                for (from, to) in &back {
                    crate::tags::path_moved(from, to);
                }
                Ok(RedoOp::BatchRename { pairs: pairs.clone() })
            }
        }
    }
}

/// Thao tác "làm lại" (Ctrl+Shift+Z) sinh ra khi hoàn tác.
#[derive(Clone, Debug)]
pub enum RedoOp {
    Rename { from: PathBuf, to: PathBuf },
    /// Đưa các mục vừa bị hoàn tác (đang nằm trong Thùng rác) về chỗ cũ.
    Untrash { items: Vec<Trashed>, op: Box<UndoOp> },
    Move { pairs: Vec<(PathBuf, PathBuf)> },
    Trash { paths: Vec<PathBuf> },
    BatchRename { pairs: Vec<(PathBuf, PathBuf)> },
}

impl RedoOp {
    pub fn label(&self) -> &'static str {
        match self {
            RedoOp::Rename { .. } => "Làm lại: Đổi tên",
            RedoOp::Untrash { op, .. } => match **op {
                UndoOp::Create { .. } => "Làm lại: Tạo mới",
                _ => "Làm lại: Sao chép",
            },
            RedoOp::Move { .. } => "Làm lại: Di chuyển",
            RedoOp::Trash { .. } => "Làm lại: Chuyển vào Thùng rác",
            RedoOp::BatchRename { .. } => "Làm lại: Đổi tên hàng loạt",
        }
    }

    /// Làm lại; trả về thao tác hoàn tác tương ứng.
    pub fn redo(&self) -> Result<UndoOp, String> {
        match self {
            RedoOp::Rename { from, to } => {
                if fs::symlink_metadata(to).is_ok() {
                    return Err("Tên đích đã tồn tại".into());
                }
                fs::rename(from, to).map_err(|e| e.to_string())?;
                Ok(UndoOp::Rename { from: from.clone(), to: to.clone() })
            }
            RedoOp::Untrash { items, op } => {
                for t in items {
                    if fs::symlink_metadata(&t.original).is_ok() {
                        return Err(format!("\"{}\" đã tồn tại", t.original.display()));
                    }
                    undo_trash(t)?;
                }
                Ok((**op).clone())
            }
            RedoOp::Move { pairs } => {
                for (src, dst) in pairs {
                    if fs::symlink_metadata(dst).is_ok() {
                        return Err(format!("\"{}\" đã tồn tại", dst.display()));
                    }
                    move_path(src, dst)?;
                }
                Ok(UndoOp::Move { pairs: pairs.clone() })
            }
            RedoOp::Trash { paths } => {
                let mut items = Vec::new();
                for p in paths {
                    items.push(move_to_trash(p)?);
                }
                Ok(UndoOp::Trash { items })
            }
            RedoOp::BatchRename { pairs } => {
                crate::rename::apply_pairs(pairs)?;
                for (from, to) in pairs {
                    crate::tags::path_moved(from, to);
                }
                Ok(UndoOp::BatchRename { pairs: pairs.clone() })
            }
        }
    }
}

// ───────────────────────── Mở file / ứng dụng ─────────────────────────

fn spawn_detached(mut cmd: Command) -> Result<(), String> {
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    cmd.spawn().map(|_| ()).map_err(|e| e.to_string())
}

pub fn open_default(path: &Path) -> Result<(), String> {
    spawn_detached(crate::sys::open_command(path))
}

/// File chạy được, nhận diện theo nội dung (không theo đuôi).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExecKind {
    /// Chương trình Linux (ELF), gồm cả AppImage.
    Native,
    /// Văn bản có dòng `#!`.
    Script,
    /// Chương trình Windows (.exe).
    Windows,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RunVia {
    Direct,
    Terminal,
    Wine,
}

/// Loại chương trình của `path`, `None` nếu không phải (hoặc không phải Linux: để hệ điều hành tự mở).
pub fn exec_kind(path: &Path) -> Option<ExecKind> {
    use std::io::Read;
    if !cfg!(target_os = "linux") || !path.is_file() {
        return None;
    }
    let mut h = Vec::new();
    std::fs::File::open(path).ok()?.take(20).read_to_end(&mut h).ok()?;
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    if h.starts_with(b"\x7fELF") && h.len() >= 18 {
        let ty = if h[5] == 2 { u16::from_be_bytes([h[16], h[17]]) } else { u16::from_le_bytes([h[16], h[17]]) };
        // 2 = chương trình; 3 = PIE hoặc thư viện .so; còn lại là file .o, core dump.
        let lib = name.ends_with(".so") || name.contains(".so.");
        return (ty == 2 || (ty == 3 && !lib)).then_some(ExecKind::Native);
    }
    if h.starts_with(b"#!") {
        return Some(ExecKind::Script);
    }
    (h.starts_with(b"MZ") && name.ends_with(".exe")).then_some(ExecKind::Windows)
}

/// Người dùng hiện tại có quyền chạy file này?
pub fn can_execute(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::CString::new(path.as_os_str().as_bytes()).is_ok_and(|c| unsafe { libc::access(c.as_ptr(), libc::X_OK) } == 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        true
    }
}

pub fn has_wine() -> bool {
    which("wine")
}

/// Chạy `cmd` tách rời và chờ tối đa 3 giây: `Some(mã thoát)` nếu nó đã kết thúc trong lúc đó.
/// Gọi ở luồng nền.
fn spawn_watched(mut cmd: Command) -> Result<Option<std::process::ExitStatus>, String> {
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_secs(3) {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            return Ok(Some(st));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // Vẫn đang chạy: để một luồng chờ nốt, tránh tiến trình zombie.
    std::thread::spawn(move || child.wait());
    Ok(None)
}

/// Chạy chương trình trong thư mục chứa nó. `Ok(Some(..))` = lời nhắn cần hiện. Gọi ở luồng nền.
pub fn run_program(path: &Path, via: RunVia) -> Result<Option<String>, String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
    let mut c = match via {
        RunVia::Direct => Command::new(path),
        RunVia::Wine => {
            let mut c = Command::new("wine");
            c.arg(path);
            c
        }
        RunVia::Terminal => {
            let (term, flag) = [("x-terminal-emulator", "-e"), ("konsole", "-e"), ("gnome-terminal", "--"), ("kitty", "--"), ("alacritty", "-e"), ("xterm", "-e")]
                .into_iter()
                .find(|(t, _)| which(t))
                .ok_or("Không tìm thấy trình giả lập terminal")?;
            let mut c = Command::new(term);
            // Giữ cửa sổ lại để đọc được kết quả.
            c.arg(flag)
                .args(["sh", "-c", "\"$0\"; printf '\\n[Mã thoát %s] Nhấn Enter để đóng… ' \"$?\"; read -r _"])
                .arg(path);
            c
        }
    };
    if let Some(dir) = path.parent() {
        c.current_dir(dir);
    }
    let st = spawn_watched(c).map_err(|e| format!("Không chạy được \"{name}\": {e}"))?;
    match st {
        None => Ok(None),
        Some(_) if via == RunVia::Terminal => Ok(None),
        Some(s) if s.success() => Ok((via == RunVia::Direct)
            .then(|| format!("\"{name}\" đã chạy xong. Nếu đây là chương trình dòng lệnh, chọn \"Chạy trong Terminal\" ở menu chuột phải để xem kết quả."))),
        Some(s) => {
            let why = s.code().map(|c| format!("mã lỗi {c}")).unwrap_or_else(|| "bị dừng đột ngột".into());
            let tip = if via == RunVia::Direct { " Chọn \"Chạy trong Terminal\" ở menu chuột phải để xem lỗi." } else { "" };
            Err(format!("\"{name}\" thoát ngay sau khi chạy ({why}).{tip}"))
        }
    }
}

/// Mở file khi nhấp đúp: chương trình thì chạy, còn lại giao cho ứng dụng mặc định.
/// `Ok(Some(..))` = lời nhắn cần hiện. Có thể chờ tới 3 giây → gọi ở luồng nền.
pub fn open_or_run(path: &Path, mime: &str) -> Result<Option<String>, String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
    match exec_kind(path) {
        Some(ExecKind::Native) if can_execute(path) => return run_program(path, RunVia::Direct),
        Some(ExecKind::Native) => {
            return Err(format!("\"{name}\" là chương trình nhưng chưa có quyền chạy. Mở Thuộc tính, tích \"Chạy\" cho chủ sở hữu rồi áp dụng."));
        }
        Some(ExecKind::Windows) => {
            // Các tên MIME khác nhau của cùng loại .exe.
            for m in [mime, "application/vnd.microsoft.portable-executable", "application/x-ms-dos-executable", "application/x-msdownload"] {
                if let Some(app) = apps_for_mime(m, None).first() {
                    return launch_app(app, &[path.to_path_buf()]).map(|_| None);
                }
            }
            if has_wine() {
                return run_program(path, RunVia::Wine);
            }
            return Err(format!("\"{name}\" là chương trình Windows. Cần cài Wine hoặc Bottles để chạy."));
        }
        _ => {}
    }
    match spawn_watched(crate::sys::open_command(path))? {
        // `explorer` trên Windows trả mã khác 0 cả khi mở được.
        Some(s) if !s.success() && !cfg!(windows) => {
            Err(format!("Không có ứng dụng nào mở được \"{name}\". Chọn ứng dụng ở menu chuột phải → Mở bằng, nếu có."))
        }
        _ => Ok(None),
    }
}

fn which(bin: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
        .unwrap_or(false)
}

pub fn open_terminal(dir: &Path) -> Result<(), String> {
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(t) = std::env::var("TERMINAL") {
        candidates.push(t);
    }
    candidates.extend(
        ["konsole", "gnome-terminal", "cosmic-term", "kitty", "alacritty", "wezterm", "xfce4-terminal", "tilix", "x-terminal-emulator", "xterm"]
            .iter()
            .map(|s| s.to_string()),
    );
    for t in candidates {
        if which(&t) {
            let mut c = Command::new(&t);
            c.current_dir(dir);
            if t == "konsole" {
                c.arg("--workdir").arg(dir);
            }
            return spawn_detached(c);
        }
    }
    Err("Không tìm thấy trình giả lập terminal".into())
}

/// Một ứng dụng đọc từ file .desktop.
#[derive(Clone, Debug)]
pub struct AppInfo {
    pub id: String,
    pub name: String,
    pub exec: String,
    pub icon: String,
    pub terminal: bool,
}

struct AppIndex {
    by_mime: HashMap<String, Vec<Arc<AppInfo>>>,
    defaults: HashMap<String, String>,
}

static APPS: OnceLock<AppIndex> = OnceLock::new();

fn app_dirs() -> Vec<PathBuf> {
    let mut v = vec![places::data_home().join("applications")];
    let sys = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    for d in sys.split(':').filter(|d| !d.is_empty()) {
        v.push(PathBuf::from(d).join("applications"));
    }
    v.push(PathBuf::from("/var/lib/flatpak/exports/share/applications"));
    v
}

fn parse_desktop(path: &Path, id: String) -> Option<(AppInfo, Vec<String>)> {
    let s = fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    let (mut name, mut name_vi, mut exec, mut icon, mut mimes) = (None, None, None, String::new(), Vec::new());
    let mut terminal = false;
    for line in s.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        match k.trim() {
            "Name" => name = Some(v.to_string()),
            "Name[vi]" => name_vi = Some(v.to_string()),
            "Exec" => exec = Some(v.to_string()),
            "Icon" => icon = v.to_string(),
            "MimeType" => mimes = v.split(';').filter(|m| !m.is_empty()).map(String::from).collect(),
            "Terminal" => terminal = v.trim() == "true",
            "NoDisplay" | "Hidden" if v.trim() == "true" => return None,
            "Type" if v.trim() != "Application" => return None,
            _ => {}
        }
    }
    Some((AppInfo { id, name: name_vi.or(name)?, exec: exec?, icon, terminal }, mimes))
}

fn build_index() -> AppIndex {
    let mut by_mime: HashMap<String, Vec<Arc<AppInfo>>> = HashMap::new();
    let mut seen = std::collections::HashSet::new();
    for dir in app_dirs() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("desktop") {
                continue;
            }
            let id = e.file_name().to_string_lossy().to_string();
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Some((app, mimes)) = parse_desktop(&p, id) {
                let app = Arc::new(app);
                for m in mimes {
                    by_mime.entry(m).or_default().push(app.clone());
                }
            }
        }
    }
    // Ứng dụng mặc định từ mimeapps.list, theo thứ tự ưu tiên của chuẩn freedesktop: mỗi thư mục
    // (config người dùng → config hệ thống → data người dùng → data hệ thống) xét
    // `<desktop>-mimeapps.list` trước `mimeapps.list`. Bỏ qua ứng dụng chưa cài.
    let mut defaults = HashMap::new();
    for l in mimeapps_lists() {
        let Ok(s) = fs::read_to_string(&l) else { continue };
        let mut sect = "";
        for line in s.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                sect = if line == "[Default Applications]" { "d" } else { "" };
                continue;
            }
            if sect != "d" {
                continue;
            }
            if let Some((m, apps)) = line.split_once('=') {
                if let Some(first) = apps.split(';').map(str::trim).find(|a| seen.contains(*a)) {
                    defaults.entry(m.trim().to_string()).or_insert_with(|| first.to_string());
                }
            }
        }
    }
    AppIndex { by_mime, defaults }
}

fn mimeapps_lists() -> Vec<PathBuf> {
    let desktops: Vec<String> = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .filter(|d| !d.is_empty())
        .map(|d| d.to_lowercase())
        .collect();
    let split = |var: &str, def: &str| -> Vec<PathBuf> {
        let v = std::env::var(var).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| def.into());
        v.split(':').filter(|d| !d.is_empty()).map(PathBuf::from).collect()
    };
    let mut dirs = vec![places::config_home()];
    dirs.extend(split("XDG_CONFIG_DIRS", "/etc/xdg"));
    dirs.push(places::data_home().join("applications"));
    dirs.extend(split("XDG_DATA_DIRS", "/usr/local/share:/usr/share").into_iter().map(|d| d.join("applications")));
    let mut v = Vec::new();
    for d in &dirs {
        for de in &desktops {
            v.push(d.join(format!("{de}-mimeapps.list")));
        }
        v.push(d.join("mimeapps.list"));
    }
    // Định dạng cũ (defaults.list), ưu tiên thấp nhất.
    v.push(places::data_home().join("applications/defaults.list"));
    v.extend(split("XDG_DATA_DIRS", "/usr/local/share:/usr/share").into_iter().map(|d| d.join("applications/defaults.list")));
    v
}

/// Trình quản lý file (kể cả KDE Files): khi là ứng dụng mặc định của file nén, "mở" nghĩa là
/// giải nén tại chỗ — KDE Files tự làm thay vì để `xdg-open` bật một trình quản lý file khác.
const FILE_MANAGERS: &[&str] = &[
    "org.gnome.Nautilus.desktop",
    "nautilus.desktop",
    "kde-files.desktop",
    "org.kde.dolphin.desktop",
    "nemo.desktop",
    "caja.desktop",
    "thunar.desktop",
    "pcmanfm.desktop",
    "pcmanfm-qt.desktop",
    "com.system76.CosmicFiles.desktop",
];

/// Ứng dụng mặc định của loại MIME này là một trình quản lý file?
pub fn default_is_file_manager(mime: &str) -> bool {
    default_for(mime).is_some_and(|d| FILE_MANAGERS.contains(&d.as_str()))
}

/// Ứng dụng mặc định người dùng vừa đặt trong phiên này (chỉ mục `APPS` chỉ dựng một lần).
static DEFAULT_OVERRIDES: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

fn default_for(mime: &str) -> Option<String> {
    if let Some((_, id)) = DEFAULT_OVERRIDES.lock().ok()?.iter().rev().find(|(m, _)| m == mime) {
        return Some(id.clone());
    }
    APPS.get_or_init(build_index).defaults.get(mime).cloned()
}

/// Đặt `app` làm ứng dụng mặc định của loại MIME (ghi `mimeapps.list`).
pub fn set_default_app(mime: &str, app: &AppInfo) -> Result<(), String> {
    crate::defaults::set_default_app(mime, &app.id)?;
    if let Ok(mut o) = DEFAULT_OVERRIDES.lock() {
        o.push((mime.to_string(), app.id.clone()));
    }
    Ok(())
}

/// Khởi tạo chỉ mục ứng dụng trên luồng nền (gọi lúc khởi động).
pub fn warm_app_index() {
    std::thread::spawn(|| {
        APPS.get_or_init(build_index);
    });
}

/// Danh sách ứng dụng có thể mở loại MIME này (mặc định đứng đầu).
pub fn apps_for_mime(mime: &str, parent: Option<&str>) -> Vec<Arc<AppInfo>> {
    let idx = APPS.get_or_init(build_index);
    let mut v: Vec<Arc<AppInfo>> = Vec::new();
    for m in [Some(mime), parent].into_iter().flatten() {
        if let Some(list) = idx.by_mime.get(m) {
            for a in list {
                if !v.iter().any(|x| x.id == a.id) {
                    v.push(a.clone());
                }
            }
        }
    }
    if let Some(def) = default_for(mime) {
        if let Some(pos) = v.iter().position(|a| a.id == def) {
            let a = v.remove(pos);
            v.insert(0, a);
        }
    }
    v
}

/// Chạy ứng dụng với danh sách file (thay thế mã %f %F %u %U của Exec).
pub fn launch_app(app: &AppInfo, files: &[PathBuf]) -> Result<(), String> {
    let mut args: Vec<String> = Vec::new();
    let mut used = false;
    for tok in shell_split(&app.exec) {
        match tok.as_str() {
            "%f" | "%u" => {
                if let Some(f) = files.first() {
                    args.push(f.to_string_lossy().into());
                }
                used = true;
            }
            "%F" | "%U" => {
                args.extend(files.iter().map(|f| f.to_string_lossy().to_string()));
                used = true;
            }
            "%i" | "%c" | "%k" | "%d" | "%D" | "%n" | "%N" | "%v" | "%m" => {}
            t => args.push(t.replace("%%", "%")),
        }
    }
    if !used {
        args.extend(files.iter().map(|f| f.to_string_lossy().to_string()));
    }
    if args.is_empty() {
        return Err("Lệnh Exec rỗng".into());
    }
    let mut c = if app.terminal {
        let mut c = Command::new("x-terminal-emulator");
        c.arg("-e");
        c.args(&args);
        c
    } else {
        let mut c = Command::new(&args[0]);
        c.args(&args[1..]);
        c
    };
    if let Some(dir) = files.first().and_then(|f| f.parent()) {
        c.current_dir(dir);
    }
    spawn_detached(c)
}

fn shell_split(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => quote = !quote,
            '\\' if quote => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            ' ' if !quote => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Đọc danh sách đường dẫn từ chuỗi clipboard (text/uri-list hoặc đường dẫn tuyệt đối).
pub fn parse_clipboard_paths(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            if let Some(rest) = l.strip_prefix("file://") {
                Some(PathBuf::from(url_decode(rest)))
            } else if l.starts_with('/') {
                Some(PathBuf::from(l))
            } else {
                None
            }
        })
        .filter(|p| fs::symlink_metadata(p).is_ok())
        .collect()
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kdefiles-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn ext_split() {
        assert_eq!(split_ext("a.txt"), ("a", "txt"));
        assert_eq!(split_ext("a.tar.gz"), ("a", "tar.gz"));
        assert_eq!(split_ext(".bashrc"), (".bashrc", ""));
        assert_eq!(split_ext("noext"), ("noext", ""));
    }

    #[test]
    fn unique_and_transfer_and_undo() {
        let d = tmp("xfer");
        let src = d.join("src");
        let dst = d.join("dst");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("a.txt"), b"hello").unwrap();
        fs::write(src.join("sub/b.txt"), b"world").unwrap();
        assert_eq!(unique_name(&src, "a.txt"), src.join("a (1).txt"));

        let cancel = AtomicBool::new(false);
        let prog = Progress::default();
        let (done, errs) = transfer(TransferKind::Copy, &[src.join("a.txt"), src.join("sub")], &dst, ConflictPolicy::Rename, &cancel, &prog);
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(done.len(), 2);
        assert_eq!(fs::read(dst.join("sub/b.txt")).unwrap(), b"world");
        assert_eq!(prog.done_files.load(Ordering::Relaxed), 2);

        // Trùng tên → giữ cả hai.
        let (done2, _) = transfer(TransferKind::Copy, &[src.join("a.txt")], &dst, ConflictPolicy::Rename, &cancel, &prog);
        assert_eq!(done2[0].1, dst.join("a (1).txt"));
        // Bỏ qua.
        let (done3, _) = transfer(TransferKind::Copy, &[src.join("a.txt")], &dst, ConflictPolicy::Skip, &cancel, &prog);
        assert!(done3.is_empty());

        // Chọn riêng từng mục: a.txt ghi đè, sub bỏ qua.
        fs::write(src.join("a.txt"), b"moi hon").unwrap();
        let pick = |p: &Path| if p.ends_with("a.txt") { ConflictPolicy::Overwrite } else { ConflictPolicy::Skip };
        let (done4, e4) = transfer_with(TransferKind::Copy, &[src.join("a.txt"), src.join("sub")], &dst, &pick, &cancel, &prog);
        assert!(e4.is_empty(), "{e4:?}");
        assert_eq!(done4, vec![(src.join("a.txt"), dst.join("a.txt"))]);
        assert_eq!(fs::read(dst.join("a.txt")).unwrap(), b"moi hon");

        // Di chuyển + hoàn tác.
        let (moved, _) = transfer(TransferKind::Move, &[src.join("a.txt")], &d, ConflictPolicy::Rename, &cancel, &prog);
        assert!(d.join("a.txt").exists() && !src.join("a.txt").exists());
        let redo = UndoOp::Move { pairs: moved }.undo().unwrap();
        assert!(src.join("a.txt").exists());
        // Làm lại rồi hoàn tác lần nữa.
        let undo2 = redo.redo().unwrap();
        assert!(d.join("a.txt").exists() && !src.join("a.txt").exists());
        undo2.undo().unwrap();
        assert!(src.join("a.txt").exists() && !d.join("a.txt").exists());

        // Không cho chép thư mục vào chính nó.
        let (_, e) = transfer(TransferKind::Copy, &[src.clone()], &src.join("sub"), ConflictPolicy::Rename, &cancel, &prog);
        assert!(!e.is_empty());

        // Đổi tên.
        let r = rename(&src.join("a.txt"), "c.txt").unwrap();
        assert!(r.exists());
        assert!(rename(&r, "x/y").is_err());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn trash_roundtrip() {
        let d = tmp("trash");
        // SAFETY: test duy nhất đổi biến môi trường này.
        unsafe { std::env::set_var("XDG_DATA_HOME", d.join("data")) };
        let f = d.join("doc.txt");
        fs::write(&f, b"x").unwrap();
        let t = move_to_trash(&f).unwrap();
        assert!(!f.exists() && t.trashed.exists() && t.info.exists());
        assert_eq!(trash_original_path(&d.join("data/Trash/info"), "doc.txt").unwrap(), f);
        // Trùng tên trong thùng rác.
        fs::write(&f, b"y").unwrap();
        let t2 = move_to_trash(&f).unwrap();
        assert_ne!(t.trashed, t2.trashed);
        undo_trash(&t2).unwrap();
        assert_eq!(fs::read(&f).unwrap(), b"y");
        fs::remove_file(&f).unwrap();
        restore_from_trash(&t.trashed).unwrap();
        assert_eq!(fs::read(&f).unwrap(), b"x");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn clipboard_parse() {
        let d = tmp("clip");
        fs::write(d.join("a b.txt"), b"").unwrap();
        let text = format!("file://{}/a%20b.txt\n/nonexistent/zzz\n", d.display());
        assert_eq!(parse_clipboard_paths(&text), vec![d.join("a b.txt")]);
        let _ = fs::remove_dir_all(&d);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod copy_bench {
    //! So sánh bộ máy cũ và mới.
    //! cargo test --release copy_bench -- --ignored --nocapture --test-threads=1
    use super::*;
    use std::time::Instant;

    mod legacy {
        use super::super::*;
        use std::io::Read;
        pub fn measure(p: &Path, prog: &Progress) {
            let Ok(md) = fs::symlink_metadata(p) else { return };
            if md.is_dir() {
                if let Ok(rd) = fs::read_dir(p) {
                    for e in rd.flatten() {
                        measure(&e.path(), prog);
                    }
                }
            } else {
                prog.total_bytes.fetch_add(md.len(), Ordering::Relaxed);
                prog.total_files.fetch_add(1, Ordering::Relaxed);
            }
        }

        pub fn copy_file(from: &Path, to: &Path, cancel: &AtomicBool, prog: &Progress) -> Result<(), String> {
            let md = fs::metadata(from).map_err(|e| e.to_string())?;
            let len = md.len();
            if len < 16 * 1024 * 1024 {
                // fs::copy dùng copy_file_range (nhanh, có thể reflink).
                fs::copy(from, to).map_err(|e| format!("{}: {e}", from.display()))?;
                prog.done_bytes.fetch_add(len, Ordering::Relaxed);
            } else {
                let mut src = fs::File::open(from).map_err(|e| e.to_string())?;
                let mut dst = fs::File::create(to).map_err(|e| e.to_string())?;
                let mut buf = vec![0u8; 4 * 1024 * 1024];
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        drop(dst);
                        let _ = fs::remove_file(to);
                        return Err("Đã huỷ".into());
                    }
                    let n = src.read(&mut buf).map_err(|e| e.to_string())?;
                    if n == 0 {
                        break;
                    }
                    dst.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                    prog.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
                }
                let _ = dst.set_permissions(md.permissions());
            }
            prog.done_files.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        pub fn copy_recursive_old(from: &Path, to: &Path, cancel: &AtomicBool, prog: &Progress) -> Result<(), String> {
            if cancel.load(Ordering::Relaxed) {
                return Err("Đã huỷ".into());
            }
            if to.starts_with(from) && to != from {
                return Err("Không thể sao chép thư mục vào chính nó".into());
            }
            *prog.current.lock().unwrap() = from.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let md = fs::symlink_metadata(from).map_err(|e| e.to_string())?;
            if md.file_type().is_symlink() {
                let target = fs::read_link(from).map_err(|e| e.to_string())?;
                std::os::unix::fs::symlink(target, to).map_err(|e| e.to_string())?;
                prog.done_files.fetch_add(1, Ordering::Relaxed);
            } else if md.is_dir() {
                fs::create_dir_all(to).map_err(|e| e.to_string())?;
                let _ = fs::set_permissions(to, md.permissions());
                for e in fs::read_dir(from).map_err(|e| e.to_string())?.flatten() {
                    copy_recursive_old(&e.path(), &to.join(e.file_name()), cancel, prog)?;
                }
            } else {
                copy_file(from, to, cancel, prog)?;
            }
            Ok(())
        }


    }

    fn make_dataset(root: &Path) {
        if root.join(".ready").exists() {
            return;
        }
        let _ = fs::remove_dir_all(root);
        fs::create_dir_all(root.join("small")).unwrap();
        fs::create_dir_all(root.join("medium")).unwrap();
        let blob: Vec<u8> = (0..4096u32).map(|i| (i * 31 % 251) as u8).collect();
        for i in 0..20_000 {
            fs::write(root.join(format!("small/f{i}.txt")), &blob).unwrap();
        }
        let mb: Vec<u8> = (0..1024 * 1024u32).map(|i| (i * 7 % 253) as u8).collect();
        for i in 0..200 {
            fs::write(root.join(format!("medium/m{i}.bin")), &mb).unwrap();
        }
        let mut f = fs::File::create(root.join("big.bin")).unwrap();
        for _ in 0..1024 {
            f.write_all(&mb).unwrap();
        }
        fs::write(root.join(".ready"), b"").unwrap();
    }

    fn run(label: &str, src: &Path, dst: &Path, f: &dyn Fn(&Path, &Path)) -> f64 {
        let _ = remove_recursive(dst);
        unsafe { libc::sync() };
        let t = Instant::now();
        f(src, dst);
        let secs = t.elapsed().as_secs_f64();
        println!("  {label:<34} {:>8.3} s", secs);
        let _ = remove_recursive(dst);
        unsafe { libc::sync() };
        secs
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn detects_and_runs_programs() {
        let d = std::env::temp_dir().join(format!("kdefiles-exec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let elf = |ty: u8| {
            let mut v = b"\x7fELF\x02\x01\x01".to_vec();
            v.resize(16, 0);
            v.extend([ty, 0, 62, 0]);
            v
        };
        let put = |n: &str, b: &[u8]| {
            std::fs::write(d.join(n), b).unwrap();
            d.join(n)
        };
        assert_eq!(exec_kind(&put("app", &elf(2))), Some(ExecKind::Native));
        assert_eq!(exec_kind(&put("pie", &elf(3))), Some(ExecKind::Native));
        assert_eq!(exec_kind(&put("lib.so.1", &elf(3))), None);
        assert_eq!(exec_kind(&put("a.o", &elf(1))), None);
        assert_eq!(exec_kind(&put("a.exe", b"MZ\x90\x00")), Some(ExecKind::Windows));
        assert_eq!(exec_kind(&put("a.txt", b"xin chao")), None);
        // Chưa có quyền chạy → báo lỗi thay vì im lặng.
        assert!(open_or_run(&d.join("app"), "").unwrap_err().contains("quyền chạy"));
        // Chương trình thật: chạy xong và chạy lỗi.
        std::fs::copy("/bin/true", d.join("ok")).unwrap();
        std::fs::copy("/bin/false", d.join("hong")).unwrap();
        assert!(open_or_run(&d.join("ok"), "").unwrap().is_some());
        assert!(open_or_run(&d.join("hong"), "").unwrap_err().contains("mã lỗi 1"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    #[ignore]
    fn copy_bench() {
        let base = std::env::var("COPY_BENCH_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/copybench"));
        let data = base.join("data");
        make_dataset(&data);
        let cases = [("20.000 file × 4 KiB", data.join("small")), ("200 file × 1 MiB", data.join("medium")), ("1 file × 1 GiB", data.join("big.bin"))];
        for (name, src) in cases {
            println!("{name}:");
            let dst = base.join("out");
            let old = run("cũ (tuần tự, read/write ≥16MiB)", &src, &dst, &|s, d| {
                let c = AtomicBool::new(false);
                let p = Progress::default();
                legacy::measure(s, &p);
                legacy::copy_recursive_old(s, d, &c, &p).unwrap();
            });
            let new = run("mới (copier)", &src, &dst, &|s, d| {
                copy_recursive(s, d, &AtomicBool::new(false), &Progress::default()).unwrap();
            });
            let cp = run("cp -r (GNU coreutils)", &src, &dst, &|s, d| {
                assert!(std::process::Command::new("cp").arg("-r").arg(s).arg(d).status().unwrap().success());
            });
            println!("  → nhanh hơn cũ {:.1}×, so với cp {:.2}×", old / new, cp / new);
        }
    }
}
