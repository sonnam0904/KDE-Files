//! Bộ máy sao chép tốc độ cao.
//!
//! Cách làm (theo thứ tự ưu tiên cho mỗi file):
//! 1. `ioctl(FICLONE)` — reflink/CoW: tức thì trên btrfs, XFS, bcachefs (không ghi dữ liệu).
//! 2. `copy_file_range` theo khối 8 MiB — dữ liệu đi thẳng trong kernel (không qua userspace),
//!    NFS/SMB có thể sao chép phía server.
//! 3. Dự phòng `read`/`write` với buffer 1 MiB dùng lại theo luồng + `posix_fadvise(SEQUENTIAL)`.
//!
//! Kết quả thử nghiệm FICLONE / copy_file_range được nhớ theo cặp thiết bị (st_dev) để không tốn
//! syscall thất bại cho từng file. Cây thư mục chỉ duyệt một lần (lập kế hoạch → thực thi).
//! File được sao chép song song (tối đa 8 luồng trên SSD). Trên HDD: file nhỏ 4 luồng, file lớn
//! tuần tự để tránh đầu đọc nhảy liên tục.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
#[cfg(target_os = "linux")]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use rayon::prelude::*;

use crate::ops::Progress;

/// 8 MiB: đo trên NVMe ext4 nhanh hơn chút so với 64 MiB và cho tiến độ/huỷ mượt hơn.
const CHUNK: usize = 8 * 1024 * 1024;
const FALLBACK_BUF: usize = 1024 * 1024;
/// FICLONE = _IOW(0x94, 9, int)
#[cfg(target_os = "linux")]
const FICLONE: libc::c_ulong = 0x4004_9409;

pub const CANCELLED: &str = "Đã huỷ";

enum Item {
    Dir { dst: PathBuf, mode: u32, atime: i64, mtime: i64 },
    File { src: PathBuf, dst: PathBuf, size: u64, mode: u32, atime: i64, mtime: i64 },
    Symlink { target: PathBuf, dst: PathBuf },
}

/// Duyệt cây nguồn một lần, ghi lại các việc cần làm (thư mục cha luôn đứng trước con).
fn plan(src: &Path, dst: &Path, items: &mut Vec<Item>, prog: &Progress) -> io::Result<()> {
    let md = fs::symlink_metadata(src)?;
    let ft = md.file_type();
    if ft.is_symlink() {
        items.push(Item::Symlink { target: fs::read_link(src)?, dst: dst.to_path_buf() });
        prog.total_files.fetch_add(1, Ordering::Relaxed);
    } else if ft.is_dir() {
        items.push(Item::Dir { dst: dst.to_path_buf(), mode: crate::sys::mode(&md), atime: crate::sys::atime(&md), mtime: crate::sys::mtime(&md) });
        for e in fs::read_dir(src)? {
            let e = e?;
            plan(&e.path(), &dst.join(e.file_name()), items, prog)?;
        }
    } else {
        prog.total_files.fetch_add(1, Ordering::Relaxed);
        prog.total_bytes.fetch_add(md.len(), Ordering::Relaxed);
        items.push(Item::File {
            src: src.to_path_buf(),
            dst: dst.to_path_buf(),
            size: md.len(),
            mode: crate::sys::mode(&md),
            atime: crate::sys::atime(&md),
            mtime: crate::sys::mtime(&md),
        });
    }
    Ok(())
}

// ───────────────────────── Khả năng theo cặp thiết bị ─────────────────────────

#[derive(Clone, Copy, Default)]
struct Caps {
    /// None = chưa thử.
    clone: Option<bool>,
    cfr: Option<bool>,
}

fn caps_table() -> &'static Mutex<HashMap<(u64, u64), Caps>> {
    static T: OnceLock<Mutex<HashMap<(u64, u64), Caps>>> = OnceLock::new();
    T.get_or_init(|| Mutex::new(HashMap::new()))
}

fn get_caps(key: (u64, u64)) -> Caps {
    caps_table().lock().unwrap().get(&key).copied().unwrap_or_default()
}

fn set_caps(key: (u64, u64), f: impl FnOnce(&mut Caps)) {
    f(caps_table().lock().unwrap().entry(key).or_default());
}

