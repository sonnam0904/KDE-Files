//! Tìm kiếm: so khớp tên không phân biệt dấu, tìm trong nội dung file, lọc theo loại / ngày / cỡ.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures::channel::mpsc;

use crate::fsmodel::{self, Entry};

/// File lớn hơn mức này không được đọc khi tìm trong nội dung.
const CONTENT_MAX: u64 = 16 * 1024 * 1024;

pub const KINDS: [&str; 7] = ["Mọi loại", "Thư mục", "Ảnh", "Video", "Âm thanh", "Tài liệu", "File nén"];
pub const AGES: [(&str, i64); 5] = [("Mọi lúc", 0), ("24 giờ qua", 1), ("7 ngày qua", 7), ("30 ngày qua", 30), ("1 năm qua", 365)];
pub const SIZES: [(&str, u64); 5] = [("Mọi cỡ", 0), ("> 1 MB", 1 << 20), ("> 100 MB", 100 << 20), ("> 1 GB", 1 << 30), ("> 10 GB", 10 << 30)];

/// Tuỳ chọn tìm kiếm (chỉ số vào `KINDS` / `AGES` / `SIZES`).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Opts {
    /// Tìm cả trong nội dung file văn bản.
    pub content: bool,
    pub kind: usize,
    pub age: usize,
    pub size: usize,
}

impl Opts {
    /// Có bộ lọc nào đang bật (khi đó tìm được cả khi chưa gõ từ khoá).
    pub fn filtering(&self) -> bool {
        self.kind != 0 || self.age != 0 || self.size != 0
    }
}

/// Bỏ dấu tiếng Việt (chuỗi đã viết thường), bỏ cả dấu tổ hợp của tên dạng NFD.
pub fn fold(s: &str) -> String {
    if s.is_ascii() {
        return s.to_string();
    }
    s.chars().filter(|c| !('\u{300}'..='\u{36f}').contains(c)).map(crate::pane::fold_vi).collect()
}

/// `name` (đã viết thường) có chứa `query` (đã viết thường)? Từ khoá không dấu khớp cả tên có dấu
/// ("tai lieu" khớp "Tài liệu"); từ khoá có dấu thì phải khớp đúng dấu.
pub fn name_matches(name: &str, query: &str) -> bool {
    if name.contains(query) {
        return true;
    }
    let q = fold(query);
    q == query && !name.is_ascii() && fold(name).contains(&q)
}

fn kind_matches(kind: usize, e: &Entry) -> bool {
    let m = e.mime.name;
    match kind {
        1 => e.is_dir,
        2 => !e.is_dir && m.starts_with("image/"),
        3 => !e.is_dir && m.starts_with("video/"),
        4 => !e.is_dir && m.starts_with("audio/"),
        5 => {
            !e.is_dir
                && (e.mime.is_text()
                    || ["pdf", "document", "msword", "spreadsheet", "ms-excel", "presentation", "ms-powerpoint", "epub", "rtf"].iter().any(|k| m.contains(k)))
        }
        6 => !e.is_dir && crate::archive::is_archive(m),
        _ => true,
    }
}

fn filters_match(opts: &Opts, e: &Entry, now: i64) -> bool {
    if !kind_matches(opts.kind, e) {
        return false;
    }
    let days = AGES[opts.age.min(AGES.len() - 1)].1;
    if days > 0 && e.mtime < now - days * 86_400 {
        return false;
    }
    let min = SIZES[opts.size.min(SIZES.len() - 1)].1;
    min == 0 || (!e.is_dir && e.size > min)
}

/// Nội dung file (văn bản, không quá lớn) có chứa `query` (đã viết thường)?
pub fn file_contains(path: &Path, query: &str) -> bool {
    let Ok(bytes) = std::fs::read(path) else { return false };
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return false; // file nhị phân
    }
    let text = String::from_utf8_lossy(&bytes).to_lowercase();
    name_matches(&text, query)
}

