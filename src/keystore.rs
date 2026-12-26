//! Kho khoá của hệ điều hành, dùng để cất phiên đăng nhập (không ghi bí mật ra file cấu hình).
//!
//! - Linux: Secret Service trước (GNOME Keyring, KWallet đời mới… — qua API credentials của gpui);
//!   không có hoặc lỗi thì gọi thẳng KWallet qua D-Bus (`org.kde.KWallet`).
//! - Windows: Credential Manager; macOS: Keychain (đều qua API credentials của gpui).
//!
//! Bí mật còn được mã hoá thêm một lớp trước khi đưa vào kho khoá (XChaCha20-Poly1305), với khoá
//! dẫn xuất từ mã định danh của máy + tên người dùng. Nhờ vậy dữ liệu lấy ra khỏi kho khoá (công cụ
//! đọc trộm kho khoá, bản sao lưu, đồng bộ sang máy khác) không dùng được ở nơi khác và không lộ
//! dưới dạng đọc được. Giới hạn: phần mềm độc hại chạy bằng chính tài khoản này trên chính máy này
//! vẫn có thể tự dẫn xuất lại khoá — chỉ mật khẩu do người dùng nhập mới chặn được trường hợp đó.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use gpui::{App, Task};

/// Đầu mỗi bản mã: phiên bản định dạng, theo sau là nonce (24 byte) rồi bản mã + thẻ xác thực.
const SEALED: &[u8] = b"KFS1";
const NONCE_LEN: usize = 24;

