//! Cơ sở dữ liệu MIME theo chuẩn freedesktop (shared-mime-info).
//! Đọc /usr/share/mime/{globs2, generic-icons, icons, subclasses} một lần (lazy),
//! mô tả loại file đọc lười từ /usr/share/mime/<type>.xml và cache lại.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;

pub struct MimeType {
    pub name: &'static str,
    /// Tên icon chính (vd. "text-plain").
    pub icon: &'static str,
    /// Tên icon chung (vd. "text-x-generic").
    pub generic_icon: Option<&'static str>,
    pub parent: Option<&'static str>,
    comment: OnceLock<String>,
}

impl MimeType {
    /// Mô tả dễ đọc (ưu tiên tiếng Việt nếu có trong shared-mime-info).
    pub fn description(&self) -> &str {
        self.comment.get_or_init(|| load_comment(self.name).unwrap_or_else(|| self.name.to_string()))
    }

    pub fn is_image(&self) -> bool {
        self.name.starts_with("image/")
    }

    pub fn is_text(&self) -> bool {
        self.name.starts_with("text/")
            || matches!(self.parent, Some(p) if p.starts_with("text/"))
    }
}

pub struct MimeDb {
    types: HashMap<&'static str, &'static MimeType>,
    by_ext: HashMap<String, &'static str>,
    by_name: HashMap<String, &'static str>,
    /// Glob phức tạp dạng "prefix*" (vd. "README*", "Makefile.*").
    prefix_globs: Vec<(String, &'static str)>,
}

static DB: OnceLock<MimeDb> = OnceLock::new();

pub fn db() -> &'static MimeDb {
    DB.get_or_init(MimeDb::load)
}

fn leak(s: &str) -> &'static str {
    Box::leak(s.to_string().into_boxed_str())
}

const MIME_DIRS: [&str; 2] = ["/usr/share/mime", "/usr/local/share/mime"];

