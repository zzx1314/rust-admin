//! 发布包分发：中台托管安装包，设备用**一次性签名 URL**自己拉。
//!
//! 为什么不走终端通道传字节：`exec` 是「命令 + 文本输出」，没有 stdin / 上传帧，
//! 输出还有 256 KiB 截断（见 `shell` 模块），二进制塞不进去。所以发布包走
//! 「设备自己下载、通道只负责跑命令」这条路：
//!
//! ```text
//!   运营 scp/上传 → <upload_dir>/releases/<pkg>            （中台磁盘）
//!   设备页「发布包」→ POST /api/dogDevice/{id}/releases/dispatch
//!        → 终端通道执行：curl -C - <签名 URL> && sha256sum -c && install/restart
//!        → GET /api/dogDevice/release/<pkg>?exp=..&sig=..   （设备出站拉包，支持断点续传）
//! ```
//!
//! 三条边界：
//! 1. **下载链接是签名的、短时的**（默认 15 分钟）：URL 会写进 `dog_shell_exec`
//!    的命令审计，所以**不能**把长期令牌放进命令里；签名过期就再点一次。
//! 2. **文件名白名单 + 目录前缀校验**：只认 `releases/` 下的普通文件，不接受路径。
//! 3. **校验在不装之前**：`sha256sum -c` 不过就不 install / restart —— 4G 抖动、
//!    代理截断的半个包绝不能被当成新版本装上。
//!
//! 包怎么放上去：见 `deploy/shell-agent/README.md`「发布包」一节（就是 scp 到
//! 这个目录，名字带版本号，中台自动算 sha256 给设备校验）。

use crate::api::AppState;
use crate::api::middleware::RequestUser;
use crate::business::dog::device::handlers::IdParam;
use crate::business::dog::device::shell::handlers::{
    ExecDispatch, dispatch_exec, ensure_allowed, resolve_device,
};
use crate::common::error::{ApiResponse, AppError};
use crate::common::util::format_datetime;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use chrono::{Duration, Utc};
use futures_util::stream;
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::Mutex;
use tracing::{info, warn};

/// 下载链接有效期：够设备慢慢重试，又不会长期泄漏。
pub const URL_TTL_SECS: i64 = 15 * 60;
/// 目录里最多列多少个包（防止有人把 releases 当仓库堆）。
const MAX_PACKAGES: usize = 512;
/// 下载命令的超时：4G 上一个 30 MB 包按 1 MB/s 也就半分钟，留足重试余地。
const RELEASE_TIMEOUT_SECS: u64 = 1800;
/// 默认要重启的客户端 unit（现场老机器可能是 `robodog-client`，可在请求里改）。
pub const DEFAULT_CLIENT_UNIT: &str = "robodog-device-client";
/// 背包 Agent 的 unit（`business/backpack_dashboard`，Python + RKNN）。
pub const DEFAULT_BACKPACK_UNIT: &str = "backpack-agent";

/// 一个可下发的发布包。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Package {
    pub name: String,
    pub size: u64,
    pub sha256: String,
    pub updated_at: String,
    /// 按包名推断出来的升级动作；认不出来就是 `None`（只能下载校验，不能装）。
    #[serde(rename = "upgradeAction")]
    pub upgrade_action: Option<&'static str>,
    #[serde(skip)]
    pub mtime: i64,
}

/// 包名就是升级目标：`client` / `shell-agent` / `backpack`。
///
/// 页面只放一个「升级」按钮，后端按包名决定装到哪；认不出来的包名只能下载校验，
/// 避免把背包包里只有 Python 代码的包当成客户端二进制装上去。
pub fn infer_upgrade_action(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    if lower.contains("backpack") {
        Some("install-backpack-agent")
    } else if lower.contains("shell-agent")
        || lower.contains("shell_agent")
        || lower.contains("shellagent")
    {
        Some("install-agent")
    } else if lower.contains("client") {
        Some("install-client")
    } else {
        None
    }
}

/// sha256 缓存项（按「大小 + mtime」判失效，避免每次列表都重算整个包）。
#[derive(Debug, Clone)]
struct CachedSha {
    size: u64,
    mtime: i64,
    sha256: String,
}

