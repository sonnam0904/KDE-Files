//! Mô hình dữ liệu file: đọc thư mục (chạy nền), sắp xếp tự nhiên, định dạng hiển thị.
//! Chuỗi hiển thị (kích thước, ngày) chỉ định dạng lúc vẽ, cho các dòng đang hiện: thư mục 100k
//! file mà định dạng sẵn thì tốn cả CPU lúc nạp lẫn RAM.

use std::cmp::Ordering;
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
    /// Số mục con của thư mục (đếm nền sau khi nạp).
    pub child_count: ChildCount,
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

    /// Cột Kích thước: dung lượng file, hoặc "N mục" với thư mục.
    pub fn size_text(&self) -> SharedString {
        if !self.is_dir {
            return format_size(self.size).into();
        }
        match self.child_count {
            ChildCount::Unknown => SharedString::default(),
            ChildCount::Failed => "—".into(),
            ChildCount::Count(n) => format_count(n).into(),
        }
    }

    /// Cột Sửa đổi.
    pub fn date_text(&self) -> SharedString {
        DateFmt::with_cached(|d| d.format(self.mtime)).into()
    }

    /// Icon theo theme: thư mục đặc biệt (Tải về, Ảnh…) hoặc theo MIME. Tra lúc vẽ, chỉ cho dòng
    /// đang hiện (cache toàn cục trong `icons`), thay vì lưu 2 chuỗi trong mỗi mục.
    /// `size` = cỡ hiển thị (px logic) — icon được dựng đúng cỡ đó cho nét.
    pub fn icon(&self, theme: &'static str, size: u32) -> SharedString {
        if self.is_dir {
            icons::for_folder(theme, &self.path, size)
        } else {
            icons::for_mime(theme, self.mime, size)
        }
    }

    /// Thẻ của mục (đọc xattr khi cần — không đọc lúc nạp thư mục).
    pub fn tags(&self) -> Vec<String> {
        crate::tags::read(&self.path)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ChildCount {
    #[default]
    Unknown,
    Failed,
    Count(u32),
}

impl ChildCount {
    pub fn get(self) -> u32 {
        match self {
            ChildCount::Count(n) => n,
            _ => 0,
        }
    }
}

pub const ICON_SMALL: u32 = 32;
pub const ICON_LARGE: u32 = 96;

pub struct DateFmt {
    today: chrono::NaiveDate,
}

impl DateFmt {
    pub fn new() -> Self {
        Self { today: Local::now().date_naive() }
    }

    /// Dùng một `DateFmt` dùng chung cho luồng hiện tại, làm mới "hôm nay" mỗi phút.
    pub fn with_cached<R>(f: impl FnOnce(&DateFmt) -> R) -> R {
        use std::cell::RefCell;
        use std::time::Instant;
        thread_local! {
            static CACHED: RefCell<(Instant, DateFmt)> = RefCell::new((Instant::now(), DateFmt::new()));
        }
        CACHED.with(|c| {
            let mut c = c.borrow_mut();
            if c.0.elapsed().as_secs() >= 60 {
                *c = (Instant::now(), DateFmt::new());
            }
            f(&c.1)
        })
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
        .map(|d| {
            use chrono::Datelike;
            const DAYS: [&str; 7] = ["Thứ Hai", "Thứ Ba", "Thứ Tư", "Thứ Năm", "Thứ Sáu", "Thứ Bảy", "Chủ Nhật"];
            format!("{}, {}", DAYS[d.weekday().num_days_from_monday() as usize], d.format("%d/%m/%Y %H:%M:%S"))
        })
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

/// Các trường metadata một mục cần (lấy từ `std::fs::Metadata` hoặc thẳng từ `fstatat`).
struct RawMeta {
    is_symlink: bool,
    is_dir: bool,
    mode: u32,
    size: u64,
    mtime: i64,
}

fn raw_meta_path(path: &Path) -> Option<RawMeta> {
    let lmd = std::fs::symlink_metadata(path).ok()?;
    let is_symlink = lmd.file_type().is_symlink();
    let md = if is_symlink { std::fs::metadata(path).unwrap_or(lmd) } else { lmd };
    let is_dir = md.is_dir();
    Some(RawMeta { is_symlink, is_dir, mode: crate::sys::mode(&md), size: if is_dir { 0 } else { md.len() }, mtime: mtime_of(&md) })
}

/// `fstatat` tương đối với thư mục đã mở: kernel chỉ tra một thành phần tên thay vì cả đường dẫn.
#[cfg(unix)]
fn raw_meta_at(dirfd: std::os::fd::RawFd, name: &std::ffi::OsStr) -> Option<RawMeta> {
    use std::os::unix::ffi::OsStrExt;
    // Tên một thành phần tối đa 255 byte (NAME_MAX): chép vào buffer trên stack thay vì CString.
    let b = name.as_bytes();
    if b.len() >= 256 || b.contains(&0) {
        return None;
    }
    let mut c = [0u8; 256];
    c[..b.len()].copy_from_slice(b);
    let stat_at = |flags: libc::c_int| {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        (unsafe { libc::fstatat(dirfd, c.as_ptr().cast(), &mut st, flags) } == 0).then_some(st)
    };
    let lst = stat_at(libc::AT_SYMLINK_NOFOLLOW)?;
    let is_symlink = lst.st_mode & libc::S_IFMT == libc::S_IFLNK;
    let st = if is_symlink { stat_at(0).unwrap_or(lst) } else { lst };
    let is_dir = st.st_mode & libc::S_IFMT == libc::S_IFDIR;
    Some(RawMeta {
        is_symlink,
        is_dir,
        mode: st.st_mode as u32,
        size: if is_dir { 0 } else { st.st_size as u64 },
        mtime: (st.st_mtime as i64).max(0),
    })
}

/// Tạo Entry từ một đường dẫn (dùng cho đọc thư mục và kết quả tìm kiếm).
pub fn make_entry(path: PathBuf, name: String) -> Option<Entry> {
    let m = raw_meta_path(&path)?;
    Some(entry_from(path, name, m))
}

fn entry_from(path: PathBuf, name: String, m: RawMeta) -> Entry {
    let db = mime::db();
    let key: Box<str> = name.to_lowercase().into_boxed_str();
    let mime = if m.is_dir { db.directory() } else { db.guess_lower(&path, &name, &key, m.size, m.mode & 0o111 != 0) };
    Entry {
        is_hidden: name.starts_with('.'),
        name: name.into(),
        path,
        key,
        is_dir: m.is_dir,
        is_symlink: m.is_symlink,
        size: m.size,
        mtime: m.mtime,
        mode: m.mode,
        mime,
        child_count: ChildCount::Unknown,
        extra: None,
    }
}

/// Đọc toàn bộ thư mục (gọi trên luồng nền). Stat song song bằng rayon.
pub fn read_dir(dir: &Path) -> Result<Vec<Entry>, String> {
    let rd = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
    // Vòng đơn luồng chỉ lấy tên; ghép đường dẫn và stat làm song song.
    let names: Vec<std::ffi::OsString> = rd.filter_map(|e| e.ok()).map(|e| e.file_name()).collect();
    let in_trash = dir == crate::places::trash_files_dir();
    #[cfg(unix)]
    let dirf = std::fs::File::open(dir).ok();
    let mut entries: Vec<Entry> = names
        .into_par_iter()
        .with_min_len(256)
        .filter_map(|os| {
            #[cfg(unix)]
            let meta = match &dirf {
                Some(f) => raw_meta_at(std::os::fd::AsRawFd::as_raw_fd(f), &os),
                None => raw_meta_path(&dir.join(&os)),
            };
            #[cfg(not(unix))]
            let meta = raw_meta_path(&dir.join(&os));
            let meta = meta?;
            // Một lần cấp phát đúng cỡ (`dir.join` cấp phát rồi realloc — chậm khi nhiều luồng cùng làm).
            let mut path = PathBuf::with_capacity(dir.as_os_str().len() + 1 + os.len());
            path.push(dir);
            path.push(&os);
            let name = os.into_string().unwrap_or_else(|o| o.to_string_lossy().into_owned());
            Some(entry_from(path, name, meta))
        })
        .collect();
    if in_trash {
        let info_dir = crate::places::data_home().join("Trash/info");
        for e in &mut entries {
            if let Some(orig) = crate::ops::trash_original_path(&info_dir, &e.name) {
                e.extra = Some(orig.to_string_lossy().to_string().into());
            }
        }
    }
    // Thư mục "Mạng": hiện `son@10.0.0.5` thay cho tên thô của GVfs (đường dẫn giữ nguyên).
    #[cfg(target_os = "linux")]
    if dir == crate::net::gvfs_root() {
        for e in &mut entries {
            if let Some(label) = crate::net::mount_label(&e.path) {
                e.key = label.to_lowercase().into_boxed_str();
                e.name = label.into();
            }
        }
    }
    Ok(entries)
}

/// Ghi nhận file có thẻ vào chỉ mục thẻ (để mục "Thẻ" ở panel Địa điểm tìm thấy, kể cả thẻ do
/// Dolphin gán). Đọc xattr của từng file nên chạy nền *sau* khi danh sách đã hiện.
pub fn observe_tags(paths: &[PathBuf]) {
    let tagged: Vec<(PathBuf, Vec<String>)> = paths
        .iter()
        .filter_map(|p| {
            let t = crate::tags::read(p);
            (!t.is_empty()).then(|| (p.clone(), t))
        })
        .collect();
    crate::tags::observe(&tagged);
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
            // So từng byte: thứ tự byte UTF-8 trùng thứ tự code point, và byte chữ số luôn là ASCII
            // (byte tiếp nối của ký tự nhiều byte không bao giờ là '0'..'9').
            if ca != cb {
                return ca.cmp(&cb);
            }
            i += 1;
            j += 1;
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
                a.child_count.get().cmp(&b.child_count.get())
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
    if key == SortKey::Name {
        sort_by_name(entries, idx, desc, folders_first);
        return;
    }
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

/// Sắp theo tên: sort một mảng (thư mục?, khoá, chỉ số) nằm liền nhau trong bộ nhớ thay vì nhảy
/// qua `entries[i]` ở mỗi phép so sánh. Cùng thứ tự với `compare(.., SortKey::Name, ..)`.
fn sort_by_name(entries: &[Entry], idx: &mut [u32], desc: bool, folders_first: bool) {
    let mut v: Vec<(bool, &str, u32)> = idx.iter().map(|&i| (entries[i as usize].is_dir, &*entries[i as usize].key, i)).collect();
    let by_name = |a: &(bool, &str, u32), b: &(bool, &str, u32)| {
        natural_cmp(a.1, b.1).then_with(|| entries[a.2 as usize].name.cmp(&entries[b.2 as usize].name))
    };
    let cmp = |a: &(bool, &str, u32), b: &(bool, &str, u32)| {
        if folders_first && a.0 != b.0 {
            return if a.0 { Ordering::Less } else { Ordering::Greater };
        }
        if desc { by_name(b, a) } else { by_name(a, b) }
    };
    if v.len() > 5000 {
        v.par_sort_unstable_by(cmp);
    } else {
        v.sort_unstable_by(cmp);
    }
    for (slot, (_, _, i)) in idx.iter_mut().zip(v) {
        *slot = i;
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

pub use crate::sys::{group_name, user_name};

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
        owner: user_name(crate::sys::uid(&md)),
        group: group_name(crate::sys::gid(&md)),
        perms: permissions_string(crate::sys::mode(&md), md.is_dir(), link_target.is_some()),
        accessed: crate::sys::atime(&md),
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

    /// Bản so sánh cũ (giải mã từng ký tự) — để đối chiếu với bản so từng byte.
    fn natural_cmp_chars(a: &str, b: &str) -> Ordering {
        let (ab, bb) = (a.as_bytes(), b.as_bytes());
        let (mut i, mut j) = (0, 0);
        while i < ab.len() && j < bb.len() {
            let (ca, cb) = (ab[i], bb[j]);
            if ca.is_ascii_digit() && cb.is_ascii_digit() {
                let (si, sj) = (i, j);
                while i < ab.len() && ab[i] == b'0' { i += 1; }
                while j < bb.len() && bb[j] == b'0' { j += 1; }
                let (ni, nj) = (i, j);
                while i < ab.len() && ab[i].is_ascii_digit() { i += 1; }
                while j < bb.len() && bb[j].is_ascii_digit() { j += 1; }
                let ord = (i - ni).cmp(&(j - nj)).then_with(|| ab[ni..i].cmp(&bb[nj..j]));
                if ord != Ordering::Equal { return ord; }
                let zo = (ni - si).cmp(&(nj - sj));
                if zo != Ordering::Equal { return zo; }
            } else {
                let a_ch = a[i..].chars().next().unwrap();
                let b_ch = b[j..].chars().next().unwrap();
                if a_ch != b_ch { return a_ch.cmp(&b_ch); }
                i += a_ch.len_utf8();
                j += b_ch.len_utf8();
            }
        }
        (ab.len() - i).cmp(&(bb.len() - j))
    }

    const NAMES: &[&str] = &[
        "file10", "file9", "file09", "file009", "File2", "file2", "ảnh 10", "Ảnh 2", "anh", "ánh", "Đường", "đường",
        "duong", "z", "Z", "😀 1", "😀 01", "a😀b", "aéb", "a1b", "a01b", "", ".ẩn", "_x", "10", "9", "09", "ü", "u",
        "日本", "日本2", "dir", "Dir 3", "dir 20",
    ];

    #[test]
    fn natural_cmp_bytes_matches_chars() {
        for a in NAMES {
            for b in NAMES {
                let (a, b) = (a.to_lowercase(), b.to_lowercase());
                assert_eq!(natural_cmp(&a, &b), natural_cmp_chars(&a, &b), "{a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn sort_by_name_matches_compare() {
        let entries: Vec<Entry> = NAMES
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let is_dir = n.starts_with("dir") || n.starts_with("Dir") || i % 5 == 0;
                entry_from(PathBuf::from(n), n.to_string(), RawMeta { is_symlink: false, is_dir, mode: 0o644, size: 0, mtime: 0 })
            })
            .collect();
        for desc in [false, true] {
            for ff in [false, true] {
                let mut fast: Vec<u32> = (0..entries.len() as u32).collect();
                sort_by_name(&entries, &mut fast, desc, ff);
                let mut slow: Vec<u32> = (0..entries.len() as u32).collect();
                slow.sort_by(|x, y| {
                    let (a, b) = (&entries[*x as usize], &entries[*y as usize]);
                    if desc {
                        if ff && a.is_dir != b.is_dir { compare(a, b, SortKey::Name, true) } else { compare(b, a, SortKey::Name, false) }
                    } else {
                        compare(a, b, SortKey::Name, ff)
                    }
                });
                assert_eq!(fast, slow, "desc={desc} folders_first={ff}");
            }
        }
    }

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
        let entries = super::read_dir(&d).unwrap();
        let t_read = t.elapsed();
        let mut idx: Vec<u32> = (0..entries.len() as u32).collect();
        let t = std::time::Instant::now();
        super::sort_indices(&entries, &mut idx, super::SortKey::Name, false, true);
        println!("read+stat+mime+icon {} mục: {:?}; sắp xếp tự nhiên: {:?}", entries.len(), t_read, t.elapsed());
    }
}
