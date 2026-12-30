# rust-admin 详细规则与事故复盘（playbook）

> 这是 `AGENTS.md` 原来的完整内容（按时间累积的规则 + 事故复盘 + 回归用例名），
> 拆出来是为了不让它每次都占用整个上下文。**常驻红线速查在根 `AGENTS.md`**；
> 动某个模块前在下面「主题索引」里找到关键词，`grep -n "<关键词>" docs/agent-playbook.md` 后按需阅读。
>
> 注意：文中的「见下」「上面」等相对说法，以及「根 AGENTS.md」，指的都是本文件里的上下文；规则口径以最新一段为准。

## 主题索引（grep 关键词）

| 主题 | grep 关键词 |
|---|---|
| 中台与业务 | `反向控制信道` |
| 中台设备台账状态同步 | `中台设备管理的「状态」` |
| 背包实时视频 / WebRTC / mediamtx | `媒体只有一条路` |
| 多背包设备号 / relay 房间 | `多背包按设备编号切换` |
| 视频画质自适应 / 省流档 | `中继画质是` |
| 4G 钉路由 | `平台流量默认被` |
| 航点 AI / ai_start 通道选择 | `航点 AI 识别的「谁去调板端 Agent」` |
| 板端 detect 生命周期互斥 | `三个接口现在互斥` |
| AI checkType / exist / count | `航点动作的` + `checkType` |
| 多模型同点并发 | `一个航点可以配多个` |
| 模型包缺失不许换模型 | `模型包被删` |
| AI 航段窗口 (scope=leg) | `航点 / 航段都能配` |
| AI 相机选择 aiCameras | `用哪几路识别` |
| AI 航段目标占比过滤 | `航段目标占比过滤` |
| AI 关窗宽限 / 晚到结论 | `关窗不等于立刻下结论` |
| AI 存证图 → 中台媒体 | `航点 AI 存证图` |
| 同步媒体（清空目录/状态回报） | `同步媒体` |
| 录像采集 / 回传 | `录像采集` |
| 录像空壳 mp4 | `一帧都没录到` |
| 航点拍照 | `航点拍照` |
| 红外测温 | `航点红外测温` |
| 本体规划路径 / 地图渲染 | `本体规划路径` |
| 任务监控地图缩放/标记尺寸 | `标记尺寸必须按` |
| 语音播报 | `语音播报` |
| 网页对讲 | `电话（对讲）` |
| 灯光 / 补光灯 / 夜间 | `航点灯光` |
| 企业微信推送 | `企业微信告警推送` |
| 责任人 / 工单分页 | `责任人库` / `工单列表` |
| 告警白名单 / 自动派单 | `告警白名单` / `告警自动派单` |
| 低电告警 / 执行中低电返航 | `唯一的例外是低电量` / `执行中低电要停下任务并返航` |
| 单设备单任务 | `一台设备同一时刻只允许一条任务` |
| 地图状态/版本、派生对齐、园区绑图 | `地图状态 / 版本只有中台` / `中台「派生新版本」` / `一个园区可以绑多张地图` |
| 删园区校验 | `删园区先校验关联关系` |
| 中台标注 markers | `中台「标注」点位` |
| 预配置 TLS 坑 | `use_preconfigured_tls` |
| 计划发布状态 | `计划的「发布状态」` |
| 断点续跑 / 失败点 failedIndex | `任务「异常」后可以` / `失败的是哪个点` |
| 定位容错 / 航点异常策略 | `计划级定位容错` / `航点「异常策略」` |
| 跳过航点记账 | `「跳过」跳掉的是作业` |
| 连续失败熔断 | `连续失败熔断` |
| 巡检超时/断链/暂停/重复下发 | `巡检的「超时 / 断链 / 重复下发 / 暂停」` |
| 5002/5003 取消没收掉 | `「`5002` 回了 `5003`」` |
| 导航/巡检形态与返程 | `航线下发形态是配置项` |
| 导航段看门狗 / 强制恢复 | `导航段的段预算要算` / `强制恢复阶梯` |
| 厂商不再给 .1 凭据 | `厂商 2026-12 起不再提供` |
| 航段几何/净空校验 | `航线是「相邻航点直连」` / `原地待命` |
| 不同园区共用地图 | `不同园区可以共用同一张地图基线` |
| 路线换地图基线 | `路线换地图基线` |
| 路线编辑器布局 | `路线编辑器的工作区布局` |
| 航段中间插点 | `航段中间插点` |
| 地图编辑（橡皮擦/禁止区域/恢复原图/瘦包） | `中台擦除的笔画` / `禁止区域` / `恢复原图` / `下发地图` 只回传 |
| 远程终端 shell-agent / 发布包下发 | `远程终端 = 独立 shell 代理` |
| 业务平台登录态 / https 重定向 | `业务平台的登录态` |
| 中台登录态 sqlite | `中台的登录态也要活过重启` |
| 外网部署 / 按组件发布 | `外网正式环境` / `发布是「按组件」的` |
| 背包机 .246/.236 / 隧道 | `背包机` + `.246` / `按 SN 认机器` |
| 现场机器人本体 / 急停 / 控制权 | `现场机器人本体` / `控制权抢不回来` |
| 本体 `.234` 时钟回退 1970（4013/5009 全断） | `时钟回退到 1970` |
| 控制权抢占 ctrl_preempt / controlOwner | `「遥控器拿了控制权，平台没弹提示」` |
| 业务 WS 重连 / 运行时 / outbox | `业务 WS 断线重连不许丢任务上下文` |
| 长任务指令后台执行 | `长任务指令一律后台执行` |
| 定位看门狗 / 载图在飞 / active_map 留痕 | `定位看门狗` / `同一时刻只允许一次载图在飞` / `客户端重启后的第一条任务` |
| AI 识别细节（证据图/cam/清理） | `证据图按类别各一张` / `告警要写清` / `推完即删板端存证` |
| 云端视觉大模型 | `可选云端视觉大模型` |
| 巡检/导航细节（返程、预算、定位丢失） | `「原地待命」的停车位` / `航点进不去` |

---

# AGENTS.md — rust-admin

Monorepo containing a Rust backend API, a Vue 3 frontend admin panel and the standalone `business/` robot-dog service (Rust backend + Vue console).

## Project Structure

```
./
├── backend/          # Rust REST API (axum + sea-orm + SQLite)
├── business/         # Standalone robot-dog service: parks/devices/tasks/routes + console
│   ├── backpack_dashboard/  # Board-side backpack Agent (Python/FastAPI + RKNN + dashboard)
│   └── shell-agent/         # Standalone remote shell agent for 中台 (own binary + systemd unit)
└── frontend/         # Vue 3 admin panel (vue-pure-admin-max)
```

**Each subproject has its own detailed AGENTS.md — always read those first for domain-specific guidance:**
- `backend/AGENTS.md` — Rust backend patterns, SeaORM conventions, test structure
- `frontend/AGENTS.md` — Vue/TypeScript frontend patterns, component conventions
- `business/README.md` — standalone robot-dog service (parks, devices, tasks, routes)
- `business/backpack_dashboard/AGENTS.md` — board backpack Agent (Python + RKNN, `.246`)
- `DOG.md` — middle-platform resource module (maps, models, media, config)

## Commands

### Backend (Rust)
```bash
cd backend
./run.sh                     # Run API server (port 3000); exports the required secrets first
cargo run                    # Same, but requires APP_JWT_SECRET to be exported
cargo test                   # Run all tests
cargo clippy -- -D warnings # Lint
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

## API Integration

Frontend proxies `/api` → `http://127.0.0.1:3000` (configured in `frontend/vite.config.ts`).

OAuth2 token endpoint: `/api/token` with Bearer token in Authorization header.

Device onboarding, gateways and task/route management are owned by the
`business/` service (see `business/README.md`). The root backend exposes only
the resource domains listed in `DOG.md`.

**中台设备管理的「状态」要与业务平台一致**：业务平台调 `try_sync_device_by_code`
（`business/server/src/device/zentai.rs`）推中台 `dog_device`。只在注册 / 心跳字段变化
推是不够的——断连、「刷新状态」、心跳看门狗、任务下发（`执行任务`）、任务进度终态 /
暂停 / 卡单恢复（`在线待命`）、指令切状态 / `mark_offline_if_online` 都要在改完
`devices.status` 后补推一次，否则中台停在旧状态。回归：
`server tests/device_status_sync.rs`（4 条）。

## Secrets

`backend/config/config.toml` is committed and holds **no** secrets. Required
environment variable: `APP_JWT_SECRET` (≥32 bytes). Optional:
`APP_REDIS_PASSWORD`, `APP_CONFIG_FILE`, `APP_DOG__BUSINESS_API_TOKEN`
（中台设备页「同步地图 / 指令 / 任务」调用业务平台内部接口的共享令牌，需与业务平台
`ROBODOG_SERVICE_TOKEN` 一致）。
Any config key can be overridden with `APP_<SECTION>__<KEY>`.

业务平台部署在没有入站端口的内网时，中台无法主动连它，改由业务平台拨入中台
的反向控制信道（`GET /api/dogDevice/control-plane/ws`）。此时业务平台需额外配置
`ROBODOG_ZENTAI_WS_URL`（如 `ws://10.0.0.8:3000`）；不配置则沿用「中台直连
HTTP」模式。两者共用同一个服务令牌，见 `business/README.md`。

背包页（`business/` 的「实时视频」）的接口/AI 有三条通道，后端按可用性自动退让
（`business/server/src/media/backpack.rs`）：浏览器直连（`ROBODOG_BACKPACK_BROWSER_URL`）→
服务端直连（`ROBODOG_BACKPACK_URL`）→ **设备客户端隧道**（`agent_tunnel.rs` /
`client/src/media/agent_relay.rs`，走已有设备 WS，只放行 4 个只读接口 + 3 个 AI 动作）。
所以「浏览器和背包不在同一网段」不再等于「AI 不能用」；视频跨网段仍走平台中继
（`deploy/backpack-relay/`），想看到框要让板端烧录（`preview` 流）。
**多背包按设备编号切换**：视频房间 / mediamtx path / WHEP 路径全段带设备维度
（`bp:<id>:<stream>` / `bp_<id>_<stream>` / `/api/backpack/whep/<stream>/whep?device=<id>`），
`/api/backpack/*` 都接受 `?device=`，`GET /api/backpack/devices` 供页面下拉。
**设备和平台两边都不用配**：板端 relay 和设备客户端同一套规则自动读本体 SN 分区
（`/dev/mmcblk0p5`，可用 `RELAY_DEVICE_ID` 覆盖），平台按 relay 注册的房间自动发现设备、
AI 走设备客户端隧道（`agent_hello` 已带设备号与 Agent 地址）；平台中继的 WHEP 是**固定**
同源路径 `/api/backpack/whep/<stream>/whep`。读不到 SN 才是旧命名（`bp:<stream>`）。
**编号没配 Agent 地址时不回退到默认设备**（视频照看、AI 明确报错），否则会把 AI 起在
另一台狗上。详见 `business/docs/backpack-video-integration.md` §6.8 / §6.11。
**媒体只有一条路：WebRTC**（2026-11-19 起）。板端 relay 用 RTSP/TCP 把流转推到平台
mediamtx（`deploy/external-hz/mediamtx/`，TCP 8554 进 / UDP 8189 出）→ 浏览器 WHEP
（`/api/backpack/whep/*`，业务平台反代到只绑回环的 `:8889`），延时 ~300ms。
「FLV over WebSocket」那条老通路（含 `RELAY_OUTPUT`、`media=1`、平台环形缓冲扇出、
`RELAY_RTSP_FALLBACK` 退让）**已整体删除**，别再把它加回来——那一整套坑记在
`business/docs/backpack-video-integration.md` §6。
平台侧 `/api/backpack/video/ws` 仍然存在，但**只当在场心跳**：只计数 + 触发 `video_start`，
一个媒体字节都不转发。没有它按需推流和 30s 看门狗都不工作。板端起流时发
`video_transport` 上报通路，`GET /api/backpack/video/state` 的 `transport` 字段就是它：
现在只可能是 `rtsp`，**`ws`/null 说明那台板子的 relay 没升级**（前端据此直接报错，
而不是让人对着「起流中」干等）。**rtsp 通路的字节必须聚合后再写**
（`RELAY_RTSP_BATCH_*`，24KB/60ms）：ffmpeg 每包 write 的话上行 TCP 是
app-limited、cwnd 停在 10 个段，4G 的 96ms RTT 把吞吐压到 ~0.5Mbps（现场实测 0.55 →
1.03Mbps，drain 占用 70% → 1%）。改这块先读
`business/docs/backpack-video-integration.md` §7。

中继画质是**板端自适应**的（`deploy/backpack-relay/relay_push.py`）：5s 窗口内写平台
mediamtx 被反压且实测码率明显低于目标档位就就地换 `640x360@12 / 500k`（`video_reset` +
重启 ffmpeg，观看端不重连）；到期先确认链路真恢复才回配置档，反复升降时窗口翻倍。
**起流默认档位在平台「系统设置 → 视频中继」配**（`settings.video_relay_profile` /
`video_relay_auto_degrade`，默认 `degrade` 省流档 + 允许自动降档，现场主用 4G）：平台随
`video_start.payload.profile` 下发，保存设置时再广播 `video_config` 让正在看的流就地换档；
板端把它当起点（省流档还能再降到极省流档），关掉自动降档就锁死在该档。没有该字段时
（老板端 / 老平台）仍按板端 `RELAY_*` 环境变量走。
平台侧 `video.rs` 不做 ABR，前端也没有掉档 —— 积压判断全在板端（`_update_lag` 量 RTP
时间戳 vs 墙钟，超 `RELAY_MAX_LAG` 重启 ffmpeg）。改这块先读 §6.10⑥⑩、§7.5，回归：
`python3 deploy/backpack-relay/test_relay_push.py`。
`video_reset` 现在**只是一行日志**（平台没有流头要清、也不许踢观看端：媒体在 mediamtx 里，
重协商由 `lib/whep.ts` 自己按指数退避做，平台断了观看通道只会让计数掉到 0、看门狗跟着
`video_stop`）。切换直连/中继期间前端显示「最后一帧 + 起流中」。回归：
`cargo test --test video_relay`。
平台流量默认被 `/32` 钉在 Wi-Fi 上（画质优先）。Wi-Fi 一天抖几十次、宁可牺牲画质也要
稳定时，把 `deploy/backpack-relay/50-platform-route.sh` 的 `PIN_IFACE` 改成 `none`
（钉死 4G）。钉死后 `enx…` 默认还会被判成「慢链路」一步压到极省流档 320x180@8/200k ——
**先量 4G 真实上行**（2026-11-19 现场实测 8.5Mbps）：够快就在 unit 里加
`RELAY_SLOW_IFACES=` 关掉压档，交给自适应。§6.10⑮；现场实施记录（含 `.bak` dispatcher
抢路由那个坑）见 `deploy/backpack-4g-pin-2026-11-19.md`。

航点 AI 识别的「谁去调板端 Agent」由 `ROBODOG_POINT_AI`（`[backpack] point_ai`，默认
`auto`）决定：配了 `ROBODOG_BACKPACK_URL` 就服务端直连，否则由现场设备客户端代调
（客户端与背包 Agent 同在 `.246`，走 `127.0.0.1:8000`；消息为 `ai_point` / `ai_start` /
`ai_detect` / `ai_alert`（数量核对不一致）/ `ai_count`（数量核对一致回执，见下）/ `ai_end` / `ai_stop`）。
**客户端代调时窗口分两段（2026-11-25 起）**：`patrol.point_arrived` 只是位置到了，本体
还要原地转 ~3s 才 `patrol.waiting`，那几秒画面在转（无效帧 + 转动扫过的命中会污染数量
结论）。所以 `AiPatrol::run_window` 先在到点就 `/api/detect/start` **预热**（RKNN 模型 /
抓帧 / 画框 OSD 与转身重叠，不占额外时间，**不带 `plan_id`**），收到 `mark_settled`
（`waiting`，兜底是「阶段越过到点」与 `WAITING_GRACE`=5s）后再 `/api/detect/config`
带计划、才开始读 SSE 计数。别把计划挪回预热那一步，也别把预热带去掉（去掉就慢 3s）。
**板端 `/api/detect/start|stop|config` 三个接口现在互斥（2026-12-03 起，`detect.py` 的
`_lifecycle`）**：上一次 `stop` 的收尾（flush 计划 / join 抓帧线程 / 等推理进程退出）
和下一次 `start` 交叠时，旧 stop 的 `_cleanup_proc()` 会把新起的推理进程杀掉，留下
`state=="running"`、`_proc==None` 的死结 —— `GET /api/detect/status` 说 `running=false`
（客户端据此按 `start` 开窗），`POST /api/detect/start` 却回「识别已在运行，请先停止」
（只看 `state`），那个航点后面所有航点的 AI 都起不来。现场触发点是**离开航点时
`ai_stop` 与航段 `ai_start` 只差 ~300ms**（2026-12-03 09:49 `TK-1202-28` 航点「新航点 2」，
任务事件「启动失败: 识别已在运行，请先停止」）。现在板端 `start()` 开之前先把残留
（死进程 / error 态）用 `stop()` 收干净、推理进程自己退出时状态会降下来，客户端
`AiPatrol::post_detect` 也兜一层：`start` 被拒「已在运行」→ 先 `/api/detect/stop` 再
`start`，`config` 被拒「未运行」→ 改走 `start`（所以没升级的板子也不丢这个航点）。
回归：`python3 business/backpack_dashboard/backend/tools/detect_lifecycle_selftest.py`、
`client ai_patrol::agent_flow::board_state_says_running_while_the_process_is_gone_is_recovered` /
`config_on_a_stopped_board_falls_back_to_start`。
航点动作的 `checkType`
分两类任务：`exist` 检测是否存在 / `count` 检测数量是否正确（后者带 `expectCount`，
不一致含「一个都没找到」都告警，且要「看满了」——客户端 `ai_end.expired`，或狗在这个点
停满 `dwell` 之后离开（平台先收到「已离开航点」关窗也算，窗口时长是 `dwell+8`，只认 `expired`
会让这类告警**永远报不出来**，2026-11-18 垃圾桶溢出漏报就是这么来的）。没有这个字段的历史数据按「有没有
`expectCount`」推断。**`exist` 的告警条件是互斥的二选一 `alertOn`**（2026-12 起）：
`present`（默认）= 检出目标即告警/建单（适合「不该出现」：明火、通道占用）；
`missing` = 看满停留时长仍零检出才告警（适合「必须有」：灭火器、钢瓶），**命中只写任务
时间线、不落告警/不建单/不推告警群**。老字段 `alertWhenMissing=true` 映射为 `missing`
（旧语义里勾上后命中仍告警，等于每轮都建单，已修正）。**`count` 任务只有「数量核对不一致」
会建单推群**：`ai_detect` 的检出只写任务时间线（`record_hit` 对 `count` / `missing` 跳过告警入库），
不然一个航点检出几类目标就是几张工单几条群消息，把真正的数量结论淹掉
（回归 `ai_client_mode::count_task_detections_stay_out_of_alerts_and_wecom`）。
**未触发告警时也通知**统一用动作字段 `notifyWhenOk`（老字段 `notifyWhenCountOk` 兼容）：
`present` 模式看满零检出 / `missing` 模式检出目标 / `count` 数量一致时，只推一条企业微信
巡检正常回执（`notify::exist_normal` / `notify::count_matched`），**不落告警、不派单、不建工单**；
需要看够停留 / 窗口收口时才结算，链路断 / 提前打断 / 云端调用失败不会推「正常」。
`count` 一致回执链路：板端 `plan_hit.count_ok=true` → 客户端转 `ai_count`（或服务端直连
模式自己识别）→ `notify::count_matched`（回归
`ai_client_mode::matched_count_notifies_wecom_without_alert_or_work_order`）。正式环境的云端
平台连不到内网 Agent，`auto` 走的就是客户端这条路；改这块先读
`business/docs/official-app-parity.md` §5.6。
**「现在站在哪个航点」只认 `task_progress.waypointIndex`（0 基下标），
`pointIndex` 是「已完成航点数」，混用会让 AI 窗口每 5s 被当成「到达下一个点」关掉**
（2026-11-17 现场事故，回归测试 `tests/ai_patrol.rs::interval_summary_does_not_kill_the_window`）。

**一个航点可以配多个「AI 识别」动作 → 板端同时识别（2026-12-10 起）**：板端一个模型一个
推理进程（`detect.py` 的 `models`），同一帧喂给所有模型，平台一个窗口带 N 个模型
（`ai_start.models`），客户端并发收事件、按 `task` 过滤、回传 `actionIndex`。
**停留时长不翻倍**：能同时识别时 `hold_at_point` 仍是 `max(dwell, recordSeconds)`；
老板端（`/api/detect/status` 没有 `multi_model`）自动降级成「同一个窗口里按切片依次跑」，
那时才按动作数拉长（`node_hold_secs`）。

**航段也能配多个「AI 识别」（2026-12 起）**：新板端（`multi_model`）一个窗口同时跑整段
的全部模型（`ai_start.models[]`，窗口仍是「起步开、到达下一个航点关」）；**老板端只跑
第一个**（段级窗口没有可均分的停留时长，顺序切片在航段上不可行）。平台靠客户端随
`ai_point` 上报的 `agentMultiModel`（`/api/detect/status.multi_model`，**未知 = 只能单模型**）
判断：老板端 / 老客户端只下发第 1 个模型，其余动作写一条 `task_events`（「AI 识别未执行：
…板端不支持同时识别…」），**不结算**（不能把没跑的动作算成「未检出 / 数量不一致」）。
`ai_end.models` 现在是「本窗口**实际跑了几个**模型」（老客户端不发 = 1），平台据此跳过
`index >= models` 的动作结算（回归 `ai_client_mode::several_ai_actions_on_a_leg_…` /
`leg_with_several_ai_actions_on_an_old_board_…`）。每个动作自己的航段策略
（`aiLegNearZone` / `aiLegAlertInterval`）随 `models[*]` 下发、板端 `_plan_set` 按模型取。
⚠️ 告警去重键、证据图、结论文件都要**按动作分开**：`ai:<设备>:<任务>:<航点>:<scope><aN:><what>`
（第 1 个动作不加前缀，历史键不变）、`evidence_by_label` 的键多模型时是 `<模型>|<类别>`、
文件名 `<模型>__<类别>_*.jpg`、`result.<模型>.json`。否则同一个点两个模型的「未检出 /
数量不一致」会互相顶掉，同名类别（`trash_bin`）会串图。
**为什么必须支持**：2026-12-10 `TK-1209-36` 现场一个航点配了「垃圾桶数量」+「垃圾溢出」，
两边解析都只取第一个动作，第二个模型（`model_1209_trash_overflow`）从来没被启动过
（板端 `detect_events.jsonl` 里出现 0 次）。设计 / 协议 / 回归见
`business/docs/ai-parallel.md`；回归 `client ai_patrol::agent_flow::several_models_are_started_together…` /
`old_board_runs_the_models_one_after_another_in_one_window`、
`server tests/ai_client_mode.rs::several_ai_actions_at_one_point_share_one_window`、
`python3 business/backpack_dashboard/backend/tools/{plan_count,detect_lifecycle}_selftest.py`。

⚠️ **同一节点两个动作共用同一个场景（`scene`）时不能并行**：板端 `_norm_models` /
`_plan_set` 按场景名去重，同时下发会把第二个动作吃掉，客户端两条 consume 又都按
`task` 收到同一批事件，同一帧被报成两条告警（2026-12-29 广汇二期 P2：hybrid 汽车 +
cloud 未规范停车都选 `fire-lane` → AL-3029 / AL-3030 同图同文、两张工单）。
客户端 `run_window` 遇到重复 `task` 强制走切片降级（一次只给板端一个模型，按引擎 /
相机 / 类别依次切）；航段没有切片时长，只跑第 1 个并写时间线。回归
`client ai_patrol::agent_flow::actions_sharing_one_scene_run_one_after_another`。

**模型包被删 / 改名后不许「悄悄换一个模型跑」**（2026-12 起）：路线动作存的是 `scene`（模型包 id），
板端把 `rknn/models/<task>/` 删了以后，`resolve_scene` 以前会退回 `param` 关键词匹配（一个都不像就退回
列表第一个），于是「配的是 `model_1207_*`、告警正文写的也是它、实际跑的是另一个模型」，数量核对与
「未检出」结论全是错的，任务还照旧全绿（广汇园区二期 v1.1-东区 P3 / P8）。现在三条口径：
① 执行期（`ai_patrol::missing_scene`，客户端代调与服务端直连**两条路都判**）→ **跳过这个动作**
（`ai_start.models` 不带它）、写一条 `task_events`（「…配的模型包「X」在板端不存在…请到路线编辑里
重选识别场景」），同点别的动作照跑；② 编辑期 `AiActionPicker` **不再把找不到的场景自动换成别的**
（以前一打开动作框就变成另一个模型，顺手保存就把路线改掉了），属性面板顶部列出整条路线的失效动作、
动作卡片标出来、保存时拦住；③ `param` 关键词兜底**只留给压根没配 `scene` 的老数据**。
⚠️ **不知道 ≠ 不存在**：读不到模型目录（没接背包 / 老客户端不带 `tasks`）时一律放行，不能因为读不到
目录就把现场的 AI 全停掉。回归 `ai_client_mode::missing_scene_is_reported_instead_of_running_another_model`、
`ai_patrol::tests::missing_scene_only_fires_when_the_catalog_says_so` / `editor_scene_wins_over_keyword_matching`；
说明见 `business/docs/official-app-parity.md` §5.6。

**「AI 识别」航点 / 航段都能配**（2026-11-27 起，动作库 `kind: "both"`）：航段上的语义与
航段录像 / 播报 / 灯一致——**起步（离开起点航点、`pending_task` 不算）才开窗，
到达下一个航点 / 终态 / 取消时收口**，到点不开（那时狗还要跑这个点的作业）。链路复用
§5.6，只多一个 `ai_point.scope`（`point` / `leg`，老客户端不发 = 航点）：平台**不能**再用
「已离开航点」关 `scope=leg` 的窗口（那正是它开始的时刻），段级窗口时长用
`LEG_WINDOW_SECS`=1800 s 兜底（不套 `dwell+8`）；窗口被下一个航点的新窗口顶替时要
**当场结算**（`settle_and_remember`），否则数量核对 / 未检出结论永远等不到 `ai_end`；
去重键多一段 `leg:`，且客户端「离开航点」只收航点窗口（`AiPatrol::leave_point`，
不能用 `stop()`，否则 5009 每 500 ms 一帧会把刚开的段窗掐掉、还反复重报）。回归
`ai_client_mode::leg_window_survives_travel_and_settles_at_the_next_point` /
`replacing_a_leg_window_settles_its_count_conclusion`、
`client pump::tests::leg_ai_opens_on_departure_not_on_arrival`、`client ai_patrol::tests::ai_legs_read_from_route_data`。
详见 `business/docs/official-app-parity.md` §5.7。

**航段目标占比过滤（`aiLegBoxRatioEnabled` / `aiLegMinBoxRatio` / `aiLegMaxBoxRatio`，
仅航段）**：占比 = **画框面积 / 整帧面积**（不是近距那种「轴比例」）。开关默认关
（关 = 不过滤，老路线行为不变）；打开后只保留占比在 `[min, max]` 内的目标
（默认 2% ~ 100%），**存在性与数量任务都过滤**（板端 `_emit` 出口统一丢框，
counts / 证据图 / OSD / 航段计数器全用过滤后的框）。三处同口径：板端
`detect.py::_filter_boxes_by_ratio`、客户端 `ai_patrol::HitTracker`、服务端
`DirectHitTracker`；坐标缺失（老事件 / synthetic）不拦（未知 ≠ 没有）。
`min > max` 钳制后自动互换；多模型航段按 `models[*]` 各自携带（与近距一致）。
⚠️ 这个字段曾经是「保留兼容、不参与过滤」的死字段，现在开关打开才生效；别把
`aiLegMinBoxRatio` 改回默认就过滤（默认必须关，否则老路线行为变）。回归
`client ai_patrol::tests::leg_hits_apply_box_ratio_filter_only_when_enabled` /
`server ai_patrol::tests::direct_leg_tracker_applies_box_ratio_filter` /
`plan_count_selftest.py`。

**「用哪几路识别」是航点 / 航段动作的字段（`aiCameras` 多选，2026-12-01 起；
老字段 `aiCamera` 单选仍兼容）**：可选 `dogcam`（机器狗前置）/ `cam0`~`cam3`
（背包四路 USB，`dog-ipcam` 红外不参与 AI），**最多 5 路、空 = 不指定**。链路
`路线动作 aiCameras → ai_point.aiCameras（客户端上报）→ ai_start.cams →
client AiStart.cams → /api/detect/start|config 的 cams`；板端 `detect.py` 本来就支持
多路（`_norm_cams`；**每轮先取全部相机的当前帧再逐路推理**，同一轮的多路是同一时刻、
帧龄 ≤ ~125ms，每路帧率仍 ≈ `DETECT_FPS / 路数`），也支持运行中热切换
（`cams` 变了重启抓帧 + 重起 OSD）。⚠️ **不要退回「每 tick 只轮询一路」**：2026-12-14
现场 `TK-1209-36` P9 / P10 右前 / 右后证据帧差 0.7~3s、告警时间线差 4s 就是它。
**每个动作可以有自己的相机**：平台把解析后的 `cams` 同时写进 `ai_start.models[*].cams`
（顶层 `cams` 仍是主动作，老客户端只认它），客户端拼 `/api/detect/*` 时按模型带上；
板端 `_detect_all(path, cam)` 只跑包含这一路的模型（空 = 不限），所以「右前一个模型 /
右后一个模型」真的各看各的，不再都跑主动作那几路。**数量任务不再锁第一路**：同一 tick的
右前 / 右后命中都推进同一个采样，结论帧 / `found_cam` 跟 `best_cam`，证据文件名用抓帧时刻
（`_evidence_stamp`，不是写盘时间）。回归 `plan_count_selftest` /
`detect_lifecycle_selftest` §7 §8、`cargo test --test ai_client_mode`。编辑器写 `aiCameras`
数组，同时把首路写回老字段 `aiCamera`（老客户端 / 老平台只认单路）；读的时候数组优先。
⚠️ **没配就一律不下发 `cams`**（`ai_patrol::resolve_cameras` 返回空 `Vec` 时连字段都不带）：
以前平台拿 `/api/detect/status.default_cam`（环境变量 `DETECT_DEFAULT_CAM` = `dogcam`，
**不是**正在跑的那一路）当默认值下发，每次航点开窗都把操作员在「实时视频」里手动切到
背包相机的选择改回前置 —— 机器狗前置被遮挡 / 朝墙时，AI 就是全程黑画面零检出。
现在 `status.cams` 才是「真的在跑」（`default_cam` 只是兜底默认），平台只在路线动作
明确配了相机时才覆盖。回归 `ai_patrol::tests::ai_cameras_are_only_used_when_someone_configured_them` /
`ai_cameras_are_parsed_from_the_action`、
`ai_client_mode::point_ai_camera_switches_the_ai_to_the_backpack_lens` /
`multiple_ai_cameras_are_dispatched_together`（没配时 `ai_start`
不带 `cams` / `cam`，见 `client_relayed_point_ai_starts_window_and_records_hits`）、
`client ai_patrol::agent_flow::point_reports_the_configured_ai_camera` /
`ai_start_without_a_camera_leaves_the_board_on_its_own_stream`。

**关窗不等于立刻下结论**：平台收到「已离开航点」时只下发 `ai_stop`、把窗口标成 `closing`
留在 `active` 里，等客户端把本点的 `ai_detect` / `ai_alert` / `ai_end` 说完（最多
`CLOSE_GRACE` = 12 s）。客户端收尾天然比关窗晚（停识别 → 板端 `_plan_flush` 落盘 →
扫盘/读图 → 上报），以前当场 `settle_no_hit` 会把「板端后到的检出 1 个」写成「实际检出 0 个」
并把证据图一起丢掉（2026-11-20 13:38 `TK-1112-11` PT2 现场，板端 `result.json` 是
`found_count: 1`）。改这段先看 `ai_patrol::close_client` / `spawn_close_grace`，回归
`ai_client_mode::late_count_alert_after_leaving_point_is_not_recorded_as_zero`。

**航点 AI 存证图 → 中台「媒体资源」**（2026-11-20 起）：板端命中时除了写临时存证
`detect_jobs/<planId>/pt<n>/`（企业微信推完即删），还固定保存 N 帧到媒体归档目录
（默认 `/media/media-data/picture/<planId>/pt<n>/`，**原始帧、不画框**——中台当训练
数据用；带框的那份只在临时存证里。与临时存证**分开**，不参与 `ai_cleanup`）。目录与帧数在**中台「参数配置」**里配（`media_picture_dir` /
`media_frames`，迁移 31 预置），链路是：中台读配置 → `ai_start` 下发 `mediaDir` /
`mediaFrames` → 业务平台 → 设备客户端 → 板端 Agent 写入；中台设备页「同步媒体」
按钮再沿同一条设备 WS 下发 `pictureDir`/`frames`，客户端扫目录**按每包 8 张/8MB
打 zip**（Stored，JPEG 不重复压缩）→ `POST /api/media/ingest` → 业务平台转发中台
`POST /api/dogInternal/media/upload`（`x-service-token`）→ 中台**解包后仍一张一条**
写入 `dog_media` + 落盘 `<upload_dir>/media/<设备>/<计划>/pt<n>/`，回 `results[]`；
客户端**只删 `ok` 的条目**（中台按图片 sha256 去重，`created=false` 也算成功），
单张模式保留给老客户端。这些图是**训练数据**：媒体页以下载为主（单张
`GET /api/dogMedia/{id}/file`，批量 `GET /api/dogMedia/export`——勾选 ids 或按
设备/计划/来源/时间筛选，服务端打 zip + `manifest.json`，上限 200 张 / 100MB），
同时保留单张预览 `GET /api/dogMedia/{id}/image`（JSON + base64，排查画框用）。
中台配置是唯一真源（60s 缓存），不要再在板端/客户端各配一份；改这条链路先读
`business/backpack_dashboard/AGENTS.md` 的「存证目录」一节与
`DOG.md` §2/§3。

