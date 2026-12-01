use crate::app::AppState;
use crate::core::error::{ApiResponse, AppError};
use crate::domain::models::{LoginRequest, LoginResponse, UserInfo};
use crate::device::zentai;
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use axum::{Extension, Json};
use chrono::{Duration, Utc};
use jsonwebtoken::{DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Claims {
    pub sub: i64,
    pub username: String,
    pub role: String,
    pub exp: usize,
    /// 中台账号 id；本地服务账号为空
    #[serde(default)]
    pub zentai_user_id: Option<i64>,
    #[serde(default)]
    pub zentai_username: Option<String>,
    /// 中台管理员（角色 id = 1）在业务平台拥有全局视角
    #[serde(default)]
    pub is_admin: bool,
}

#[derive(Debug, Clone, FromRow)]
struct UserRow {
    id: i64,
    username: String,
    password_hash: String,
    display_name: Option<String>,
    role: String,
    zentai_user_id: Option<i64>,
    zentai_username: Option<String>,
}

const USER_COLUMNS: &str = "id, username, password_hash, display_name, role,
    zentai_user_id, zentai_username";

pub async fn login_handler(
    State(state): State<AppState>,
    Json(payload): Json<LoginRequest>,
) -> Result<Json<ApiResponse<LoginResponse>>, AppError> {
    let username = payload.username.trim();
    if username.is_empty() || payload.password.is_empty() {
        return Err(AppError::Unauthorized("用户名或密码错误".to_string()));
    }

    let local = sqlx::query_as::<_, UserRow>(&format!(
        "SELECT {USER_COLUMNS} FROM users WHERE username = ?1"
    ))
    .bind(username)
    .fetch_optional(&state.db)
    .await?;

    // 1) 本地账号（含设备客户端服务账号）：本地密码优先，保持后端离线可用。
    if let Some(user) = local.as_ref() {
        let valid = bcrypt::verify(&payload.password, &user.password_hash).unwrap_or(false);
        if valid {
            return issue_token(&state, user.clone());
        }
    }

    // 2) 中台账号：向中台校验用户本人提供的密码，成功后落地/更新本地账号。
    //    只要配了中台地址即可，不需要（也不能）用服务令牌代替用户登录。
    if state.config.zentai_login_ready() {
        let http = reqwest::Client::new();
        match zentai::login(&state.config, &http, username, &payload.password).await {
            Ok(session) => {
                let user = upsert_zentai_user(&state, &session).await?;
                return issue_token(&state, user);
            }
            Err(AppError::Unauthorized(_)) => {
                // 本地密码已失败、中台也拒绝：统一口径，不暴露「这个账号在中台存在」
                return Err(AppError::Unauthorized(if local.is_some() {
                    "账号或密码错误（本地与中台均校验失败）".to_string()
                } else {
                    "中台账号或密码错误".to_string()
                }));
            }
            Err(AppError::Upstream(message)) => {
                // 中台连不上属于部署 / 网络问题，不能报成 500「服务器错误」，
                // 也不能直接说「密码错」——本地账号密码错时用户容易误解。
                return Err(AppError::Upstream(if local.is_some() {
                    format!("{message}；本地账号密码不正确，中台离线时只能用本地账号登录")
                } else {
                    format!("{message}；该账号不在本机，需中台在线才能登录")
                }));
            }
            Err(error) => return Err(error),
        }
    }

    Err(AppError::Unauthorized("用户名或密码错误".to_string()))
}

fn issue_token(
    state: &AppState,
    user: UserRow,
) -> Result<Json<ApiResponse<LoginResponse>>, AppError> {
    let is_admin = user.role == "admin";
    let expires = Utc::now() + Duration::hours(state.config.jwt_ttl_hours);
    let claims = Claims {
        sub: user.id,
        username: user.username.clone(),
        role: user.role.clone(),
        exp: expires.timestamp() as usize,
        zentai_user_id: user.zentai_user_id,
        zentai_username: user.zentai_username.clone(),
        is_admin,
    };
    let token = encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(state.config.jwt_secret.as_bytes()),
    )?;

    Ok(ApiResponse::ok(LoginResponse {
        token,
        user: UserInfo {
            id: user.id,
            username: user.username,
            display_name: user.display_name,
            role: user.role,
            zentai_user_id: user.zentai_user_id,
            zentai_username: user.zentai_username,
            is_admin,
        },
    }))
}

