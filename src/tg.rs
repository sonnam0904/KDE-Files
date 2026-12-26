//! Telegram drive: dùng hội thoại "Saved Messages" của Telegram làm ổ lưu trữ đám mây.
//!
//! - Đăng nhập bằng cách quét mã QR (`auth.exportLoginToken`), có hỗ trợ mật khẩu hai bước.
//! - Mọi file (tài liệu, ảnh, video, nhạc…) trong Saved Messages hiện ra như một thư mục phẳng dưới
//!   [`ROOT`]; tải lên = gửi file vào Saved Messages, xoá = xoá tin nhắn chứa file.
//! - Giao thức MTProto do thư viện `grammers` lo, chạy trên một runtime tokio riêng. Các hàm công
//!   khai ở đây đều chặn → chỉ gọi trên luồng nền.
//! - Phiên đăng nhập (khoá uỷ quyền) không ghi ra file: [`export`] trả về dữ liệu để cửa sổ chính
//!   cất vào kho khoá của hệ điều hành (xem `keystore`).

use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::task::{Context, Poll};
use std::time::Duration;

use base64::Engine;
use grammers_client::client::PasswordToken;
use grammers_client::media::Media;
use grammers_client::message::{InputMessage, Message};
use grammers_client::peer::User;
use grammers_client::sender::ConnectionParams;
use grammers_client::session::types::{ChannelState, DcOption, PeerId, PeerInfo, PeerRef, UpdateState, UpdatesState};
use grammers_client::session::{BoxFuture, Session, SessionData};
use grammers_client::{Client, InvocationError, SenderPool, SignInError, tl};
use tokio::io::{AsyncRead, AsyncWriteExt, ReadBuf};
use tokio::sync::Notify;

use crate::copier::CANCELLED;
use crate::fsmodel::{ChildCount, Entry};
use crate::ops::Progress;

/// Gốc của thư mục ảo (không tồn tại trên đĩa).
pub const ROOT: &str = "/telegram-drive:";
pub const LABEL: &str = "Telegram drive";
/// Lỗi trả về khi cần đăng nhập (so sánh nguyên văn để hiện màn hình đăng nhập).
pub const NEED_SIGN_IN: &str = "Chưa đăng nhập Telegram";
/// Tên mục trong kho khoá của hệ điều hành chứa phiên đăng nhập.
pub const SESSION_KEY: &str = "telegram-session";

pub fn root() -> PathBuf {
    PathBuf::from(ROOT)
}

/// `p` nằm trong thư mục ảo của Telegram drive?
pub fn is_path(p: &Path) -> bool {
    p.starts_with(ROOT)
}

// ───────────────────────── Thông tin ứng dụng Telegram ─────────────────────────
//
// api_id / api_hash không viết thẳng trong mã nguồn hay file chạy mà được trộn (XOR) với một dãy
// khoá và chỉ ghép lại trong bộ nhớ lúc cần. Đây là *che giấu*, không phải mã hoá an toàn: mọi thứ
// cần để ghép lại đều nằm trong chương trình, nên người quyết tâm dịch ngược vẫn lấy được.

const ID_MASK: i32 = 617612053;
const ID_X: i32 = 617462052;
const HASH_KEY: [u8; 32] = [81, 56, 220, 153, 207, 39, 104, 50, 193, 22, 236, 210, 226, 4, 214, 53, 39, 87, 44, 249, 92, 68, 58, 113, 78, 38, 145, 112, 5, 6, 1, 115];
const HASH_X: [u8; 32] = [105, 10, 228, 253, 172, 65, 93, 10, 245, 116, 220, 228, 219, 102, 178, 80, 69, 50, 78, 201, 101, 39, 92, 20, 118, 64, 242, 17, 60, 48, 51, 23];

fn api_id() -> i32 {
    std::hint::black_box(ID_X) ^ std::hint::black_box(ID_MASK)
}

fn api_hash() -> String {
    std::hint::black_box(HASH_X).iter().zip(std::hint::black_box(HASH_KEY)).map(|(a, b)| (a ^ b) as char).collect()
}

// ───────────────────────── Trạng thái ─────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Chưa hỏi kho khoá xem có phiên đăng nhập cũ không.
    Unknown,
    /// Đang đọc kho khoá / kết nối lại bằng phiên cũ.
    Restoring,
    /// Có phiên cũ nhưng chưa kết nối được (mất mạng…); tải lại để thử lại.
    Offline(String),
    SignedOut,
    /// Đang kết nối tới Telegram để lấy mã QR.
    Connecting,
    /// Đang chờ quét mã QR (nội dung mã: `tg://login?token=…`).
    Qr(String),
    /// Tài khoản bật xác minh hai bước: chờ nhập mật khẩu (gợi ý, lỗi lần nhập trước).
    Password { hint: String, error: Option<String> },
    SignedIn,
}