**航点 / 航段「录像采集」**（航点 2026-11-24 起；航段 2026-11-26 起改成**段级**）：
两类动作都在路线编辑器里配，都叫「录像采集」（航点动作 `recordSeconds` 3~300 默认 15；
行进任务 `recordSegmentSeconds` 30~1800 默认 300 切片；都带 `recordCameras` 多选相机），
起停时机**只在设备客户端**（`client/src/actions/record.rs`）按 5009 状态机决定：
**航点录像**到点起、离开停（配的时长只是上限，停留短就提前收尾）；
**航段录像**是段级的——**起步（离开起点航点）才开**、**到达下一个航点**停
（到点不开：那时狗还在跑这个点的作业，录下来大半是原地不动），
`pending_task`（已受理、底盘未驱动）不算起步（`!pending` 守卫，结论同灯光 / 播报）；
回归 `pump::tests::leg_recording_starts_on_departure_and_stops_at_the_next_point`。
`legs[i]` 从 P{i+1} 出发、`returnLeg` 从最后一个点出发，**每一段各录一份**
（切片与相机各取各的，`RecordPlan.legs`）；老路线里的动作名「全程录像」按**同一套段级
语义**解析（不再有「整条任务一条流」），编辑器里它已**彻底从动作下拉移除**：
`RETIRED_ACTIONS` 只留给老动作卡片显示图标，`RETIRED_ACTION_REPLACEMENTS`
把它映射成「录像采集」（老数据点「修改」就按录像采集打开、保存即改名）。同一个点既有出发段又有返航段时**出发段优先**
（客户端日志会说明另一条被忽略），回归 `record::tests::every_leg_keeps_its_own_segment_settings`。
**录哪几路可选**：`dogcam` = 正前（机器狗前置）、`cam0`~`cam3` = 背包四路 USB
（左前 / 右前 / 右后 / 左后）、`dog-ipcam` = 红外；**选几路就同时录几路**
（板端每一路一个 ffmpeg + 一个 mp4，文件名带相机名）。不配 / 老数据 = 板端默认源
（`RECORD_SOURCE_CAM`，默认 `dogcam`）；上限 `RECORD_MAX_CAMERAS`（默认 4）。
某一路上游没推流 / 相机名写错**只丢那一路**（回执 `errors` / `rejected`），
其余照录 —— 不能让一路的问题把整条录像废掉。但**点了相机却一路都不可用时直接
`ok=false`，不拿 `RECORD_SOURCE_CAM` 顶替**（顶替会录成另一路画面还不报错，
2026-11-25 现场“航段配右前 `cam1`、录下来是正前 `dogcam`”）；只有请求里一个相机都
没点（历史路线 / 老客户端）才退到默认源。客户端还会对回执做一次核对：回执里没有
`cameras`（单路旧版 Agent）或少了配置的那几路，就在 `robodog-device-client` 日志里
直接写「相机没起录 / 升级 backpack-agent」（每条任务一行），起录失败的段本轮不再
每帧重试（`Recorder.failed`）。
板端 Agent `POST /api/record/start|stop` 用 ffmpeg 从本机 mediamtx 拉对应流，
`-c copy` 封装 mp4（不重编码、不抢 MPP），落 `RECORD_DIR/<计划>/`，停下写同名边车。
⚠️ **mp4 必须 `use_editlist=0`**（航段切片走 `-segment_format_options
"movflags=+faststart:use_editlist=0"`）：ffmpeg 要等源的关键帧才开始写第一帧，
那几秒偏移会被 mov 封装器写成**空 edit**，导致 `mvhd.duration` 比画面长（现场
`leg3-cam1-20261126-144815-000.mp4` 65.35s vs 52.4s）——播放器按 mvhd 画进度条，
**最后几秒只有进度条没有画面**。边车 `durationSec` 同样以文件的 `mvhd` 为准。
⚠️ **多路录像的内容起点差一个 GOP**（2026-11-26 定位并修掉）：「前置 vs 左前 / 右前差
~10s」不是起录指令的问题（四路是同一时刻 Popen 的），而是 `-c copy` 只能从**本路自己的
下一帧关键帧**开始写。板端四路推流（`stream.py`）以前没设 `-g`（编码器默认 keyint 250，
15fps ≈ 16.7s），`dogcam`（relay，同一份 `CAPTURE_GOP`）~2s 就出画面、`cam0`/`cam1` 要等 8~13s，且
`-t seconds` 的窗口被吃掉一截（配 15s 只录到 7.8s）。现在统一 `CAPTURE_GOP`（默认 =
输出帧率 = 1s），起点 / 时长差 ≤1s；**别拿 `-copyinkf` 补片头**（P 帧解不出来）。
回归 `python3 business/backpack_dashboard/backend/tools/record_selftest.py`（含「四路推流带 `-g`」）。
**回传是「平台按需」的（2026-11-25 起）**：任务终态 / 取消 / 客户端启动都**只留在
板端**（`RECORD_DIR/<计划>/`），平台下发指令 `回传录像` 才由客户端读
`/api/record/list` 逐段回传 `POST /api/recordings/ingest`（multipart，sha256 去重），
**上传成功才**回调 `/api/record/delete` 删板端文件；进度/结论走与「同步媒体」同一套
`command_progress` / `command_result`（中台设备页「录像回传状态」）。原因：现场主用
4G，一场巡检几百 MB，终态就传会和下一轮的地图/状态上报抢带宽、而那会儿多半没人看。
任务详情「任务录像」播放/下载（`GET /api/recordings/{id}/file` 支持 Range，列表带
`camera` 标明是哪一路），
超期由 `schedule::sweep` → `recordings::sweep_expired` 按 `recording_keep_days` 清。
三条红线：**录像失败绝不影响巡检**（Agent 404/磁盘满都只记 `unsupported`，不抛错）；
**5009 幂等**（每帧都会调用，按「任务+航点 / 任务+航段起点」去重，Agent 侧也幂等）；
**视频不进中台「媒体资源」**（那边是训练图：JPG/PNG、sha256 去重、批量导出）。
板端 `scope` = `point`（航点）/ `leg`（航段，`pointIndex` = **起点航点下标**）/
`task`（旧版「全程录像」，只为兼容老客户端）；文件名 `pt<n>-…` / `leg<n>-…` / `task-…`
（航段 / 全程**切片带片段序号** `…-<时间戳>-000.mp4`：模板里没有 `%03d` 时每片都写同一个
文件、后一片覆盖前一片，8 分钟的航段只剩最后几秒（2026-11-26 现场）；也别加
`-strftime`，它会把 `%03d` 当日期吃掉）。

**「起了 ffmpeg 但一帧都没录到」不能当录像**（2026-11-26 17:44 `TK-1126-20` P1 现场）：
`-c copy` 在窗口内等不到本路关键帧时 ffmpeg 仍正常退出，只留一个 `ftyp` + 空 `moov`
（`pt0-cam1-20261126-174456.mp4` = **293 B**，`mvhd.duration = 0`）。以前它会被写成
「正常录像」（读不到 `mvhd` 就退回**墙钟时长** → 显示成 5.3s），回传到平台是一段打不开、
时长还不对的视频，还得让人以为是「录像配错了」。现在 `record.py::_is_empty_capture`
（体积 < 4KB **且**读不出 `mvhd`）判为没画面：删空壳、不写边车、不进 `list`，原因写
`record.log` 并在 `stop` 回执的 `discarded` 里回给客户端（`client/src/actions/record.rs` 落一行
warn）。⛔ 别改成「宁可留着」：0 帧的 mp4 比没有更坑人，回传还会白占 4G 带宽。
改板端先读 `business/backpack_dashboard/AGENTS.md`「录像」一节，回归
`python3 business/backpack_dashboard/backend/tools/record_selftest.py`、
`client record::tests`、`cargo test --test recordings`。

**路线编辑器的工作区布局（笔记本上中间地图老是「挤」的根因）**：画布是 `viewBox="0 0 800 460"`
+ `height:auto`，**高度完全由宽度乘出来**（1.74:1），而三列 `--rail-w / 1fr / --prop-w` 把宽度
先分给了左右两栏——1440×900 的笔记本上中间只剩 540px ≈ 画布只有 310px 高，同一列里还压着
工具条 / 提示条 / 指标条 / 时间线。所以布局按「少一列就高一截」来做（`prototype.css` 的
`.route-layout`，`index.vue` 的 `listRail` / `propCollapsed` / `timelineOpen`）：
左「路线模板」在 <1700px 默认收成 58px 图标轨（`.rail`）、右「属性配置」可一键收起（`.no-prop`）、
执行时序可折叠，三项都落 localStorage。
**执行时序（`.rt-tl-card`）默认收起，中间列「停靠」到视口高度**：它在中间列最下面（地图下方），
在 1440×900 上默认展开时要滚到底才看得见；现在收起态只有一行标题栏（`N 步` 胶囊），
点标题栏（`.rt-tl-head`）/ 箭头展开，`enterBatchMode()` 会自动展开（批量勾选在时序里）。
让它「不用滚也看得见」靠的是 **`.rt-col-main` 自己 sticky + `height:var(--rt-col-max)`（必须写死 height，不能只写 max-height：
否则 flex 容器按固有高度算，绝对定位脱流的 svg 高度为 0，地图画布直接塌成 0px 看不见）**
（flex 列 + `gap:14px`），时序卡就在列底正常流里（展开体 `.rt-timeline` 限高 `min(36vh,320px)` 内部滚动，
别把地图卡挤没）；**地图卡不产生滚动条、上下元素位置不动**：
地图卡 `flex:1 1 auto; min-height:0; overflow:hidden`，工具条 / 底栏 `flex:none` 钉在原位，
中间 `.rt-canvas`（`flex:1; min-height:0`）吃剩余高度，`svg` 绝对定位铺满（`height:100%`，
靠 viewBox `meet` 等比缩放，宽度富余时左右留白 letterbox，不要改成裁切或拉伸）。
`onCanvasClick` 会忽略落在 0~800 / 0~460 之外的留白点击，`viewBoxCoords` 的兜底分支也按
letterbox 换算。≤900px 移动端恢复 `position:static` + `height:auto`。
⚠️ **`--rt-col-max` 必须由
`index.vue::syncColMaxH()` 量出来**（`innerHeight - 列顶 - 16`，窗口 resize / 概要栏换行都重量），
侧栏两个 panel 也用同一个值：中间列的**自然位置是 245px**（PageHeader + 概要栏之下），
照侧栏那个 `100vh - 166px`（按 150 算）会多出 79px —— 列底（时序卡）就又被顶到视口外，
现场看到的就是「刷新了还得往下滑」。工具条 / 底栏不靠滚动钉住（`flex:none` 自然就在卡片
顶底），不要再给地图卡加 `overflow-y:auto`。
⚠️ **别再改成 sticky 贴视口底部**：
试过 `position:sticky; bottom:12px`，结果是那张卡浮在地图上压住画布底栏（缩放/图例），
现场反馈「不美观」；也别把 svg 改成 `max-height:100%` 去硬塞高度 —— 元素盒会被拉成
非 800:460，viewBox 内部 letterbox，`index.vue` 按 `rect.width/height` 的坐标换算就偏了。
≤900px 列回到 `position:static; max-height:none`（移动端设计稿里它本来就是页面最下面那张卡）。
⚠️ 别再往中间列加常驻横条：① 指标只剩概要栏一处
（原来地图下面那条 5 格 `.rt-metrics` 已删，把它加回去就是拿 58px 画布换重复信息）；
② 缩放 / 图例也不再浮在画布角落（右上 / 右下正是航点最容易落的位置），都在底栏
`.rt-canvas-foot`；③ 工具条是**一行**：「模式」是分段控件（`.rt-seg`，整条工具条上**只有
它用实心高亮**＝当前模式），其余动作是 28px 图标按钮（`.rt-ico` + `data-tip` 自绘气泡，
原生 `title` 要悬停 1 秒才出，操作员等不到），开关型图标用浅底蓝字（`.rt-tool.on`，
**唯一定义在 prototype.css**：app.css 后加载，再写一份会静默盖掉它，历史上就是这么把
「实心」盖成「浅底」的）。⚠️ 别退回「一排同权重文字按钮」：13 个按钮在 540px 上折 2~3 行、
顺序被打乱，而且 4~5 个同时变蓝，分不清「当前状态」和「一个动作」。
④ **右上角那组（模拟执行 / 属性）绝不能换行**：工具条是 `flex-wrap:nowrap`，只有中间的
`.rt-tool-group` 允许折行，`.rt-toolbar-end` 是 `flex:none`。它们排在最后，一旦跟着整体
wrap 就会掉到第二行右端变成一座孤岛（现场反馈「小屏幕右上角会换行」）。
⑤ **窄屏只许「少内容」，不许挤压 / 折行**：`.rt-seg` 是 `flex:none` + `white-space:nowrap`
（以前它是 `flex:0 1 auto`，工具条 nowrap 时总宽度溢出会按比例压缩它 —— 现场看到的是
「添加航点 / 选择」被挤成两行、后面的图标被挤到第二行）。
收内容靠 `index.vue` 的 `syncToolbarDensity()`：`.rt-toolbar` 上挂 ResizeObserver，
量「图标是不是落在同一行」（`getBoundingClientRect().top`），按 0→1→2 逐档收紧、
**不折行就停**，结果写成 `.rt-col-main.dense-1 / .dense-2`：
0 = 完整；1 = 「模拟执行」只留图标 + 图标 28→26 + 底栏状态胶囊让位；2 = 模式也收成 ＋ / 眼睛。
⚠️ 三个坑（都踩过）：**① 不要用 CSS `@container`** —— 企业微信内置浏览器 / 老 Chrome 没有它，
那种环境下窄屏就是「挤压 + 折行」（现场两次反馈都是这个）；**② 判据不能用 `scrollWidth`** ——
`data-tip` 气泡是绝对定位的 `::after`，会把子元素 scrollWidth 撑大几十像素；
**③ 观察器不能挂在 `onMounted`** —— 工具条随 `draft` 异步出现，那一刻 `toolbarRef` 还是 null
（第一版就是这样，`dense` 永远是 0），要 `watch(toolbarRef, …, { flush:"post" })`；
而且 `.dense-2` **必须同时挂 `.dense-1`**（累加，只挂 dense-2 会把第一档的规则全丢掉、反而更挤）。
「按数据出现」的按钮（真实地图 / 标注 N / 全部自动朝向）会让图标变多而工具条宽度不变，
所以另有一个 `watch` 在它们变化时强制重量。
回归口径（Playwright 量工具条高度 + 每个图标宽度 + 图标行数）：1920/1440/1366/1024 单行且 `dense-0`；
1366 + 左栏展开（中间列 524）`dense-1` 单行、**模式仍带文字**；1280 + 左栏展开（438）`dense-1 dense-2`
单行、模式收成图标；收起 / 展开属性栏、改窗口大小都能回到 `dense-0`（不许卡在紧档）。
想真正「铺满视口」（不锁 1.74:1）要改动态 viewBox 和 `coords.ts` 里的 `CANVAS_WIDTH/HEIGHT`
夹取，那是另一件事，别顺手改——改之前先量一遍 1440/1366 上 `.rt-canvas` 的实际尺寸。

**路线编辑器「批量设置 AI 识别 / 跳过航点」**（`business/web/src/views/routes/index.vue`，
2026-12 起）：入口在执行时序标题栏（多选态：勾选 / Shift 连选 / 全选 / 清空，点地图航点也能勾），
**不新增常驻横条**；多选态下点「跳过」开小弹窗批量设为跳过 / 取消跳过（只写 `point.skip`，
与异常策略「跳过继续」无关），点「批量设置 AI」开弹窗（`utils/aiAction.ts` 与单点对话框共用字段
生成 / 校验口径）。AI 批量支持：仅补缺 / 追加拿模型（同场景跳过；航点 / 航段都可以多模型）/
修改已有（可按原模型场景匹配 + 按字段分组只改勾选分组）/ 替换全部 / 删除；
预览算出影响 / 跳过数量，模型目录读不到时禁止更换模型、只允许取消「模型场景」分组改相机等。
落库红线：每个目标深拷贝动作（不能共享引用）、整批只 `snapshot()` 一次（一步撤销）+
`withoutAutoSave` 包住修改后一次 `autoSave`；目录缺失不许换模型；`checkType=count` 必须填
`expectCount`；老字段别名 `alertWhenMissing` / `notifyWhenCountOk` 与 `aiCamera` 一起写。

**路线编辑器「航段中间插点」**（`business/web/src/views/routes/index.vue`）：添加模式下
**点航段 = 在那条段中间插入一个途经航点**（点空白处仍是末尾追加），判定按**屏幕像素**
（±12 px，`legAt`）——别改用 `.leg-hit` 的 `stroke-width: 18`，那是内容像素，800% 放大下
等于 ±72 px，会把「追加」全变成「插中间」。落点默认投影到线段上（`Alt+点` 保留点击位置，
绕障用），贴着已有航点（12 px）时改成选中它。数据层拆段在
`utils/format.ts::insertPointInLeg`：**原航段的段任务留在前半段**（动作跟着起点航点走；
复制到两半会变两段 AI 窗口 / 两份录像 / 播报重念一遍 / 数量各判一次），新段**继承原段速度**，
新点是途经点 `dwell = 0`（否则本体在这里白停 5 s）。后半段要跑同一套任务时用航段面板的
「复制上一段任务」（深拷贝）。**航点动作同理有「复制上一点任务」**（`copyPreviousPointActions`，
`v-if` 只在 `selIdx > 0` 且上一个航点有动作时出现）：把 `points[i-1].actions` 深拷贝给
`points[i]`，只搬航点动作（AI 识别 / 拍照 / 播报 / 补光 / 测温），不碰段任务——两套动作表
别混，段任务仍走航段面板那个按钮。新点 / 新段默认 `actions: []`（见 `format.ts::newPoint` /
`newLeg`），所以「复制」只会在操作员点按钮时发生，不会自动带上。闭环返航段（最后一点 → 起点）**不给插点**：它只参与画布显示
与里程估算，真正返航由本体按 `endTaskMode` 规划。工具栏「中间插点」按地图米取段中点
（窄路线缩得很小时只能靠它）。⚠️ **选择模式下左键按在航段（`.leg-hit` /「N 项」角标
`.leg-badge`）上不能起平移**：`onCanvasDown` 一旦 `setPointerCapture` 到 `<svg>`，随后的
`click` 会被重定向到 `<svg>`（Chrome 独有行为），航段上的 `@click.stop` 永远收不到 ——
现场表现就是「航点能选中、航段怎么点都选不中」；平移继续用中键 / Shift+左键 / 空白处拖动。

**路线编辑器「密集航点选段入口」**（`business/web/src/views/routes/index.vue`）：航点间距 < ~28 屏幕像素时
选择模式**画布上根本点不中航段**（`.wp-hit` 隐形圆 `r=14` 后绘制盖住 `.leg-hit`，`.leg-badge` 又被
`LEG_BADGE_MIN_GAP = 56` 隐藏），这是 DOM 命中的既有代价，尚未几何化（添加模式的 `legAt` 是几何判定）。
先用**不靠画布命中的三个入口**兜：
① 执行时序里「↓ 段 N：N 项行进任务」/「↓ 闭环返航」改成 `<button class="rt-step-leg">` → `onTimelineLegClick`
（批选态禁用，不抢勾选）；② 航段面板标题旁「‹ 上一段 / 下一段 ›」→ `selectAdjacentLeg(±1)`；
③ 航点属性面板顶部「选中此点之后的航段 S{i+1} ›」。④ 选择模式下 `[` / `]` 快捷键（`onLegNavKey`，
输入框聚焦 / 弹窗打开 / 批选态不抢）。可选航段上界统一走 `legSlotCount` = `legs.length` + 闭环返航段
（返航段可选但 `insertPointAtSelectedLegCenter` 仍拒绝插点）。

**实时打点（`business/web/src/views/routes/index.vue::addLiveWaypoint`）**：工具栏 `i-locate` 图标按钮，
点击时拉一次本园区设备列表，用设备心跳里的 `devices.position`（`"x, y"`，地图米，与航点同坐标系，
解析用 `utils/coords.ts::parseMapPosition`）打一个航点，同时用 `devices.heading`（度，地图系 0° = +X、
逆时针为正，来自客户端心跳：1401 位姿 orientation 换算，只在定位就绪 + 稳定窗后的可信位姿才带值，
归一化 `[0,360)`）把**新航点的到点朝向**落成 `headingMode = manual` + 该角度（位置插进航段 / 追加末尾两条路径都要带；
老客户端 / 没上报朝向时退回默认自动朝向，提示里注明）；**贴在航线上（离某条航段 ≤ 5 m，`LIVE_LEG_NEAR_M`）就插进离得最近的那条段**
（走 `insertPointAt` / `format.ts::insertPointInLeg`，原段任务留在前半段、新点途经 `dwell=0`，与画布点航段同一口径；
闭环返航段不给插点，提示后不落点）；贴着路线末尾（离最后一个航点 ≤ 0.5 m，`LIVE_TAIL_APPEND_M`）或离航线超过 5 m
仍按原行为追加到路线末尾（默认停留 60 s、无动作，边开边录下一点不会被插到上一点前面）。
**两者同时成立时（既在某条航段中间、又离最后一个航点 ≤ 0.5 m，典型是闭环首尾相邻的点位落在起始航段上）**
弹 `ElMessageBox.confirm` 让操作员选「插进这条段」还是「追加到末尾」（关闭 / ESC = 不落点）；不要静默猜一个。
门禁：示意坐标 / 历史坐标路线不打；设备须在线、本体链路在线、定位 100、位置在当前地图范围内；
设备已上报 `activeMapId` 时必须等于路线 `mapVersionId`（或 `sourceId`）——载着别的图时位姿不在同一坐标系，
照点会整体偏；多个可用设备时先挑明确载着本图的，再按「同区域 → 心跳最新」。失败提示带具体原因和可选设备编号。

**航点拍照（航点动作「可见光拍照」）**：字段 `photoCamera`（`dogcam` 机器狗前置 /
`cam0`~`cam3` 背包四路 / `dog-ipcam` 红外，默认 `dogcam`）+ `photoFrames`（1~5，默认 1，
多帧按 2fps 拉开）。到点由**设备客户端**调板端 `POST /api/photo`（`client/src/actions/photo.rs`
→ `backend/photo.py`，ffmpeg 从本机 mediamtx 抓 JPEG），任务终态 / 取消 / 客户端启动
再把板端积压的图回传平台（`POST /api/photos/ingest`，sha256 去重，**上传成功才**回调
`/api/photo/delete` 删板端文件），任务详情「任务照片」缩略图 / 大图 / 下载 / 删除。
**照片不走本体的相机**：本体 `tasks=[1]` 走的是上装 `/capture_image`，服务没起就
`14005` 失败，而且 5010/5011 记录查询本体没实现（拿不到 `image_path`）；背包相机本来就在
跑（实时视频 / AI 抽帧同一路），抓图不依赖新协议，本体侧行为保持不变。
三条红线：**抓拍失败绝不影响巡检**（流没推 / ffmpeg 缺失 / 磁盘满都只记日志，老 Agent 404
只试一次）、**到点同步抓且同一航点只拍一次**（停留只有几秒，晚了拍到的是下一段路）、
**照片不进中台「媒体资源」**（那边是训练图；这里是任务结果，与录像同一理由）。
留存：平台 `photo_keep_days`（默认 90 天）/ 板端 `PHOTO_RETENTION_HOURS`（72h）。
改这块先读 `business/docs/waypoint-photo.md`，回归
`python3 business/backpack_dashboard/backend/tools/photo_selftest.py`、
`client photo::tests` + `cargo test waypoint_photo`、`cargo test --test photos`（业务平台）。

**航点红外测温（航点动作「红外测温」，2026-12-02 起）**：字段 `thermalThreshold`（**告警阈值 ℃，
数字输入框**，-20~400 默认 65）+ `thermalRegion`（空 = 全屏最高温，0~9 = 热成像模组上已配好的
第 N 个区域）。**热成像模组是独立设备**（现场在狗体网段 `192.168.234.201`，厂商文档示例
`192.168.2.254`，用板端 `THERMAL_HOST` 覆盖；API 见 `business/docs/热成像文档.txt`），
不是背包相机：红外 `dog-ipcam` 只出画面、读不到温度。链路：路线动作 → 设备客户端到点调板端
`POST /api/thermal/measure`（`backend/thermal.py` 读 `GET /setting/zoneTempInfo`，阈值 >150℃ 先
`PUT /setting/thermal {"range":1}` 切高量程）→ 客户端判 `over` 上报 `event(thermal)` → 业务平台
`gateway/thermal.rs` **总是**写一条 `task_events`，**只有超阈值**才落 `alerts`（`严重`，去重键
`thermal:<设备>:<任务号>:<航点下标>`）+ 企业微信 + 自动建单。三条红线：**模组不在线/区域没配只记日志，
绝不影响巡检**；**读数正常不告警**（不是处置事项，半夜别叫人）；**阈值只认数字**（`threshold` 只是
展示文案，老数据从里面抠数字兜底）。客户端 `--no-thermal` / `ROBODOG_THERMAL_ENABLED=0` 可整体关。
板端 `THERMAL_*` 见 `business/backpack_dashboard/AGENTS.md`；设计/排查/回归见
`business/docs/waypoint-thermal.md`。

**任务监控地图上的「本体规划路径」（2026-12 起）**：我们下发的航点只是计划直连，
狗实际绕开墙 / 走廊障碍打算怎么走只有本体自己的规划器知道——协议 §2.2.2.4 把它推在
bulkdata 上（`1407` 全局规划 / `1405` 局部规划，`poses[]`，`frame_id` 一般是 `map`）。
链路：客户端 `task/body_path.rs` 解析 + **1Hz 节流 / 形状去重 / 20s 保活 / 降采样到 600 点** →
WS `path`（还有 `body_pose`：`1401` 执行期位姿 1Hz，心跳 10s 太粗）→ 平台
`device/body_path.rs` **进程内缓存、不落库**（1Hz 上千点的瞬态数据落库只会把库写胖）→
`GET /api/devices/{id}/path?taskCode=…` → `TaskLiveMap.vue` 画靛蓝细实线（画在计划航点
下面）。五条别改坏：① **按任务号认领**（对不上返回空，否则上一轮的路径会画在新任务上）；
② **`frame` 跟着每条路径自己带**（nav2 的局部路径常在 `odom` 系，套进地图米制会整体偏、
还随里程漂，前端只画 `map` 的并给出文字说明）；③ **只画全局，局部只做排障**
（`1405` 每个控制周期都重画，常显是一团毛刺，勾「局部路径（调试）」才显示）；
④ **拿不到是已知边界**：老客户端 / 不推 `1405`、`1407` 的固件、巡检 `kind=4` 都可能没有，
页面显示「本体还没上报规划路径」并退回计划航点直连，**不是故障**（模拟器也不推）。
⑤ **直线（计划直连航段）默认让位给规划路径**：有 `path.global` **且它真的规划到路线
最后一个点**时只画靛蓝规划线 + 航点圆点，直连航段 / 方向箭头 / 闭环收尾线整组不画
（两条线叠在一起，现场分不清哪条是真的，还会把规划线读成「狗就走直线」）；要对照才勾
条带上的「计划直连」。⚠️ **导航模式是一段一条 5000、一段一个目标**（`plan_segments`
在每个到点有作业的点切开），所以 `1407` 天然只到**本段目标**：一条 3 点路线在
「前往 P1」时靛蓝线止于 P1。以前只要看到 `path.global` 就不画直连航段，地图上 P1 之后
一条线都没有，现场读成「规划只到半路」（2026-12-14 反馈）。现在按「规划终点离哪个航点
最近」（米制，`PLAN_END_MATCH_M`=2 m）判：不是最后一点就把剩下没被盖住的航段照常画成
蓝色虚线（压暗一档 `planLegsFaded`）；返程段（终点是起步位姿）同样走这条。
**本体没上报规划路径时不受开关影响，照画**——那是唯一能说明任务去哪的线。
（`TaskLiveMap` 的 `showPlanLegs` / `planLegs` / `planEndsAtLastPoint`，
`TaskLiveMonitor` 的 `showPlanLegs` 复选框；判定口径与原因见
`business/docs/body-planned-path.md` §3.6）
⚠️ **地图上的航点坐标来自「下发时冻结」的那份（迁移 048 `tasks.route_snapshot`）**：
真正发 `task_dispatch` 前（REST 下发与心跳补发两处）把 `{routeId, routeCode, routeName,
mapVersionId, routeData, frozenAt}` 写进任务（`dispatch::freeze_route_snapshot`，写失败只记日志、
绝不影响下发）。`GET /tasks/{id}` 返回它，**列表不带**（`/tasks` 不分页，几十 KB 的
`routeData` × N 条会把接口撑成几 MB；前端打开监控 / 详情时 `loadRouteSnapshot` 单独取一次，
取不到就退回当前路线）。原因是路线发布后还能继续拖点 / 换朝向 / 重排，而规划线、狗点位、
`skipped_waypoint_indexes` 都是按下发时的坐标算的 —— 2026-12-14 现场路线 39 在 11:29:45
被改过（旧 P1 `17.43,-78.40` → 新 `11.582,-76.85`，差 6.3 m），回看 11:15 那轮就成了
「规划线停在半路、狗不在航点图标上」，而本体到的正是它收到的坐标。前端 `routeOf(task,
snapshot)` / `mapOf(task, snapshot)` 优先用快照（闭环判定 `detailLoopMode` 也从快照的
`routeData.loop` 读，不用路线行上的冗余 `loopMode`）。回归：
`cargo test --test task_route_snapshot`（下发后有快照 / 改路线后仍返回旧坐标 / 未下发为空）。
⑥ **形状没变也要保活重发**（2026-12-04 现场「1405 轨迹有时候会丢」）：协议里 `1405` /
`1407` 是**「规划更新时」推送**（不是 1Hz 流），全局规划在长直道 / 到点停留 / 暂停期间
可能整段都不重算，而平台侧 `STALE_MS`=60s 没更新就不返回——线上的线会在任务跑到一半
消失（监控弹窗还会冒出「本体还没上报规划路径」）。客户端因此 1Hz 节拍
（`Pump::run` 的 `PATH_TICK` → `BodyPathReporter::tick`）：形状没变但满 `PATH_KEEPALIVE_MS`
（20s）就补发一次；节流窗口里被压住的**最新一帧也留着补发**（以前直接丢，最后一条规划
可能永远到不了平台）。`tick` 没有任务上下文就不发、并把痕迹清掉（同一条任务「从断点继续 /
重新下发」`taskCode` 不变，不清的话新一轮第一帧会被「形状没变」压掉）；换任务也清。
任务终态（完成 / 异常 / 取消）与设备离线清缓存（`已暂停` 不清：暂停后还要继续跑）。
**地图可缩放 / 拖动**（滚轮或双击以光标为中心 1x~8x、放大后左键拖动、右下角 ＋/－/全图/
定位、「跟随」勾上后狗走到哪画面跟到哪）：整张图共用一个 `<g :transform>`，
图例 / 提示 / 工具条是 **HTML 覆盖层**（不跟着缩放，也别塞进 SVG）；1x 时偏移强制归零
（否则会露白边），放大后两端各留 `PAN_KEEP` 内容（不会拖飞找不回来）。改动别引入
「第二个变换」（比如再给某个图层单独 translate），两套叠加必然错位。

**标记尺寸必须按「屏幕像素」算，且随缩放反向缩**（2026-12-03 现场反馈「航点太大、
放大后更大」）：航点 / 机器狗 / 方向箭头都套 `scale(markerScale)`，`markerScale =
min(1, 1/view.scale)`（与路线编辑器 `views/routes/index.vue` 同一套口径）——放大只拉开
间距，圆点恒定屏幕大小，缩到 100% 以下仍随图一起缩。**尺寸来源是 `mark.viewBox` 那套
`unit(px) = px / pxPerUnit`**（`ResizeObserver` 量 `svg.clientWidth` 反推），因为 viewBox
固定 800×460 而面板可能只有 500px 宽：写死 `r=12` 在宽窗口上是 33px 的大球、窄弹窗里只剩
6px。线段一律 `vector-effect="non-scaling-stroke"`；**航段箭头不能用 SVG `<marker>`**
（marker 挂在缩放组里会跟着放大 8 倍，路线编辑器 2026-11 就为此改手绘 chevron），这里
同样按屏幕尺寸自己画。空态提示文字放在缩放组**外面**（否则放大后偏出画面）。
回归 `client cargo test body_path`、`server cargo test --test body_path`；设计 / 现场抓帧
验证（`ROBODOG_FRAME_DUMP` + `grep '"type":1407'`）见 `business/docs/body-planned-path.md`。

**语音播报（航点动作 / 行进任务）**：路线编辑器里两类动作都叫「语音播报」，字段
`speakText` / `speakSeconds`（`0` = 只说一次，`>0` = 循环播这么久）。航点动作 = 到点播报；
行进任务 = **起步（离开起点航点）才开播**（`legs[i]` 起点是航点 i，`returnLeg`
起点是最后一个点）。起停同录像一样**只在设备客户端**（`client/src/actions/speak.rs`）按 5009
决定：**起停两端都看动作挂在哪**（`speak.rs::Scope`）——航点播报到点起、离开该航点停；
航段播报**起步起**、**到达下一个航点（这一段走完）**/终态/取消停。
两端各有一个坑，⚠️别搞反：到点就开播 = 停留（AI 识别 / 拍照）先把 `speakSeconds` 吃掉，
现场听到「人还没走话已经说完」（与航段补光灯同一个问题）；**离开起点航点就停** = 航段播报
一秒都听不到（2026-11-25 gh-test `lrc` P2→P3 现场事故）。
⚠️ **停播必须排在到点分支最前面**：它是本机一次 HTTP POST（毫秒级），而「可见光拍照」
是同步 ffmpeg 抓图（现场 2.9s）。2026-11-25 `TK-1125-19` P3 视频里狗 1:56 停住、
播报 2:01 才停，就是停播排在了拍照后面（回归
`client pump::tests::speech_stop_goes_out_before_the_slow_photo_capture`）；「离开航点」那一侧
同理，要排在 `recorder.leave_point`（板端等 ffmpeg 写完 moov，最长 8s）之前（回归
`client pump::tests::leaving_stops_point_speech_before_the_slow_record_flush`）。
板端 Agent `POST /api/speak|/api/speak/stop`
（`backend/speak.py`）往聆思命令 FIFO 写 `call 0|1 <内容>` / `call stop`，**TTS 在云端
（必须联网 + asr）**。内容受板端固件限制：不能有空格、只认中文汉字 + 中文标点 + 数字、
中文 ≤30 字（编辑器保存时硬拦，板端只丢字符+截断，绝不因为一句话让任务跑不起来）；
这份白名单同时是 FIFO 的注入护栏。三条红线：**播报失败绝不影响巡检**（断网/asr 挂了
只打日志）、**循环播报必须收尾**（客户端离开即 stop，板端 `SPEAK_MAX_SECS` 兜底）、
**一次只播一条**（FIFO 单通道）——所以同一个点两处都配时**按顺序播**：到点播航点那条，
离开点位先 `stop` 掉航点循环播报、再起这一段的航段播报（2026-12-02 起；以前是
「航点优先、航段那条忽略」，航段播报在起点也配了播报的航线上永远不响）。单次航点播报
（`speakSeconds = 0`）不会被 stop 收口，客户端等它说完（`POINT_SINGLE_SHOT_TAIL` = 2 s）
再切。回归 `speak::tests::point_speech_then_leg_speech_on_departure` /
`leg_speech_waits_for_a_single_shot_point_speech`。
**任务详情页还有一个人工「呼叫」（喊话）**：`POST /tasks/{id}/call {text,loop,seconds}` →
设备指令 `呼叫` → 客户端 `speak::manual_call` → 板端 `POST /api/speak/call`
（`manual=true`，**不做幂等**：同一句话再点一次就是再喊一遍；循环默认 30s、上限 600s，
`/tasks/{id}/call/stop` 停，板端单通道所以航点循环播报也会一起停）。
呼叫不属运动指令，本体没连也要能喊：服务端不过 `ensure_ready`、客户端放在本体门禁之前；
设备不在线直接 400「未送达」，每次呼叫写一条 `task_events(event_type='call')` 留痕。
前端校验与路线编辑器共用 `business/web/src/utils/speak.ts::normalizeSpeakText`（别再抄一份白名单）。
改这块先读 `business/docs/plan-speech.md`（§2.1），回归 `python3 business/backpack_dashboard/backend/tools/speak_selftest.py`、
`client speak::tests`、`client pump::tests::waypoint_speech_fires_on_arrival_and_stops_on_leave`。

