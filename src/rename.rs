//! Đổi tên hàng loạt: tính tên mới (tìm/thay hoặc mẫu đánh số) và đổi tên an toàn.

use std::path::{Path, PathBuf};

use crate::ops::split_ext;

/// Tên mới cho từng mục.
/// - `find` không rỗng: thay mọi chỗ khớp `find` trong tên bằng `replace`.
/// - `find` rỗng: `replace` là mẫu, cụm `#` được thay bằng số thứ tự (số dấu `#` = số chữ số tối
///   thiểu); thiếu `#` thì tự thêm " #" vào cuối. Phần mở rộng của từng file được giữ nguyên.
pub fn new_names(names: &[String], find: &str, replace: &str) -> Vec<String> {
    if !find.is_empty() {
        return names.iter().map(|n| n.replace(find, replace)).collect();
    }
    let template = replace.trim();
    if template.is_empty() {
        return names.to_vec();
    }
    let template = if template.contains('#') { template.to_string() } else { format!("{template} #") };
    let start = template.find('#').unwrap();
    let width = template[start..].chars().take_while(|c| *c == '#').count();
    let (head, tail) = (&template[..start], &template[start + width..]);
    names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let ext = split_ext(n).1;
            let stem = format!("{head}{:0width$}{tail}", i + 1);
            if ext.is_empty() { stem } else { format!("{stem}.{ext}") }
        })
        .collect()
}

/// Kiểm tra bộ tên mới: hợp lệ, không trùng nhau, không đè lên mục khác đang có trong thư mục.
pub fn check(paths: &[PathBuf], names: &[String]) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for (p, n) in paths.iter().zip(names) {
        crate::ops::validate_name(n)?;
        let target = p.with_file_name(n);
        if !seen.insert(target.clone()) {
            return Err(format!("Tên \"{n}\" bị trùng giữa các mục đang đổi"));
        }
        if target != *p && !paths.contains(&target) && std::fs::symlink_metadata(&target).is_ok() {
            return Err(format!("\"{n}\" đã tồn tại trong thư mục"));
        }
    }
    Ok(())
}

/// Đổi tên theo các cặp (cũ, mới). Đi qua tên tạm để các cặp nối nhau (a→b, b→a) không đè lên
/// nhau; lỗi giữa chừng thì trả mọi thứ về tên cũ.
pub fn apply_pairs(pairs: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    let pairs: Vec<&(PathBuf, PathBuf)> = pairs.iter().filter(|(a, b)| a != b).collect();
    let tmp = |i: usize, p: &Path| p.with_file_name(format!(".kde-files-doi-ten-{}-{i}", std::process::id()));
    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::new(); // (tạm, cũ)
    let rollback = |staged: &[(PathBuf, PathBuf)]| {
        for (t, old) in staged.iter().rev() {
            let _ = std::fs::rename(t, old);
        }
    };
    for (i, (from, _)) in pairs.iter().enumerate() {
        let t = tmp(i, from);
        if let Err(e) = std::fs::rename(from, &t) {
            rollback(&staged);
            return Err(format!("{}: {e}", from.display()));
        }
        staged.push((t, from.clone()));
    }
    let mut done: Vec<(PathBuf, PathBuf)> = Vec::new(); // (mới, tạm)
    for ((_, to), (t, _)) in pairs.iter().zip(&staged) {
        let clash = std::fs::symlink_metadata(to).is_ok();
        let r = if clash { Err(std::io::Error::other("đã tồn tại")) } else { std::fs::rename(t, to) };
        if let Err(e) = r {
            for (new, t) in done.iter().rev() {
                let _ = std::fs::rename(new, t);
            }
            rollback(&staged);
            return Err(format!("{}: {e}", to.display()));
        }
        done.push((to.clone(), t.clone()));
    }
    Ok(())
}

/// Đổi tên `paths` thành `names`; trả về các cặp (cũ, mới) thực sự thay đổi.
pub fn apply(paths: &[PathBuf], names: &[String]) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    check(paths, names)?;
    let pairs: Vec<(PathBuf, PathBuf)> =
        paths.iter().zip(names).map(|(p, n)| (p.clone(), p.with_file_name(n))).filter(|(a, b)| a != b).collect();
    apply_pairs(&pairs)?;
    Ok(pairs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn names() {
        let n = v(&["IMG_1.jpg", "IMG_2.png", "ghi chú"]);
        assert_eq!(new_names(&n, "IMG_", "Ảnh "), v(&["Ảnh 1.jpg", "Ảnh 2.png", "ghi chú"]));
        assert_eq!(new_names(&n, "", "Đà Lạt ##"), v(&["Đà Lạt 01.jpg", "Đà Lạt 02.png", "Đà Lạt 03"]));
        assert_eq!(new_names(&n, "", "Ảnh"), v(&["Ảnh 1.jpg", "Ảnh 2.png", "Ảnh 3"]));
        assert_eq!(new_names(&n, "", "#-xong"), v(&["1-xong.jpg", "2-xong.png", "3-xong"]));
        assert_eq!(new_names(&n, "", "  "), n);
    }

    #[test]
    fn swap_and_rollback() {
        let d = std::env::temp_dir().join(format!("kdefiles-rename-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for (n, c) in [("a", "A"), ("b", "B"), ("c", "C")] {
            std::fs::write(d.join(n), c).unwrap();
        }
        let read = |n: &str| std::fs::read_to_string(d.join(n)).unwrap();
        // Hoán đổi a ↔ b: không file nào bị đè.
        let paths = vec![d.join("a"), d.join("b")];
        let pairs = apply(&paths, &v(&["b", "a"])).unwrap();
        assert_eq!((read("a"), read("b")), ("B".to_string(), "A".to_string()));
        // Hoàn tác bằng các cặp đảo chiều.
        let back: Vec<_> = pairs.iter().map(|(a, b)| (b.clone(), a.clone())).collect();
        apply_pairs(&back).unwrap();
        assert_eq!((read("a"), read("b")), ("A".to_string(), "B".to_string()));
        // Trùng với file không nằm trong danh sách → từ chối, không đổi gì.
        assert!(apply(&[d.join("a")], &v(&["c"])).is_err());
        assert!(apply(&paths, &v(&["x", "x"])).is_err());
        assert!(apply(&paths, &v(&["x/y", "z"])).is_err());
        assert_eq!((read("a"), read("b"), read("c")), ("A".to_string(), "B".to_string(), "C".to_string()));
        let _ = std::fs::remove_dir_all(&d);
    }
}
