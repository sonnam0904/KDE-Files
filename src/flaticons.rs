//! Bộ icon flat hiện đại của KDE Files, thay icon theme hệ thống ở những chỗ giao diện tự vẽ:
//!
//! - **Glyph** (thanh công cụ, menu, panel Địa điểm): icon nét Lucide, một màu theo theme sáng/tối.
//! - **File / thư mục**: hình phẳng, mỗi nhóm loại file một màu, có glyph trắng ở giữa.
//!
//! SVG được dựng từ mẫu rồi ghi một lần vào thư mục cache (gpui nạp icon theo đường dẫn file).
//! Icon ứng dụng (Mở bằng…, Chia sẻ) và emblem Git vẫn lấy từ icon theme hệ thống.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use gpui::SharedString;

use crate::glyphs::GLYPHS;
use crate::mime::MimeType;

/// Tăng khi đổi mẫu SVG để không dùng lại file cache cũ.
const VERSION: u32 = 3;

fn cache_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::sys::fallback_home().join(".cache"));
    base.join(format!("kde-files/icons-v{VERSION}"))
}

/// Hệ số scale của màn hình (bit f32). gpui dựng SVG trong `img` ở gấp 2 cỡ khai báo trong file
/// rồi thu về cỡ hiển thị trên GPU; thu nhỏ nhiều lần làm nét mảnh bị răng cưa. Vì vậy cỡ khai
/// báo = cỡ hiển thị × scale / 2 → ảnh dựng ra khớp đúng từng pixel màn hình.
static SCALE: AtomicU32 = AtomicU32::new(0x3f80_0000); // 1.0

pub fn set_scale(scale: f32) {
    if scale.is_finite() && scale > 0. {
        SCALE.store(scale.to_bits(), Ordering::Relaxed);
    }
}

/// Cỡ khai báo trong SVG cho icon hiển thị `display` px logic.
fn decl(display: u32) -> f32 {
    display.max(8) as f32 * f32::from_bits(SCALE.load(Ordering::Relaxed)) / 2.0 // gpui::SMOOTH_SVG_SCALE_FACTOR (private)
}

/// Hậu tố khoá cache theo cỡ dựng thực tế.
fn dim_key(display: u32) -> String {
    format!("{}", (decl(display) * 100.).round() as u32)
}

static CACHE: OnceLock<Mutex<HashMap<String, Option<SharedString>>>> = OnceLock::new();

/// Đường dẫn file SVG cho `key`, dựng bằng `make` nếu chưa có trên đĩa.
fn cached(key: String, make: impl FnOnce() -> Option<String>) -> Option<SharedString> {
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(v) = cache.lock().unwrap().get(&key) {
        return v.clone();
    }
    let path = cache_dir().join(format!("{key}.svg"));
    let result = if path.exists() {
        Some(SharedString::from(path.to_string_lossy().to_string()))
    } else {
        make().and_then(|svg| {
            std::fs::create_dir_all(path.parent()?).ok()?;
            // Ghi file tạm rồi đổi tên: tiến trình khác không đọc phải file ghi dở.
            let tmp = path.with_extension(format!("tmp{}", std::process::id()));
            std::fs::write(&tmp, svg).ok()?;
            std::fs::rename(&tmp, &path).ok()?;
            Some(SharedString::from(path.to_string_lossy().to_string()))
        })
    };
    cache.lock().unwrap().insert(key, result.clone());
    result
}

