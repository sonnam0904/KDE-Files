//! Mô hình dữ liệu file: đọc thư mục (chạy nền), sắp xếp tự nhiên, định dạng hiển thị.
//! Mọi chuỗi hiển thị (kích thước, ngày) được tính sẵn lúc nạp để render không phải định dạng lại.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use chrono::{Datelike, Local, TimeZone};
use gpui::SharedString;
use rayon::prelude::*;

use crate::icons;
use crate::mime::{self, MimeType};

#[derive(Clone)]
pub struct Entry {
    pub name: SharedString,
    pub path: PathBuf,
    /// Tên viết thường để sắp xếp/lọc.
    pub key: Box<str>,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub is_hidden: bool,
    pub size: u64,
    /// Thời gian sửa đổi (giây Unix).
    pub mtime: i64,
    pub mode: u32,
    pub mime: &'static MimeType,
    pub icon_small: SharedString,
    pub icon_large: SharedString,
    pub size_text: SharedString,
    pub date_text: SharedString,
    pub child_count: Option<u32>,
    /// Thẻ (xattr user.xdg.tags, chuẩn Baloo/Dolphin). Vec rỗng không cấp phát.
    pub tags: Vec<String>,
    /// Cột phụ: thư mục cha (kết quả tìm kiếm) hoặc vị trí gốc (thùng rác).
    pub extra: Option<SharedString>,
}

impl Entry {
    pub fn is_image(&self) -> bool {
        !self.is_dir && self.mime.is_image()
    }

    pub fn type_text(&self) -> &str {
        self.mime.description()
    }
}

pub const ICON_SMALL: u32 = 32;
pub const ICON_LARGE: u32 = 96;

/// Bộ đệm icon theo MIME trong một lần nạp (tránh khoá cache toàn cục cho từng file).
pub struct IconResolver {
    theme: &'static str,
    by_mime: HashMap<&'static str, (SharedString, SharedString)>,
    folder: (SharedString, SharedString),
    link_folder_cache: HashMap<PathBuf, (SharedString, SharedString)>,
}

impl IconResolver {
    pub fn new(theme: &'static str) -> Self {
        let folder = (
            icons::lookup_any(theme, &["folder", "inode-directory"], ICON_SMALL).unwrap_or_default(),
            icons::lookup_any(theme, &["folder", "inode-directory"], ICON_LARGE).unwrap_or_default(),
        );
        Self { theme, by_mime: HashMap::new(), folder, link_folder_cache: HashMap::new() }
    }

    pub fn file(&mut self, m: &'static MimeType) -> (SharedString, SharedString) {
        let theme = self.theme;
        self.by_mime
            .entry(m.name)
            .or_insert_with(|| (icons::for_mime(theme, m, ICON_SMALL), icons::for_mime(theme, m, ICON_LARGE)))
            .clone()
    }

    pub fn folder(&mut self, path: &Path) -> (SharedString, SharedString) {
        if crate::places::special_folder_icon(path).is_some() {
            let theme = self.theme;
            return self
                .link_folder_cache
                .entry(path.to_path_buf())
                .or_insert_with(|| (icons::for_folder(theme, path, ICON_SMALL), icons::for_folder(theme, path, ICON_LARGE)))
                .clone();
        }
        self.folder.clone()
    }
}

pub struct DateFmt {
    today: chrono::NaiveDate,
}

impl DateFmt {
    pub fn new() -> Self {
        Self { today: Local::now().date_naive() }
    }

    pub fn format(&self, secs: i64) -> String {
        let Some(dt) = Local.timestamp_opt(secs, 0).single() else {
            return String::new();
        };
        let d = dt.date_naive();
        if d == self.today {
            format!("Hôm nay lúc {}", dt.format("%H:%M"))
        } else if Some(d) == self.today.pred_opt() {
            format!("Hôm qua lúc {}", dt.format("%H:%M"))
        } else if d.year() == self.today.year() && (self.today - d).num_days() < 7 && d < self.today {
            let wd = ["Thứ Hai", "Thứ Ba", "Thứ Tư", "Thứ Năm", "Thứ Sáu", "Thứ Bảy", "Chủ Nhật"];
            format!("{} lúc {}", wd[d.weekday().num_days_from_monday() as usize], dt.format("%H:%M"))
        } else {
            dt.format("%d/%m/%Y %H:%M").to_string()
        }
    }
}