struct Conn {
    client: Client,
    session: Arc<Store>,
    /// Báo mỗi khi máy chủ gửi cập nhật (dùng để biết mã QR vừa được quét).
    updated: Arc<Notify>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.client.disconnect();
        self.tasks.iter().for_each(|t| t.abort());
    }
}

struct Item {
    id: i32,
    media: Media,
    size: u64,
}

struct State {
    status: Status,
    conn: Option<Conn>,
    account: String,
    items: HashMap<PathBuf, Item>,
    /// Kênh nhận mật khẩu hai bước từ giao diện.
    password_tx: Option<std::sync::mpsc::Sender<String>>,
    /// Tăng mỗi lần cần hỏi (lại) mật khẩu, để giao diện biết khi nào mở hộp nhập.
    password_round: u32,
    /// Phiên đã cất vào kho khoá lần gần nhất (để biết khi nào cần cất lại).
    saved: Vec<u8>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| {
    Mutex::new(State { status: Status::Unknown, conn: None, account: String::new(), items: HashMap::new(), password_tx: None, password_round: 0, saved: Vec::new() })
});

static RT: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("kde-files-telegram").enable_all().build().expect("không tạo được runtime tokio")
});

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn status() -> Status {
    state().status.clone()
}

pub fn set_status(s: Status) {
    state().status = s;
}

/// Tên tài khoản đang đăng nhập (rỗng nếu chưa biết).
pub fn account() -> String {
    state().account.clone()
}

fn client() -> Result<Client, String> {
    state().conn.as_ref().map(|c| c.client.clone()).ok_or_else(|| NEED_SIGN_IN.to_string())
}

fn err(e: InvocationError) -> String {
    match &e {
        InvocationError::Rpc(rpc) if rpc.code == 401 => NEED_SIGN_IN.to_string(),
        InvocationError::Rpc(rpc) if rpc.is("FLOOD_WAIT") || rpc.is("FLOOD_PREMIUM_WAIT") => {
            format!("Telegram yêu cầu chờ {} giây rồi thử lại", rpc.value.unwrap_or(0))
        }
        InvocationError::Rpc(rpc) => format!("Telegram báo lỗi: {}", rpc.name),
        other => format!("Không kết nối được Telegram: {other}"),
    }
}

/// Saved Messages = hội thoại với chính mình.
fn me() -> PeerRef {
    PeerRef::from(tl::enums::InputPeer::PeerSelf)
}

// ───────────────────────── Phiên đăng nhập ─────────────────────────

/// Phiên giữ trong bộ nhớ (như `MemorySession` của grammers) nhưng xuất/nhập được để cất vào kho khoá.
struct Store(Mutex<SessionData>);

#[derive(Debug)]
struct StoreError;

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("khoá phiên Telegram bị hỏng")
    }
}

impl std::error::Error for StoreError {}

impl Store {
    fn data(&self) -> Result<MutexGuard<'_, SessionData>, StoreError> {
        self.0.lock().map_err(|_| StoreError)
    }
}

impl Session for Store {
    type Error = StoreError;

    fn home_dc_id(&self) -> Result<i32, StoreError> {
        Ok(self.data()?.home_dc)
    }

    fn set_home_dc_id(&self, dc_id: i32) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async move {
            self.data()?.home_dc = dc_id;
            Ok(())
        })
    }

    fn dc_option(&self, dc_id: i32) -> Result<Option<DcOption>, StoreError> {
        Ok(self.data()?.dc_options.get(&dc_id).cloned())
    }

    fn set_dc_option(&self, dc_option: &DcOption) -> BoxFuture<'_, Result<(), StoreError>> {
        let dc_option = dc_option.clone();
        Box::pin(async move {
            self.data()?.dc_options.insert(dc_option.id, dc_option);
            Ok(())
        })
    }

    fn peer(&self, peer: PeerId) -> BoxFuture<'_, Result<Option<PeerInfo>, StoreError>> {
        Box::pin(async move { Ok(self.data()?.peer_infos.get(&peer).cloned()) })
    }

    fn cache_peer(&self, peer: PeerInfo) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async move {
            self.data()?.peer_infos.entry(peer.id()).or_insert_with(|| peer.clone()).extend_info(&peer);
            Ok(())
        })
    }

    fn updates_state(&self) -> BoxFuture<'_, Result<UpdatesState, StoreError>> {
        Box::pin(async move { Ok(self.data()?.updates_state.clone()) })
    }

    fn set_update_state(&self, update: UpdateState) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async move {
            let mut data = self.data()?;
            match update {
                UpdateState::All(s) => data.updates_state = s,
                UpdateState::Primary { pts, date, seq } => {
                    data.updates_state.pts = pts;
                    data.updates_state.date = date;
                    data.updates_state.seq = seq;
                }
                UpdateState::Secondary { qts } => data.updates_state.qts = qts,
                UpdateState::Channel { id, pts } => {
                    data.updates_state.channels.retain(|c| c.id != id);
                    data.updates_state.channels.push(ChannelState { id, pts });
                }
            }
            Ok(())
        })
    }
}

