use socket2::{Domain, Protocol, Socket, Type};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use sea_orm::DatabaseConnection;

use crate::api::{AppState, routes::create_router};
use crate::business::dog::config::repository::SeaOrmDogConfigRepository;
use crate::business::dog::config::service::DogConfigService;
use crate::business::dog::device::repository::SeaOrmDogDeviceRepository;
use crate::business::dog::device::service::DogDeviceService;
use crate::business::dog::map::repository::SeaOrmDogMapRepository;
use crate::business::dog::map::service::DogMapService;
use crate::business::dog::media::repository::SeaOrmDogMediaRepository;
use crate::business::dog::media::service::DogMediaService;
use crate::business::dog::model::repository::SeaOrmDogModelRepository;
use crate::business::dog::model::service::DogModelService;
use crate::business::dog::statistics::service::DogStatisticsService;
use crate::common::error::AppError;
use crate::common::traits::{
    MenuRepository, OrgRepository, RoleRepository, SysDictItemRepository, SysDictRepository,
    SysLogRepository, TokenStore, UserRepository,
};
use crate::config::{AppConfig, TokenStoreKind};
use crate::migration::Migrator;
use crate::system::auth::memory_store::InMemoryTokenStore;
use crate::system::auth::repository::RedisTokenStore;
use crate::system::auth::service::AuthService;
use crate::system::auth::sqlite_store::SqliteTokenStore;
use crate::system::sys_auth::service::SysAuthService;
use crate::system::sys_dict::repository::SeaOrmSysDictRepository;
use crate::system::sys_dict::service::SysDictService;
use crate::system::sys_dict_item::repository::SeaOrmSysDictItemRepository;
use crate::system::sys_dict_item::service::SysDictItemService;
use crate::system::sys_log::repository::SeaOrmSysLogRepository;
use crate::system::sys_log::service::SysLogService;
use crate::system::sys_menu::repository::SeaOrmMenuRepository;
use crate::system::sys_menu::service::MenuService;
use crate::system::sys_org::repository::SeaOrmOrgRepository;
use crate::system::sys_org::service::OrgService;
use crate::system::sys_role::repository::SeaOrmRoleRepository;
use crate::system::sys_role::service::RoleService;
use crate::system::sys_user::repository::SeaOrmUserRepository;
use crate::system::sys_user::service::UserService;
use sea_orm_migration::MigratorTrait;

pub struct App {
    conn: DatabaseConnection,
    /// Directory used to store files uploaded by devices.
    upload_dir: PathBuf,
}

/// Default directory for files uploaded by devices.
pub const DEFAULT_UPLOAD_DIR: &str = "data/device_uploads";

impl App {
    pub async fn new(database_url: &str) -> Result<Self, AppError> {
        let conn = sea_orm::Database::connect(database_url)
            .await
            .map_err(AppError::DatabaseError)?;

        crate::migration::prune_stale_migrations(&conn)
            .await
            .map_err(AppError::DatabaseError)?;

        Migrator::up(&conn, None)
            .await
            .map_err(AppError::DatabaseError)?;

        Ok(Self {
            conn,
            upload_dir: PathBuf::from(DEFAULT_UPLOAD_DIR),
        })
    }

    /// Build an `App` from an already established (and migrated) connection.
    /// Useful for tests that create their own schema.
    pub fn from_connection(conn: DatabaseConnection) -> Self {
        Self {
            conn,
            upload_dir: PathBuf::from(DEFAULT_UPLOAD_DIR),
        }
    }

