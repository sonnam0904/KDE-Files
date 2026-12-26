//! Panel "Địa điểm": thư mục người dùng (XDG), Thùng rác, và các ổ đĩa đã mount.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub fn home_dir() -> PathBuf {
    crate::sys::fallback_home()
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
    /// Phân vùng chưa gắn: `path` là file thiết bị, bấm vào để gắn.
    pub unmounted: bool,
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
        unmounted: false,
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
        unmounted: false,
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
        unmounted: false,
    });
    v.push(Place {
        label: "Mạng".into(),
        path: PathBuf::from("/run/user")
            .join(crate::sys::current_uid().to_string())
            .join("gvfs"),
        icon: "network-workgroup",
        section: PlaceSection::Remote,
        removable: false,
        device: None,
        usage: None,
        unmounted: false,
    });
    v.push(Place {
        label: crate::tg::LABEL.into(),
        path: crate::tg::root(),
        icon: "folder-cloud",
        section: PlaceSection::Remote,
        removable: false,
        device: None,
        usage: None,
        unmounted: false,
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
            unmounted: false,
        });
    }
    v
}

/// Đọc một dòng `KHOÁ="giá trị" …` của `lsblk -P`.
fn lsblk_fields(line: &str) -> std::collections::HashMap<&str, String> {
    let mut m = std::collections::HashMap::new();
    let mut rest = line;
    while let Some(eq) = rest.find("=\"") {
        let key = rest[..eq].trim();
        let after = &rest[eq + 2..];
        let Some(end) = after.find('"') else { break };
        // lsblk mã hoá ký tự đặc biệt dạng \x20.
        let raw = &after[..end];
        // Gom theo byte: với LC_ALL=C mỗi byte UTF-8 của chữ có dấu là một \xNN riêng.
        let rb = raw.as_bytes();
        let mut bytes = Vec::with_capacity(rb.len());
        let mut i = 0;
        while i < rb.len() {
            if rb[i] == b'\\' && i + 3 < rb.len() && rb[i + 1] == b'x' {
                let hex = std::str::from_utf8(&rb[i + 2..i + 4]).ok().and_then(|h| u8::from_str_radix(h, 16).ok());
                if let Some(b) = hex {
                    bytes.push(b);
                    i += 4;
                    continue;
                }
            }
            bytes.push(rb[i]);
            i += 1;
        }
        m.insert(key, String::from_utf8_lossy(&bytes).into_owned());
        rest = &after[end + 1..];
    }
    m
}

/// Phân vùng có hệ thống file nhưng chưa gắn, lấy từ đầu ra của `lsblk -P -b`.
pub fn parse_unmounted(lsblk: &str) -> Vec<Place> {
    // Phân vùng hệ thống không dành cho người dùng: EFI, BIOS boot, Microsoft reserved, Windows recovery.
    const HIDDEN_PARTTYPES: [&str; 4] = [
        "c12a7328-f81f-11d2-ba4b-00a0c93ec93b",
        "21686148-6449-6e6f-744e-656564454649",
        "e3c9e316-0b5c-4db8-817d-f92df00215ae",
        "de94bba4-06d1-4d40-a16a-bfd50179d6ac",
    ];
    let mut v = Vec::new();
    for line in lsblk.lines() {
        let f = lsblk_fields(line);
        let get = |k: &str| f.get(k).map(String::as_str).unwrap_or("");
        let (dev, fs) = (get("PATH"), get("FSTYPE"));
        if dev.is_empty() || fs.is_empty() || !get("MOUNTPOINT").is_empty() {
            continue;
        }
        if matches!(fs, "swap" | "crypto_LUKS" | "LVM2_member" | "linux_raid_member" | "zfs_member" | "squashfs") {
            continue;
        }
        if !matches!(get("TYPE"), "part" | "disk" | "lvm" | "crypt") || HIDDEN_PARTTYPES.contains(&get("PARTTYPE").to_lowercase().as_str()) {
            continue;
        }
        if get("PARTLABEL").eq_ignore_ascii_case("recovery") {
            continue;
        }
        let size = get("SIZE").parse::<u64>().unwrap_or(0);
        let label = match get("LABEL") {
            "" => format!("Ổ {}", crate::fsmodel::format_size(size)),
            l => l.to_string(),
        };
        let removable = get("RM") == "1" || get("HOTPLUG") == "1";
        v.push(Place {
            label,
            path: PathBuf::from(dev),
            icon: if removable { "drive-removable-media" } else { "drive-harddisk" },
            section: PlaceSection::Devices,
            removable: false,
            device: Some(dev.to_string()),
            usage: None,
            unmounted: true,
        });
    }
    v
}

/// Kết quả `lsblk` gần nhất, dùng chung cho mọi cửa sổ để không chạy `lsblk` dày đặc.
static UNMOUNTED: std::sync::Mutex<Option<(std::time::Instant, Vec<Place>)>> = std::sync::Mutex::new(None);

/// Phân vùng chưa gắn; chỉ chạy lại `lsblk` khi kết quả đã cũ hơn `max_age` (`None` = không chạy).
fn unmounted(max_age: Option<std::time::Duration>) -> Vec<Place> {
    let cached = UNMOUNTED.lock().unwrap().clone();
    match (&cached, max_age) {
        (Some((at, v)), Some(age)) if at.elapsed() < age => return v.clone(),
        (_, None) => return cached.map(|c| c.1).unwrap_or_default(),
        _ => {}
    }
    let mut v = cached.map(|c| c.1).unwrap_or_default();
    #[cfg(target_os = "linux")]
    if let Ok(out) = std::process::Command::new("lsblk")
        .args(["-P", "-b", "-o", "PATH,LABEL,SIZE,FSTYPE,MOUNTPOINT,TYPE,PARTTYPE,PARTLABEL,RM,HOTPLUG"])
        .env("LC_ALL", "C")
        .output()
    {
        if out.status.success() {
            v = parse_unmounted(&String::from_utf8_lossy(&out.stdout));
        }
    }
    *UNMOUNTED.lock().unwrap() = Some((std::time::Instant::now(), v.clone()));
    v
}

