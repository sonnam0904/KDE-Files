//! Nén / giải nén (tương đương các mục Ark trong menu chuột phải của Dolphin).
//!
//! - ZIP (ghi + đọc thuần Rust): file < 32 MiB được nén **song song** trên nhiều lõi thành
//!   `PreparedZipFile` theo lô (giới hạn RAM), file lớn ghi trực tiếp theo luồng. Giữ thời gian sửa
//!   đổi, quyền, symlink.
//! - TAR / TAR.GZ (thuần Rust).
//! - TAR.XZ / TAR.ZST / 7Z / RAR…: dùng công cụ dòng lệnh nếu có (`tar`, `xz`, `zstd`, `7z`).
//! - Giải nén an toàn: chặn đường dẫn thoát ra ngoài thư mục đích (zip-slip).
//! - "Giải nén tại đây" thông minh: giải vào thư mục tạm, nếu chỉ có một mục gốc thì đưa mục đó ra,
//!   ngược lại đặt mọi thứ trong thư mục mang tên file nén.

use std::fs::{self, File};
use std::io::{self, BufWriter};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use rayon::prelude::*;
use zip::write::{SimpleFileOptions, ZipWriter};
use zip::{CompressionMethod, DateTime};

use crate::copier::CANCELLED;
use crate::ops::{self, Progress};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Zip,
    TarGz,
    TarXz,
    TarZst,
    SevenZip,
}

impl Format {
    pub fn ext(self) -> &'static str {
        match self {
            Format::Zip => "zip",
            Format::TarGz => "tar.gz",
            Format::TarXz => "tar.xz",
            Format::TarZst => "tar.zst",
            Format::SevenZip => "7z",
        }
    }

    /// Định dạng dùng được trên máy này (ZIP/TAR.GZ luôn có).
    pub fn available() -> Vec<Format> {
        let mut v = vec![Format::Zip, Format::TarGz];
        if which("tar") && which("xz") {
            v.push(Format::TarXz);
        }
        if which("tar") && which("zstd") {
            v.push(Format::TarZst);
        }
        if which("7z") {
            v.push(Format::SevenZip);
        }
        v
    }
}

fn which(bin: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
}

const ARCHIVE_MIMES: [&str; 14] = [
    "application/zip",
    "application/x-tar",
    "application/x-compressed-tar",
    "application/x-xz-compressed-tar",
    "application/x-zstd-compressed-tar",
    "application/x-bzip-compressed-tar",
    "application/x-bzip2-compressed-tar",
    "application/x-7z-compressed",
    "application/vnd.rar",
    "application/x-rar",
    "application/gzip",
    "application/java-archive",
    "application/x-lzma-compressed-tar",
    "application/x-zip-compressed",
];

pub fn is_archive(mime: &str) -> bool {
    ARCHIVE_MIMES.contains(&mime)
}

/// Tên file nén gợi ý cho các mục được chọn.
pub fn suggested_name(sources: &[PathBuf], fmt: Format) -> String {
    let base = if sources.len() == 1 {
        let n = sources[0].file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if sources[0].is_dir() { n } else { ops::split_ext(&n).0.to_string() }
    } else {
        sources[0]
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "Archive".into())
    };
    format!("{base}.{}", fmt.ext())
}

// ───────────────────────── Nén ─────────────────────────

struct Planned {
    disk: PathBuf,
    name: String,
    kind: Kind,
    size: u64,
    mode: u32,
    mtime: i64,
}

enum Kind {
    Dir,
    File,
    Symlink(PathBuf),
}