**电话（对讲）是另一条链路**（双向实时语音，不是 TTS），平台入口只有**网页直连**一个：
设备管理 → 设备抽屉「电话（对讲）」（`business/web/src/components/PhoneCallPanel.vue`）→
浏览器 WS `/api/devices/{id}/audio/ws?token=…`
→ 平台 `phone_audio.rs` → 设备 WS → 客户端 `phone_relay.rs` 当**本机 UDP 对端**
（`phone 127.0.0.1:<port>`）→ 板端 5000；音频裸 PCM16@16k/20ms（640B），浏览器侧两个
AudioWorklet 做 48k⇄16k 与抖动缓冲。**不需要填 IP、公网可用；板端一行都不用改。**
（平台**不再**提供「拨给现场某台 PC」的入口；板端 `/api/phone` 与
`pc_tools/voice_call_pc.py` 仍留着给现场调试。）
三条红线：**一次只允许一路**（第二个页面接管、先来的收到「已被接管」）、
**平台不落库不混音**、**收尾必发 `phone_stream stop`**（否则板子停在 phone 模式）；
地址白名单（IPv4 + 1~65535，板端那条命令进的是 shell `echo`）在客户端与板端各校验一次。
带宽 256kbps/方向，4G 上与视频中继抢带宽；建议戴耳机（外放会啸叫）。
⚠️ **必须 https（或浏览器白名单）**：`AudioWorklet` 与 `getUserMedia` 只在安全上下文可用，
`http://<IP>:3008` 打开时点按钮会报 `Cannot read properties of undefined (reading 'addModule')`；
页面已提前拦（按钮置灰 + 给开启办法），根治是给控制台配 https。
改这块先读 `business/docs/phone-intercom.md`，回归
`python3 business/backpack_dashboard/backend/tools/phone_selftest.py`、
`client phone::tests`、`client phone_relay::tests`、`cargo test phone_audio::`。

**航点采集默认是关的**：`media_capture_enabled`（迁移 34 预置 `0`）是自动采集的
总开关，关着时板端只写 `detect_jobs/…` 告警证据图（企业微信配图、数量核对照旧），
不再往媒体归档目录攒训练图；开关随 `ai_start` 的 `captureEnabled` 下发（客户端
直连模式与板端直连模式都下发，老平台没这个字段时板端按「开」兜底）。要攒训练
数据就在中台「参数配置」把它改成 `1`，最多 1 分钟生效。新增媒体相关配置时
**不要**默认打开采集——现场主用 4G + 小板子，默默攒图会吃带宽和磁盘。

「同步媒体」的**回传是「清空目录」而不是「每航点最多 N 张」**：同一个 `pt<n>/`
每跑一轮就多 `media_frames` 张（文件名带时间戳），按帧数截断会让板端永远传不干净
（2026-11-20 现场：回执「删除板端文件 6」但目录里还躺着 6 张，就是每航点只传走 3 张）。
`media_frames` 只管板端写几张；客户端把 `pt<n>/` 里的图全部回传（单轮仍限 200 张，
超了回执「板端仍有 N 张未回传」），跑完连「只剩 `result.json`」的空目录一起收掉。

**「同步媒体」的状态要看得到**：它是长任务，中台 `POST /api/dogDevice/{id}/command`
只回「已下发」，审计**停在 `pending`**（`awaitingDevice=true`，同一 `requestId` 在跑的
10 分钟内不重复下发）。真实进度/结论由客户端 `command_progress`（每传完一包：已上传
8/24）/ `command_result`（扫几张、删几张、目录是否清空）经业务平台回写
`POST /api/dogInternal/media/sync-status`（`x-service-token`，只认 `同步媒体` 那一条
审计 + 设备编号要对得上），设备页轮询 `GET /api/dogDevice/{id}/mediaSyncStatus`；
`pending` 超过 10 分钟没有回报显示「无回报」。两个 2026-11-20 发布联调时踩到的坑：
① `requestId` 在设备侧是 **`params.params.requestId`**（业务平台 `push_command` 会再包一层），
`client main::command_request_id` 少认这一层就会「审计一直停在已下发」（回归
`command_result_tests::reads_request_id_when_the_platform_wraps_params_twice`）；
② 进度与结论是两条**各自 spawn 的异步上报**，晚到的进度会把「已完成：扫描 9 张…」
盖成「同步中：已上传 9/9 张」——所以 `audit::update_from_device` 里进度只允许改
`pending` 行（回归 `dog_command_control_tests::media_sync_dispatch_stays_pending_until_the_device_reports`
最后一段）。回归：
`dog_command_control_tests::media_sync_dispatch_stays_pending_until_the_device_reports`、
`dog_internal_tests::media_sync_status_report_updates_only_its_own_audit`、
`client media_sync::tests::collect_files_drains_every_frame_of_the_point`。

**「同步地图」也是长任务**（2026-11-27 起，`LONG_TASK_ACTIONS = 同步媒体 / 回传录像 /
同步地图`）：`POST /api/dogDevice/{id}/syncMaps` 以前直接走 `deliver`，**连审计行都不写**，
中台点一次只会看到按钮转一下，图有没有上来完全靠人去地图列表里数。现在它走 `forward`
（审计 `pending` + `awaitingDevice`），中台的 `requestId` 一路透传：
`forward` → 业务平台 `apply_sync_maps` 塞进指令参数 `params.requestId` → 客户端
`command_progress`（每张图一条「已处理 2/5 张」）/ `command_result`（共几张 / 传了几张 /
哪几张失败、原因）→ 业务平台 `on_command_progress|result`（认这三条指令）→
`POST /api/dogInternal/media/sync-status` → 审计；设备页「更多 → 地图同步状态」轮询
`GET /api/dogDevice/{id}/mediaSyncStatus?action=同步地图`（前端点完「同步地图」自动打开）。
⛔ 别再把它改回同步指令：`deliver` 不落审计，`is_long_task_action` 也不认它，
「同步失败」就永远是黑盒。回归：
`dog_command_control_tests` 的同步地图用例（下发即 `pending`）、
`dog_internal_tests::map_sync_status_report_updates_its_own_audit`、
`business/server` 的 `gateway::commands::map_sync_progress_text_counts_processed_maps`。

**「同步地图」对平台已有记录只认「本体回传的那一份」**（2026-11-27 起，
`business/server/src/handlers/ingest.rs`）：
- **中台把图删了 → 内容没变也要重传**。以前 `mode=refresh` 先比「内容指纹」，一致就
  `skipped`，根本不看中台那张图还在不在，于是「在中台删掉一张图 → 点同步地图」永远
  补不回来（现场删掉 `2026_11_27_09_54_17` 后回执「无需更新 4」，列表里还是没有）。
  现在先看 `alive_map_ids`：中台已删就按新图入库（沿用业务地图 id，`mapInfo` 不带 `id`）。
- **归档行 / 派生占位行 → 跳过，不算失败**。选行顺序是「同设备 > `source=robot-mapping`
  > 有 `source_id` > 未归档 > 最新」；命中不是本体副本的行（`已归档`、控制台
  「派生新版本」建的占位行、中台导入行）一律 `skipped` 并在原因里写明。
  以前拿归档行去覆盖会撞「已发布不可原地覆盖」的 400，整条同步报失败；换成
  「未归档优先」又会把派生占位行（`2026_11_23_10_49_02@v1.1`，园区基线）覆盖成机器人
  原始包、还改指一张新建的中台地图——两头都踩过，别只修一头。
- **跳过原因要回执给中台**：`SyncReport.notes`（「内容未变化」不收，只收归档 / 派生 /
  无中台链接）拼进 `command_result.message`（「…无需更新 5，失败 0；跳过说明：…」），
  中台审计和设备页才解释得清「同步成功、图却没更新」。
- **带 `id` 覆盖不能按 `ownerUserId` 过滤旧行**（2026-12-07 起）：中台
  `/dogInternal/maps/exists` 判活不看 `user_id`，`save_upload` 覆盖却拿新归属人过滤 →
  `user_id=0`（首次回传时设备还没分配用户）或设备换绑的历史图被当成不存在，
  报 400 `Map with id … not found` 且永远补不回来。现在覆盖时按调用者范围找图
  （管理员不做归属过滤，普通用户仍只认自己的），并把 `user_id` 改成设备当前归属人
  （孤儿图下次同步自愈）。回归：
  `dog_internal_tests::map_upload_with_id_replaces_map_even_when_owner_differs`。
回归：`api_smoke::ingest_refresh_reuploads_map_deleted_in_zentai` /
`ingest_refresh_skips_archived_business_row_instead_of_failing` /
`ingest_refresh_leaves_derived_map_versions_untouched`、
`client mapupload::tests::summary_surfaces_meaningful_skip_reasons`。

**下发前先确认「计划要用的地图在狗体上」（2026-12-02 起）**：客户端 60s 读一次本体
4013 `map_path_list`，把目录名随心跳 `maps` 上报（`devices.body_maps` / `body_maps_at`，
迁移 043），平台在 `dispatch::map_block_reason` 里核对，**不在就拦下来**：
- 人工「开始执行 / 重新下发 / 从断点继续」→ 400，提示里写清「要找的本体目录 +
  本体现有目录」，并给出下一步（设备管理 →「同步地图」/ 中台「下发到狗体」）；
  任务**保持待执行**（以前会翻成「执行中」再等看门狗判异常，看起来像「已下发」）。
- 到点自动下发（`schedule::sweep`）→ 只走 `report_waiting`，时间线上是「到点未下发 ·
  原因：设备 X 的本体上没有计划要用的地图…」，窗口内持续重试；设备上线补发
  （`gateway::dispatch_pending_tasks`）→ 只记日志（心跳 10s 一次，写事件会刷屏）。
- 建计划立即下发（`create_task_core`）→ **不拦建计划**，只在时间线留一行
  「暂不下发：地图不在本体上」（现场常常先建计划再下地图）。

三条不能松：① **不知道 ≠ 没有**——老客户端不带 `maps` / 快照超过
`dispatch::BODY_MAP_FRESH_SECS`（15 分钟）/ 没有绑定地图（建图这类无路线任务）
一律放行，退回「客户端自己用 4013 核对」的老行为，升级平台不能把老现场全堵死；
② **候选集合要跟客户端 `MapManager::resolve` 一致**（`mapDir` → `mapPath` 尾段 →
业务 ID → 业务 ID 合成名，见 `dispatch::map_candidates`），少一个就会在「图其实在
狗体上」时误拦；③ **本体此刻正载着这张图**（`devices.active_map_id`）直接放行——
那是事实，比列表新（刚建完图 / 刚载过图时 4013 快照还没刷新）。
客户端侧：`maps::refresh_body_maps` 由 60s 定时器与建图 4001 收尾两条路径刷新
（新地图目录只会在建图时出现），失败保留旧值（退回「不知道」而不是「本体一张图都没有」）。
回归：`tests/body_map_gate.rs`（含心跳 `maps` 链路）、`dispatch::tests::body_map_*` /
`stale_body_map_snapshot_is_not_trusted`、`client state::battery_tests::heartbeat_carries_the_body_map_list`。

**下发前先确认「背包服务正常」（2026-12 起，`dispatch::backpack_block_reason`）**：
计划的航点 / 航段动作（AI 识别 / 拍照 / 录像 / 语音播报 / 红外测温 / 灯光，含计划级
`lightFill`/`lightLed`）全由设备客户端在板端调 `127.0.0.1:8000` 的 `backpack-agent`；
Agent 挂了 / 没起来时巡检能走完但那些动作一个都做不了，现场只看到「任务跑了、什么都
没拍到」。现在客户端 30s 探一次 `GET /api/cameras`（静态配置、毫秒级；别用会跑传感器
子进程的 `/api/temp`）随心跳 `backpackOk` / `backpackError` 上报（`devices.backpack_ok`
/ `backpack_error` / `backpack_at`，迁移 060），平台按**这次真下发的 `routeData`**
（验收过滤 / 跳过点剔除之后）算出依赖动作清单；设备报过背包异常且快照新鲜 → 人工
「开始执行 / 重新下发 / 从断点继续」400 + 原因（任务保持待执行），建计划即下发只在
时间线留「暂不下发：背包服务异常」（**不拦建计划**），到点自动下发走 `report_waiting`
窗口内重试，设备上线补发只记日志。三条不能松：① **不含依赖动作的纯导航巡检不拦**
（背包挂了照常跑，现场可能就是要先走路线）；② **不知道 ≠ 没有**——老客户端不带
`backpackOk` / 快照超过 `dispatch::BACKPACK_FRESH_SECS`（5 分钟）/ 模拟模式一律放行；
③ **动作判据要与客户端六个解码器一致**（`dispatch::backpack_required_actions`：
`录像` 不算拍照、`连续测温` 不算红外测温、`静默通行/关闭语音提示` 不算播报）。
回归：`tests/backpack_gate.rs`、`dispatch::tests::backpack_required_actions_mirrors_the_client_action_parsers`
/ `stale_backpack_snapshot_is_not_trusted`、`client core::backpack::tests::*`。

**一台设备同一时刻只允许一条任务（2026-12 起，`dispatch::device_busy_task` / `device_busy_block_reason`）**：
`执行中` + `已暂停` 都算占用（`core::status::BUSY`）——本体对暂停中的任务**不回** `5003`，
导航能力还挂在它身上，再下发只会拿到 `13897 capability busy`。四条下发路全部过这道门：
人工「开始执行 / 重新下发」→ **400**，文案点名占着的那条任务（任务名 + 任务号 + 状态）；
建计划即下发（`create_task_core`）→ 不推、保持待执行，`task_events(event_type='dispatch')`
写「暂不下发：设备正在执行另一条任务」（**不让建计划本身失败**）；到点 `schedule::sweep`
→ `schedule_wait` 里写原因、窗口内继续重试；设备上线补发（`dispatch_pending_tasks`）→ 跳过。
**同一条**任务重新下发（现场「重新下发 / 从断点继续」）靠 `exclude_task_id` 排除自己，
不受阻挡。`push_task_dispatch` 里还有一道兜底硬门禁：以后新加的路径漏判也发不出去。
以前没有这道门：第二条照样推下去，客户端只能拒单（`BUSY_MARKER`），平台侧却**两条都显示
「执行中」**，看门狗再各自判一次异常——现场看到的只是「点了没反应」。
**并发也要拦**：`push_task_dispatch` / 心跳补发把「置执行态」和「设备上没有别的任务」
写成**一条** `UPDATE ... WHERE NOT EXISTS`，两个人在同一瞬间点「开始执行」也只有一条真的
下去（靠 `rows_affected() == 0` 分流）；建计划那条并发输掉时按「设备被占用」处理（保持
待执行 + 留痕），**不能让建计划失败**（判据是 `dispatch::BUSY_REASON_MARKER` /
`is_device_busy_reason`）。
⚠️ **`ctrl_source=3` 那道门禁要让位给占用门禁**（2026-12-10 09:30 `TK-1209-36` 现场）：
`dispatch::device_block_reason` 里 `ctrl_source==3` 有两条来源——**我们自己的任务**（本体接手
导航能力后必报 3，任务暂停 / 段与段之间也常停在这里）和别人抢权（物理遥控器 / 第三方 App /
本体残留任务）。设备上还有 `执行中 / 已暂停` 的计划时，这一条**必须先让位**（返回可下发，
由 `device_busy_task` 那道门说「设备上还有一条……只允许执行一条任务」并点名是哪条），
否则到点扫描会把「同一台设备上有两条计划到点」写成一串「控制权不在平台（ctrl_source=3）
…关闭遥控器电源 / 退出第三方 App / 官方 App 取消任务 → restart dog_task」，现场只能端着
遥控器干瞪眼。真正空闲时被别人抢权（没任务、`ctrl_source` 仍是 3）照旧拦，文案不变。
回归：`task_device_busy::our_own_running_task_is_not_reported_as_a_control_takeover` /
`an_idle_device_with_a_foreign_control_source_is_still_blocked`。
回归：`cargo test --test task_device_busy`（10 条：执行中 / 已暂停拦、已完成不拦、同一条
可重发、到点等待、建计划即下发、两人同时点只成一条、自己的任务不报成抢权、空闲被抢权照拦）。

**地图状态 / 版本只有中台一个主库（2026-11-27 起）**：`草稿 / 部分标定 / 已发布 / 已归档`
全部由中台维护，业务平台只照搬（`sync_map_statuses`），不再自己发布 / 归档——
以前两边各一套生命周期，才会出现「中台 7 张、业务 12 张」这种对不上（业务侧多的是
种子图、中台已删的孤儿行、控制台派生的占位行，中台多的是业务侧归档后没人管的行）。
同步时的版本规则也搬到中台（`dog/map/service.rs::save_upload`）：带 `id` 的上传
**目标未发布 → 原地覆盖**，**已发布 / 已归档 → 自动新建下一版**（版本号 +1、状态
`部分标定`），不再回 400 逼现场手动派生；中台 `publish` 发布新版本时把同一张本体图
（同 `device_code` + 同 `map_name`）的旧已发布版本归档。业务平台侧跟着走：中台返回新 id
→ 业务库也新增一行（`source_id` 指新版本、版本号取中台 `mapVersion`），旧行继续指向旧版本
（路线 / 任务引用它）；只有「中台那条记录被删了」才复用原业务行。园区基线只能绑
**中台已发布**的图（当前基线原样提交时例外，否则编辑园区会被自己已绑的图卡住），
而且只从**业务库已有**的地图里选——园区表单的「backend 地图库」那一组已经移除
（`/api/map-versions/backend` / `import-backend` 接口仍保留给脚本，导入同样要求中台已发布）。
回归：`dog_map_edit_tests::upload_with_id_creates_new_version_when_published` /
`publish_archives_previous_version_of_the_same_map`、
`api_smoke::ingest_new_zentai_version_creates_a_business_row` /
`park_baseline_requires_a_published_map` /
`import_backend_map_requires_a_published_map`。

**中台「派生新版本」发布后自动对齐业务库（2026-11-27 起）**：派生（`dog/newVersion` /
`save_upload` 新建版本）**只在中台 `dog_map` 加一行**，而业务库的地图行只能由设备回传
（`ingest_map`）创建、`sync_map_statuses` 又只 `UPDATE`——于是「中台派出 v1.1 并发布」
的正确表现是：父图被归档、业务库里那张图**根本不存在**（2026-11-27
`2026_11_27_09_54_17_1` 现场，连着「下发到狗体」一起 400：「中台地图 #x 还没有导入
业务平台」）。现在两条路自动收口：

1. **发布即通知**：`dog/map/handlers.rs::publish_map_handler` 成功后异步调
   `dog/map/business_sync.rs` → 反向控制信道（`kind = map-publish`）→ 业务平台
   `handlers/maps/align.rs::apply_align_map`（HTTP 兜底 `POST /api/zentai/maps/align`）。
2. **状态同步自愈**：`sync_map_statuses`（启动 + `schedule::sweep` 30s + 拉列表时）
   顺手跑 `align::heal_published_versions`，把「中台已发布、业务库没有对应行」的补上
   ——通知丢了、功能上线前的存量数据（含 `2026_11_27_09_54_17_1`）都靠它。

对齐口径：**同一张本体图（同 `device_code` + 同 `map_name`，或同本体目录 `source_ref`；
优先园区基线 / 路线正在用的那行）上，一版一行**——
- 那一行现在指的版本**仍是中台「已发布」** → **绝不改写它**（引用它的路线 / 园区基线 /
  任务保持原样），这一版**新增一行**。现场口径（2026-11-29）：中台同一张本体图有两条都
  已发布的记录（`2026_11_27_09_54_17` v1.0 与改名后的 `..._1` v1.1），业务平台要各占一行，
  而且「之前引用 v1.0 的路线不能被自动改到 v1.1」；
- 那一行指的是**死链接**（中台删了 / 归档了）→ 原地更新 `map_name` / `source_id` / 版本 /
  状态 / 包元数据，**地图 id 不变**，路线 / 园区基线 / 任务引用不用重绑；图名跟着中台走；
- 认不回来（中台手工上传的图）→ 新建一行，且只在园区还没有基线时才绑（不抢运维选的图）。

新增行继承同一本体图那行的园区 / 设备 / 归属人 / `source_ref`（下发地图靠它找本体目录），
`source` 记 `backend`（别让「同步地图」把平台对齐出来的版本改写掉）。

⚠️ **同一张本体图可能有多条「已发布」的中台记录**（中台按「名字 + 设备」认图，改名上传就是
另一条：现场 `2026_11_27_09_54_17` v1.0 与 `2026_11_27_09_54_17_1` v1.1 都停在已发布）。
自愈与发布通知用**同一套口径**（原地升级仅在链接已死时；活链接一律另起一行），因此不会再
出现「两版之间每 30s 来回翻」：活链接不动、死链接才接管。候选按发布时间倒序，只影响
「多个候选同时抢一条死链接行」时谁先接管。回归：
`tests/map_publish_align.rs::published_siblings_each_get_their_own_row` /
`a_row_linked_to_a_published_version_is_never_rewritten` /
`publishing_a_sibling_version_adds_a_row_instead_of_stealing`。两条硬约束：**发布不因通知失败而失败**
（独立任务 + 只记日志），**自愈只做认得回的那一半**（不凭空造图，那种仍走
`import-backend` 由人确认园区）。回归：`tests/map_publish_align.rs`、
`dog_map::business_sync::tests::only_published_robot_maps_are_aligned`。

**删园区先校验关联关系，只剩「园区专属 + 历史数据」才允许删（2026-12 起；此前是静默摘引用）**：
`park_relations()` 先数一遍园区上还挂着什么，**设备 / 路线 / 未结束的任务（`待执行` /
`执行中` / `已暂停`）/ 排班 / 绑定地图** 任何一样 > 0 就 `400` 拒删，文案点名各几个 +
下一步（「把设备 / 路线 / 未结束的任务 / 排班改到其它园区（或删除），并在园区编辑里
取消地图绑定」）。⛔ 别再退回「静默清空 `park_id`」：以前删园区会把设备刷成「待绑定」、
路线和排班丢掉园区、正在跑的任务和园区对不上，现场只看到「园区已删除」，事后没人说得清
那些东西原本归哪。校验通过后：**园区专属的（zones、`park_map_bindings`）删掉；历史 /
审计数据保留、只把 `park_id` 清空**（已完成任务 / alerts / work_orders / map_versions /
task_recordings / task_photos）——跟着园区一起删等于把现场记录抹了。清空这一步也是外键要求：
`work_orders.park_id` / `shifts.park_id` 是**真外键**，不清就 `FOREIGN KEY constraint
failed`（2026-11-29 现场「删 `test` 园区报数据库操作失败」就是这么来的）。另外
`error.rs` 里外键冲突不再当 500：`is_foreign_key_violation()` → 400「仍被其它数据引用，
请先处理引用它的记录」。前端（`views/parks/index.vue::removePark`）在确认框里写同一条口径，
取消要 `catch` 掉（`ElMessageBox.confirm` 取消是 reject）。回归：`tests/park_delete.rs`
（`deleting_a_park_with_relations_is_rejected_with_a_readable_reason` /
`a_device_bound_to_the_park_blocks_deletion_until_it_is_unbound` /
`deleting_a_cleared_park_keeps_history_instead_of_failing`）。

**一个园区可以绑多张地图（2026-11-29 起，迁移 042 `park_map_bindings`）**：
`parks.map_version_id` 仍是**默认基线**（路线没显式指定地图时 `resolve_route_map` 用它兜底，
园区徽章 `parks.map_status` 也跟着它），多绑定放在新表
`park_map_bindings(park_id, map_version_id, is_default, sort_order)`：一个园区挂 N 张图，
其中一张是默认。三条别改坏：① 默认图**必须**是绑定集合的一员（`parks.rs::replace_bindings`
写绑定表时强制补进来并标 `is_default=1`）；② 请求不带 `mapVersionIds` 时**不动**已有绑定
（老前端 / 脚本改园区其它字段照样能用），带了就整表替换，**新加的那几张**过
`resolve_park_map`（中台已发布 + 使用权 + 认领未归属的设备图），**已经绑着的**即使后来被
中台归档也不卡编辑；③ 地图归属 `map_versions.park_id` 仍是「采集 / 主归属园区」**单值**，
一张图可以被多个园区绑定（共用），别把它改成多值。前端：园区表单的「地图基线绑定」就是**一个多选列表**（复选框绑定 + 行内「设为默认」定
默认基线，没有第二个"另选一张"的下拉）。两种口径别混：
- **「绑定地图 N」/ 查看全部 = 绑定表 ∪ 当前基线**（`parks/index.vue::mapsBoundToPark`）。
  只算绑定，**不并 `map_versions.park_id` 归属本园区的历史建图**——以前按归属算，
  园区资产 4 张、只绑 1 张时卡片显示 4，和编辑弹窗对不上（2026-11-29 金澳国际现场）。
  归属但没绑的图在「查看全部」里单列一组「未绑定」（`parkUnboundMaps`），可去编辑园区勾上。
- **路线编辑的地图候选 = 默认基线 ∪ 绑定表**（`routes/index.vue::mapsOfPark`），
  **不再并「归属本园区」的历史建图**：园区认领过 4 张老图、只绑 1 张时，新建路线不该
  列出 4 张让人误选（2026-11-29 金澳国际现场）。要用某张老图就先在园区里勾选绑定。
  唯一的例外是**编辑已有路线**：它当前用的那张（`editingMapId`）即使已不在绑定里也要
  留在候选里，否则下拉变空、保存会把引用清掉；换了园区就自然不再保留。
回归：`tests/park_map_bindings.rs`。

**设备管理可为设备选用园区下的地图（迁移 053 `devices.map_version_id`）**：
设备编辑弹窗里可从所属园区**绑定集合 + 默认基线**里选一张（`null` = 跟随园区默认）。
与 `active_map_id` 分开：`map_version_id` 是人工选定的目标图，`active_map_id` 仍是设备心跳
上报的当前生效图（只在客户端确认载图成功后覆写）。三条别改坏：① 选图必须属于该园区且
未归档（跨园区 / 已归档 / 没选园区都 400，`validate_device_map`）；② 选中的地图优先于
`active_map_id`，`register_ack` 的定位目标（`locate_target_map`）按它下发，设备离线也
不丢目标；③ 地图变更（或编辑设备 / 绑定园区弹窗换园区、清空回默认）保存后自动下发「重新定位」
（载图 + 重定位，带 `mapId` / `mapDir`，离线只记日志不拦保存）；换园区 / 解绑 / 删园区时清空选定值。
回归：`tests/device_map_selection.rs`。

**中台「标注」点位在业务平台只读展示（2026-11-29 起）**：地图编辑器里的「标注」
（垃圾桶 / 消防栓 / 灭火器 / 其他）是**中台独有**的数据——存 `dog_map_marker`、
不写进地图包、也不随「下发到狗体」到本体（见中台迁移 `37_add_map_markers.sql`）。
业务平台以前压根没这个概念，现场在中台标了 3 个点、路线上什么都看不到。现在按
`GET /api/map-versions/{id}/markers`（`handlers/maps/markers.rs`）**只读透传**：拿
`map_versions.source_id` 去中台库查 `dog_map_marker`，坐标与中台一致是**栅格像素**
（左上角原点、y 向下），前端按底图同一个比例画到画布上（路线编辑器 `mapMarkerLayer`、
园区基线详情 `MapBaselineDialog` 的栅格预览）。三条边界：**不落业务库**（标注随时可改，
复制一份必然对不上，也没有离线读的需求）；**没有中台链接 / 中台库不可达 / 老中台没有
标注表一律返回空数组**（标注是锦上添花，不能让路线编辑页挂掉）；**markers 层
`pointer-events: none`**（添加模式下点画布是加航点，别被图标吃掉）；**定位分母必须是
`map_versions.mapWidth/mapHeight`（原始栅格像素），不能是 `/raster` 返回的 `width/height`**
——`map_raster` 会 `downscale_raster(_, 1600)` 把栅格缩到最长边 1600（3947×5973 → 1057×1600），
拿缩放后的尺寸当分母，标注会偏到 3.7 倍远、直接落到画布外（2026-11-29 现场「标了 3 个点、
业务平台看不到」，正是这个）。缩放不改宽高比，所以用 `rasterRect` 做比例映射仍然对。
回归：`tests/map_markers.rs`。

**⛔ `use_preconfigured_tls` 只能收裸的 `rustls::ClientConfig`**（2026-11-27 事故）：
`business/client/src/core/tls.rs` 以前写成 `use_preconfigured_tls(Some(config))`，reqwest 内部
自己会包一层 `Option`，再包一次 downcast 打不中 → `build()` 报 `Unknown TLS backend`；
调用方的 `.build().unwrap_or_default()` 把它变成**没有 TLS 后端**的客户端，之后所有
`https://` 请求只报 `error sending request for url`。现场表现：从 2026-11-26 20:06
（客户端切 https）起到 11-27 11:47，**同步地图全量失败**（中台一张新图都没上来）、
同步媒体 / 回传录像 / 照片上传同样静默失败，日志里只有一句看不出原因的
`登录业务服务失败: error sending request`。现在统一走 `tls::platform_client(timeout)`
（构建失败直接炸出原因，不再 `unwrap_or_default()` 兜底），回归
`client tls::tests::preconfigured_tls_accepts_the_bare_client_config`。

**计划的「发布状态」不是执行状态**：`tasks.publish_status`（`草稿` / `已发布`，迁移 029）
决定自动调度，`task_status` 只管执行进度。**只有已发布的计划才会自动执行定时任务**；
草稿在建计划（`create_task_core`）、设备上线补发（`gateway::dispatch_pending_tasks`）、
后台扫描（`schedule::sweep`）三条自动路径上全部被 `schedule::DueState::Draft` 挡住，
所以草稿也不报「窗口未执行」；人工 `POST /tasks/{id}/dispatch` 不受限（现场要能直接跑一次）。
**默认值必须是 `已发布`**（历史数据 / 老客户端行为不变），改成 `草稿` 等于升级当天全量停跑。
中台一键下发（`/zentai/devices/{id}/tasks`）建的任务固定 `已发布`。
发布 = `POST /tasks/{id}/publish`（先校验时间窗 + 路线坐标），撤回 = `unpublish`。
回归：`schedule::tests::draft_plans_are_never_auto_dispatched`、
`tests/schedule_window.rs::draft_plan_is_not_dispatched_until_published`、
`tests/api_smoke.rs::task_publish_status_gates_auto_scheduling`。

**任务「异常」后可以「从断点继续」**（迁移 038：`tasks.last_waypoint_index` / `resume_index`）：
`task_progress` 的 `waypointIndex`（= 5009 `detail_index`，0 基原始下标）每次落库；判「异常」时按
阶段算断点——在航点上中断（`patrol.point_arrived/waiting/photographing/point_completed`，或老客户端
没带 stage）**重跑该点**（作业可能没做完），正在前往下一点时中断**从下一点开始**，看门狗按
「最后一次到过的点」；同时写一条「中断于第 N 个航点」的 `task_events`。人工
`POST /tasks/{id}/dispatch {"resume": true}`（或显式 `{"startIndex": n}`）→ 载荷带 `startIndex`，
客户端只把 `routeData.points[startIndex..]` 写进本体路径（任务行 / 任务号 / 计划都不变），
`ActiveTask.start_index` 把 5009 的本轮 `detail_index` 加回偏移——AI / 灯光 / 录像 / 播报 / 拍照
与上报的 `waypointIndex` 全按**原始**下标，**不加偏移续跑那一轮会把 P4 当成 P1**。
不带 `resume` 的「开始执行 / 重新下发」= 从起点重跑并清断点；报「已完成」清断点；所有航点都走过
（返程失败）时 `resume_index = NULL`、续跑请求直接 400（不静默从头跑）。
⚠️ **`waypointIndex` 的语义必须是「最近到过的航点」，不是「要去的那一点」**（2026-12-04
`TK-1203-29`）：导航模式（`5000 kind=2`）**段首** `detail_index` 还是空，客户端以前拿
`nav_offset`（本段目标点）顶上，平台把它记成 `last_waypoint_index`，「前往 P1 途中定位失败」
就被算成「P1 已经过了」→ 断点 / 自动重试从 P2 开始，**P1 一次都没执行**（时间线还写着
「从 P1 继续」，20s 后真下发时却带 `startIndex = 1`）。现在客户端段首报的是出发的那个航点
（第一段没有 → 不带），平台 `gateway::tasks::accept_waypoint_index` 也兜一刀：**下标往前跳
只认「到点」阶段**（`is_point_stage`）与 `patrol.returning*`（返程帧带的是最后到过的点），
行进 / 定位 / 排队阶段的前跳一律不记（老平台 + 新客户端、新平台 + 老客户端都安全）。回归
`client pump::tests::navigation_leg_start_reports_the_departure_point_not_the_target` /
`navigation_navigating_without_a_goal_uses_the_segment_start_index`、
`gateway::tests::waypoint_index_acceptance::*`、
`tests/task_resume.rs::travel_reports_do_not_mark_the_target_waypoint_as_visited` /
`arriving_then_leaving_still_advances_the_breakpoint`。回归
`tests/task_resume.rs`、`gateway::tests::resume_point::*`、
`client pump::tests::resumed_run_reports_the_original_waypoint_index`、
`client dispatch::tests::start_index_is_parsed_for_breakpoint_resume`。
⚠️ **导航模式段首的 `progress` 也不能拿本体那一份**（2026-12 现场：起点 → P1 路上
平台把整条路线一个点一个点涂成「已完成」，快走到 P1 又全变回「未完成」）：5009 的
`progress` 是**本段这条独立导航任务**的百分比（分母是段内目标数），上面那条
「段首 `arrived` 改成出发航点 / `None`」之后它会落进 pump 的 `task.progress` 兜底，
于是按段内进度把整条路线填满（`TaskLiveMap` 的 `doneCount = progress × 航点数`），
到点后 `arrived` 变成 `Some(0)`、进度按 `(0+1)/N` 掉回 1/N。现在段首用
`nav_offset`（本段第一个目标的原始下标）算「前面的点都跑完了」：第一段 = 0%、
续跑从 P4 = 30%；巡检（`kind=4`，整条路线一条任务）仍用本体 `progress`。回归
`client pump::tests::navigation_leg_start_does_not_use_the_segment_progress_for_the_route`。