fn glyph_body(name: &str) -> Option<&'static str> {
    match name {
        // Glyph tự vẽ (không có trong Lucide).
        "kf-lines" => Some(r#"<path d="M5.5 7h13" /><path d="M5.5 12h13" /><path d="M5.5 17h8" />"#),
        "kf-zip" => Some(
            r#"<path d="M12 2v2" /><path d="M12 6v2" /><path d="M12 10v2" /><rect x="9.5" y="14" width="5" height="6" rx="1.2" />"#,
        ),
        "kf-eject" => Some(r#"<path d="M5 15h14L12 6z" /><path d="M5 19h14" />"#),
        "kf-play" => Some(r#"<path d="M8 5.5v13a.6.6 0 0 0 .9.5l10.4-6.5a.6.6 0 0 0 0-1L8.9 5a.6.6 0 0 0-.9.5z" fill="currentColor" />"#),
        _ => GLYPHS.iter().find(|(n, _)| *n == name).map(|(_, b)| *b),
    }
}

/// Tên icon freedesktop/Breeze mà giao diện dùng → glyph Lucide.
fn glyph_for(name: &str) -> Option<&'static str> {
    Some(match name {
        "go-previous" | "back" => "chevron-left",
        "go-next" | "fwd" => "chevron-right",
        "go-jump" => "corner-up-right",
        "view-list-icons" => "layout-grid",
        "view-list-details" => "layout-list",
        "view-list-tree" => "list",
        "view-right-close" => "panel-right-close",
        "dialog-error" => "circle-alert",
        "dialog-information" => "info",
        "mail-message-new" => "mail",
        "kdeconnect" => "smartphone",
        "preferences-system-bluetooth" => "bluetooth",
        "view-split-left-right" => "columns-2",
        "view-sort" => "arrow-up-down",
        "view-sort-ascending" => "arrow-up-narrow-wide",
        "view-sort-descending" => "arrow-down-wide-narrow",
        "view-preview" => "image",
        "view-hidden" => "eye",
        "view-filter" => "filter",
        "edit-find" | "search" => "search",
        "menu" | "application-menu" => "menu",
        "tab-new" | "list-add" => "plus",
        "list-remove" => "minus",
        "window-close" | "search-close" | "filter-close" | "msg-close" | "job-cancel" => "x",
        "process-stop" => "circle-stop",
        "zoom-in" => "zoom-in",
        "zoom-out" => "zoom-out",
        "edit-undo" => "undo-2",
        "edit-redo" => "redo-2",
        "disk-usage" => "chart-no-axes-column",
        "edit-copy" => "copy",
        "edit-cut" | "cut" => "scissors",
        "edit-paste" => "clipboard-paste",
        "edit-copy-path" => "clipboard-copy",
        "edit-delete" | "user-trash" | "user-trash-full" => "trash-2",
        "edit-delete-remove" => "trash-2",
        "edit-rename" => "pencil",
        "edit-link" | "emblem-symbolic-link-action" => "link",
        "edit-duplicate" => "copy-plus",
        "edit-select-all" => "check-check",
        "edit-select-invert" => "arrow-left-right",
        "document-new" | "text-plain" | "text-x-generic" => "file-plus",
        "document-open" => "folder-open",
        "document-multiple" => "files",
        "document-properties" | "documentinfo" | "help-about" => "info",
        "document-share" => "share-2",
        "folder-new" => "folder-plus",
        "folder" | "inode-directory" => "folder",
        "archive-insert" => "archive",
        "archive-extract" => "package-open",
        "utilities-terminal" => "terminal",
        "system-run" => "play",
        "tag" | "tag-symbolic" | "tag-add" => "tag",
        "tag-new" => "tags",
        "tag-delete" => "x",
        "bookmark" => "bookmark",
        "bookmark-new" => "bookmark-plus",
        "starred" => "star",
        "dialog-warning-symbolic" => "triangle-alert",
        "vcs-branch" => "git-branch",
        "vcs-commit" => "git-commit-horizontal",
        "vcs-diff" => "git-compare",
        "vcs-status" => "list-checks",
        "vcs-push" => "arrow-up-from-line",
        "vcs-pull" => "arrow-down-to-line",
        "color-management" => "palette",
        "compass" => "compass",
        "application-exit" => "log-out",
        "media-eject" => "kf-eject",
        "download" => "download",
        "unknown" => "file",
        // Địa điểm / ổ đĩa (panel bên trái).
        "user-home" => "house",
        "user-desktop" | "desktop" => "monitor",
        "folder-documents" => "file-text",
        "folder-download" => "download",
        "folder-music" => "music",
        "folder-pictures" => "image",
        "folder-videos" => "video",
        "folder-templates" => "layout-template",
        "folder-public" => "users",
        "folder-root" | "drive-harddisk" => "hard-drive",
        "drive-removable-media" | "media-removable" => "usb",
        "network-server" => "server",
        "network-workgroup" => "network",
        "folder-cloud" => "cloud",
        "upload" => "upload",
        _ => return None,
    })
}

/// Màu glyph: xám đậm trên nền sáng, xám nhạt trên nền tối.
fn glyph_color(dark: bool) -> &'static str {
    if dark { "#c9cfd8" } else { "#4a5565" }
}

