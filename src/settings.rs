//! Cấu hình lưu tại ~/.config/kde-files/settings.conf (định dạng key=value).

use std::path::PathBuf;

use gpui::Global;

use crate::fsmodel::SortKey;
use crate::theme::ThemeMode;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ViewMode {
    Icons,
    Compact,
    Details,
}

impl ViewMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ViewMode::Icons => "icons",
            ViewMode::Compact => "compact",
            ViewMode::Details => "details",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "compact" => ViewMode::Compact,
            "details" => ViewMode::Details,
            _ => ViewMode::Icons,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            ViewMode::Icons => "Biểu tượng",
            ViewMode::Compact => "Thu gọn",
            ViewMode::Details => "Chi tiết",
        }
    }
    pub fn icon(self) -> &'static str {
        match self {
            ViewMode::Icons => "view-list-icons",
            ViewMode::Compact => "view-list-details",
            ViewMode::Details => "view-list-tree",
        }
    }
}

/// Các mức zoom giống Dolphin: 16, 22, 32, 48, 64, rồi +16 mỗi mức tới 256.
pub const ZOOM_MAX: u8 = 16;
pub fn icon_size_for_zoom(level: u8) -> f32 {
    match level {
        0 => 16.,
        1 => 22.,
        2 => 32.,
        3 => 48.,
        4 => 64.,
        l => 64. + ((l.min(ZOOM_MAX) as f32 - 4.) * 16.),
    }
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub view_mode: ViewMode,
    pub zoom_icons: u8,
    pub zoom_compact: u8,
    pub zoom_details: u8,
    pub show_hidden: bool,
    pub show_preview: bool,
    pub sort_key: SortKey,
    pub sort_desc: bool,
    pub folders_first: bool,
    pub show_places: bool,
    pub show_info: bool,
    pub theme: ThemeMode,
    pub window_w: f32,
    pub window_h: f32,
    pub places_width: f32,
    pub info_width: f32,
    /// Mục người dùng thêm vào Địa điểm.
    pub bookmarks: Vec<(String, PathBuf)>,
    /// Đóng cửa sổ cuối thì ẩn và giữ process chạy nền để lần mở sau nhanh hơn (Linux X11).
    pub keep_running: bool,
    /// Tự hỏi GitHub xem có bản mới không (mỗi ngày một lần, lúc mở ứng dụng).
    pub check_updates: bool,
    /// Lần tự kiểm tra gần nhất (giây Unix).
    pub last_update_check: i64,
}

impl Global for Settings {}

impl Default for Settings {
    fn default() -> Self {
        Self {
            view_mode: ViewMode::Icons,
            zoom_icons: 4,
            zoom_compact: 1,
            zoom_details: 1,
            show_hidden: false,
            show_preview: true,
            sort_key: SortKey::Name,
            sort_desc: false,
            folders_first: true,
            show_places: true,
            show_info: false,
            theme: ThemeMode::Light,
            window_w: 1100.,
            window_h: 680.,
            places_width: 190.,
            info_width: 260.,
            bookmarks: Vec::new(),
            keep_running: false,
            check_updates: true,
            last_update_check: 0,
        }
    }
}

fn path() -> PathBuf {
    crate::places::config_home().join("kde-files/settings.conf")
}

impl Settings {
    pub fn zoom(&self, mode: ViewMode) -> u8 {
        match mode {
            ViewMode::Icons => self.zoom_icons,
            ViewMode::Compact => self.zoom_compact,
            ViewMode::Details => self.zoom_details,
        }
    }

    pub fn load() -> Self {
        let mut s = Self::default();
        let Ok(text) = std::fs::read_to_string(path()) else {
            return s;
        };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let b = v == "true";
            match k {
                "view_mode" => s.view_mode = ViewMode::parse(v),
                "zoom_icons" => s.zoom_icons = v.parse().unwrap_or(s.zoom_icons).min(ZOOM_MAX),
                "zoom_compact" => s.zoom_compact = v.parse().unwrap_or(s.zoom_compact).min(ZOOM_MAX),
                "zoom_details" => s.zoom_details = v.parse().unwrap_or(s.zoom_details).min(ZOOM_MAX),
                "show_hidden" => s.show_hidden = b,
                "show_preview" => s.show_preview = b,
                "sort_key" => s.sort_key = SortKey::parse(v),
                "sort_desc" => s.sort_desc = b,
                "folders_first" => s.folders_first = b,
                "show_places" => s.show_places = b,
                "show_info" => s.show_info = b,
                "theme" => s.theme = if v == "dark" { ThemeMode::Dark } else { ThemeMode::Light },
                "window_w" => s.window_w = v.parse().unwrap_or(s.window_w),
                "window_h" => s.window_h = v.parse().unwrap_or(s.window_h),
                "places_width" => s.places_width = v.parse().unwrap_or(s.places_width),
                "info_width" => s.info_width = v.parse().unwrap_or(s.info_width),
                "keep_running" => s.keep_running = b,
                "check_updates" => s.check_updates = b,
                "last_update_check" => s.last_update_check = v.parse().unwrap_or(0),
                "bookmark" => {
                    if let Some((label, p)) = v.split_once('\t') {
                        s.bookmarks.push((label.to_string(), PathBuf::from(p)));
                    }
                }
                _ => {}
            }
        }
        s
    }

    pub fn save(&self) {
        let mut out = String::new();
        let mut kv = |k: &str, v: String| {
            out.push_str(k);
            out.push('=');
            out.push_str(&v);
            out.push('\n');
        };
        kv("view_mode", self.view_mode.as_str().into());
        kv("zoom_icons", self.zoom_icons.to_string());
        kv("zoom_compact", self.zoom_compact.to_string());
        kv("zoom_details", self.zoom_details.to_string());
        kv("show_hidden", self.show_hidden.to_string());
        kv("show_preview", self.show_preview.to_string());
        kv("sort_key", self.sort_key.as_str().into());
        kv("sort_desc", self.sort_desc.to_string());
        kv("folders_first", self.folders_first.to_string());
        kv("show_places", self.show_places.to_string());
        kv("show_info", self.show_info.to_string());
        kv("theme", if self.theme == ThemeMode::Dark { "dark" } else { "light" }.into());
        kv("window_w", self.window_w.to_string());
        kv("window_h", self.window_h.to_string());
        kv("places_width", self.places_width.to_string());
        kv("info_width", self.info_width.to_string());
        kv("keep_running", self.keep_running.to_string());
        kv("check_updates", self.check_updates.to_string());
        kv("last_update_check", self.last_update_check.to_string());
        for (label, p) in &self.bookmarks {
            kv("bookmark", format!("{label}\t{}", p.display()));
        }
        let p = path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, out);
    }
}
