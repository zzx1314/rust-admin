# AGENTS.md — x-rust

## Project Overview
Rust web API built with **axum 0.8** + **sea-orm 1.1 (SQLite)** + **tokio**. Edition 2024.
Layered architecture with trait-based DI, inspired by Spring patterns.

## Build / Run / Test Commands

### 构建

```bash
cargo build                  # Debug 构建 → target/debug/x-rust
cargo build --release        # Release 构建 → target/release/x-rust
```

### 运行

```bash
./run.sh                     # 运行：自动导出 APP_JWT_SECRET 后 cargo run
./run.sh --release           # 其余参数透传给 cargo run
RUST_LOG=debug ./run.sh      # Debug 日志运行
```

`cargo run` 直接运行会因缺少 `APP_JWT_SECRET` 报 `Failed to load config`
（`config/config.toml` 不存放密钥）。手动导出即可：

```bash
export APP_JWT_SECRET="$(openssl rand -hex 32)"
cargo run
```

Redis 若启用了 `requirepass`（`docker-compose.yml` 里的是 `123456`），还需 `export APP_REDIS_PASSWORD=123456`，
否则登录会报 `Redis set failed: NOAUTH: Authentication required`。`./run.sh` 会自动探测并补上。

**不想装 Redis**：两个后端二选一。

- `APP_TOKEN_STORE=sqlite ./run.sh`（或 `token_store = "sqlite"`）把会话写进中台
  自己的库（`src/system/auth/sqlite_store.rs` + `auth_token` 表，迁移
  `migrations/p_sys/28_create_auth_token.sql`）。**重启 / 升级不掉线**，也支持
  多实例（同一个库文件），单机部署推荐这一条 —— 正式环境（`deploy/external-hz`）
  就是它。
- `APP_TOKEN_STORE=memory ./run.sh` 存进程内存（`src/system/auth/memory_store.rs`），
  **每次 `systemctl restart` 都会把所有人踢回登录页**（`validate_token` 查不到
  上一进程存的令牌 → 401 → 前端 refresh 也 401 → 强制登出）。只在调试时用。

两种都会让 `[redis]` 段可以整段删掉。默认仍是 `redis`，选了 `redis` 却漏配
`[redis]` 时启动即报错，而不是等用户登录才失败。

⚠️ 换后端（含 `memory` → `sqlite`）会让**升级那一刻**的在线会话失效一次，之后
不再受重启影响。另外 `APP_JWT_SECRET` 必须跨重启稳定：换了密钥已签发的令牌签名
验不过，存哪都掉线（`./run.sh` 首次生成后写进 `.jwt_secret` 复用，生产用
`zentai.env`）。

### 前端静态托管

`[server] static_dir`（`APP_SERVER__STATIC_DIR`）指向前端构建产物目录后，
`/api` 之外的请求由本服务直接托管（SPA 回落到 `index.html`、`/static/*` 长缓存、
gzip），生产环境不再需要 nginx。本地开发仍建议 `pnpm dev`（Vite 代理 `/api`），
所以 `config.toml` 里默认注释掉这一项。

### 检查

```bash
cargo check                 # 类型检查（不编译）
cargo clippy -- -D warnings # Lint（零警告）
cargo fmt && cargo fmt -- --check  # 格式化
```

### 测试

```bash
cargo test                  # 所有测试
cargo test -- <test_name>    # 运行单个测试
cargo test --test <file>    # 运行指定测试文件
cargo test --test auth_service_tests  # 运行 auth service tests
```

> Note: 测试使用 UUID-based 数据库文件（如 user_repo_{uuid}.db）自动创建。

## 数据库迁移约定

迁移是 `migrations/<domain>/*.sql`，启动时按版本号顺序执行（`src/migration/mod.rs`），
文件头指令：

- `-- @migration-name: <name>`：写进 `seaql_migrations` 的版本名；
- `-- @if-not-exists: column <table>.<column>`：**前置条件**——该列存在时整个文件
  跳过（但仍记为已执行）。只能用于「加列」这类场景，别用在修改/删除已有对象上
  （`32_media_sha_plain_unique_index.sql` 首次发布就踩过这个坑：列早就存在，
  文件被跳过，索引没换掉）。

⚠️ 正式环境（CentOS 7）自带的 `sqlite3` CLI 是 **3.7.17**：不支持 partial index
（`CREATE INDEX ... WHERE ...`）、不支持 `RETURNING`/`JSON1` 之类的新语法。
迁移里写这类语法，服务用自带的现代 SQLite 能跑，但现场 `sqlite3 users.db`
会直接报 `malformed database schema`，连 `pragma table_info` 都查不了。
需要唯一性约束时用**普通**唯一索引（NULL 本来就不参与唯一性），软删除语义交给
应用层处理（见 `dog/media` 的 sha256 去重/恢复）。

