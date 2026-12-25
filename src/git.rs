//! Tích hợp Git (giống plugin git của Dolphin): emblem trạng thái trên icon, nhánh hiện tại,
//! và các thao tác trong menu chuột phải. Mọi lệnh git chạy trên luồng nền; không bao giờ hỏi
//! mật khẩu trên terminal (GIT_TERMINAL_PROMPT=0, ssh BatchMode) để tránh treo.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Trạng thái hiển thị (thứ tự = độ ưu tiên khi gộp cho thư mục, lớn hơn = nổi bật hơn).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Status {
    Normal,
    Untracked,
    Removed,
    Added,
    /// Đã sửa và đã stage.
    Staged,
    /// Đã sửa nhưng chưa stage.
    Modified,
    Conflict,
}

impl Status {
    /// Tên emblem Breeze (None = không vẽ, như Dolphin với file chưa theo dõi).
    pub fn emblem(self) -> Option<&'static str> {
        match self {
            Status::Normal => Some("vcs-normal"),
            Status::Untracked => None,
            Status::Removed => Some("vcs-removed"),
            Status::Added => Some("vcs-added"),
            Status::Staged => Some("vcs-locally-modified"),
            Status::Modified => Some("vcs-locally-modified-unstaged"),
            Status::Conflict => Some("vcs-conflicting"),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Status::Normal => "Không thay đổi",
            Status::Untracked => "Chưa theo dõi",
            Status::Removed => "Đã xoá (đã stage)",
            Status::Added => "Đã thêm",
            Status::Staged => "Đã sửa (đã stage)",
            Status::Modified => "Đã sửa (chưa stage)",
            Status::Conflict => "Xung đột",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct RepoState {
    pub root: PathBuf,
    pub branch: String,
    pub ahead: u32,
    pub behind: u32,
    pub has_upstream: bool,
    /// Trạng thái theo tên mục trong thư mục đang xem.
    pub by_name: HashMap<String, Status>,
    /// Số file có thay đổi trong toàn kho.
    pub changed: usize,
    pub staged: usize,
}

/// Tìm thư mục gốc của kho git chứa `dir` (có `.git` là thư mục hoặc file).
pub fn find_root(dir: &Path) -> Option<PathBuf> {
    let mut p = Some(dir);
    while let Some(d) = p {
        if d.join(".git").exists() {
            return Some(d.to_path_buf());
        }
        p = d.parent();
    }
    None
}

pub fn available() -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("git").is_file()))
}

fn git(dir: &Path) -> Command {
    let mut c = Command::new("git");
    c.current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C.UTF-8")
        .stdin(std::process::Stdio::null());
    c
}

/// Chạy git, trả về stdout (lỗi → stderr).
pub fn run(dir: &Path, args: &[&str]) -> Result<String, String> {
    run_owned(dir, args.iter().map(|s| s.to_string()).collect())
}

pub fn run_owned(dir: &Path, args: Vec<String>) -> Result<String, String> {
    let out = git(dir).args(&args).output().map_err(|e| format!("Không chạy được git: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if out.status.success() {
        Ok(if stdout.trim().is_empty() { stderr } else { stdout })
    } else {
        Err(if stderr.trim().is_empty() { stdout } else { stderr }.trim().to_string())
    }
}

/// Đường dẫn tương đối so với gốc kho (dùng làm pathspec).
pub fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root).map(|r| r.to_string_lossy().to_string()).unwrap_or_else(|_| p.to_string_lossy().to_string())
}

fn classify(x: u8, y: u8) -> Status {
    match (x, y) {
        (b'?', b'?') => Status::Untracked,
        (b'D', b'D') | (b'A', b'U') | (b'U', b'D') | (b'U', b'A') | (b'D', b'U') | (b'A', b'A') | (b'U', b'U') => Status::Conflict,
        (_, b'M') | (_, b'D') | (_, b'T') => Status::Modified,
        (b'A', _) => Status::Added,
        (b'D', _) => Status::Removed,
        _ => Status::Staged,
    }
}

