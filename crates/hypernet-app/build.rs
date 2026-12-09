fn main() {
    // 前端产物在编译期被嵌入二进制，dist 变化必须触发重新编译，
    // 否则改了 UI 却看不到效果（cargo 只监视 tauri.conf.json / capabilities）。
    println!("cargo:rerun-if-changed=ui/dist");
    println!("cargo:rerun-if-changed=ui/dist/index.html");
    println!("cargo:rerun-if-changed=ui/dist/assets");
    tauri_build::build()
}