**计划级定位容错（迁移 040：`tasks.locate_retries` / `locate_timeout_secs` / `locate_retry_count`）**：
长直道、广场、走廊这类**周围特征重复**的路段上，SLAM 跑着跑着就漂了；在那种路段**起步**也常
“定位连接超时”。两个旋钮都在计划上：
- `locate_timeout_secs`（默认 60，10~600）随载荷 `locateTimeoutSecs` 下发，是客户端**单次**载图
  重定位等收敛的上限（`locate::ensure_localized`，原来硬编码 `LOCATE_TIMEOUT=60s`）；走廊建议 90~180s。
- `locate_retries`（默认 1，0~10；页面上可改成 0）是**平台级自动重试预算**：任务报「异常」且属于
  定位类失败时，服务端等 20s 后按 `tasks.resume_index` 自动重新派单（有断点从断点续跑、没有断点
  从起点重跑），最多 `locate_retries` 次。**只认「执行中 → 异常」这一跳**（pump 与客户端收尾会各报一次
  「异常」，靠调用点跳变判定 + `locate_retry_count` CAS 双重收口），返程失败（所有航点都到过、
  `resume_index = NULL`）不重派，低电也不重派；非定位类失败走**航点异常策略**（见下一段，
  它有自己的预算，两套互斥——否则一次故障会放大成「N 次点重试 × M 次定位重试」）。人工下发 /
  拖回待执行 / 报「已完成」清零预算。
客户端把失败打标：`task_progress.failureKind = "localization"`（`report::report_abnormal`），
执行途中 5009 持续 30s 报 `121/122/203/210` 会主动收尾并写「定位失效：…」（不再干等 180 s/点 的
总超时）。**两种执行形态都有这条判决**：巡检（`runner/patrol.rs`）与导航（`runner/nav.rs`，
2026-12-02 起的默认形态）同一口径、同一窗口 `LOCALIZATION_LOST_GRACE`。不判的帧有三类：
**起步阶段**（巡检 `pending` / `patrol.preparing|localizing|capturing_origin`，导航
`pending` / `navigation.localizing`）——那几步本体本来就在载图重定位，一次全量重定位现场就是
30s 上下，拿它算「定位失效」等于在刚收敛的那一刻把任务判异常；**停在航点上做作业**
（`ai_patrol::is_point_stage`：`navigation.goal_arrived|settling|succeeded` 与
`patrol.point_arrived|waiting|photographing|point_completed`）——狗本来就不该动；**暂停期间**
（`PauseClock`，恢复时把起算点一起后移）。导航形态没有这条判决时的后果是：结论变成「导航任务
超时」/「本段底盘未被驱动」，文案不含「定位」→ 平台按**航点异常策略**处理，配了「跳过继续」
就把整点作业静默跳掉。回归 `client zhpro::route::tests::start_stages_do_not_count_as_localization_lost` /
`navigation_segment_fails_fast_when_localization_is_lost`，
终态错误按 `13120/13136/13381` + 关键词回看打标；老客户端不带字段时服务端按消息里的
「定位 / localiz」关键字兜底。⚠️ **规划类故障优先于定位类告警码**（2026-12-28
`TK-1228-47`）：P35 终点被障碍物占 → 每 5s 刷 `13380 无有效绕障轨迹，终点附近有障碍物，
等待中`、约 2 分钟后 `13455 等待超时` abort，而同一 120s 窗口里还擦到了级别 1 的
`13381 定位延迟`（现场几乎每 20s 一条、`loc=100` 的告警噪声）；只挑定位类码就会写成
「定位失效」→ `failureKind=localization` → 走计划级定位重试（`1/1` 用完就停），P35 配的
「跳过继续」永远轮不到。现在 `route::failure::describe_terminal_failure` 两类同在窗口里时
按条数取多、平手取规划类，结论写成「航点进不去：…（本体故障码 …）」——**文案里不能出现
「定位」或定位类码值**（否则 `is_localization_failure` 又认回定位）。回归
`client zhpro::route::tests::a_blocked_target_is_never_reported_as_a_localization_failure`。
⚠️ **取消不算定位失败**（2026-12-02 现场 `TK-1127-21`）：遥控器抢 RoamerX 控制权
（`RoamerX 控制权已切换到其他客户端` → `ctrl_source=3`）→ 任务暂停 → 客户端发 `5002` →
本体回 `task cancelled: task cancelled by user`。以前这句会走到「回看 4021 故障码」的兜底，
只要最近 120s 里擦到 `13120`（定位精度差，长直道常刷的**告警级**码）就被改写成
「定位失效：…（本体故障码 13120）」→ `failureKind=localization` → 平台按计划级「定位重试」
自动重派 → **「抢权 → 取消 → 自动重派 → 再被抢权」可以无限循环**。现在
`route::is_cancel_failure`（`cancel…by user` / 用户取消）先行短路，取消原文返回、
不去回看故障码；判定收口到纯函数 `route::describe_terminal_failure(error, fault_codes)`。
回归 `route::tests::a_user_cancel_is_never_reported_as_a_localization_failure`。回归 `tests/task_locate_retry.rs`、
`client zhpro::route::tests::classifies_localization_failures` / `loc_status_loss_classification`。

**航点「异常策略」（迁移 041：`tasks.waypoint_round_start` / `waypoint_retry_point` /
`waypoint_retry_count`）**：`routeData.points[].onFail` 三个值——`跳过继续`（从下一个点接着跑）/
`重试 N 次`（从这个点重跑，最多 5 次）/ `终止任务`（缺省 = 现状，任务报「异常」等人工）。
编辑器属性面板「异常策略」下拉（`web/src/utils/failPolicy.ts` 是解析口径，**别在别处再抄一份**；
新航点默认 `终止任务`）。**消费方是平台，不是客户端**：`gateway/tasks.rs::maybe_auto_retry_waypoint`
在「执行中 → 异常」这一跳读 `waypoint::route_points` → 按断点把任务重派一次（载荷带 `startIndex`，
与人工「从断点继续」同一条路径），每次动作都先写 `task_events`（「第 3 个航点异常，按异常策略
「跳过继续」跳过，从 P4 继续」）。三条不能松：①「目标点」取 `max(resume_index, waypoint_round_start)`，
`round_start` 由 `push_task_dispatch` 每次下发写成 `startIndex`——同一轮的失败有两条「异常」上报
（pump + 客户端收尾），第二条会把断点按断点算回去，没有这个下限「跳过 P3」会永远算回 P3 原地打转；
② 定位类失败走计划级「定位重试」，低电 / 急停 / 本体掉线 / 已取消**不套**策略
（`waypoint::is_untouchable_failure`）；③ 最后一个航点配了「跳过继续」也不能跳（后面没有点），
只写一行说明。重试预算在同一个点上累加、换点归零，人工下发 / 拖回待执行 / 已完成清零；用完只留
「重试已用完」不再重派。回归 `cargo test --test task_waypoint_strategy`、`cargo test --lib waypoint`。

⚠️ **「失败的是哪个点」必须由客户端 `failedIndex` 明确上报，不能拿 `waypointIndex` 顶**
（2026-12-09 `TK-1209-36` 现场）：`waypointIndex` 的语义是「最近**到过**的航点」，而导航模式
一段里可以有多个目标（`plan_segments` 在「到点有作业」的点切开，中间的点只是路过）。狗到过
P3（下标 2）、在去 P4（下标 3，段尾作业点）的路上失败时：终态异常是客户端 runner 一次性报的
（`report_abnormal` 的 `stage` / `waypointIndex` 都是 `None`），平台拿 `stored_last = P3` 一算
断点就是 P3，于是套用了 **P3** 的 `onFail`（默认终止），现场配在 P4 上的「跳过继续」一次都没
生效，任务停在异常、后面的点全不跑（现场看到的是「P3 已经过了，卡在 P4，却跳过不了 P4」）。
现在客户端终态上报带 `failedIndex`（0 基，失败的那个点；`RouteRunner::failed_index`），平台
`handle_task_progress` 优先用它算 `resume_index`（越界不采信、退回老口径），再走
`maybe_auto_retry_waypoint` 套**失败点自己**的策略。设置点：导航段失败取**实际未到达的那个
目标** `segment_failed_target`（还没到本段第一个目标就失败 / 卡住时，失败点就是本段**第一个
目标**，**不能**拿 `seg_points.last()` 段尾兜底——2026-12-15 `TK-1208-34` 现场：P2 跳过后从
P3 重派，P3（纯导航点）+ P4（段尾作业点）同段，狗卡在去 P3 的路上被本体 `navigation.error`
中止，旧兜底报成 P4 / `failedIndex=3`，平台套 P4 的「跳过继续」发现它是最后一个点跳不掉、
任务停在异常，真正过不去的 P3 一次都没被跳过）；「航点进不去」的精确 `target` 同样用它；
巡检取 `stalled_target` 或终点。⛔ 不要把 `failedIndex` 当成「到过了」写进 `last_waypoint_index`；
也不要反过来把 `waypointIndex` 改成失败点——那会让 AI 窗口 / 断点 / 5s 摘要全部错位。
回归 `task_waypoint_strategy::failure_on_a_later_goal_of_a_segment_skips_that_goal` /
`out_of_range_failed_index_falls_back_to_the_old_rule`、
`client zhpro::route::tests::a_blocked_waypoint_fails_fast_with_the_point_name` /
`multi_goal_segment_failure_before_first_goal_reports_the_first_point` /
`segment_failed_target_is_the_next_unreached_goal_not_the_segment_tail`。

⚠️ **异常终态的 `progress` 不能写死 100**（2026-12-15 `TK-1208-34` 12:04 现场）：
P4（最后一个点）没到、任务保持「异常」，但客户端 `report_abnormal` 固定发 `progress=100`，
平台把 `tasks.progress` 记成 100 → 任务详情进度条 100%、`TaskLiveMap::doneCount = progress × 航点数`
把 4 个航点全画成绿色、进度事件标题还是「进度 0/4（100%）」，现场看着像整条跑完了。现在
客户端异常按 `completed_points / total` 发（`report::abnormal_progress`，异常不出现 100）；
平台 `handle_task_progress` 对老客户端写死的 100 再兜一道
`sanitize_abnormal_progress`（`status=异常` 且报 100 时按 `resume_index / route_point_count`
折回；返程失败 `resume_index = NULL` 才保留 100），进度事件标题 `point_index` 缺省时按
`progress × total` 折算已完成点数。回归 `task::report::abnormal_progress_tests`、
`task_waypoint_strategy::abnormal_report_with_100_progress_keeps_the_unreached_points_unfinished`。

⚠️ **「跳过」跳掉的是作业，页面必须说出来**（迁移 045 `tasks.skipped_waypoints`，2026-12-04）：
狗从下一个点接着跑，跑完平台照样写「已完成」——卡片 / 列表 / 看板全是绿的，而那个航点的
AI 识别 / 播报 / 测温 / 拍照 / 录像**一次都没跑**，现场只能点进「执行记录」一行行翻才发现，
于是反复问「明明显示完成，那个点怎么没做」。所以跳过时**记账**（与断点前移同一条 CAS，
`skipped_waypoints + 1`），并且：① **任务「已完成」不清零**（清零就又把这件事藏起来了），
时间线补一行「任务 X 已完成（跳过 N 个航点）：这些点的作业没有执行…要补跑就重新下发 / 如果那个点
本身没问题就把策略改成「重试」」；② 卡片 `跳过 N 个航点` 角标、列表状态列副行、任务详情顶部
黄色提示条（`.skip-banner`）都读它；③ 只有**新一轮**（`push_task_dispatch` 里 `startIndex = 0`、
人工下发、拖回待执行）清零——自动重派带着 `resume_index`，不能顺手抹掉。不做成新状态
（「部分完成」）：执行状态是前端契约 + 调度判据，而「跳过了几个」是这一轮的结果明细。
**「是哪几个点」也要存**（迁移 046 `tasks.skipped_waypoint_indexes`，0 基 = `routeData.points`
下标，库里 CSV、对外 `Vec<i64>`）：只有数量时现场问「地图上能看到没执行的航点吗」是答不了的，
而且进度按比例算（`TaskLiveMap::doneCount`）会把跳过的点画成和正常完成一样的绿点。现在
任务详情横幅列出 `P2 新航点2、P5`，**实时地图**把它们画成红圈 + 斜杠 + 图例「已跳过（作业未执行）」
（`TaskLiveMap` 的 `skippedIndexes` prop，由 `TaskLiveMonitor` 从 `task.skippedWaypointIndexes` 透传；
起点被跳过的航段也不再画「待执行」箭头）；完成事件文案同样带「（第 2、5 个航点）」。
生命周期与 `skipped_waypoints` **完全一致**（同一个 CAS 写、同一批地方清空）。
回归 `domain::models::tests::skipped_point_indexes_are_parsed_leniently` /
`skipped_point_labels_are_one_based`、`task_waypoint_strategy::skipped_waypoints_stay_visible_after_completion_and_reset_next_round`。
回归 `task_waypoint_strategy::skipped_waypoints_stay_visible_after_completion_and_reset_next_round`。
⚠️ **「没有断点」不等于「在返程」**（2026-11-29 `TK-1129-23` 现场：P1 配了「跳过继续」，
狗在**去 P1 的路上**报 `[step AwaitArrival] navigation aborted`，任务停在异常、后面的点全不跑）：
5009 的失败帧常常是 `point=None`（`detail_index` 缺失）→ 客户端不上报 `waypointIndex`，
而下发时 `last_waypoint_index` 又被清成 NULL → 平台算出的 `resume_index` 也是 NULL。
以前一律当「返程失败」直接返回，策略永远不生效。现在 `maybe_auto_retry_waypoint`
按 `waypoint::is_return_stage` + `last_waypoint_index` 分开判：真在返程（`patrol.returning*` /
已经到过航点）不动；**这一轮一个点都没走到时失败点就是 `waypoint_round_start`**，
照常按那个点的策略重派（回归 `failure_while_heading_to_the_first_waypoint_still_honours_the_policy` /
`return_trip_failure_does_not_rerun_the_route`）。`waypoint_round_start` 现在两条下发路径
（`push_task_dispatch` 与设备上线补发 `dispatch_pending_tasks`）都写，漏一条会让续跑那一轮的
「跳过」算回原处。
⚠️ 老路线里存的 `跳过继续`（2026-11-26 之前编辑器给的默认值）**从本次起真的会跳过**——这是字段
第一次有消费方，升级后行为会变（`终止任务` 与「没配」保持原样）。
⚠️ **「一直 13897、客户端重试预算用完」不是那个航点的作业失败，不许跳点**（2026-12-04 10:48
`TK-1203-29` 现场）：狗还在停车点（就是 P1，带 AI 识别 / 播报 / 测温）时 `5000` 回
`13897 resource conflict (capability busy)`（上一轮没释放导航能力），客户端 `run_navigation_segment`
重试 6×5s 后放弃、文案只写「本体上仍有未结束的任务，请先取消或重启本体」——
`waypoint::is_untouchable_failure` 一个词都不命中 → 平台把它当「第 1 个航点作业失败」→
套 P1 的 `跳过继续` → 20s 后带 `startIndex=1` 重派：整点作业被静默跳过，时间线上却写着
「第 1 个航点异常」（它一次都没开始过），10:59 又跳了一次。现在两层收口：① 客户端
能力忙放弃重试的文案带 `BUSY_MARKER`（`handlers::BUSY_MARKER`，`zhpro::route::capability_busy_give_up`；
导航 / 巡检两条路径都带）；② 平台 `is_untouchable_failure` 也认 `13897` / `capability busy` /
「本体上仍有未结束的任务」（照顾没升级的客户端）。回归
`task_waypoint_strategy::capability_busy_before_moving_never_skips_the_first_waypoint` /
`waypoint::tests::capability_busy_during_dispatch_is_not_a_waypoint_failure` /
`client zhpro::route::tests::capability_busy_give_up_carries_the_platform_busy_marker`。

**连续失败熔断 + 事件留痕「谁做的」（迁移 044：`tasks.fail_streak` / `fail_streak_started_at` /
`auto_retry_count` / `auto_retry_at`、`task_events.actor`）**。现场背景（2026-11-30
`TK-1129-23 广汇工业园test4`）：本体定位 / 传感器持续失效时，一条计划 20 分钟里被
「异常 → 执行中」拉了十几次。两个来源叠在一起：① 平台的异常自愈（航点策略 / 定位重试）
每次重派都由 `push_task_dispatch` 把状态写成「执行中」；② 控制台把卡片拖回「待执行」
（顺带清掉重试预算）再点「开始执行」。事件流里既看不出是谁干的，也拦不住。现在：
- `fail_streak` 只在**「执行中 → 异常」这一跳** +1（同一轮的两条异常上报不重复计），
  超过 `ROBODOG_AUTO_RETRY_BREAKER_WINDOW_SECS`（默认 1800s）重新从 1 计，「已完成」清 0；
- `maybe_auto_redispatch` 的**定位重试**分支进门先过 `auto_retry_blocked`：`fail_streak >= 
  ROBODOG_AUTO_RETRY_BREAKER`（默认 5，设 0 = 关熔断）就**不再自动重派**，同一串失败只写
  一条 `event_type='auto_retry_blocked'` 的事件（重派是 20s 一轮，每轮写会把时间线刷满）；
  ⚠️ **航点异常策略（跳过继续 / 重试 N 次）不受熔断限制**（2026-12-15 `TK-1208-34`）：
  它们有各自的预算且会推进路线（跳过每个点最多一次、重试按 max 次用完即停），
  以前熔断挡在所有自动重派之前，配了「跳过继续」的路线失败 5 次后就停在半路、
  后面的点再也不跑。`fail_streak` 照旧累加（计划健康度），只是不拦航点策略；
  回归 `task_waypoint_strategy::skip_policy_keeps_working_after_the_retry_breaker_trips`；
- **人工下发不受熔断限制**（现场已确认过原因），`POST /tasks/{id}/dispatch` 与
  `PUT /tasks/{id}/status` 只清 `auto_retry_count`（本轮自动重派次数），**故意不清**
  `fail_streak`——那是计划健康度，人工反复重跑不该把熔断计数抹掉；
- `task_events.actor` 记「谁做的」：REST 操作写登录账号、中台写 `中台`、自动重试 /
  看门狗 / 到点下发写 `系统`，设备上报的进度事件留空；看板卡片直接显示「自动重试 N 次」/
  「连续失败 N 次」，详情页事件流带操作人标签。
回归：`cargo test --test task_retry_breaker`
（`repeated_failures_stop_auto_redispatch_and_leave_a_trail` /
`manual_status_change_records_the_operator`）。

**巡检的「超时 / 断链 / 重复下发 / 暂停」硬约束**（2026-11-27 `TK-1127-22` 现场复盘；
`client/src/zhpro/route/`（`timeout.rs` / `stall.rs` / `runner/`））：

1. **总超时预算按航段几何算，`180 s/点` 只是下界**（`patrol_timeout_secs`）。
   现场一条 P1→P2 是 **181 m** 直线，2 个点只给 360 s，狗差 1 秒跑完却被判
   「巡检任务超时」直接取消。现在预算 = `90 s 固定开销 + (里程/0.4 m/s + 各点
   dwell/录像) × 1.15`，与 `180 × 本轮点数` 取大（短航线行为不变）；文案里带上
   「本轮 N 个航点，超时预算 Xs」，现场不用再猜。
2. **本体链路一断，正在跑的 runner 必须立刻失败**（`BODY_LINK_LOST`）。断链后重连会
   **换一个新的 `ZhProClient`**，旧 runner 握着死链：收不到 5009、发不出 5002，以前
   只能等满 `180 s/点` 然后误报「超时」（平台 17:18:46 判超时，狗 17:22:23 还在跑）。
   它的 `5002` 失败时把任务号登记进 `client/src/body/orphan.rs`，重连成功后
   `body::finish_relink` → `flush_pending_cancels` **按任务号**补发（UUID 不复用，
   补错只会拿到 `13896`，误伤不了重连后新下发的任务）。
3. **同一 `taskCode` 被反复下发时，旧一轮不许再动平台/共享状态**。下发前
   `previous.mark_superseded()`，旧 runner 收尾时**不上报终态、不动 AI / 灯光 / 播报 /
   拍照**（那些按 `taskCode` 共享，已经归新一轮）；`active` 上下文只在
   `clear_local_runner` 返回 `true`（槽位里还是自己）时才清。以前 17:12:30 旧 runner
   报了一条「任务已取消」把平台任务翻成异常，新一轮的「执行中」上报被「终态不可回退」
   全部丢掉，平台 17:12~17:16 一条进度都没有。
4. **本体受理了任务却不动底盘，不许无声挂住**（2026-12 现场：定位已收敛、手柄能看到任务
   地图，狗不动、尾巴灯停在普通遥控色（蓝），平台只显示「执行中 0%」；人工点一次「暂停 →
   继续」立刻变绿运动）。这种状态 `5009` 里要么根本没有这条任务，要么 `stage` 停在
   `pending` / `patrol.preparing|localizing|capturing_origin`。客户端 `create_patrol_task`
   自带起步看门狗：`START_STALL_GRACE`（60s）内没动底盘就**自动补一对 `5004` → `5006`**
   （一条任务只补一次），到 `START_STALL_TIMEOUT`（150s）还不动作结论（带
   `5009 lifecycle/stage` + `task_state` + `loc` 与处置建议），不再干等到总超时。
   真本体那一步为什么没接上目前没有定论（候选：停在普通遥控模式 / 导航能力被其它任务占着 /
   遥控器抢权），所以这里做的是「复刻人工验证过的解法 + 把结论说清楚」，不要改成无声重发 5000。
5. **暂停不是「跑得慢」：暂停时长不从预算里扣，就会把暂停的任务判死并自动重派**
   （2026-12-02 `TK-1127-21`）。现场 16:05:45 巡检员点「暂停」，本体也确实停在
   `navigation.paused`（5009 一路「任务已暂停」），但导航段的 180 s 预算是纯墙钟，
   16:08:22 照样判「导航任务超时」→ `5002` 收尾 + 上报「异常」→ 平台把
   「已暂停 → 异常」当成一次普通失败，按航点异常策略 20 s 后自动重派（16:09:05），
   狗在暂停期间又跑了起来，最后只能人工取消。
   客户端两个 5009 跟随循环（`create_navigation_task` / `create_patrol_task`）现在共用
   `PauseClock`：暂停期间**不判超时**，恢复时把暂停时长退回 `deadline` 并把
   `accepted_at` / `pending_since` / `final_point_since` / `loc_lost_since` 一起后移；
   暂停期间也**不判**起步看门狗（否则 `5004`→`5006` 会替操作员把暂停解开）、
   pending 排队超时、终点卡死与定位失效。平台侧同时兜一道：`handle_task_progress`
   看到「已暂停 → 异常」只落库 + 写一条 `task_events`（「暂停期间的异常 · 不自动重派」），
   不再走 `maybe_auto_redispatch`——老客户端不升级也不会再把暂停的任务拉起来。

回归：`client zhpro::route::tests::patrol_timeout_keeps_the_per_point_floor` /
`patrol_timeout_grows_with_long_legs` /
`body_link_loss_fails_fast_instead_of_waiting_for_the_deadline` /
`superseded_flag_is_per_round` /
`accepted_but_stalled_task_gets_an_automatic_pause_resume` /
`pausing_does_not_burn_the_segment_budget` /
`a_paused_task_never_gets_the_start_nudge`、
`client orphan::tests::remember_dedups_and_take_all_drains`、
`server tests/task_waypoint_strategy.rs::manual_pause_is_never_auto_redispatched`。
⚠️ 平台侧「任务超时容忍」设置（`platform.task_timeout_minutes`）**只播种、没接线**，
真正生效的是 `server.toml` 的 `task_timeout_secs`（默认 120）/ `task_stuck_secs`（600）；
而且看门狗判异常**只改库 + 推群**，不给狗下发任何指令——所以「平台判失败、狗还在跑」
这条只能靠上面第 1~3 条在客户端收口。

**业务 WS 断线重连不许丢任务上下文**（2026-12-08 `TK-1208-35` 现场：任务判异常、狗还在跑）：
17:26 业务平台发版重启（那次**只发了控制台前端 `robodog-web`**，但 `install.sh` 的
`NEED_ROBODOG` 会把整个 `robodog-ops-server` 停+重启）→ 设备 WS 断开 → 客户端
「原地重连」→ 新 session 的 `active` / `local_runner` 都是新建的 `None`，而旧 session 抛在
后台的 `RouteRunner` 还拿着旧 `active` / `out_tx` 继续驱动本体。结果：平台 17:28 就按
「超过 120s 未收到进度上报」判了异常（设备状态还被刷回「在线待命」，看着像没在跑），
狗把 16/16 航点跑完并返航，17:37 那条「已完成」发进已经没人读的旧 channel（`send()` 不
报错、静默丢弃），任务永远停在 25% 异常；这 10 分钟里 P5–P16 的 AI / 播报 / 测温 / 拍照
与航段 3–14 的录像**全没执行**（平台没有进度就不会下发 `ai_start`）。现在两条一起修：

1. **进程级运行时**（`client/src/runtime.rs`）：`state`（含 5009/1315 快照、`active_map` /
   `locate_target` 留痕）、`active`、`local_runner`、`monitor`、`local_mapping`、`teleop`、
   5s 进度上报器与航点动作运行态（AI / 灯光 / 录像 / 拍照 / 测温 / 播报 / 对讲）全部提到
   `main`，`run_client` 只借用。重连只重建连接与 `BodyLink`，runner 与它的上报链路原样留着
   ——否则「平台看到的」和「狗正在干的」就是两个世界。
2. **常驻发件箱**（`client/src/net/outbox.rs`）：`out_tx` 在进程启动时建一次**不再重建**，
   常驻 writer 往「当前连接」的写半边写；断开时 `clear()`（消息进 64 条缓冲，按序补发）、
   重连 `install()` 换新写半边。197 处 `send(&out_tx, …)` 调用点一行都不用改。

配套：`run_client` 一开始就 `runtime.reset_progress()` 并**不再吃掉第一次 5s tick**，
新连接上 1s 内必有一条 `task_progress`（否则被 30s 去重窗口压住，看门狗照样判异常）；
重连成功时把「缓冲溢出丢了几条」打成一行 `info`，现场排查「上报去哪了」有据可查。
⛔ 别把 `active` / `local_runner` / `state` 挪回 `run_client` 的局部变量，也别把 channel
建在 session 里——这正是本次事故的成因。回归：
`client net::outbox::tests::a_stale_sender_still_reaches_the_new_connection` /
`messages_between_connections_are_buffered_and_delivered` /
`overflow_keeps_the_newest_and_counts_the_drops`、
`task::report::progress_reporter_tests::reconnect_forces_a_resend_of_the_same_payload`。
⚠️ 运维口径：**任务执行期间不要发版**。业务平台前端（`robodog-web`）单独发布也会重启
后端、踢掉全部设备连接；真要在跑任务时发，先等它跑完（或接受这一轮作业缺口）。

**长任务指令一律后台执行，且同一时刻只允许一条（2026-12-14 起）**：`下发地图` /
`同步地图` / `同步媒体` 在 4G 上要跑几十秒到几分钟（同步地图一轮能到 10 分钟），
以前都内联在业务 WS 主读循环里 `await`：那段时间心跳停发（平台 90s 判离线）、后续
指令全攒在 WS 缓冲里。现场 `.236` 就是这样坏的：14:28~14:38 「同步地图」连跑三轮，
期间平台连发 5 条 `下发地图`（14:33/14:34/14:35…）都只进了缓冲，等 14:38:58 主循环
回来才一次性处理（还先被急停全拒），而业务平台的回执等待（当时 60s）早就超时了。
现在 `handlers::is_long_command` 把这三条 `tokio::spawn` 出去、`long_command_gate`
`try_lock` 保证同一时刻只跑一条（第二条立刻回「上一条还在执行」而不是排队）；急停 /
接管 / 本体动作仍内联（点一下要立刻生效）。回归
`client handlers::tests::long_commands_are_the_ones_that_take_minutes`；配合瘦包
（见下面「下发地图只回传本体写回需要的文件」）把 `下发地图` 从 160s 压到十几秒。

**「`5002` 回了 `5003`」不等于本体把任务收掉了**（2026-12-08 `TK-1208-34` 现场）：暂停中的
任务常常只回回执、任务照旧挂在 `.1` 的 `dog_task` 里（`task_state=paused`）。以前客户端
`abort_task` / `flush_cancels` 拿到 `Ok` 就当收掉（只 warn 一句），登记簿里的任务号出了队 ——
那条残留任务再也没人补发，之后每次下发都被门禁拒成「本体正在执行上一轮任务」（
`BUSY_MARKER`），狗一厘米不动；平台的「取消任务」也救不回来：被拒的下发**不会建 runner**，
而 `handlers/control.rs` 的 cancel 以前只经 `local_runner`，落到空处。现在三条口径：

1. **以 5009 回到 idle 为准**：`abort_task`（`zhpro/route/runner/body.rs`）与
   `flush_cancels`（`zhpro/route/cancel.rs`）在 `5002` 收下后仍等 idle，没回到就把任务号
   **重新登记**，由 60s 节拍继续补（`body/orphan.rs`）；
2. **`task_control` 带 `robotTaskId`**（= 平台台账 `tasks.robot_task_id`）：客户端本地
   没有本体任务号（没 runner / 导航模式段与段之间 `mark_active_nav` 把号清空）时，
   `handlers/control.rs::cancel_body_task` 直接拿它 `5002`，同样按 idle 判收没收掉；
   老平台不带这个字段时退回原行为（**不要**拿 5009 里的任务号去猜，那是别人的任务）；
3. 长时间不释放（本体一直回 `5003` 却不动）：先按 **5009 上报的任务号**清
   （`zhpro::route::clear_body_task`，下发门禁自动做，见下文「厂商 2026-12 起不再提供
   `.1` 凭据」）；还是不放只能人工——官方 App 里取消那条任务，或现场处理本体。

回归：`client body::orphan::tests::a_cancel_the_body_did_not_act_on_stays_in_the_registry` /
`a_cancel_the_body_acted_on_leaves_the_registry`、
`client handlers::control::tests::the_platform_body_task_id_is_sent_as_a_cancel_frame` /
`only_a_cancel_with_a_platform_body_task_id_is_used`、
`server tests/task_device_busy.rs::cancel_carries_the_body_task_id_so_a_stale_task_can_be_cleared`。

「跑完要不要返航」是**任务属性**（`tasks.end_task` → 载荷 `endTaskMode`，
`none` / `return_to_start` / `return_to_charge`，不配 = 跟随路线），不是路线属性：
巡检 `5000 kind=4` 只把原始 `points` 写成本体路径，返程由本体按 `end_task` 自己规划。
`routeData.returnLeg` 只进画布显示与里程/耗时/耗电估算，改它不会改返航行为。
没有 `endTaskMode` 时客户端按 `loop_mode == "闭环"` 兜底返回起点（老行为），
所以新增 `endTaskMode` 时**不能**让服务端对所有任务默认下发 `none`，否则升级即全量停返航。
**导航模式（默认形态）的「返回起点」由客户端自己再发一段单目标导航，目标是本体
起步时站的那个点**（起步前从 `1401` 记一份位姿，`RobotState::standstill_pose`），
与巡检 `end_task=1` 由本体 `capture_origin_pose` 采的起点位姿同一口径——
**不是路线 P1 的坐标**（狗可能停在 P1 之外的停车位 / 建图原点 / 断点继续的位置，
回 P1 等于白跑一段）。拿不到可用位姿（固件不推 `1401`、或拍完之后本体又动过）才退回 P1，
日志会写明用的是哪种（`返回起步点 …` / `退回路线 P1`）；**绝不能**退到地图原点。
返程段仍打 `nav_return_trip`（不重跑起点航点的作业），返程失败只记日志、不改任务结论。
⚠️ **返程段对外一律报 `patrol.returning`（非点阶段），消息写「返回起步点 / 已返回起步点」**：
返程目标是起步位姿（或路线 P1），**不在 `routeData.points` 里**；落成
`navigation.goal_arrived / settling / succeeded` 会让任务详情按 `lastWaypointIndex` 把
**最后一个航点**的停留倒计时显示在「回到起点」上，事件流也会写「已到达航点 /
前往航点」（2026-12-14 `TK-1208-34` 现场 10:38:30 / 10:38:33）。返程到达本来就不跑
任何航点作业，所以 `holding_point` 也不能把返程阶段改回点阶段；业务终态那几帧照旧用
本体原始阶段（`classify_stage` 翻成已完成 / 异常）。`navigation.succeeded` 的文案与
前端 `STAGE_LABELS` 都统一成「已到达航点」，别让它以英文原样落进事件流。
回归 `pump::tests::return_trip_is_reported_as_returning_not_a_waypoint_hold`。
回归 `route::tests::navigation_return_trip_targets_the_departure_pose` /
`return_start_goal_prefers_the_departure_pose`、
`state::pose_snapshot_tests::*`。

⚠️ **断点续跑 / 自动重派后，「返回起点」仍要回整条任务最初起步的位置**（2026-12 现场）：
导航模式失败时平台会 20s 后带 `startIndex` 重派（航点异常策略「跳过继续 / 重试」、人工
「从断点继续」都是这条路），新 runner 起步时 `departure_pose` 读到的是**狗此刻站着的位置**
——正是那条异常航点 / 重派起点。以前直接拿它当返程目标，跑完整条路线狗回到了**异常点**，
而不是任务一开始出发的停车位。现在 `nav::run_navigation` 把两个位姿分开：
`departure_start`（第一段进入腿）仍用本轮当前位姿（段预算算的是「从现在到本段目标」的腿），
`departure`（返程目标）在新一轮（`start_index == 0`）用当前位姿并落盘
（`task/start_pose.rs`，跟 `body_map_state` 同目录、文件名 `task-start-poses.json`），
续跑（`start_index > 0`）优先**沿用最初那份**（按 `taskCode` + 本体地图目录名认领；
读不到 / 换了地图才退回本轮位姿）。⛔ 别把落盘放进 `start_index > 0` 的分支：
那记下的就是异常点，正好是现场反馈的错。回归
`route::tests::a_resumed_run_returns_to_the_original_start_not_the_abnormal_point`、
`task::start_pose::tests::*`。巡检形态（`kind=4`）的 origin 由本体 `capture_origin_pose` 采，
不在客户端控制范围（当前默认形态是导航模式，巡检现场遇到同样问题需另想办法）。

