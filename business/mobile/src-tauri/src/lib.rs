//! RoboDog OPS 移动端外壳（Tauri 2）。
//!
//! 业务逻辑全部在前端（Vue 3，`../src`）；这里只做最小化的原生壳：
//! 注册一个版本查询命令，并为 Android / iOS 提供 `mobile_entry_point` 入口。

/// 返回外壳版本（前端「关于 / 排障」可展示）
#[tauri::command]
fn app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![app_version])
        .run(tauri::generate_context!())
        .expect("error while running RoboDog OPS mobile app");
}