/// Đọc trạng thái kho cho thư mục `dir` (gọi trên luồng nền).
pub fn status(dir: &Path) -> Option<RepoState> {
    let root = find_root(dir)?;
    let out = git(&root)
        .args(["status", "--porcelain=v1", "-z", "-b", "--untracked-files=normal"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let mut st = RepoState { root: root.clone(), ..Default::default() };
    let rel_dir = dir.strip_prefix(&root).ok()?.to_path_buf();
    let data = out.stdout;
    let mut parts = data.split(|&b| b == 0).peekable();
    while let Some(rec) = parts.next() {
        if rec.is_empty() {
            continue;
        }
        if let Some(head) = rec.strip_prefix(b"## ") {
            parse_branch(&String::from_utf8_lossy(head), &mut st);
            continue;
        }
        if rec.len() < 4 {
            continue;
        }
        let (x, y) = (rec[0], rec[1]);
        let path = String::from_utf8_lossy(&rec[3..]).to_string();
        if x == b'R' || x == b'C' {
            parts.next(); // tên cũ
        }
        let s = classify(x, y);
        if s != Status::Untracked {
            st.changed += 1;
        }
        if x != b' ' && x != b'?' {
            st.staged += 1;
        }
        // Gộp lên mục con trực tiếp của thư mục đang xem.
        let p = Path::new(path.trim_end_matches('/'));
        if let Ok(inside) = p.strip_prefix(&rel_dir) {
            if let Some(first) = inside.components().next() {
                let name = first.as_os_str().to_string_lossy().to_string();
                let e = st.by_name.entry(name).or_insert(s);
                if s > *e {
                    *e = s;
                }
            }
        }
    }
    // Mục đã theo dõi mà không có thay đổi → Normal (dấu tích xanh).
    if let Ok(out) = git(dir).args(["ls-files", "-z"]).output() {
        for rec in out.stdout.split(|&b| b == 0).filter(|r| !r.is_empty()) {
            let s = String::from_utf8_lossy(rec);
            if let Some(first) = s.split('/').next() {
                st.by_name.entry(first.to_string()).or_insert(Status::Normal);
            }
        }
    }
    Some(st)
}

fn parse_branch(head: &str, st: &mut RepoState) {
    // "main...origin/main [ahead 1, behind 2]" | "No commits yet on main" | "HEAD (no branch)"
    let head = head.trim();
    let (names, info) = match head.find(" [") {
        Some(i) => (&head[..i], &head[i + 2..head.len().saturating_sub(1)]),
        None => (head, ""),
    };
    let names = names.strip_prefix("No commits yet on ").unwrap_or(names);
    match names.split_once("...") {
        Some((b, _)) => {
            st.branch = b.to_string();
            st.has_upstream = true;
        }
        None => st.branch = names.to_string(),
    }
    for part in info.split(", ") {
        if let Some(n) = part.strip_prefix("ahead ") {
            st.ahead = n.parse().unwrap_or(0);
        } else if let Some(n) = part.strip_prefix("behind ") {
            st.behind = n.parse().unwrap_or(0);
        }
    }
}

pub fn branches(root: &Path) -> Vec<(String, bool)> {
    run(root, &["branch", "--format=%(HEAD)%(refname:short)"])
        .map(|s| {
            s.lines()
                .filter(|l| !l.is_empty())
                .map(|l| (l[1..].to_string(), l.starts_with('*')))
                .collect()
        })
        .unwrap_or_default()
}

/// Tên thư mục mặc định khi clone `url` (như git: phần cuối của URL, bỏ ".git").
pub fn clone_dir_name(url: &str) -> String {
    let u = url.trim().trim_end_matches('/');
    let u = u.strip_suffix(".git").unwrap_or(u).trim_end_matches('/');
    let name = u.rsplit(['/', ':']).next().unwrap_or("").trim();
    if name.is_empty() || name == "." || name == ".." { "repo".into() } else { name.to_string() }
}

/// Chuỗi trông giống địa chỉ kho git (để điền sẵn từ clipboard).
pub fn looks_like_url(s: &str) -> bool {
    let s = s.trim();
    !s.contains(char::is_whitespace)
        && (["https://", "http://", "ssh://", "git://", "file://"].iter().any(|p| s.starts_with(p))
            || (s.starts_with("git@") && s.contains(':')))
}

/// Đọc phần trăm từ dòng tiến độ của git ("Receiving objects:  45% (1/2)").
fn clone_percent(line: &str) -> Option<u64> {
    let pct = |l: &str| -> Option<u64> {
        let i = l.find('%')?;
        let digits: String = l[..i].chars().rev().take_while(|c| c.is_ascii_digit()).collect();
        digits.chars().rev().collect::<String>().parse().ok()
    };
    // Nhận dữ liệu chiếm phần lớn thời gian: 0–80%; giải delta 80–95%; checkout 95–100%.
    if line.contains("Receiving objects") {
        pct(line).map(|p| p * 80 / 100)
    } else if line.contains("Resolving deltas") {
        pct(line).map(|p| 80 + p * 15 / 100)
    } else if line.contains("Updating files") || line.contains("Checking out files") {
        pct(line).map(|p| 95 + p * 5 / 100)
    } else {
        None
    }
}

/// `git clone url` vào thư mục mới trong `dir`; cập nhật tiến độ, huỷ được. Trả về thư mục đã tạo.
pub fn clone(
    dir: &Path,
    url: &str,
    cancel: &std::sync::atomic::AtomicBool,
    prog: &crate::ops::Progress,
) -> Result<PathBuf, String> {
    use std::io::Read;
    use std::sync::atomic::Ordering;
    let url = url.trim();
    if url.is_empty() || url.starts_with('-') {
        return Err("Địa chỉ kho không hợp lệ".into());
    }
    let dest = crate::ops::unique_name(dir, &clone_dir_name(url));
    prog.total_bytes.store(100, Ordering::Relaxed);
    let mut cmd = git(dir);
    cmd.args(["clone", "--progress", "--"])
        .arg(url)
        .arg(&dest)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    // Nhóm tiến trình riêng để khi huỷ diệt được cả ssh / git-remote-https / index-pack.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Không chạy được git: {e}"))?;
    let mut stderr = child.stderr.take().ok_or("Không đọc được đầu ra của git")?;
    // Luồng đọc stderr: tiến độ ngắt bằng '\r', thông báo lỗi ngắt bằng '\n'.
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let reader = std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        let mut line = Vec::new();
        while let Ok(n) = stderr.read(&mut buf) {
            if n == 0 {
                break;
            }
            for &b in &buf[..n] {
                if b == b'\r' || b == b'\n' {
                    if !line.is_empty() {
                        let _ = tx.send(String::from_utf8_lossy(&line).into_owned());
                        line.clear();
                    }
                } else {
                    line.push(b);
                }
            }
        }
        if !line.is_empty() {
            let _ = tx.send(String::from_utf8_lossy(&line).into_owned());
        }
    });
    let mut messages: Vec<String> = Vec::new();
    let take = |l: String, messages: &mut Vec<String>| {
        if let Some(p) = clone_percent(&l) {
            prog.done_bytes.fetch_max(p.min(100), Ordering::Relaxed);
        } else if !l.contains('%') {
            messages.push(l);
        }
    };
    let status = loop {
        while let Ok(l) = rx.try_recv() {
            take(l, &mut messages);
        }
        if cancel.load(Ordering::Relaxed) {
            #[cfg(unix)]
            unsafe {
                libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            // Không chờ luồng đọc: nó tự kết thúc khi mọi tiến trình con đóng stderr.
            drop(reader);
            // Tiến trình con có thể còn ghi thêm trong tích tắc sau khi bị diệt → thử xoá vài lần.
            for _ in 0..5 {
                if std::fs::remove_dir_all(&dest).is_ok() || !dest.exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            return Err(crate::copier::CANCELLED.to_string());
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(80)),
            Err(e) => return Err(e.to_string()),
        }
    };
    let _ = reader.join();
    while let Ok(l) = rx.try_recv() {
        take(l, &mut messages);
    }
    if status.success() {
        Ok(dest)
    } else {
        let _ = std::fs::remove_dir_all(&dest);
        let msg: Vec<String> = messages.into_iter().filter(|l| !l.starts_with("Cloning into")).collect();
        let msg = msg.join("\n");
        Err(if msg.trim().is_empty() {
            "git clone thất bại".into()
        } else if msg.contains("terminal prompts disabled") || msg.contains("Permission denied") || msg.contains("Authentication failed") {
            format!("{msg}\n\nKho này cần đăng nhập. Hãy dùng địa chỉ SSH (đã nạp khoá vào ssh-agent) hoặc cấu hình git credential helper.")
        } else {
            msg
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Chạy tay: huỷ clone tới máy chủ không phản hồi phải trả về ngay, không chờ ssh hết giờ.
    #[test]
    #[ignore]
    fn clone_cancel_returns_quickly() {
        let d = std::env::temp_dir().join(format!("kdefiles-clone-cancel-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let c2 = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            c2.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        let t = std::time::Instant::now();
        let r = clone(&d, "ssh://git@10.255.255.1/x.git", &cancel, &crate::ops::Progress::default());
        assert_eq!(r.unwrap_err(), crate::copier::CANCELLED);
        assert!(t.elapsed() < std::time::Duration::from_secs(4), "{:?}", t.elapsed());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn branch_header() {
        let mut st = RepoState::default();
        parse_branch("main...origin/main [ahead 2, behind 1]", &mut st);
        assert_eq!((st.branch.as_str(), st.ahead, st.behind, st.has_upstream), ("main", 2, 1, true));
        let mut st = RepoState::default();
        parse_branch("No commits yet on dev", &mut st);
        assert_eq!(st.branch, "dev");
    }

    #[test]
    fn real_repo_status() {
        if !available() {
            return;
        }
        let d = std::env::temp_dir().join(format!("kdefiles-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("src")).unwrap();
        let g = |args: &[&str]| run(&d, args).unwrap();
        g(&["init", "-q", "-b", "main"]);
        g(&["config", "user.email", "t@t"]);
        g(&["config", "user.name", "t"]);
        std::fs::write(d.join("clean.txt"), "a").unwrap();
        std::fs::write(d.join("src/lib.rs"), "a").unwrap();
        g(&["add", "."]);
        g(&["commit", "-qm", "init"]);
        std::fs::write(d.join("src/lib.rs"), "b").unwrap(); // sửa, chưa stage
        std::fs::write(d.join("new.txt"), "n").unwrap(); // chưa theo dõi
        std::fs::write(d.join("added.txt"), "n").unwrap();
        g(&["add", "added.txt"]);
        let st = status(&d).unwrap();
        assert_eq!(st.branch, "main");
        assert_eq!(st.by_name["clean.txt"], Status::Normal);
        assert_eq!(st.by_name["src"], Status::Modified, "thư mục nhận trạng thái nổi bật nhất của con");
        assert_eq!(st.by_name["new.txt"], Status::Untracked);
        assert_eq!(st.by_name["added.txt"], Status::Added);
        // Xem từ thư mục con.
        let sub = status(&d.join("src")).unwrap();
        assert_eq!(sub.by_name["lib.rs"], Status::Modified);
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod op_tests {
    //! Kiểm tra đúng các dòng lệnh mà menu Git gọi (window::git_op).
    use super::*;

    #[test]
    fn menu_commands_work() {
        if !available() {
            return;
        }
        let d = std::env::temp_dir().join(format!("kdefiles-gitops-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("thư mục")).unwrap();
        let g = |args: &[&str]| run(&d, args);
        g(&["init", "-q", "-b", "main"]).unwrap();
        g(&["config", "user.email", "t@t"]).unwrap();
        g(&["config", "user.name", "t"]).unwrap();
        let f = d.join("thư mục/tệp có dấu.txt");
        std::fs::write(&f, "v1").unwrap();
        let spec = rel(&d, &f);
        // Thêm vào stage
        g(&["add", "--", &spec]).unwrap();
        assert_eq!(status(&d.join("thư mục")).unwrap().by_name["tệp có dấu.txt"], Status::Added);
        // Commit (với -a khi không có gì stage cũng phải chạy được)
        g(&["commit", "-m", "đầu tiên"]).unwrap();
        std::fs::write(&f, "v2").unwrap();
        g(&["commit", "-a", "-m", "hai"]).unwrap();
        // Sửa → Bỏ stage → Hoàn tác
        std::fs::write(&f, "v3").unwrap();
        g(&["add", "--", &spec]).unwrap();
        g(&["restore", "--staged", "--", &spec]).unwrap();
        assert_eq!(status(&d.join("thư mục")).unwrap().by_name["tệp có dấu.txt"], Status::Modified);
        g(&["restore", "--staged", "--worktree", "--", &spec]).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "v2");
        // Diff / log của một file
        std::fs::write(&f, "v4").unwrap();
        assert!(g(&["diff", "HEAD", "--stat", "-p", "--", &spec]).unwrap().contains("+v4"));
        assert!(g(&["log", "--format=%s", "--", &spec]).unwrap().contains("hai"));
        // Nhánh mới + chuyển nhánh
        g(&["stash", "-q"]).unwrap();
        g(&["switch", "-c", "tinh-nang"]).unwrap();
        assert_eq!(status(&d).unwrap().branch, "tinh-nang");
        assert_eq!(branches(&d).iter().filter(|(_, cur)| *cur).count(), 1);
        g(&["switch", "main"]).unwrap();
        // Ngừng theo dõi
        g(&["rm", "-r", "--cached", "-q", "--", &spec]).unwrap();
        // Git báo cả "D " (xoá đã stage) lẫn "??" → hiển thị Removed cho tới khi commit.
        assert_eq!(status(&d.join("thư mục")).unwrap().by_name["tệp có dấu.txt"], Status::Removed);
        g(&["commit", "-qm", "bỏ theo dõi"]).unwrap();
        // Thư mục chỉ còn file chưa theo dõi → git gộp thành "?? thư mục/"; bên trong không có mục
        // riêng (menu coi như Untracked), còn từ thư mục cha thì thấy cả thư mục là Untracked.
        assert!(status(&d.join("thư mục")).unwrap().by_name.get("tệp có dấu.txt").is_none_or(|s| *s == Status::Untracked));
        assert_eq!(status(&d).unwrap().by_name["thư mục"], Status::Untracked);
        // Push không có remote → lỗi trả về, không treo
        assert!(g(&["push"]).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod clone_tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn names_and_urls() {
        assert_eq!(clone_dir_name("https://github.com/a/b.git"), "b");
        assert_eq!(clone_dir_name("git@github.com:a/kde-files.git/"), "kde-files");
        assert_eq!(clone_dir_name("git@host:repo"), "repo");
        assert_eq!(clone_dir_name(""), "repo");
        assert!(looks_like_url("git@github.com:a/b.git"));
        assert!(looks_like_url(" https://x/y "));
        assert!(!looks_like_url("xin chào https://x"));
        assert!(!looks_like_url("ghi chú"));
        assert_eq!(clone_percent("Receiving objects:  50% (1/2), 1 MiB"), Some(40));
        assert_eq!(clone_percent("Resolving deltas: 100% (3/3), done."), Some(95));
        assert_eq!(clone_percent("fatal: lỗi"), None);
    }

    #[test]
    fn clone_local_repo() {
        if !available() {
            return;
        }
        let d = std::env::temp_dir().join(format!("kdefiles-clone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let src = d.join("nguồn");
        std::fs::create_dir_all(&src).unwrap();
        let g = |args: &[&str]| run(&src, args).unwrap();
        g(&["init", "-q", "-b", "main"]);
        g(&["config", "user.email", "t@t"]);
        g(&["config", "user.name", "t"]);
        std::fs::write(src.join("a.txt"), "a").unwrap();
        g(&["add", "."]);
        g(&["commit", "-qm", "init"]);
        let out = d.join("đích");
        std::fs::create_dir_all(&out).unwrap();
        let url = format!("file://{}", src.display());
        let prog = crate::ops::Progress::default();
        let cancel = AtomicBool::new(false);
        let got = clone(&out, &url, &cancel, &prog).unwrap();
        assert_eq!(got, out.join("nguồn"));
        assert_eq!(std::fs::read_to_string(got.join("a.txt")).unwrap(), "a");
        // Clone lần hai không đè: thư mục mới có hậu tố.
        assert_eq!(clone(&out, &url, &cancel, &prog).unwrap(), out.join("nguồn (1)"));
        // Địa chỉ sai → lỗi, không để lại thư mục rác.
        let bad = format!("file://{}", d.join("không-có").display());
        assert!(clone(&out, &bad, &cancel, &prog).is_err());
        assert!(!out.join("không-có").exists());
        assert!(clone(&out, "--upload-pack=x", &cancel, &prog).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