/// 发布包目录 + 签名密钥 + sha256 缓存（放在 `AppState` 里）。
#[derive(Clone)]
pub struct ReleaseApi {
    pub dir: PathBuf,
    /// HMAC 密钥（用中台 `jwt_secret` 派生，不额外落一份秘密）。
    key: Arc<Vec<u8>>,
    /// 设备能访问到的中台地址（如 `http://39.107.55.13:3007`）。
    /// 没配时用请求的 `Host` 拼，适合同网 / 反代场景。
    pub base_url: Option<String>,
    cache: Arc<Mutex<HashMap<String, CachedSha>>>,
}

impl ReleaseApi {
    pub fn new(dir: PathBuf, key: Vec<u8>) -> Self {
        Self {
            dir,
            key: Arc::new(key),
            base_url: None,
            cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// 包名白名单：只认字母数字与 `-_.`，且不能以 `.` 开头（挡掉 `..` / 隐藏文件）。
    pub fn valid_name(name: &str) -> bool {
        (1..=128).contains(&name.len())
            && !name.starts_with('.')
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    }

    fn path(&self, name: &str) -> Result<PathBuf, AppError> {
        if !Self::valid_name(name) {
            return Err(AppError::BadRequest(format!("发布包名不合法：{name:?}")));
        }
        Ok(self.dir.join(name))
    }

    /// 读一个包的元数据与 sha256（按「大小 + mtime」缓存，避免每次列表都重算）。
    pub async fn package(&self, name: &str) -> Result<Package, AppError> {
        let path = self.path(name)?;
        let meta = tokio::fs::metadata(&path)
            .await
            .map_err(|_| AppError::NotFound(format!("发布包不存在：{name}")))?;
        if !meta.is_file() {
            return Err(AppError::NotFound(format!("发布包不存在：{name}")));
        }
        let mtime = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or(0);
        let size = meta.len();

        if let Some(cached) = self.cache.lock().await.get(name).cloned()
            && cached.size == size
            && cached.mtime == mtime
        {
            return Ok(Package {
                name: name.to_string(),
                size,
                sha256: cached.sha256,
                updated_at: stamp(mtime),
                upgrade_action: infer_upgrade_action(name),
                mtime,
            });
        }

        let sha256 = hash_file(&path).await?;
        self.cache.lock().await.insert(
            name.to_string(),
            CachedSha {
                size,
                mtime,
                sha256: sha256.clone(),
            },
        );
        Ok(Package {
            name: name.to_string(),
            size,
            sha256,
            updated_at: stamp(mtime),
            upgrade_action: infer_upgrade_action(name),
            mtime,
        })
    }

    /// 目录里所有可下发的包（按修改时间倒序）。
    pub async fn list(&self) -> Vec<Package> {
        let mut entries = match tokio::fs::read_dir(&self.dir).await {
            Ok(entries) => entries,
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    warn!(dir = %self.dir.display(), "读取发布包目录失败: {error}");
                }
                return Vec::new();
            }
        };
        let mut names = Vec::new();
        while let Some(entry) = entries.next_entry().await.ok().flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if Self::valid_name(&name) && names.len() < MAX_PACKAGES {
                names.push(name);
            }
        }
        let mut packages = Vec::new();
        for name in names {
            if let Ok(package) = self.package(&name).await {
                packages.push(package);
            }
        }
        packages.sort_by_key(|package| std::cmp::Reverse(package.mtime));
        packages
    }

    /// 签名：`HMAC-SHA256("release:<name>:<exp>")`。
    fn sign(&self, name: &str, exp: i64) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("HMAC 接受任意长度密钥");
        mac.update(signing_input(name, exp).as_bytes());
        to_hex(&mac.finalize().into_bytes())
    }

    /// 校验签名（常量时间）与有效期。
    pub fn verify(&self, name: &str, exp: i64, sig: &str) -> bool {
        if exp <= Utc::now().timestamp() {
            return false;
        }
        let Ok(provided) = from_hex(sig) else {
            return false;
        };
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("HMAC 接受任意长度密钥");
        mac.update(signing_input(name, exp).as_bytes());
        mac.verify_slice(&provided).is_ok()
    }

    pub fn signed_url(&self, base: &str, name: &str, exp: i64) -> String {
        format!(
            "{}/api/dogDevice/release/{}?exp={}&sig={}",
            base.trim_end_matches('/'),
            name,
            exp,
            self.sign(name, exp)
        )
    }
}

fn signing_input(name: &str, exp: i64) -> String {
    format!("release:{name}:{exp}")
}

