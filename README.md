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
  <img alt="Windows" src="https://img.shields.io/badge/Windows-x64-3d3d44?labelColor=232326&logo=windows11&logoColor=white">
  <img alt="macOS" src="https://img.shields.io/badge/macOS-Intel_%7C_Apple_Silicon-3d3d44?labelColor=232326&logo=apple&logoColor=white">
  <a href="LICENSE"><img alt="Giấy phép MIT" src="https://img.shields.io/badge/gi%E1%BA%A5y_ph%C3%A9p-MIT-3daee9?labelColor=232326"></a>
</p>

<p align="center">
  <img alt="Cửa sổ KDE Files" src="docs/readme/main.png" width="100%">
</p>

## Hiệu năng

<img alt="Biểu đồ so sánh hiệu năng với Nautilus và COSMIC Files" src="docs/readme/benchmark.png" width="100%">

| | KDE Files | Nautilus 46.4 | COSMIC Files 1.6 |
|---|--:|--:|--:|
| Mở thư mục 100.000 file | **0,52 s** | 5,78 s | 11,17 s |
| … khi KDE Files đang chạy nền (`--set-default`) | **0,28 s** | | |
| CPU khi mở thư mục đó | **0,57 s** | 4,78 s | 11,26 s |
| RAM khi mở thư mục đó | **196 MB** | ~400 MB | 324 MB |
| Sao chép 20.000 file × 4 KiB | **0,29 s** | 1,37 s | |
| Sao chép 200 file × 1 MiB | **0,021 s** | 0,064 s | |

## Tính năng