    /// Same as [`App::from_connection`] with an explicit device upload directory.
    pub fn from_connection_with_upload_dir(
        conn: DatabaseConnection,
        upload_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            conn,
            upload_dir: upload_dir.into(),
        }
    }

    pub fn upload_dir(&self) -> &std::path::Path {
        &self.upload_dir
    }

    pub fn build_state(&self, config: &AppConfig) -> AppState {
        let token_store: Arc<dyn TokenStore> = match config.token_store {
            TokenStoreKind::Redis => {
                let url = config.redis_url();
                tracing::info!("会话令牌存储：Redis");
                Arc::new(RedisTokenStore::new(&url))
            }
            TokenStoreKind::Sqlite => {
                // 会话写进中台自己的库：升级 / 重启服务不掉线，也不需要 Redis。
                tracing::info!("会话令牌存储：SQLite（auth_token 表，重启后会话保留）");
                Arc::new(SqliteTokenStore::new(Arc::new(self.conn.clone())))
            }
            TokenStoreKind::Memory => {
                tracing::warn!(
                    "会话令牌存储：进程内存（未使用 Redis）。重启服务会让所有登录失效，\
                     且不能多实例共享会话。"
                );
                Arc::new(InMemoryTokenStore::new())
            }
        };
        // An explicitly configured `[dog] upload_dir` wins; otherwise fall back
        // to the directory the `App` was constructed with so that
        // `from_connection_with_upload_dir` keeps working outside tests.
        let upload_dir = match config.dog.upload_dir.as_deref().map(str::trim) {
            Some(configured) if !configured.is_empty() => PathBuf::from(configured),
            _ => self.upload_dir.clone(),
        };
        let mut state = self.build_state_full(token_store, &config.jwt_secret, upload_dir);
        if let Some(dir) = config
            .dog
            .release_dir
            .as_deref()
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
        {
            state.release.dir = std::path::PathBuf::from(dir);
        }
        state.release.base_url = config
            .dog
            .release_base_url
            .as_deref()
            .map(str::trim)
            .filter(|base| !base.is_empty())
            .map(str::to_string);
        state.business_api_url = config
            .dog
            .business_api_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_string);
        state.business_api_token = config
            .dog
            .business_api_token
            .as_deref()
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(str::to_string);
        state.shell_api.token = config
            .dog
            .shell_token
            .as_deref()
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(str::to_string);
        state.shell_api.admin_only = config.dog.shell_admin_only.unwrap_or(true);
        // 配置写小了（比如 1s）不能把接口打崩：至少留 5 秒
        state.shell_api.max_timeout_secs = config
            .dog
            .shell_timeout_secs
            .unwrap_or(crate::business::dog::device::shell::MAX_TIMEOUT_SECS)
            .max(crate::business::dog::device::shell::domain::MIN_TIMEOUT_SECS);
        state.shell_api.max_output_bytes = config
            .dog
            .shell_max_output_bytes
            .unwrap_or(crate::business::dog::device::shell::DEFAULT_MAX_OUTPUT_BYTES);
        state
    }

    /// Build the application state with an explicit token store so that tests
    /// can use an in-memory implementation instead of Redis.
    pub fn build_state_with_token_store(
        &self,
        token_store: Arc<dyn TokenStore>,
        jwt_secret: &str,
    ) -> AppState {
        self.build_state_full(token_store, jwt_secret, self.upload_dir.clone())
    }

    fn build_state_full(
        &self,
        token_store: Arc<dyn TokenStore>,
        jwt_secret: &str,
        upload_dir: PathBuf,
    ) -> AppState {
        let conn = Arc::new(self.conn.clone());

        let role_repo: Arc<dyn RoleRepository> = Arc::new(SeaOrmRoleRepository::new(conn.clone()));
        let role_service = Arc::new(RoleService::new(role_repo.clone()));

        let org_repo: Arc<dyn OrgRepository> = Arc::new(SeaOrmOrgRepository::new(conn.clone()));
        let org_service = Arc::new(OrgService::new(org_repo.clone()));

        let user_repo: Arc<dyn UserRepository> = Arc::new(SeaOrmUserRepository::new(conn.clone()));
        let user_service = Arc::new(UserService::new(
            user_repo.clone(),
            role_repo.clone(),
            org_repo.clone(),
        ));

        let sys_dict_repo: Arc<dyn SysDictRepository> =
            Arc::new(SeaOrmSysDictRepository::new(conn.clone()));
        let sys_dict_service = Arc::new(SysDictService::new(sys_dict_repo.clone()));

        let sys_dict_item_repo: Arc<dyn SysDictItemRepository> =
            Arc::new(SeaOrmSysDictItemRepository::new(conn.clone()));
        let sys_dict_item_service = Arc::new(SysDictItemService::new(
            sys_dict_item_repo,
            sys_dict_repo.clone(),
        ));

        let auth_service = Arc::new(AuthService::new(
            user_repo,
            token_store,
            role_repo.clone(),
            jwt_secret,
            sys_dict_item_service.clone(),
        ));

        let menu_repo: Arc<dyn MenuRepository> = Arc::new(SeaOrmMenuRepository::new(conn.clone()));
        let menu_service = Arc::new(MenuService::new(menu_repo.clone(), role_repo.clone()));

        let sys_auth_service = Arc::new(SysAuthService::new(menu_repo, role_repo.clone()));

        let sys_log_repo: Arc<dyn SysLogRepository> =
            Arc::new(SeaOrmSysLogRepository::new(conn.clone()));
        let sys_log_service = Arc::new(SysLogService::new(sys_log_repo));

        let dog_map_repo = SeaOrmDogMapRepository::new(conn.clone());
        let dog_map_service = Arc::new(DogMapService::new(dog_map_repo.clone()));

        let dog_media_repo = SeaOrmDogMediaRepository::new(conn.clone());
        let dog_media_service = Arc::new(DogMediaService::new(dog_media_repo.clone()));

        let dog_model_repo = SeaOrmDogModelRepository::new(conn.clone());
        let dog_model_service = Arc::new(DogModelService::new(dog_model_repo.clone()));

        let dog_config_repo = SeaOrmDogConfigRepository::new(conn.clone());
        let dog_config_service = Arc::new(DogConfigService::new(dog_config_repo.clone()));

        let dog_device_repo = SeaOrmDogDeviceRepository::new(conn.clone());
        let dog_device_service = Arc::new(DogDeviceService::new(dog_device_repo));

        let dog_statistics_service = Arc::new(DogStatisticsService::new(
            dog_map_repo,
            dog_model_repo,
            dog_media_repo,
            dog_config_repo,
        ));

        let release_dir = upload_dir.join("releases");
        AppState {
            user_service,
            role_service,
            auth_service,
            menu_service,
            org_service,
            sys_auth_service,
            sys_dict_service,
            sys_dict_item_service,
            sys_log_service,
            dog_map_service,
            dog_media_service,
            dog_model_service,
            dog_config_service,
            dog_device_service,
            dog_statistics_service,
            upload_dir,
            business_api_url: None,
            business_api_token: None,
            business_http: business_http_client(),
            control_channel: crate::business::dog::device::control_channel::ControlChannel::new(),
            shell_api: crate::business::dog::device::shell::ShellApi::new(conn),
            release: crate::business::dog::device::release::ReleaseApi::new(
                release_dir,
                jwt_secret.as_bytes().to_vec(),
            ),
        }
    }

    pub async fn run(self, config: &AppConfig, addr: SocketAddr) -> Result<(), AppError> {
        let state = self.build_state(config);
        let router =
            crate::api::static_site::attach(create_router(state), config.static_dir().as_deref());

        let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))
            .expect("Failed to create socket");
        if let Err(e) = socket.set_reuse_address(true) {
            tracing::warn!("Failed to set SO_REUSEADDR: {}", e);
        }
        if let Err(e) = socket.set_reuse_port(true) {
            tracing::warn!("Failed to set SO_REUSEPORT: {}", e);
        }
        socket
            .bind(&socket2::SockAddr::from(addr))
            .expect("Failed to bind to address");
        socket.listen(1024).expect("Failed to listen on socket");
        socket
            .set_nonblocking(true)
            .expect("Failed to set non-blocking mode");
        let std_listener: std::net::TcpListener = socket.into();
        let listener = tokio::net::TcpListener::from_std(std_listener)
            .expect("Failed to create tokio listener");

        tracing::info!("Server running on http://{}", addr);
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .expect("Server failed");

        Ok(())
    }
}