fn stamp(mtime: i64) -> String {
    let time = chrono::DateTime::<Utc>::from_timestamp(mtime, 0).unwrap_or_else(Utc::now);
    format_datetime(time)
}

async fn hash_file(path: &FsPath) -> Result<String, AppError> {
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|error| AppError::InternalError(format!("打开发布包失败: {error}")))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .await
            .map_err(|error| AppError::InternalError(format!("读取发布包失败: {error}")))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(to_hex(&hasher.finalize()))
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn from_hex(text: &str) -> Result<Vec<u8>, ()> {
    if !text.len().is_multiple_of(2) {
        return Err(());
    }
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&text[index..index + 2], 16).map_err(|_| ()))
        .collect()
}

// ---------------------------------------------------------------------------
// HTTP：设备侧下载（签名，无 JWT）
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct DownloadQuery {
    pub exp: i64,
    pub sig: String,
}

/// `GET /api/dogDevice/release/{name}?exp=&sig=` — 设备用一次性签名 URL 拉包。
///
/// 支持 `Range: bytes=start-`（`curl -C -` 断点续传），响应带 `X-Package-SHA256`。
pub async fn download_handler(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Query(query): Query<DownloadQuery>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let api = &state.release;
    if !api.verify(&name, query.exp, &query.sig) {
        return Err(AppError::Unauthorized(
            "发布包链接无效或已过期（重新在设备页点一次）".to_string(),
        ));
    }
    let package = api.package(&name).await?;
    let path = api.path(&name)?;

    let range = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    let (start, end) = match parse_range(range, package.size) {
        Some(range) => range,
        None => {
            return Ok((
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{}", package.size))],
            )
                .into_response());
        }
    };
    let length = end.saturating_sub(start) + 1;
    let partial = start > 0 || length < package.size;

    let mut file = tokio::fs::File::open(&path)
        .await
        .map_err(|error| AppError::InternalError(format!("打开发布包失败: {error}")))?;
    file.seek(std::io::SeekFrom::Start(start))
        .await
        .map_err(|error| AppError::InternalError(format!("定位发布包失败: {error}")))?;

    let body = Body::from_stream(stream::unfold(
        (file, length),
        |(mut file, remaining)| async move {
            if remaining == 0 {
                return None;
            }
            let want = remaining.min(64 * 1024) as usize;
            let mut buffer = vec![0u8; want];
            match file.read(&mut buffer).await {
                Ok(0) => None,
                Ok(read) => {
                    buffer.truncate(read);
                    Some((
                        Ok::<Bytes, std::io::Error>(Bytes::from(buffer)),
                        (file, remaining.saturating_sub(read as u64)),
                    ))
                }
                Err(error) => Some((Err(error), (file, 0))),
            }
        },
    ));

    let mut response = if partial {
        (
            StatusCode::PARTIAL_CONTENT,
            [(header::CONTENT_RANGE, format!("bytes {start}-{end}/{}", package.size))],
        )
            .into_response()
    } else {
        StatusCode::OK.into_response()
    };
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    response
        .headers_mut()
        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(value) = HeaderValue::from_str(&format!(
        "attachment; filename=\"{}\"",
        package.name
    )) {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, value);
    }
    if let Ok(value) = HeaderValue::from_str(&package.sha256) {
        response
            .headers_mut()
            .insert("x-package-sha256", value);
    }
    *response.body_mut() = body;
    Ok(response)
}

/// 只支持单段 `bytes=start-[end]`；越界 / 多段返回 `None`（调用方回 416）。
fn parse_range(raw: Option<&str>, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return Some((0, 0));
    }
    let Some(raw) = raw else {
        return Some((0, total - 1));
    };
    let spec = raw.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start, end) = spec.split_once('-')?;
    let start: u64 = start.trim().parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if end.trim().is_empty() {
        total - 1
    } else {
        end.trim().parse::<u64>().ok()?.min(total - 1)
    };
    (end >= start).then_some((start, end))
}

// ---------------------------------------------------------------------------
// HTTP：设备页（JWT）
// ---------------------------------------------------------------------------

