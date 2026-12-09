//! Panel "Địa điểm": thư mục người dùng (XDG), Thùng rác, và các ổ đĩa đã mount.

use std::collections::HashMap;
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

pub fn trash_files_dir() -> PathBuf {
    data_home().join("Trash/files")
}

pub fn data_home() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".local/share"))
}

pub fn config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"))
}

/// Đọc ~/.config/user-dirs.dirs → map "DESKTOP" → đường dẫn.
fn user_dirs() -> &'static HashMap<String, PathBuf> {
    static D: OnceLock<HashMap<String, PathBuf>> = OnceLock::new();
    D.get_or_init(|| {
        let home = home_dir();
        let mut m = HashMap::new();
        let defaults = [
            ("DESKTOP", "Desktop"),
            ("DOCUMENTS", "Documents"),
            ("DOWNLOAD", "Downloads"),
            ("MUSIC", "Music"),
            ("PICTURES", "Pictures"),
            ("VIDEOS", "Videos"),
            ("TEMPLATES", "Templates"),
            ("PUBLICSHARE", "Public"),
        ];
        for (k, v) in defaults {
            m.insert(k.to_string(), home.join(v));
        }
        if let Ok(s) = std::fs::read_to_string(config_home().join("user-dirs.dirs")) {
            for line in s.lines() {
                let line = line.trim();
                let Some(rest) = line.strip_prefix("XDG_") else { continue };
                let Some((key, val)) = rest.split_once('=') else { continue };
                let key = key.trim_end_matches("_DIR");
                let val = val.trim().trim_matches('"');
                let path = if let Some(r) = val.strip_prefix("$HOME") {
                    home.join(r.trim_start_matches('/'))
                } else {
                    PathBuf::from(val)
                };
                m.insert(key.to_string(), path);
            }
        }
        m
    })
}

pub fn user_dir(key: &str) -> Option<PathBuf> {
    user_dirs().get(key).cloned()
}

/// Tên icon cho thư mục đặc biệt.
pub fn special_folder_icon(path: &Path) -> Option<&'static str> {
    if path == home_dir() {
        return Some("user-home");
    }
    if path == Path::new("/") {
        return Some("folder-root");
    }
    if path == trash_files_dir() {
        return Some("user-trash");
    }
    let d = user_dirs();
    let table = [
        ("DESKTOP", "user-desktop"),
        ("DOCUMENTS", "folder-documents"),
        ("DOWNLOAD", "folder-download"),
        ("MUSIC", "folder-music"),
        ("PICTURES", "folder-pictures"),
        ("VIDEOS", "folder-videos"),
        ("TEMPLATES", "folder-templates"),
        ("PUBLICSHARE", "folder-public"),
    ];
    for (k, icon) in table {
        if d.get(k).is_some_and(|p| p == path) {
            return Some(icon);
        }
    }
    None
}

#[derive(Clone, PartialEq, Eq, Copy, Debug)]
pub enum PlaceSection {
    Places,
    Remote,
    Devices,
}

#[derive(Clone, Debug)]
pub struct Place {
    pub label: String,
    pub path: PathBuf,
    pub icon: &'static str,
    pub section: PlaceSection,
    /// Ổ có thể tháo (hiện nút eject).
    pub removable: bool,
    pub device: Option<String>,
    /// (tổng, trống) tính bằng byte — chỉ với thiết bị.
    pub usage: Option<(u64, u64)>,
}