/// 中台调用业务平台的 HTTP 客户端。
///
/// 超时必须显式设置：`reqwest` 默认无总超时，业务平台 hang 住时会把中台请求
/// 一起挂住；连接复用则避免每次操作重新握手。
fn business_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .unwrap_or_default()
}

pub fn database_url() -> String {
    std::env::var("DATABASE_URL").unwrap_or_else(|_| "sqlite:data/users.db".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DogConfig, RedisConfig, ServerConfig, TokenStoreKind};

    fn config_with(upload_dir: Option<&str>) -> AppConfig {
        AppConfig {
            server: ServerConfig {
                host: "127.0.0.1".to_string(),
                port: 0,
                static_dir: None,
            },
            redis: Some(RedisConfig {
                host: "localhost".to_string(),
                port: 6379,
                password: String::new(),
            }),
            token_store: TokenStoreKind::Memory,
            jwt_secret: "test-secret".to_string(),
            database_url: "sqlite::memory:".to_string(),
            dog: DogConfig {
                upload_dir: upload_dir.map(str::to_string),
                business_api_url: None,
                business_api_token: None,
                shell_token: None,
                shell_admin_only: None,
                shell_timeout_secs: None,
                shell_max_output_bytes: None,
                release_dir: None,
                release_base_url: None,
            },
        }
    }

    #[tokio::test]
    async fn explicit_upload_dir_survives_build_state() {
        let conn = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
        let app = App::from_connection_with_upload_dir(conn, "/tmp/rust_admin_explicit_uploads");
        let state = app.build_state_with_token_store(
            Arc::new(crate::system::auth::repository::RedisTokenStore::new(
                "redis://127.0.0.1:6379",
            )),
            "test-secret",
        );

        assert_eq!(
            state.upload_dir,
            std::path::Path::new("/tmp/rust_admin_explicit_uploads")
        );
    }

    #[tokio::test]
    async fn configured_upload_dir_overrides_the_default() {
        let conn = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
        let app = App::from_connection(conn);
        let state = app.build_state(&config_with(Some("/tmp/rust_admin_configured")));

        assert_eq!(
            state.upload_dir,
            std::path::Path::new("/tmp/rust_admin_configured")
        );
    }

    #[tokio::test]
    async fn empty_configured_upload_dir_falls_back_to_app_default() {
        let conn = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
        let app = App::from_connection(conn);
        let state = app.build_state(&config_with(None));

        assert_eq!(state.upload_dir, std::path::Path::new(DEFAULT_UPLOAD_DIR));
    }
}
