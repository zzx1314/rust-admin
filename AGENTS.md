# AGENTS.md — rust-admin

> 本文件是**常驻规则**（结构 / 命令 / 密钥 / 必须守住的约束速查）。
> 每条的背景、事故复盘、回归测试名与代码位置都在 [`docs/agent-playbook.md`](docs/agent-playbook.md)：
> **改某个模块前先在 playbook 里 `grep` 对应关键词**（playbook 顶部有主题索引）。
> 子项目另有自己的详细 AGENTS.md（见文末表格）。

## Project Structure

```
./
├── backend/          # Rust REST API (axum + sea-orm + SQLite)
├── business/         # Standalone robot-dog service: parks/devices/tasks/routes + console
│   ├── backpack_dashboard/  # Board-side backpack Agent (Python/FastAPI + RKNN + dashboard)
│   └── shell-agent/         # Standalone remote shell agent for 中台 (own binary + systemd unit)
└── frontend/         # Vue 3 admin panel (vue-pure-admin-max)
```

## Commands

### Backend (Rust)
```bash
cd backend
./run.sh                     # Run API server (port 3000); exports the required secrets first
cargo run                    # Same, but requires APP_JWT_SECRET to be exported
cargo test                   # Run all tests
cargo clippy -- -D warnings  # Lint
```

### Frontend (Vue)
```bash
cd frontend
pnpm dev                     # Dev server
pnpm build                   # Production build
pnpm lint                    # Lint (required before commit)
```

### Running Both
No combined command — run backend and frontend in separate terminals:
```bash
# Terminal 1
cd backend && cargo run

# Terminal 2
cd frontend && pnpm dev
```

### 业务平台 / 客户端 / 板端 / 移动端
见 `business/README.md`（服务端 `business/server`、客户端 `business/client`、控制台 `business/web`）、
`business/backpack_dashboard/AGENTS.md`（板端 Python Agent）。移动端（`business/mobile`）Android 打包 /
签名 / 安装流程见 `business/mobile/README.md`「Android 打包与安装（正式流程）」（注意用 JDK 21，
否则 Gradle 会在 `:buildSrc` 报 `25.0.1`）。回归测试常用：
`python3 business/backpack_dashboard/backend/tools/{detect_lifecycle,plan_count,record,speak,photo,lights,phone}_selftest.py`、
`cd business/client && cargo test`、`cd business/server && cargo test`。

## API Integration

Frontend proxies `/api` → `http://127.0.0.1:3000` (configured in `frontend/vite.config.ts`).
OAuth2 token endpoint: `/api/token` with Bearer token in Authorization header.

Device onboarding, gateways and task/route management are owned by the
`business/` service (see `business/README.md`). The root backend exposes only
the resource domains listed in `DOG.md`.

中台 ↔ 业务平台两条链路共用服务令牌：`APP_DOG__BUSINESS_API_TOKEN` == `ROBODOG_SERVICE_TOKEN`。
业务平台有出站时用反向控制信道 `GET /api/dogDevice/control-plane/ws`（`ROBODOG_ZENTAI_WS_URL`），
否则走中台直连 HTTP。

## Secrets

`backend/config/config.toml` is committed and holds **no** secrets. Required
environment variable: `APP_JWT_SECRET` (≥32 bytes). Optional:
`APP_REDIS_PASSWORD`, `APP_CONFIG_FILE`, `APP_DOG__BUSINESS_API_TOKEN`。
Any config key can be overridden with `APP_<SECTION>__<KEY>`.
`backend/run.sh` exports the required secret (and probes Redis for
`APP_REDIS_PASSWORD`; compose Redis uses `123456`). 配置文件查找顺序
`APP_CONFIG_FILE` → `./config/config.toml` → `<exe dir>/config/config.toml`（别用 `env!("CARGO_MANIFEST_DIR")`）。

会话后端：默认 Redis；`APP_TOKEN_STORE=sqlite` 写中台库 `auth_token`（重启不掉线，生产用）；
`memory` 重启全员重登。生产 `deploy/external-hz/config/zentai.config.toml` 必须是 `sqlite`，
`zentai.env` 的 `APP_JWT_SECRET` 跨重启稳定，`install.sh` 不碰 `data/`。

`DASHSCOPE_API_KEY`（云端 AI）：环境变量或板端 `backend/dashscope_api_key`（600，gitignore），**绝不进仓库或接口响应**。

## Deployment（速查）