const MAGIC: &[u8] = b"KFTG1";
/// Một trung tâm dữ liệu: id (4) + IPv4 (4+2) + IPv6 (16+2) + khoá uỷ quyền (256).
const DC_LEN: usize = 4 + 6 + 18 + 256;

/// Đóng gói phiên: trung tâm dữ liệu chính và khoá uỷ quyền của từng trung tâm đã kết nối.
fn encode(data: &SessionData) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend(data.home_dc.to_le_bytes());
    let mut dcs: Vec<&DcOption> = data.dc_options.values().filter(|d| d.auth_key.is_some()).collect();
    dcs.sort_by_key(|d| d.id);
    for d in dcs {
        out.extend(d.id.to_le_bytes());
        out.extend(d.ipv4.ip().octets());
        out.extend(d.ipv4.port().to_le_bytes());
        out.extend(d.ipv6.ip().octets());
        out.extend(d.ipv6.port().to_le_bytes());
        out.extend(d.auth_key.unwrap_or([0; 256]));
    }
    out
}

fn decode(bytes: &[u8]) -> Option<SessionData> {
    let rest = bytes.strip_prefix(MAGIC)?;
    let (home, rest) = rest.split_first_chunk::<4>()?;
    if rest.len() % DC_LEN != 0 {
        return None;
    }
    let mut data = SessionData { home_dc: i32::from_le_bytes(*home), ..Default::default() };
    for c in rest.chunks_exact(DC_LEN) {
        let id = i32::from_le_bytes(c[0..4].try_into().ok()?);
        let v4 = SocketAddrV4::new(Ipv4Addr::from(<[u8; 4]>::try_from(&c[4..8]).ok()?), u16::from_le_bytes(c[8..10].try_into().ok()?));
        let v6 = SocketAddrV6::new(Ipv6Addr::from(<[u8; 16]>::try_from(&c[10..26]).ok()?), u16::from_le_bytes(c[26..28].try_into().ok()?), 0, 0);
        data.dc_options.insert(id, DcOption { id, ipv4: v4, ipv6: v6, auth_key: Some(c[28..].try_into().ok()?) });
    }
    Some(data)
}

/// Dữ liệu phiên hiện tại nếu khác bản đã cất lần trước (`None` = không cần cất lại).
pub fn export() -> Option<Vec<u8>> {
    let mut s = state();
    let bytes = encode(&*s.conn.as_ref()?.session.data().ok()?);
    if bytes == s.saved {
        return None;
    }
    s.saved = bytes.clone();
    Some(bytes)
}

/// Mở kết nối (lười: chỉ nối mạng khi có yêu cầu đầu tiên). Phải gọi trong runtime tokio.
fn connect(data: SessionData) -> Conn {
    let session = Arc::new(Store(Mutex::new(data)));
    let params = ConnectionParams { device_model: "KDE Files".into(), app_version: env!("CARGO_PKG_VERSION").into(), ..Default::default() };
    let SenderPool { runner, handle, mut updates } = SenderPool::with_configuration(session.clone(), api_id(), params);
    let updated = Arc::new(Notify::new());
    let tasks = vec![
        tokio::spawn(runner.run()),
        // Không xử lý cập nhật, nhưng phải rút hàng đợi để nó không đầy.
        tokio::spawn({
            let updated = updated.clone();
            async move {
                while updates.recv().await.is_some() {
                    updated.notify_one();
                }
            }
        }),
    ];
    Conn { client: Client::new(handle), session, updated, tasks }
}

fn signed_in(conn: Conn, name: String) {
    let mut s = state();
    s.conn = Some(conn);
    s.account = name;
    s.items.clear();
    s.password_tx = None;
    s.status = Status::SignedIn;
}

fn display_name(user: &User) -> String {
    let name = user.full_name();
    match user.username() {
        _ if !name.trim().is_empty() => name,
        Some(u) => format!("@{u}"),
        None => "Telegram".into(),
    }
}