/// Ổ quay (HDD)? Đọc /sys/dev/block/MAJ:MIN/queue/rotational (phân vùng thì xem thiết bị cha).
#[cfg(not(target_os = "linux"))]
fn is_rotational(_dev: u64) -> bool {
    false
}

#[cfg(target_os = "linux")]
fn is_rotational(dev: u64) -> bool {
    let (maj, min) = (libc::major(dev), libc::minor(dev));
    let base = PathBuf::from(format!("/sys/dev/block/{maj}:{min}"));
    for p in [base.join("queue/rotational"), base.join("../queue/rotational")] {
        if let Ok(s) = fs::read_to_string(&p) {
            return s.trim() == "1";
        }
    }
    false // thiết bị ảo/không xác định (tmpfs, NFS…) → coi như không quay
}

/// (số luồng cho file nhỏ, file lớn có được chạy song song không).
/// Đo trên máy: kể cả HDD, ghi nhiều file nhỏ song song vẫn nhanh hơn ~15% (ext4 gộp ghi),
/// nhưng đọc song song nhiều file lớn trên HDD làm đầu đọc nhảy liên tục → file lớn chạy tuần tự.
fn parallelism(src_dev: u64, dst_dev: u64) -> (usize, bool) {
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    // Cho phép ép số luồng (tinh chỉnh / đo đạc).
    if let Some(n) = std::env::var("KDEFILES_COPY_THREADS").ok().and_then(|v| v.parse::<usize>().ok()) {
        return (n.max(1), n > 1);
    }
    if is_rotational(src_dev) || is_rotational(dst_dev) {
        (4.min(cores), false)
    } else {
        (cores.clamp(2, 8), true)
    }
}

/// File từ ngưỡng này trở lên coi là "lớn".
const LARGE_FILE: u64 = 8 * 1024 * 1024;

// ───────────────────────── Sao chép một file ─────────────────────────

/// Bản dùng chung cho macOS/Windows: đọc/ghi theo khối (có tiến độ + huỷ), giữ quyền và thời gian.
#[cfg(not(target_os = "linux"))]
fn copy_file_fast(
    src: &Path,
    dst: &Path,
    _size: u64,
    mode: u32,
    times: (i64, i64),
    cancel: &AtomicBool,
    prog: &Progress,
) -> io::Result<()> {
    let mut s = File::open(src)?;
    let mut d = File::create(dst)?;
    let mut buf = vec![0u8; FALLBACK_BUF];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other(CANCELLED));
        }
        let n = s.read(&mut buf)?;
        if n == 0 {
            break;
        }
        d.write_all(&buf[..n])?;
        prog.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
    }
    drop(d);
    crate::sys::set_times(dst, times.0, times.1);
    let _ = crate::sys::set_mode(dst, mode);
    Ok(())
}