- **Giao diện Dolphin:** 3 chế độ xem (Biểu tượng, Thu gọn, Chi tiết), zoom bằng <kbd>Ctrl</kbd>+cuộn chuột, breadcrumb, nhiều thẻ, chia đôi khung, giao diện flat sáng/tối với font Inter và bộ icon riêng.
- **Panel Địa điểm:** thư mục người dùng, Thùng rác, ổ đĩa kèm thanh mức sử dụng, đánh dấu, mục Thẻ.
- **Thao tác file:** cắt/sao chép/dán (dán qua lại với Dolphin, Nautilus), đổi tên tại chỗ, đổi tên hàng loạt (tìm/thay hoặc mẫu đánh số), Thùng rác, hoàn tác / làm lại, chọn cách xử lý trùng tên cho từng file, kéo-thả (cả sang ứng dụng khác: trình duyệt, Telegram, VS Code… trên X11), tìm kiếm (không dấu, trong nội dung file, lọc theo loại / ngày / cỡ), lọc.
- **Git:** biểu tượng trạng thái trên file, nhánh ở thanh trạng thái, commit/push/pull/diff/log và clone kho mới ngay trong menu chuột phải.
- **Nén / giải nén:** ZIP, TAR.GZ, TAR.XZ, TAR.ZST, 7Z.
- **Gán thẻ:** dùng chung thẻ với Dolphin.
- **Chia sẻ:** Email, Telegram, KDE Connect, Bluetooth.
- **Thuộc tính:** xem và sửa phân quyền (đọc/ghi/chạy cho chủ sở hữu, nhóm, người khác; áp dụng cả thư mục con).
- **Xem nhanh:** nhấn phím cách để xem ảnh / văn bản, mũi tên để chuyển file.
- **Ổ đĩa & mạng:** gắn phân vùng chưa mount, kết nối máy chủ SFTP / SMB / FTP / WebDAV, phân tích dung lượng thư mục.
- **Telegram drive:** dùng "Saved Messages" của Telegram làm ổ lưu trữ đám mây — đăng nhập bằng mã QR, xem mọi file, tải lên, tải về, mở và xoá. Xem [Telegram drive](#telegram-drive).
- **Tự cập nhật:** mỗi ngày hỏi GitHub một lần lúc mở ứng dụng; có bản mới thì hiện nút "Cập nhật" ở thanh trạng thái, bấm để tải, cài và khởi động lại (tắt được ở ☰ → Công cụ; kiểm tra bằng dòng lệnh: `kde-files --check-update`).
- **Khác:** mở bằng ứng dụng và đặt ứng dụng mặc định, mở Terminal, thumbnail ảnh, panel Thông tin.

<p align="center">
  <img alt="Menu chuột phải của KDE Files trên một thư mục: mở trong thẻ mới, cắt, sao chép, đổi tên, xem nhanh, phân tích dung lượng, thùng rác, gán thẻ, nén, chia sẻ, thuộc tính" src="docs/readme/context-menu.png" width="100%">
</p>

## Cài đặt

Tải bản mới nhất ở [Releases](https://github.com/sonnam0904/KDE-Files/releases/latest):

| Hệ điều hành | Gói |
|---|---|
| Ubuntu / Debian | `kde-files_<phiên bản>_amd64.deb` → `sudo apt install ./kde-files_*.deb` |
| Fedora / openSUSE | `kde-files-<phiên bản>-1.x86_64.rpm` → `sudo dnf install ./kde-files-*.rpm` |
| Windows | `kde-files-<phiên bản>-windows-x86_64.zip` (giải nén, chạy `kde-files.exe`) |
| macOS (Intel + Apple Silicon) | `kde-files-<phiên bản>-macos-universal.dmg` |

KDE Files được thiết kế cho Linux. Bản Windows/macOS chạy được nhưng thiếu một số tính năng (thẻ trên Windows, danh sách ổ đĩa, clipboard file) icon ứng dụng trong menu "Mở bằng" lấy từ icon theme hệ thống.

Build từ mã nguồn:

```bash
cargo build --release
install -Dm755 target/release/kde-files ~/.local/bin/kde-files
cp -r assets/icons/hicolor ~/.local/share/icons/
install -Dm644 assets/kde-files.desktop ~/.local/share/applications/kde-files.desktop
```

## Đặt làm trình quản lý file mặc định (Linux)

Sau khi cài, chạy một lệnh (hoặc chọn **☰ → Đặt làm trình quản lý file mặc định**):

```bash
kde-files --set-default
```

Lệnh này, cho riêng người dùng hiện tại:

- mở mọi thư mục bằng KDE Files (thay Files/Nautilus, Dolphin…);
- nhận **"Mở thư mục chứa" / "Show in folder"** từ Firefox, Chrome, VS Code…;
- chạy nền từ lúc đăng nhập để thư mục mở gần như tức thì;
- trên GNOME/Ubuntu: thay "Files" trên Dock bằng KDE Files. Môi trường khác: tự ghim vào thanh tác vụ.

Nếu Nautilus đang chạy, nó vẫn giữ "Mở thư mục chứa" tới khi thoát — chạy `nautilus -q` (đóng các cửa sổ Nautilus) hoặc đăng nhập lại.
Chế độ chạy nền cần phiên X11; trên Wayland mọi thứ khác vẫn hoạt động.

Hoàn tác (khôi phục đúng thiết lập trước đó): `kde-files --unset-default`. Thoát hẳn tiến trình chạy nền: `kde-files --quit`; khởi động lại (vd. sau khi tự build bản mới): `kde-files --restart`.

## Telegram drive

Telegram cho mỗi tài khoản lưu file không giới hạn tổng dung lượng trong hội thoại *Saved Messages* ("Tin nhắn đã lưu"). **Telegram drive** biến hội thoại đó thành một ổ lưu trữ đám mây nằm ngay ở thanh bên của KDE Files: file bạn từng gửi cho chính mình hiện ra như một thư mục, kéo-thả để tải lên, bấm đúp để mở — không cần cài thêm ứng dụng hay đăng ký dịch vụ nào khác. File tải lên từ KDE Files cũng xem được ngay trong Telegram trên điện thoại và mọi thiết bị khác của bạn.

**Bắt đầu:** chọn **Telegram drive** ở thanh bên rồi bấm **Đăng nhập bằng mã QR**. Trên điện thoại mở Telegram → *Cài đặt* → *Thiết bị* → *Liên kết thiết bị* và quét mã. Tài khoản bật xác minh hai bước sẽ được hỏi thêm mật khẩu. Lần mở sau không phải đăng nhập lại.

- **Nội dung:** mọi file trong hội thoại *Saved Messages* (tài liệu, ảnh, video, nhạc, ghi âm) hiện thành một danh sách phẳng, mới nhất trước.
- **Tải lên:** kéo-thả, dán, hoặc chuột phải → *Tải file lên…* / *Tải thư mục lên…*. File giữ nguyên tên; tải một thư mục lên sẽ đưa các file bên trong nó lên.
- **Tải về / mở:** bấm đúp để mở bằng ứng dụng mặc định; chuột phải → *Tải về…*, hoặc kéo file sang một thư mục khác.
- **Xoá:** `Del` xoá file khỏi Saved Messages (có hỏi xác nhận; Telegram không có thùng rác).
- **Bảo mật:** phiên đăng nhập được mã hoá và lưu an toàn trên máy của bạn. Đăng xuất bằng chuột phải vào **Telegram drive** ở thanh bên.
- **Giới hạn:** theo Telegram, mỗi file tối đa 2 GB (4 GB với Premium) và không nhận file rỗng; chưa đổi tên file hay tạo thư mục.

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

[Dolphin](https://apps.kde.org/dolphin/) và KDE cho thiết kế; [Zed](https://zed.dev) cho GPUI; font [Inter](https://rsms.me/inter/) (OFL) và icon [Lucide](https://lucide.dev) (ISC). Dự án độc lập, không thuộc KDE.

## Giấy phép

[MIT](LICENSE) © 2026 sonnam0904