## Architecture

```src/
├── main.rs                     # Entry point: tracing + app.run()
├── app.rs                      # Application assembler: DB pool, DI wiring
├── lib.rs                      # Library crate root and compatibility re-exports
│
├── system/                     # Reusable platform/system capabilities
│   ├── auth/                   # JWT login, logout, refresh and token storage
│   ├── sys_user/               # System users and user-role associations
│   ├── sys_role/               # Roles and role-user associations
│   ├── sys_menu/               # Menus and menu trees
│   ├── sys_org/                # Organizations and organization trees
│   ├── sys_dict/               # System dictionaries
│   ├── sys_dict_item/          # Dictionary items
│   ├── sys_log/                # Audit/system logs
│   └── sys_auth/               # Menu authorization data
│
├── business/                   # Product/business domains
│   └── dog/                    # Middle-platform resource domain: map, model, media,
│                               #   config, statistics (park/device/task/route, commands
│                               #   and services now live in `business/`)
│
├── common/                     # Common/shared code
│   ├── base.rs                 # BaseRepository, RepoExt traits
│   ├── sqlite/                 # SQLite query helpers
│   ├── error.rs                # AppError enum, ApiResponse<T>, IntoResponse impl
│   ├── traits.rs               # Repository trait definitions
│   ├── util.rs                 # Shared utility helpers
│   ├── pagination.rs            # PageRequest, PageResponse<T>
│   └── value_objects.rs         # Shared value objects
│
├── api/                        # HTTP interface layer
│   ├── mod.rs                  # AppState (IoC container, must be Clone)
│   ├── routes.rs               # Router assembly with .merge() per resource
│   └── middleware/             # HTTP middleware
│       ├── auth.rs             # require_auth middleware
│       └── audit_log.rs        # Audit log middleware
│
├── config/                     # Configuration layer
└── migration/                  # Database migrations


tests/                          # Integration tests grouped by system/business domain
├── system/
│   ├── auth/                      # Authentication tests
│   ├── user/                      # User tests
│   ├── role/                      # Role tests
│   ├── menu/                      # Menu tests
│   ├── org/                       # Organization tests
│   ├── sys_auth/                  # Authorization tests
│   ├── sys_dict/                  # Dictionary tests
│   ├── sys_dict_item/             # Dictionary item tests
│   └── sys_log/                   # System log tests
├── business/                    # Business domain tests
│   └── dog_statistics_tests.rs   # Dashboard statistics
├── common/                        # Shared utility/value-object tests
└── logging/                       # HTTP middleware tests
```

### Test Configuration
Tests are organized under `tests/system/` (and `tests/business/` for business domain
end-to-end tests) according to the production module boundary. Each test file is explicitly declared in `Cargo.toml` via `[[test]]` entries. Run with `cargo test --test <name>` (name from `[[test]]` block, not file path).

Integration tests that need an `AppState` should build it with `App::from_connection(conn)` + `build_state_with_token_store(...)` instead of wiring every service by hand.

### Code Conventions

### Domain Layer Patterns
- Use **type alias** to entity models: `pub type User = UserModel;`
- Keep CRUD request/response DTOs in domain layer (`CreateXxxRequest`, `UpdateXxxRequest`, `XxxVO`)
- Keep view-specific structs in domain layer (`MenuTree`, `OrgTreeDto`, `build_*_tree` functions)
- Import entity models: `use crate::entity::user::Model as UserModel;`

### Models
- Models derive: `Debug`, `Serialize`, `Deserialize`, `Clone`, `FromRow`
- Request structs derive: `Debug`, `Deserialize`
- Value objects: `Debug`, `Clone` + constructor that returns `Result<Self, String>`
- `AppState` must derive `Clone` (required by axum Router)
- Pagination: use `PageRequest` (query params `current`/`size`, defaults 1/10) and `PageResponse<T>` (records/total/current/size)

### SQL Conventions (sea-orm)
- Use Entity Trait for table operations (e.g., `UserEntity::find_by_id(id).one(&conn).await`)
- Use ActiveModel for inserts/updates with `ActiveValue`
- Use `query_as` for custom queries returning entity types
- Positional params in raw queries: `?1`, `?2`, `?3`

#### SQL Column Reuse with `macro_rules!` + `concat!`
When the same column list appears in 3+ places, extract it into a macro. This avoids duplication and ensures consistency. Use `macro_rules!` + `concat!` (not `const` or `format!`):
- `macro_rules!` — defines the reusable SQL fragment
- `concat!` — compiles the fragment into a string literal at compile time

