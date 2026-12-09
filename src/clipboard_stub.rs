//! Clipboard trên macOS/Windows: không có X11, ứng dụng dùng clipboard của gpui
//! (văn bản/đường dẫn) cùng trạng thái cắt/sao chép nội bộ.

use std::path::PathBuf;

pub struct Content {
    pub text: String,
    pub files: Option<(Vec<PathBuf>, bool)>,
}

pub fn available() -> bool {
    false
}

pub fn write(_content: Content) -> bool {
    false
}

pub fn read_files() -> Option<(Vec<PathBuf>, bool)> {
    None
}