/// Icon nét một màu cho tên icon `name` (nếu có trong bộ). `dark` = theme tối.
pub fn glyph(name: &str, dark: bool) -> Option<SharedString> {
    let lucide = glyph_for(name)?;
    let body = glyph_body(lucide)?;
    let color = glyph_color(dark);
    let d = decl(16);
    cached(format!("g-{lucide}-{}-{}", if dark { "d" } else { "l" }, dim_key(16)), || {
        Some(format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{d}" height="{d}" viewBox="0 0 24 24" fill="none" stroke="{color}" color="{color}" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">{body}</svg>"#
        ))
    })
}

// ───────────────────────── File & thư mục ─────────────────────────

/// Đặt glyph Lucide (24×24) màu trắng vào tâm (cx, cy) với cạnh `size` trong khung 64×64.
fn place_glyph(lucide: &str, cx: f32, cy: f32, size: f32, stroke64: f32) -> String {
    let Some(body) = glyph_body(lucide) else { return String::new() };
    let k = size / 24.;
    format!(
        r##"<g transform="translate({:.2} {:.2}) scale({k:.4})" fill="none" stroke="#ffffff" color="#ffffff" stroke-width="{:.2}" stroke-linecap="round" stroke-linejoin="round">{body}</g>"##,
        cx - size / 2.,
        cy - size / 2.,
        stroke64 / k,
    )
}

const FOLDER_BACK: &str = "#3b82f6";
const FOLDER_FRONT: &str = "#60a5fa";

/// Glyph trên thư mục đặc biệt (Tải về, Ảnh…).
fn folder_glyph(special: &str) -> Option<&'static str> {
    Some(match special {
        "user-home" => "house",
        "user-desktop" => "monitor",
        "folder-documents" => "file-text",
        "folder-download" => "download",
        "folder-music" => "music",
        "folder-pictures" => "image",
        "folder-videos" => "video",
        "folder-templates" => "layout-template",
        "folder-public" => "users",
        "user-trash" => "trash-2",
        "folder-root" => "hard-drive",
        _ => return None,
    })
}

/// Icon thư mục phẳng; `special` = tên icon thư mục đặc biệt (glyph chỉ vẽ khi icon ≥ 32 px).
pub fn folder(special: Option<&str>, size: u32) -> SharedString {
    let glyph = special.and_then(folder_glyph).filter(|_| size >= 32);
    let key = format!("folder-{}-{}", glyph.unwrap_or("plain"), dim_key(size));
    let d = decl(size);
    cached(key, || {
        let g = glyph.map(|g| place_glyph(g, 32., 37.5, 19., 3.0)).unwrap_or_default();
        Some(format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{d}" height="{d}" viewBox="0 0 64 64"><path d="M6 14.5A4.5 4.5 0 0 1 10.5 10h13.4a4.5 4.5 0 0 1 3.2 1.3L31 15h22.5a4.5 4.5 0 0 1 4.5 4.5V26H6z" fill="{FOLDER_BACK}"/><rect x="6" y="19" width="52" height="37" rx="5" fill="{FOLDER_FRONT}"/><rect x="6" y="19" width="52" height="1.6" rx=".8" fill="#ffffff" opacity=".35"/>{g}</svg>"##
        ))
    })
    .unwrap_or_default()
}

/// Nhóm loại file: (khoá, màu trang, glyph).
struct Kind {
    key: &'static str,
    color: &'static str,
    glyph: Option<&'static str>,
}

const fn kind(key: &'static str, color: &'static str, glyph: Option<&'static str>) -> Kind {
    Kind { key, color, glyph }
}