/// `GET /api/dogDevice/{id}/releases` — 可下发的发布包列表（大小 / sha256 / 时间）。
pub async fn list_releases_handler(
    State(state): State<AppState>,
    Extension(user): Extension<RequestUser>,
    Path(params): Path<IdParam>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    ensure_allowed(&state, &user).await?;
    let device = resolve_device(&state, &user, params.id).await?;
    let packages = state.release.list().await;
    Ok(Json(ApiResponse::ok(json!({
        "deviceId": device.device_id,
        "dir": state.release.dir.display().to_string(),
        "packages": packages,
    }))))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseDispatchRequest {
    pub name: String,
    /// 省略 = 按包名推断升级动作；显式 `download` 只拉包校验；
    /// 也接受 `install-client` / `install-agent` / `install-backpack-agent` / `custom`
    #[serde(default)]
    pub action: Option<String>,
    /// `install-client` 要重启的 unit（默认 `robodog-device-client`）
    #[serde(default)]
    pub unit: Option<String>,
    /// `custom` 的收尾命令（校验通过后才执行；仅管理员可用，与终端同级权限）
    #[serde(default)]
    pub post_install: Option<String>,
}

/// `POST /api/dogDevice/{id}/releases/dispatch` — 生成签名链接并通过终端通道下发
/// 「下载 + 校验 + 安装」命令。
pub async fn dispatch_release_handler(
    State(state): State<AppState>,
    Extension(user): Extension<RequestUser>,
    Path(params): Path<IdParam>,
    headers: HeaderMap,
    Json(req): Json<ReleaseDispatchRequest>,
) -> Result<Json<ApiResponse<Value>>, AppError> {
    ensure_allowed(&state, &user).await?;
    let device = resolve_device(&state, &user, params.id).await?;

    let package = state.release.package(req.name.trim()).await?;
    let inferred = package.upgrade_action;
    let action = match req
        .action
        .as_deref()
        .map(str::trim)
        .filter(|action| !action.is_empty())
    {
        // 页面只有「升级」和「下载」两个按钮：不传 action = 升级，目标由包名决定
        None => inferred.unwrap_or("download"),
        Some(action) => {
            if matches!(
                action,
                "install-client" | "install-agent" | "install-backpack-agent"
            ) && inferred != Some(action)
            {
                return Err(AppError::BadRequest(format!(
                    "包名 {} 与升级动作 {action} 不匹配（应包含 {}）",
                    package.name,
                    match action {
                        "install-backpack-agent" => "backpack",
                        "install-agent" => "shell-agent",
                        _ => "client",
                    }
                )));
            }
            action
        }
    };
    let default_unit = if action == "install-backpack-agent" {
        DEFAULT_BACKPACK_UNIT
    } else {
        DEFAULT_CLIENT_UNIT
    };
    let unit = req
        .unit
        .as_deref()
        .map(str::trim)
        .filter(|unit| !unit.is_empty())
        .unwrap_or(default_unit);
    if !valid_unit_name(unit) {
        return Err(AppError::BadRequest(format!("unit 名不合法：{unit:?}")));
    }
    let post_install = req
        .post_install
        .as_deref()
        .map(str::trim)
        .filter(|command| !command.is_empty());

    let base = base_url(&state, &headers);
    let exp = (Utc::now() + Duration::seconds(URL_TTL_SECS)).timestamp();
    let url = state.release.signed_url(&base, &package.name, exp);

    let command = build_command(
        &package,
        &url,
        action,
        unit,
        post_install,
    )?;

    let mut data = dispatch_exec(
        &state,
        ExecDispatch {
            device_code: &device.device_id,
            user: &user,
            command: &command,
            cwd: None,
            timeout_secs: Some(RELEASE_TIMEOUT_SECS),
        },
    )
    .await?;

    info!(
        device = %device.device_id,
        package = %package.name,
        action,
        "发布包下发"
    );

    if let Value::Object(map) = &mut data {
        map.insert("package".to_string(), json!(package));
        map.insert("action".to_string(), json!(action));
        map.insert("unit".to_string(), json!(unit));
        map.insert("urlExpiresAt".to_string(), json!(stamp(exp)));
    }
    Ok(Json(ApiResponse::ok(data)))
}

fn valid_unit_name(unit: &str) -> bool {
    (1..=64).contains(&unit.len())
        && unit
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '@'))
}

/// 设备能访问到的中台地址：配置优先，否则按请求 `Host` 拼。
fn base_url(state: &AppState, headers: &HeaderMap) -> String {
    if let Some(base) = state
        .release
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|base| !base.is_empty())
    {
        return base.trim_end_matches('/').to_string();
    }
    let scheme = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| *value == "https" || *value == "http")
        .unwrap_or("http");
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("127.0.0.1");
    format!("{scheme}://{host}")
}