/// Luồng tìm kiếm: duyệt cây thư mục, gửi kết quả theo lô.
pub fn worker(root: PathBuf, query: String, opts: Opts, show_hidden: bool, cancel: Arc<AtomicBool>, tx: mpsc::UnboundedSender<Vec<Entry>>) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let filtering = opts.filtering();
    let mut batch = Vec::new();
    let mut last = Instant::now();
    let mut stack = vec![root];
    let mut total = 0usize;
    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !show_hidden && name.starts_with('.') {
                continue;
            }
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                stack.push(e.path());
            }
            let name_ok = query.is_empty() || name_matches(&name.to_lowercase(), &query);
            let try_content = opts.content && !name_ok && ft.is_file();
            if !name_ok && !try_content {
                continue;
            }
            let Some(mut entry) = fsmodel::make_entry(e.path(), name) else { continue };
            if filtering && !filters_match(&opts, &entry, now) {
                continue;
            }
            if try_content {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                if entry.size == 0 || entry.size > CONTENT_MAX || !file_contains(&entry.path, &query) {
                    continue;
                }
            }
            entry.extra = Some(fsmodel::parent_label(&entry.path).into());
            batch.push(entry);
            total += 1;
        }
        if !batch.is_empty() && (batch.len() >= 500 || last.elapsed() > Duration::from_millis(150)) {
            if tx.unbounded_send(std::mem::take(&mut batch)).is_err() {
                return;
            }
            last = Instant::now();
        }
        if total > 50_000 {
            break;
        }
    }
    if !batch.is_empty() {
        let _ = tx.unbounded_send(batch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;

    #[test]
    fn folded_names() {
        assert!(name_matches("tài liệu 2024.pdf", "tai lieu"));
        assert!(name_matches("tài liệu 2024.pdf", "liệu"));
        assert!(!name_matches("tai lieu.pdf", "liệu"), "từ khoá có dấu phải khớp đúng dấu");
        assert!(name_matches("đường đi.txt", "duong"));
        assert!(name_matches("ta\u{300}i", "tai"));
        assert!(!name_matches("ghi chú", "tai"));
    }

    fn run(root: &Path, query: &str, opts: Opts) -> Vec<String> {
        let (tx, rx) = mpsc::unbounded();
        worker(root.to_path_buf(), query.to_string(), opts, false, Arc::new(AtomicBool::new(false)), tx);
        let mut names: Vec<String> =
            futures::executor::block_on(rx.collect::<Vec<_>>()).into_iter().flatten().map(|e| e.name.to_string()).collect();
        names.sort();
        names
    }

    #[test]
    fn content_and_filters() {
        let d = std::env::temp_dir().join(format!("kdefiles-search-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("Báo cáo")).unwrap();
        std::fs::write(d.join("Báo cáo/ghi chú.txt"), "Hạn nộp HỢP ĐỒNG là thứ Sáu").unwrap();
        std::fs::write(d.join("hop dong.md"), "không liên quan").unwrap();
        std::fs::write(d.join("nhi phan.bin"), b"hop dong\0\x01\x02").unwrap();
        std::fs::write(d.join("lon.iso"), vec![b'a'; 2 << 20]).unwrap();
        // Chỉ theo tên (không dấu khớp có dấu).
        assert_eq!(run(&d, "bao cao", Opts::default()), ["Báo cáo"]);
        assert_eq!(run(&d, "hop dong", Opts::default()), ["hop dong.md"]);
        // Cả nội dung: thêm file văn bản chứa từ khoá, bỏ qua file nhị phân.
        let content = Opts { content: true, ..Default::default() };
        assert_eq!(run(&d, "hop dong", content), ["ghi chú.txt", "hop dong.md"]);
        // Chỉ bộ lọc, không từ khoá.
        assert_eq!(run(&d, "", Opts { size: 1, ..Default::default() }), ["lon.iso"]);
        assert_eq!(run(&d, "", Opts { kind: 1, ..Default::default() }), ["Báo cáo"]);
        assert_eq!(run(&d, "", Opts { age: 1, kind: 5, ..Default::default() }), ["ghi chú.txt", "hop dong.md"]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