pub fn format_full_date(secs: i64) -> String {
    Local
        .timestamp_opt(secs, 0)
        .single()
        .map(|d| d.format("%A, %d/%m/%Y %H:%M:%S").to_string())
        .unwrap_or_default()
}

/// Định dạng kích thước theo kiểu KDE (KiB, MiB, GiB).
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if v >= 100.0 {
        format!("{:.0} {}", v, UNITS[u])
    } else {
        format!("{:.1} {}", v, UNITS[u])
    }
}

pub fn format_count(n: u32) -> String {
    format!("{n} mục")
}

fn mtime_of(md: &std::fs::Metadata) -> i64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Tạo Entry từ một đường dẫn (dùng cho đọc thư mục và kết quả tìm kiếm).
pub fn make_entry(path: PathBuf, name: String, res: &mut IconResolver, dates: &DateFmt) -> Option<Entry> {
    let lmd = std::fs::symlink_metadata(&path).ok()?;
    let is_symlink = lmd.file_type().is_symlink();
    let md = if is_symlink { std::fs::metadata(&path).unwrap_or(lmd) } else { lmd };
    let is_dir = md.is_dir();
    let mode = md.permissions().mode();
    let size = if is_dir { 0 } else { md.len() };
    let mtime = mtime_of(&md);
    let db = mime::db();
    let (mime, (icon_small, icon_large)) = if is_dir {
        (db.directory(), res.folder(&path))
    } else {
        let m = db.guess(&path, &name, size, mode & 0o111 != 0);
        (m, res.file(m))
    };
    let key: Box<str> = name.to_lowercase().into_boxed_str();
    let tags = crate::tags::read(&path);
    Some(Entry {
        is_hidden: name.starts_with('.'),
        name: name.into(),
        path,
        key,
        is_dir,
        is_symlink,
        size,
        mtime,
        mode,
        mime,
        icon_small,
        icon_large,
        size_text: if is_dir { SharedString::default() } else { format_size(size).into() },
        date_text: dates.format(mtime).into(),
        child_count: None,
        tags,
        extra: None,
    })
}

/// Đọc toàn bộ thư mục (gọi trên luồng nền). Stat song song bằng rayon.
pub fn read_dir(dir: &Path, theme: &'static str) -> Result<Vec<Entry>, String> {
    let rd = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
    let items: Vec<(PathBuf, String)> = rd
        .filter_map(|e| e.ok())
        .map(|e| (e.path(), e.file_name().to_string_lossy().into_owned()))
        .collect();
    let dates = DateFmt::new();
    let in_trash = dir == crate::places::trash_files_dir();
    let chunk = (items.len() / rayon::current_num_threads().max(1)).max(256);
    let mut entries: Vec<Entry> = items
        .par_chunks(chunk)
        .flat_map_iter(|chunk| {
            let mut res = IconResolver::new(theme);
            chunk
                .iter()
                .filter_map(|(p, n)| make_entry(p.clone(), n.clone(), &mut res, &dates))
                .collect::<Vec<_>>()
        })
        .collect();
    // Ghi nhận file có thẻ vào chỉ mục (để mục "Thẻ" ở panel Địa điểm tìm thấy, kể cả thẻ của Dolphin).
    let tagged: Vec<(PathBuf, Vec<String>)> = entries.iter().filter(|e| !e.tags.is_empty()).map(|e| (e.path.clone(), e.tags.clone())).collect();
    crate::tags::observe(&tagged);
    if in_trash {
        let info_dir = crate::places::data_home().join("Trash/info");
        for e in &mut entries {
            if let Some(orig) = crate::ops::trash_original_path(&info_dir, &e.name) {
                e.extra = Some(orig.to_string_lossy().to_string().into());
            }
        }
    }
    Ok(entries)
}