/// Mã định danh ổn định của máy này (không đổi qua các lần khởi động).
fn machine_id() -> Result<String, String> {
    #[cfg(target_os = "linux")]
    let id = ["/etc/machine-id", "/var/lib/dbus/machine-id"].iter().find_map(|p| std::fs::read_to_string(p).ok());
    #[cfg(target_os = "macos")]
    let id = std::process::Command::new("ioreg").args(["-rd1", "-c", "IOPlatformExpertDevice"]).output().ok().and_then(|o| {
        let text = String::from_utf8_lossy(&o.stdout).into_owned();
        text.lines().find(|l| l.contains("IOPlatformUUID")).and_then(|l| l.split('"').nth(3)).map(str::to_string)
    });
    #[cfg(windows)]
    let id = {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("reg")
            .args(["query", r"HKLM\SOFTWARE\Microsoft\Cryptography", "/v", "MachineGuid"])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .output()
            .ok()
            .and_then(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().last().map(str::to_string))
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    let id: Option<String> = None;
    id.map(|s| s.trim().to_string()).filter(|s| s.len() >= 16).ok_or_else(|| "không đọc được mã định danh của máy".to_string())
}

fn user() -> String {
    let name = crate::sys::user_name(crate::sys::current_uid());
    if name.is_empty() { std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_default() } else { name }
}

/// Khoá mã hoá cho mục `key`, gắn với máy `machine` và người dùng `user` (HKDF-SHA256).
fn derive(machine: &str, user: &str, key: &str) -> XChaCha20Poly1305 {
    let hk = hkdf::Hkdf::<sha2::Sha256>::new(Some(b"kde-files/keystore/v1"), machine.as_bytes());
    let mut out = [0u8; 32];
    let info = format!("{user}\0{key}");
    hk.expand(info.as_bytes(), &mut out).expect("độ dài khoá hợp lệ");
    XChaCha20Poly1305::new((&out).into())
}

fn seal_with(machine: &str, user: &str, key: &str, plain: &[u8]) -> Result<Vec<u8>, String> {
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::fill(&mut nonce).map_err(|e| format!("không tạo được số ngẫu nhiên: {e}"))?;
    // Tên mục là dữ liệu xác thực kèm theo: bản mã của mục này không dùng thay cho mục khác được.
    let sealed = derive(machine, user, key)
        .encrypt(XNonce::from_slice(&nonce), Payload { msg: plain, aad: key.as_bytes() })
        .map_err(|_| "không mã hoá được".to_string())?;
    Ok([SEALED, &nonce, &sealed].concat())
}

/// `None` nếu không phải bản mã của mình, bị sửa, hoặc được tạo trên máy / tài khoản khác.
fn open_with(machine: &str, user: &str, key: &str, data: &[u8]) -> Option<Vec<u8>> {
    let rest = data.strip_prefix(SEALED)?;
    let (nonce, sealed) = rest.split_at_checked(NONCE_LEN)?;
    derive(machine, user, key).decrypt(XNonce::from_slice(nonce), Payload { msg: sealed, aad: key.as_bytes() }).ok()
}

fn url(key: &str) -> String {
    format!("kde-files://{key}")
}

/// Cất `secret` dưới tên `key` (ghi đè nếu đã có).
pub fn save(key: &'static str, secret: Vec<u8>, cx: &App) -> Task<Result<(), String>> {
    // Mã hoá trước; không mã hoá được thì không cất gì cả (thà đăng nhập lại còn hơn để lộ).
    let sealed = match machine_id().and_then(|m| seal_with(&m, &user(), key, &secret)) {
        Ok(s) => s,
        Err(e) => return Task::ready(Err(format!("Không mã hoá được dữ liệu để cất vào kho khoá: {e}"))),
    };
    // Dạng chữ (base64) để mọi kho khoá đều chứa được.
    let text = STANDARD.encode(&sealed);
    let primary = cx.write_credentials(&url(key), "kde-files", text.as_bytes());
    cx.background_executor().spawn(async move {
        match primary.await {
            Ok(()) => Ok(()),
            Err(e) => fallback::write(key, &text).map_err(|f| fallback::describe(&e.to_string(), f)),
        }
    })
}

/// Đọc bí mật đã cất; `Ok(None)` = chưa có.
pub fn load(key: &'static str, cx: &App) -> Task<Result<Option<Vec<u8>>, String>> {
    let primary = cx.read_credentials(&url(key));
    cx.background_executor().spawn(async move {
        let text = match primary.await {
            Ok(found) => found.map(|(_, secret)| String::from_utf8_lossy(&secret).into_owned()),
            Err(e) => fallback::read(key).map_err(|f| fallback::describe(&e.to_string(), f))?,
        };
        // Không giải mã được (bị sửa, chép từ máy khác, định dạng cũ chưa mã hoá) → coi như chưa có.
        let machine = machine_id().unwrap_or_default();
        Ok(text.and_then(|t| STANDARD.decode(t.trim()).ok()).and_then(|data| open_with(&machine, &user(), key, &data)))
    })
}

/// Xoá bí mật khỏi mọi kho khoá có thể đã chứa nó.
pub fn delete(key: &'static str, cx: &App) -> Task<()> {
    let primary = cx.delete_credentials(&url(key));
    cx.background_executor().spawn(async move {
        let _ = primary.await;
        fallback::remove(key);
    })
}

/// KWallet qua D-Bus, dùng khi máy không có Secret Service.
#[cfg(target_os = "linux")]
mod fallback {
    use zbus::blocking::{Connection, Proxy};

    const APP: &str = "kde-files";
    const FOLDER: &str = "KDE Files";

    pub fn describe(primary: &str, kwallet: String) -> String {
        format!("Không dùng được kho khoá của hệ thống (Secret Service: {primary}; KWallet: {kwallet})")
    }

    /// Mở ví mặc định của KWallet (bản 6 trước, rồi bản 5). Trả về (proxy, mã ví).
    fn open() -> Result<(Proxy<'static>, i32), String> {
        let conn = Connection::session().map_err(|e| e.to_string())?;
        let mut last = "không chạy".to_string();
        for (service, path) in [("org.kde.kwalletd6", "/modules/kwalletd6"), ("org.kde.kwalletd5", "/modules/kwalletd5")] {
            let proxy = match Proxy::new(&conn, service, path, "org.kde.KWallet") {
                Ok(p) => p,
                Err(e) => {
                    last = e.to_string();
                    continue;
                }
            };
            let wallet: String = match proxy.call("networkWallet", &()) {
                Ok(w) => w,
                Err(e) => {
                    last = e.to_string();
                    continue;
                }
            };
            let handle: i32 = proxy.call("open", &(wallet.as_str(), 0i64, APP)).map_err(|e| e.to_string())?;
            if handle < 0 {
                return Err("người dùng từ chối mở ví".into());
            }
            return Ok((proxy, handle));
        }
        Err(last)
    }

    pub fn write(key: &str, text: &str) -> Result<(), String> {
        let (proxy, handle) = open()?;
        let has: bool = proxy.call("hasFolder", &(handle, FOLDER, APP)).map_err(|e| e.to_string())?;
        if !has {
            let _: bool = proxy.call("createFolder", &(handle, FOLDER, APP)).map_err(|e| e.to_string())?;
        }
        let rc: i32 = proxy.call("writePassword", &(handle, FOLDER, key, text, APP)).map_err(|e| e.to_string())?;
        if rc == 0 { Ok(()) } else { Err(format!("ghi thất bại (mã {rc})")) }
    }

    pub fn read(key: &str) -> Result<Option<String>, String> {
        let (proxy, handle) = open()?;
        let has: bool = proxy.call("hasEntry", &(handle, FOLDER, key, APP)).map_err(|e| e.to_string())?;
        if !has {
            return Ok(None);
        }
        let text: String = proxy.call("readPassword", &(handle, FOLDER, key, APP)).map_err(|e| e.to_string())?;
        Ok((!text.is_empty()).then_some(text))
    }

    pub fn remove(key: &str) {
        if let Ok((proxy, handle)) = open() {
            let _: Result<i32, _> = proxy.call("removeEntry", &(handle, FOLDER, key, APP));
        }
    }
}

/// Windows / macOS: chỉ có một kho khoá, không có phương án dự phòng.
#[cfg(not(target_os = "linux"))]
mod fallback {
    pub fn describe(primary: &str, _: String) -> String {
        format!("Không dùng được kho khoá của hệ thống: {primary}")
    }
    pub fn write(_: &str, _: &str) -> Result<(), String> {
        Err(String::new())
    }
    pub fn read(_: &str) -> Result<Option<String>, String> {
        Err(String::new())
    }
    pub fn remove(_: &str) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_roundtrip_and_binding() {
        let secret = b"khoa uy quyen telegram".to_vec();
        let sealed = seal_with("may-a-0123456789", "son", "telegram-session", &secret).unwrap();
        assert!(sealed.starts_with(SEALED) && sealed.len() == SEALED.len() + NONCE_LEN + secret.len() + 16);
        // Bản mã không chứa nội dung gốc, và mỗi lần mã hoá ra một bản khác (nonce ngẫu nhiên).
        assert!(!sealed.windows(8).any(|w| w == &secret[..8]));
        assert_ne!(sealed, seal_with("may-a-0123456789", "son", "telegram-session", &secret).unwrap());
        assert_eq!(open_with("may-a-0123456789", "son", "telegram-session", &sealed), Some(secret.clone()));
        // Máy khác, người dùng khác, mục khác: không mở được.
        assert_eq!(open_with("may-b-0123456789", "son", "telegram-session", &sealed), None);
        assert_eq!(open_with("may-a-0123456789", "khac", "telegram-session", &sealed), None);
        assert_eq!(open_with("may-a-0123456789", "son", "muc-khac", &sealed), None);
        // Bị sửa một bit, bị cắt, hoặc là dữ liệu chưa mã hoá: từ chối.
        let mut bad = sealed.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert_eq!(open_with("may-a-0123456789", "son", "telegram-session", &bad), None);
        assert_eq!(open_with("may-a-0123456789", "son", "telegram-session", &sealed[..20]), None);
        assert_eq!(open_with("may-a-0123456789", "son", "telegram-session", &secret), None);
    }

    #[test]
    fn this_machine_has_an_id() {
        let id = machine_id().unwrap();
        assert!(id.len() >= 16 && !id.contains(char::is_whitespace));
        let sealed = seal_with(&id, &user(), "x", b"abc").unwrap();
        assert_eq!(open_with(&id, &user(), "x", &sealed).as_deref(), Some(&b"abc"[..]));
    }
}