const IMAGE: Kind = kind("image", "#14b8a6", Some("image"));
const VIDEO: Kind = kind("video", "#6366f1", Some("kf-play"));
const AUDIO: Kind = kind("audio", "#ec4899", Some("music"));
const PDF: Kind = kind("pdf", "#ef4444", Some("kf-lines"));
const ARCHIVE: Kind = kind("archive", "#f59e0b", Some("kf-zip"));
const PACKAGE: Kind = kind("package", "#8b5cf6", Some("package"));
const EXEC: Kind = kind("exec", "#475569", Some("cog"));
const SHEET: Kind = kind("sheet", "#16a34a", Some("sheet"));
const SLIDES: Kind = kind("slides", "#f97316", Some("presentation"));
const DOC: Kind = kind("doc", "#2563eb", Some("kf-lines"));
const FONT: Kind = kind("font", "#9333ea", Some("type"));
const DISK: Kind = kind("disk", "#64748b", Some("disc"));
const EBOOK: Kind = kind("ebook", "#c026d3", Some("book"));
const DB: Kind = kind("db", "#0284c7", Some("database"));
const KEY: Kind = kind("key", "#ca8a04", Some("key-round"));
const CODE: Kind = kind("code", "#0d9488", Some("code"));
const TEXT: Kind = kind("text", "#8a97aa", Some("kf-lines"));
const GENERIC: Kind = kind("generic", "#a3afbf", None);

fn has(n: &str, parts: &[&str]) -> bool {
    parts.iter().any(|p| n.contains(p))
}

fn classify(m: &MimeType) -> &'static Kind {
    let n = m.name;
    let g = m.generic_icon.unwrap_or("");
    let p = m.parent.unwrap_or("");
    if n.starts_with("image/") && !has(n, &["iso", "disk"]) {
        return &IMAGE;
    }
    if n.starts_with("video/") {
        return &VIDEO;
    }
    if n.starts_with("audio/") {
        return &AUDIO;
    }
    if n == "application/pdf" || n == "application/postscript" {
        return &PDF;
    }
    if has(n, &["debian", "rpm", "flatpak", "snap-package", "appimage", "x-msi", "java-archive"]) {
        return &PACKAGE;
    }
    if has(n, &[".iso", "-iso", "iso9660", "cd-image", "disk-image", "raw-disk", "x-apple-diskimage", "vmdk", "qemu"]) {
        return &DISK;
    }
    if crate::archive::is_archive(n)
        || has(n, &["compressed", "x-xz", "x-bzip", "zstd", "x-lzma", "x-lzip", "x-cpio", "x-ar", "x-rar", "x-7z", "x-arj", "x-cab"])
        || g == "package-x-generic"
    {
        return &ARCHIVE;
    }
    if has(n, &["x-executable", "x-sharedlib", "x-pie-executable", "x-ms-dos-executable", "x-msdownload", "x-ms-shortcut", "x-object", "x-desktop"])
        || g == "application-x-executable"
    {
        return &EXEC;
    }
    if g == "x-office-spreadsheet" || has(n, &["spreadsheet", "excel", "text/csv", "tab-separated"]) {
        return &SHEET;
    }
    if g == "x-office-presentation" || has(n, &["presentation", "powerpoint"]) {
        return &SLIDES;
    }
    if has(n, &["epub", "mobipocket", "x-fictionbook", "djvu"]) {
        return &EBOOK;
    }
    if n == "text/plain" || has(n, &["markdown", "x-readme", "x-log", "text/x-changelog", "x-authors", "x-copying", "x-install"]) {
        return &TEXT;
    }
    if g == "x-office-document" || has(n, &["wordprocessing", "msword", "opendocument.text", "rtf", "abiword"]) {
        return &DOC;
    }
    if n.starts_with("font/") || g == "font-x-generic" || has(n, &["font-"]) {
        return &FONT;
    }
    if has(n, &["sqlite", "x-sql", "database"]) {
        return &DB;
    }
    if has(n, &["x-x509", "pkcs", "pgp-keys", "pem-file", "x-ssh-key", "pgp-encrypted"]) {
        return &KEY;
    }
    if g == "text-x-script"
        || has(n, &["json", "javascript", "typescript", "xml", "yaml", "toml", "x-php", "x-perl", "x-python", "x-ruby", "x-shellscript", "x-sh", "html", "css", "x-diff", "x-patch", "x-makefile", "x-cmake"])
        || n.starts_with("text/")
    {
        return &CODE;
    }
    if n.starts_with("text/") || p.starts_with("text/") || g == "text-x-generic" {
        return &TEXT;
    }
    &GENERIC
}