/// Đếm số mục con của các thư mục (cột Kích thước ở Dolphin hiển thị "N mục").
pub fn count_children(paths: &[PathBuf], show_hidden: bool) -> Vec<Option<u32>> {
    paths
        .par_iter()
        .map(|p| {
            let rd = std::fs::read_dir(p).ok()?;
            let mut n = 0u32;
            for e in rd.flatten() {
                if !show_hidden && e.file_name().as_encoded_bytes().first() == Some(&b'.') {
                    continue;
                }
                n += 1;
                if n >= 100_000 {
                    break;
                }
            }
            Some(n)
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortKey {
    Name,
    Size,
    Modified,
    Type,
}

impl SortKey {
    pub fn label(self) -> &'static str {
        match self {
            SortKey::Name => "Tên",
            SortKey::Size => "Kích thước",
            SortKey::Modified => "Ngày sửa đổi",
            SortKey::Type => "Loại",
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            SortKey::Name => "name",
            SortKey::Size => "size",
            SortKey::Modified => "modified",
            SortKey::Type => "type",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "size" => SortKey::Size,
            "modified" => SortKey::Modified,
            "type" => SortKey::Type,
            _ => SortKey::Name,
        }
    }
}

/// So sánh tự nhiên: "file2" < "file10".
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < ab.len() && j < bb.len() {
        let (ca, cb) = (ab[i], bb[j]);
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let si = i;
            while i < ab.len() && ab[i] == b'0' {
                i += 1;
            }
            let sj = j;
            while j < bb.len() && bb[j] == b'0' {
                j += 1;
            }
            let ni = i;
            while i < ab.len() && ab[i].is_ascii_digit() {
                i += 1;
            }
            let nj = j;
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }
            let (la, lb) = (i - ni, j - nj);
            let ord = la.cmp(&lb).then_with(|| ab[ni..i].cmp(&bb[nj..j]));
            if ord != Ordering::Equal {
                return ord;
            }
            let zo = (ni - si).cmp(&(nj - sj));
            if zo != Ordering::Equal {
                return zo;
            }
        } else {
            let a_ch = a[i..].chars().next().unwrap_or('\0');
            let b_ch = b[j..].chars().next().unwrap_or('\0');
            if a_ch != b_ch {
                return a_ch.cmp(&b_ch);
            }
            i += a_ch.len_utf8();
            j += b_ch.len_utf8();
        }
    }
    (ab.len() - i).cmp(&(bb.len() - j))
}

pub fn compare(a: &Entry, b: &Entry, key: SortKey, folders_first: bool) -> Ordering {
    if folders_first && a.is_dir != b.is_dir {
        return if a.is_dir { Ordering::Less } else { Ordering::Greater };
    }
    let primary = match key {
        SortKey::Name => Ordering::Equal,
        SortKey::Size => {
            if a.is_dir && b.is_dir {
                a.child_count.unwrap_or(0).cmp(&b.child_count.unwrap_or(0))
            } else {
                a.size.cmp(&b.size)
            }
        }
        SortKey::Modified => a.mtime.cmp(&b.mtime),
        SortKey::Type => a.mime.description().cmp(b.mime.description()),
    };
    primary.then_with(|| natural_cmp(&a.key, &b.key)).then_with(|| a.name.cmp(&b.name))
}

/// Sắp xếp danh sách chỉ số (giữ nguyên vector entries để lựa chọn không bị xáo trộn).
pub fn sort_indices(entries: &[Entry], idx: &mut [u32], key: SortKey, desc: bool, folders_first: bool) {
    let cmp = |x: &u32, y: &u32| {
        let (a, b) = (&entries[*x as usize], &entries[*y as usize]);
        let o = if desc {
            // Đảo thứ tự nhưng vẫn giữ thư mục lên trước.
            if folders_first && a.is_dir != b.is_dir {
                compare(a, b, key, true)
            } else {
                compare(b, a, key, false)
            }
        } else {
            compare(a, b, key, folders_first)
        };
        o
    };
    if idx.len() > 5000 {
        idx.par_sort_unstable_by(cmp);
    } else {
        idx.sort_unstable_by(cmp);
    }
}

pub fn permissions_string(mode: u32, is_dir: bool, is_link: bool) -> String {
    let mut s = String::with_capacity(10);
    s.push(if is_link { 'l' } else if is_dir { 'd' } else { '-' });
    let bits = [
        (0o400, 'r'), (0o200, 'w'), (0o100, 'x'),
        (0o040, 'r'), (0o020, 'w'), (0o010, 'x'),
        (0o004, 'r'), (0o002, 'w'), (0o001, 'x'),
    ];
    for (b, c) in bits {
        s.push(if mode & b != 0 { c } else { '-' });
    }
    s
}