/// 中台账号首次登录时落地本地用户，后续登录同步昵称/角色。
async fn upsert_zentai_user(
    state: &AppState,
    session: &zentai::ZentaiSession,
) -> Result<UserRow, AppError> {
    let existing: Option<(i64,)> =
        sqlx::query_as("SELECT id FROM users WHERE zentai_user_id = ?1 OR username = ?2 LIMIT 1")
            .bind(session.user_id)
            .bind(&session.username)
            .fetch_optional(&state.db)
            .await?;

    let role = if session.is_admin() {
        "admin"
    } else {
        "operator"
    };
    let roles = serde_json::to_string(&session.roles).unwrap_or_else(|_| "[]".to_string());
    let display_name = session.nickname.clone();

    match existing {
        Some((id,)) => {
            sqlx::query(
                "UPDATE users SET username = ?1, zentai_user_id = ?2, zentai_username = ?3,
                    zentai_roles = ?4, display_name = COALESCE(?5, display_name),
                    role = CASE WHEN role = 'admin' THEN 'admin' ELSE ?6 END
                 WHERE id = ?7",
            )
            .bind(&session.username)
            .bind(session.user_id)
            .bind(&session.username)
            .bind(&roles)
            .bind(&display_name)
            .bind(role)
            .bind(id)
            .execute(&state.db)
            .await?;
        }
        None => {
            let password_hash = bcrypt::hash("zentai-managed-account", bcrypt::DEFAULT_COST)?;
            sqlx::query(
                "INSERT INTO users (username, password_hash, display_name, role, created_at,
                    zentai_user_id, zentai_username, zentai_roles)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )
            .bind(&session.username)
            .bind(password_hash)
            .bind(&display_name)
            .bind(role)
            .bind(crate::core::db::now())
            .bind(session.user_id)
            .bind(&session.username)
            .bind(&roles)
            .execute(&state.db)
            .await?;
        }
    }

    sqlx::query_as::<_, UserRow>(&format!(
        "SELECT {USER_COLUMNS} FROM users WHERE zentai_user_id = ?1"
    ))
    .bind(session.user_id)
    .fetch_one(&state.db)
    .await
    .map_err(AppError::from)
}

