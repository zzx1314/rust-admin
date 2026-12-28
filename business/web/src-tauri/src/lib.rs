//! RoboDog OPS 业务平台桌面端外壳（Tauri 2）。
//!
//! 业务逻辑与界面全部复用浏览器控制台前端（`../src`），这里只做最小化的原生壳：
//! - 创建主窗口（与浏览器一致的尺寸区间，页面标题同步到窗口标题）；
//! - 允许 `<a download>`（导出 CSV / 导入模板 / 录像）落系统下载目录；
//! - 放行本应用的麦克风权限（设备管理 → 设备抽屉 → 电话（对讲）），其余权限走平台默认；
//! - Windows：钉住随包平台自签证书（不用改系统信任库也能连生产 3443）。

use tauri::webview::{
    DownloadEvent, PermissionKind, PermissionResponse, WebviewWindowBuilder,
};
use tauri::WebviewUrl;

/// 返回外壳版本（前端「关于 / 排障」可展示）
#[tauri::command]
fn app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// Windows（WebView2）：信任随包平台自签证书，避免用户必须先手动改 Windows 证书库。
///
/// 只对证书内容与 `certs/robodog-platform-ca.pem` 完全一致（去空白 / 换行归一）的请求
/// 返回 AlwaysAllow；其它证书错误仍按 WebView2 默认处理（不会变成忽略所有 TLS 错误）。
/// 平台重新生成 `tls/server.crt` 后需要同步更新证书并重打安装包（与 Android 钉证书同口径）。
#[cfg(windows)]
fn allow_pinned_platform_certificate(window: &tauri::WebviewWindow) {
    use webview2_com::Microsoft::Web::WebView2::Win32::*;
    use webview2_com::{take_pwstr, ServerCertificateErrorDetectedEventHandler};
    use windows_core::{Interface, PWSTR};

    const PLATFORM_CERT_PEM: &str = include_str!("../../certs/robodog-platform-ca.pem");
    let expected = PLATFORM_CERT_PEM.replace('\r', "").trim().to_string();

    let _ = window.with_webview(move |webview| {
        let controller = webview.controller();
        let Ok(core) = (unsafe { controller.CoreWebView2() }) else {
            return;
        };
        let Ok(core14) = core.cast::<ICoreWebView2_14>() else {
            return;
        };
        unsafe {
            let mut token = 0i64;
            let handler = ServerCertificateErrorDetectedEventHandler::create(Box::new(
                move |_sender, args| {
                    let Some(args) = args else { return Ok(()) };
                    let Ok(cert) = args.ServerCertificate() else {
                        return Ok(());
                    };
                    let mut pem_ptr = PWSTR::null();
                    if cert.ToPemEncoding(&mut pem_ptr).is_ok() && !pem_ptr.is_null() {
                        let pem = take_pwstr(pem_ptr).replace('\r', "");
                        if pem.trim() == expected {
                            args.SetAction(
                                COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_ALWAYS_ALLOW,
                            )?;
                        }
                    }
                    Ok(())
                },
            ));
            let _ = core14.add_ServerCertificateErrorDetected(&handler, &mut token);
        }
    });
}

pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![app_version])
        .setup(|app| {
            let _window =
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

            #[cfg(windows)]
            allow_pinned_platform_certificate(&_window);

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running RoboDog OPS desktop app");
}