fn devices_with(max_age: Option<std::time::Duration>) -> Vec<Place> {
    let mut v = mounted_devices();
    let mounted: Vec<String> = v.iter().filter_map(|p| p.device.clone()).collect();
    v.extend(unmounted(max_age).into_iter().filter(|p| p.device.as_ref().is_none_or(|d| !mounted.contains(d))));
    v
}

/// Ổ đã gắn, theo sau là các phân vùng chưa gắn (bấm để gắn). Có thể chạy `lsblk` → gọi ở luồng nền.
pub fn all_devices() -> Vec<Place> {
    devices_with(Some(std::time::Duration::from_secs(15)))
}

/// Như `all_devices` nhưng luôn hỏi lại `lsblk` (sau khi gắn/tháo ổ). Gọi ở luồng nền.
pub fn all_devices_now() -> Vec<Place> {
    devices_with(Some(std::time::Duration::ZERO))
}

/// Không chạy tiến trình nào (an toàn ở luồng giao diện): ổ đã gắn + phân vùng chưa gắn đã biết.
pub fn devices_quick() -> Vec<Place> {
    devices_with(None)
}

/// Gắn một phân vùng bằng udisks (không cần quyền root với ổ của người dùng); trả về điểm gắn.
pub fn mount_device(dev: &str) -> Result<PathBuf, String> {
    let out = std::process::Command::new("udisksctl")
        .args(["mount", "--no-user-interaction", "-b", dev])
        .env("LC_ALL", "C")
        .output()
        .map_err(|e| format!("Không chạy được udisksctl: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    if out.status.success() {
        // "Mounted /dev/sdb1 at /media/ten/NHAN"
        stdout
            .split_once(" at ")
            .map(|(_, p)| PathBuf::from(p.trim().trim_end_matches('.')))
            .filter(|p| p.is_dir())
            .ok_or_else(|| "Đã gắn nhưng không xác định được thư mục".to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(if err.contains("NotAuthorized") {
            "Ổ này cần quyền quản trị để gắn".to_string()
        } else {
            err.trim().to_string()
        })
    }
}

/// (tổng dung lượng, dung lượng trống) của filesystem chứa `path`.
pub fn fs_stats(path: &Path) -> Option<(u64, u64)> {
    crate::sys::fs_stats(path)
}

#[cfg(test)]
mod device_tests {
    use super::*;

    #[test]
    fn lsblk_byte_escapes_decode_as_utf8() {
        // LC_ALL=C: "Dữ liệu" được in từng byte dạng \\xNN.
        let f = lsblk_fields(r#"PATH="/dev/sdb1" LABEL="D\xe1\xbb\xaf\x20li\xe1\xbb\x87u""#);
        assert_eq!(f["LABEL"], "Dữ liệu");
        assert_eq!(f["PATH"], "/dev/sdb1");
    }

    #[test]
    fn unmounted_from_lsblk() {
        let out = r#"PATH="/dev/sda" LABEL="" SIZE="1000204886016" FSTYPE="" MOUNTPOINT="" TYPE="disk" PARTTYPE="" PARTLABEL="" RM="0" HOTPLUG="0"
PATH="/dev/sda1" LABEL="Data" SIZE="1000203091968" FSTYPE="ext4" MOUNTPOINT="/mnt/data" TYPE="part" PARTTYPE="0fc63daf" PARTLABEL="primary" RM="0" HOTPLUG="0"
PATH="/dev/sdb1" LABEL="USB\x20Của\x20Tôi" SIZE="31004295168" FSTYPE="exfat" MOUNTPOINT="" TYPE="part" PARTTYPE="ebd0a0a2" PARTLABEL="" RM="1" HOTPLUG="1"
PATH="/dev/sdc2" LABEL="" SIZE="2147483648" FSTYPE="ntfs" MOUNTPOINT="" TYPE="part" PARTTYPE="ebd0a0a2" PARTLABEL="" RM="0" HOTPLUG="0"
PATH="/dev/nvme0n1p1" LABEL="" SIZE="1071644160" FSTYPE="vfat" MOUNTPOINT="" TYPE="part" PARTTYPE="C12A7328-F81F-11D2-BA4B-00A0C93EC93B" PARTLABEL="" RM="0" HOTPLUG="0"
PATH="/dev/nvme0n1p4" LABEL="" SIZE="4294966784" FSTYPE="swap" MOUNTPOINT="" TYPE="part" PARTTYPE="0657fd6d" PARTLABEL="" RM="0" HOTPLUG="0"
PATH="/dev/loop3" LABEL="" SIZE="100" FSTYPE="squashfs" MOUNTPOINT="" TYPE="loop" PARTTYPE="" PARTLABEL="" RM="0" HOTPLUG="0""#;
        let v = parse_unmounted(out);
        let got: Vec<(&str, &str, &str)> = v.iter().map(|p| (p.device.as_deref().unwrap(), p.label.as_str(), p.icon)).collect();
        assert_eq!(got, [("/dev/sdb1", "USB Của Tôi", "drive-removable-media"), ("/dev/sdc2", "Ổ 2.0 GiB", "drive-harddisk")]);
        assert!(v.iter().all(|p| p.unmounted && p.usage.is_none()));
    }
}