/// Dùng lại phiên đã cất trong kho khoá. `Ok(false)` = phiên không còn hiệu lực (đã bị đăng xuất).
pub fn restore(bytes: &[u8]) -> Result<bool, String> {
    let Some(data) = decode(bytes) else {
        set_status(Status::SignedOut);
        return Ok(false);
    };
    let result = RT.block_on(async {
        let conn = connect(data);
        match conn.client.get_me().await {
            Ok(user) => Ok(Some((conn, display_name(&user)))),
            Err(InvocationError::Rpc(e)) if e.code == 401 => Ok(None),
            Err(e) => Err(err(e)),
        }
    });
    match result {
        Ok(Some((conn, name))) => {
            signed_in(conn, name);
            state().saved = bytes.to_vec();
            Ok(true)
        }
        Ok(None) => {
            set_status(Status::SignedOut);
            Ok(false)
        }
        Err(e) => {
            set_status(Status::Offline(e.clone()));
            Err(e)
        }
    }
}

// ───────────────────────── Đăng nhập bằng mã QR ─────────────────────────

/// Gửi mật khẩu hai bước mà người dùng vừa nhập cho lần đăng nhập đang chờ.
pub fn submit_password(password: String) {
    let mut s = state();
    if let Some(tx) = &s.password_tx {
        if tx.send(password).is_ok() {
            s.status = Status::Connecting;
        }
    }
}

/// Số lần đã hỏi mật khẩu hai bước (đổi giá trị = cần mở hộp nhập).
pub fn password_round() -> u32 {
    state().password_round
}

/// Cờ huỷ lần đăng nhập đang chạy (dùng chung cho mọi cửa sổ).
pub fn login_cancel() -> &'static AtomicBool {
    static CANCEL: AtomicBool = AtomicBool::new(false);
    &CANCEL
}

async fn sleep_or_cancel(d: Duration, cancel: &AtomicBool) -> Result<(), String> {
    tokio::time::sleep(d).await;
    if cancel.load(Ordering::Relaxed) { Err(CANCELLED.to_string()) } else { Ok(()) }
}

/// Ghi nhận người dùng vừa đăng nhập vào phiên (việc `Client::sign_in` tự làm với đăng nhập bằng mã).
async fn finish_qr(conn: &Conn, auth: tl::enums::auth::Authorization) -> Result<String, String> {
    let tl::enums::auth::Authorization::Authorization(auth) = auth else {
        return Err("Số điện thoại này chưa có tài khoản Telegram".into());
    };
    let user = User::from_raw(&conn.client, auth.user);
    if let Ok(Some(r)) = user.to_ref().await {
        let info = PeerInfo::User { id: user.id().bare_id_unchecked(), auth: Some(r.auth), bot: Some(user.is_bot()), is_self: Some(true) };
        let _ = conn.session.cache_peer(info).await;
    }
    Ok(display_name(&user))
}

/// Tài khoản bật xác minh hai bước: hỏi mật khẩu qua giao diện cho tới khi đúng.
async fn ask_password(conn: &Conn, cancel: &AtomicBool) -> Result<String, String> {
    let password: tl::types::account::Password = conn.client.invoke(&tl::functions::account::GetPassword {}).await.map_err(err)?.into();
    let mut token = PasswordToken::new(password);
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    state().password_tx = Some(tx);
    let mut error = None;
    loop {
        {
            let mut s = state();
            s.password_round += 1;
            s.status = Status::Password { hint: token.hint().unwrap_or("").to_string(), error: error.take() };
        }
        let password = loop {
            match rx.try_recv() {
                Ok(p) => break p,
                Err(_) => sleep_or_cancel(Duration::from_millis(150), cancel).await?,
            }
        };
        set_status(Status::Connecting);
        match conn.client.check_password(token, password.as_bytes()).await {
            Ok(user) => return Ok(display_name(&user)),
            Err(SignInError::InvalidPassword(t)) => {
                token = t;
                error = Some("Sai mật khẩu".to_string());
            }
            Err(SignInError::Other(e)) => return Err(err(e)),
            Err(e) => return Err(format!("Không đăng nhập được: {e}")),
        }
    }
}