外网正式：`root@39.107.55.13`，`/opt/hz/rust-admin`，中台 `:3007`，业务平台 `https://39.107.55.13:3443`
（公网 3008 已关）。按组件发布：`./deploy/external-hz/push.sh [--all|--plan|--only <组件>]`
（组件 `zentai-server/zentai-web/robodog-server/robodog-web/mediamtx`；`install.sh` 按组件先停再装再启；
`MANIFEST` 是唯一依据；读不到 `DEPLOY_REV` 全量；板端不在发布里）。
设备客户端 `wss://39.107.55.13:3443` + `server.tls_ca`（自签证书必须钉住）。
**任务执行期间不要发版**（发业务前端也会重启后端、踢设备连接）。
背包主力机 `.236`（`ssh -p 3002 root@39.107.55.13`），备用 `.246`（`-p 3006`）；进机器先读 SN 分区
`cat /dev/mmcblk0p5 | strings | head -1`。现场机器人本体 `192.168.234.234`（Orin）/ `.1`（RK3588）见
`deploy/robodog-body.md`（急停卡死 §10；`.234` 时钟回退 1970 导致 4013/5009 全断 §12）。`.246` 不在现场时可用 `deploy/backpack-sim/` 复刻。

## 关键约束速查（改模块前先 grep playbook）

### 中台后端 `backend/`
- **地图状态/版本只有中台一个主库**：业务平台只照搬（`sync_map_statuses` 不改 `park_id`/`owner_user_id`，不再写已归档）。
  带 id 上传：未发布原地覆盖，已发布/已归档自动新建下一版；publish 归档同图旧版；派生/发布异步对齐业务库
  （失败不影响发布）；自愈只做认得回的（活链接绝不改写、死链接原地升级、认不回来才新建）。
- **地图包**：根目录 `map.pgm` 绝不写；编辑写 `map_edit/`；橡皮擦只写 254 并追加 `edit_info.json` 的
  `erase_areas`；禁止区域整表替换、几何变了先按原图还原旧位置；恢复原图重置 `edit_info.json`；
  刚建好的图无 `map_edit/map.pgm` 要从根图派生。`GET /api/map-versions/{id}/package` 默认**瘦包**
  （`*.pgm`/`*.yaml`/`map_edit/edit_info.json`，没有栅格/yaml 回退整包），`?full=1` 才整包；
  等待回执超时 240/250/260s（业务平台/中台/前端）。
- **园区**：删除先校验关联（设备/路线/未结束任务/排班/绑定地图 >0 直接 400），专属表删、历史数据只清
  `park_id`；`park_map_bindings` 多图绑定，默认图必在集合内；请求不带 `mapVersionIds` 不动已有绑定；
  `parks.map_version_id` 仍是默认基线；共用地图只校验使用权不改归属；`map_versions.park_id` 是单值主归属。
- **标注 markers**：只读透传中台 `dog_map_marker`，不落业务库；定位分母用 `mapWidth/mapHeight`（不是 `/raster` 缩放后尺寸）；
  `markers` 层 `pointer-events:none`；读不到返回空数组。
- **设备/指令**：长任务（同步媒体 / 回传录像 / 同步地图）走 `forward` + `pending` 审计 + 进度/结果回写
  （`requestId` 在 `params.params.requestId`）；`audit::update_from_device` 进度只改 `pending` 行；
  `is_long_task_action` 认这三条；重试/并发用原子 CAS。
- **工单/告警**：工单服务端分页（`?page&pageSize`，上限 200）+ `/workorders/stats`，看板每列只放最近一页，
  导出拉全量，`?focus=<id>` 直接按 id 取；责任人 `staff.user_id` 唯一，系统单归属责任人+管理员，未绑账号则公共待办。
  告警白名单位于 `gateway::handle_device_event`（落库前过滤，只认码值）；`alert_only_in_task` 默认开
  （只有执行计划期间的告警建单推群，`battery:` 低电例外，边沿触发）；去重键必须结构化 `alerts.dedup_key`。
- **企业微信**：webhook 在平台 `settings.wecom_webhook`（secret 掩码，环境变量兜底）；证据图 `msgtype=image`
  贴卡片发，base64/≤2MB/JPG-PNG/md5（base64 前）校验，不嵌 markdown，不存 payload；正文不写置信度；
  推成功才发 `ai_cleanup`，关窗后靠 `AiPatrol.recent`（30min）；`evidence_cleanup` 只认 `ai:` 键。
