<p align="center">
  <img alt="KDE Files: trình quản lý file phong cách Dolphin viết bằng Rust + GPUI" src="docs/readme/cover.png" width="100%">
</p>

<p align="center">
  <b>Trình quản lý file không bắt bạn chờ.</b><br>
  Giao diện và phím tắt của Dolphin, viết bằng Rust + GPUI.
</p>


<p align="center">
  <img alt="Rust" src="https://img.shields.io/badge/Rust-2024-3d3d44?labelColor=232326&logo=rust&logoColor=white">
  <img alt="GPUI" src="https://img.shields.io/badge/GPUI-0.2.2-3d3d44?labelColor=232326">
  <img alt="Linux" src="https://img.shields.io/badge/Linux-X11_%7C_Wayland-3d3d44?labelColor=232326&logo=linux&logoColor=white">
</p>

<p align="center">
  <img alt="Cửa sổ KDE Files" src="docs/readme/main.png" width="100%">
</p>

## Hiệu năng

<img alt="Biểu đồ so sánh hiệu năng với Nautilus và COSMIC Files" src="docs/readme/benchmark.png" width="100%">

| | KDE Files | Nautilus 46.4 | COSMIC Files 1.6 |
|---|--:|--:|--:|
| Mở thư mục 100.000 file | **1,31 s** | 5,78 s | 11,17 s |
| CPU khi mở thư mục đó | **0,98 s** | 4,78 s | 11,26 s |
| RAM khi mở thư mục đó | **292 MB** | ~400 MB | 324 MB |
| Sao chép 20.000 file × 4 KiB | **0,29 s** | 1,37 s | |
| Sao chép 200 file × 1 MiB | **0,021 s** | 0,064 s | |

## Tính năng

- **Giao diện Dolphin:** 3 chế độ xem (Biểu tượng, Thu gọn, Chi tiết), zoom bằng <kbd>Ctrl</kbd>+cuộn chuột, breadcrumb, nhiều thẻ, chia đôi khung, bảng màu Breeze sáng/tối.
- **Panel Địa điểm:** thư mục người dùng, Thùng rác, ổ đĩa kèm thanh mức sử dụng, đánh dấu, mục Thẻ.
- **Thao tác file:** cắt/sao chép/dán (dán qua lại với Dolphin, Nautilus), đổi tên tại chỗ, Thùng rác, hoàn tác, kéo-thả, tìm kiếm, lọc.
- **Git:** biểu tượng trạng thái trên file, nhánh ở thanh trạng thái, commit/push/pull/diff/log ngay trong menu chuột phải.
- **Nén / giải nén:** ZIP, TAR.GZ, TAR.XZ, TAR.ZST, 7Z.
- **Gán thẻ:** dùng chung thẻ với Dolphin.
- **Chia sẻ:** Email, Telegram, KDE Connect, Bluetooth.
- **Khác:** mở bằng ứng dụng, mở Terminal, thumbnail ảnh, panel Thông tin, Thuộc tính.

## Cài đặt

```bash
cargo build --release
install -Dm755 target/release/kde-files ~/.local/bin/kde-files
cp -r assets/icons/hicolor ~/.local/share/icons/
install -Dm644 assets/kde-files.desktop ~/.local/share/applications/kde-files.desktop
```

Chạy `kde-files` hoặc `kde-files <thư mục>`. Cần icon theme Breeze và `shared-mime-info` (có sẵn trên hầu hết distro).

## Phím tắt

| Phím | Hành động | Phím | Hành động |
|---|---|---|---|
| <kbd>Alt</kbd>+<kbd>←</kbd>/<kbd>→</kbd> | Lùi/Tiến | <kbd>Alt</kbd>+<kbd>↑</kbd> | Thư mục cha |
| <kbd>Ctrl</kbd>+<kbd>1</kbd>/<kbd>2</kbd>/<kbd>3</kbd> | Đổi chế độ xem | <kbd>Ctrl</kbd>+<kbd>+</kbd>/<kbd>−</kbd> | Zoom |
| <kbd>Ctrl</kbd>+<kbd>T</kbd>/<kbd>W</kbd> | Mở/đóng thẻ | <kbd>F3</kbd> | Chia đôi |
| <kbd>Ctrl</kbd>+<kbd>F</kbd> | Tìm kiếm | <kbd>F2</kbd> | Đổi tên |
| <kbd>Ctrl</kbd>+<kbd>H</kbd> | Hiện file ẩn | <kbd>Ctrl</kbd>+<kbd>Z</kbd> | Hoàn tác |
| <kbd>Del</kbd> | Thùng rác | <kbd>Alt</kbd>+<kbd>Enter</kbd> | Thuộc tính |

## Cảm ơn

[Dolphin](https://apps.kde.org/dolphin/) và KDE cho thiết kế, icon Breeze; [Zed](https://zed.dev) cho GPUI. Dự án độc lập, không thuộc KDE.