fn plan(path: &Path, name: String, out: &mut Vec<Planned>, prog: &Progress) -> io::Result<()> {
    let md = fs::symlink_metadata(path)?;
    let ft = md.file_type();
    let kind = if ft.is_symlink() {
        Kind::Symlink(fs::read_link(path)?)
    } else if ft.is_dir() {
        Kind::Dir
    } else {
        prog.total_files.fetch_add(1, Ordering::Relaxed);
        prog.total_bytes.fetch_add(md.len(), Ordering::Relaxed);
        Kind::File
    };
    let is_dir = matches!(kind, Kind::Dir);
    out.push(Planned { disk: path.to_path_buf(), name: name.clone(), kind, size: md.len(), mode: md.mode(), mtime: md.mtime() });
    if is_dir {
        let mut children: Vec<_> = fs::read_dir(path)?.flatten().collect();
        children.sort_by_key(|e| e.file_name());
        for e in children {
            let child = format!("{name}/{}", e.file_name().to_string_lossy());
            plan(&e.path(), child, out, prog)?;
        }
    }
    Ok(())
}

fn zip_time(mtime: i64) -> DateTime {
    use chrono::{Datelike, Local, TimeZone, Timelike};
    Local
        .timestamp_opt(mtime, 0)
        .single()
        .and_then(|t| {
            DateTime::from_date_and_time(t.year().clamp(1980, 2107) as u16, t.month() as u8, t.day() as u8, t.hour() as u8, t.minute() as u8, t.second() as u8).ok()
        })
        .unwrap_or_default()
}

fn zip_err(e: zip::result::ZipError) -> String {
    e.to_string()
}

const PARALLEL_LIMIT: u64 = 32 * 1024 * 1024;
const BATCH_BYTES: u64 = 256 * 1024 * 1024;

fn write_zip(items: &[Planned], dest: &Path, cancel: &AtomicBool, prog: &Progress) -> Result<(), String> {
    let file = File::create(dest).map_err(|e| e.to_string())?;
    let mut zw = ZipWriter::new(BufWriter::with_capacity(1 << 20, file));
    let opts = |it: &Planned| {
        SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .unix_permissions(it.mode & 0o7777)
            .last_modified_time(zip_time(it.mtime))
            .large_file(it.size >= u32::MAX as u64)
    };
    let mut i = 0;
    while i < items.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        // Gom một lô file nhỏ liên tiếp để nén song song.
        let mut j = i;
        let mut batch_bytes = 0u64;
        while j < items.len() && matches!(items[j].kind, Kind::File) && items[j].size < PARALLEL_LIMIT && batch_bytes < BATCH_BYTES {
            batch_bytes += items[j].size;
            j += 1;
        }
        if j > i {
            let prepared: Vec<Result<zip::write::PreparedZipFile, String>> = items[i..j]
                .par_iter()
                .map(|it| {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(CANCELLED.to_string());
                    }
                    let r = zip::write::PreparedZipFile::from_path(&it.name, &it.disk, opts(it))
                        .map_err(|e| format!("{}: {e}", it.disk.display()));
                    prog.done_bytes.fetch_add(it.size, Ordering::Relaxed);
                    prog.done_files.fetch_add(1, Ordering::Relaxed);
                    r
                })
                .collect();
            for p in prepared {
                zw.add_prepared_file(p?).map_err(zip_err)?;
            }
            i = j;
            continue;
        }
        let it = &items[i];
        match &it.kind {
            Kind::Dir => zw.add_directory(format!("{}/", it.name), opts(it)).map_err(zip_err)?,
            Kind::Symlink(target) => zw
                .add_symlink(&it.name, target.to_string_lossy(), opts(it))
                .map_err(zip_err)?,
            Kind::File => {
                zw.start_file(&it.name, opts(it)).map_err(zip_err)?;
                let mut f = File::open(&it.disk).map_err(|e| format!("{}: {e}", it.disk.display()))?;
                copy_with_progress(&mut f, &mut zw, cancel, prog)?;
                prog.done_files.fetch_add(1, Ordering::Relaxed);
            }
        }
        i += 1;
    }
    zw.finish().map_err(zip_err)?;
    Ok(())
}

fn copy_with_progress(r: &mut impl io::Read, w: &mut impl io::Write, cancel: &AtomicBool, prog: &Progress) -> Result<(), String> {
    let mut buf = vec![0u8; 1 << 20];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        let n = r.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(());
        }
        w.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        prog.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
    }
}