async fn login_async(cancel: &AtomicBool) -> Result<(Conn, String), String> {
    let conn = connect(SessionData::default());
    let export = tl::functions::auth::ExportLoginToken { api_id: api_id(), api_hash: api_hash(), except_ids: Vec::new() };
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.to_string());
        }
        let mut result = conn.client.invoke(&export).await;
        // Tài khoản nằm ở trung tâm dữ liệu khác: chuyển sang đó rồi nhận phiên.
        if let Ok(tl::enums::auth::LoginToken::MigrateTo(m)) = &result {
            conn.session.set_home_dc_id(m.dc_id).await.map_err(|e| e.to_string())?;
            result = conn.client.invoke(&tl::functions::auth::ImportLoginToken { token: m.token.clone() }).await;
        }
        match result {
            Ok(tl::enums::auth::LoginToken::Success(s)) => {
                let name = finish_qr(&conn, s.authorization).await?;
                return Ok((conn, name));
            }
            Ok(tl::enums::auth::LoginToken::Token(t)) => {
                let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&t.token);
                set_status(Status::Qr(format!("tg://login?token={token}")));
                // Chờ tới khi mã được quét (máy chủ gửi cập nhật) hoặc mã hết hạn thì xin mã mới.
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
                let wait = Duration::from_secs((t.expires as i64 - now).clamp(3, 30) as u64);
                let deadline = tokio::time::Instant::now() + wait;
                while tokio::time::Instant::now() < deadline {
                    tokio::select! {
                        _ = conn.updated.notified() => break,
                        r = sleep_or_cancel(Duration::from_millis(200), cancel) => r?,
                    }
                }
            }
            Ok(tl::enums::auth::LoginToken::MigrateTo(_)) => return Err("Telegram chuyển trung tâm dữ liệu liên tục, hãy thử lại".into()),
            Err(e) if e.is("SESSION_PASSWORD_NEEDED") => {
                let name = ask_password(&conn, cancel).await?;
                return Ok((conn, name));
            }
            Err(e) => return Err(err(e)),
        }
    }
}

/// Đăng nhập bằng mã QR: cập nhật [`status`] theo từng bước (mã QR, hỏi mật khẩu…) cho giao diện
/// vẽ, và kết thúc khi đăng nhập xong, lỗi, hoặc `cancel` được bật.
pub fn login() -> Result<(), String> {
    let cancel = login_cancel();
    cancel.store(false, Ordering::Relaxed);
    set_status(Status::Connecting);
    match RT.block_on(login_async(cancel)) {
        Ok((conn, name)) => {
            signed_in(conn, name);
            Ok(())
        }
        Err(e) => {
            let mut s = state();
            s.password_tx = None;
            s.status = Status::SignedOut;
            Err(e)
        }
    }
}

/// Đăng xuất: báo Telegram huỷ phiên này rồi quên nó.
pub fn sign_out() {
    let conn = {
        let mut s = state();
        s.items.clear();
        s.account.clear();
        s.saved.clear();
        s.status = Status::SignedOut;
        s.conn.take()
    };
    if let Some(conn) = conn {
        RT.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(10), conn.client.sign_out()).await;
            drop(conn);
        });
    }
}

// ───────────────────────── Liệt kê ─────────────────────────

/// Tên file không trùng trong thư mục: thêm " (2)", " (3)"… trước phần mở rộng.
fn unique(name: &str, used: &mut HashSet<String>) -> String {
    let clean: String = name.chars().map(|c| if matches!(c, '/' | '\\') || c.is_control() { '_' } else { c }).collect();
    let clean = if matches!(clean.trim(), "" | "." | "..") { "tệp".to_string() } else { clean };
    let (stem, ext) = match clean.rfind('.') {
        Some(i) if i > 0 => clean.split_at(i),
        _ => (clean.as_str(), ""),
    };
    let mut out = clean.clone();
    let mut n = 2;
    while !used.insert(out.to_lowercase()) {
        out = format!("{stem} ({n}){ext}");
        n += 1;
    }
    out
}

fn ext_for(mime: &str) -> &'static str {
    match mime {
        "video/mp4" => ".mp4",
        "video/quicktime" => ".mov",
        "video/webm" => ".webm",
        "audio/ogg" => ".ogg",
        "audio/mpeg" => ".mp3",
        "audio/mp4" => ".m4a",
        "image/gif" => ".gif",
        "image/jpeg" => ".jpg",
        "image/png" => ".png",
        "image/webp" => ".webp",
        "application/pdf" => ".pdf",
        _ => "",
    }
}

/// (tên, kích thước) của file trong một tin nhắn; `None` nếu tin nhắn không chứa file.
fn file_of(msg: &Message) -> Option<(String, u64, Media)> {
    let media = msg.media()?;
    let (name, size) = match &media {
        Media::Document(d) => {
            let mime = d.mime_type().unwrap_or("");
            let name = match d.name() {
                Some(n) if !n.trim().is_empty() => n.to_string(),
                _ => {
                    let kind = mime.split('/').next().filter(|k| matches!(*k, "video" | "audio" | "image")).unwrap_or("file");
                    format!("{kind}_{}{}", msg.id(), ext_for(mime))
                }
            };
            (name, d.size().unwrap_or(0) as u64)
        }
        Media::Photo(p) => (format!("photo_{}.jpg", msg.id()), p.size().unwrap_or(0) as u64),
        _ => return None,
    };
    Some((name, size, media))
}

