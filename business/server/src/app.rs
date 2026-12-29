use crate::alert::notify::Notifier;
use crate::core::auth::{list_accounts, login_handler, me_handler, refresh_handler, require_auth};
use crate::core::config::Config;
use crate::core::error::ApiResponse;
use crate::device::gateway;
use crate::device::gateway::DeviceConnections;
use crate::handlers::{
    ai_label_memory, ai_scenes, alerts, dashboard, devices, ingest, maps, media, notifications,
    parks, routes, schedules, service, settings, tasks, teleop, workorders, zones,
};
use crate::media::backpack;
use crate::media::phone_audio;
use crate::media::video::{self, VideoHub};
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::HeaderValue;
use axum::http::{Method, StatusCode, header};
use axum::middleware::{Next, from_fn, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;

/// 地图包上传上限。
///
/// 本体地图目录打包后常见 10~50MB（`map.pcd` 27MB、`map.pgm` 1MB、`map.txt`…），
/// axum 默认 2MB 会让真实设备回传直接 400（`Error parsing multipart/form-data`）。
const MAP_UPLOAD_LIMIT: usize = 256 * 1024 * 1024;

/// 媒体回传请求体上限。
///
/// 客户端按「每包 8 张 / 8MB」打 zip，上限留到 64MB + multipart 开销
/// （中台 `MEDIA_ZIP_MAX_BYTES` 同值）；单张模式仍按 8MB 在 handler 里卡。
const MEDIA_UPLOAD_LIMIT: usize = 64 * 1024 * 1024 + 128 * 1024;

#[derive(Clone)]
pub struct AppState {
    pub db: SqlitePool,
    pub config: Arc<Config>,
    pub device_connections: DeviceConnections,
    /// 「指令真正执行结果」的等待表：客户端 `command_result` 按 requestId 唤醒
    pub command_results: gateway::CommandResultWaiters,
    /// 实时视频中继房间（设备 → 浏览器）
    pub video_hub: VideoHub,
    /// 企业微信推送句柄（未配置 webhook 时是个静默丢弃的空句柄）
    pub notifier: Notifier,
    /// 板端 Agent 隧道（平台与背包/浏览器都不同网段时，`/api/backpack/*` 走设备客户端）
    pub agent_tunnel: Arc<crate::device::agent_tunnel::AgentTunnel>,
    /// 网页对讲中继（浏览器 ⇄ 板端音频，经设备客户端；见 `phone_audio.rs`）
    pub phone_audio: Arc<crate::media::phone_audio::PhoneAudioHub>,
    /// 航点 AI 识别窗口状态（一份实例 = 一路推理，板端只有一个推理进程）
    ///
    /// 以前是 `ai_patrol` 模块里的进程级 `static`：所有测试共用同一个窗口、
    /// 只能靠串行 + 不同任务号避免串台，也没法在同一个进程里跑两份状态。
    pub ai_patrol: Arc<crate::ai_patrol::AiPatrol>,
    /// 进程内可变缓存（中台配置 / 媒体配置 / 等待计次）。
    ///
    /// 以前这些是各自模块里的 `static`，集成测试共用一个进程会互相污染；
    /// 新加缓存请加进 `Caches`，不要写模块级 `static`。
    pub caches: Arc<crate::core::cache::Caches>,
}

impl AppState {
    /// 推送层用的窄上下文（见 [`crate::alert::notify::NotifyCtx`]）。
    ///
    /// 所有调用 `notify::*` 的地方都走这里，而不是把整个 `AppState` 递进推送层：
    /// 那样推送模块会反过来依赖视频房间、指令回执这些跟它无关的东西
    /// （`app -> notify -> app` 成环，推送也没法单独测）。
    #[must_use]
    pub fn notify(&self) -> crate::alert::notify::NotifyCtx {
        crate::alert::notify::NotifyCtx {
            db: self.db.clone(),
            config: self.config.clone(),
            notifier: self.notifier.clone(),
            device_connections: self.device_connections.clone(),
        }
    }
}

async fn health(State(state): State<AppState>) -> Json<ApiResponse<Value>> {
    ApiResponse::ok(json!({
        "status": "ok",
        "service": "robodog-ops-server",
        "database": state.config.database_path.display().to_string(),
        // 建图回传中台是否就绪；未配置时机器人建图无法自动入库
        "mapIngest": {
            "ready": state.config.zentai_ready(),
            "authMode": state.config.zentai_auth_mode(),
            "zentaiUrl": state.config.zentai_base_url,
            "ingestDir": state.config.ingest_dir.display().to_string(),
        },
    }))
}

pub fn build_router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/auth/me", get(me_handler))
        // 滑动续期：当前令牌仍有效时换一枚新的（前端剩余不足 2h 时调用）
        .route("/auth/refresh", post(refresh_handler))
        // 责任人「关联平台账号」下拉：只读账号元数据（不含敏感列）
        .route("/accounts", get(list_accounts))
        // 平台 AI 模型库（各设备上报的板端模型目录汇总；路线编辑器只读它，不连狗）
        .route("/ai/scenes", get(ai_scenes::list_scenes))
        // AI 自定义标签 + 说明的平台共享记忆（跨操作员 / 跨电脑；替代浏览器 localStorage）
        .route("/ai-label-memory", get(ai_label_memory::list_label_memory))
        .route(
            "/ai-label-memory/labels",
            post(ai_label_memory::touch_label).delete(ai_label_memory::delete_label),
        )
        .route("/ai-label-memory/notes", post(ai_label_memory::save_notes))
        .route("/parks", get(parks::list_parks).post(parks::create_park))
        .route(
            "/parks/{id}",
            get(parks::get_park)
                .put(parks::update_park)
                .delete(parks::delete_park),
        )
        .route("/parks/{id}/maps", get(maps::list_park_maps))
        .route("/map-versions", get(maps::list_maps))
        .route(
            "/map-versions/synced-sources",
            get(maps::list_synced_sources),
        )
        .route("/map-versions/backend", get(maps::list_backend_maps))
        .route(
            "/map-versions/import-backend",
            post(maps::import_backend_map),
        )
        .route(
            "/map-versions/ingest",
            post(ingest::ingest_map).layer(DefaultBodyLimit::max(MAP_UPLOAD_LIMIT)),
        )
        // 板端 AI 存证图片回传（中台「同步媒体」指令 → 设备客户端逐张上传）
        .route(
            "/media/ingest",
            post(media::ingest_media).layer(DefaultBodyLimit::max(MEDIA_UPLOAD_LIMIT)),
        )
        // 巡检录像（航点「录像采集」/ 航段「全程录像」）回传：设备客户端上传 mp4
        .route(
            "/recordings/ingest",
            post(crate::media::recordings::ingest_recording).layer(DefaultBodyLimit::max(
                crate::media::recordings::RECORDING_MAX_BYTES + 1024 * 1024,
            )),
        )
        // 播放凭证：`<video src>` 带不上 Bearer，先换一个只对这条录像有效的 `?pt=` 令牌
        .route(
            "/recordings/{id}/play",
            get(crate::media::recordings::play_link),
        )
        .route(
            "/recordings/{id}",
            axum::routing::delete(crate::media::recordings::delete_recording),
        )
        .route(
            "/tasks/{id}/recordings",
            get(crate::media::recordings::list_task_recordings),
        )
        // 航点拍照（路线动作「可见光拍照」）回传：设备客户端上传 jpg
        .route(
            "/photos/ingest",
            post(crate::media::photos::ingest_photo).layer(DefaultBodyLimit::max(
                crate::media::photos::PHOTO_MAX_BYTES + 1024 * 1024,
            )),
        )
        // 原图（前端取 blob 后挂 <img> / 下载；?download=1 走附件下载）
        .route(
            "/photos/{id}/file",
            get(crate::media::photos::download_photo),
        )
        .route(
            "/photos/{id}",
            axum::routing::delete(crate::media::photos::delete_photo),
        )
        .route(
            "/tasks/{id}/photos",
            get(crate::media::photos::list_task_photos),
        )
        .route("/map-versions/{id}", get(maps::get_map))
        .route("/map-versions/{id}/raster", get(maps::map_raster))
        // 中台「标注」点位（垃圾桶 / 消防栓 / 灭火器 / 其他）：只读透传，不落业务库
        .route("/map-versions/{id}/markers", get(maps::list_map_markers))
        .route("/map-versions/{id}/refs", get(maps::map_refs))
        // 地图包原文（设备客户端「下发地图」拉最新包）
        .route("/map-versions/{id}/package", get(maps::map_package))
        .route("/map-versions/{id}/publish", post(maps::publish_map))
        .route(
            "/map-versions/{id}/new-version",
            post(maps::new_map_version),
        )
        .route("/zones", get(zones::list_zones).post(zones::create_zone))
        .route(
            "/zones/{id}",
            get(zones::get_zone)
                .put(zones::update_zone)
                .delete(zones::delete_zone),
        )
        .route(
            "/devices",
            get(devices::list_devices).post(devices::create_device),
        )
        .route("/devices/stats", get(devices::device_stats))
        .route("/devices/refresh", post(devices::refresh_devices))
        .route(
            "/devices/{id}",
            get(devices::get_device)
                .put(devices::update_device)
                .delete(devices::delete_device),
        )
        .route("/devices/{id}/command", post(devices::send_command))
        .route("/devices/{id}/events", get(devices::list_device_events))
        // 本体自己规划的路径（1405/1407）+ 执行期位姿：任务监控地图上那条「它打算怎么走」
        .route("/devices/{id}/path", get(devices::device_body_path))
        // 重新定位：载图 + 可选初始位姿（4030），设备不在地图上时的恢复入口
        .route("/devices/{id}/locate", post(devices::locate_device))
        .route(
            "/devices/{id}/bind",
            post(devices::bind_device).delete(devices::unbind_device),
        )
        .route("/devices/{id}/action", post(teleop::send_action))
        // 网页对讲：浏览器 WS（音频经设备客户端中继，公网浏览器也能直连板子）
        .route("/devices/{id}/audio/ws", get(phone_audio::browser_ws))
        .route("/devices/{id}/teleop", post(teleop::send_teleop))
        .route("/devices/{id}/teleop/take", post(teleop::take_over))
        .route("/devices/{id}/teleop/release", post(teleop::release))
        .route("/devices/{id}/teleop/ping", post(teleop::keepalive))
        // 实时视频：背包前置（`/backpack/video/ws`）是唯一通路，设备客户端回传已删除
        .route("/tasks", get(tasks::list_tasks).post(tasks::create_task))
        .route("/tasks/stats", get(tasks::task_stats))
        .route("/tasks/alert-summary", get(tasks::task_alert_summary))
        .route(
            "/tasks/{id}",
            get(tasks::get_task)
                .put(tasks::update_task)
                .delete(tasks::delete_task),
        )
        .route(
            "/tasks/{id}/status",
            axum::routing::put(tasks::update_task_status),
        )
        // 真正下发任务（发 task_dispatch）：前端「开始执行 / 重新下发」走这里
        .route("/tasks/{id}/dispatch", post(tasks::dispatch_task))
        .route("/tasks/{id}/publish", post(tasks::publish_task))
        .route("/tasks/{id}/unpublish", post(tasks::unpublish_task))
        .route("/tasks/{id}/events", get(tasks::list_task_events))
        // 计划关联的告警（工单来源）+ 「验收」：检查关联告警工单是否都已处理
        .route("/tasks/{id}/alerts", get(tasks::list_task_alerts))
        .route("/tasks/{id}/verify", post(tasks::verify_task_alerts))
        // 任务详情页的「呼叫」（人工喊话）：下发 `呼叫` / `停止呼叫` 给设备客户端
        .route("/tasks/{id}/call", post(tasks::call_task))
        .route("/tasks/{id}/call/stop", post(tasks::stop_call_task))
        .route(
            "/routes",
            get(routes::list_routes).post(routes::create_route),
        )
        .route(
            "/routes/{id}",
            get(routes::get_route)
                .put(routes::update_route)
                .delete(routes::delete_route),
        )
        .route("/routes/{id}/validate", post(routes::validate_route))
        .route("/routes/{id}/publish", post(routes::publish_route))
        .route("/routes/{id}/optimize", post(routes::optimize_route))
        .route(
            "/alerts",
            get(alerts::list_alerts).post(alerts::create_alert),
        )
        .route("/alerts/stats", get(alerts::alert_stats))
        .route("/alerts/handle-all", post(alerts::handle_all_alerts))
        // 告警证据图原图（前端取 Blob 后挂 <img> / 下载；静态段要在 /alerts/{id} 之前）
        .route(
            "/alerts/evidence/{id}/file",
            get(crate::alert::evidence::download_evidence),
        )
        .route(
            "/alerts/{id}",
            get(alerts::get_alert)
                .put(alerts::update_alert)
                .delete(alerts::delete_alert),
        )
        .route("/alerts/{id}/handle", post(alerts::handle_alert))
        .route(
            "/settings",
            get(settings::list_settings).put(settings::update_settings),
        )
        // 企业微信推送：记录查询 + 手动发一条测试消息（配好 webhook 先点这里验证）
        .route("/notifications", get(notifications::list_notifications))
        .route("/notifications/test", post(notifications::send_test))
        // webhook 地址在平台内配置（地址即凭据，读写都只走这两个接口）
        .route(
            "/notifications/webhook",
            get(notifications::get_webhook).put(notifications::update_webhook),
        )
        // 排班（计划层）：责任人库 + 班次，工单派单时从同一责任人库选人
        .route(
            "/staff",
            get(schedules::list_staff).post(schedules::create_staff),
        )
        // 责任人库 Excel 导入：模板下载 + 上传解析（静态路径要在 /staff/{id} 之前声明）
        .route(
            "/staff/import-template",
            get(schedules::staff_import_template),
        )
        // 导入是文件上传：axum 默认 2MB 请求体上限会直接 413，这里跟 `MAX_FILE_BYTES` 对齐
        .route(
            "/staff/import",
            post(schedules::import_staff).layer(DefaultBodyLimit::max(
                crate::support::staff_import::MAX_FILE_BYTES,
            )),
        )
        .route(
            "/staff/{id}",
            axum::routing::put(schedules::update_staff).delete(schedules::delete_staff),
        )
        // 班次设置：早 / 中 / 夜三班之外可以自定义（名称 + 时段 + 行顺序 + 停用）
        .route(
            "/shift-slots",
            get(schedules::list_shift_slots).post(schedules::create_shift_slot),
        )
        .route(
            "/shift-slots/{id}",
            axum::routing::put(schedules::update_shift_slot).delete(schedules::delete_shift_slot),
        )
        .route(
            "/shifts",
            get(schedules::list_shifts).post(schedules::create_shift),
        )
        .route("/shifts/stats", get(schedules::shift_stats))
        // 整段复制（上一周 / 上个月 → 当前区间）
        .route("/shifts/copy", post(schedules::copy_shifts))
        // 单条复制：周视图把卡片拖到目标日期 / 班次格子
        .route("/shifts/{id}/duplicate", post(schedules::duplicate_shift))
        .route(
            "/shifts/{id}",
            get(schedules::get_shift)
                .put(schedules::update_shift)
                .delete(schedules::delete_shift),
        )
        // 工单（执行层）：告警 / 巡检异常派发给责任人并跟踪到闭环
        .route(
            "/workorders",
            get(workorders::list_work_orders).post(workorders::create_work_order),
        )
        .route("/workorders/stats", get(workorders::work_order_stats))
        .route(
            "/workorders/{id}",
            get(workorders::get_work_order)
                .put(workorders::update_work_order)
                .delete(workorders::delete_work_order),
        )
        .route(
            "/workorders/{id}/status",
            axum::routing::put(workorders::update_work_order_status),
        )
        .route(
            "/workorders/{id}/logs",
            post(workorders::add_work_order_log),
        )
        .route("/dashboard/summary", get(dashboard::summary))
        // 数据采集背包（板端 Agent）同源代理：REST 聚合 + SSE 透传 + AI 启停
        .route("/backpack/status", get(backpack::status))
        // 多设备：视频页的「设备编号」下拉（配置清单 + 实际在线的推流房间）
        .route("/backpack/devices", get(backpack::devices))
        .route("/backpack/events", get(backpack::events))
        .route("/backpack/ai-window", get(backpack::ai_window))
        .route("/backpack/detect/start", post(backpack::detect_start))
        .route("/backpack/detect/stop", post(backpack::detect_stop))
        .route("/backpack/detect/config", post(backpack::detect_config))
        // 背包实时视频：板端 relay 主动推流到平台，浏览器同源播放（不依赖内网可达）
        .route("/backpack/video/ws", get(video::backpack_viewer_ws))
        // 背包实时视频（WebRTC）：板端用 RTSP 推到平台 mediamtx，浏览器经这里拉 WHEP。
        // 只反代 WHEP 的四个动词；媒体是浏览器 ⇄ mediamtx 的 UDP，不经本进程。
        .route(
            "/backpack/whep/{*rest}",
            axum::routing::any(crate::media::whep::proxy),
        )
        // 排障：每个视频房间的推流 / 观看 / 起流状态（只读）
        .route("/backpack/video/state", get(video::viewer_state))
        .layer(from_fn_with_state(state.clone(), require_auth));

    let public = Router::new()
        .route("/auth/login", post(login_handler))
        .route("/health", get(health))
        // 录像播放 / 下载（支持 Range）：`<video src>` 带不上 Authorization，所以不进
        // 统一鉴权层——handler 自己认 Bearer 或 `?pt=` 播放令牌（见 recordings.rs）。
        .route(
            "/recordings/{id}/file",
            get(crate::media::recordings::download_recording),
        )
        // 企业微信「AI 标记视频」观看页 + 轮询状态（凭 ?vt= 观看令牌，见 recordings.rs）
        .route(
            "/recordings/watch",
            get(crate::media::recordings::watch_page),
        )
        .route(
            "/recordings/watch/status",
            get(crate::media::recordings::watch_status),
        )
        // 中台内部接口：由共享服务令牌鉴权，不使用业务 JWT
        .route(
            "/zentai/devices/{device_id}/sync-maps",
            post(service::sync_device_maps),
        )
        // 中台「发布」（含派生版本）后把这一版对齐进业务库：派生只为中台加一行，
        // 业务库不会自动出现，靠这条通知把地图接回它那张本体图的业务行
        .route("/zentai/maps/align", post(service::align_map))
        // 控制面：中台发起，业务平台在既有设备连接上下发
        .route(
            "/zentai/devices/{device_id}/command",
            post(service::device_command),
        )
        // 中台编辑地图后把最新包写回狗体（HTTP 直连链路）
        .route(
            "/zentai/devices/{device_id}/push-map",
            post(service::push_map),
        )
        .route(
            "/zentai/devices/{device_id}/tasks",
            post(service::dispatch_task),
        )
        .route(
            "/zentai/devices/{device_id}/runtime",
            get(service::device_runtime),
        )
        // 兼容历史上挂在 /api 下的设备网关路径（实际对外路径见下方 top-level 路由）
        .route("/ws/device", get(gateway::ws_handler));

    let api = public.merge(protected);

    let mut router = Router::new()
        // 设备 WebSocket 网关：客户端与文档约定为 `/ws/device`
        .route("/ws/device", get(gateway::ws_handler))
        // 设备端视频推流通道：客户端拉 RTSP 转 FLV 后从这里回传
        .route("/ws/device/video", get(video::publisher_ws))
        .nest("/api", api)
        .with_state(state.clone())
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods([
                    Method::GET,
                    Method::POST,
                    Method::PUT,
                    Method::DELETE,
                    Method::OPTIONS,
                ])
                .allow_headers(Any),
        )
        .layer(TraceLayer::new_for_http());

    let index = state.config.web_dist.join("index.html");
    if state.config.web_dist.is_dir() && index.is_file() {
        router = router.fallback_service(
            ServeDir::new(&state.config.web_dist).fallback(ServeFile::new(index)),
        );
    }

    router.layer(from_fn(static_cache_headers))
}