#[cfg(target_os = "linux")]
fn copy_file_fast(
    src: &Path,
    dst: &Path,
    size: u64,
    mode: u32,
    times: (i64, i64),
    cancel: &AtomicBool,
    prog: &Progress,
) -> io::Result<()> {
    let s = File::open(src)?;
    let d = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(mode & 0o7777).open(dst)?;
    let key = (s.metadata()?.dev(), d.metadata()?.dev());
    let caps = get_caps(key);
    let (sfd, dfd) = (s.as_raw_fd(), d.as_raw_fd());

    let mut copied: u64 = 0;
    let mut done = false;

    // 1) Reflink.
    if caps.clone != Some(false) && size > 0 {
        let r = unsafe { libc::ioctl(dfd, FICLONE as _, sfd) };
        if r == 0 {
            set_caps(key, |c| c.clone = Some(true));
            prog.done_bytes.fetch_add(size, Ordering::Relaxed);
            copied = size;
            done = true;
        } else {
            set_caps(key, |c| c.clone = Some(false));
        }
    }

    // 2) copy_file_range trong kernel.
    if !done && caps.cfr != Some(false) {
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::Error::other(CANCELLED));
            }
            let n = unsafe {
                libc::copy_file_range(sfd, std::ptr::null_mut(), dfd, std::ptr::null_mut(), CHUNK, 0)
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                let unsupported = matches!(
                    err.raw_os_error(),
                    Some(libc::EXDEV | libc::ENOSYS | libc::EOPNOTSUPP | libc::EINVAL | libc::EPERM)
                );
                if unsupported && copied == 0 {
                    set_caps(key, |c| c.cfr = Some(false));
                    break;
                }
                return Err(err);
            }
            if n == 0 {
                // File trong /proc, /sys báo size 0 nhưng có dữ liệu → để read/write xử lý.
                done = copied > 0 || size == 0;
                if done {
                    set_caps(key, |c| c.cfr = Some(true));
                }
                break;
            }
            copied += n as u64;
            prog.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
        }
    }

    // 3) Dự phòng read/write.
    if !done {
        unsafe {
            libc::posix_fadvise(sfd, 0, 0, libc::POSIX_FADV_SEQUENTIAL);
        }
        if size > 0 {
            // Cấp phát trước giúp giảm phân mảnh; bỏ qua nếu FS không hỗ trợ.
            unsafe {
                libc::fallocate(dfd, 0, 0, size as libc::off_t);
            }
        }
        thread_local! {
            static BUF: std::cell::RefCell<Vec<u8>> = std::cell::RefCell::new(vec![0u8; FALLBACK_BUF]);
        }
        let (mut s, mut d) = (s.try_clone()?, d.try_clone()?);
        BUF.with(|b| -> io::Result<()> {
            let mut buf = b.borrow_mut();
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err(io::Error::other(CANCELLED));
                }
                let n = s.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                d.write_all(&buf[..n])?;
                copied += n as u64;
                prog.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
            }
            Ok(())
        })?;
        // fallocate có thể làm file dài hơn dữ liệu thực tế.
        d.set_len(copied)?;
    }

    // Giữ quyền, xattr user.* (thẻ Dolphin…) và thời gian sửa đổi như KIO (umask không ảnh hưởng).
    let _ = d.set_permissions(fs::Permissions::from_mode(mode & 0o7777));
    copy_user_xattrs(sfd, dfd);
    set_times_fd(dfd, times);
    Ok(())
}

#[cfg(target_os = "linux")]
/// Sao chép các xattr trong namespace `user.` (vd. user.xdg.tags). Một syscall nếu file không có xattr.
fn copy_user_xattrs(sfd: i32, dfd: i32) {
    let mut names = [0u8; 4096];
    let n = unsafe { libc::flistxattr(sfd, names.as_mut_ptr().cast(), names.len()) };
    if n <= 0 {
        return;
    }
    let mut value = vec![0u8; 64 * 1024];
    for name in names[..n as usize].split(|&b| b == 0).filter(|s| s.starts_with(b"user.")) {
        let Ok(cname) = std::ffi::CString::new(name) else { continue };
        let len = unsafe { libc::fgetxattr(sfd, cname.as_ptr(), value.as_mut_ptr().cast(), value.len()) };
        if len >= 0 {
            unsafe { libc::fsetxattr(dfd, cname.as_ptr(), value.as_ptr().cast(), len as usize, 0) };
        }
    }
}

#[cfg(target_os = "linux")]
fn set_times_fd(fd: i32, (atime, mtime): (i64, i64)) {
    let ts = [
        libc::timespec { tv_sec: atime as libc::time_t, tv_nsec: 0 },
        libc::timespec { tv_sec: mtime as libc::time_t, tv_nsec: 0 },
    ];
    unsafe {
        libc::futimens(fd, ts.as_ptr());
    }
}

fn set_times_path(p: &Path, times: (i64, i64)) {
    #[cfg(target_os = "linux")]
    if let Ok(f) = File::open(p) {
        set_times_fd(f.as_raw_fd(), times);
    }
    #[cfg(not(target_os = "linux"))]
    crate::sys::set_times(p, times.0, times.1);
}

// ───────────────────────── Thực thi ─────────────────────────