**航线下发形态是配置项（`[robot] task_mode` / `--task-mode` / `ROBODOG_TASK_MODE`），两种都保留**：
`navigation`（**默认**，`5000 kind=2`：按「到点有作业」切成若干段，每段一条带
`params.goals` 的导航任务；协议有正式文档 §2.5.1.4 / §2.6.6，平台主用）与
`patrol`（**备选**，`5000 kind=4`：写 `nav_paths`，航点 / 到点等待与拍照由本体执行；
厂商没有 `kind=4` 文档，字段是从官方 App 报文反推的，导航形态出问题时一行配置切回来）。
默认值 2026-12-02 起从 `patrol` 改成 `navigation`（现场 `.246` 早就手工切过去了，代码默认要跟上）；
改回去只动配置、不用换二进制。
**速度优先级：航段速度 > 路线默认速度（`speedLimit`）**：路线编辑器每段的 `speed`
（`routeData.legs[i].speed` = P_i→P_{i+1} 那一段，`returnLeg.speed` = 返航段）配了就按它跑，
没配 / <=0 才退回 `speedLimit`（= `routes.default_speed`）。导航模式一条 `5000 kind=2` 只能带一个
`speed_limit`，所以 `plan_segments` 在**到达速度变化处**也切段，段速 = 到达本段首个目标的那一段
（`FlightPlan::arrival_speed`），返程段用 `return_speed()`，段预算按同一个速度算；巡检形态
（`kind=4`）整任务只有一个速度，取已配航段里最慢的那段（`patrol_speed()`，不超速）。平台估算
时长（`domain::geo::route_metrics`）同口径按段计。回归 `route::tests::leg_speed_overrides_global_speed_limit` /
`navigation_segments_break_at_speed_changes`、`task::dispatch::tests::leg_speeds_take_priority_over_global_speed_limit`、
`server domain::geo::tests::duration_uses_leg_speeds_over_default_speed`。
⚠️ **导航模式按段下发，段内 `detail_index` 不是路线下标**：runner 在每段 `5000` 前把
`ActiveTask.nav_mode / nav_offset / nav_total / nav_final_segment` 写给 5009 pump，pump 用
`ActiveTask::route_index` 换算回原始下标再查 AI / 灯光 / 录像 / 播报 / 拍照 / 测温的动作表；
**路线各段（含最后一段）的终态都不是业务终态**（只报「执行中 · 航段完成」、阶段仍报
`navigation.goal_arrived`，AI 窗口 / 录像 / 播报 / 灯光都继续），段尾按 `max(dwell, recordSeconds)`
停住做作业，下一段 `navigation.navigating` 才走「离开航点」收口；业务终态由 runner 收尾上报。
返起点另发一段单目标导航并打 `nav_return_trip` / `nav_final_segment`（**不重跑起点作业**）；
返充仍走 `5014`。服务端 `ai_patrol::is_point_stage / is_arrival_stage /
is_travel_stage` 都要认 `navigation.*`（否则中断续跑会跳过当前点 / 航段窗口不开）。
⚠️ **导航段的段预算要算「进入本段的那条腿」，并且要有「受理了但没驱动底盘」的看门狗**
（2026-12-03 补，`route.rs` 的 `patrol_timeout_secs_from` / `MotionWatch`）：段是按目标点切
的，`points` 里只有目标，原先 `patrol_timeout_secs(points)` 算出的里程漏了「上一个航点 →
本段第一个目标」那段路，「一段一个目标」就永远只拿 `180 s/点` 的下界（`TK-1203-30`：
P9→P10 直线 80.8 m 也只给 180 s；上一腿 P8→P9 的 114 m 实际跑了 145 s）。现在
`run_navigation` 把 `plan.waypoints[absolute_start - 1]` 当 `entry` 传下去（**只算里程不
算作业**）。另一半更关键：导航段第一帧就是 `lifecycle=running` + `navigation.navigating`，
旧的起步看门狗（只认 `pending` / `navigation.localizing`）永远不会触发 —— 现场那次狗在 P9
上一厘米没动（本体停在 `remote`、`ctrl_source=1` APP 占着控制权，nav2 的 `cmd_vel` 全被
丢掉），客户端只能等满 180 s 报一句「导航任务超时」。现在每段 `5000` 前先对齐控制权
（`ensure_segment_control`：`ctrl_source` ≠ 3 就作废本地标记 + 重发 `1204`；**返程段
（`navigate_back_to_start`）也算一段**——2026-12-14 `TK-1208-34` 返程段漏了这一发，
P3 到点后控制权交回 APP（3 → 1 / `mode=remote`），「返回起步点」5000 被受理但底盘
60 s 没动，才被看门狗用 `1204 + 1302 cmd=62 + 5004/5006` 踢起来；那对暂停/恢复让平台
进度里冒出一条「任务已暂停（100%）」，现场以为是谁点了暂停），并用
`MotionWatch`（`progress` +3 点 / 1315 里程 +0.5 m / 到点下标 ≥ 1）判「到底有没有在走」：
60 s 没动就补一次 `5004` → `5006`，150 s 还不动就给出带 `progress` / `ctrl_source` / 模式的
结论。只在 `ctrl_source` **已知且 ≠ 3** 时才判（3 = 本体内部任务；那种固件的 `progress`
可能是「到点数」口径，一段一个目标时永远是 0）。回归：
`client zhpro::route::tests::navigation_segment_nudges_when_the_body_never_moves` /
`navigation_segment_reports_no_drive_instead_of_a_bare_timeout` /
`navigation_segment_owned_by_the_body_is_never_nudged` /
`navigation_budget_counts_the_leg_into_the_segment` /、
`motion_watch_needs_real_movement_not_the_stage_string` /
`navigation_return_trip_aligns_control_before_the_5000`。
⚠️ **补发 `1204` / `1302` 不等于本体真的接手**（2026-12-14 11:15:19 同一现场）：这个固件
不回 `1303`，效果只看 1315，而 `ctrl_source=3` 是**导航任务被受理那一刻**才出现的（同日
11:14:07 / 11:14:42 两段都是 5000 之后 0.1~0.3 s）。所以 `5001` 之后会再复核一次 1315
（`SEGMENT_CONTROL_CONFIRM`=3 s，只看 `ensure_segment_control` 返回的 `SegmentControl::Sent`）
——正常段立刻变 3；没变就把起步宽限从 60 s 收到 15 s（`CONTROL_UNALIGNED_GRACE`，结论时限
150 s → 90 s），不再白等整分钟。`Ready` / 读不到 1315 一律不缩短（「不知道 ≠ 有问题」）。
**那对自愈的 `5004/5006` 也不许报成「任务已暂停」**：`RouteRunner::mark_auto_nudge` 记时刻
（`ActiveTask::nudging_since`），pump 在 3 s 窗口内按「执行中 · 起步恢复中（本机自动）」报、
阶段不落到 `*.paused`（返程段照旧报「返回起步点」）。回归：
`unaligned_segment_control_shrinks_the_start_watchdog` /
`navigation_segment_rechecks_the_takeover_after_the_5000` /
`task::pump::tests::the_runner_nudge_is_not_reported_as_a_paused_task` /
`a_real_pause_is_still_reported_as_paused`（假本体 `navigation_mode_switch_ignored` 复刻
「1302 被固件丢掉、只有 5006 才接手」）。
**强制恢复阶梯（现场口径 2026-12-03，`[body] force_control` / `auto_restart` 默认都开）**：
「起步不动 + 平台没有完整控制权（`ctrl_source != 3`）」时不许只报结论，要按强度逐级上手段：
① 60s 没动 → `1204` + **`1302 cmd=62`（切导航模式）** + `5004`→`5006`（`force_take_control`；
只补 `1204` 不行：现场第一次本体回了 `1205`（`client_id=3`）但 1315 一直报
`ctrl_source=1`/`mode=remote`，nav2 的 `cmd_vel` 全被丢，狗 60s 一厘米没动，同一条路走第二遍
才生效）；② 150s 还是没动 → `run_navigation` 里 **重启 `.1` 的 `dog_task`**
（`robot-launch restart dog_task`，不动 `motion_control`、腿不掉力、清掉卡死的急停/残留任务）
→ **等本体回到可发任务的状态（`wait_body_ready_after_restart`：`0/1` 或连续满 `LOCATE_READY_SETTLE`
的 `100`）→ `ensure_localized` → 重发本段**。
三条不能松：**一条任务只重启一次**（`should_restart_body`，再不动就按原逻辑报错，别把狗
反复重启）；**重启完先看定位还在不在，再决定载不载图**（`loc=0/1` = 新 `dog_task` 手里没图，
**必须** `ensure_localized` 载图，否则 `5000` 只会拿到 `localization not ready: not converged`，
2026-12-03 18:17:43 就是这么挂的；`loc=100` = `.234` 的定位节点根本没被动过，图还在内存里，
**不要**再载一份 6.5~8.8 GB）——2026-12-04 17:42 `TK-1204-31` 就是旧实现死等 `0/1`：必然白等
90s 超时、把一次成功的恢复写成「自动重启算法服务也失败」，紧接着平台自动重发又多载一份图，
把 `.234` 顶到 OOM；
**只认「没驱动底盘」这条结论**（`is_no_drive_failure`，跑得慢 / 定位失效 / 取消 / 断链
一律不碰本体）。回归 `zhpro::route::tests::only_a_no_drive_failure_restarts_the_body_once` /
`navigation_segment_nudges_when_the_body_never_moves`（断言 `1302:62` 在 `5004` 之前）、
`mapping::tests::a_body_that_stayed_localized_is_ready_right_after_a_restart` /
`a_body_without_a_map_is_ready_right_after_a_restart`、
`client tests/config_tests.rs::body_force_recovery_defaults_on_and_can_be_disabled`。

⚠️ **「没驱动底盘」只能拿 1315 判，不能只看 `ctrl_source`；第一段的预算要算「起步位姿 → P1」**
（2026-12-10 `TK-1208-34` 现场）：`5000 kind=2` 受理后 `ctrl_source` 变成 `3`（本体内部任务）
是**正常**的，可那段路的三个「在走」信号全哑 —— 一段只有一个目标时 `progress` 整段是 `None`
（取消那帧才出数）、`mile_data` 在这台固件**恒 0**、`detail_index` 到点前一直是空。老口径
「`ctrl_source != 3` 才判卡住」于是整段沉默，只能等 180s 段预算到期被判「没驱动底盘」→
自动 `robot-launch restart dog_task`；现场看到的就是 **「变为蓝灯、直接趴下、大约 1 分钟站
起来继续走」**（重启 `dog_task` 让本体卧倒），而人工点一次「暂停 → 继续」它立刻就走了。
现在两条都收口：
- 起步看门狗多一个来源：**1315 `still_for`（`speed` / 里程合成）持续 ≥ `START_STALL_GRACE`
  一点没动**就补那一对 `5004`→`5006`（`ctrl_source=3` 也判）；但**排除「规划器一直报
  `13377/13378/13380/13440/13446/13452/13455`」**的那种（那是这个点进不去，见 `waypoint_stall_reason`，
  补暂停没用，还会顺带切一次导航模式、可能白载一份 6.5~8.8 GB 的图）。判定阶段限定
  `is_travel_stage`：到点停留 / 段尾作业时狗本来就该站着，不能拿它算「没动」。
- 段预算把**起步位姿 → 第一点**那条腿算进第一段（`plan::segment_entry`）：`routeData` 里
  没有「起点」这个点，不算的话「起点离 P1 很远」的第一段永远只有 `180 s` 地板。起步位姿
  **不管要不要返起点都要等**（最多 `DEPARTURE_POSE_WAIT`，缓存命中 0ms）——2026-12-10 15:56
  那次就是「不返起点 → 不等」拿到 `None`，第一段退回 180s 地板。
- **预算到期但本体还在走就延长，不按超时收尾**（`should_extend_segment` + `PauseClock::extend`，
  每次 +1 份预算、最多 `NAV_BUDGET_EXTENSIONS`=2 次）：判据是 1315 最近
  `NAV_STILL_MOVING_WINDOW`=20s 内动过。同一现场 14:59 那次 `180s` 预算到期时取消帧
  `progress=50.1%`（这一腿实际要 ~360s）→ 平台按 P1 的「跳过继续」把**整个航点**跳掉
  （AI / 拍照 / 播报一次没跑，任务照样「已完成」，只有横幅和地图红圈说明跳过了 1 个点）。
  走到一半卡住（`still` 涨过窗口）**不延长**，照旧给超时 / 「没驱动底盘」。

回归 `navigation_segment_nudges_a_body_driven_task_that_stands_still` /
`a_recent_movement_in_1315_counts_as_walking` /
`segment_entry_uses_the_departure_pose_for_the_first_leg`。

**到点停留期溜车 → 自动锁定驻车，解锁走「站立」（2026-12-23 加，`nav.rs::hold_with_slip_guard`）**：
2026-12-17 `TK-1217-40` 到点停在坡上做作业期间滑了 ~2 m，而 `is_travel_stage` 为假时
（`hold_at_point` 期间）完全不判溜车。现在停留期盯 1315：`speed` 模长连续 3 帧 ≥ 0.15 m/s
或里程相对停留起点涨 ≥ 0.3 m → 下发 `1302 cmd=13` 锁定驻车。
**现场实测（`.236` / `Hermes`，2026-12-23 10:26）**：`13` 是**姿态锁定不是急停** ——
0.1 s 后 1315 `motion_status=locked`、`estop.software` 不变；解锁发 `1302 cmd=10`（站立）→
0.2 s `stand_up` → 1 s 后 `walk`；`19 步态行走` 用不上（按钮留作备用）。
锁定态 `motion_status=locked` 与卧倒一样拦任务类指令（提示点站立解锁），网页摇杆也禁用（`canGait`）。
停留结束（含取消 / 低电 / 出错）**一律解锁**并等 1315 离开 `locked`（`UNLOCK_TIMEOUT`=10s）；
锁了还在滑 / 解锁超时 → 断点留在当前点并报「停留期溜车」。
回归 `slipping_during_the_point_hold_locks_and_unlocks_by_standing` /
`slipping_after_lock_fails_the_point_and_still_unlocks`（`mock_body::MockOptions::slip_while_idle`）。

⛔ **厂商 2026-12 起不再提供 `.1`（RK3588 运控机）的登录账号密码：“重启算法服务”不再是兜底**：
`robot-launch restart dog_task` 靠 `[body] ssh_*` 密码 ssh，凭据没了那条就只能白等 45s 超时。
所以分两条收口：① 现场置 `[body] restart_enabled = false`（`ROBODOG_BODY_RESTART_ENABLED=0`）
→ `Config::body_restart_available()` 为假：`recovery_from_config` 不接 `RestartJob`（自动恢复
阶梯不做无用的 ssh）、平台指令只回「未启用」；`ssh_password` 空也判不可用（空串会被
`pick_string` 当“没配”回落到出厂密码，所以停用要用**开关**，不能只删密码）。
② **清残留任务 / 卡住的导航能力改走协议**（`zhpro::route::clear_body_task`）：
`5009 current_task.task_id` / `pending_task.task_id` 就是那条任务的号，下发门禁
（`handlers::task::gates::clear_orphan_body_task`）先补登记簿里的号、仍不 idle 再按上报号清，
阶梯 `5002` → `5004`+`5002` → `5006`+`5002`（暂停态任务对 5002 只回回执，`TK-1208-34`），
**判据始终是 5009 回 idle、不是 5003 回执**；清不掉就登记孤儿簿按 60s 节拍继续补，并把
「本体正在执行上一轮任务」拒给平台。`13897` 的第 1 次重试（导航 / 巡检两条路）也走
`RouteRunner::clear_residual_body_task` 清一次，不再指望重启。开关
`ROBODOG_CLEAR_FOREIGN_TASK=0` 退回老口径（只补自己的号）。⚠️ 防误伤靠调用方前置条件（无 runner / 无 `active` / 不在建图），
这一同步特别重要：**不能**把正在跑的自己任务或人工在 App 里跑的任务取消掉。
⚠️ **卡死的软件急停没有协议解**：清急停本身就是 `1302 cmd=1`，它失效的原因正是
sdk 通道 / `dog_task` 卡住（`deploy/robodog-body.md` §10：`.234` 重启清不了，1302 发出
状态不变）——这条只能人工现场处理（官方 App 取消 / 重启本体），别再写成「重启算法服务」的自动兜底。
回归：`client zhpro::route::tests::a_paused_residual_task_is_cleared_by_pause_then_cancel` /
`clearing_a_task_the_body_never_had_is_a_no_op`、
`tests/config_tests.rs::body_restart_can_be_disabled_when_the_vendor_stops_giving_credentials`。
⚠️ **`navigation.settling` / `navigation.succeeded` 也算「还在航点上」**（客户端与平台两
份 `is_point_stage` 都不能漏）：本体到点后连发 `goal_arrived` → `settling`（`lifecycle`
还是 running），狗其实还站着做 `hold_at_point` 停留。2026-12-02 `TK-1202-28` 现场：
`settling` 不在白名单里 → 点级 AI 窗口开了 300ms 就被当成「已离开航点」关掉（一帧都识别
不完），微信群只有「航段 1→2」的检出、航点一条都没有。
⚠️ **段尾那串 `navigation.navigating` 不是「离开航点」**：本体到点后在
`goal_arrived → settling → navigating → 段终态` 里收尾，狗根本没走（runner 正在
`hold_at_point` 睡 dwell）。所以导航模式下 runner 到达**本段最后一个目标**时把
`ActiveTask::holding_point` 置 true（下一段 `mark_active_nav` 清掉），pump 据此：
① 不走「离开航点」分支（点级 AI 窗口保留、航段窗口不开）；
② 对外阶段与 5s 定时摘要都记 `navigation.goal_arrived`（否则平台 `on_progress`
看到 `navigating` 就把窗口关了）。回归
`client task::pump::tests::navigation_mode_keeps_the_point_window_until_the_next_segment`
（第 ④ 步就是这串收尾帧）。
⚠️ **航段窗口的起点是「从哪个航点出发」，不是「当前要去哪个点」**：导航模式段首
`detail_index` 还是空，此时 `nav_offset` 是**本段第一个目标**，出发点是 `nav_offset - 1`
（第一段没有上一个 → 不开航段窗口）；返程段（`nav_return_trip`）才是 `nav_offset` 本身
（`returnLeg` 的动作表下标 = 最后一个航点）。以前拿目标点当下标，第一段 `5000` 一发出
就把 `legs[0]`（P1→P2）开起来了，狗还没到 P1 就在「航段 1→2」里识别，P1 停留期的检出
全被算到航段上。回归：
`client task::pump::tests::navigation_mode_keeps_the_point_window_until_the_next_segment`、
`client actions::ai_patrol::tests::point_stages_keep_window_others_do_not`、
`server ai_patrol::tests::point_stages_keep_window_others_do_not`。
切 `navigation` 前先确认 `.234` 与 `.1` 的 `robots_dog_msgs/NavigationState.msg` 一致（历史坑见
`deploy/robodog-issues-2026-11-14.md` §3）；回归 `zhpro::route::tests::navigation_mode_runs_one_task_per_segment` /
`task::pump::tests::navigation_segment_terminal_keeps_the_task_running` / `config_tests::task_mode_*`。

**「原地待命」的停车位就是最后一个航点**（`end_task = 0` = 停在最后一点），所以终点
必须留 ≥0.5 m 净空：本体规划器把贴障碍的目标判成被占据（`13377 无有效绕障轨迹` /
`13446 目标被障碍物占据`），5009 会停在「前往 P{n}」，既不终态也不报错。服务端
`handlers/maps/clearance.rs` 用地图包的 `map.pgm` 算欧氏净空（只认占据格，未知格不算障碍），
路线校验新增「终点停靠净空 / 航点净空」两项，**发布时任一点 <0.15 m 直接拒绝**、终点
<0.5 m 在 `task_events` 留痕；客户端在「只剩最后一个点 + 150 s 内 3 次规划类故障」时提前
报「终点进不去」并给出改法（`route.rs::final_point_stall_reason`，故障码来自 4021 的本地
日志 `ZhProClient::recent_fault_codes`），不再干等 `180 s/点` 的总超时。
**中途点进不去也一样要当场给结论**（`route.rs::waypoint_stall_reason`）：本体停在原地
≥90 s 且期间 ≥3 次规划类故障（`13377` / **`13378` 离障碍物太近，等待中** / `13380`
终点附近有障碍物，等待中 / `13440` / `13446` / `13452`、`13455` 等待超时）就报「航点 P{n} 进不去」——现场 2026-12 就是前往下一个航点时一直刷
`code=13378, 级别=1`，配了「跳过继续」也只能干等段预算跑完。客户端**只给结论、不自己
跳点**：`onFail` 的消费方是平台（`business/server/src/domain/waypoint.rs`），收到「异常」
后按断点 + 策略重派（`startIndex`）。文案里不能出现「定位 / 低电 / 急停」这类词，否则会
被 `is_localization_failure` / `is_untouchable_failure` 分流掉、绕开航点策略。
判据用 `RouteRunner::body_unmoved_for`（1315 里程 + `speed`，`mile_data` 恒 0 也能判）。
⚠️ **这个 90 s 必须是「已经开始要求它为这个点动」之后的 90 s，不是「上次动到现在」**
（`route.rs::StallWatch`，2026-12-04 现场：「有人挡了一下，几秒钟就跳到下一个航点」）：
航点停留（`dwell` + AI + 拍照 + 录像）本来就一动不动，段与段之间那几十秒会被算进“停住
时长”，新一段刚下发就快满窗了，行人一挡（`13378` 每 5 s 一条，3 条只要 15 s）就判
「P{n} 进不去」→ 平台按「跳过继续」把**整点作业**跳掉，而那个人一会儿就走开了。现在
基线是「本段进入行进阶段（`navigation.navigating` / `patrol.navigating`）的时刻」，与
「本体多久没动」取小；暂停恢复也重新起算。另外**第一次满窗只让一次**（只记日志、时钟
归零），第二次仍然一动不动才给结论——总等待 180 s，与老的 `180 s/点` 同量级。
回归：`the_stall_clock_starts_when_the_segment_asks_for_motion` /
`a_long_dwell_before_the_segment_is_not_a_stall` /
`a_blocked_waypoint_fails_fast_with_the_point_name`。
厂商文档里**没有**巡检（kind=4）的到点容差（`goal_tolerance` 只在 `kind=2` 有，`4024`
路径点只有 `type/tasks`），所以「差 0.3 m 就收尾」做不到——长期解是向厂商要巡检容差，
停车点与巡检点解耦的设计见 `business/docs/waypoint-clearance.md`。

**「AI 识别」可选云端视觉大模型做推理验证（2026-12 起）**：路线动作 / 实时视频面板的
「推理引擎」可选 `local`（默认，板端 RKNN）或 `cloud`（阿里云 DashScope，默认
`qwen3.8-omni-flash`；`DASHSCOPE_MODELS` 候选清单默认 `qwen3.8-omni-flash,deepseek-v4.1-flash-1214`）。平台可**按动作 / 实时视频
选择云端模型**：路线动作字段 `aiCloudModel` → `ai_start.models[*].model`（直连 / 客户端
两条路 + 顶层 `model`）→ 板端 `/api/detect/start|config` 的 `model`；空 = 板端默认。
平台 `GET /api/ai/scenes` 的 `cloud` 从设备上报的目录快照汇总默认 / 候选清单供路线编辑器
下拉。⚠️ `deepseek` 是推理模型：`reasoning_content` 与正文共用 `max_tokens`，默认 512
会被截成空正文（`finish_reason=length`），故推理模型至少 3072（`cloud_ai.max_tokens_for`）。
`qwen3.8-omni-flash` 2026-12 免费额度已用尽（HTTP 403 `insufficient_quota`）。云端引擎**不是新增模型包**：仍选同一个 `scene` 的类别目录，板端
`cloud_ai.py` 把抓帧发云端返回 boxes，走**同一套** `_emit` / `_plan_frame` / 数量核对 /
存证 / 媒体归档；本地与云端模型可同窗口混跑（云端独立 worker 线程，不占 NPU、不阻塞本地
调度）。**多帧批量多图一次请求**：DashScope 一条消息可放多张图，云端 worker 按相机把
连续帧攒批（`DASHSCOPE_BATCH_MAX_FRAMES` 默认 4 张、`DASHSCOPE_BATCH_WINDOW_SECS`
默认 1.0s，仍受 `DASHSCOPE_MIN_INTERVAL_SECS` 限流）；3 fps 巡检 ≈ 每 1~2s 一个请求带
3~4 张图，不再每帧一次请求；`cloud_ai.detect_frames()` 按模型逐帧返回的 `frames[*].frame`
序号拆回逐帧结果（兼容单帧格式：归到最新一帧），单帧 `detect()` 保留兼容。**航段数量核对**
（`scope=leg` + `count`）不再 3 帧早结算：全程累计，`unique`（默认，跳帧 track 去重，含云端
`track` 编号 + 锚帧；跟踪按**同相机**关联 + track 速度外推抵消机器狗自运动断轨 +
`DETECT_LEG_TRACK_MIN_HITS` 可配命中确认帧数，跨批模型编号只在 2× 门限内放宽不无条件合并）或 `max` 口径，窗口收口才出结论；同时产出「模型判过的帧 + 每帧自己的框」
带框 mp4（落 `RECORD_DIR/<plan>/leg<n>-ai-*`，走「回传录像」传平台）与 `ai_timeline.jsonl`；
⚠️ 拼 mp4 的编码器按 `ffmpeg -encoders` 探测（`libx264`→`h264_rkmpp`→`h264_v4l2m2m`→`mpeg4`），
**板端 ffmpeg 没有 libx264**（只有 `h264_rkmpp`），写死 `-c:v libx264 -preset` 会 exit 8
（`Unrecognized option 'preset'`）→ 视频永远出不来，告警只剩证据图（2026-12-25 现场）；
窗口内有 `cloud_error` 时 `ai_end.cloudError=true`，服务端不把云端全失败当成 0≠N。回归
`leg_count_selftest.py` / `cloud_ai_selftest.py` / `ai_client_mode`。API Key 走环境变量 `DASHSCOPE_API_KEY` 或板端 `backend/dashscope_api_key`（600，
gitignore），**绝不写进仓库或接口响应**；缺 key / 断网 / HTTP 错只记日志并返回空框，
绝不影响本地模型与巡检。链路：`aiEngine` → `ai_start.models[*].engine` / 顶层 `engine`
→ `/api/detect/start|config`。设计、自定义标签说明（`aiLabelNotes` → `labelNotes` → 云端提示词）
与告警「判断原因」（云端顶层 `reason` 一句话总结本帧**所有**检出、不限制字数，逐框 `reason`
说明这一处，同类别多处用 `；` 合并 → `plan_hit.judge_reason` → `ai_detect/ai_alert.reason`
→ `alerts.content`，企业微信与工单都读它；客户端 / 平台优先取整体 `judge_reason`、正文不截断
120 字；**别和 `plan_hit.reason`（窗口结束原因）混**）
云端提准口径（2026-12）：`labelNotes` 内置类别与自定义标签都能填，上限统一 500 字
（板端 / server / client 三处一致）；请求带 `DASHSCOPE_TEMPERATURE`（默认 0）+ 反例边界提示；
**二维透视约束**（2026-12-25 AL-2922 误报：白色 SUV 完整在车位内，广角侧视角显得车身倾斜被云
模型判「未规范停车」）：先在规则开头交代取景几何——「固定低机位广角相机（离地低、近似平视、
存在广角畸变、只能看到单视角看不到被遮挡部分）」（**只写相机几何，不写「机器狗视角」**：
模型对身份没有稳定先验，只会引入与判定无关的脑补并污染告警正文）；通用规则禁止用画面轮廓/
边线倾斜推断真实三维朝向，只认可见的压线/
跨线/越界/占道证据；`未规范停车/违停/占道` 类标签再追加停车边界（未压线未跨线不算，只有前端
T 形标记没有完整侧边线时禁止判「未与标线平行」）——见 `cloud_ai.build_prompt`；
停车类标签还要求每条检出带结构化 `evidence`（`full_stall_visible/side_lines_visible/
front_line_visible/wheel_or_body_cross_line/occupies_lane/in_parking_area`），`detect.py::_emit`
走 `parking_gate.py` 保守裁决（`DETECT_PARKING_GATE` 默认 `shadow` 只写 `kind=parking_gate`
日志不丢框，`1` 才强制过滤；无 evidence / 仅透视倾斜 / 只看得到前端 T 标都算无法举证）；
`fire` 版本别名归并为 `fire` 去重；`fire-lane` 默认启用重叠门禁（`DETECT_FIRELANE_GATE`，障碍物与
`FirelaneArea` 重叠 ≥ 0.10 才算占用，行人/通道区本身不算；**模型没回 `FirelaneArea` 时原样放行**——
2026-12-25 现场航段 2→3 模型只回 4 个 Car、没回 FirelaneArea，门禁 `return []` 把整帧框全丢，
平台只剩「未检出车辆」）；`synthetic` 无坐标占位框不触发 `exist`
告警（板端 `_emit` + server + client 三层过滤）；纯 `cloud` 点级数量任务采样结论取中位数帧
（`DETECT_CLOUD_COUNT_AGG`）；`hybrid` 漏报兜底默认关（`DASHSCOPE_HYBRID_RECALL_INTERVAL_SECS`>0 开启）。
**云端请求日志**：`cloud_ai.py` 每次请求写一行 `cloud_ai_log.jsonl`（`DASHSCOPE_LOG_FILE`，默认 backend 目录，
8MB 轮转 `.1`）——含 `task/cam/model/帧数/耗时/finish_reason/content_chars/parse_ok/逐帧 boxes/judge_reason/cloud_error`
+ 原始回复截断（`DASHSCOPE_LOG_RAW_CHARS` 默认 2000）；`_emit` 过滤后 0 框或门禁丢框再补一条
`kind=detect_filter`（`raw_boxes/kept_boxes/gate_dropped/raw_labels`）。排查「未检出」先看这个文件，别再只看
`detect_events.jsonl`（它只在有框时写）。**输出被 `max_tokens` 截断 / JSON 解析失败必须置 `cloud_error`**
（2026-12-25 航段 2→3：模型回了 8+ 辆 Car，3 帧 2048 token 被截成非法 JSON，`_parse_json_object` 静默回 `{}`
→ ok=True + 0 框冒充「未检出」）；多帧每帧 token 预算改为 `+768*(帧数-1)`，且**多帧提示词里每条框的
`reason` 限 20 字以内**（每帧顶层 `judge_reason` 仍不限制字数、告警正文不受影响），避免输出超长再被截断。
基础预算 `DASHSCOPE_MAX_TOKENS` 1024→**1536**（单帧多目标长 reason 1024 也会截断），
`DASHSCOPE_TIMEOUT_SECS` 30→**45**（2048 token ≈ 28s，30s 会贴超时；加大 token 不同步加超时只会变超时失败）。
云端失败现在所有计划都记 `cloud_failed/cloud_error`，`plan_miss` 带 `cloud_error`（不只数量任务），
`_drain_cloud_plans` 遇错也会 `_emit` 带 `cloud_error` 的事件（以前直接 `continue` 吞掉）。见
`business/docs/cloud-ai.md`。

**航段是「相邻航点直连」，两个点各自干净不等于中间能走**（2026-11-24 广汇二期
`TK-1124-17`：RT-011 的 P6→P7 是 55 m 直线，其中 39.8 m 横穿平台标的「未知」区，逐点
校验全过、任务照发，狗开进去后报 `13377`）。同一份栅格现在也逐段采样：
`clearance.rs::leg_crossings` 只检查平台实际下发的相邻航段（返航段由本体自己规划，不查），
**连续占据 ≥0.5 m / 连续未知 ≥5 m 发布直接拒**（`routes.rs::leg_items` + `publish_route`），
短距离穿格只在 `task_events` 留痕。
⚠️ **「不可通行」不能刷 205**：本体按 `map.yaml` 的 `free_thresh: 0.2` 判定，
`205 → p=0.1961` 是 **可通行**（`v>204` 才 free），真正的未知是 **128**（`p=0.498`）；205 只是
ROS `map_saver` 配 `free_thresh: 0.196` 的旧约定。中台橡皮擦已改成只写 254/128（旧 205 归一
成 128，其它值 400），存量包用 `business/tools/map_unknown_value.py` 批量改，详见
`business/docs/waypoint-clearance.md` §8。

**不同园区可以共用同一张地图基线**，绑定的唯一真相是 `parks.map_version_id`；
`map_versions.park_id` 只记「采集 / 主归属园区」，**不独占**（2026-11-24 现场：设备在
业务平台绑的是 `test` 园区，回传的图全被它认领，广汇产业园二期编辑时下拉里一张图都没有，
看着像「没有绑定入口」）。`business/web/src/views/parks/index.vue` 的 `otherParkMapOptions`
把「别的园区在用的设备地图」也列出来（只列带 `deviceCode` 的图，标签「其他园区在用
（可共用同一张，不改归属）」）；服务端 `handlers/parks.rs::resolve_park_map` 对「已归属别
园区」的图只校验使用权（`ensure_map_usable`：管理员 / 上传人本人 / 采集设备在当前账号的
中台分配关系里）——**不搬归属，也不清旧园区基线**。两条附带约束别丢：① `routes.rs::
resolve_route_map` 同样要放行「别园区的图」（否则园区能绑图却编不了路线），不指定版本时
优先用园区当前基线（可能是共用的）；② `GET /parks/{id}/maps` 要带上共用基线。
**别把授权放宽成「看得见就能挂」**：没有 `device_code`、没有上传人的演示地图只给管理员。
回归：`api_smoke::parks_can_share_the_same_map_baseline` /
`api_smoke::route_can_use_a_map_shared_with_another_park` /
`api_smoke::reclaiming_another_park_map_requires_device_access`。

**路线换地图基线：只有「草稿」能换，且必须清空航点与动作**（2026-12-10 起，
`handlers/routes.rs::update_route` + 路线编辑器「编辑路线基础信息」）：航点存的是**冻结那张图**的
米制坐标（`x/y` 按该版本的 resolution / origin 换算，`utils/coords.ts::frameOf`），换图 =
换坐标系，旧航点会整体错位，所以 ① `status != 草稿` → **400**（发布即冻结引用：历史任务 /
录像 / 照片都指着那张图；要换先把状态改回草稿，或新建路线）；② 草稿换图时请求里必须**已经清空**
航点与各航段 / 返航段任务（`has_map_bound_work`，否则 400「请先清空航点再换基线」）；③ 同一个
`mapVersionId` 的自动保存不受影响（编辑器每次 `persist` 都带它）。前端在下拉保存时先
`ElMessageBox.confirm`（写明会清空 N 个航点 / M 个动作、有多少计划引用），确认后
`applyMapBaseline` 换 `newRouteData()`、**清撤销栈**（旧坐标不能 Ctrl+Z 回来）、复位视图并切
「添加航点」；换基线会写一条 `task_events(event_type='route')`。别把清空只做在弹窗层：API 直调
带着旧航点换图就是坐标静默错位。回归：`cargo test --test route_map_baseline`。