/// 「浏览器页面统一走 https」：把 `Accept: text/html` 的页面请求 302 到 `public_url`。
///
/// 为什么需要：同一个进程同时挂在 `:port`（http，设备客户端）与 `https_port` 上，
/// 而浏览器的 localStorage 按**源**隔离 —— `http://ip:3008` 与 `https://ip:3443`
/// 各存一份登录态。操作员从企业微信告警链接（`public_url` = https）、或为了用网页
/// 对讲切到 https 之后，另一个源上就是「未登录」，看起来像被自动退出；回到原来的
/// 标签刷新又能进（2026-11-26 现场反馈）。收敛到一个源后这整类问题消失。
///
/// 三条约束（改这块先看）：
/// 1. **只重定向页面**（`GET`/`HEAD` + `Accept` 含 `text/html`）：设备客户端走
///    `ws://` 与 `/api/*`，板子在 4G 上，不能因为这条规则要上塔改地址；
/// 2. **`/api`、`/ws` 一律不碰**（双保险，防止某个客户端带了 HTML Accept）；
/// 3. **只在 https 监听真的起来了才挂这一层**（见 `main.rs`），否则会把整个控制台
///    重定向到一个连不上的地址。
pub async fn redirect_pages_to_https(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    if let Some(origin) = state.config.https_page_origin()
        && is_browser_navigation(&request)
    {
        let path = request
            .uri()
            .path_and_query()
            .map_or("/", |value| value.as_str());
        if let Ok(location) = HeaderValue::from_str(&format!("{origin}{path}")) {
            return (StatusCode::FOUND, [(header::LOCATION, location)]).into_response();
        }
    }
    next.run(request).await
}