/// Mọi file trong Saved Messages (mới nhất trước).
pub fn list() -> Result<Vec<Entry>, String> {
    let client = {
        let mut s = state();
        // Lần kết nối lại trước thất bại: báo lỗi đó, lần tải lại sau sẽ thử lại.
        if let Status::Offline(e) = s.status.clone() {
            s.status = Status::Unknown;
            return Err(e);
        }
        s.conn.as_ref().map(|c| c.client.clone()).ok_or_else(|| NEED_SIGN_IN.to_string())?
    };
    use tl::enums::MessagesFilter as F;
    // Gộp các bộ lọc phía máy chủ thay vì duyệt toàn bộ lịch sử (Saved Messages có thể rất dài).
    let filters = [
        F::InputMessagesFilterDocument,
        F::InputMessagesFilterPhotoVideo,
        F::InputMessagesFilterMusic,
        F::InputMessagesFilterVoice,
        F::InputMessagesFilterRoundVideo,
        F::InputMessagesFilterGif,
    ];
    let messages = RT.block_on(async {
        let mut all: HashMap<i32, Message> = HashMap::new();
        for f in filters {
            let mut it = client.search_messages(me()).filter(f);
            while let Some(m) = it.next().await.map_err(err)? {
                all.entry(m.id()).or_insert(m);
            }
        }
        Ok::<_, String>(all)
    });
    let messages = match messages {
        Ok(m) => m,
        Err(e) => {
            if e == NEED_SIGN_IN {
                // Phiên bị thu hồi từ thiết bị khác.
                sign_out();
            }
            return Err(e);
        }
    };
    let mut sorted: Vec<&Message> = messages.values().collect();
    sorted.sort_by_key(|m| std::cmp::Reverse(m.id()));
    let dir = root();
    let db = crate::mime::db();
    let mut used = HashSet::new();
    let mut entries = Vec::new();
    let mut items = HashMap::new();
    for m in sorted {
        let Some((name, size, media)) = file_of(m) else { continue };
        let name = unique(&name, &mut used);
        let path = dir.join(&name);
        entries.push(Entry {
            key: name.to_lowercase().into_boxed_str(),
            mime: db.guess_by_name(&name).unwrap_or_else(|| db.get("application/octet-stream")),
            name: name.into(),
            path: path.clone(),
            is_dir: false,
            is_symlink: false,
            is_hidden: false,
            size,
            mtime: m.date().as_second(),
            mode: 0o100644,
            child_count: ChildCount::Unknown,
            extra: None,
        });
        items.insert(path, Item { id: m.id(), media, size });
    }
    state().items = items;
    Ok(entries)
}

// ───────────────────────── Tải về ─────────────────────────

fn cache_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    let base = base.unwrap_or_else(|| if cfg!(unix) { crate::places::home_dir().join(".cache") } else { std::env::temp_dir() });
    base.join("kde-files").join("telegram")
}

/// Tên chưa có trong `dir`: "a.txt" → "a (2).txt"…
fn free_name(dir: &Path, name: &str) -> PathBuf {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    let mut path = dir.join(name);
    let mut n = 2;
    while path.symlink_metadata().is_ok() {
        path = dir.join(format!("{stem} ({n}){ext}"));
        n += 1;
    }
    path
}

fn lookup(path: &Path) -> Result<(i32, Media, u64), String> {
    let s = state();
    let it = s.items.get(path).ok_or_else(|| "không tìm thấy trên Telegram (hãy tải lại danh sách)".to_string())?;
    Ok((it.id, it.media.clone(), it.size))
}

/// Tải một file về `dest` (qua file tạm `.part`), cộng số byte đã nhận vào `prog`.
fn download_to(client: &Client, media: &Media, dest: &Path, cancel: &AtomicBool, prog: &Progress) -> Result<(), String> {
    let part = dest.with_file_name(format!("{}.part", dest.file_name().unwrap_or_default().to_string_lossy()));
    let result = RT.block_on(async {
        let mut file = tokio::fs::File::create(&part).await.map_err(|e| e.to_string())?;
        let mut chunks = client.iter_download(media);
        while let Some(chunk) = chunks.next().await.map_err(err)? {
            if cancel.load(Ordering::Relaxed) {
                return Err(CANCELLED.to_string());
            }
            file.write_all(&chunk).await.map_err(|e| e.to_string())?;
            prog.done_bytes.fetch_add(chunk.len() as u64, Ordering::Relaxed);
        }
        file.flush().await.map_err(|e| e.to_string())
    });
    match result.and_then(|()| std::fs::rename(&part, dest).map_err(|e| e.to_string())) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            Err(e)
        }
    }
}