- **密码/鉴权**：统一 `common::password`（bcrypt cost12，兼容 `{MD5}`，上限 72 字节）；中台会话存 sqlite（见 Secrets）。
- **远程终端 / 发布包**：`business/shell-agent` 独立进程，默认关闭（`APP_DOG__SHELL_TOKEN` + `SHELL_AGENT_ENABLED=1`），
  握手校验设备编号 + service token，跨设备帧丢弃；超时/取消/断线杀进程组并落 `interrupted`；台账 `dog_shell_exec` 30 天；
  同设备最多 3 并发、无 PTY。`releases/dispatch` 生成 15 分钟 HMAC 链接（签名覆盖文件名、白名单、Range、sha256 先校验后安装）；
  `install-backpack-agent` 覆盖代码前删仓库样例数据、排除运行数据目录，restart 后还要验 `systemctl is-active` + `GET /api/temp`，失败给回滚提示。
- **预配置 TLS**：`use_preconfigured_tls` 只接受裸 `rustls::ClientConfig`，统一走 `tls::platform_client()`，别 `unwrap_or_default()` 兜底。

### 业务平台 / 设备客户端 `business/`
- **单设备单任务**：执行中/已暂停都算占用；所有下发路过 `device_busy_task` + 并发 `UPDATE ... WHERE NOT EXISTS`；
  同任务重发用 `exclude_task_id`；`ctrl_source=3` 让位给占用门禁（空闲时被别人抢权照旧拦）；`BUSY_MARKER`/`13897` 不算航点失败。
- **计划状态**：`publish_status`（默认已发布）决定自动调度；草稿不自动下发/不报窗口未执行；人工 dispatch 不受限。
- **下发前地图门禁**：`devices.body_maps`（15min 新鲜）+ 候选集合与客户端 `resolve` 一致；未知≠没有（老客户端/无绑定图放行）；
  本体正载着该图（`active_map_id`）直接放行；到点/上线补发只留痕不报错。
- **下发前背包服务门禁**：`devices.backpack_ok`/`backpack_at`（客户端 30s 探 `/api/cameras` 随心跳报，5min 新鲜）；
  计划含依赖板端 Agent 的动作（AI/拍照/录像/播报/测温/灯光，按真下发的 `routeData` 判）且报过异常 → 400/保持待执行，
  纯导航不拦；未知（老客户端/过期/sim）≠ 没有；动作判据与客户端解码器一致。
- **异常处理顺序**：`is_cancel_failure` 先短路（取消永不算定位失败）；`is_untouchable_failure`
  （定位/低电/急停/掉线/取消/能力忙/本体未就绪）不套航点策略；航点策略（跳过继续 / 重试 N 次 / 终止）
  **不受熔断限制**，目标点取 `max(resume_index, waypoint_round_start)`；定位重试受
  `fail_streak >= ROBODOG_AUTO_RETRY_BREAKER` 熔断；人工下发/拖回待执行只清 `auto_retry_count`，不清 `fail_streak`；
  「已暂停 → 异常」只落库 + 留痕，不自动重派。`task_events.actor` 记操作人。
- **断点与失败点**：`failedIndex`（客户端明确上报）优先算断点，不写 `last_waypoint_index`；
  `waypointIndex` 语义=最近到过，前跳只认到点/返程阶段；`tasks.resume_index` 与 `last_waypoint_index`
  按阶段算；全点走完 `resume_index=NULL` 续跑 400；
  异常 `progress` 不写死 100（客户端按完成比例，平台 `sanitize_abnormal_progress` 兜底）。
- **跳过记账**：`skipped_waypoints` + `skipped_waypoint_indexes` 只在「执行中→异常」同一 CAS 写，新一轮
  （`startIndex=0`/人工下发/拖回待执行）清零，「已完成」不清零；前端横幅/角标/地图红圈都读它。
- **快照冻结**：`tasks.route_snapshot` 在下发前冻结（REST 与心跳补发两处），`GET /tasks/{id}` 返回、列表不带；
  监控地图/闭环判据用 `routeOf/mapOf` 优先快照。
- **执行期（客户端）**：导航模式（默认 `task_mode=navigation`，`5000 kind=2` 按到点作业切段）与
  `patrol`（`kind=4` 备选）并存；段内 `detail_index` 不是路线下标（`route_index` 换算）；
  段尾 `holding_point` 不算离开航点；终态只在 runner 收尾上报；返程回起步位姿（`task-start-poses.json`，续跑沿用最初），
  返程帧一律 `patrol.returning`；返程段也要对齐控制权。