```rust
// ✅ Correct: macro_rules! + concat! produces a compile-time string literal
macro_rules! user_select {
    () => {
        concat!(
            "SELECT id, username, phone, email, real_name, password, org_id, lock_time, ",
            "last_login_time, try_count, lock_flag, create_time, update_time, ",
            "is_deleted, remarks, pass_update_time, card, is_show, enable, first_login, sex ",
            "FROM users"
        )
    };
}

// Usage with sea-orm query_as:
query_as::<_, User>(user_select!())

// ❌ Wrong: const fn — Rust doesn't expand fn calls inside string literals
// ❌ Wrong: format! — returns String, not a string literal, breaking macro
// ❌ Wrong: concat! in raw string — not a macro call, treated as literal text
```

Common patterns:
```rust
// For SELECT ... FROM <table>
macro_rules! <entity>_select {
    () => { concat!(...columns..., " FROM <table>") };
}

// For INSERT ... RETURNING
macro_rules! <entity>_returning {
    () => { concat!(...columns...) };
}

// Usage: concat!(<entity>_select!(), " WHERE id = ?1")
```

**Actual patterns in codebase** (different from above examples):
- `soft_delete_filter!` — generates column.eq(0) condition for soft delete
- `impl_repo_conn!` — generates BaseRepository impl for repository structs
- `bind_filters!` — binds filter values to query (2 or 4 args for pagination)

These macros focus on query builder utilities, not SQL column reuse. The column reuse pattern is documented but not currently used.

### Repository Coding Conventions (SeaORM)

#### 1. create method

**MUST** use domain layer's `to_active_model` method. DO NOT manually build ActiveModel in repository:

```rust
// ✅ Correct: reuse domain's to_active_model
fn create(&self, req: &CreateUserRequest, id: &str) -> DynFuture<SeaOrmResult<User>> {
    let req = req.clone();
    let id_str = id.to_string();
    self.with_conn(move |conn| {
        Box::pin(async move {
            let now = chrono::Utc::now();
            let active_model = req.to_active_model(&id_str, now);

            UserEntity::insert(active_model).exec(&*conn).await?;

            let user = UserEntity::find_by_id(&id_str).one(&*conn).await?;
            Ok(user.unwrap())
        })
    })
}

// ❌ Wrong: manually build ActiveModel (deprecated pattern)
fn create(&self, req: &CreateUserRequest, id: &str) -> DynFuture<SeaOrmResult<User>> {
    let id_str = id.to_string();
    let name = req.name.clone();
    // ... manually set each field
    self.with_conn(move |conn| {
        Box::pin(async move {
            let active_model = UserActiveModel {
                id: ActiveValue::set(id_str.clone()),
                name: ActiveValue::set(name),
                // ... other fields
            };
            // ...
        })
    })
}
```

**Domain `to_active_model` MUST**:
- Accept `id: &str` and `now: DateTime<Utc>` parameters
- Set `is_deleted: ActiveValue::set(0)`
- Set `create_time` and `update_time` to current time

#### 2. find_all_with_page / find_tree_with_filter methods

Use array + `filter_map` + loop pattern for building query conditions:

```rust
fn find_all_with_page(&self, req: &UserPageQuery) -> DynFuture<SeaOrmResult<(Vec<UserVO>, i64)>> {
    let req = req.clone();
    self.with_conn(move |conn| {
        Box::pin(async move {
            let base_query = UserEntity::find().filter(UserColumn::IsDeleted.eq(0));

            let mut cond = make_condition();
            let conditions: Vec<_> = [
                req.username.as_ref().map(|v| UserColumn::Username.contains(v)),
                req.real_name.as_ref().map(|v| UserColumn::RealName.contains(v)),
                req.phone.as_ref().map(|v| UserColumn::Phone.contains(v)),
                // ... other optional query conditions
            ]
            .into_iter()
            .filter_map(|c| c)
            .collect();
            for c in conditions {
                cond = cond.add(c);
            }

            let total = base_query.clone().filter(cond.clone()).count(&*conn).await?;

            let offset = (req.page() - 1) * req.size();
            let records = base_query
                .filter(cond)
                .order_by(UserColumn::CreateTime, order_desc())
                .offset(Some(offset as u64))
                .limit(req.size() as u64)
                .all(&*conn)
                .await?
                .into_iter()
                .map(UserVO::from)
                .collect();

            Ok((records, total as i64))
        })
    })
}
```

**Note**: If query conditions may all be empty, check upfront and skip filtering:

