//! RoboDog OPS 业务平台桌面端外壳（Tauri 2）。
//!
//! 业务逻辑与界面全部复用浏览器控制台前端（`../src`），这里只做最小化的原生壳：
//! - 创建主窗口（与浏览器一致的尺寸区间，页面标题同步到窗口标题）；
//! - 允许 `<a download>`（导出 CSV / 导入模板 / 录像）落系统下载目录；
//! - 放行本应用的麦克风权限（计划管理 → 网页对讲），其余权限走平台默认。

use tauri::webview::{
    DownloadEvent, PermissionKind, PermissionResponse, WebviewWindowBuilder,
};
use tauri::WebviewUrl;

/// 返回外壳版本（前端「关于 / 排障」可展示）
#[tauri::command]
fn app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![app_version])
        .setup(|app| {
            WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("机器狗巡检业务平台 · RoboDog OPS")
                .inner_size(1440.0, 900.0)
                .min_inner_size(1080.0, 720.0)
                .center()
                // 与浏览器一致：路由切换时把页面标题同步到窗口标题
                .on_document_title_changed(|window, title| {
                    if !title.is_empty() {
                        let _ = window.set_title(&title);
                    }
                })
                // 网页对讲（`usePhoneCall`）需要麦克风；Linux WebKitGTK 默认拒绝权限请求，
                // Windows WebView2 / macOS WKWebView 走同一回调，不放开会卡在 getUserMedia
                .on_permission_request(|_webview, kind| match kind {
                    PermissionKind::Microphone => PermissionResponse::Allow,
                    _ => PermissionResponse::Default,
                })
                // 与浏览器一致：下载落到系统「下载」目录（wry 自动对重名文件追加编号）
                .on_download(|_webview, event| {
                    if let DownloadEvent::Finished {
                        success: false,
                        url,
                        ..
                    } = event
                    {
                        eprintln!("[robodog-desktop] 下载失败: {url}");
                    }
                    true
                })
                .build()?;

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running RoboDog OPS desktop app");
}