- **看门狗/强恢复**：起步/卡住判定用 1315 `still_for`/里程（`mile_data` 可能恒 0）；阶段限定行进阶段；
  60s 没动 → `1204` + `1302 cmd=62` + `5004`→`5006`；150s → 重启 `dog_task`（一条任务一次，`restart_enabled` 可关，
  重启后 `ensure_localized`）；段预算含进入腿与起步位姿，超时但近 20s 动过可延长 ≤2 次；
  `1302 cmd=62` 只在真要 `4030` 前发；`13897` 首重试只补 `1204`；暂停期间不判任何看门狗且平台不自动重派。
- **定位（客户端）**：`ensure_localized` 快路径用 3s 内快照；定位从非就绪回到 `100` 后
  `POSE_READY_SETTLE`(1s) 窗内的 `1401` 不当起步位姿（本体位姿复位晚一两帧，否则返航回建图起点）；
  `locate_flight` 全局唯一（含不同图），
  `120/121` 期间绝不发新 `4030`；`LocateSettle`（先见非 100 再见 100，或连续满 5s）；
  `active_map` 留痕条件 = `boot_id` 未变 + `loc=100` + 目录仍在 4013（按 `target` 本体目录名）；
  人工遥控留痕（`manual_drive_at`，只认空闲时动、不靠 `ctrl_source=1` 判断）→ 只切模式不重载；
  `210`/`203` 不自动重载；看门狗受 `ctrl_source=3` + `moved_at`(120s，靠 speed/里程) 守卫；
  一条派单最多载一次图（`122` 不再载）；`restart_locate_before_load` 仅换图且默认关。
- **取消/残留任务**：`5002` 回 `5003` 不等于收掉，以 5009 idle 为准并登记孤儿簿 60s 补；
  `clear_body_task` 阶梯（`5002`→`5004+5002`→`5006+5002`，`ROBODOG_CLEAR_FOREIGN_TASK=0` 关闭），
  调用前必须确认无 runner/active/不在建图。
- **断链/重复下发/重连**：`BODY_LINK_LOST` 立即失败快收尾；旧 runner `mark_superseded` 后不动共享状态；
  进程级 `runtime`（`state/active/local_runner/monitor/...`）不可挪回 `run_client`；常驻 `outbox`
  断线缓冲 64 条、重连 1s 内补进度；重连不重建 runner。
- **长指令/派单**：`下发地图 / 同步地图 / 同步媒体` 后台执行 + `long_command_gate` 单锁（第二条直接回「上一条还在执行」）；
  `task_dispatch` 后台 + `dispatch_gate`，取消记 `cancel_while_dispatching` 并在检查点收口；
  派单不空转等帧（3s 快照）；下发中 5s 进度报「任务下发中」，别当孤儿清上下文。
- **低电**：执行期 `low_battery_abort`（5s、可信读数 `battery_fresh`、双电池取低）→ `5002` + 返航
  （返充电 `5014`，其余静默返起步位姿，返航段不判）；结论含「低电」触发不可重派；巡检 `kind=4` 交给本体；
  平台 `battery_threshold` ≥ 客户端 `min_recharge_battery` 才能先收到群告警。
- **动作执行（全在客户端）**：到点/段级语义、`AiPatrol`、`Recorder`、`Photo`、`Thermal`、`Speak`、`PointLights`
  的起停时机与红线见 playbook「航点 AI / 录像 / 拍照 / 测温 / 语音播报 / 航点灯光」各段；
  三段通用红线：**失败绝不影响巡检**、**5009 幂等**、**任务结果（录像/照片）不进中台媒体**。
- **AI**：多模型同点并发（每动作各自 `scene/engine/model/cams`；`aiCameras` ≤5，空=不下发；老板按切片降级）；
  航段目标占比过滤（`aiLegBoxRatioEnabled` 默认关 + `aiLegMinBoxRatio`/`aiLegMaxBoxRatio`，占比=框面积/整帧面积，
  存在性+数量都过滤，板端 `_emit` / 客户端 / 服务端三处同口径）；
  模型包缺失跳过并留 `task_events`（**未知≠不存在**：读不到目录一律放行）；`count` 只告警数量不一致，
  `notifyWhenCountOk` 只推企业微信群不落告警/工单；关窗不等于立刻下结论（`CLOSE_GRACE`=12s）；
  段窗 `scope=leg` 1800s 且换窗当场结算；证据按模型+label 分（整帧多模型带 `<模型>__` 前缀）；
  命中先挂起等 `plan_hit.evidence`（8s 兜底），晚到用 `ai_evidence` 补且按 label 认领；
  媒体归档默认关（`media_capture_enabled=0`）；`keep_evidence` 打开后所有清理路径都跳过。