/// 生成现场执行的脚本：**先校验、再安装**，一步失败就停（`set -e`）。
fn build_command(
    package: &Package,
    url: &str,
    action: &str,
    unit: &str,
    post_install: Option<&str>,
) -> Result<String, AppError> {
    let name = &package.name;
    let sha = &package.sha256;
    let mut script = String::new();
    script.push_str("set -e\n");
    script.push_str("mkdir -p /tmp/release\n");
    script.push_str(&format!("pkg=/tmp/release/{name}\n"));
    // curl 优先（-C - 断点续传），没有就退回 wget -c
    script.push_str("if command -v curl >/dev/null 2>&1; then\n");
    script.push_str(&format!(
        "  curl -fsS --retry 3 --retry-delay 2 -C - -o \"$pkg\" '{url}'\n"
    ));
    script.push_str("else\n");
    script.push_str(&format!("  wget -c -O \"$pkg\" '{url}'\n"));
    script.push_str("fi\n");
    // 校验不过绝不安装：半个包 / 被截断的包不能变成新版本
    script.push_str(&format!(
        "printf '%s  %s\\n' '{sha}' \"$pkg\" | sha256sum -c -\n"
    ));

    match action {
        "download" => script.push_str("echo \"已下载并校验: $pkg\"\n"),
        "install-client" => script.push_str(&format!(
            "install -m 0755 \"$pkg\" /opt/robodog/client/robodog-device-client\n\
             systemctl restart {unit}\n\
             sleep 2\n\
             echo \"$(systemctl is-active {unit}) {unit}\"\n"
        )),
        // 自升级必须 detach：重启自己会把当前这条命令的连接掐断
        "install-agent" => script.push_str(
            "if command -v setsid >/dev/null 2>&1; then\n  \
               setsid nohup sh -c 'sleep 1; install -m 0755 \"$1\" /opt/robodog/shell-agent && \
               systemctl restart robodog-shell-agent' _ \"$pkg\" \
               >/tmp/release/agent-upgrade.log 2>&1 &\n\
             else\n  \
               nohup sh -c 'sleep 1; install -m 0755 \"$1\" /opt/robodog/shell-agent && \
               systemctl restart robodog-shell-agent' _ \"$pkg\" \
               >/tmp/release/agent-upgrade.log 2>&1 &\n\
             fi\n\
             echo \"已安排自升级：连接会断开几秒后自动重连（日志 /tmp/release/agent-upgrade.log）\"\n",
        ),
        "install-backpack-agent" => script.push_str(&backpack_agent_script(unit)),
        "custom" => {
            let Some(post) = post_install else {
                return Err(AppError::BadRequest(
                    "action=custom 时必须给 postInstall（校验通过后执行的命令）".to_string(),
                ));
            };
            script.push_str(post);
            script.push('\n');
        }
        other => {
            return Err(AppError::BadRequest(format!(
                "不支持的发布包动作：{other}（可选 download / install-client / install-agent / custom）"
            )));
        }
    }
    Ok(script)
}