/// Tải các file trên Telegram drive về thư mục cục bộ `dest` (không ghi đè: trùng tên thì thêm số).
/// Trả về (các file đã tạo, lỗi).
pub fn download(paths: &[PathBuf], dest: &Path, cancel: &AtomicBool, prog: &Progress) -> (Vec<PathBuf>, Vec<String>) {
    let client = match client() {
        Ok(c) => c,
        Err(e) => return (Vec::new(), vec![e]),
    };
    let found: Vec<(&PathBuf, Result<(i32, Media, u64), String>)> = paths.iter().map(|p| (p, lookup(p))).collect();
    prog.total_files.store(found.len() as u64, Ordering::Relaxed);
    prog.total_bytes.store(found.iter().filter_map(|(_, r)| r.as_ref().ok()).map(|r| r.2).sum(), Ordering::Relaxed);
    let (mut created, mut errs) = (Vec::new(), Vec::new());
    for (path, item) in found {
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        if let Ok(mut cur) = prog.current.lock() {
            *cur = name.clone();
        }
        let target = free_name(dest, &name);
        match item.and_then(|(_, media, _)| download_to(&client, &media, &target, cancel, prog)) {
            Ok(()) => {
                created.push(target);
                prog.done_files.fetch_add(1, Ordering::Relaxed);
            }
            Err(e) if e == CANCELLED => {
                errs.push(e);
                break;
            }
            Err(e) => errs.push(format!("{name}: {e}")),
        }
    }
    (created, errs)
}

/// Tải một file về bộ nhớ đệm để mở bằng ứng dụng mặc định; đã có sẵn (đúng kích thước) thì dùng lại.
pub fn fetch_cached(path: &Path, cancel: &AtomicBool, prog: &Progress) -> Result<PathBuf, String> {
    let (id, media, size) = lookup(path)?;
    let dir = cache_dir().join(id.to_string());
    let dest = dir.join(path.file_name().ok_or("tên không hợp lệ")?);
    if dest.metadata().is_ok_and(|m| m.len() == size && size > 0) {
        return Ok(dest);
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    prog.total_files.store(1, Ordering::Relaxed);
    prog.total_bytes.store(size, Ordering::Relaxed);
    download_to(&client()?, &media, &dest, cancel, prog)?;
    Ok(dest)
}

// ───────────────────────── Tải lên ─────────────────────────

/// Đọc file và đếm số byte đã gửi; bật `cancel` thì dừng bằng lỗi đọc.
struct Counting<'a> {
    file: tokio::fs::File,
    cancel: &'a AtomicBool,
    prog: &'a Progress,
}

impl AsyncRead for Counting<'_> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        if self.cancel.load(Ordering::Relaxed) {
            return Poll::Ready(Err(std::io::Error::other(CANCELLED)));
        }
        let before = buf.filled().len();
        let poll = Pin::new(&mut self.file).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &poll {
            self.prog.done_bytes.fetch_add((buf.filled().len() - before) as u64, Ordering::Relaxed);
        }
        poll
    }
}

/// Các file cần tải lên: thư mục được mở ra thành các file bên trong (Saved Messages không có thư mục).
fn expand(p: &Path, out: &mut Vec<(PathBuf, u64)>) {
    match std::fs::metadata(p) {
        Ok(md) if md.is_dir() => {
            let mut children: Vec<PathBuf> = std::fs::read_dir(p)
                .map(|rd| rd.flatten().map(|e| e.path()).filter(|c| !(c.is_dir() && c.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()))).collect())
                .unwrap_or_default();
            children.sort();
            children.iter().for_each(|c| expand(c, out));
        }
        Ok(md) => out.push((p.to_path_buf(), md.len())),
        Err(_) => {}
    }
}

/// Gửi các file cục bộ vào Saved Messages (dạng tài liệu, giữ nguyên tên). Trả về (số file đã tải, lỗi).
pub fn upload(sources: &[PathBuf], cancel: &AtomicBool, prog: &Progress) -> (usize, Vec<String>) {
    let client = match client() {
        Ok(c) => c,
        Err(e) => return (0, vec![e]),
    };
    let mut files = Vec::new();
    sources.iter().for_each(|s| expand(s, &mut files));
    prog.total_files.store(files.len() as u64, Ordering::Relaxed);
    prog.total_bytes.store(files.iter().map(|f| f.1).sum(), Ordering::Relaxed);
    let (mut done, mut errs) = (0, Vec::new());
    for (path, size) in files {
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        if let Ok(mut cur) = prog.current.lock() {
            *cur = name.clone();
        }
        let result = if size == 0 {
            Err("Telegram không nhận file rỗng".to_string())
        } else {
            RT.block_on(async {
                let file = tokio::fs::File::open(&path).await.map_err(|e| e.to_string())?;
                let mut reader = Counting { file, cancel, prog };
                let uploaded = client.upload_stream(&mut reader, size as usize, name.clone()).await.map_err(|e| {
                    if cancel.load(Ordering::Relaxed) { CANCELLED.to_string() } else { format!("không tải lên được: {e}") }
                })?;
                client.send_message(me(), InputMessage::new().document(uploaded)).await.map(|_| ()).map_err(err)
            })
        };
        match result {
            Ok(()) => {
                done += 1;
                prog.done_files.fetch_add(1, Ordering::Relaxed);
            }
            Err(e) if e == CANCELLED => {
                errs.push(e);
                break;
            }
            Err(e) => errs.push(format!("{name}: {e}")),
        }
    }
    (done, errs)
}

