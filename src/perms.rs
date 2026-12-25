//! Đổi quyền truy cập (chmod) từ hộp thoại Thuộc tính.

use std::path::{Path, PathBuf};

/// Kết quả áp quyền: số mục đã đổi, các mục gốc bị từ chối (không phải chủ sở hữu), lỗi khác.
#[derive(Default, Debug)]
pub struct Outcome {
    pub changed: u64,
    pub denied: Vec<PathBuf>,
    pub errors: Vec<String>,
}

/// Quyền cho một mục con khi áp đệ quy: thư mục nhận nguyên `mode`; file chỉ giữ bit chạy nếu
/// trước đó đã chạy được (giống `chmod -R u=rwX`), để không biến mọi file thành chương trình.
pub fn child_mode(mode: u32, is_dir: bool, old: u32) -> u32 {
    if is_dir || old & 0o111 != 0 { mode } else { mode & !0o111 }
}

/// Chuỗi quyền dạng ký hiệu cho `chmod` (`u=rwX,g=rX,o=`); `keep_x` → dùng `X` thay cho `x`.
pub fn symbolic(mode: u32, keep_x: bool) -> String {
    let class = |shift: u32, who: char| {
        let b = (mode >> shift) & 7;
        let mut s = format!("{who}=");
        if b & 4 != 0 {
            s.push('r');
        }
        if b & 2 != 0 {
            s.push('w');
        }
        if b & 1 != 0 {
            s.push(if keep_x { 'X' } else { 'x' });
        }
        s
    };
    format!("{},{},{}", class(6, 'u'), class(3, 'g'), class(0, 'o'))
}

fn set_one(path: &Path, mode: u32, out: &mut Outcome) -> bool {
    // Giữ nguyên các bit đặc biệt (setuid/setgid/sticky) đang có.
    let special = std::fs::metadata(path).map(|m| crate::sys::mode(&m) & 0o7000).unwrap_or(0);
    match crate::sys::set_mode(path, (mode & 0o777) | special) {
        Ok(()) => {
            out.changed += 1;
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => false,
        Err(e) => {
            out.errors.push(format!("{}: {e}", path.display()));
            true
        }
    }
}

/// Đặt quyền `mode` (9 bit rwx) cho `paths`; `recursive` = cả mọi thứ bên trong thư mục.
pub fn apply(paths: &[PathBuf], mode: u32, recursive: bool) -> Outcome {
    let mut out = Outcome::default();
    for top in paths {
        let is_dir = std::fs::symlink_metadata(top).is_ok_and(|m| m.is_dir());
        if !(recursive && is_dir) {
            if !set_one(top, mode, &mut out) {
                out.denied.push(top.clone());
            }
            continue;
        }
        // Thư mục nhận quyền mới SAU khi duyệt xong bên trong: nếu quyền mới bỏ đọc/chạy của chủ
        // sở hữu mà đặt trước thì không còn vào được để đổi các mục con.
        let mut denied = false;
        let mut dirs = vec![top.clone()]; // theo thứ tự duyệt; áp quyền theo chiều ngược lại
        let mut i = 0;
        while i < dirs.len() {
            let d = dirs[i].clone();
            i += 1;
            let rd = match std::fs::read_dir(&d) {
                Ok(rd) => rd,
                Err(_) => {
                    // Thư mục của mình nhưng đang khoá: tạm mở quyền cho chủ sở hữu rồi thử lại.
                    let cur = std::fs::metadata(&d).map(|m| crate::sys::mode(&m)).unwrap_or(0);
                    let _ = crate::sys::set_mode(&d, cur | 0o700);
                    match std::fs::read_dir(&d) {
                        Ok(rd) => rd,
                        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                            denied = true;
                            continue;
                        }
                        Err(e) => {
                            out.errors.push(format!("{}: {e}", d.display()));
                            continue;
                        }
                    }
                }
            };
            for e in rd.flatten() {
                let p = e.path();
                let md = match e.metadata() {
                    Ok(md) => md, // không đi theo liên kết
                    Err(err) => {
                        out.errors.push(format!("{}: {err}", p.display()));
                        continue;
                    }
                };
                if md.file_type().is_symlink() {
                    continue;
                }
                if md.is_dir() {
                    dirs.push(p);
                } else {
                    denied |= !set_one(&p, child_mode(mode, false, crate::sys::mode(&md)), &mut out);
                }
            }
        }
        for d in dirs.iter().rev() {
            denied |= !set_one(d, mode, &mut out);
        }
        if denied {
            out.denied.push(top.clone());
        }
    }
    out
}