fn write_tar_gz(items: &[Planned], dest: &Path, cancel: &AtomicBool, prog: &Progress) -> Result<(), String> {
    let file = File::create(dest).map_err(|e| e.to_string())?;
    let gz = flate2::write::GzEncoder::new(BufWriter::with_capacity(1 << 20, file), flate2::Compression::default());
    let mut tb = tar::Builder::new(gz);
    tb.follow_symlinks(false);
    for it in items {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        tb.append_path_with_name(&it.disk, &it.name).map_err(|e| format!("{}: {e}", it.disk.display()))?;
        if matches!(it.kind, Kind::File) {
            prog.done_bytes.fetch_add(it.size, Ordering::Relaxed);
            prog.done_files.fetch_add(1, Ordering::Relaxed);
        }
    }
    tb.into_inner().and_then(|gz| gz.finish()).map_err(|e| e.to_string())?;
    Ok(())
}

fn run_cli(cmd: &mut Command) -> Result<(), String> {
    let out = cmd.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Nén `sources` (cùng thư mục cha) thành `dest`.
pub fn compress(sources: &[PathBuf], dest: &Path, fmt: Format, cancel: &AtomicBool, prog: &Progress) -> Result<(), String> {
    let parent = sources.first().and_then(|p| p.parent()).ok_or("Không có mục nào")?.to_path_buf();
    let names: Vec<String> = sources
        .iter()
        .filter_map(|s| s.file_name().map(|n| n.to_string_lossy().to_string()))
        .collect();
    let result = match fmt {
        Format::Zip | Format::TarGz => {
            let mut items = Vec::new();
            for (s, n) in sources.iter().zip(&names) {
                plan(s, n.clone(), &mut items, prog).map_err(|e| format!("{}: {e}", s.display()))?;
            }
            if fmt == Format::Zip {
                write_zip(&items, dest, cancel, prog)
            } else {
                write_tar_gz(&items, dest, cancel, prog)
            }
        }
        Format::TarXz | Format::TarZst => {
            let flag = if fmt == Format::TarXz { "-J" } else { "--zstd" };
            run_cli(Command::new("tar").arg(flag).arg("-cf").arg(dest).arg("-C").arg(&parent).arg("--").args(&names))
        }
        Format::SevenZip => run_cli(Command::new("7z").arg("a").arg("-y").arg(dest).args(sources)),
    };
    if result.is_err() {
        let _ = fs::remove_file(dest);
    }
    result
}

// ───────────────────────── Giải nén ─────────────────────────

fn extract_zip(archive: &Path, dest: &Path, cancel: &AtomicBool, prog: &Progress) -> Result<(), String> {
    let mut za = zip::ZipArchive::new(File::open(archive).map_err(|e| e.to_string())?).map_err(zip_err)?;
    let mut total = 0u64;
    for i in 0..za.len() {
        if let Ok(f) = za.by_index(i) {
            total += f.size();
        }
    }
    prog.total_bytes.store(total, Ordering::Relaxed);
    prog.total_files.store(za.len() as u64, Ordering::Relaxed);
    let mut dirs: Vec<(PathBuf, u32)> = Vec::new();
    for i in 0..za.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        let mut f = za.by_index(i).map_err(zip_err)?;
        // enclosed_name() loại bỏ "../" và đường dẫn tuyệt đối (chống zip-slip).
        let Some(rel) = f.enclosed_name() else { continue };
        let out = dest.join(rel);
        if f.is_dir() {
            fs::create_dir_all(&out).map_err(|e| e.to_string())?;
            if let Some(m) = f.unix_mode() {
                dirs.push((out, m));
            }
        } else if f.is_symlink() {
            let mut target = String::new();
            io::Read::read_to_string(&mut f, &mut target).map_err(|e| e.to_string())?;
            if let Some(p) = out.parent() {
                fs::create_dir_all(p).map_err(|e| e.to_string())?;
            }
            let _ = std::os::unix::fs::symlink(target, &out);
        } else {
            if let Some(p) = out.parent() {
                fs::create_dir_all(p).map_err(|e| e.to_string())?;
            }
            let mut w = BufWriter::with_capacity(1 << 20, File::create(&out).map_err(|e| e.to_string())?);
            copy_with_progress(&mut f, &mut w, cancel, prog)?;
            drop(w);
            if let Some(m) = f.unix_mode() {
                let _ = fs::set_permissions(&out, fs::Permissions::from_mode(m & 0o7777));
            }
        }
        prog.done_files.fetch_add(1, Ordering::Relaxed);
    }
    for (d, m) in dirs.into_iter().rev() {
        let _ = fs::set_permissions(&d, fs::Permissions::from_mode((m & 0o7777) | 0o700));
    }
    Ok(())
}