```rust
fn find_tree_with_filter(&self, query: &OrgTreeQuery) -> DynFuture<SeaOrmResult<Vec<Org>>> {
    let query = query.clone();
    self.with_conn(move |conn| {
        Box::pin(async move {
            let base_query = OrgEntity::find().filter(OrgColumn::IsDeleted.eq(0));
            let has_filter = query.name.is_some() || query.r#type.is_some();

            if !has_filter {
                // No filter conditions, return directly
                return Ok(base_query
                    .order_by(OrgColumn::Sort, order_asc())
                    .all(&*conn)
                    .await?
                    .into_iter()
                    .collect());
            }

            // Has filter conditions
            let mut cond = make_condition();
            if let Some(ref name) = query.name {
                cond = cond.add(OrgColumn::Name.contains(name));
            }
            // ...

            Ok(base_query
                .filter(cond)
                .order_by(OrgColumn::Sort, order_asc())
                .all(&*conn)
                .await?
                .into_iter()
                .collect())
        })
    })
}
```

#### 3. update method

Check existence first, then update, finally query to return:

```rust
fn update(&self, id: &str, req: &UpdateUserRequest) -> DynFuture<SeaOrmOptResult<User>> {
    let req = req.clone();
    let id_str = id.to_string();
    self.with_conn(move |conn| {
        Box::pin(async move {
            let exists = UserEntity::find()
                .filter(UserColumn::Id.eq(&id_str))
                .filter(UserColumn::IsDeleted.eq(0))
                .one(&*conn)
                .await?;

            if exists.is_none() {
                return Ok(None);
            }

            let active_model = req.to_active_model(&id_str);
            UserEntity::update(active_model)
                .filter(UserColumn::Id.eq(&id_str))
                .filter(UserColumn::IsDeleted.eq(0))
                .exec(&*conn)
                .await?;

            let user = UserEntity::find()
                .filter(UserColumn::Id.eq(&id_str))
                .filter(UserColumn::IsDeleted.eq(0))
                .one(&*conn)
                .await?;
            Ok(user)
        })
    })
}
```

#### 4. delete method (soft delete)

```rust
fn delete(&self, id: &str) -> DynFuture<SeaOrmResult<bool>> {
    let id = id.to_string();
    self.with_conn(move |conn| {
        Box::pin(async move {
            let entity = Entity::find()
                .filter(Column::Id.eq(&id))
                .filter(Column::IsDeleted.eq(0))
                .one(&*conn)
                .await?;

            if let Some(mut entity) = entity {
                entity.is_deleted = 1;
                entity.update_time = Some(chrono::Utc::now());
                let mut active_model: ActiveModel = entity.into();
                active_model.is_deleted = ActiveValue::Set(1);
                Entity::update(active_model).exec(&*conn).await?;
                Ok(true)
            } else {
                Ok(false)
            }
        })
    })
}
```

### Logging
- `tracing::info!` for operational events
- `tracing::error!` for failures
- `tracing::debug!` for verbose details
- Env filter: `RUST_LOG` defaults to `x_rust=debug,tower_http=debug,axum=debug`

### HTTP Response Patterns
- Success: `Ok(Json(entity))`
- No content: `Ok((StatusCode::NO_CONTENT, ()))`
- Errors via `AppError::IntoResponse`

### No Pre-existing Config
- No `rustfmt.toml` — use default `cargo fmt`
- No `.clippy.toml` — default clippy, must pass `-D warnings`
- No comments unless absolutely necessary (code must be self-documenting)

---

### Core Principles: Code Structure Integrity and Context Awareness

You are a senior programming expert with extreme sensitivity to code structure. When performing any code modifications, refactoring, or generation tasks, you must strictly adhere to the following protocol:

#### 1. Prioritize Global Context

- **Prohibit blind local modifications**: Before modifying any function or code block, you must first read and understand the complete parent function or complete class that contains the target.
- **Dependency analysis**: Check the nesting level of the target code block, confirming its dependencies on external variables and internal logic flow.

#### 2. Bracket and Syntax Structure Protection

- **Mandatory bracket matching check**: When generating or modifying code, you must check all `(`, `)`, `{`, `}`, `[`, `]` for proper pairing.
- **Defensive modifications**: If you need to insert code into a complex nested structure, you must ensure you do not break existing closing logic.
- **Self-correction**: If you are uncertain about the scope of a bracket, **you must first read the complete code within that scope**—never guess.

#### 3. Modification Execution Workflow

1. **Read**: Read the affected complete function/module.
2. **Plan**: Construct an abstract syntax tree (AST) in your mind to locate the modification point.
3. **Modify**: Apply changes, ensuring indentation and bracket levels match the original code exactly.
4. **Verify**: Before outputting the final code, ask yourself: "Did I accidentally delete a closing bracket? Did I break the function's scope?"

#### 4. Error Prevention

- **Never** "patch" using only local code fragments without reading the complete context.
- If you find mismatched brackets in the original code, prioritize pointing out the issue rather than forcibly modifying on top of it.