/// 背包 Agent（`business/backpack_dashboard`）升级脚本。
///
/// 包结构：tar.gz，顶层 `backend/`（含 `agent.py`），可选顶层 `frontend/`
/// （纯静态 `index.html` / `static/`）。**`rknn/`（模型 300M）不在这条链路里**，
/// 换模型要单独发。
///
/// 三条别改坏：
/// 1. **只覆盖代码**：`cell_keys.json`、`*.jsonl`、`detect_jobs/`、`recordings/`
///    是板端运行数据和现场标定，包里的仓库样例（`*.jsonl` / `cell_keys.json.example`）
///    不许盖上去；
/// 2. **先备份再覆盖**：`backend.bak-<时间>.tgz`（排除运行数据，避免几 GB），
///    失败时脚本自己打印回滚命令；
/// 3. **起来要验活**：`systemctl is-active` + `/api/temp`（FastAPI 真接了请求），
///    只看 `restart` 的退出码会把「起来就崩」当成成功。
fn backpack_agent_script(unit: &str) -> String {
    format!(
        "work=$(mktemp -d)\n\
         tar xzf \"$pkg\" -C \"$work\"\n\
         src=\"$work/backend\"\n\
         [ -d \"$src\" ] || src=\"$work\"\n\
         if [ ! -f \"$src/agent.py\" ]; then\n  \
           echo \"包结构不对：需要 backend/agent.py（或顶层直接是 *.py）\"\n  exit 2\n\
         fi\n\
         rm -f \"$src\"/*.jsonl \"$src/cell_keys.json\"\n\
         rm -rf \"$src/__pycache__\" \"$src/detect_jobs\" \"$src/recordings\"\n\
         root=/opt/xjpt/backpack_dashboard\n\
         ts=$(date +%Y%m%d-%H%M%S)\n\
         tar czf \"$root/backend.bak-$ts.tgz\" -C \"$root\" \\\n  \
           --exclude='backend/detect_jobs' --exclude='backend/recordings' \\\n  \
           --exclude='backend/__pycache__' backend\n\
         cp -a \"$src\"/. \"$root/backend/\"\n\
         rm -rf \"$root/backend/__pycache__\"\n\
         if [ -d \"$work/frontend\" ]; then cp -a \"$work/frontend\"/. \"$root/frontend/\"; fi\n\
         systemctl restart {unit}\n\
         sleep 3\n\
         if ! systemctl is-active --quiet {unit}; then\n  \
           journalctl -u {unit} -n 20 --no-pager\n  \
           echo \"启动失败，回滚：tar xzf $root/backend.bak-$ts.tgz -C $root && systemctl restart {unit}\"\n  \
           exit 1\n\
         fi\n\
         if command -v wget >/dev/null 2>&1; then\n  \
           wget -q -O /dev/null --timeout=5 http://127.0.0.1:8000/api/temp || \\\n  \
             echo \"警告：{unit} 已 active，但 /api/temp 不通（检查 camera / 端口）\"\n\
         fi\n\
         echo \"已升级 {unit}（备份 $root/backend.bak-$ts.tgz）\"\n\
         rm -rf \"$work\"\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api() -> ReleaseApi {
        ReleaseApi::new(std::env::temp_dir(), b"test-key".to_vec())
    }

    #[test]
    fn package_names_are_whitelisted() {
        assert!(ReleaseApi::valid_name("robodog-shell-agent-aarch64-20261207.tgz"));
        assert!(ReleaseApi::valid_name("client_v1.2.3"));
        assert!(!ReleaseApi::valid_name("../etc/passwd"));
        assert!(!ReleaseApi::valid_name(".."));
        assert!(!ReleaseApi::valid_name(".hidden"));
        assert!(!ReleaseApi::valid_name("a/b"));
        assert!(!ReleaseApi::valid_name("pkg with space"));
        assert!(!ReleaseApi::valid_name(&"x".repeat(129)));
    }

    #[test]
    fn signature_round_trips_and_expires() {
        let api = api();
        let exp = Utc::now().timestamp() + 60;
        let sig = api.sign("pkg.tgz", exp);
        assert!(api.verify("pkg.tgz", exp, &sig));
        // 换个名字 / 换个过期时间都不认
        assert!(!api.verify("other.tgz", exp, &sig));
        assert!(!api.verify("pkg.tgz", exp + 1, &sig));
        // 过期
        let stale = Utc::now().timestamp() - 1;
        assert!(!api.verify("pkg.tgz", stale, &api.sign("pkg.tgz", stale)));
        // 乱码
        assert!(!api.verify("pkg.tgz", exp, "zz"));
        assert!(!api.verify("pkg.tgz", exp, ""));
    }

    #[test]
    fn range_parsing_covers_resume_and_errors() {
        assert_eq!(parse_range(None, 100), Some((0, 99)));
        assert_eq!(parse_range(Some("bytes=0-"), 100), Some((0, 99)));
        assert_eq!(parse_range(Some("bytes=10-19"), 100), Some((10, 19)));
        assert_eq!(parse_range(Some("bytes=90-1000"), 100), Some((90, 99)));
        assert_eq!(parse_range(Some("bytes=100-"), 100), None);
        assert_eq!(parse_range(Some("bytes=0-1,5-6"), 100), None);
        assert_eq!(parse_range(Some("items=0-1"), 100), None);
        // 空文件不能 416（否则 curl 拉 0 字节包会报错）
        assert_eq!(parse_range(None, 0), Some((0, 0)));
    }

    #[test]
    fn commands_verify_before_installing() {
        let pkg = Package {
            name: "client.tgz".to_string(),
            size: 10,
            sha256: "abc123".to_string(),
            updated_at: String::new(),
            upgrade_action: infer_upgrade_action("client.tgz"),
            mtime: 0,
        };
        let download = build_command(&pkg, "http://x/release/client.tgz?exp=1&sig=2", "download", DEFAULT_CLIENT_UNIT, None)
            .unwrap();
        assert!(download.contains("curl -fsS"));
        assert!(download.contains("sha256sum -c -"));
        assert!(download.find("sha256sum").unwrap() < download.find("install").unwrap_or(usize::MAX));

        let install = build_command(
            &pkg,
            "http://x/release/client.tgz",
            "install-client",
            "robodog-device-client",
            None,
        )
        .unwrap();
        let check = install.find("sha256sum -c -").expect("must verify");
        let copy = install.find("install -m 0755").expect("must install");
        assert!(check < copy, "校验必须在安装之前");

        let agent = build_command(&pkg, "http://x/p.tgz", "install-agent", DEFAULT_CLIENT_UNIT, None)
            .unwrap();
        assert!(agent.contains("setsid nohup"));
        assert!(agent.contains("robodog-shell-agent"));

        assert!(build_command(&pkg, "http://x/p.tgz", "custom", DEFAULT_CLIENT_UNIT, None).is_err());
        assert!(
            build_command(
                &pkg,
                "http://x/p.tgz",
                "custom",
                DEFAULT_CLIENT_UNIT,
                Some("echo hi")
            )
            .unwrap()
            .contains("echo hi")
        );
        assert!(build_command(&pkg, "http://x/p.tgz", "reboot", DEFAULT_CLIENT_UNIT, None).is_err());
    }

    #[test]
    fn backpack_script_preserves_runtime_data_and_verifies_health() {
        let pkg = Package {
            name: "backpack-dashboard-backend.tgz".to_string(),
            size: 1,
            sha256: "abc".to_string(),
            updated_at: String::new(),
            upgrade_action: infer_upgrade_action("backpack-dashboard-backend.tgz"),
            mtime: 0,
        };
        let script = build_command(
            &pkg,
            "http://x/p.tgz",
            "install-backpack-agent",
            DEFAULT_BACKPACK_UNIT,
            None,
        )
        .unwrap();
        // 先备份、再覆盖
        let backup = script.find("backend.bak-").expect("must back up");
        let copy = script.find("cp -a").expect("must copy");
        assert!(backup < copy, "必须先备份再覆盖");
        // 运行数据不能被包里的样例覆盖
        assert!(script.contains("rm -f \"$src\"/*.jsonl"));
        assert!(script.contains("rm -rf \"$src/__pycache__\""));
        assert!(script.contains("--exclude='backend/detect_jobs'"));
        // 重启 + 验活 + 回滚提示
        assert!(script.contains("systemctl restart backpack-agent"));
        assert!(script.contains("systemctl is-active --quiet backpack-agent"));
        assert!(script.contains("/api/temp"));
        assert!(script.contains("回滚：tar xzf"));
        // 校验仍然在最前面（build_command 公共头）
        assert!(script.find("sha256sum -c -").unwrap() < backup);
    }

    #[test]
    fn package_names_determine_upgrade_action() {
        assert_eq!(
            infer_upgrade_action("robodog-device-client-aarch64-20261207"),
            Some("install-client")
        );
        assert_eq!(
            infer_upgrade_action("client-aarch64-v9.9.9.tgz"),
            Some("install-client")
        );
        assert_eq!(
            infer_upgrade_action("robodog-shell-agent-aarch64-20261207.tgz"),
            Some("install-agent")
        );
        assert_eq!(
            infer_upgrade_action("backpack-dashboard-backend.tgz"),
            Some("install-backpack-agent")
        );
        assert_eq!(infer_upgrade_action("README.md"), None);
        assert_eq!(infer_upgrade_action("notes.tgz"), None);
    }

    #[test]
    fn unit_names_are_whitelisted() {
        assert!(valid_unit_name("robodog-device-client"));
        assert!(valid_unit_name("robodog-client@v2"));
        assert!(!valid_unit_name("rm -rf /"));
        assert!(!valid_unit_name(""));
    }
}