/// `POST /api/auth/refresh` —— 用当前令牌换一枚新令牌（滑动续期）。
///
/// 业务平台的 JWT 是**绝对过期**的（`jwt_ttl_hours`，默认 24h），没有续期手段时
/// 操作员干着活就会忽然被踢回登录页（`http.ts::handleUnauthorized` 判定 401 后
/// 清令牌 + 硬跳）。前端在令牌剩余不足 2 小时时调这里换新（`stores/auth.ts::renew`），
/// 只要页面还开着就不会掉登录态。
///
/// 只认「当前令牌仍然有效」：`require_auth` 已经验过签名与 `exp`，这里再确认账号还在，
/// 然后从库里重新读角色 / 中台绑定再签发 —— 改过的权限立刻生效，不会把旧 claims 续下去。
pub async fn refresh_handler(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<LoginResponse>>, AppError> {
    let user =
        sqlx::query_as::<_, UserRow>(&format!("SELECT {USER_COLUMNS} FROM users WHERE id = ?1"))
            .bind(claims.sub)
            .fetch_optional(&state.db)
            .await?
            .ok_or_else(|| AppError::Unauthorized("用户不存在，请重新登录".to_string()))?;
    issue_token(&state, user)
}

pub async fn me_handler(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<ApiResponse<UserInfo>>, AppError> {
    let user =
        sqlx::query_as::<_, UserRow>(&format!("SELECT {USER_COLUMNS} FROM users WHERE id = ?1"))
            .bind(claims.sub)
            .fetch_optional(&state.db)
            .await?
            .ok_or_else(|| AppError::Unauthorized("用户不存在".to_string()))?;

    Ok(ApiResponse::ok(UserInfo {
        id: user.id,
        username: user.username,
        display_name: user.display_name,
        role: user.role,
        zentai_user_id: user.zentai_user_id,
        zentai_username: user.zentai_username,
        is_admin: claims.is_admin,
    }))
}

/// 责任人「关联平台账号」下拉用的账号选项。
///
/// 只暴露 id / 用户名 / 昵称 / 角色 + 已绑定的责任人，**不含密码哈希等敏感列**。
/// 业务平台既支持本地账号也支持中台 SSO（登录时 upsert 本地 `users` 行），
/// 所以这里直接列本地 `users`，两边都能选。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountOption {
    pub id: i64,
    pub username: String,
    pub display_name: Option<String>,
    pub role: String,
    /// 该账号已绑定的责任人（一个账号最多绑一个）
    pub staff_id: Option<i64>,
    pub staff_name: Option<String>,
}

/// `GET /api/accounts` —— 责任人绑定账号时选人用（任何登录用户都能读，只读元数据）
pub async fn list_accounts(
    State(state): State<AppState>,
    Extension(_claims): Extension<Claims>,
) -> Result<Json<ApiResponse<Vec<AccountOption>>>, AppError> {
    // 行结构单独定义，避免 clippy 的 `type_complexity`
    #[derive(sqlx::FromRow)]
    struct Row {
        id: i64,
        username: String,
        display_name: Option<String>,
        role: String,
        staff_id: Option<i64>,
        staff_name: Option<String>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT u.id, u.username, u.display_name, u.role, st.id AS staff_id, st.name AS staff_name
           FROM users u
           LEFT JOIN staff st ON st.user_id = u.id
          ORDER BY (st.id IS NOT NULL), u.username",
    )
    .fetch_all(&state.db)
    .await?;
    Ok(ApiResponse::ok(
        rows.into_iter()
            .map(|row| AccountOption {
                id: row.id,
                username: row.username,
                display_name: row.display_name,
                role: row.role,
                staff_id: row.staff_id,
                staff_name: row.staff_name,
            })
            .collect(),
    ))
}

pub async fn require_auth(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Result<Response, AppError> {
    // 浏览器的 WebSocket 握手不能自定义请求头，实时视频这类 WS 端点只能把
    // 令牌放在查询串里（`?token=`）；普通 HTTP 接口仍走 Authorization。
    let header_token = request
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let token = match header_token {
        Some(raw) => raw
            .strip_prefix("Bearer ")
            .or_else(|| raw.strip_prefix("bearer "))
            .ok_or_else(|| AppError::Unauthorized("登录凭证格式错误".to_string()))?
            .to_string(),
        None => token_from_query(request.uri().query())
            .ok_or_else(|| AppError::Unauthorized("请先登录".to_string()))?,
    };

    let decoded = decode::<Claims>(
        &token,
        &DecodingKey::from_secret(state.config.jwt_secret.as_bytes()),
        &Validation::default(),
    )?;

    request.extensions_mut().insert(decoded.claims);
    Ok(next.run(request).await)
}

/// 从 `Authorization: Bearer …` 自己解出 claims。
///
/// 给「不在统一鉴权层里」的端点用：录像文件下载路由要允许 `?pt=` 播放令牌，
/// 所以它挂在 public 路由器上，带 Bearer 的老请求得在这里补一次解析。
pub fn claims_from_header(
    state: &AppState,
    headers: &axum::http::HeaderMap,
) -> Result<Claims, AppError> {
    let raw = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| AppError::Unauthorized("请先登录".to_string()))?;
    let token = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .ok_or_else(|| AppError::Unauthorized("登录凭证格式错误".to_string()))?;
    let decoded = decode::<Claims>(
        token,
        &DecodingKey::from_secret(state.config.jwt_secret.as_bytes()),
        &Validation::default(),
    )?;
    Ok(decoded.claims)
}

/// 从 `?token=…` 取令牌（仅 WebSocket 端点使用，允许 URL 编码）
fn token_from_query(query: Option<&str>) -> Option<String> {
    query?
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| *key == "token")
        .map(|(_, value)| {
            urlencoding::decode(value)
                .map(|v| v.into_owned())
                .unwrap_or_else(|_| value.to_string())
        })
        .filter(|token| !token.is_empty())
}

/// 当前业务账号在中台可见的设备编号。
///
/// `None` 表示不限制（本地服务账号 / 中台管理员 / 未配置中台）。
pub async fn allowed_device_codes(
    state: &AppState,
    claims: &Claims,
) -> Result<Option<std::collections::HashSet<String>>, AppError> {
    let Some(zentai_user_id) = claims.zentai_user_id else {
        return Ok(None);
    };
    if claims.is_admin {
        return Ok(None);
    }
    // 分配关系只能从中台读：没配令牌/服务账号时宁可报错，也不能悄悄返回全量设备
    if !state.config.zentai_ready() {
        return Err(AppError::Internal(
            "未配置中台共享令牌或服务账号，无法校验设备分配关系".to_string(),
        ));
    }
    let assignments = zentai::assignment_map(&state.config).await?;
    Ok(Some(
        assignments
            .into_iter()
            .filter(|(_, users)| users.contains(&zentai_user_id))
            .map(|(device_id, _)| device_id)
            .collect(),
    ))
}

/// 校验当前业务账号是否可以操作某台设备。
pub async fn ensure_device_access(
    state: &AppState,
    claims: &Claims,
    device_id: &str,
) -> Result<(), AppError> {
    let allowed = allowed_device_codes(state, claims).await?;
    match allowed {
        None => Ok(()),
        Some(codes) if codes.contains(device_id) => Ok(()),
        Some(_) => Err(AppError::NotFound(
            "设备不存在或不在你的管辖范围内".to_string(),
        )),
    }
}