**中台「发布」= 已发布，业务平台跟着同步**（2026-11-24 起）。以前 `dog_map` 发布对
「部分标定」的图只记 `publish_time`、状态不变，现场点了发布看到页面还是部分标定，
以为没生效；现在 `backend/src/business/dog/map/service.rs::publish` 把草稿 / 部分标定
一律推进成「已发布」。「部分标定」只保留为**入库时的标定完整度**（机器人回传默认值），
发布即人工确认。业务库 `map_versions.status` 是入库快照，靠
`business/server/src/handlers/maps/mod.rs::sync_map_statuses` 从 `dog_map.map_status`
拉回（启动一次 + `schedule::sweep` 每 30s + `GET /api/maps` 顺手拉但 10s 节流，
节流器在 `Caches::map_status_sync`），园区 `map_status` 一起收敛
（已发布→已标定 / 部分标定→部分标定 / 其余→待标定）。该函数只同步状态，
**不动 `park_id` / `owner_user_id`**（否则会把共用同一张图的园区基线拧坏）。
**业务平台不再写 `已归档`**（2026-11-27 起，只照搬中台）：`new_map_version` 派生新版本时
只把园区基线指向新版本、不再归档同园区旧图，`sync_map_statuses` 也不再有
`AND status <> '已归档'` 那个例外——遗留的「中台已发布 + 业务已归档」脏行
（金澳国际 `ROS-MAP-1794793550232@v1.0`）就是被那个例外钉死的。
回归：`dog_map_edit_tests::publish_partial_map_marks_it_published`、
`api_smoke::map_status_syncs_from_zentai`。

**刚建好的图要先派生 `map_edit/map.pgm`（2026-11-26 起）**：机器人建图完成时
`map_edit/` 里只有 `map.yaml`，栅格要等遥控器第一次编辑才生成。平台第一次做橡皮擦 /
禁止区域时必须**从根目录原图派生**一份 `map_edit/map.pgm`（`package.rs` 的
`EDIT_RASTER_NAME` + `PackageEditNames::has_edit_dir`），否则：禁止区域直接报「这张
地图没有编辑版」存不进去（2026-11-26 现场 15:55 连点五次都是这个 400）；橡皮擦则
写进根目录，既毁掉「恢复原图」的依据，又因包内没有 `edit_info.json` 被遥控器下一次
保存整体冲掉。**根目录 `map.pgm` 任何情况下都不许写**。回归：
`package::tests::forbidden_area_on_fresh_robot_package_derives_the_edit_raster` /
`erase_on_fresh_robot_package_derives_the_edit_raster`。

**中台擦除的笔画要记进 `map_edit/edit_info.json`（2026-11-25 起）**：遥控器保存地图时
是「根目录 `map.pgm` + `edit_info.json` 里的擦除圆」重算栅格——现场实测它的保存结果
= 根图 `255→254` + 它自己 129 条 `{x,y,r}` 圆擦成 `254`，5,729,130 像素里只差 1,103 个
（圆圈边界）。所以平台只改 `map_edit/map.pgm` 的话，遥控器一保存就把平台的编辑整体
冲掉（11:14 / 18:29 / 19:10 / 19:24 四次现场）。现在链路：中台橡皮擦 →
`package.rs::rewrite_map_package` 把**擦成 254** 的笔画转成 `{x,y,r}`（**像素坐标、
左上原点、r 是像素半径**）**追加**进包内 `map_edit/edit_info.json` 的 `erase_areas`
与一条 `edit_ops{type:"erase",circles}`；设备客户端
`mapupload::push_map_to_robot` 先读本体现有文件、`merge_edit_info` 合并（去重、
保留遥控器的 `fences`/`forbidden_areas`/未知字段）再上传。三条边界：**擦成未知 128
不记**（遥控器的橡皮擦只会写 254，表达不了“未知”）；**根目录栅格不建档**（老固件没有
`map_edit/`）；**合并失败绝不影响下发**（解析不了就保留原文件）。前端自 2026-11-26 起
**不再提供「擦成未知」**，橡皮擦只写 254（与遥控器一致，要标禁行用「禁止区域」），
接口保留 128 / 旧 205 兼容。回归：
`package::tests::erase_appends_circles_and_keeps_remote_edit_record` /
`erase_to_unknown_is_not_recorded_as_ops` / `broken_edit_info_is_left_untouched`、
`mapupload::tests::merge_edit_info_appends_circles_and_keeps_remote_fields` /
`merge_edit_info_is_idempotent` / `merge_edit_info_refuses_broken_body_file`。

**「恢复原图」（2026-11-26 起）**：`POST /api/dogMap/{id}/restore` 把 `map_edit/map.pgm`
换回根目录建图原图，并把 `map_edit/edit_info.json` 重置成空记录（四个数组全空）——
遥控器是按「根图 + 擦除圆」重算栅格的，不清空它的编辑历史，下次保存就把作废的擦除画回来。
状态约束同橡皮擦（草稿 / 部分标定；已发布先派生新版本），只改平台侧的包，写回本体仍需
「下发到狗体」。客户端 `mapupload::package_uses_original_raster` 识别「编辑版栅格与根目录
栅格逐字节相同且没有擦除圆」的包，此时**覆盖**本体 `edit_info.json` 而不是合并
（`push_map_to_robot` 里的 `reset_edit_info`）。回归：
`package::tests::restore_original_swaps_raster_and_clears_edit_record` /
`restore_original_rejects_package_without_edit_raster`、
`mapupload::tests::package_is_original_when_edit_equals_root` /
`package_is_not_original_when_edits_remain`。

**「下发地图」只回传本体写回需要的文件（瘦包，2026-12-14 起）**：整张地图包里最大的是
`model_map.bin`（现场实测 25 MB / 整包 28 MB），那是本体自己建图生成的定位模型，
**下发地图一个字节都不写它**——客户端 `mapupload::extract_robot_map_files` 只取
`*.pgm` / `*.yaml` 与 `map_edit/edit_info.json`。所以 `GET /api/map-versions/{id}/package`
（设备 `下发地图` 拉的那个口）**默认回瘦包**（同一张图 24 MB → 8 KB），`?full=1` 才给整包。
以前整包走 4G 要两三分钟：2026-12-14 `.236` / `2026_12_14_14_24_12` 实测下载 24 MB 用
**149 s**，而业务平台只等设备回执 60 s → 中台报「地图已送达设备，但未能确认执行结果：
设备已收到指令，但 60 秒内未回报执行结果」，设备其实 13 s 后就写回成功并 `status=100`；
下载期间客户端主读循环被占住，还顺带把心跳拖过 90 s 被平台判了离线。
三条别改回去：① 瘦包只裁「本体不写的文件」，栅格 / yaml / `edit_info.json` 一个都不能少
（少了客户端写回会报「包里没有 .pgm」）；② 包里没有栅格 / yaml 时**回退整包**，不能因为
瘦身让下发直接失败；③ 等待回执的超时必须覆盖设备自己的预算——业务平台
`PUSH_MAP_RESULT_TIMEOUT`=240 s、中台 `PUSH_MAP_TIMEOUT`=250 s、前端那次请求 260 s
（客户端重新载图单次上限 60 s，开着「载图前重启定位节点」还要再加 ~30 s；默认 100 s 的
axios 超时不够）。回归 `handlers::maps::package::tests::*`。

**禁止区域（2026-11-26 起）**：遥控器界面上那块红色“禁止区域”，逆向出来的结构是
`map_edit/edit_info.json` 的 `forbidden_areas: [{id, center:{x,y}, width, height,
rotation, kind:"area"}]`（**像素坐标**，`width/height` 是像素边长，`rotation` 绕 `center`
按弧度，样本里都是 0），同时有一条 `edit_ops {type:"upsert_forbidden", area}`；栅格上的
表现是把这块矩形刷成 **`0`（占据）**——现场实测：200×200 px 的矩形让 40,000 个像素从
`128` 变成 `0`，导航规划自然绕开。平台侧：`POST /api/dogMap/{id}/forbidden`
（`{areas:[...]}`，**整表替换**：不在列表里的会被撤销，撤销时按建图原图同位置像素还原，
并清掉对应的 `upsert_forbidden` 动作）；`MapImageVO.forbidden_areas` 回读当前列表。
前端在预览弹窗里用「禁止区域」工具拖矩形；**区域一多就认不出哪块是哪块**，所以编辑器按
列表顺序在画布上打序号、右侧列表面板与图上矩形**双向高亮 + 定位**（点图上矩形 → 对应行
高亮并滚到可见，hover / 点列表行 → 矩形加白边高亮并平移到视口中心），行内尺寸 / 面积 /
中心坐标按 `resolution` + `origin` 换成米（`y = origin[1] + (height-1-row)*res`，与
`clearance.rs::cell` 同一套翻转，别只用像素，现场对不上）。另有「删区域」工具：在图上点
哪块删哪块（`activeAreas` 摘掉 → 走 `removedAreaIds` 整表提交），删错了用「撤销」找回、
「清空」整批删。**「禁止区域」工具里点已有矩形 = 选中后可拖动 / 拖把手缩放**（四角 + 四边
中点 8 个白色把手，屏幕 8px 恒定、命中判定也按屏幕像素，栅格缩到 2% 时按栅格像素判点不中）：
框内拖动 = 改 `center`，拖把手 = 改 `width/height`（对面那条边不动，先把鼠标换算到矩形
自身坐标系再算）；都是**改同一条记录**（id 不变，保存时整表提交），每次手势一步「撤销」
（`areaHistory`），几何签名与加载快照一致才算「没改」（`areaDirty`）。⚠️ 后端必须跟着改：
`package.rs::set_forbidden_areas` 以前只按「id 不在新列表里」还原旧像素，同 id 改了几何会
在旧位置留下**看不见的幽灵占据区**（导航绕着它走）；现在按 `same_geometry` 判定，几何变了
先把旧位置按建图原图还原再刷新的。⚠️ **删掉的区域在点「保存」前那块栅格仍是 `0`**（撤销只去掉红色覆盖层，
还原是后端按建图原图逐像素做的），现场看到「删了还是黑的」就是这个中间态；另外还原用的是
根图原值、不看 `edit_info` 的擦除圆，所以和擦成 254 的区域重叠时会把那部分擦除一起撤回。
⚠️ 设备客户端对 `forbidden_areas` 是**整表以中台包为准**（与擦除圆的“只追加”不同）：
平台是这张图禁止区域的管理方。所以**在遥控器上新画的禁止区域，要先「同步地图」再下发**，
否则会被平台的列表覆盖掉。回归：`package::tests::forbidden_area_is_painted_occupied_and_recorded` /
`removing_forbidden_area_restores_pixels_from_original` / `rotated_forbidden_area_rotates_around_center` /
`moving_a_forbidden_area_clears_the_old_pixels`、
`mapupload::tests::merge_edit_info_replaces_forbidden_list`。

**地图预览的旋转是「只转显示」，且支持任意角度（2026-11-26 起）**：`frontend/src/views/dog/map/MapEditorDialog.vue`
里的 `rotation` 只影响 canvas 展示与鼠标坐标换算——栅格、`map.yaml`、原点、分辨率、`map_hash`
**一个字节都不动**，所以下发到狗体 / 遥控器 / 路线坐标系的图和旋转前完全一致，也没有
「转过之后路线偏了」这种事。入口两个：工具栏的 ±90° 按钮（一档一档到 0 / 90 / 180 / 270），
和工具组的「旋转」（按住左键绕着地图中心拖，任意角度，距 90° 整数倍 ±2.5° 内自动吸附）。
拖动时把地图中心钉在手势开始时的屏幕位置（`rotateState.pin` / `applyRotatePin`），
否则外接矩形一变图就跳；在中心 12px 以内起手时空着 `startAngle`，离开死区才开始计角度
（半步就转半圈）。90° 的整数倍下屏幕上轴对齐的禁止区域转回去仍是轴对齐的（`rotation`
保持 0）；非直角时屏幕上拖出的轴对齐框在栅格里是斜矩形，按 `rotation = -视图角度`（弧度）
记录——后端 `point_in_forbidden` 就是绕 `center` 转这个角，遥控器那边照样能读，**不用改后端**。
⚠️ 旋转后画布是栅格的**外接矩形**，四角是空的：鼠标坐标先 `canvasToRasterRaw` 逆变换、
落在空区就不落笔 / 不画框（`inRaster`），别把裁剪后的坐标当边缘，否则会在图边画出一道路。

「返回起点」回的是**起步时本体 `capture_origin_pose` 采的起点位姿**，不是地图原点。载图
定位（`4030 op=1`）的 `initial_pose` **缺省必须发零四元数**（`Pose::unspecified()`）：协议
§2.4.1 里只有四元数全零才表示「读上一份位姿文件做完整重定位」，而 `Pose::default()` 的单位
四元数是一个**合法位姿**（原点 + 0°），会让起点位姿被采成地图原点、返航跑回原点
（回归用例 `load_map_without_pose_sends_zero_quaternion`）。派单时的定位是**自动**的：
`ensure_localized()` 判「这条路线绑的图 + loc 100」，缺一项就自己 4030 重定位、不收敛再
重试一次，不依赖人工点「重新定位」；`state.active_map` 只在定位真的成功后更新，不要按计划里
的 `mapId` 乐观写入（否则守卫会误判「已载好」而跳过自动重定位）。
⚠️ **导航模式的「起步位姿」只认定位就绪时收到的 `1401`**（2026-12-08 17:53 现场：`TK-1208-35`
刚 4030 重定位完就派单，起步位姿被记成 `x=0.00 y=0.00 yaw=-43°`，狗实际停在 P1 附近；
任务跑完「返回起点」直接往地图原点开，最后人工取消）。载图 / 重定位期间（`0/1/120/121/122`）
本体推的 `1401` 是 odom 系 / 上一张图的旧值，所以
`RobotState::apply_pose` **只在 `loc_status == 100` 时记账**，`set_loc_status` 一离开就绪
就把缓存位姿作废；`standstill_pose` 另外拒绝地图原点（`|x|,|y| < 0.05 m`）；
`RouteRunner::departure_pose` 拿不到可信位姿时最多等 `DEPARTURE_POSE_WAIT`(2.5s) 再退回
路线 P1（日志写清是哪一种）。回归
`state::pose_snapshot_tests::a_pose_pushed_during_relocalization_is_not_a_departure_point` /
`the_map_origin_is_never_a_departure_point`、
`zhpro::route::tests::navigation_return_trip_targets_the_departure_pose`。
⚠️ **定位刚回到 `100` 的 1 s 稳定窗内收到的 `1401` 也不算起步位姿**（2026-12-21 `TK-1208-34`：
重定位收敛后 `localization` 第一帧 ACTIVE/100 的 `[base2map]` 仍是地图原点附近
`(-0.215, -0.007)`，下一帧才复位到真位姿 `(47.93, 121.80)`；客户端拿到了中间那帧旧位姿
`(-5.19, 2.61, -134°)` 当起步点，任务结束「返回起点」直接往**建图起点**开，现场人工取消）。
`RobotState::set_loc_status` 从已知非就绪状态回到 100 时起 `POSE_READY_SETTLE`(1 s) 窗口，
窗内 `apply_pose` 丢弃 1401（不改 `position` 展示之外的位姿缓存）；重复的 100 心跳不重置窗口。
回归 `state::pose_snapshot_tests::a_pose_right_after_localization_becomes_ready_is_not_a_departure_point` /
`repeated_ready_heartbeats_do_not_reset_the_pose_settle_window`。
⛔ **`1302 cmd=62`（切导航模式）只在真要载图重定位时发，且必须在 4030 之前**：切模式会重置已收敛的
定位上下文。2026-12 现场「下发后 5s 内定位准确一次 → 1~2s 后位姿飘走 → 再过半分钟才重新收敛、
狗才动」就是 `run_patrol` 在守卫之后又补了一发 cmd=62 造成的（那半分钟全是白花的全量重定位）。
现在派单链路（`handlers/task.rs`）只补 `1204`（`ensure_control`，幂等），**切模式挪进
`body/locate.rs::ensure_localized`、只在确定要走 `4030` 时才发**——以前把 cmd=62 贴在守卫前面
无条件发，等于先把刚收敛的定位重置再判「要不要重定位」，于是「本任务地图 + 100」的短路永远
命中不了，每轮重新下发都全量重定位一次（设备页 / 任务监控一直挂着「重定位中」，2026-12 现场
反馈）；`13897` 能力忙的**第 1 次重试也只补**
`1204`、不切模式（2026-12-01 `TK-1201-24` 现场：4030 刚收敛到 100、5000 回 13897，重试前
补的那发 cmd=62 又把定位重置成 0，白多花 19s，狗过半分钟才动），连续 2 次以上才怀疑本体停在
通用模式、那时才切；`重新定位` / `下发地图` 两条链路同样是「先切模式再 4030」。回归
`client body::locate::locate_guard_tests::ready_localization_on_the_same_map_needs_neither_mode_switch_nor_map_load` /
`relocalizing_switches_navigation_mode_before_loading_the_map` /
`client zhpro::route::tests::navigation_mode_is_switched_before_locating_not_after` /
`capability_busy_retry_does_not_reset_localization`
（假本体记录 `1302:62 / 4030 / 4024 / 5000:4` 的顺序来断言）。

⚠️ **唯一的例外：本体刚被人工遥控过就必须切（哪怕「同图 + 100」）**（2026-12-03 18:04
`TK-1202-26` 现场）：人用遥控器 / APP / 平台摇杆开过之后本体停在 `remote`（遥控 / 通用）模式，
这个模式下它**照样报 `loc=100`**，但 nav2 的 `cmd_vel` 被运控丢掉——5009 一路
`running / navigation.navigating / loc=100`、平台显示「前往航点」，底盘一厘米不动，白等 60s 才被
起步看门狗发现，之后取消拿不到 5003 回执、留下僵尸任务把后续每次下发都堵成「本体正在执行上一轮
任务」。所以「定位收敛」只是能跑导航的**必要**条件：
- 留痕：`RobotState::manual_drive_at`——**只在空闲时**（5009 `body_idle`，本体上没有任务）动了
  （1315 里程涨 / `speed`）才落，而且**不过期**（人开完放着不动，模式仍停在遥控；`moved_at` 的
  120s 宽限窗口不够用，17:59 开的狗 18:04 才派单）。跑任务时的移动不算（否则每轮任务结束重下发
  都要白花一次重定位）。
- 消费（2026-12-04 起**降级成「只切模式」**）：`body/locate.rs::ensure_localized` 里那条
  「同图 + `loc_status_ready` → 直接放行」的快路径仍然**必须让位**（先发 `1302 cmd=62`），
  但**不再跟着发 `4030` 重载地图**：载一次就在 `robot_localization` 里常驻 6.5~8.8 GB，
  2026-12-04 现场那张 5.9 GB 的图被「人工留痕 → 强制重定位」载了三遍（17:27 / 17:38 /
  17:44），第三次直接把 16 GB 的 `.234` 打进 OOM（`robot_localization` 被杀 →
  `robot-launch` 整栈重启 → 本体链路断、任务报「定位未就绪」，连带一条 `13504 内部节点异常`）。
  切完模式用 `mapping::loc_status_after_mode_switch`（`LOCATE_MODE_SETTLE`=5s 窗口）看一小段
  `5009`：
  - 还是 `100` → `clear_manual_drive` 销账，**不载图**；
  - 变成 `120/121`（本体自己开始载图/重定位，2026-12-22 现场固件 `Hermes_M_v0.3.2` 实测
    `1302 cmd=62` 后 3.85s 才从 `100` 变 `121`，3s 窗口会漏）→ 保留实际状态交给
    `body_loading` 门禁，**不再补发 `4030`**（多载一份 6.5~8.8 GB），本次派单放弃、等它出结论；
  - 变成其他未就绪状态 / 窗口内一帧都没等到 / 切模式本身失败
    → 按定位未就绪走下面的全量载图重定位（否则退回 2026-12-03 的
    「受理了任务却不动底盘」）。
  回归：`locate_guard_tests::a_late_mode_switch_reset_is_still_caught` /
  `a_mode_switch_reset_to_loading_is_not_given_another_4030`。
  ⚠️ 别把「降级」写成「不切模式」：遥控模式下 `loc` 照样 100，但 nav2 的 `cmd_vel` 被运控丢弃，
  少那一发 `1302 cmd=62` 就是白等 60s 看门狗（`TK-1202-26`）。
- ⛔ **别用 `ctrl_source=1` / `robot_mode=remote` 判「被遥控过」**：待命时也是这两个值
  （`deploy/robodog-body.md` §4.7），分不出「人正在开」和「App 只是挂着」；`route.rs` 里那句
  「ctrl_source=1（APP / 平板占着控制权）」的文案就是这么把现场判断带偏的。
- 已知边界：「接管了但一次都没动就下发」不会留痕（那种情形狗没动过，位姿也是对的，
  仍走快路径）；平台「远程接管」释放时会自己 `1302 cmd=62` 切回来。
回归 `client body::locate::locate_guard_tests::a_body_driven_by_hand_only_switches_the_navigation_mode` /
`a_mode_switch_that_resets_localization_still_reloads_the_map`（假本体 `MockOptions::mode_switch_resets_loc`）、
`client task::state::moved_tests::idle_movement_is_latched_as_a_manual_drive` /
`movement_while_a_task_runs_is_not_a_manual_drive`。

**派单链路不许「为了等下一帧 5009」空转**（2026-12 起）：5009 是 500ms 周期快照，客户端的
派单流程里每一处「订阅等一帧」都要 0~500ms（线上现场叠加起来就是「点了开始执行、狗 1~2s
后才动」）。现在三处改成**先用缓存快照、快照过期（`RobotState::status_fresh`，3s 窗口）
才回去等帧**：定位守卫判「这张图 + 100」（`body/locate.rs::ensure_localized`）、
5000 前判「本体空闲」（`RouteRunner::body_idle_recent`）、取消上一轮后等能力释放
（`wait_body_idle` 换成「等到 idle，最多 2s」而不是硬睡 2s）。
另两处固定开销也收掉了：`1204` 的控制权轮询先查标志再睡（不再白等 150ms）、
业务平台把「终点净空提醒」（`warn_parking_clearance`，第一次要读整张 PGM + 算 EDT）
从下发关键路径挪进 `tokio::spawn`（它只写一行 `task_events`，不拦下发）。
配套加了三行 `info` 级的耗时日志（`机器人地图就绪 … 4013 耗时`、`定位已就绪 … 收到任务后
Nms`、`任务下发耗时：收到 task_dispatch → 本体受理 5000 共 Nms`、`任务起步耗时：… → 本体
开始执行共 Nms`），现场 `journalctl | grep 耗时` 就能把整段排出来。
回归：`locate_guard_tests::fresh_snapshot_is_used_without_waiting_for_the_next_frame` /
`stale_snapshot_falls_back_to_a_fresh_frame`、
`route::tests::cached_idle_snapshot_skips_waiting_for_the_next_frame` /
`only_a_fresh_idle_snapshot_short_circuits`。

**客户端重启后的第一条任务不再白做一次全量重定位（载图留痕，2026-12 起）**：5009 里**没有**
地图字段，「本体载的是不是这条路线绑的图」只在内存（`RobotState::active_map`）——客户端一重启
（升级 / systemd 拉起）就没了，守卫只能判「不知道」→ 无条件 `4030` 重定位 10~30s（走廊 90s+），
而狗很可能一动都没动过。现在「真的载进一张图」（`4030` 收敛 / 下发地图 / 手动载图）都会经
`RobotState::set_active_map` 把 `(本体 boot_id, 地图)` 落一个小 JSON
（`client/src/task/body_map_state.rs`），重启后**三个条件同时成立**才恢复 `active_map`
（`seed_active_map`）：`boot_id` 与落盘时一致（算法节点没重启）+ `loc_state.status==100` +
这张图还在本体 4013 列表里（`body_maps` 为 `None` = 不知道，不约束）。
⚠️ 比 4013 列表要拿**本体目录名**（留痕的 `target`，如 `2026_11_27_09_54_17`），不能拿 `map`
（那是业务 ID `ROS-MAP-…@v1.1`，跟目录名永远对不上）——2026-12-02 就是拿错字段，留痕永远认不回来，
**客户端每重启一次就多一份 5.9 GB 全量载图**（当天重启 9 次，直接推到 OOM）。只有 `target` 空的
老记录才退回用 `map`。回归 `active_map_record_tests::seeds_with_a_business_id_record_against_the_body_directory_list` /
`older_records_without_a_target_fall_back_to_the_map_field`。
⛔ 判据别放宽：`boot_id` 变了（本体重启 / `robot-launch restart dog_task`）就老老实实重定位；
认错了的后果只是「没在派单前提前拦下来」（巡检 `5000 kind=4` 起步时本体自己还会
`load_localization_map`，5009 上看得到 `patrol.localizing`）。落盘位置 `ROBODOG_STATE_FILE` >
`/var/lib/robodog/state.json` > 系统临时目录，写不了只记日志（退化成重启后重定位一次）。
日志：`载图留痕命中：沿用上次载入的地图 …（boot_id 未变、定位已 100）`。
回归：`state::active_map_record_tests::*`（含 `does_not_seed_after_a_body_restart` /
`does_not_seed_before_localization_converges` / `does_not_seed_when_the_map_is_gone_from_the_body`）、
`body_map_state::tests::*`、`pump::snapshot_record_tests::*`（`record_snapshot` 是快照记账的唯一入口：
快照时刻 / 空闲 / 载图留痕恢复都在那里）。

**定位看门狗：启动自检 + 空闲自愈（2026-12 起，`client/src/body/locate_watch.rs`）**：定位是
巡检的前置条件，但「本体此刻载的是哪张图」只在内存里（5009 无地图字段），所以「客户端刚起来 /
本体重启过 / 空闲时 SLAM 漂了」这些情况下，**第一个点「开始执行」的人**要吃一次 10~30s 全量重定位。
看门狗把它挪到没人等的时刻：启动 8s 后做一次**启动自检**（定位正常但 `active_map` 确认不了 +
有目标图 → 按目标图主动 `4030` 一次），之后每 15s 巡检，定位**持续**不健康（10s；`120/121` 是
本体自己在载图/重定位，一直等它出结论）就按目标图重新载图定位，失败 `20s→40s→80s…`（封顶 600s）退避。
⚠️ **只给「可以自愈」的状态自愈**：`0 Idle` / `1 Standby`（图没载）与 `122`（图在、定位丢了）才重载；
**`210 Relocalization failed` / `203 定位异常` 一律不自动重载**（`LOCALIZE_FAILED`）——那意思是
「图载进去了、但 SLAM 在这张图上认不出自己在哪」，同一张图再载一遍只会复现 `120 → 121 → 210`，
每次白吃一份 6.5~8.8 GB（2026-12-04 18:04–18:16 现场就这么每 2~3 分钟重载一次，`.234` 那张图
载一次常驻 6.9 GB，把算法机推到 OOM 边上）。这种只能人工：把狗摆回地图范围，或用遥控器摆好位姿后点
「重新定位」（平台指令那条路走 `ensure_localized`，不受这条限制）；客户端只打**一次** warn（`reported_locate_failed`）。
⚠️ **同图连续失败后的重试要先重启定位节点**：`restart_locate_node(.., force=true)` 跳过「同图不重启」
那条优惠（`failures > 0` 就传 `true`）。失败的载图（`120 → 121 → 210`）那份 6.5~8.8 GB 会一直挂在
`robot_localization` 里，不重启就一份叠一份。
「目标图」= `RobotState::locate_target`（**存本体目录名**；来源：平台 `register_ack` 的 `mapId`/`mapDir`
（服务端按 `devices.active_map_id` → 园区基线解析，**新装的机器也能启动即定位**）→ 派单时的计划地图
（失败也写）→ 载图成功后的实际目录；随留痕落盘；**没有目标图就不动手**）。
⚠️ 看门狗发 `4030` 前必须先 `1302 cmd=62` 切导航模式 + `1204` 取 RoamerX 控制权（与派单守卫同序），
少一条会被网关**静默丢弃**（2026-12-02 首次上线就是这么「4030 无回执、loc 一直 0」的）。
四条硬约束：① **任务 / 建图 / 派单期间一律旁观**（那段本体会自己 `patrol.localizing`，再发 4030
会重置它）；② **`120/121` 不算异常**；③ **人在控制 / 人正在开就不动手**（4030 会重置位姿，
发之前那套 `1204` + `1302 cmd=62` 还会让人当场失去控制权、狗当场停住）；④ **与派单守卫共用
`RobotState::locate_lock`**（两边同时发 4030 会互相推翻）。

⛔ **③ 只看 `ctrl_source=3` 是不够的**（2026-12 现场「没有任务、遥控着走着走着就停了、
要重新过去控制权」）：`ctrl_source=1`（APP / 平板）**待命时也是 1**（`deploy/robodog-body.md`
§4.7 在线待命就报 1），分不出「人正在开」和「App 只是挂着」，于是人开车时（那时定位最容易掉到
`122`）看门狗照样发 `1204`→抢走 RoamerX 控制权、`1302 cmd=62`→切导航模式、`4030`→重置位姿。
现在两条一起判：`ctrl_source=3` 一律不动；**本体动过（1315 `mile_data` 单帧涨 ≥ 5cm，
或 `speed{x,y}` ≥ 0.05 m/s / `yaw` ≥ 0.15 rad/s）之后 `MOVED_GRACE`=120s 内一律不动**
（`RobotState::moved_at` / `moved_for()`，第一帧只当基准）。⚠️ **只看里程不够**：现场 2026-12-03
`.246` 实测 `mile_data` **恒为 0**，必须靠 `speed` 才判得出「人在开」。
再加一道：**真正发 `1204` 之前重判一次**（`locate_watch::takeover_guard`）——`decide()` 看到的是
最多 3s 前的快照，动手前还要等锁、甚至重启定位节点（`restart_locate_before_load` 开着时 ~26s），
这段时间里人完全可能把遥控器拿起来；现场变了就 `GaveWay`（不进退避、不写 `active_map`、
不登记载图在飞）。

⛔ **一个进程只允许一个看门狗**（`body::link` 的 `impl Drop for BodyLink` + `attach()` 开头的
`abort_background()`）。`JoinHandle` 被 drop **不会**取消任务，而 `main` 在**业务连接断开**后是
重新 `run_client`（旧的 `body` 直接被丢）——漏了 abort 就是每次平台重连多一个僵尸看门狗。
现场 2026-12-03 `.246`（PID 36266）：3 次 `业务连接断开` → 一个进程里**同时活着 4 个看门狗**
（`journalctl | grep 本轮不动作` 的 15s 节拍分成 4 条互不重合的时间线），各自维护自己的
`bad_since` / 退避，于是「谁到点谁发 `1204` + `1302 cmd=62` + `4030`」—— 正是现场报的
「没有任务、遥控着走着走着就停了、要重新去拿控制权」。回归：
`body::link::body_reconnect_tests::dropping_the_link_aborts_its_background_tasks`、
`watch_tests::a_body_that_just_moved_is_never_relocalized` /
`a_body_that_failed_to_relocalize_is_not_reloaded_over_and_over` /
`a_body_that_is_loading_is_never_nudged` /
`startup_pass_does_not_interrupt_someone_driving` /
`a_human_who_picks_up_the_remote_before_the_4030_is_left_alone` /
`the_last_check_before_taking_control_catches_a_human`、
`state::moved_tests::*`（含「里程恒 0 靠 speed 判」）。

**⑤ 同一时刻只允许一次载图在飞（不按图分）**（2026-12-02 起，`RobotState::locate_flight` +
`begin/finish_locate_flight`；2026-12-04 收紧）。锁只挡「同时发」，挡不住「一前一后各发一条」：现场那张
**5.9 GB / 409 万点**的图被看门狗 8 次 + 派单守卫 5 次（`.234` 上 19 次 `load map successfully`）
来回载，`robot_localization` 吃到 8.8 GB + 4.3 GB swap 后被 OOM 杀掉，**OOM 风暴里 GPS 驱动 /
RealSense 的 USB 链路一起掉**——平台看到的是「`12672 传感器无数据` + 没有相机画面」，看着像相机
坏了，其实是内存。所以三个来源（看门狗 / 派单守卫 / 平台「重新定位·下发地图」）发 `4030` 前都**先登记**
（排在「重启定位节点」之前：那 31s 窗口不占位别人就会各自再发一条），**登记全局唯一**——换一张图
同样要再吃一份内存（换图还不释放旧图），所以「在飞」的次数是 1 而不是「每张图各 1」。
`finish_locate_flight(id)` 按**编号**只清自己那次：join 别人的载图等超时了也不许把它的登记抹掉
（抹掉后下一个触发方立刻又发一条 = 又来一份地图）。⚠️ 取锁后判登记不要写
`if let Some(x) = state.lock().await.f()`——`MutexGuard` 的临时值会活到整个 `if let` 结束（含 body），
后面的 `await` 直接自锁死。

**⑤a 看到「正在载图」就放弃，不再排队重发**（2026-12-04 `.246` 现场，31 分钟 5 次 OOM）：
`robot-launch` 重启定位节点后节点自己会按 `prior_pose` 再载一遍图，这时的 `120/121` **我们根本没
发过 `4030`**，以前的「不是我们发起的就照常重发」正好把它顶成两份地图。现在的口径：
- **本体在载（`120/121`）一律不发**：`mapping::loc_status_loading`；看门狗永不动手（删掉了原来
  `LOCATING_GRACE`=90s 后抢发的那条路），派单守卫直接报「本体正在载图…本次不再重复载图」；
- **平台指令直接放弃**（`body::locate::refuse_new_locate`）：「重新定位」「下发地图」在登记在飞 /
  本体 `120/121` 时不排队、不发 `4030`，回执里写清是谁在载、还剩几秒作废；
- 派单守卫 join 的那次若**不是自己发起的**、收敛后又确认不了 `active_map` 是不是本计划的图，
  也不许拿它冒充「地图已载入」，直接报错让平台重试。
回归：`platform_commands_give_up_while_a_load_is_in_flight` /
`a_body_that_is_already_loading_the_map_is_not_given_another_4030` /
`watch_tests::a_body_that_is_loading_is_never_nudged` / `state::locate_flight_tests::*`
（含 `a_load_of_another_map_also_blocks`、`finishing_clears_only_my_own_flight`）。