/// Đổi quyền bằng quyền quản trị (pkexec hiện hộp hỏi mật khẩu của hệ thống).
#[cfg(unix)]
pub fn apply_as_root(paths: &[PathBuf], mode: u32, recursive: bool) -> Result<(), String> {
    let mut c = std::process::Command::new("pkexec");
    c.arg("chmod");
    if recursive {
        c.arg("-R").arg(symbolic(mode, true));
    } else {
        c.arg(format!("{:o}", mode & 0o777));
    }
    c.arg("--").args(paths).stdin(std::process::Stdio::null());
    let out = c.output().map_err(|e| format!("Không chạy được pkexec: {e}"))?;
    if out.status.success() {
        Ok(())
    } else if matches!(out.status.code(), Some(126) | Some(127)) {
        Err("Đã huỷ xác thực quản trị".into())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

#[cfg(not(unix))]
pub fn apply_as_root(_: &[PathBuf], _: u32, _: bool) -> Result<(), String> {
    Err("Không hỗ trợ trên hệ điều hành này".into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode_of(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn symbolic_strings() {
        assert_eq!(symbolic(0o755, false), "u=rwx,g=rx,o=rx");
        assert_eq!(symbolic(0o640, true), "u=rw,g=r,o=");
        assert_eq!(symbolic(0o750, true), "u=rwX,g=rX,o=");
    }

    #[test]
    fn apply_recursive_keeps_plain_files_non_executable() {
        let d = std::env::temp_dir().join(format!("kdefiles-perms-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("a.txt"), "a").unwrap();
        std::fs::write(d.join("sub/run.sh"), "#!/bin/sh").unwrap();
        crate::sys::set_mode(&d.join("a.txt"), 0o644).unwrap();
        crate::sys::set_mode(&d.join("sub/run.sh"), 0o755).unwrap();
        let out = apply(&[d.clone()], 0o750, true);
        assert!(out.denied.is_empty() && out.errors.is_empty(), "{out:?}");
        assert_eq!(out.changed, 4);
        assert_eq!(mode_of(&d), 0o750);
        assert_eq!(mode_of(&d.join("sub")), 0o750);
        assert_eq!(mode_of(&d.join("a.txt")), 0o640);
        assert_eq!(mode_of(&d.join("sub/run.sh")), 0o750);
        // Bỏ quyền đọc/chạy của chủ sở hữu vẫn phải đổi được mọi thứ bên trong.
        let out = apply(&[d.clone()], 0o000, true);
        assert!(out.denied.is_empty() && out.errors.is_empty(), "{out:?}");
        assert_eq!(out.changed, 4);
        // Thư mục đang khoá: mở lại được và đổi cả bên trong.
        let out = apply(&[d.clone()], 0o750, true);
        assert!(out.denied.is_empty() && out.errors.is_empty(), "{out:?}");
        assert_eq!(out.changed, 4);
        assert_eq!(mode_of(&d.join("sub")), 0o750);
        assert_eq!(mode_of(&d.join("a.txt")), 0o640);
        // Không đệ quy: chỉ đổi mục được chọn.
        let out = apply(&[d.join("a.txt")], 0o600, false);
        assert_eq!((out.changed, mode_of(&d.join("a.txt"))), (1, 0o600));
        let _ = std::fs::remove_dir_all(&d);
    }
}