impl MimeDb {
    fn load() -> Self {
        let mut generic: HashMap<String, String> = HashMap::new();
        let mut icons: HashMap<String, String> = HashMap::new();
        let mut parents: HashMap<String, String> = HashMap::new();
        let mut by_ext_w: HashMap<String, (u32, String)> = HashMap::new();
        let mut by_name: HashMap<String, String> = HashMap::new();
        let mut prefix: Vec<(String, String)> = Vec::new();

        let home_mime = std::env::var("HOME").map(|h| format!("{h}/.local/share/mime")).ok();
        let dirs = MIME_DIRS.iter().map(|s| s.to_string()).chain(home_mime);
        for dir in dirs {
            if let Ok(s) = std::fs::read_to_string(format!("{dir}/generic-icons")) {
                for l in s.lines() {
                    if let Some((m, i)) = l.split_once(':') {
                        generic.insert(m.to_string(), i.to_string());
                    }
                }
            }
            if let Ok(s) = std::fs::read_to_string(format!("{dir}/icons")) {
                for l in s.lines() {
                    if let Some((m, i)) = l.split_once(':') {
                        icons.insert(m.to_string(), i.to_string());
                    }
                }
            }
            if let Ok(s) = std::fs::read_to_string(format!("{dir}/subclasses")) {
                for l in s.lines() {
                    if let Some((m, p)) = l.split_once(' ') {
                        parents.entry(m.to_string()).or_insert_with(|| p.to_string());
                    }
                }
            }
            if let Ok(s) = std::fs::read_to_string(format!("{dir}/globs2")) {
                for l in s.lines() {
                    if l.starts_with('#') {
                        continue;
                    }
                    let mut it = l.splitn(4, ':');
                    let (Some(w), Some(m), Some(g)) = (it.next(), it.next(), it.next()) else {
                        continue;
                    };
                    let flags = it.next().unwrap_or("");
                    let w: u32 = w.parse().unwrap_or(50);
                    let case_sensitive = flags.contains("cs");
                    if let Some(ext) = g.strip_prefix("*.") {
                        if !ext.contains(['*', '?', '[']) {
                            let ext = if case_sensitive { ext.to_string() } else { ext.to_lowercase() };
                            let e = by_ext_w.entry(ext).or_insert((0, String::new()));
                            if w > e.0 || e.1.is_empty() {
                                *e = (w, m.to_string());
                            }
                            continue;
                        }
                    }
                    if !g.contains(['*', '?', '[']) {
                        by_name.entry(g.to_lowercase()).or_insert_with(|| m.to_string());
                    } else if let Some(p) = g.strip_suffix('*') {
                        if !p.contains(['*', '?', '[']) {
                            prefix.push((p.to_lowercase(), m.to_string()));
                        }
                    }
                }
            }
        }

        let mut types: HashMap<&'static str, &'static MimeType> = HashMap::new();
        let intern = |name: &str, types: &mut HashMap<&'static str, &'static MimeType>| -> &'static str {
            if let Some(t) = types.get(name) {
                return t.name;
            }
            let n = leak(name);
            let icon = icons
                .get(name)
                .map(|s| leak(s))
                .unwrap_or_else(|| leak(&name.replace('/', "-")));
            let t: &'static MimeType = Box::leak(Box::new(MimeType {
                name: n,
                icon,
                generic_icon: generic.get(name).map(|s| leak(s)),
                parent: parents.get(name).map(|s| leak(s)),
                comment: OnceLock::new(),
            }));
            types.insert(n, t);
            n
        };

        let by_ext = by_ext_w
            .into_iter()
            .map(|(k, (_, m))| (k, intern(&m, &mut types)))
            .collect();
        let by_name = by_name
            .into_iter()
            .map(|(k, m)| (k, intern(&m, &mut types)))
            .collect();
        let prefix_globs = prefix
            .into_iter()
            .map(|(k, m)| (k, intern(&m, &mut types)))
            .collect();
        for m in [
            "inode/directory",
            "application/octet-stream",
            "application/x-executable",
            "application/x-zerosize",
            "text/plain",
            "application/x-shellscript",
            "inode/symlink",
        ] {
            intern(m, &mut types);
        }
        // Tạo luôn các MIME cha để tra icon dự phòng.
        let parent_names: Vec<String> = parents.values().cloned().collect();
        for p in parent_names {
            intern(&p, &mut types);
        }
        Self { types, by_ext, by_name, prefix_globs }
    }

    pub fn get(&self, name: &str) -> &'static MimeType {
        self.types
            .get(name)
            .copied()
            .unwrap_or_else(|| self.types["application/octet-stream"])
    }

    pub fn directory(&self) -> &'static MimeType {
        self.get("inode/directory")
    }

    /// Đoán MIME chỉ dựa vào tên file. None nếu không khớp glob nào.
    pub fn guess_by_name(&self, name: &str) -> Option<&'static MimeType> {
        self.guess_by_name_lower(name, &name.to_lowercase())
    }

    /// Như `guess_by_name` nhưng nhận sẵn tên viết thường (tránh cấp phát lại khi nạp thư mục).
    pub fn guess_by_name_lower(&self, name: &str, lower: &str) -> Option<&'static MimeType> {
        if let Some(m) = self.by_name.get(lower) {
            return Some(self.get(m));
        }
        // Thử phần mở rộng dài nhất trước (vd. "tar.gz" rồi "gz").
        let mut idx = 0;
        while let Some(pos) = name[idx..].find('.') {
            let start = idx + pos + 1;
            if start > 1 || idx > 0 {
                let ext = &name[start..];
                if let Some(m) = self.by_ext.get(ext) {
                    return Some(self.get(m));
                }
                if let Some(m) = self.by_ext.get(&lower[start..]) {
                    return Some(self.get(m));
                }
            }
            idx = start;
        }
        for (p, m) in &self.prefix_globs {
            if lower.starts_with(p.as_str()) {
                return Some(self.get(m));
            }
        }
        None
    }

    /// Đoán MIME theo tên; nếu không được thì đọc vài byte đầu (magic đơn giản).
    pub fn guess(&self, path: &Path, name: &str, size: u64, executable: bool) -> &'static MimeType {
        self.guess_lower(path, name, &name.to_lowercase(), size, executable)
    }

    /// Như `guess` nhưng nhận sẵn tên viết thường.
    pub fn guess_lower(&self, path: &Path, name: &str, lower: &str, size: u64, executable: bool) -> &'static MimeType {
        if let Some(m) = self.guess_by_name_lower(name, lower) {
            return m;
        }
        if size == 0 {
            return self.get("application/x-zerosize");
        }
        let mut buf = [0u8; 256];
        let n = std::fs::File::open(path)
            .and_then(|mut f| f.read(&mut buf))
            .unwrap_or(0);
        let head = &buf[..n];
        if head.starts_with(b"\x7fELF") {
            return self.get("application/x-executable");
        }
        if head.starts_with(b"#!") {
            return self.get("application/x-shellscript");
        }
        if head.starts_with(b"\x89PNG") {
            return self.get("image/png");
        }
        if head.starts_with(b"\xff\xd8\xff") {
            return self.get("image/jpeg");
        }
        if head.starts_with(b"%PDF") {
            return self.get("application/pdf");
        }
        if head.starts_with(b"PK\x03\x04") {
            return self.get("application/zip");
        }
        if n > 0 && std::str::from_utf8(head).is_ok() && !head.contains(&0) {
            return self.get("text/plain");
        }
        if executable {
            return self.get("application/x-executable");
        }
        self.get("application/octet-stream")
    }
}

fn load_comment(mime: &str) -> Option<String> {
    for dir in MIME_DIRS {
        let Ok(xml) = std::fs::read_to_string(format!("{dir}/{mime}.xml")) else {
            continue;
        };
        let mut default = None;
        let mut vi = None;
        let mut rest = xml.as_str();
        while let Some(pos) = rest.find("<comment") {
            rest = &rest[pos + 8..];
            let Some(close) = rest.find('>') else { break };
            let attrs = &rest[..close];
            let body_start = close + 1;
            let Some(end) = rest[body_start..].find("</comment>") else { break };
            let text = unescape(&rest[body_start..body_start + end]);
            if attrs.trim().is_empty() {
                default.get_or_insert(text);
            } else if attrs.contains("xml:lang=\"vi\"") {
                vi = Some(text);
            }
            rest = &rest[body_start + end..];
        }
        if let Some(c) = vi.or(default) {
            return Some(c);
        }
    }
    None
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}