fn extract_tar(reader: impl io::Read, dest: &Path, cancel: &AtomicBool, prog: &Progress) -> Result<(), String> {
    let mut ar = tar::Archive::new(reader);
    ar.set_preserve_permissions(true);
    ar.set_preserve_mtime(true);
    for entry in ar.entries().map_err(|e| e.to_string())? {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        let mut e = entry.map_err(|e| e.to_string())?;
        let size = e.size();
        // unpack_in từ chối đường dẫn thoát khỏi `dest`.
        e.unpack_in(dest).map_err(|e| e.to_string())?;
        prog.done_bytes.fetch_add(size, Ordering::Relaxed);
        prog.done_files.fetch_add(1, Ordering::Relaxed);
    }
    Ok(())
}

/// Giải nén `archive` vào thư mục `dest` (đã tồn tại).
fn extract_into(archive: &Path, mime: &str, dest: &Path, cancel: &AtomicBool, prog: &Progress) -> Result<(), String> {
    let name = archive.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let open = || File::open(archive).map_err(|e| e.to_string());
    match mime {
        "application/zip" | "application/java-archive" | "application/x-zip-compressed" => extract_zip(archive, dest, cancel, prog),
        "application/x-compressed-tar" => {
            prog.total_bytes.store(fs::metadata(archive).map(|m| m.len()).unwrap_or(0), Ordering::Relaxed);
            extract_tar(flate2::read::GzDecoder::new(io::BufReader::new(open()?)), dest, cancel, prog)
        }
        "application/x-tar" => extract_tar(io::BufReader::new(open()?), dest, cancel, prog),
        "application/gzip" if !name.ends_with(".tar.gz") => {
            // File .gz đơn lẻ → giải ra một file.
            let out = dest.join(name.trim_end_matches(".gz"));
            let mut r = flate2::read::GzDecoder::new(io::BufReader::new(open()?));
            let mut w = BufWriter::new(File::create(&out).map_err(|e| e.to_string())?);
            copy_with_progress(&mut r, &mut w, cancel, prog)
        }
        "application/x-7z-compressed" | "application/vnd.rar" | "application/x-rar" => {
            if !which("7z") {
                return Err("Cần cài 7z (p7zip-full) để giải nén định dạng này".into());
            }
            run_cli(Command::new("7z").arg("x").arg("-y").arg(format!("-o{}", dest.display())).arg(archive))
        }
        _ => run_cli(Command::new("tar").arg("-xf").arg(archive).arg("-C").arg(dest)),
    }
}