pub fn standard_places() -> Vec<Place> {
    let home = home_dir();
    let mut v = vec![Place {
        label: "Thư mục nhà".into(),
        path: home.clone(),
        icon: "user-home",
        section: PlaceSection::Places,
        removable: false,
        device: None,
        usage: None,
    }];
    let items = [
        ("DESKTOP", "Màn hình nền", "user-desktop"),
        ("DOCUMENTS", "Tài liệu", "folder-documents"),
        ("DOWNLOAD", "Tải về", "folder-download"),
        ("MUSIC", "Nhạc", "folder-music"),
        ("PICTURES", "Ảnh", "folder-pictures"),
        ("VIDEOS", "Video", "folder-videos"),
    ];
    for (k, label, icon) in items {
        if let Some(p) = user_dir(k) {
            if p.is_dir() && p != home {
                v.push(Place {
                    label: label.into(),
                    path: p,
                    icon,
                    section: PlaceSection::Places,
                    removable: false,
                    device: None,
                    usage: None,
                });
            }
        }
    }
    v.push(Place {
        label: "Thùng rác".into(),
        path: trash_files_dir(),
        icon: "user-trash",
        section: PlaceSection::Places,
        removable: false,
        device: None,
        usage: None,
    });
    v.push(Place {
        label: "Mạng".into(),
        path: PathBuf::from("/run/user")
            .join(unsafe { libc::getuid() }.to_string())
            .join("gvfs"),
        icon: "network-workgroup",
        section: PlaceSection::Remote,
        removable: false,
        device: None,
        usage: None,
    });
    v
}

fn unescape_mount(s: &str) -> String {
    // /proc/mounts mã hoá khoảng trắng dạng \040.
    let mut out = String::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 4 <= b.len() && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
            if let Ok(n) = u8::from_str_radix(&s[i + 1..i + 4], 8) {
                out.push(n as char);
                i += 4;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Liệt kê các phân vùng thực đã mount (bỏ qua snap/loop, hệ thống ảo).
pub fn mounted_devices() -> Vec<Place> {
    let mut v = Vec::new();
    let Ok(s) = std::fs::read_to_string("/proc/mounts") else {
        return v;
    };
    let mut seen = std::collections::HashSet::new();
    for line in s.lines() {
        let mut it = line.split_whitespace();
        let (Some(dev), Some(mnt), Some(fs)) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        let mnt = unescape_mount(mnt);
        let is_dev = dev.starts_with("/dev/") && !dev.starts_with("/dev/loop");
        let net = matches!(fs, "nfs" | "nfs4" | "cifs" | "smb3" | "sshfs" | "fuse.sshfs");
        if !(is_dev || net) {
            continue;
        }
        if matches!(fs, "squashfs" | "tmpfs" | "devtmpfs" | "overlay") {
            continue;
        }
        if mnt.starts_with("/boot") || mnt.starts_with("/snap") || mnt.starts_with("/var/") || mnt == "/recovery" || mnt.starts_with("/efi") {
            continue;
        }
        if !seen.insert(dev.to_string()) {
            continue;
        }
        let removable = mnt.starts_with("/media/") || mnt.starts_with("/run/media/") || mnt.starts_with("/mnt/");
        let label = if mnt == "/" {
            match fs_stats(Path::new("/")) {
                Some((total, _)) => format!("{} Hệ thống", crate::fsmodel::format_size(total)),
                None => "Hệ thống".into(),
            }
        } else {
            Path::new(&mnt)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| mnt.clone())
        };
        v.push(Place {
            label,
            path: PathBuf::from(&mnt),
            icon: if net {
                "network-server"
            } else if removable {
                "drive-removable-media"
            } else {
                "drive-harddisk"
            },
            section: PlaceSection::Devices,
            removable,
            device: Some(dev.to_string()),
            // Không statvfs ổ mạng (có thể treo khi mất kết nối).
            usage: if net { None } else { fs_stats(Path::new(&mnt)) },
        });
    }
    v
}

/// (tổng dung lượng, dung lượng trống) của filesystem chứa `path`.
pub fn fs_stats(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let r = unsafe { libc::statvfs(c.as_ptr(), &mut st) };
    if r != 0 {
        return None;
    }
    let bs = st.f_frsize as u64;
    Some((st.f_blocks as u64 * bs, st.f_bavail as u64 * bs))
}
