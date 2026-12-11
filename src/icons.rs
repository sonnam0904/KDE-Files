//! Tra cứu icon theo chuẩn freedesktop icon theme (Breeze → hicolor → Adwaita).
//! Kết quả được cache theo (theme, tên, cỡ) nên mỗi icon chỉ tra một lần.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use gpui::SharedString;

use crate::mime::MimeType;

const CONTEXTS: [&str; 9] = [
    "places", "mimetypes", "devices", "actions", "apps", "status", "emblems", "categories",
    "preferences",
];
const SIZES: [u32; 9] = [16, 22, 32, 48, 64, 96, 24, 128, 256];

type Key = (&'static str, String, u32);
static CACHE: OnceLock<Mutex<HashMap<Key, Option<SharedString>>>> = OnceLock::new();

fn icon_roots() -> Vec<String> {
    let mut v = Vec::new();
    if let Ok(h) = std::env::var("HOME") {
        v.push(format!("{h}/.local/share/icons"));
        v.push(format!("{h}/.icons"));
    }
    if let Ok(d) = std::env::var("XDG_DATA_DIRS") {
        for p in d.split(':').filter(|p| !p.is_empty()) {
            v.push(format!("{p}/icons"));
        }
    }
    v.push("/usr/share/icons".into());
    v.dedup();
    v
}

fn roots() -> &'static [String] {
    static R: OnceLock<Vec<String>> = OnceLock::new();
    R.get_or_init(icon_roots)
}

/// Danh sách cỡ ưu tiên: cỡ gần nhất ≥ yêu cầu trước, rồi các cỡ còn lại.
fn size_order(size: u32) -> Vec<u32> {
    let mut v: Vec<u32> = SIZES.to_vec();
    v.sort_by_key(|s| {
        if *s >= size {
            (0, *s - size)
        } else {
            (1, size - *s)
        }
    });
    v
}

fn find_in_theme(theme: &str, name: &str, size: u32) -> Option<String> {
    for root in roots() {
        let base = format!("{root}/{theme}");
        if !Path::new(&base).is_dir() {
            continue;
        }
        // Bố cục Breeze: <ctx>/<size>/<name>.svg
        for s in size_order(size) {
            for ctx in CONTEXTS {
                let p = format!("{base}/{ctx}/{s}/{name}.svg");
                if Path::new(&p).exists() {
                    return Some(p);
                }
            }
        }
        // Bố cục hicolor/Adwaita: <size>x<size>/<ctx>/<name>.{svg,png}, scalable/<ctx>/
        for s in size_order(size) {
            for ctx in CONTEXTS {
                for ext in ["png", "svg"] {
                    let p = format!("{base}/{s}x{s}/{ctx}/{name}.{ext}");
                    if Path::new(&p).exists() {
                        return Some(p);
                    }
                }
            }
        }
        for ctx in CONTEXTS {
            let p = format!("{base}/scalable/{ctx}/{name}.svg");
            if Path::new(&p).exists() {
                return Some(p);
            }
        }
    }
    None
}

/// Tìm đường dẫn file icon. `theme` là "breeze" hoặc "breeze-dark".
pub fn lookup(theme: &'static str, name: &str, size: u32) -> Option<SharedString> {
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (theme, name.to_string(), size);
    if let Some(v) = cache.lock().unwrap().get(&key) {
        return v.clone();
    }
    let dark = theme == "breeze-dark";
    // Bộ icon flat của KDE Files trước (icon nhỏ → glyph nét, icon lớn → thư mục/file phẳng).
    let flat = if size <= 24 { crate::flaticons::glyph(name, dark) } else { crate::flaticons::large(name, size) };
    let found = if let Some(p) = flat {
        Some(p.to_string())
    } else if name.starts_with('/') {
        Path::new(name).exists().then(|| name.to_string())
    } else {
        [theme, "breeze", "hicolor", "Adwaita", "Pop", "gnome"]
            .iter()
            .find_map(|t| find_in_theme(t, name, size))
            .or_else(|| {
                ["png", "svg", "xpm"].iter().find_map(|ext| {
                    let p = format!("/usr/share/pixmaps/{name}.{ext}");
                    Path::new(&p).exists().then_some(p)
                })
            })
    };
    let found = found.map(SharedString::from);
    cache.lock().unwrap().insert(key, found.clone());
    found
}

/// Tìm icon đầu tiên tồn tại trong danh sách tên.
pub fn lookup_any(theme: &'static str, names: &[&str], size: u32) -> Option<SharedString> {
    names.iter().find_map(|n| lookup(theme, n, size))
}

/// Icon cho một loại MIME (có dự phòng theo generic-icon / MIME cha).
pub fn for_mime(_theme: &'static str, mime: &MimeType, size: u32) -> SharedString {
    crate::flaticons::file(mime, size)
}

/// Icon theo icon theme hệ thống (không dùng bộ flat) — giữ lại cho nơi cần icon gốc.
#[allow(dead_code)]
pub fn for_mime_system(theme: &'static str, mime: &MimeType, size: u32) -> SharedString {
    if let Some(p) = lookup(theme, mime.icon, size) {
        return p;
    }
    if let Some(g) = mime.generic_icon {
        if let Some(p) = lookup(theme, g, size) {
            return p;
        }
    }
    if let Some(parent) = mime.parent {
        let pm = crate::mime::db().get(parent);
        if pm.name != mime.name {
            if let Some(p) = lookup(theme, pm.icon, size) {
                return p;
            }
        }
    }
    let top = mime.name.split('/').next().unwrap_or("");
    let generic = format!("{top}-x-generic");
    lookup_any(theme, &[&generic, "unknown", "text-x-generic"], size).unwrap_or_default()
}

/// Icon thư mục, có xét các thư mục đặc biệt (Home, Tài liệu, Tải về…).
pub fn for_folder(_theme: &'static str, path: &Path, size: u32) -> SharedString {
    crate::flaticons::folder(crate::places::special_folder_icon(path), size)
}

/// Icon hành động (thanh công cụ, menu) — cỡ 16.
pub fn action(theme: &'static str, name: &str) -> SharedString {
    lookup(theme, name, 16).unwrap_or_default()
}