**⑤b `4030` 发出去之后的第一帧 `100` 不能当「收敛」**（2026-12-04 `TK-1203-29` 现场）：本体受理
`4031` 之后还会再推 1~2 帧**上一轮的** `100`（11:37:09.200 发 `4030`、11:37:09.246 回 `4031`、
11:37:09.600 还是 `100`，11:37:11 才变 `0→120`）。派单守卫以前认了那帧就往下走：`5000` 撞
`13897 capability busy`，紧接着真正的载图把定位上下文重置（`loc→0`），只能等看门狗再发一次
`4030`（那次多花 19s）。而**每多一条 `4030` 就是一份完整地图进内存**：`.234` 当时
`robot_localization` 的 `anon-rss 5.76 GB + swapents ≈ 6 GB`（≈两份），11:38:19 被 OOM 杀 ——
杀掉之后 `loc` 掉到 `0/120/121`、`robot-launch` 重启再载一次图，现场看到的就是「任务跑完定位就
飘了、下一次启动又要重新定位」。现在 `mapping::LocateSettle`（`LOCATE_SETTLE_GRACE`=5s）是唯一
判据：**先看到过非 `100`（载图过程）之后的 `100` 才算数**，一直 `100`（本体认为同图重载不用重算）
则连续保持满宽限才放行；派单守卫（`wait_localized_after_load`，`relocalize` 内部）与定位看门狗
共用同一套（看门狗原来那 300ms 沉降窗口比现场那帧还短）。回归
`mapping::tests::a_stale_ready_frame_right_after_the_load_is_not_convergence` /
`a_status_that_never_left_ready_settles_after_the_grace`；假本体（`mock_body`）现在也按真机节奏
`120 → 121 → 100`。
⚠️ **任务结束后的「被人工遥控过」留痕会让下一次派单多一发 `1302 cmd=62`**（2026-12-03 加，
2026-12-04 降级）：现场 `ctrl_source` 3→1、`1205 client_id=1`（APP）都在任务终态后 16~33s
出现，而 `manual_drive_at` 只要本体空闲时动过（`speed ≥ 0.05 m/s` / `yaw ≥ 0.15 rad/s` / 里程
≥ 5cm 一帧即算，**不过期**）就一定会切一次导航模式；**定位已就绪 + 同图时不再跟着重载地图**
（见上一节）。同一天 10:27(93s) / 10:34(199s) / 10:47(1s) / 10:59(5s) / 11:21(3s) / 11:26(100s) /
11:30(240s) / 11:37(86s) 全是这条路径——那会儿每一条都是一次 7.4 GB 的载图。
⚠️ **先收集证据，别急着收紧判据**（2026-12-04）：判据一帧就命中、且不过期，单帧噪声也会
留痕；但直接放宽会把 2026-12-03 的坑（人开完狗、下一次任务底盘不动）又放开。所以每次留痕都
采一份样本（`task/move_probe.rs`）：journal INFO 一行 + `<ROBODOG_STATE_FILE 目录>/move-probe.jsonl`
（>256 KB 转 `.jsonl.1`），字段 `frames`（连续第几帧在动，1315 是 1 Hz，真开狗 ≥2~3 帧）/`trigger`
（`speed` 还是 `mile`）/`speed`/`mile`+`mileDelta`/`idleS`（空闲多久才动）/`motion`/`ctrl`/`mode`/`loc`/`map`。
只有 1 帧时客户端额外打一条 WARN（“可能是 1315 `speed` 噪声”），派单守卫那条
「本体 Ns 前被人工遥控过」也会把样本摘要带上。收够几天再定：如果大多是 `frames=1` 且
`speed` 刚好过 0.05，就该改成「连续 ≥2 帧才算」或「任务终态后 N 秒内不算」。

**⑥ 载图前先重启定位节点**（2026-12-02 起，`[body] restart_locate_before_load`，**默认关**）：
一张图载进 `robot_localization` 就常驻 **6.5~8.8 GB**（实测 `.234`：`2026_11_23_10_49_02`
6.5 GB / `2026_11_27_09_54_17` 8.8 GB，2 分钟不载图 RSS 一动不动 —— 所以不是「运行期泄漏」，
就是**载一次吃一份**），而算法机只有 16 GB：不重启就载第二张 = 把 13 GB 塞进去，内核
OOM killer 只能挑最大的杀（一直是 `robot_localization`），OOM 风暴里 GPS 驱动 / RealSense 的
USB 链路一起掉（平台看到「`12672` 传感器无数据」+ 没有相机画面）。
开着时**只在换图时**先 `robot-launch restart localization`（**算法机 `.234`**，
`[body] locate_ssh_*` / `locate_restart_cmd`，与 `.1` 的 `dog_task` 那组分开配），等 `5009`
报 `0 Idle` / `1 Standby`（`mapping::wait_locate_ready`）再载，并把 `active_map` 作废
（`RobotState::forget_loaded_map`：本体此刻手上没有任何地图）。代价是**这一路**载图多 ~26 s
（节点起来要加载 TensorRT 引擎 + 模型）。
⚠️ **同图重载不重启**（`locate::skip_locate_restart`）：`active_map` 就是这张图 → 跳过
（实测同图重载是**替换**，RSS 不涨）；`5009` 报 `0/1`（刚重启完、手上没图）→ 也跳过。
只有「载的是别的图 / 不知道载的哪张且 `loc=100`」才重启——换图**不释放**旧图（11_27 → 11_23
那次 9.86 GB 不降）才是要清的那个场景。回归
`locate_guard_tests::only_a_map_change_restarts_the_locate_node`。⚠️ 本体**自己**载图（巡检 `5000 kind=4` 起步的
`load_localization_map`、遥控器手动载图）不走客户端，这条覆盖不到，那部分仍要靠周期重启
或厂商修。

**一条派单最多载一次图**（`locate::locate_retry_plan`，2026-12-02 现场选 A）：
`LOCATE_ATTEMPTS` 是 2，但第二次只在「上一次 `4030` 根本没生效」时才重发——
`loc=0/1`（没开始载）/ 没可信快照 → 重发；**`120/121`（本体正在载）→ 只继续等**；
**`122`（图载着、只是定位丢了）→ 不再载**，直接报「定位丢失，客户端不再重复载图，
请摆回地图范围内重新定位 / 由平台定位重试重派」（再载一遍解决不了「狗不在图上」，
却要白吃一整份 6.5~8.8 GB）。回归
`locate_guard_tests::a_failed_load_is_only_retried_when_it_never_took_effect`。
看门狗那条空闲自愈**没有**这个限制（它的职责就是反复试，靠 20s→600s 退避限流）。回归：`body_restart::tests::locate_restart_is_off_by_default` /
`locate_restart_targets_the_algorithm_machine`、
`mapping::tests::only_idle_and_standby_count_as_a_restarted_node`、
`state::locate_flight_tests` + `a_record_without_a_confirmed_map_is_not_seeded`。
于是派单守卫的常见路径变成「问一眼状态 → 一致 → 直接放行」；只有「计划地图 ≠ 本体载的图」才
重新载图（那是防跑错图，不是浪费时间）。关掉：`ROBODOG_LOCATE_WATCH=0`。
回归：`body::locate_watch::watch_tests::*`（每条护栏一条用例，`decide()` 是纯函数）、
`state::active_map_record_tests::locate_target_is_persisted_without_touching_the_confirmed_map` /
`body_has_map_accepts_both_naming_forms`、`state::locate_flight_tests::*`（同图第二次直接拒 /
不同图不互相挡 / 超时作废 / 收尾只清自己那张）、
`watch_tests::a_load_already_in_flight_is_never_started_again` /
`joins_an_in_flight_load_instead_of_sending_another_4030`、
`locate::locate_guard_tests::joins_an_in_flight_load_instead_of_reloading_the_map`。

**`task_dispatch` 是后台任务（2026-12 起）**：以前内联在业务 WS 主读循环里 `await`，真要走
重定位时那 10~60s 里心跳 / 摇杆 / 平台取消暂停全排在队列里。现在抛到后台，用
`handlers::dispatch_gate`（全局 `tokio::sync::Mutex`）保证**两条下发不交叉**（快速点两次
「开始执行」各发一条 5000 → 13897 互踩 + 互相顶替）。代价是「下单」那一段 `local_runner`
还是上一轮的甚至没有，`Control::Cancel` 会落到别人头上 —— 所以 `control::apply` 会记
`RobotState::cancel_while_dispatching`，下发在**两个检查点**（进入慢段前、定位守卫跑完）
自己收口（`handlers/task.rs::abort_cancelled_dispatch`：不建 runner、不发 5000，报
「任务已取消（下发途中收到，尚未下发给本体）」）。⛔ 别把 `dispatch` 改回内联：那等于把
取消响应 / 摇杆 / 心跳绑在重定位上。回归：`state::dispatch_cancel_tests::*`（取消只记本任务 /
runner 进槽位后不再记 / 新一轮下发清掉上轮取消）。

⚠️ **下发那一段必须照常报进度，不能让 5s 进度定时器把 `active` 当孤儿清掉**（2026-12-02
`TK-1202-28` 现场：16:25:50 下发 → 16:25:54 定时器打了「本地没有执行上下文」并把 `active`
清掉 → 5009 pump 不再绑定这条任务、进度一条都不发 / AI / 灯光 / 录像 / 播报全静默 →
16:28:04 平台 120s 看门狗判「超过 120s 未收到进度上报」+ 推群 → 16:29:17 任务其实跑完了）。
`RobotState` 因此多一个 `dispatching_since`，`begin_dispatch` 记时刻、`finish_dispatch` 清；
`net::session` 的进度定时器用 `no_context_action(nav_task_id, dispatching_for)` 分三种情况：
本体任务在跑（`BodyDriven`，不重复报）/ **后台下发中**（`Dispatching`，报一条
「任务下发中：地图 / 定位准备（已 Ns）」，内容每 5s 变所以不会被去重吃掉）/ 真没有上下文
（`Orphan`，清占位）。`DISPATCH_REPORT_MAX`（1800s）兜住「`finish_dispatch` 漏调」的脏标记。
回归：`net::session::no_context_tests::dispatching_task_is_not_an_orphan`、
`state::dispatch_cancel_tests::dispatching_window_is_visible_only_for_the_same_task`。

**航点灯光（补光灯 / LED）= 计划自动开灯（优先）或航点 / 航段动作 + 计划夜间开关**：
计划表单里有「自动开灯（补光灯 / LED）+ 仅夜间 + 夜间时段」（`tasks.light_fill` /
`light_led` / `light_night_only` / `light_night_start` / `light_night_end`，
迁移 032 / 030 / 033）：**任勾一盏就以计划为准**——路线航点动作里的
`lightFill` / `lightLed`（到点开、离开关）与航段动作里的同名两个字段（**起步开、
走完这一段才关**）全部不生效，灯从任务开始一直亮到终态 / 取消；两盏都不勾才走
航点 / 航段动作的老行为。路线编辑器里这两个勾**只出现在动作类型「补光」上**
（以前它们跟着所有类型显示，现场分不清灯是谁开的）；客户端仍只看字段不看类型名，
老路线里其它类型动作上已配的灯照样生效，编辑时会显示出来以便取消。
**航段灯到点只记账、起步（离开起点航点）才开**，行进途中由
`PointLights::keep_alive` 按间隔重发续命，到下一个航点由那边的到点判定接手
（「走完这一段」在那边收灯，配了灯就覆掉）；
**到点那一刻不能开**：这个航点还要跑 AI 识别 / 可见光拍照 / 停留，亮着的补光灯会把
识别画面与存证图一起污染（2026-11-25 `gh-test` 现场问题：P1 没配灯、航线 1-2 配了
补光灯，P1 的航点任务没跑完灯就亮了；回归
`client pump::tests::leg_lights_start_when_the_dog_leaves_the_waypoint`）；
同一处两处都配时**航点优先**，去重键带 `LightScope`（否则「航点 3」和「从 P3 出发的
航段」会互相顶掉）。客户端与 Agent 同机，开灯调板端 `POST /api/lights`，
关灯调 `/api/lights/off`（航点模式离开航点就关，航段模式到下一个点关，计划模式只在
终态 / 取消关）。
**夜间判定只在板端**（`control.is_night`，`LIGHT_NIGHT_START` / `LIGHT_NIGHT_END`
默认 18:00-06:00 本地时间、允许跨零点、起止相同 = 关闭）：客户端只把 `nightOnly`
转下去，白天到达板端直接 `skipped=daytime` 什么都不做（不写 GPIO、不拉进程、
不记「已开灯」——否则离开航点会顺手关掉操作员手动开的灯）。**夜间时段也能按计划自定义**（`HH:MM`，可跨零点，留空 = 板端默认）：平台只存值，客户端随
`POST /api/lights` 的 `nightStart`/`nightEnd` 交给板端，判定仍在板端。**别把判夜搬到平台/客户端**：
两地时区或时钟不一致时，白天开灯现场无法解释。**LED 灯带走 systemd**：
`systemctl start/stop alarmlight`（`LED_SERVICE`，板端
`/etc/systemd/system/alarmlight.service` → `/opt/xjpt/led/alarmlight`，红蓝 100ms 爆闪；
仓库副本 `deploy/backpack-alarmlight.service`，**不要 enable**）。别再改回「Agent 自己
Popen 厂商二进制 + 杀进程」：厂商程序只在 **SIGINT** 里写「全 0 + reset」熄灯，发
SIGTERM 是默认终止 —— 进程没了、**灯珠停在最后一帧一直亮着**（unit 里 `KillSignal=SIGINT`
才是真正的关灯），而且 Agent 重启不会带走 Popen 出来的孤儿进程。没有 unit 的板子
（开发机 / 模拟器）自动退回直接跑 `LED_TEST_BIN`，关灯也先 SIGINT。
状态取 `systemctl is-active`（`led_control`/`led_service`/`led_service_state`），
不做乐观写入；`systemctl start/stop` 幂等，客户端 300s 一次的重发不会出问题。
计划灯有看门狗 `LIGHT_MAX_ON_SECS`（默认 900s），手动开的灯不看门狗。
收尾必须用 `PointLights::finish_task`（标「已收尾」，迟到的到点开灯不许再把灯点亮），
同名任务重发时 `start_task` 清痕迹；巡检的本体任务号靠 `state::bind_nav_task` 绑定，
5009 才会跟这条任务（没有 `nav_task_id` 时航点 AI / 灯光整条静默）。
改这块先读 `business/docs/plan-lights.md`；回归
`backend/tools/lights_selftest.py`、`client lights::tests`、`client pump::tests`、
`api_smoke::task_light_night_only_reaches_dispatch_payload`、
`api_smoke::plan_lights_reach_dispatch_payload_and_default_to_waypoint_actions`。

企业微信告警推送：群机器人 webhook **在平台里配**（系统设置 → 企业微信群机器人，
存 `settings.wecom_webhook`，`value_type='secret'`，保存即生效、接口只回掩码、
不进 `server.toml`）；环境变量 `ROBODOG_WECOM_WEBHOOK` 保留为部署级兜底，平台为空
时才用。另可选 `ROBODOG_PUBLIC_URL` 拼消息里的「查看详情」链接。用法见 `business/README.md`「企业微信告警推送」，**设计与扩展点见
`business/docs/wecom-alert-push.md`（改这块之前必读）**：架构、代码地图、三层开关、
去重/限流参数、触发点清单、新增告警源的做法、踩坑记录。

责任排班可关联多个巡检计划（`shift_tasks` 关系表，迁移 057；`shifts.task_id / task_name`
只保留第一个关联计划兼容旧调用）：新建 / 编辑传 `taskIds: [..]`（显式空数组 = 清空，
缺省不改），列表 / 详情返回 `tasks: [{taskId, taskName}]`；单条拖拽与整段复制都带上全部计划。
告警派单的「同一计划 +40」命中任意一条关联计划都算（旧列 `task_id` 仍兼容），
回归：`business/server/tests/shift_multi_tasks.rs`。

责任人库（`staff`）可绑定平台账号（`staff.user_id`，迁移 025，一个账号最多一个责任人）：
绑定后「只看我负责的」（`GET /api/workorders?mine=true`）按它过滤，且系统派单的处置权限
收敛到该责任人 + 管理员；**没绑账号的责任人，其系统单仍是公共待办**（否则派了单没人能动）。
账号没绑责任人时保持老口径（自己建的 + 全部系统派单）。改动这块注意
`handlers/workorders.rs` 的 `append_visible_filter` / `ensure_visible` 与
`staff.user_id` 的唯一索引，回归用例：`tests/workorder_scope.rs`。

工单列表**服务端分页**（`GET /api/workorders?page=1&pageSize=20`，上限
`MAX_PAGE_SIZE`=200，回 `Paged{items,total,page,pageSize}`），与告警列表同一套口径：
工单随告警自动派单只增不减，前端全量拉取会让看板四列 + 列表一起变慢。三条约定别改坏：
① 列表视图翻页 / 换 `pageSize` / 切状态 tab 全部落到服务端（`web/src/views/workorders/index.vue`
的 `load()`，带请求序号防止后发先至盖掉新数据）；② **看板每列只放最近一页**
（`BOARD_COLUMN_LIMIT`=50），列头数字 / 顶部统计一律取 `/workorders/stats`
（`total` + `counts`，不受截断影响），超出部分在列尾给「共 N 条 · 列表查看全部」；
③ 「导出」是把当前筛选下的**全部**工单分页拉完再打 CSV（上限
`EXPORT_MAX_PAGES`×200），不是只导当前这一页；`?focus=<id>` 深链接（企业微信 / 告警中心）
改成按 id 取详情，因为目标单可能不在当前页 / 当前列里。
④ 按计划筛选 `GET /api/workorders?taskId=<计划id>`：经告警 `alerts.task_id` 反查，
工单 ↔ 告警双向引用（`alerts.work_order_id` / `work_orders.alert_id`）都认；列表 / 计数 /
`/workorders/stats` 共用 `push_scope_filters`，导出也带同一个筛选。
回归：`api_smoke::work_orders_are_listed_page_by_page`、`workorder_scope::filter_orders_by_plan`。

**告警白名单（`settings.alert_ignore_fault_codes`，默认 `12608,13440`）是落库前的一道门**：
命中白名单的**本体故障码**（`code=12608` RS/lidar 时间不同步、`code=13440` 导航指令非法）
**不落 `alerts`、不自动建单、不推企业微信**，只在 `task_events` 事件流留一行。
过滤点在 `gateway::handle_device_event`（不是 `notify`）：放到推送层会让告警中心照样一秒一条。
只认码值（解析复用 `gateway::fault_code`，与自动工单去重键同一份），取不到 `code=` 的事件
一律不过滤；白名单留空 = 不过滤。改这块回归 `tests/alert_whitelist.rs`。

告警自动派单（`settings.alert_auto_workorder`，默认开）的**去重键是结构化的**：
建告警时写 `alerts.dedup_key`（`ai:<设备>:<任务>:<航点>:<类别|count|missing>` /
`fault:<设备>:<故障码>` / `hb:<设备>` / `ctrl:<设备>`），`alert_flow::find_open_order` 按
「同一设备 + 同一键 + 24h 内在办」复用老单。**新增告警源请带 key**——不要靠标题：
标题是「设备号 + 内容前 60 字」，内容里一有置信度/证据路径就会每轮新建一张工单。

派单选人先按**告警发生时刻**硬过滤排班（`alert_flow::pick_shift` / `on_duty`）：
只取 `shift_date = 告警发生日期` 且 `time_range` 覆盖该时刻的排班（左闭右开 `[start, end)`，
`end <= start` 视为跨零点，`16:00` 整归下一班），再按 `candidate_score` 打分取最高。
早 / 中 / 夜班都挂同一条计划且都「已发布」时不再靠「id 大」取胜，只派给告警那一刻在岗的班；
没有任何排班覆盖该时刻才走园区负责人兜底。回归：`business/server/tests/alert_duty_shift.rs`、
`alert_flow::tests::duty_window_is_half_open_and_handles_midnight`。

「哪些告警才建单 + 推群」由 `settings.alert_only_in_task`（默认开）决定：只有**执行计划
期间**的告警（该告警绑定的设备当时有 `执行中` 的任务，`alert_flow::in_task_execution`）
才自动建工单、推企业微信；掉线（`hb:`）/ 控制权抢占（`ctrl:`）/ 页面手动新建 一律**只落库**
（告警中心照常能看，但不建单、不进群、不回写 `assignee` / `work_order_id`）。
所以新加告警源时先想清楚它算不算「执行计划期间」；想绕过就先看 `notify::alert_created`
的第一道门，不要在各调用点各自判断。回归用例：`business/server/tests/alert_in_task.rs`。

**唯一的例外是低电量**（`battery:`，`gateway::check_low_battery` → `AL-BAT-*`）：狗闲置时
电量掉到 `settings.battery_threshold`（默认 20%）以下也要建单 + 推群（否则下一次派单直接
因电量不足失败），由 `alert_flow::always_dispatched_key` 放行。边沿触发：已有一条未处理
就不再新建，充电 / 电量回到「阈值 + 5%」自动结案；模拟模式、本体掉线、没绑园区不判。
**正好等于阈值不算低电**；`battery <= 0` / 字段缺失一律当「读不到」——本体重连后的第一帧
1315 会带 `power1=power2=0`（BMS 未出数，2026-11-27 18:10 的「电量 0%」假告警就是它），
平台不写库、不落告警，客户端也不拿它做巡检低电守卫（`battery_fresh`：坏帧/过期 = 未知，
最多等 5s，仍未知就放行、交给本体 `min_recharge_battery` 兜底）。改这块先读
`business/README.md`「运行态哪些是真数据」那节。
回归用例：`business/server/tests/battery_alert.rs`（`zero_battery_is_treated_as_a_read_glitch` /
`battery_equal_to_the_threshold_is_not_low`）、`business/client` 的
`state::battery_tests` 与 `zhpro::route::tests::low_battery_guard_*`。

**执行中低电要停下任务并返航（2026-12-15 起，导航模式）**：下发前那道低电守卫只在**整条
路线开始前**判一次，跑起来以后电量继续掉就再没人看 —— 而导航形态（`5000 kind=2`）的载荷
里**没有** `min_recharge_battery`（那是巡检 `kind=4` 的字段），本体只会按它自己的配置走，
现场就是「电量 20% 了还在跑，跑到自己趴下」。现在客户端在执行期也判：
`RouteRunner::low_battery_abort`（`code.rs::LOW_BATTERY_ABORT_GRACE` = 5 s）读
`RobotState` 的**可信**读数（`battery_fresh`，双电池取较低那节），段内每帧 5009、段与段
之间、以及**航点停留**（`sleep_checked`）里都看；命中就 `5002` 停掉本体任务，然后按计划的
结束动作返航：`返回充电点` → `5014`（召回充电），其余（返回起点 / 闭环 / **原地待命**）→
再发一段单目标 `5000` 回**起步位姿**（低电时「原地待命」没意义，狗必须回到能补电的地方）。
结论文案固定是**异常** + 「低电中断：…」（`LOW_BATTERY_ABORT_MARKER`）：平台
`domain::waypoint::is_untouchable_failure` 认「低电」这个词，所以**不自动重派**（否则
20 s 后又派出去跑，电白烧）；正文里**绝不能**拼进「定位 / 急停」这类词，否则会被当成
定位失效按计划级预算重派。四条边界：只认可信读数（重连后 `power1=power2=0` 不是没电）、
`min_recharge_battery <= 0` 关掉守卫、充电 / 暂停中不判、**返航段本身不判**。
⚠️ **返航段是「静默」的**（`navigate_home(…, report=false)` + `is_quiet_return` 不绑
`active.nav_*`）：返程帧的 `waypointIndex` 是**最后一个航点**，平台对 `patrol.returning*`
放行前跳 → `last_waypoint_index` 被推到末尾、`resume_index` 变 NULL ——「补完电从断点
继续」就再也点不动（还会被当成「返程失败」）。代价是返航途中平台显示的进度停在中断那
一刻，回来后才落「异常 · 已返航」。
巡检形态（`kind=4`）**不需要这条**：阈值随载荷交给了本体 ALG，它低于阈值会自己中断巡检
回起点；客户端再去抢着 `5002` 反而会把它打断在半路（取消后狗停在原地、不再返程）。
两个阈值通常不一样：客户端中断用 `[robot] min_recharge_battery`（默认 25），平台告警/建单
用 `settings.battery_threshold`（默认 20）——想让群里先收到低电告警，就把平台阈值调到 ≥
客户端阈值。回归：`zhpro::route::tests::low_battery_abort_needs_fresh_sustained_readings` /
`low_battery_mid_task_stops_the_body_and_returns_to_start` /
`low_battery_with_return_to_charge_sends_the_recall_command`。

告警**证据图**（AI 识别**检出** / **数量核对不一致**时的板端抓拍）走企业微信
`msgtype=image`，作为 markdown 卡片之后的**第二条**消息：板端图在
`detect_jobs/<plan>/pt<n>/*.jpg`，平台读不到，所以由客户端（与 Agent 同机）读盘后上报 ——
数量核对附在 `ai_alert.evidenceImage`（板端 `plan_hit.evidence` 给路径），实时检出附在
`ai_detect.evidenceImage`。
⚠️ **证据图按类别各一张**（2026-11-30 现场 AL-1673 / AL-1674：同一航点「检出 car」和
「检出 trash_bin」两条消息内容不同、图却一模一样）。板端一个航点写两种：
`pt<n>/<cam>_<时间戳>.jpg` 是**整帧图**（取采样窗口里框最多的那一帧，数量结论告警用它），
`pt<n>/labels/<类别>_<时间戳>.jpg` 是**每类各一张、只画该类的框**（`exist` 任务
**第一次命中就落盘**，不等「连采 3 帧」——3 帧是给数量结论用的；`count` 任务不写，
它的检出本来就不推群），路径随 `evidence_by_label` 下发（`plan_hit` 与之后每帧
`detect` 事件都带），客户端按类别取（`event_label_evidence` /
`AiPatrol::label_evidence`），这一类没有才退整帧图。老板端没这个字段 → 退回整帧图
（升级客户端不丢图）。文件名前缀口径在板端 `detect.py::_safe_label` 与客户端
`safe_label` 各一份，**改一边要同步改另一边**（含非 ASCII 的自定义标签追加
`_<fnv1a8>` 短哈希：`车停在停车位中` / `车未停在停车位中` 旧口径都退化成 `label`，
既扫不到盘、同一秒还会互相覆盖）；回归
`plan_count_selftest`（按类别证据图那段）、`client
ai_patrol::agent_flow::each_detect_uses_its_own_label_evidence_frame` /
`old_board_without_label_evidence_falls_back_to_the_frame` /
`late_evidence_is_filled_per_label_when_the_window_closes`。
⚠️ **写完按类别证据图要立刻补一条 `evidence_update`**（2026-12-21 现场 AL-2704~2707
航点 P8 云端模型：同一帧检出 Car/Person/ElectricBike/车停在停车位中 四类，主 `detect`
事件发在 `_plan_frame` 写图之前，事件里还没有 `evidence_by_label`；云端一帧 8~15s，
客户端 8s 兜底先发 4 张无图卡片，下一帧到路径后连发 4 条 `ai_evidence` 补图，群里就是
「4 张卡片后面连发 4 张图」）。板端 `_plan_write_label` 成功后由
`_emit_evidence_update` 推一条 `{type:"evidence_update", task, plan_id, point_index,
evidence_by_label}`；客户端 `consume` 本来就会从任何事件读 `evidence_by_label`
（`event_label_paths`），挂起的检出当场带图上报，不必等 `plan_hit` / 8s 兜底。回归
`plan_count_selftest`（`evidence_update` 那段）、`client
ai_patrol::agent_flow::evidence_update_event_attaches_the_frame_before_the_pending_fallback`。
⚠️ **一个航点同时识别多个模型时，整帧存证也按模型分**（2026-12-14 现场 AL-2426 /
AL-2427，航点 P2：灭火器与垃圾桶两个模型同时跑，「检出 garbage_bin」那条告警配的却是
灭火器那张图）。整帧图落在**同一个** `pt<n>/` 里，所以：① 板端 `_plan_write` 的文件名
在多模型时带 `<模型>__` 前缀（与 `labels/` / 媒体归档 / `result.<模型>.json` 一致，
否则两个模型同一秒互相覆盖）；② 客户端并行识别时扫点目录只认自己那个模型的前缀
（`whole_frame_prefix` / `newest_evidence_file` 的 `prefix`）——**没前缀的整帧图一律
不认**（宁可少一张图，也不能把别人的画面挂到这一类告警上）。切片降级（几个模型先后跑）
不带前缀，按老口径扫整个点目录。回归 `plan_count_selftest`（多模型整帧存证那段）、
`client ai_patrol::agent_flow::parallel_models_never_borrow_each_others_whole_frame` /
`ai_patrol::tests::newest_evidence_file_skips_stale_and_picks_freshest`。
⚠️ **「信息 + 图片」要贴着发：卡片先发、图几十秒后才补，群里就读成「信息、信息、图片、图片」**
（2026-12-03 现场 AL-1717 / AL-1718，航段 2→3：卡片 11:03:25、图 11:03:43）。所以两条都
不能退回去：① 板端按类别**第一次出现就写图**（等 3 帧采样时，航段上只露一两帧的目标
要等窗口收尾 `_plan_flush` 才有图，客户端 8s 兜底只能先发卡片）；② 客户端拿到某一类自己
的图、而它的卡片已经发出去（`Leftover.missing`）时，**当场**补一条 `ai_evidence`，不等窗口
收尾（航段窗口能开几十分钟）。回归
`client ai_patrol::agent_flow::late_label_frame_is_pushed_as_soon_as_it_lands`。
⚠️ **告警要写清「是哪一路相机识别的」**（2026-12-03 现场反馈：只写「检出灭火器」，
拿着证据图不知道该去回看哪一路画面）。链路：板端 `detect` 事件带 `cam` +
`cam_title`（`config.CAMERAS[*].title`，如「左后」）→ 客户端 `take_hits` 收进
`Detected` → `ai_detect.cam` / `camTitle` → 平台 `record_hit` 拼进正文
`检出 fire_extinguisher · 摄像头 左后(cam3)`。数量结论同理走 `plan_hit.found_cam` /
`found_cam_title` → `ai_alert|ai_count.foundCam|foundCamTitle`。**老客户端/老板端不带
这两个字段**：`cam_note()` 返回空串，正文就是「检出 X」，不会留一段空的「· 摄像头」
（升级平台不能把老现场的告警文案搞坏）。回归 `client ai_patrol::tests::hits_filter_by_conf_and_dedupe`、
`ai_patrol::tests::detect_hit_needs_type_and_threshold`（含 `cam_note`）、
`tests/ai_client_mode.rs` 的检出与数量告警两条。
⛔ **正文不写置信度**（2026-12-03 现场 AL-1735）：正文里那个数来自客户端**首帧**
（第一次命中），而证据图是板端采样 3 帧后挑的「检出最多」那一帧（框数并列时取**最后**
一帧），图上画的框带的是那一帧的分值 —— 同一条告警「文字 0.61、图上 0.78」，现场没法
解释。分值本来就画在证据图的每个框上（板端 `DETECT_SHOW_CONF`，默认开），图上的才是能
对着框看的那个数，正文不重复。`ai_detect.conf` 照旧传（`Hit` / 窗口状态要用），只是不进
文案；别改成「换成证据图那个数」——同一类多个框时分值本来就不止一个。
⚠️ **航段窗口里 `plan_hit` 只写一次，后面命中的类别要各自补一张**（2026-12-03 现场
AL-1715 / AL-1716，导航模式「航段 1→2」：先检出 `fire_extinguisher` 0.81、3s 后检出
`trash_bin` 0.79，两条企业微信的图一模一样）。根因是 `_plan_write` 打完结论就把
`plan["done"]` 置真、此后 `_plan_frame` 直接返回——航段窗口能开几十分钟，整个窗口的
证据图就被**第一类**锁死了（那个 `plan_hit` 的 `counts` 里也只有第一类）。现在板端
`_track_label_evidence` **不受 `done` 限制**：每个类别各采 3 帧、写自己的
`pt<n>/labels/<类别>_<时间戳>.jpg`，路径登记在 `plan["evidence_paths"]` 里**挂在之后
每帧 `detect` 事件的 `evidence_by_label` 上**（不是只在 `plan_hit` 上）——客户端收事件时
学到就立刻把这一类挂起的检出补发出去。配套两条别退回去：① 客户端只把整帧图给
`plan_hit.counts` 里**真有它**的类别（`evidence_for_label`），别的类别拿不到自己的图就
**只发卡片**，绝不拿别人的画面顶替（那张图上是另一个类别、甚至几十秒前另一个地方）；
② `ai_evidence` 现在带 `label`（`AiEvidencePayload.label`），服务端
`claim_alert_for_evidence` 按类别认领，类别对不上就不补——否则「补图」会挂到另一条
告警下面。回归 `plan_count_selftest`（航段窗口那段）、`client
ai_patrol::agent_flow::later_label_in_a_leg_window_uses_its_own_frame` /
`later_label_without_its_own_frame_is_not_given_the_first_one`、
`cargo test --test ai_client_mode late_evidence_lands_on_the_alert_of_its_own_label`。
⚠️ 检出的图**不是检出那一刻就有的**：板端 `_plan_frame` 要先连采 3 帧命中、画框存证，
才发带 `evidence` 的 `plan_hit`（实测比第一帧检出晚 **4.6s**）。所以客户端把命中**先挂起**、
拿到 `plan_hit.evidence` 再上报（`ai_detect` 晚几秒，换来卡片后面必有图；8s 等不到就先发
卡片），读不到路径才退回扫 `<jobs_dir>/<plan>/pt<n>/` 取本轮最新一张（`jobs_dir` 见
`[ai] jobs_dir` / `ROBODOG_AI_JOBS_DIR`）。命中帧稀疏时（板上只命中 1 帧，采样连采 3 帧
跑不完）`plan_hit` 要到**窗口收尾** `_plan_flush` 才发，图往往比卡片晚几十秒：客户端
`finish()` 会**先停识别再扫盘**，扫到图就单独报一条 `ai_evidence`，服务端
`notify::alert_evidence` 只补一张 `msgtype=image`（`Notice.image_only`，不重发卡片、
不重复落告警）。⚠️ 这条 `ai_evidence` 几乎**总是**在窗口关闭之后才到（平台收到「已离开
航点」就先摘窗口并下发 `ai_stop`，客户端正是收到它才开始扫盘），所以 `on_client_evidence`
不能只查 `active` 窗口——关掉的窗口要在 `AiPatrol.recent` 里留 30 分钟痕迹（2026-11-18 21:34
pt1「Trash over flow」卡片发了、图没发就是踩在这里）。服务端 `notify::evidence_image`
校验（base64 / ≤2MB / JPG-PNG / md5 算**base64 之前**的字节）再发。⛔ 不要改成往 markdown
里嵌 `![]()`（群机器人不支持），也不要存多 MB 的 base64 到 `notifications.payload`。
开关 `settings.wecom_alert_image`（默认开），回归用例 `tests/alert_image.rs`、
`tests/ai_client_mode.rs`（检出带图整条 WS 链路 / `ai_evidence` 只补图 /
`late_evidence_after_window_closed_is_still_pushed` 窗口关了才补图）、
`client ai_patrol::agent_flow::evidence_landing_seconds_late_still_rides_with_the_alert`、
`client ai_patrol::agent_flow::card_sent_without_image_is_followed_by_ai_evidence`。

