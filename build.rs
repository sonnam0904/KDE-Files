//! Gắn icon + thông tin phiên bản vào kde-files.exe khi build cho Windows.
fn main() {
    println!("cargo:rerun-if-changed=assets/kde-files.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/kde-files.ico").set("ProductName", "KDE Files").set("FileDescription", "KDE Files");
        // Cross-compile thiếu windres/rc.exe thì bỏ qua (exe vẫn chạy, chỉ thiếu icon).
        if let Err(e) = res.compile() {
            println!("cargo:warning=Không gắn được icon Windows: {e}");
        }
    }
}