/// 是否是一次「浏览器打开页面」的请求（而不是 API / WebSocket / 设备客户端）。
fn is_browser_navigation(request: &Request) -> bool {
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return false;
    }
    let path = request.uri().path();
    if path.starts_with("/api") || path.starts_with("/ws") {
        return false;
    }
    // 前面已经有反向代理终止过 TLS（X-Forwarded-Proto: https）：别再套一层，避免重定向环
    if request.headers().contains_key("x-forwarded-proto") {
        return false;
    }
    request
        .headers()
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|accept| accept.contains("text/html"))
}

/// 静态资源缓存策略：`index.html` 必须每次回源，`/assets/*` 可以长缓存。
///
/// 不给入口加 `no-cache` 时，浏览器会按 `Last-Modified` 做启发式缓存：发布新版本后
/// 用户刷新仍然进旧 bundle —— 2026-11-18 现场就出现过「设备管理还显示『未配置视频地址，
/// 请在设备档案中填写』」，其实服务端早已换成新前端，只有强制刷新才恢复。
/// 带内容哈希的 `/assets/*` 反过来要长缓存 + immutable，避免每次开页面重下几 MB。
async fn static_cache_headers(req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let mut response = next.run(req).await;
    // API / WebSocket 升级（101）不参与静态缓存
    if path.starts_with("/api") || response.status() == StatusCode::SWITCHING_PROTOCOLS {
        return response;
    }
    let value = if path.starts_with("/assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(value));
    response
}