pub fn user_name(uid: u32) -> String {
    unsafe {
        let pw = libc::getpwuid(uid);
        if pw.is_null() {
            return uid.to_string();
        }
        std::ffi::CStr::from_ptr((*pw).pw_name).to_string_lossy().into_owned()
    }
}

pub fn group_name(gid: u32) -> String {
    unsafe {
        let gr = libc::getgrgid(gid);
        if gr.is_null() {
            return gid.to_string();
        }
        std::ffi::CStr::from_ptr((*gr).gr_name).to_string_lossy().into_owned()
    }
}

/// Thông tin chi tiết cho hộp thoại Thuộc tính / panel Thông tin.
pub struct Details {
    pub owner: String,
    pub group: String,
    pub perms: String,
    pub accessed: i64,
    pub created: Option<i64>,
    pub link_target: Option<PathBuf>,
}

pub fn details(path: &Path) -> Option<Details> {
    let lmd = std::fs::symlink_metadata(path).ok()?;
    let link_target = if lmd.file_type().is_symlink() { std::fs::read_link(path).ok() } else { None };
    let md = std::fs::metadata(path).unwrap_or(lmd);
    Some(Details {
        owner: user_name(md.uid()),
        group: group_name(md.gid()),
        perms: permissions_string(md.mode(), md.is_dir(), link_target.is_some()),
        accessed: md.atime(),
        created: md
            .created()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64),
        link_target,
    })
}

/// Tính tổng kích thước đệ quy (thuộc tính thư mục). Trả về (bytes, số file, số thư mục).
pub fn dir_size(path: &Path, cancel: &std::sync::atomic::AtomicBool) -> (u64, u64, u64) {
    let mut stack = vec![path.to_path_buf()];
    let (mut bytes, mut files, mut dirs) = (0u64, 0u64, 0u64);
    while let Some(d) = stack.pop() {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                dirs += 1;
                stack.push(e.path());
            } else {
                files += 1;
                if let Ok(md) = e.metadata() {
                    bytes += md.len();
                }
            }
        }
    }
    (bytes, files, dirs)
}

pub fn parent_label(p: &Path) -> String {
    p.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order() {
        let mut v = vec!["file10", "file2", "File1", "file02", "a", "ảnh", "b"];
        v.sort_by(|a, b| natural_cmp(&a.to_lowercase(), &b.to_lowercase()));
        assert_eq!(v, ["a", "b", "File1", "file2", "file02", "file10", "ảnh"]);
        // Không panic với ký tự nhiều byte có chung byte đầu.
        assert_ne!(natural_cmp("à", "á"), Ordering::Equal);
    }

    #[test]
    fn sizes() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KiB");
        assert_eq!(format_size(200 * 1024 * 1024), "200 MiB");
    }

    #[test]
    fn perms() {
        assert_eq!(permissions_string(0o755, true, false), "drwxr-xr-x");
        assert_eq!(permissions_string(0o640, false, false), "-rw-r-----");
    }
}

#[cfg(test)]
mod bench {
    /// cargo test --release bench_large_dir -- --ignored --nocapture
    #[test]
    #[ignore]
    fn bench_large_dir() {
        let d = std::env::temp_dir().join("kdefiles-bench-50k");
        if !d.exists() {
            std::fs::create_dir_all(&d).unwrap();
            for i in 0..50_000 {
                std::fs::write(d.join(format!("file_{i}.{}", ["txt", "png", "rs", "pdf"][i % 4])), b"").unwrap();
            }
        }
        let t = std::time::Instant::now();
        let entries = super::read_dir(&d, "breeze").unwrap();
        let t_read = t.elapsed();
        let mut idx: Vec<u32> = (0..entries.len() as u32).collect();
        let t = std::time::Instant::now();
        super::sort_indices(&entries, &mut idx, super::SortKey::Name, false, true);
        println!("read+stat+mime+icon {} mục: {:?}; sắp xếp tự nhiên: {:?}", entries.len(), t_read, t.elapsed());
    }
}
