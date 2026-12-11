//! Bộ nhớ đệm ảnh thu nhỏ (preview). Chỉ tạo cho mục đang hiển thị, giải mã trên luồng nền
//! với số tác vụ đồng thời giới hạn, hàng đợi LIFO (ưu tiên vùng vừa cuộn tới),
//! và giải phóng texture GPU khi vượt giới hạn.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{App, Global, RenderImage};
use image::Frame;
use smallvec::smallvec;

const MAX_CACHED: usize = 800;
const MAX_INFLIGHT: usize = 4;
const MAX_QUEUE: usize = 300;
const THUMB_SIZE: u32 = 256;
const MAX_FILE_SIZE: u64 = 80 * 1024 * 1024;

enum State {
    Queued,
    Loading,
    Ready(Arc<RenderImage>),
    Failed,
}

#[derive(Default)]
pub struct Thumbs {
    map: HashMap<PathBuf, (i64, State)>,
    order: VecDeque<PathBuf>,
    queue: Vec<PathBuf>,
    inflight: usize,
}

impl Global for Thumbs {}

pub fn init(cx: &mut App) {
    cx.set_global(Thumbs::default());
}

/// Bỏ toàn bộ thumbnail đã tạo / đang chờ (khi cửa sổ cuối được ẩn để chạy nền).
pub fn clear(cx: &mut App) {
    let t = cx.global_mut::<Thumbs>();
    t.map.clear();
    t.order.clear();
    t.queue.clear();
}

/// Lấy thumbnail nếu đã có; nếu chưa thì xếp hàng tạo (trả None).
pub fn get(path: &Path, mtime: i64, size: u64, cx: &mut App) -> Option<Arc<RenderImage>> {
    if size > MAX_FILE_SIZE {
        return None;
    }
    let t = cx.global_mut::<Thumbs>();
    match t.map.get(path) {
        Some((m, State::Ready(img))) if *m == mtime => return Some(img.clone()),
        Some((m, _)) if *m == mtime => {
            // Đang chờ: đẩy lên đầu hàng đợi để ưu tiên.
            if let Some(pos) = t.queue.iter().position(|p| p == path) {
                let p = t.queue.remove(pos);
                t.queue.push(p);
            }
            return None;
        }
        _ => {}
    }
    t.map.insert(path.to_path_buf(), (mtime, State::Queued));
    t.queue.push(path.to_path_buf());
    if t.queue.len() > MAX_QUEUE {
        let old = t.queue.remove(0);
        t.map.remove(&old);
    }
    pump(cx);
    None
}

fn pump(cx: &mut App) {
    loop {
        let t = cx.global_mut::<Thumbs>();
        if t.inflight >= MAX_INFLIGHT {
            return;
        }
        let Some(path) = t.queue.pop() else { return };
        let Some(entry) = t.map.get_mut(&path) else { continue };
        entry.1 = State::Loading;
        t.inflight += 1;
        let task = cx.background_executor().spawn({
            let path = path.clone();
            async move { decode(&path) }
        });
        cx.spawn(async move |cx| {
            let result = task.await;
            let _ = cx.update(|cx| {
                let mut evicted = Vec::new();
                {
                    let t = cx.global_mut::<Thumbs>();
                    t.inflight -= 1;
                    if let Some(e) = t.map.get_mut(&path) {
                        e.1 = match result {
                            Some(img) => State::Ready(img),
                            None => State::Failed,
                        };
                        if matches!(e.1, State::Ready(_)) {
                            t.order.push_back(path.clone());
                        }
                    }
                    while t.order.len() > MAX_CACHED {
                        if let Some(old) = t.order.pop_front() {
                            if let Some((_, State::Ready(img))) = t.map.remove(&old) {
                                evicted.push(img);
                            }
                        }
                    }
                }
                for img in evicted {
                    cx.drop_image(img, None);
                }
                pump(cx);
                cx.refresh_windows();
            });
        })
        .detach();
    }
}

fn decode(path: &Path) -> Option<Arc<RenderImage>> {
    let reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let img = reader.decode().ok()?;
    let thumb = if img.width() > THUMB_SIZE || img.height() > THUMB_SIZE {
        img.thumbnail(THUMB_SIZE, THUMB_SIZE)
    } else {
        img
    };
    let mut rgba = thumb.into_rgba8();
    // GPUI dùng thứ tự BGRA.
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(smallvec![Frame::new(rgba)])))
}

/// Loại MIME hỗ trợ tạo thumbnail bằng crate `image`.
pub fn supported(mime: &str) -> bool {
    matches!(
        mime,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/bmp" | "image/x-icon"
            | "image/vnd.microsoft.icon" | "image/tiff" | "image/x-bmp"
    )
}