// ───────────────────────── Xoá ─────────────────────────

/// Xoá các file (xoá tin nhắn chứa chúng khỏi Saved Messages — không khôi phục được).
pub fn remove(paths: &[PathBuf]) -> (usize, Vec<String>) {
    let client = match client() {
        Ok(c) => c,
        Err(e) => return (0, vec![e]),
    };
    let ids: Vec<i32> = {
        let s = state();
        paths.iter().filter_map(|p| s.items.get(p).map(|it| it.id)).collect()
    };
    let mut errs = Vec::new();
    if ids.len() < paths.len() {
        errs.push(format!("{} mục không tìm thấy trên Telegram (hãy tải lại danh sách)", paths.len() - ids.len()));
    }
    if ids.is_empty() {
        return (0, errs);
    }
    match RT.block_on(client.delete_messages(me(), &ids)) {
        Ok(_) => {
            state().items.retain(|p, _| !paths.contains(p));
            (ids.len(), errs)
        }
        Err(e) => {
            errs.push(err(e));
            (0, errs)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_credentials_decode() {
        assert_eq!(api_id(), 1948209);
        let h = api_hash();
        assert!(h.len() == 32 && h.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(h.starts_with("828d") && h.ends_with("962d"));
    }

    /// Nối tới Telegram thật và xin mã QR đăng nhập (không đăng nhập): `cargo test live_qr -- --ignored`.
    #[test]
    #[ignore]
    fn live_qr_token() {
        let worker = std::thread::spawn(login);
        let started = std::time::Instant::now();
        let url = loop {
            match status() {
                Status::Qr(url) => break url,
                s if started.elapsed() > Duration::from_secs(40) => panic!("không nhận được mã QR, trạng thái: {s:?}"),
                _ => std::thread::sleep(Duration::from_millis(100)),
            }
        };
        println!("QR sau {:?}: {} ký tự", started.elapsed(), url.len());
        assert!(url.starts_with("tg://login?token=") && url.len() > 40);
        assert!(qrcodegen::QrCode::encode_text(&url, qrcodegen::QrCodeEcc::Medium).is_ok());
        login_cancel().store(true, Ordering::Relaxed);
        assert_eq!(worker.join().unwrap(), Err(CANCELLED.to_string()));
        assert_eq!(status(), Status::SignedOut);
        assert_eq!(list().err().as_deref(), Some(NEED_SIGN_IN));
    }

    #[test]
    fn session_roundtrip() {
        let mut data = SessionData { home_dc: 5, ..Default::default() };
        let dc = data.dc_options.get_mut(&5).expect("DC 5");
        dc.auth_key = Some([7; 256]);
        let (v4, v6) = (dc.ipv4, dc.ipv6);
        let bytes = encode(&data);
        assert_eq!(bytes.len(), MAGIC.len() + 4 + DC_LEN);
        let back = decode(&bytes).unwrap();
        assert_eq!(back.home_dc, 5);
        let dc = &back.dc_options[&5];
        assert_eq!((dc.ipv4, dc.ipv6.ip(), dc.auth_key), (v4, v6.ip(), Some([7; 256])));
        // Các trung tâm khác vẫn có địa chỉ mặc định nhưng chưa có khoá.
        assert!(back.dc_options.len() > 1 && back.dc_options.values().filter(|d| d.auth_key.is_some()).count() == 1);
        assert!(decode(b"rac").is_none() && decode(&bytes[..bytes.len() - 1]).is_none());
    }

    #[test]
    fn names() {
        let mut used = HashSet::new();
        assert_eq!(unique("a.txt", &mut used), "a.txt");
        assert_eq!(unique("A.txt", &mut used), "A (2).txt");
        assert_eq!(unique("a/b", &mut used), "a_b");
        assert_eq!(unique("", &mut used), "tệp");
        assert_eq!(unique(".bashrc", &mut used), ".bashrc");
        assert_eq!(unique(".bashrc", &mut used), ".bashrc (2)");
        let dir = std::env::temp_dir().join(format!("kde-files-tg-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("x.tar.gz"), "1").unwrap();
        assert_eq!(free_name(&dir, "x.tar.gz"), dir.join("x.tar (2).gz"));
        assert_eq!(free_name(&dir, "y"), dir.join("y"));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(is_path(&root().join("a")) && !is_path(Path::new("/home")));
    }
}