- **媒体/录像/照片**：`同步媒体` 回传是清空 `pt<n>/`（不按帧数截断）；录像板端 `use_editlist=0`、
  `CAPTURE_GOP`=1s、空壳(<4KB 且无 mvhd)丢弃、切片带 `%03d`、回传按需且上传成功才删；
  拍照到点同步一次、板端留存 72h；`finish_plan` 终态删计划目录、`sweep_stale_plans` 3 天兜底。
- **口播/对讲/灯光**：播报白名单 `normalizeSpeakText` 共用，停播排在慢操作（拍照/录像 flush）之前，
  同点先航点后航段；呼叫不幂等；网页对讲一次一路、不落库、收尾必发 `phone_stream stop`、必须 https；
  灯光计划勾任一盏则计划为准，夜间判定只在板端，LED 走 `systemd alarmlight`（SIGINT 才熄），
  `PointLights::finish_task` 收尾、`LIGHT_MAX_ON_SECS` 看门狗。
- **视频**：只有 WebRTC（mediamtx + 同源 WHEP `/api/backpack/whep/<stream>/whep`）；`video/ws` 只做在场心跳；
  `transport` 只可能 `rtsp`；RTSP 写入按 24KB/60ms 聚合；画质在板端自适应，
  默认档位来自平台 `video_relay_profile` / `video_relay_auto_degrade`。
- **地图与路线**：终点停靠净空 ≥0.5m、航点 <0.15m 发布拒；航段采样（连续占据 ≥0.5m / 未知 ≥5m 拒）；
  不可通行值是 128（不是 205）；航点/航段坐标用冻结快照；换地图基线仅草稿且必须已清空航点与动作；
  规划路径进程内缓存（1Hz/形状去重/20s 保活/600 点，按 taskCode+frame），只画 `map` 系；
  规划线覆盖到本段目标时剩余直连照画虚线；前端缩放/尺寸按屏幕像素反缩。
- **路线编辑器**：见 playbook「工作区布局 / 航段中间插点」——窄屏只减内容不折行，`dense-*` 累加，
  ResizeObserver 挂 `watch(toolbarRef)`，不用 `@container`/`scrollWidth`；点航段插点按屏幕像素 ±12px；
  选择模式不在航段上 `setPointerCapture`；插点保留段任务在前半段、新点途经 `dwell=0`；
  复制任务按钮只搬对应表（航点/航段分开）。

### 板端 `business/backpack_dashboard/`
- `detect/start|stop|config` 互斥（`_lifecycle`），客户端对「已在运行/未运行」有兜底重试；
  起流默认档位由平台下发；每动作相机 / 多模型 / 证据分目录规则与平台侧同口径（见 playbook）；
- 其它（录像、拍照、测温、播报、灯光、对讲、relay）参数与红线见 `business/backpack_dashboard/AGENTS.md`
  与 playbook 对应小节；统一回归 `backend/tools/*_selftest.py`。

### 前端 / 控制台
- `frontend/AGENTS.md`、`business/web` 约定 + 根 playbook 的布局/交互红线；说明/提示语一律「信息图标 + 悬停气泡」
  （`AppIcon name="info"` + title，共享常量别复制多份），错误/阻塞提示仍用可见 `warn`/`bad`。

## Important Notes

- **Backend**: SQLite database at `backend/data/users.db`; session storage is
  Redis by default, the `auth_token` table of that DB with
  `APP_TOKEN_STORE=sqlite` (survives restarts, used in production), or process
  memory with `APP_TOKEN_STORE=memory`
- **Frontend**: Requires Node 18+/pnpm 9+, 4GB RAM for dev, 8GB for build
- Both projects have pre-commit hooks — run lint before committing
- Backend tests use UUID-based temporary database files
- Map uploads land in `[dog] upload_dir` (default `backend/data/device_uploads/maps`)

## When to Use Which AGENTS.md / 文档

| Task | Read |
|------|------|
| 任何改动前 | 本文 + 先在 `docs/agent-playbook.md` grep 相关关键词 |
| Backend code changes | `backend/AGENTS.md` |
| Frontend code changes | `frontend/AGENTS.md` |
| Robot-dog park/device/task/route changes | `business/README.md` |
| Backpack board Agent (Python, RKNN, cameras) | `business/backpack_dashboard/AGENTS.md` |
| 中台资源域（地图/模型/媒体/配置） | `DOG.md` |
| 现场部署 / 事故复盘 | `deploy/README.md`、`deploy/robodog-body.md`、`business/docs/*.md` |