⚠️ **数量核对的带框标记视频改走「观看链接 + 异步回传」（2026-12-28 起，长视频不再受 20MB 限制）**：
客户端先发 `ai_video`（`state=uploading` + `uploadId` + `videoSize/durationSec/pointName`）→ 平台
`ai_video_jobs` 登记任务并回一条 markdown 观看链接（`${public_url}/api/recordings/watch?vt=<7天令牌>`）→
客户端异步 multipart 上传到 `/api/recordings/ingest`（`scope=ai_mark`、`meta.uploadId` 一致）→
`task_recordings` 落库时把任务标 `ready`；观看页（公开路由 `GET /api/recordings/watch`）每 2s 轮询
`/api/recordings/watch/status?vt=`，回传中显示大小 / 已等待 / 预计剩余，ready 后自动切 `<video>`（Range 流式播放，
播放令牌 12h），失败/超时（30min）显示原因。任务详情「任务录像」里也会出现 `scope=ai_mark` 一行
（`AI 标记视频`）；手动「回传录像」再传同一文件按 sha256 去重返回已有行。老客户端仍可发
`evidenceVideo` base64（≤20MB）走原普通文件消息（兼容 + 小视频回退）。
⚠️ **客户端异步上传必须走 `tls::http_builder()` / `platform_client()`**（2026-12-30 现场）：
平台只开 https 自签证书（`server.tls_ca` 钉住），`upload_ai_video` 曾裸写 `reqwest::Client::builder()`，
默认根不认自签证书，登录就报 `登录业务服务失败: error sending request for url (https://…/api/auth/login)`
（0.2s 内失败），`ai_video_jobs` 落 `failed`、观看页显示失败、回退文件消息又被去重窗口吞掉。
连不上不是账号问题（`admin` + `ROBODOG_API_PASSWORD` 正常）；别把上传客户端改成裸 builder。
⚠️ **旧的「带框标记视频也进群，但只能当普通文件发」路径（老客户端兼容 / 失败回退）**（企业微信群机器人**没有
`video` 消息类型**，官方只有 text/markdown/markdown_v2/image/news/file/voice/template_card）：
板端 `ai_video.py` 收口后后台渲染 `RECORD_DIR/<plan>/leg<n>-ai-*.mp4`（`plan_hit` 带
`evidence_video` 路径，文件晚几秒才出现）→ 客户端轮询等到、校验 MP4 且 ≤20MB、base64 后补报
`ai_video`（`kind=alert` 归数量告警 / `kind=ok` 归一致回执，带 `scope`/`actionIndex` 算
`ai_dedup_key`）→ 服务端 `notify::alert_video` / `count_video` 入队 `Notice.file` +
`file_only`，`deliver` 里 `upload_media?type=file`（multipart 字段 `media`，文件名进群展示）
再发 `msgtype=file`。开关 `settings.wecom_alert_video`（默认开）；失败只记日志，不影响告警
卡片/图片，也不删板端视频（仍可「回传录像」传平台任务录像）。回归 `tests/alert_video.rs`、
`client ai_patrol::tests::evidence_video_polls_for_rendered_mp4_and_validates`。
⚠️ **航段数量结论（本地 / 云端模型一样）要等窗口收口才落盘，必须在收尾补取**：
`scope=leg` + `count` 不早结算，`plan_hit`/`plan_miss` 只在板端 `_plan_flush`（停识别 /
换计划）时发出并写 `detect_jobs/<plan>/pt<n>/result(.模型).json`；这时设备客户端已经
退出 SSE 读取循环（`ai_stop` 收窗 / 被新航点顶替），光靠事件流永远收不到结论（有命中
的航段数量告警、一致回执和 `evidence_video` 标记视频全丢，只剩 0 命中走平台
`settle_no_hit`）。现在客户端 `window.rs::flush_count_result` 在 `close_session` 停识别
之后调板端 `GET /api/detect/jobs`（`detect.py::list_jobs` 连带列 `result.<模型>.json`，
历史 `result_<时间戳>.json` 不列），按 `plan_id + point_index + task + mtime` 认回本窗口
结论并走与 `plan_hit` 相同的 `report_count_event`（`ai_alert` / `ai_count` + 证据图 +
轮询 `evidence_video` 补 `ai_video`）；服务端 `AiPatrol::recent`（`ClosedWindow` 保留整份
窗口）让被下一个航点顶替 / 已关窗的旧窗口也能认领迟到的 `ai_alert` / `ai_count`
（`resolve_count_action`）。另外板端 `ai_video.py` 逐帧画框改小线程池并行（本地模型
3fps 能攒 120 帧，串行画框 + 拼 mp4 会超过客户端等待），客户端等视频上限 45s。
回归 `client ai_patrol::agent_flow::leg::stop_time_plan_result_reports_count_alert_and_marked_video`、
`server ai_client_mode::late_leg_count_alert_after_replacement_is_still_recorded`、
`python3 .../leg_count_selftest.py`。

⚠️ **标记视频底部要烧「数量核对结论条」，光画逐帧框会让人以为计数在乱变**（2026-12-30 现场）：
逐帧标签是 `#<track> 灭火器 3处 0.81`——`3处` 是**该帧同类框数**、`#track` 是
`leg_count` 的临时跟踪 id（断轨/新目标会冒出新编号），最终「检出 6 / 应检 10」
只写在告警文案与边车 `foundCount/expectCount/countOk` 里，视频里完全看不到；
现场误以为"数量标记一直在变、没有统计 6"。现在 `ai_video.py::_count_banner(extra, cumulative)`
把结论拼成固定文字（`数量核对：检出 N/应检 M · 一致|不一致（唯一目标）· 累计 K · 判 X 帧`，
一致绿 / 不一致红 / 待确认灰）——`累计 K` 是**逐帧实时累加**的已确认唯一目标数
（`LegCounter.add_frame` 返回 `unique_total`（hit ≥ `min_hits` 口径，与最终 `foundCount`
一致），`detect._leg_count_record` 传 `cumulative=` 给 `LegVideoJob.add_frame`；`max`
口径不显示累计），所以播放时能看到 1→2→…→6 的累加过程，末帧等于最终检出数。
`evidence.save_frame(..., banner=...)` 在底部画放大字号的通栏条（720p 原图 scale=2，
缩到 640 仍可读）。`evidence.save_frame`
新增 `banner` 形参（默认 None），改签名要同步测试桩
（`plan_count_selftest.py` / `cloud_ai_selftest.py`）。回归
`python3 .../leg_count_selftest.py`（含结论条文案 + 底边不透明 + 每帧带条 + 累计 1→2）。

⚠️ **标记视频开头不能等首包模型结果 / 编号不能重排**（2026-12-30 现场）：
- 开头：窗口一开始就 `_start_grabbers()`（提前到 spawn 模型之前）+ `_sched_loop` 第一轮不睡
  `1/fps`；`_video_pre_roll` 在第一次模型判定（`job.judged`）之前把抓到的原始帧
  `add_frame(..., pre_roll=True)` 进视频（不受空帧降密影响），模型结果回来按**同一时间戳
  原地合并**框/计数（不重复占帧）；预录帧结论条 `累计 0` 起步，之后正常 1→2→…；
  测试桩 `_start_grabbers` 要能接受 `(cams, fps)`（`cloud_ai_selftest` / `detect_lifecycle_selftest`）。
- 编号/排序：`LegCounter.add_frame` 新目标按**画面从左到右 / 从上到下**分配下一个
  `#track`（不再按模型返回顺序）；返回的 `boxes` / `tracks` / 视频逐帧框统一按
  `track` 升序（绘制 z-order 固定）；编号**只增不复用**，老目标出画/移动不重排剩余编号
  （`#2` 不会变 `#1`）。回归 `leg_count_selftest.py`（新目标左→右编号 / 颠倒模型顺序
  仍对齐 / 出画后编号保持 / pre-roll 合并）。

**推完即删板端存证**：图片那条企业微信回 `errcode 0` 之后，服务端在同一条设备 WS 上下发
`ai_cleanup {planId, pointIndex}`，客户端删掉 `detect_jobs/<计划ID>/pt<航点>/`
（画框 JPG + `result.json` + `labels/` 里按类别那几张，计划目录空了连它一起删）——
板端每个航点写「整帧一张 + 每类各一张」，一天几十轮
巡检很快把板子写满，而图进群之后没有第二次用途。三条线不能松：**只在推送成功后删**
（没图 / 图被拒 / 设备不在线都不删）、**窗口还开着先记账**（`AiPatrol::pending_cleanup`，
收尾扫完盘再删，否则会把还没推出去的那张图毁掉）、**只删安全路径**（`planId` 只认字母数字
汉字 `-` `_`，航点下标 ≥ 0）。要清哪一轮由告警的 `dedup_key` 反推
（`notify::evidence_cleanup`，`ai:<设备>:<任务>:<航点下标>:<what>`），非 AI 告警没有存证可删；
`count` 任务的**检出**不落告警，所以那些航点不会被清（结论告警带图时照样清）。回归用例：
`tests/ai_client_mode.rs::pushed_evidence_image_triggers_board_cleanup`（推送成功 → 收到
`ai_cleanup`）、`alert_without_image_keeps_the_board_evidence` /
`rejected_evidence_image_keeps_the_board_evidence`（不删）、
`notify::tests::evidence_cleanup_parses_only_ai_keys`、
`client ai_patrol::tests::ai_cleanup_removes_the_point_dir_after_the_image_is_pushed` /
`ai_cleanup_while_the_window_is_open_is_deferred` / `evidence_paths_refuse_unsafe_plan_ids`。
⚠️ **排查时要能留住证据**：三条自动清理（推完图的 `ai_cleanup`、任务终态的 `finish_plan`、
启动兜底的 `sweep_stale_plans`）都受客户端配置 `[ai] keep_evidence` /
`ROBODOG_AI_KEEP_EVIDENCE=1` 管，打开后一条都不跑，`detect_jobs/` 原样留在板子上给人看
（「AI 判错了 / 当时到底拍到了什么」）——关闸做在真删的三个地方
（`evidence.rs::remove_point_dir` / `remove_plan_dir` / `sweep_plans_older_than`），
新加的清理路径也绕不过去；默认仍是关（板子存储只增不减，排查完要手动清）。
回归 `client ai_patrol::agent_flow::keep_evidence_skips_every_cleanup_path`、
`tests/config_tests.rs::ai_keep_evidence_defaults_to_off_and_can_be_turned_on`。

**计划跑完就删整个计划目录**（2026-11-21 起）：`ai_cleanup` 只覆盖「推过图的那个航点」，
数量任务的检出、一个都没命中的航点、图被拒 / 设备当时不在线的都等不到它，
`detect_jobs/<计划>/` 就一直堆在板子上。所以客户端在**任务终态 / 取消**时调
`AiPatrol::finish_plan`（本地 `RouteRunner` 收尾同样调），整个删 `detect_jobs/<计划>/`：
窗口还在收尾就记账（`AiPatrol::ending_plans`）等它跑完再删；新一轮同名计划开始就把标记撤销
（`AiPatrol::start`），别删新存证；客户端启动时 `AiPatrol::sweep_stale_plans` 再兜一把
「收尾没跑到」的残留（`STALE_PLAN_AGE` = 3 天没动过才删）。这三条都被 `[ai] keep_evidence`
统一管住（见上一段），打开后一律不删。回归用例：
`client ai_patrol::agent_flow::finish_plan_removes_the_whole_plan_dir` /
`finish_plan_while_the_window_is_open_defers_to_the_reaper` /
`sweep_removes_only_stale_plan_dirs`。

`backend/run.sh` exports the required secret (and probes Redis for
`APP_REDIS_PASSWORD`) before running `cargo run`. Set `APP_REDIS_PASSWORD`
when Redis enforces `requirepass` (the compose one uses `123456`), otherwise
login fails with `Redis set failed: NOAUTH: Authentication required`.

没有 Redis 的机器有两个会话后端：`APP_TOKEN_STORE=sqlite ./run.sh` 把会话写进
中台库的 `auth_token` 表（**重启 / 升级不掉线**，单机推荐；正式环境
`deploy/external-hz` 用的就是它），或 `APP_TOKEN_STORE=memory ./run.sh` 存进程内存
（**每次重启全员重新登录**）。两者都能把 `[redis]` 段整段删掉。默认仍是 Redis。
⚠️ 会话能不能活过重启，取决于**存储后端 + `APP_JWT_SECRET` 是否稳定**：正式环境密钥
在 `/opt/hz/rust-admin/zentai.env`（`install.sh` 已存在就不重写），本地 `./run.sh`
首次生成后写进 `backend/.jwt_secret` 复用。业务平台之所以重启不掉线，是因为它用
**无状态 JWT**（只验签名 + `exp`，服务端不存会话）；中台保留「服务端存一份」以便
登出 / 顶号 / 改密立即生效，只把存储从内存换成了 SQLite。

### 单端口部署（不再需要 nginx）

`[server] static_dir` / `APP_SERVER__STATIC_DIR` 指向前端构建产物后，后端会自己
托管前端：SPA 路由回落 `index.html`、`/static/*` 长缓存 + gzip，`/api/*` 保持
JSON 404。生产环境只需要跑一个后端进程：

```bash
cd frontend && pnpm build
cd ../backend && APP_SERVER__STATIC_DIR=../frontend/dist ./run.sh
```

## Deployment

### 远程终端 = 独立 shell 代理（不做进设备客户端，2026-12 起）

中台设备页「更多 → 远程终端」能在现场机器上跑任意 shell 命令。**它必须是独立进程**：
设备客户端是巡检主链路，升级 / 重启 / 崩溃都会重连，而终端恰恰是「客户端本身出问题」
时要用的手段。所以：

- 现场：`business/shell-agent`（`robodog-shell-agent`，装到 `/opt/robodog/shell-agent`，
  自己的 unit `deploy/shell-agent/shell-agent.service` + `/etc/robodog/shell-agent.env`），出站连
  中台 `GET /api/dogDevice/shell/ws`，与设备客户端的 unit / 连接完全无关（现场 unit 名
  以 `systemctl list-units | grep robodog` 为准，示例机是 `robodog-device-client`，老机器上
  可能叫 `robodog-client`）；
- 中台：`backend/src/business/dog/device/shell/`（`hub` 按设备编号路由、`store` 落
  `dog_shell_exec`、`handlers` 是 WS 端点 + 设备页 HTTP 接口），**不经过业务平台**；
- 台账：`dog_shell_exec`（操作人 / 设备 / 命令 / 退出码 / 截断输出，保留 30 天），
  与设备指令的 `dog_command_audit` 分表。**输出截断口径只有一个**：
  `[dog] shell_max_output_bytes`（默认 256 KiB）同时是下发给代理的上限和落库上限
  （`ShellApi::history_output_limit`，再被实时缓冲 1 MiB 夹住）——别在 store / 前端
  另写一个更小的数（曾经是 64 KiB，页面回放比实时输出少一截，看着像丢日志）。

三条不能松：① **默认关闭**——中台没配 `APP_DOG__SHELL_TOKEN` 时 WS 端点直接拒绝，
代理没有 `SHELL_AGENT_ENABLED=1` 拒绝启动（这是 root shell，装完不能自动对外）；
② **握手校验设备编号在台账里**（`dog_device`），并按 `x-service-token` 鉴权、代理只
认自己设备的命令（别的设备发来的 output / result 一律丢弃，避免串号把别人的命令结算成结束）；
③ **命令总能收尾**：超时 / 取消 / 连接断开都在现场 `SIGKILL` 整个**进程组**（`process_group(0)`
+ `kill(-pid)`），中台把没等到结果的命令标成 `interrupted` 落库，页面不会一直显示「执行中」。

行为约定：`/bin/sh -lc`、stdin 接 `/dev/null`、单条命令超时上限 3600s、输出超过
`maxBytes` 只计数并标 `truncated`、同设备最多 3 条并发、不提供交互式 PTY（`vim` /
`top` 用 ssh）。中台默认只允许管理员（`[dog] shell_admin_only`），设备可见性沿用
`dog_user_device`。现场部署 / 构建见 `business/shell-agent/README.md`；
**发布包不走通道传字节**（`exec` 没有 stdin/上传帧，输出还有 256 KiB 截断），改成
「中台托管 + 设备自己下载」：包放 `<upload_dir>/releases/`（默认
`/opt/hz/rust-admin/zentai/data/device_uploads/releases/`，scp 上去即可），
`POST /api/dogDevice/{id}/releases/dispatch` 生成 **15 分钟有效的 HMAC 签名链接**，
经终端通道执行 `curl -C - <url> && sha256sum -c - && install/restart`；
`GET /api/dogDevice/release/{name}?exp=&sig=` 是设备侧下载口（不经过 JWT，支持
`Range` 断点续传，响应带 `X-Package-SHA256`）。四条不能松：**签名覆盖文件名**
（拿 A 的链接改路径必须 401）、**白名单文件名**（`-_.` 字母数字，挡 `..`/路径）、
**校验先于安装**（半个包绝不 install）、**签名短时**（URL 会进 `dog_shell_exec`
命令审计，不能把长期令牌写进命令）。**升级目标只由包名决定，页面只有一个「升级」按钮**
（`install-client` / `install-backpack-agent` / 终端代理各一个按钮的老做法已去掉）：
包名含 `client` → `install-client`（默认 unit `robodog-device-client`，可用 `unit`
覆盖）、含 `shell-agent` → `install-agent`（`setsid nohup` detach 自升级）、含
`backpack` → `install-backpack-agent`；认不出的包名列表里 `upgradeAction=null`，只能
`download` 校验。`dispatch` 省略 `action` 就按包名推断，显式传的安装动作与包名不匹配
直接 400（别让两张升级按钮 / 错配动作把背包包装成客户端）；`custom` 仍可校验后跑
`postInstall`。
`install-backpack-agent` 专门给 `business/backpack_dashboard`（Python + RKNN，板端
`/opt/xjpt/backpack_dashboard`，unit `backpack-agent`）：包顶层 `backend/`（含
`agent.py`）、可选 `frontend/`（纯静态），**`rknn/` 模型 300M 不走这条链路**；安装
只覆盖代码（`cp -a`，先 `backend.bak-<时间>.tgz` 备份，排除 `detect_jobs/` /
`recordings/` / `__pycache__`），并**先删包里的仓库样例**（`*.jsonl` /
`cell_keys.json`）再覆盖——那些是板端运行数据与现场标定；重启后必须
`systemctl is-active --quiet backpack-agent` + `GET /api/temp` 都过（只看 restart
退出码会把「起来就崩」当成功），失败时脚本自带回滚命令提示。板端没有 `curl` /
`rsync`（只有 `wget` / `cp`），脚本必须继续兼容。回归 `cargo test --test dog_release_tests`、
`cargo test --lib release::`。

回归 `cargo test --test dog_shell_tests`（含握手、增量输出、审计、取消、断线、跨设备丢弃）、
`cargo test --lib shell::`、`cd business/shell-agent && cargo test`。

### 业务平台的登录态（会话只有一份、会自己续期）

同一份 `business/web/dist` 同时挂在 `:port`(http，设备客户端 / `ws://`) 与
`https_port`(https，操作员浏览器) 上，**浏览器 localStorage 按「源」隔离**：
`http://ip:3008` 与 `https://ip:3443` 各存一份 `robodog_token`。所以配了 https 的
`public_url` 后，明文入口上的**页面请求**会被 `app::redirect_pages_to_https` 302 到
`public_url`（只认 `GET/HEAD` + `Accept: text/html`，`/api`、`/ws` 一律不动，设备侧
不用改地址；https 起不来时这一层不挂）。2026-11-26 现场反馈的「自动退出以后刷新又能
重新进入」就是两套登录态：在企业微信告警链接（`public_url` = https）或对讲用的 https
源上看着没登录，回到原来那个源刷新令牌还在。**别把这条重定向去掉，也不要给两个源各配
一个入口**（真要保留明文页面入口，就得自己做跨源令牌交接）。

会话本身是**绝对过期**的 JWT（`ROBODOG_JWT_TTL_HOURS`，默认 24h），靠
`POST /api/auth/refresh`（`auth.rs::refresh_handler` + `stores/auth.ts::renew`，剩余
不足 2h 就在页面上静默换新，10 分钟检查一次 + 切回前台立即检查）撑着。两条别改回去：
`loadMe()` **只有 401 才登出**（网络抖动 / 发布重启 / 中台 503 不能把人踢出去，现场
一天重启 8 次）；`http.ts::handleUnauthorized` 清 localStorage 的同时要通过
`onSessionExpired` 把 pinia 里的令牌一起清掉（否则出现「令牌已作废但 UI 还能操作」的
幽灵会话）。回归：`api_smoke::refresh_rotates_the_session_token` /
`plain_http_pages_redirect_to_https_but_api_does_not` /
`pages_are_not_redirected_without_an_https_public_url`。

**中台的登录态也要活过重启（2026-12-02 起）**：以前中台每次 `systemctl restart`
（= 每次升级）都把人踢回登录页，业务平台却不受影响——差别不是「谁更健壮」，而是
存储方式：业务平台的 JWT **无状态**（只验签名 + `exp`，服务端不存会话），中台要拿
「服务端存的那一份」和请求里的令牌比对（登出 / 顶号 / 改密立即生效都靠它），而那份
存在**进程内存**里（`token_store = "memory"`）→ 重启即丢 → `validate_token` 401 →
前端拿 refresh 去续期，refresh 同样查不到 → 401 → 强制登出。
现在默认换成 `token_store = "sqlite"`（`auth_token` 表，迁移
`migrations/p_sys/28_create_auth_token.sql`，实现 `src/system/auth/sqlite_store.rs`）：
**升级 / 重启不掉线**，仍然保留原有的会话语义。三条别改坏：① 生产配置
`deploy/external-hz/config/zentai.config.toml` 必须是 `sqlite`（改回 `memory` 就又
「每次升级全员掉线」）；② `zentai.env` 里的 `APP_JWT_SECRET` 必须跨重启稳定
（`install.sh` 已存在就不重写；换密钥 = 已签发令牌全部失效，存哪都掉线）；③ 会话
存的是中台库 `data/users.db`，`install.sh` 不碰 `data/`，别加清库步骤。
回归：`tests/system/auth/session_restart_tests.rs`（重启后 access 仍有效 + refresh
仍能轮换）、`sqlite_token_store_tests`（含 `memory` 后端重启即失效的对照）。

外网正式环境：`root@39.107.55.13`，安装目录 `/opt/hz/rust-admin`，
中台 <http://39.107.55.13:3007>（3000 被本机 frps 占用）、业务平台
<https://39.107.55.13:3443>（**公网明文 `3008` 从 2026-11-26 起已关闭**）。一键发布：

```bash
./deploy/external-hz/push.sh          # 按需发布（只发改过的组件，只重启受影响的服务）
./deploy/external-hz/push.sh --all    # 全量；--plan 只看不干；--only <组件> 手工指定
```

**发布是「按组件」的（2026-12-03 起）**：目标机 `/opt/hz/rust-admin/DEPLOY_REV` 记着上次
上线的 commit（`install.sh` 写的），`push.sh` 读回来交给 `build.sh --since` 做
`git diff <rev>`（含工作区未提交与未跟踪文件），按目录映射成
`zentai-server / zentai-web / robodog-server / robodog-web / mediamtx` 五个组件，
只构建、只打包、只重启这几个：改 `business/web` 就只重启业务平台，
**不会再把 mediamtx（视频流）和中台一起重启**。发布包里的 `MANIFEST` 是唯一依据，
没有它就是全量（老包行为）。三条别改坏：① `install.sh` 要按组件**先停再装再启**
（运行中的二进制不能覆盖，ETXTBSY），不相关服务不许跟着断；② `components=` 为空但
`MANIFEST` 存在 = 只更新安装脚本 / 配置样例，一个服务都不重启（`DEPLOY_REV` 照写）；
③ 读不到 `DEPLOY_REV` / 换机器 / 显式 `--all` 一律全量，宁可多编不能漏发。
`business/client/`、`business/backpack_dashboard/`、`deploy/backpack*/` 不在这套发布里
（板端现场单独发），`build.sh` 只把这些文件列出来提示。
详情：`deploy/external-hz/README.md` “按需发布”。

⚠️ 设备客户端随之改成 `wss://39.107.55.13:3443` + `server.tls_ca`（平台证书是自签的，
必须钉住；客户端 `src/tls.rs` 做的是「钉死那张证书 + webpki 标准链兜底」）。只关 3008
而不给客户端配证书 = 所有机器人上线即离线（2026-11-26 18:05 现场就是这么掉的）。
细节：`deploy/external-hz/README.md`、`deploy/backpack-246.md` §4.8。

注意事项与目标机约束（CentOS 7 / glibc 2.17 / systemd 219、musl 静态构建、
systemd unit 写法、安全组端口）见 `deploy/external-hz/README.md`。

背包机 `.246` 连不上（拔电 / 不在现场）时，用 `deploy/backpack-sim/` 在本机复刻它：
mediamtx + ffmpeg 假相机 + 模拟 Agent（`:8000`）+ 仓库原版 relay / 设备客户端 /
site-console，可连本地 `business/server` 或已有平台。

```bash
cd deploy/backpack-sim && python3 run.py setup && python3 run.py up
# 另开终端：python3 run.py status  /  python3 run.py smoke
```

RKNN、真相机、Wi-Fi/4G 出口切换不能模拟（要真机）；细节与「能验 / 不能验」见
`deploy/backpack-sim/README.md`。

现场机器人本体（背包 `.246` → Orin NX `192.168.234.234` + RK3588 `192.168.234.1`）的
服务树、日志路径、`sdk_node=false` / `13897 capability busy` / `ctrl_source=3` / 急停卡死
（`estop.software` 恒 true、点「解除急停」无效）/ 「任务第 1 点秒失败」的排查顺序与
2026-11-13 / 11-14 事故复盘见 `deploy/robodog-body.md`（急停卡死见 §10，
结论是重启 `.1` 的 `dog_task`，不是重启 `.234`）。2026-11-14 那批问题的完整复盘
（含 `.234`/`.1` 的 `robots_dog_msgs` 版本不一致导致 `dog_task` 崩溃、
以及**用官方 APK 可以正常执行任务的临时方案**）见 `deploy/robodog-issues-2026-11-14.md`。
**控制权抢不回来（平台和遥控器都拿不到）先分清是谁占着**：看 `ctrl_source` 与近 5 分钟
有没有 `13897/13440`——有就是本体残留任务 / 算法节点占着导航能力，不是遥控器。平台
「强制接管」（`POST /api/devices/{id}/teleop/take {"force":true}`）只跳过 `ctrl_source`
这一条门禁，不重启本体：本体还在走（`motion_status` = `walk`/`crawl_walk`）时服务端先补
`1302 cmd=0` 急停（**急停是锁定的**，摇杆前要先「解除急停」；停着时绝不自动发），再等客户端
回报 `1204` 的真实结果 `bodyControl{ok,status,owner}`（最多 6s）。`ok=false` = 本体没交出
控制权，平台侧已到极限：**业务控制台设备抽屉「重启算法服务」**
（`POST /api/devices/{id}/command {"command":"重启算法服务","params":{"force":…}}`
→ 客户端密码 ssh 到 `.1` 执行 `robot-launch restart dog_task`，不动 `motion_control`、
腿不掉力、会一并清掉卡死的急停；有任务在跑要 `force`，接口等设备真实回执
`bodyRestart{ok,message}`，服务端 60s / 浏览器 90s）。目标机与密码在客户端 `[body]`
（`ssh_host`/`ssh_user`/`ssh_password`/`restart_cmd`，密码优先
`ROBODOG_BODY_SSH_PASSWORD`，`--print-config` 打码，固定命令不接受平台传参）。
⚠️ **厂商 2026-12 起不再提供 `.1` 的登录账号密码**：这类现场把 `[body] restart_enabled`
置 false（或 `ROBODOG_BODY_RESTART_ENABLED=0`），这个按钮只回「未启用」，客户端也不会
在自动恢复阶梯里去试 ssh（白等 45s）；残留任务改走 5009 任务号的协议清理。
无效再按 `deploy/robodog-body.md` §4.5 停栈清 `/dev/shm`。
回归：`business/server/tests/control_source.rs`、
`business/client/src/zhpro/client.rs::describe_control_failure`、
`business/client/src/body/body_restart.rs`（askpass 转义 / 目标校验 / ssh 回执）、
`business/server/src/handlers/teleop.rs::only_moving_bodies_need_a_safety_stop`。

**「遥控器拿了控制权，平台没弹提示」有两条判据，缺一条就会漏**（2026-12 排查）：业务
控制台的全局提示（`business/web/src/layout/OpsLayout.vue`）以前只看 1315 `ctrl_source`
**从非 3 变成 3**。两个漏点：① 本体跑我们自己的导航任务时 `ctrl_source` 本来就是 3，任务
结束 / 暂停后它仍报 3，边沿判据永远等不到「再变一次」；② 别人走 control 通道发 `1204`
（官方 App / 另一个平台）时固件可能仍报 `ctrl_source=1`（APP），平台根本看不到 3。现在：
- **`ctrl_source == 3` 改成按状态判**（`record_control_source_change` 每帧判，
  `has_running_task` 期间照旧不报），任务结束后的下一帧心跳（10s）就会补上；
  ⚠️ **但「任务刚结束还是 3」不算抢占**（2026-12 现场「执行任务返回起点以后，有时候业务
  系统报控制权等于 3」）：本体收尾 / 返回起点后还要过一阵才把导航能力交回来（下发起初的 3
  实测约 10~20s，返回起点这段没有精确读数），
  心跳正好撞在这段里就每轮任务结束闪一次。所以服务端先算结论 `devices.ctrl_preempt`
  （迁移 049；`ctrl_source` 仍是原始读数，遥控 / 下发的门禁照旧按它拦）：非 3 / 有执行中任务 /
  最近一条任务结束在 `CTRL_PREEMPT_RELEASE_GRACE_SECS`（60s）内 → 0，其余 → 1 才落
  `AL-CTRL-*`；结论变 0 时自动结案。`ctrl_source_since` 记 3 的起点，离开 3 时日志写
  「持续约 Ns」，现场能分清收尾与真抢占。前端（`OpsLayout.vue` 弹窗、设备列表徽标、
  设备抽屉「控制源」）只按 `ctrlPreempt` 展示，不再直接拿原始 3 判；
- **RoamerX owner 单独上报**：客户端把 `1205` / `1523` 里「owner 不是本端」的 `client_id`
  随心跳带成 `controlOwner`（`ZhProClient::external_control_owner`，0 = 本端 / 无人 / 未知），
  服务端写 `devices.ctrl_owner`（迁移 047）并落 `ctrl:<设备>:owner` 的 `AL-CTRL-*`，
  **任务执行期间也弹**（那才是真抢占）。控制权回到本端 / 释放 / 本体掉线时自动结案。
  ⚠️ 心跳是 10s 一次：**短于 10s 的抢权仍可能错过**（物理遥控器硬件通道不走 1205，只能靠
  `ctrl_source=3`）；设备列表徽标同时显示「控制权被接管（owner=client_id=N）」。
回归：`business/server/tests/control_source.rs::ctrl_source_three_right_after_the_task_ends_waits_for_the_release_grace` /
`ctrl_source_still_three_after_the_grace_still_alerts` /
`external_roamerx_owner_alerts_even_during_a_task` / `body_offline_clears_the_external_owner`、
`business/client/src/zhpro/client/tests.rs::external_control_owner_only_reports_someone_else`。

部署与现场发布流程见 `deploy/README.md`。
背包机 `.246` 本身（8 个 unit、`/opt/backpack-relay`、`/opt/robodog/client`、
`/opt/xjpt/backpack_dashboard`、mediamtx 的 7 条 path、`dispatcher.d` 路由脚本、
`/etc/robodog/client.toml` 等）的位置与环境变量见 `deploy/backpack-246.md`。
**现场主力机 2026-12-07 起换成 `.236`（SN `0202222672400046`）**，`.246`（SN `…230`）降为备用；
四台机器的服务目录 / 隧道端口 / 客户端版本台账见 `deploy/README.md`「按 SN 认机器」。
人不在现场同网段时走 frpc 反向隧道：**主用 `.236` 是 `ssh -p 3002 root@39.107.55.13`**
（仓库 `deploy/backpack-236-frpc/`），`.246` 是 `-p 3006`（`deploy/backpack-246-frpc/`，当前未建立）。
隧道里**先读 SN 分区再动手**：`cat /dev/mmcblk0p5 | strings | head -1`，别装错机器。

**界面说明 / 提示语一律用「信息图标 + 悬停气泡」，不写成常驻段落**（2026-12 起，
`business/web` 与 `frontend` 都适用）：字段需要解释时，把文案挂在字段标题旁的
`AppIcon name="info"` 图标上（沿用 `AiActionPicker.vue` 的 `.ai-action-info` + `title` /
`AiPanel.vue` 的 `.model-info` 写法；工具栏用已有 `data-tip` 自绘气泡），**不要**在下拉框 /
输入框下面加 `<p class="muted">` 之类的灰色说明段落——占高度、窄屏会被挤掉、操作员也不看。
同一段文案跨组件复用时收口到共享常量（如 `business/web/src/api/backpack.ts` 的
`CLOUD_MODEL_HINT`），别在多个组件各抄一份；以后新增的说明 / 提示都默认按这个口径设计。
（错误 / 阻塞 / 不可用告警仍用页面内可见的 `warn` / `bad` 提示，不藏进悬停里。）

## Important Notes

- **Backend**: SQLite database at `backend/data/users.db`; session storage is
  Redis by default, the `auth_token` table of that DB with
  `APP_TOKEN_STORE=sqlite` (survives restarts, used in production), or process
  memory with `APP_TOKEN_STORE=memory` (restart = everyone re-login)
- **Frontend**: Requires Node 18+/pnpm 9+, 4GB RAM for dev, 8GB for build
- Both projects have pre-commit hooks — run lint before committing
- Backend tests use UUID-based temporary database files
- Map uploads land in `[dog] upload_dir` (default `backend/data/device_uploads/maps`)

## When to Use Which AGENTS.md

| Task | Read |
|------|------|
| Backend code changes | `backend/AGENTS.md` |
| Frontend code changes | `frontend/AGENTS.md` |
| Robot-dog park/device/task/route changes | `business/README.md` |
| Backpack board Agent (Python, RKNN, cameras) | `business/backpack_dashboard/AGENTS.md` |
| Architecture questions | Both sub-AGENTS.md |
| Running/building | This file |