/// Giải nén. `smart` = "Giải nén tại đây" (tự tạo thư mục nếu có nhiều mục gốc);
/// ngược lại luôn giải vào thư mục mang tên file nén. Trả về đường dẫn kết quả.
pub fn extract(archive: &Path, mime: &str, smart: bool, cancel: &AtomicBool, prog: &Progress) -> Result<PathBuf, String> {
    let parent = archive.parent().ok_or("Đường dẫn không hợp lệ")?;
    let fname = archive.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let stem = ops::split_ext(&fname).0.trim_end_matches(".tar").to_string();
    let tmp = ops::unique_name(parent, &format!(".kdefiles-extract-{stem}"));
    fs::create_dir(&tmp).map_err(|e| e.to_string())?;
    if let Err(e) = extract_into(archive, mime, &tmp, cancel, prog) {
        let _ = fs::remove_dir_all(&tmp);
        return Err(e);
    }
    let entries: Vec<PathBuf> = fs::read_dir(&tmp).map_err(|e| e.to_string())?.flatten().map(|e| e.path()).collect();
    let result = if smart && entries.len() == 1 {
        let only = &entries[0];
        let target = ops::unique_name(parent, &only.file_name().unwrap().to_string_lossy());
        fs::rename(only, &target).map_err(|e| e.to_string())?;
        let _ = fs::remove_dir(&tmp);
        target
    } else {
        let target = ops::unique_name(parent, &stem);
        fs::rename(&tmp, &target).map_err(|e| e.to_string())?;
        target
    };
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(root: &Path) {
        fs::create_dir_all(root.join("sub/deep")).unwrap();
        fs::write(root.join("a.txt"), b"hello").unwrap();
        fs::write(root.join("sub/deep/b.bin"), vec![42u8; 40 * 1024 * 1024]).unwrap(); // > PARALLEL_LIMIT
        for i in 0..300 {
            fs::write(root.join(format!("sub/f{i}.txt")), format!("file {i}")).unwrap();
        }
        fs::set_permissions(root.join("a.txt"), fs::Permissions::from_mode(0o750)).unwrap();
        std::os::unix::fs::symlink("a.txt", root.join("link")).unwrap();
    }

    fn check(root: &Path) {
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"hello");
        assert_eq!(fs::metadata(root.join("a.txt")).unwrap().mode() & 0o777, 0o750);
        assert_eq!(fs::read_to_string(root.join("sub/f123.txt")).unwrap(), "file 123");
        assert_eq!(fs::metadata(root.join("sub/deep/b.bin")).unwrap().len(), 40 * 1024 * 1024);
        assert_eq!(fs::read_link(root.join("link")).unwrap(), PathBuf::from("a.txt"));
    }

    #[test]
    fn roundtrip_zip_and_targz() {
        let base = std::env::temp_dir().join(format!("kdefiles-archive-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let src = base.join("proj");
        tree(&src);
        for (fmt, mime) in [(Format::Zip, "application/zip"), (Format::TarGz, "application/x-compressed-tar")] {
            let dest = base.join(suggested_name(&[src.clone()], fmt));
            let prog = Progress::default();
            compress(&[src.clone()], &dest, fmt, &AtomicBool::new(false), &prog).unwrap();
            assert_eq!(prog.done_files.load(Ordering::Relaxed), prog.total_files.load(Ordering::Relaxed));
            // Đổi tên thư mục gốc để giải nén không trùng.
            fs::rename(&src, base.join("orig")).unwrap();
            let out = extract(&dest, mime, true, &AtomicBool::new(false), &Progress::default()).unwrap();
            assert_eq!(out, src, "một mục gốc → đưa thẳng ra ngoài");
            check(&out);
            fs::remove_dir_all(&out).unwrap();
            fs::rename(base.join("orig"), &src).unwrap();
            // Không "smart" → luôn vào thư mục tên file nén.
            let out2 = extract(&dest, mime, false, &AtomicBool::new(false), &Progress::default()).unwrap();
            assert_eq!(out2, base.join("proj (1)"));
            check(&out2.join("proj"));
            fs::remove_dir_all(&out2).unwrap();
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn zip_slip_is_blocked() {
        let base = std::env::temp_dir().join(format!("kdefiles-zipslip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let evil = base.join("evil.zip");
        {
            let mut zw = ZipWriter::new(File::create(&evil).unwrap());
            zw.start_file("../escaped.txt", SimpleFileOptions::default()).unwrap();
            io::Write::write_all(&mut zw, b"x").unwrap();
            zw.start_file("ok.txt", SimpleFileOptions::default()).unwrap();
            zw.finish().unwrap();
        }
        let out = extract(&evil, "application/zip", true, &AtomicBool::new(false), &Progress::default()).unwrap();
        assert!(!base.parent().unwrap().join("escaped.txt").exists());
        assert!(out.exists());
        let _ = fs::remove_dir_all(&base);
    }
}