/// Icon file phẳng theo loại MIME.
pub fn file(m: &MimeType, size: u32) -> SharedString {
    let k = classify(m);
    let small = size < 32;
    let key = format!("file-{}-{}-{}", k.key, if small { "s" } else { "l" }, dim_key(size));
    let d = decl(size);
    cached(key, || {
        let g = k
            .glyph
            .map(|g| if small { place_glyph(g, 32., 40., 30., 5.0) } else { place_glyph(g, 32., 39.5, 25., 3.4) })
            .unwrap_or_default();
        Some(format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{d}" height="{d}" viewBox="0 0 64 64"><path d="M16.5 5H38l15 15v34.5a4.5 4.5 0 0 1-4.5 4.5h-32a4.5 4.5 0 0 1-4.5-4.5v-45A4.5 4.5 0 0 1 16.5 5z" fill="{c}"/><path d="M38 5v10.5a4.5 4.5 0 0 0 4.5 4.5H53z" fill="#ffffff" opacity=".4"/>{g}</svg>"##,
            c = k.color,
        ))
    })
    .unwrap_or_default()
}

/// Icon lớn cho tên icon khi không có file/thư mục cụ thể (hộp thoại, panel Thông tin).
pub fn large(name: &str, size: u32) -> Option<SharedString> {
    match name {
        "folder" | "inode-directory" | "system-file-manager" => Some(folder(None, size)),
        "document-multiple" => cached(format!("files-multi-{}", dim_key(size)), || {
            let d = decl(size);
            Some(format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="{d}" height="{d}" viewBox="0 0 64 64"><path d="M22 3h17l12 12v28a4 4 0 0 1-4 4H22a4 4 0 0 1-4-4V7a4 4 0 0 1 4-4z" fill="{b}" opacity=".55"/><path d="M14.5 12H33l13 13v30a4 4 0 0 1-4 4H14.5a4 4 0 0 1-4-4V16a4 4 0 0 1 4-4z" fill="{b}"/><path d="M33 12v9a4 4 0 0 0 4 4h9z" fill="#ffffff" opacity=".4"/></svg>"##,
                b = FOLDER_BACK
            ))
        }),
        n if n.starts_with("folder-") || n.starts_with("user-") => Some(folder(Some(n), size)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_mapped_glyph_exists() {
        let names = [
            "view-list-details", "view-list-tree", "view-right-close", "dialog-error", "dialog-information",
            "mail-message-new", "kdeconnect", "preferences-system-bluetooth", "go-previous", "go-next", "go-jump", "view-list-icons", "view-split-left-right", "view-sort",
            "view-sort-ascending", "view-sort-descending", "view-preview", "view-hidden", "view-filter", "edit-find",
            "menu", "tab-new", "list-remove", "window-close", "process-stop", "zoom-in", "zoom-out", "edit-undo", "edit-redo", "disk-usage",
            "edit-copy", "edit-cut", "edit-paste", "edit-copy-path", "edit-delete", "edit-rename", "edit-link",
            "edit-duplicate", "edit-select-all", "edit-select-invert", "document-new", "document-open",
            "document-multiple", "document-properties", "document-share", "folder-new", "archive-insert",
            "archive-extract", "utilities-terminal", "system-run", "tag", "tag-new", "tag-delete", "bookmark",
            "bookmark-new", "starred", "vcs-branch", "vcs-commit", "vcs-diff", "vcs-status", "vcs-push", "vcs-pull",
            "color-management", "compass", "application-exit", "media-eject", "download", "unknown", "user-home",
            "user-desktop", "folder-documents", "folder-download", "folder-music", "folder-pictures", "folder-videos",
            "folder-templates", "folder-public", "folder-root", "drive-harddisk", "drive-removable-media",
            "network-server", "network-workgroup", "user-trash", "folder-cloud", "upload",
        ];
        for n in names {
            let l = glyph_for(n).unwrap_or_else(|| panic!("chưa ánh xạ {n}"));
            assert!(glyph_body(l).is_some(), "thiếu glyph {l} cho {n}");
        }
        for s in ["user-home", "folder-download", "user-trash", "folder-root", "folder-public"] {
            assert!(glyph_body(folder_glyph(s).unwrap()).is_some());
        }
        for k in [&IMAGE, &VIDEO, &AUDIO, &PDF, &ARCHIVE, &PACKAGE, &EXEC, &SHEET, &SLIDES, &DOC, &FONT, &DISK, &EBOOK, &DB, &KEY, &CODE, &TEXT] {
            assert!(glyph_body(k.glyph.unwrap()).is_some(), "thiếu glyph cho {}", k.key);
        }
    }
}