/// Sao chép đệ quy `src` → `dst`. Trả về danh sách lỗi theo từng file (rỗng = thành công).
/// Lỗi một file không dừng cả tác vụ; huỷ thì dừng ngay và trả về lỗi `CANCELLED`.
pub fn copy_tree(src: &Path, dst: &Path, cancel: &AtomicBool, prog: &Progress) -> Result<(), Vec<String>> {
    if dst.starts_with(src) && dst != src {
        return Err(vec!["Không thể sao chép thư mục vào chính nó".into()]);
    }
    let mut items = Vec::new();
    plan(src, dst, &mut items, prog).map_err(|e| vec![format!("{}: {e}", src.display())])?;
    *prog.current.lock().unwrap() = src.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();

    let errors = Mutex::new(Vec::<String>::new());
    let push_err = |p: &Path, e: &dyn std::fmt::Display| errors.lock().unwrap().push(format!("{}: {e}", p.display()));

    // 1) Thư mục: tạo tuần tự theo thứ tự cha → con, tạm để quyền ghi được.
    let mut dirs: Vec<(PathBuf, u32, (i64, i64))> = Vec::new();
    for it in &items {
        if let Item::Dir { dst, mode, atime, mtime } = it {
            if let Err(e) = fs::create_dir(dst) {
                if e.kind() != io::ErrorKind::AlreadyExists {
                    push_err(dst, &e);
                    continue;
                }
            }
            dirs.push((dst.clone(), *mode, (*atime, *mtime)));
        }
    }

    // 2) File: song song (file lớn tuần tự trên HDD).
    let files: Vec<&Item> = items.iter().filter(|i| matches!(i, Item::File { .. })).collect();
    let (threads, large_parallel) = {
        let src_dev = fs::metadata(src).map(|m| crate::sys::dev(&m)).unwrap_or(0);
        let dst_parent = dst.parent().unwrap_or(dst);
        let dst_dev = fs::metadata(dst_parent).map(|m| crate::sys::dev(&m)).unwrap_or(0);
        parallelism(src_dev, dst_dev)
    };
    let copy_one = |it: &&Item| {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let Item::File { src, dst, size, mode, atime, mtime } = it else { return };
        match copy_file_fast(src, dst, *size, *mode, (*atime, *mtime), cancel, prog) {
            Ok(()) => {
                prog.done_files.fetch_add(1, Ordering::Relaxed);
            }
            Err(e) => {
                let _ = fs::remove_file(dst);
                if e.to_string() != CANCELLED {
                    push_err(src, &e);
                }
            }
        }
    };
    let is_large = |it: &&&Item| matches!(it, Item::File { size, .. } if *size >= LARGE_FILE);
    let (large, small): (Vec<&Item>, Vec<&Item>) = if large_parallel {
        (Vec::new(), files)
    } else {
        files.into_iter().partition(|it| is_large(&it))
    };
    let pool = (threads > 1 && small.len() >= 4)
        .then(|| rayon::ThreadPoolBuilder::new().num_threads(threads).build().ok())
        .flatten();
    match pool {
        Some(pool) => pool.install(|| small.par_iter().with_min_len(8).for_each(copy_one)),
        None => small.iter().for_each(copy_one),
    }
    large.iter().for_each(copy_one);

    // 3) Symlink.
    for it in &items {
        if let Item::Symlink { target, dst } = it {
            match crate::sys::symlink(target, dst) {
                Ok(()) => {
                    prog.done_files.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => push_err(dst, &e),
            }
        }
    }

    // 4) Quyền + thời gian thư mục: làm sau cùng, từ con lên cha (ghi file vào làm đổi mtime).
    for (d, mode, times) in dirs.iter().rev() {
        let _ = crate::sys::set_mode(d, *mode);
        set_times_path(d, *times);
    }

    if cancel.load(Ordering::Relaxed) {
        return Err(vec![CANCELLED.into()]);
    }
    let errors = errors.into_inner().unwrap();
    if errors.is_empty() { Ok(()) } else { Err(errors) }
}

#[cfg(all(test, target_os = "linux"))]
mod experiment {
    //! cargo test --release big_file_variants -- --ignored --nocapture
    use super::*;
    use std::time::Instant;

    fn cpu_secs() -> f64 {
        let mut u: libc::rusage = unsafe { std::mem::zeroed() };
        unsafe { libc::getrusage(libc::RUSAGE_THREAD, &mut u) };
        let tv = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
        tv(u.ru_utime) + tv(u.ru_stime)
    }

    fn cfr(s: &Path, d: &Path, chunk: usize) {
        let (s, d) = (File::open(s).unwrap(), File::create(d).unwrap());
        loop {
            let n = unsafe { libc::copy_file_range(s.as_raw_fd(), std::ptr::null_mut(), d.as_raw_fd(), std::ptr::null_mut(), chunk, 0) };
            assert!(n >= 0);
            if n == 0 { break; }
        }
    }
    fn rw(s: &Path, d: &Path, buf: usize, prealloc: bool) {
        let (mut s, mut d) = (File::open(s).unwrap(), File::create(d).unwrap());
        unsafe { libc::posix_fadvise(s.as_raw_fd(), 0, 0, libc::POSIX_FADV_SEQUENTIAL) };
        if prealloc {
            let len = s.metadata().unwrap().len();
            unsafe { libc::fallocate(d.as_raw_fd(), 0, 0, len as i64) };
        }
        let mut b = vec![0u8; buf];
        loop {
            let n = s.read(&mut b).unwrap();
            if n == 0 { break; }
            d.write_all(&b[..n]).unwrap();
        }
    }

    /// COPY_BENCH_DIR=/mnt/data/x cargo test --release threads_on_device -- --ignored --nocapture --test-threads=1
    #[test]
    #[ignore]
    fn threads_on_device() {
        let base = PathBuf::from(std::env::var("COPY_BENCH_DIR").unwrap());
        let src = base.join("small");
        if !src.exists() {
            fs::create_dir_all(&src).unwrap();
            let blob = vec![7u8; 4096];
            for i in 0..20_000 {
                fs::write(src.join(format!("f{i}.txt")), &blob).unwrap();
            }
        }
        unsafe { libc::sync() };
        for threads in ["1", "8", "1", "8"] {
            let dst = base.join("out");
            let _ = fs::remove_dir_all(&dst);
            unsafe { libc::sync() };
            unsafe { std::env::set_var("KDEFILES_COPY_THREADS", threads) };
            let t = Instant::now();
            copy_tree(&src, &dst, &AtomicBool::new(false), &Progress::default()).unwrap();
            let c = t.elapsed().as_secs_f64();
            unsafe { libc::sync() };
            println!("  {threads} luồng: copy {:.3}s, copy+sync {:.3}s", c, t.elapsed().as_secs_f64());
        }
        let _ = fs::remove_dir_all(base.join("out"));
    }

    #[test]
    #[ignore]
    fn big_file_engine_vs_rw() {
        let base = PathBuf::from(std::env::var("COPY_BENCH_DIR").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/target/copybench").into()));
        let src = base.join("data/big.bin");
        let dst = base.join("big.out");
        let size = fs::metadata(&src).unwrap().len();
        let engine = || { copy_file_fast(&src, &dst, size, 0o644, (0, 0), &AtomicBool::new(false), &Progress::default()).unwrap(); };
        let rw4 = || rw(&src, &dst, 4 << 20, false);
        let cfr8 = || cfr(&src, &dst, 8 << 20);
        let v: [(&str, &dyn Fn()); 3] = [("engine", &engine), ("read/write 4MiB", &rw4), ("cfr 8MiB", &cfr8)];
        for round in 0..3 {
            for k in 0..3 {
                let (name, f) = v[(k + round) % 3];
                let _ = fs::remove_file(&dst);
                unsafe { libc::sync() };
                std::thread::sleep(std::time::Duration::from_secs(2));
                let t = Instant::now();
                let cpu_before = cpu_secs();
                f();
                println!("  CPU {name:<16} {:.3}s", cpu_secs() - cpu_before);
                let c = t.elapsed().as_secs_f64();
                unsafe { libc::sync() };
                println!("  vòng {round} {name:<16} copy {c:>6.3}s  copy+sync {:>6.3}s", t.elapsed().as_secs_f64());
            }
        }
        let _ = fs::remove_file(&dst);
    }

    #[test]
    #[ignore]
    fn big_file_variants() {
        let base = PathBuf::from(std::env::var("COPY_BENCH_DIR").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/target/copybench").into()));
        let src = base.join("data/big.bin");
        let dst = base.join("big.out");
        let variants: Vec<(&str, Box<dyn Fn()>)> = vec![
            ("copy_file_range 64MiB", Box::new(|| cfr(&src, &dst, 64 << 20))),
            ("copy_file_range 8MiB", Box::new(|| cfr(&src, &dst, 8 << 20))),
            ("read/write 1MiB", Box::new(|| rw(&src, &dst, 1 << 20, false))),
            ("read/write 4MiB", Box::new(|| rw(&src, &dst, 4 << 20, false))),
            ("read/write 4MiB + fallocate", Box::new(|| rw(&src, &dst, 4 << 20, true))),
        ];
        let mut res = vec![Vec::new(); variants.len()];
        for _round in 0..3 {
            for (i, (_, f)) in variants.iter().enumerate() {
                let _ = fs::remove_file(&dst);
                unsafe { libc::sync() };
                let t = Instant::now();
                f();
                let copy = t.elapsed().as_secs_f64();
                unsafe { libc::sync() };
                res[i].push((copy, t.elapsed().as_secs_f64()));
            }
        }
        let _ = fs::remove_file(&dst);
        for (i, (name, _)) in variants.iter().enumerate() {
            let r = &res[i];
            let med = |mut v: Vec<f64>| { v.sort_by(|a, b| a.partial_cmp(b).unwrap()); v[1] };
            println!("  {name:<30} copy {:>6.3}s   copy+sync {:>6.3}s", med(r.iter().map(|x| x.0).collect()), med(r.iter().map(|x| x.1).collect()));
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn copies_tree_faithfully() {
        // Trong target/ (cùng FS với dự án) để chắc có user xattr.
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("target/copier-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let src = base.join("src");
        fs::create_dir_all(src.join("ro/inner")).unwrap();
        let big: Vec<u8> = (0..(CHUNK + 12345) as u32).map(|i| (i % 251) as u8).collect();
        fs::write(src.join("big.bin"), &big).unwrap();
        fs::write(src.join("empty"), b"").unwrap();
        fs::write(src.join("script.sh"), b"#!/bin/sh\n").unwrap();
        fs::set_permissions(src.join("script.sh"), fs::Permissions::from_mode(0o751)).unwrap();
        for i in 0..50 {
            fs::write(src.join(format!("ro/inner/f{i}")), format!("{i}")).unwrap();
        }
        symlink("big.bin", src.join("link")).unwrap();
        set_times_path(&src.join("big.bin"), (1_600_000_000, 1_600_000_000));
        fs::set_permissions(src.join("ro"), fs::Permissions::from_mode(0o555)).unwrap();

        let dst = base.join("dst");
        let prog = Progress::default();
        copy_tree(&src, &dst, &AtomicBool::new(false), &prog).unwrap();

        assert_eq!(fs::read(dst.join("big.bin")).unwrap(), big);
        assert_eq!(fs::metadata(dst.join("empty")).unwrap().len(), 0);
        assert_eq!(fs::metadata(dst.join("script.sh")).unwrap().mode() & 0o777, 0o751);
        assert_eq!(fs::metadata(dst.join("big.bin")).unwrap().mtime(), 1_600_000_000);
        assert_eq!(fs::read_link(dst.join("link")).unwrap(), PathBuf::from("big.bin"));
        assert_eq!(fs::read_to_string(dst.join("ro/inner/f42")).unwrap(), "42");
        // Thư mục chỉ-đọc vẫn được sao chép đủ, quyền áp dụng sau cùng.
        assert_eq!(fs::metadata(dst.join("ro")).unwrap().mode() & 0o777, 0o555);
        assert_eq!(prog.done_files.load(Ordering::Relaxed), prog.total_files.load(Ordering::Relaxed));
        assert_eq!(prog.done_bytes.load(Ordering::Relaxed), prog.total_bytes.load(Ordering::Relaxed));

        // Thẻ (xattr) đi theo file khi sao chép.
        crate::tags::write(&src.join("empty"), &["Đỏ".to_string()]).unwrap();
        copy_tree(&src.join("empty"), &base.join("empty-copy"), &AtomicBool::new(false), &Progress::default()).unwrap();
        assert_eq!(crate::tags::read(&base.join("empty-copy")), vec!["Đỏ"]);

        // Huỷ: trả về CANCELLED.
        let cancel = AtomicBool::new(true);
        let r = copy_tree(&src, &base.join("dst2"), &cancel, &Progress::default());
        assert_eq!(r.unwrap_err(), vec![CANCELLED.to_string()]);

        // Không sao chép vào chính nó.
        assert!(copy_tree(&src, &src.join("ro/x"), &AtomicBool::new(false), &Progress::default()).is_err());

        for d in [&src, &dst] {
            let _ = fs::set_permissions(d.join("ro"), fs::Permissions::from_mode(0o755));
        }
        let _ = fs::remove_dir_all(&base);
    }
}
