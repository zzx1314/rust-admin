# 部署手册

三套环境、四个现场部署目标，全部走仓库里的脚本，不手工拷文件。
**2026-12-07 起现场主力机换成 `.236`（SN `0202222672400046`）**，`.246` 降为备用：

| 目标 | 机器 | 装什么 | 脚本 |
| `0202222672400046`（`.236`，主用，仅板端热更） | 客户端未变（`274fbed5…`，云端未变 rev `1ba6d54c`）（板端：**`model.json` 的 `conf` 作为模型默认置信度**——`detect.py::_scan_one` 优先读模型包 `model.json` 的 `conf`（缺失/非法才回退 `meta.json` 的 `conf`，最后 `config.DETECT_CONF`），`_WATCHED_FILES` 加 `model.json`（改 conf 自动失效缓存）；`/api/detect/tasks` 起平台/网页默认阈值都随之走模型自带默认值；`tools/cloud_ai_selftest.py` 加断言（model.json 优先 + 无 model.json 回退 meta.json）） | 2026-12-30 17:58~17:59 隧道 scp（`ssh -p 3002`，SN `0202222672400046`，单文件备份 `detect.py.bak-20261230-175830` / `tools/cloud_ai_selftest.py.bak-20261230-175830`，覆盖前 diff 仅本次改动）：更新 `detect.py`（sha256 `5fc2b88d…`）/ `tools/cloud_ai_selftest.py`（`ee4e4ff7…`），`py_compile` 通过；板端 `cloud_ai_selftest.py`、`detect_lifecycle_selftest.py`、`plan_count_selftest.py` 全 ALL OK；部署前等 `TK-1230-49` 17:58 收尾（无执行中/已暂停/待执行，`tasks` 已完成 1 / 异常 20）；`backpack-agent` 重启后 active、`/api/detect/status` 200（`state=stopped`）、`/api/detect/tasks` 200（`model_1210_road_trash` / `model_1214_m_road_trash` / `model_1214_m_road_trash_gh` / `model_1221_m_door_open` = 0.6，其余 0.25）、`/api/cameras` 200；`robodog-device-client` / `backpack-relay` / `frpc` 全 active，客户端 17:59:10 `板端 Agent 事件流已连接`；平台设备 `在线待命`、心跳 17:59:34、`body_online=1`、`backpack_ok=1`；现场 `ctrl_source=1` 人工遥控为既有状态 |
| `0202222672400046`（`.236`，主用，仅板端热更） | 客户端未变（`274fbed5…`，云端未变 rev `1ba6d54c`）（板端：**标记视频 pre-roll 开头补录 + 画框按 `#track` 稳定排序**——抓帧线程提前到模型 spawn 前 + 第一轮不睡节拍；首包模型结果前 `_video_pre_roll` 先收原始帧（`pre_roll=True`，不受空帧降密），结果回来按同一时间戳原地合并（不重复占帧），预录帧结论条 `累计 0` 起；`LegCounter` 新目标按画面左→右/上→下分配编号、`boxes/tracks/视频框` 按 `track` 升序（z-order 固定）、编号只增不复用/出画不重排） | 2026-12-30 17:26~17:27 隧道 scp（`ssh -p 3002`，SN `0202222672400046`，单文件备份 `*.bak-20261230-1727`）：更新 `ai_video.py`（`1f5fb7de…`）/ `detect.py`（`95347ae7…`）/ `leg_count.py`（`13397acf…`）/ `tools/{leg_count,cloud_ai,detect_lifecycle}_selftest.py`；`py_compile` 通过，板端 `leg_count_selftest.py`（含 pre-roll 合并/开窗预录/编号稳定排序/累计 1→2）、`plan_count_selftest.py`、`cloud_ai_selftest.py`、`detect_lifecycle_selftest.py` 全 ALL OK；`backpack-agent` 重启后 active、`/api/detect/status` 200（`state=stopped`）、客户端 17:27:24 `板端 Agent 事件流已连接`；部署前 `tasks` 无执行中/已暂停/待执行（`TK-1230-49` 已结束） |
| `0202222672400046`（`.236`，主用，仅云端控制台） | 客户端 / 板端未变（`274fbed5`）（仅 `robodog-web` rev `1ba6d54c`：**航段目标占比过滤的最小/最大占比改为同一行两列**——`AiActionFields.vue` 把开关单独一行，`最小占比 %` / `最大占比 %` 拆为两个 `.field` 在 `.form-grid` 里并排；移动端本来就是 `.field-row` 两列） | 2026-12-30 15:12 发布：`./deploy/external-hz/push.sh --only robodog-web`（rev `1ba6d54c`，`DEPLOY_REV` 已更新；中台 / 业务后端 / mediamtx 未重启）；`business/web` `pnpm typecheck` 通过；重启后 `mediamtx` / `rust-admin-zentai` / `rust-admin-robodog` 全 active、`:3008` 与 `https://127.0.0.1:3443` HTTP 200、`/api/health` ok；线上 `routes-B7XSRKru.js` 已含「最小占比 %」 |
| `0202222672400046`（`.236`，主用，客户端 + 板端热更 + 云端 `robodog-server`/`robodog-web`） | `274fbed5`（commit `89957d11`：**航段 AI 识别目标占比过滤**——路线动作新增 `aiLegBoxRatioEnabled`（默认关）+ `aiLegMaxBoxRatio`（默认 1，0~1）；复用原死字段 `aiLegMinBoxRatio`（默认 0.02，0~0.95）作为下限；占比 = 画框面积 / 整帧面积，**存在性与数量任务都过滤**（板端 `detect.py::_filter_boxes_by_ratio` 在 `_emit` 出口统一丢框，counts / 证据图 / OSD / 航段计数器全用过滤后的框）；客户端 `HitTracker`、服务端 `DirectHitTracker`、板端三处同口径，`min > max` 自动互换、坐标缺失不拦；多模型航段按 `models[*]` 各自携带；Web + 移动端路线编辑器航段区新增「目标占比过滤」开关 + 最小/最大占比 % 输入，批量设置新增 `legBoxRatio` 组；板端新增环境变量 `DETECT_LEG_BOX_RATIO_ENABLED` / `DETECT_LEG_MAX_BOX_RATIO`）（云端 rev `89957d11`） | 2026-12-30 14:44~15:04 发布：云端 `./deploy/external-hz/push.sh --only robodog-server,robodog-web`（rev `89957d11`，`DEPLOY_REV` 已更新；中台 / mediamtx 未重启）；部署前 `tasks` 19 异常 + 1 待执行（TK-1229-48 窗口 09:30~10:10 已过）、无执行中/已暂停；重启后 `mediamtx` / `rust-admin-zentai` / `rust-admin-robodog` 全 active、`:3007`/`:3008` 与 `https://127.0.0.1:3443` HTTP 200、`/api/health` ok、线上 `routes-C6YR8k7I.js` 含「目标占比过滤」；隧道 `ssh -p 3002`（SN `0202222672400046`）：板端热更 `config.py`（`2bf7b848…`）/ `detect.py`（`b904d619…`）/ `agent.py`（`af62ead2…`）/ `tools/plan_count_selftest.py`（`b4d402fc…`），单文件备份 `*.bak-20261230-144517`，`py_compile` + 板端 `plan_count_selftest.py` ALL OK；客户端升级 `bin sha256 274fbed5…`（`GLIBC ≤ 2.35`，aarch64，`cargo zigbuild`），备份 `/opt/robodog/client/robodog-device-client.bak-20261230-150356`（旧 `6984dc33…`）；重启后 `robodog-device-client` / `backpack-agent` / `backpack-relay` / `frpc` 全 active、日志 `握手成功` / `本体连接就绪` / `板端 Agent 事件流已连接` / `设备注册成功: 0202222672400046（园区 13）`、`/api/detect/status` 200（`state=stopped`）；平台设备 `在线待命`、心跳 `15:04:24`；移动端未发（需另行打 APK） |
| `0202222672400046`（`.236`，主用，仅板端热更） | 客户端未变（`274fbed5…`，云端未变 rev `89957d11`）（板端：**标记视频「累计唯一目标」逐帧累加**——除底部固定结论条外，每帧追加 `· 累计 K`（`LegCounter.add_frame` 返回 `unique_total`（hit ≥ `min_hits`），`detect._leg_count_record` 传 `cumulative=`，`ai_video.add_frame` 存帧；`max` 口径不显示累计）；播放可见 1→2→…→6，末帧与最终 `foundCount` 一致） | 2026-12-30 15:38~15:39 隧道 scp（`ssh -p 3002`，SN `0202222672400046`，单文件备份 `*.bak-20261230-1538`）：更新 `leg_count.py` / `detect.py` / `ai_video.py` / `tools/leg_count_selftest.py`；`py_compile` + 板端 `leg_count_selftest.py`（含累计 1→2）/ `plan_count_selftest.py` ALL OK；`backpack-agent` 重启后 active、`/api/detect/status` 200（`state=stopped`）、客户端 `板端 Agent 事件流已连接`；部署前 `tasks` 无执行中/已暂停/待执行 |
| `0202222672400046`（`.236`，主用，仅板端热更） | 客户端未变（`274fbed5…`，云端未变 rev `89957d11`）（板端：**AI 标记视频底部加固定数量结论条**——逐帧标签的 `#track` / `3处` 是单帧同类框数 + 临时 track id，数字一直变且视频里看不到最终「检出 6 / 应检 10」（2026-12-30 `TK-1229-48` 现场）；`ai_video.py::_count_banner` 生成 `数量核对：检出 N / 应检 M · 一致|不一致（唯一目标）· 判 X 帧`（一致绿/不一致红/待确认灰），`evidence.save_frame(..., banner=)` 画底部通栏放大字条；详 `docs/agent-playbook.md`） | 2026-12-30 15:00~15:01 隧道 scp（`ssh -p 3002`，SN `0202222672400046`，单文件备份 `*.bak-20261230-1500`）：更新 `evidence.py`（sha256 `b53c548d…`）/ `ai_video.py`（`c08d79ac…`）/ `tools/{leg_count,plan_count,cloud_ai}_selftest.py`；`py_compile` 通过、板端 `leg_count_selftest.py` 与 `plan_count_selftest.py` ALL OK；`backpack-agent` 重启后 active、`/api/detect/status` 200（`state=stopped`、cloud 可用）、客户端 `板端 Agent 事件流已连接`；部署前 `tasks` 无执行中/已暂停/待执行 |
| `0202222672400046`（`.236`，主用，仅客户端） | `274fbed5…`（commit `80218f87`：**修复 AI 标记视频异步回传登录失败**——`upload_ai_video` 裸用 `reqwest::Client::builder()` 没带 `server.tls_ca` 钉的信任根，请求 `https://39.107.55.13:3443/api/auth/login` 直接 `error sending request`（默认根不认平台自签证书），改走 `tls::http_builder()`；`ai_video_jobs` 全部落 `failed`、观看页显示回传失败，回退文件消息又被 5min 去重窗口跳过） | 2026-12-30 14:54~14:55 隧道 scp（`ssh -p 3002`，SN `0202222672400046`，`cargo zigbuild` GLIBC ≤ 2.35），备份 `/opt/robodog/client/robodog-device-client.bak-20261230-1455*`（旧 `6984dc33…`）；部署前 `tasks` 无执行中/已暂停/待执行（`TK-1229-48` 14:49 已完成）；重启后 `robodog-device-client` / `backpack-agent` / `backpack-relay` / `frpc` 全 active、日志 `握手成功: client_id=3` / `本体连接就绪` / `板端 Agent 事件流已连接` / `设备注册成功: 0202222672400046（园区 13）`；`cargo test` / `cargo clippy --all-targets -- -D warnings` 通过；设备侧带 `--cacert /etc/robodog/platform.crt` 复测登录 200 + `POST /api/recordings/ingest` 200（重新上传 `TK-1229-48` 失败那条 `leg0-ai-cam1-20261230-144803-000.mp4`，`task_recordings` id=12，`ai_video_jobs` status `ready`） |
| `0202222672400046`（`.236`，主用，云端 `robodog-server`/`robodog-web`） | 客户端 / 板端未变（`aiLegNearFraction` 需新客户端 + 新板端才生效）（云端 rev `615756e1`：**航段近距离判定支持自定义范围（默认 1/3）**——路线动作新增 `aiLegNearFraction`（0.05~0.95，缺省/非法回落 `1/3`），客户端/服务端直连/板端同一口径：画框进入所选方位、占画面该轴比例即算近距；方位下拉去硬编码 `1/3`；Web + 移动端路线编辑器新增「近距范围 %」输入（默认 33 ≈ 1/3，批量设置 `legNear` 组一并覆盖）；`models[*].legNearFraction` 按模型下发；板端 `_norm_models` 保留各模型航段策略，新增环境变量 `DETECT_LEG_NEAR_FRACTION`） | 2026-12-30 09:55 发布：`./deploy/external-hz/push.sh --only robodog-server,robodog-web`（rev `615756e1`，`DEPLOY_REV` 已更新；中台 / mediamtx 未重启）；部署前 `tasks` 20 条全为异常、无执行中/已暂停/待执行；`server` `cargo test --lib ai_patrol` / `--test ai_client_mode` 49 通过、`client` `cargo test` / `clippy` 通过、`plan_count_selftest.py` ALL OK、`business/web` 与 `business/mobile` `pnpm typecheck` 通过；重启后三服务全 active、`:3007`/`:3008` 与 `https://127.0.0.1:3443` HTTP 200、`/api/health` ok、线上 `routes-B3QkfGhG.js` 含「近距范围」；设备 `0202222672400046` 在线待命（心跳 09:56:39、`body_online=1`、`backpack_ok=1`）；客户端 / 板端待现场升级 |
| `0202222672400046`（`.236`，主用，仅云端控制台） | 客户端未变（`2528d739`）（云端 `robodog-web` rev `d2bfc57c`：**批量设置 AI 识别回填已有动作**——`openBatchDialog` 打开时按当前目标里第一条 AI 动作回填（以前从工具栏打开是空默认 `checkType=exist`，批量「修改」会把已配好的计数 / 检查数量 / 告警条件静默覆盖成 `exist`，2026-12-29 现场航段计数丢失的原因）；批量弹窗里切换「航点动作 / 航段任务」时按新目标重新回填） | 2026-12-29 19:44 发布：`./deploy/external-hz/push.sh --only robodog-web`（rev `d2bfc57c`，`DEPLOY_REV` 已更新；中台 / 业务后端 / mediamtx 未重启）；部署前 `tasks` 2 已完成 / 18 异常、无执行中/已暂停/待执行；`business/web` `pnpm typecheck` 通过；重启后三服务全 active、`:3008` 与 `https://127.0.0.1:3443` HTTP 200、`/api/health` ok；线上资源 `routes-CcJ5xJc_.js` |
| `0202222672400046`（`.236`，主用，云端 `robodog-server`/`robodog-web`） | 客户端未变（`2528d739`，`dc84668d` 重复场景修复仍未发设备，隧道 3002 refused）（云端 `robodog-server` + `robodog-web` rev `b4d957ae`：**数量任务缺 `expectCount` 留痕 + 航段同场景 AI 动作拦截**——服务端 `settle_no_hit` 里 `checkType=count` 但没填检查数量不再静默无动作，写任务时间线说明；开窗日志打印每个模型 `checkType/expectCount/notifyWhenOk`（`fire-lane(Car)[count x1+notify]` 形式）；web / mobile 路线编辑器保存 AI 动作时拦截同一航段两个动作共用同一 `scene`（板端按场景去重、航段无切片时长只会跑第 1 个）；新增集成测试 `count_task_without_expect_count_writes_timeline_instead_of_alert`） | 2026-12-29 19:32 发布：`./deploy/external-hz/push.sh --only robodog-server,robodog-web`（rev `b4d957ae`，`DEPLOY_REV` 已更新；中台 / mediamtx 未重启）；部署前 `tasks` 2 已完成 / 18 异常、无执行中/已暂停/待执行；`cargo test --test ai_client_mode` 49 通过、`cargo clippy --all-targets -- -D warnings` 通过、`business/web` 与 `business/mobile` `pnpm typecheck` 通过；重启后 `mediamtx` / `rust-admin-zentai` / `rust-admin-robodog` 全 active、`:3008` 与 `https://127.0.0.1:3443` HTTP 200、`/api/health` ok；线上 routes 资源 `routes-C5TCNfcM.js` |
| `0202222672400046`（`.236`，主用，仅云端控制台） | 客户端未变（`2528d739`）（仅 `robodog-web`：设备抽屉手动遥控参考 `smart-cockpit.html` 重做驾驶舱布局——左侧实时视口 + 电量/控制源/位置/急停遥测条 + 独立安全联锁急停模块（急停触发横幅）；右侧控制仲裁（接管/释放 + 三列元信息 + 诊断提示 + 重连）、摇杆按反馈恢复原版（无雷达扫掠等新增动画，沿用原四向摇杆 + 速度档位 + 左右转向）、动作矩阵按姿态/运动与安全/灯光/模式/避障分组；摇杆深色底改站点浅色蓝青风格；底部新增链路/授权/安全状态栏 | 2026-12-29 10:11 首次发布、10:16 / 10:19 按反馈重发（摇杆恢复原版无动画；面板标题改为站点统一图标 + 中文短标题，去掉 `01 /` 与英文长前缀）：`./deploy/external-hz/push.sh --only robodog-web`（rev `8ce380d4`，`DEPLOY_REV` 已更新；中台 / 业务后端 / mediamtx 未重启）；部署前 `tasks` 19 条全为异常、无执行中/已暂停/待执行；部署后 `mediamtx` / `rust-admin-zentai` / `rust-admin-robodog` 全 active、`:3008` 与 `https://127.0.0.1:3443` HTTP 200、`/api/health` ok；线上 `devices-DnOlB5WF.js` 已含新控制台文案（`实时视口`），且已无 `CONTROL AUTHORITY` 旧标题与 `radar-sweep` 动画；`business/web` `pnpm typecheck` / `pnpm build` 通过；设备 `0202222672400046` 重启后 1s 重连注册（在线待命、`body_online=1`、心跳 `2026-12-29 10:19:31`，dogcam 等 7 路视频 publisher 全部 attach） |
| `0202222672400046`（`.236`，主用，客户端 + 云端 `robodog-server`/`robodog-web`） | `2528d739`（commit `32c3841a`：**AI 标记视频观看链接 + 异步回传**（客户端侧）——`ai_video` 先报 `state=uploading`（uploadId/大小/时长）换平台观看链接，再异步 multipart 上传 `POST /api/recordings/ingest`（`scope=ai_mark`、`meta.uploadId`），轮询 `plan_hit.evidence_video` 的等待逻辑改成先报 uploading 再异步回传；老 base64 `evidenceVideo` 路径保留作为回退 | 2026-12-29 09:41 隧道 scp（`ssh -p 3002`，SN `0202222672400046`，设备 09:38 重启上线后）升级客户端 `bin sha256 2528d739…`（`GLIBC ≤ 2.35`，aarch64，`cargo zigbuild`），备份 `/opt/robodog/client/robodog-device-client.bak-20261229-094130`（旧 `469dceea…`）；部署时 `tasks` 19 条全为异常、无执行中/已暂停/待执行；重启后 `robodog-device-client`（MainPID 5177）/ `backpack-agent` / `backpack-relay` / `frpc` 全 active、日志 `握手成功: client_id=3` / `本体连接就绪` / `板端 Agent 事件流已连接` / `设备注册成功: 0202222672400046（园区 13）`；平台设备 `在线待命`、心跳 09:41:41、`body_online=1`、`backpack_ok=1`；本体 `loc_status=210`（重定位失败）、`ctrl_source=1` 为升级前既有状态（需现场摆回位姿/重新定位，非本次引入） |
| `0202222672400046`（`.236`，主用，仅云端控制台） | 客户端未变（`469dceea`）（仅 `robodog-web`：设备抽屉手动遥控优化——急停按钮从右侧动作区底部移到左侧实时画面常驻栏（桌面端 sticky，滚动不消失）；动作按钮 2 列 6 行改 3 列 4 行、高度 38→34px，收紧接管条 / 诊断条 / 重连栏 / 摇杆区间距，常规桌面一屏看全动作与急停 | 2026-12-29 09:28 发布：`./deploy/external-hz/push.sh` 按需仅 `robodog-web`（rev `44769969`，`DEPLOY_REV` 已更新；中台 / 业务后端 / mediamtx 未重启）；部署前 `tasks` 19 条全为异常、无执行中/已暂停/待执行；重启后 `mediamtx` / `rust-admin-zentai` / `rust-admin-robodog` 全 active、`:3007` / `:3008` 与 `https://127.0.0.1:3443` HTTP 200、`/api/health` ok；线上 `devices-CwLF7bMy.css` 已含动作区 3 列规则；`business/web` `pnpm typecheck` / `pnpm build` 通过；设备 `0202222672400046` 离线（最后心跳 `2026-12-29 08:18:47`，既有状态） |
| `0202222672400046`（`.236`，主用，云端已发 / 客户端待发） | 现场客户端**尚未升级**（设备 08:02 起离线，隧道 3002 Connection refused），云端已上 `32c3841a`（**AI 标记视频改走观看链接 + 异步回传**：客户端 `ai_video` 先报 `state=uploading`（uploadId/大小/时长）换平台观看链接，再异步 multipart 上传 `POST /api/recordings/ingest`（`scope=ai_mark`、`meta.uploadId`）；服务端新增迁移 `061_ai_video_jobs.sql` + `alert_video_link`/`count_video_link`（企业微信推 markdown 观看链接）+ 公开路由 `GET /api/recordings/watch` / `/watch/status?vt=`（回传中显示已等待/预计剩余，ready 自动切 `<video>`，Range 流式，播放令牌 12h）+ 任务录像 `scope=ai_mark` 行；老客户端 base64 `evidenceVideo` 仍走原普通文件消息（兼容 + 小视频回退） | 2026-12-29 09:06 发布：`./deploy/external-hz/push.sh` 按需仅 `robodog-server` + `robodog-web`（rev `32c3841a`，`DEPLOY_REV` 已更新；中台 / mediamtx 未重启）；部署前 `tasks` 19 条全为异常、无执行中/已暂停/待执行；迁移 `061_ai_video_jobs.sql` 已应用、`ai_video_jobs` 表已建；重启后 `mediamtx` / `rust-admin-zentai` / `rust-admin-robodog` 全 active、`:3008` 与 `https://127.0.0.1:3443` HTTP 200、`/api/health` ok；线上 `tasks-DsPJ77Yq.js` sha256 与本地构建一致（`4d2e3145…`）；`/api/recordings/watch` 与 `/watch/status` 无令牌返回 401（路由已注册）；`business/server` / `business/client` `cargo test` 全绿；设备 `0202222672400046` 离线（最后心跳 `2026-12-29 08:02:00`、`backpack_ok=1`），隧道 `-p 3002` refused → 客户端 aarch64（`business/client/deploy/build-aarch64.sh`）待设备上线后再发；新链路需新客户端才生效（老客户端仍走 base64 文件消息） |
| `0202222672400046`（`.236`，主用，仅板端热更） | 客户端未变（`469dceea`，云端 `robodog-server` 未变 rev `169ee8f6`）（板端 commit `8ff72c1a`：**航段数量跨帧跟踪增强**——`leg_count.py` 同相机隔离 `DETECT_LEG_TRACK_SAME_CAM=1` + track 速度外推预测 `DETECT_LEG_TRACK_VELOCITY=1`（最多 3s、限速 1.5/s）抵消机器狗行进断轨 + `DETECT_LEG_TRACK_MIN_HITS` 命中确认（默认 1，本地 3fps 可设 2）+ 跨批同模型 track 编号只在 2× 门限内放宽不无条件合并；修 `last_ts=0.0` 被 falsy 当当前时间导致速度不更新；`snapshot` 增 `min_hits/same_cam/velocity/unconfirmed_tracks` 与 track `confirmed`；`detect.py`/`config.py` 透传新参数；`leg_count_selftest.py` 补同相机/速度预测/命中确认/跨批编号断言） | 2026-12-28 19:21~19:22 隧道 scp（`ssh -p 3002`，SN `0202222672400046`，单文件备份 `*.bak-20261228-192143`）：更新 `config.py`（sha256 `5c8be886…`）/ `detect.py`（`4416c887…`）/ `leg_count.py`（`7a75e5c8…`）/ `tools/leg_count_selftest.py`（`64d6b233…`）；`py_compile` 通过、板端 `leg_count_selftest.py` ALL OK；`backpack-agent` 重启后 active、`/api/detect/status` 200（`state=stopped`、cloud 可用），`robodog-device-client` / `backpack-relay` / `frpc` 全 active、客户端 19:22:05 板端 Agent 事件流已重新连接；云端 `rust-admin-zentai` / `rust-admin-robodog` / `mediamtx` 全 active；部署时无执行中/已暂停/待执行任务（`tasks` 19 条全为异常），设备 `在线待命`、心跳 `19:22:07`、`body_online=1`、`backpack_ok=1` |
| `0202222672400046`（`.236`，主用，客户端 + 板端热更 + 云端 `robodog-server`） | `469dceea`（**航段数量核对（本地/云端模型）收口后补取结论并按普通文件推送带框标记视频**：客户端 `window.rs::flush_count_result` 在 `close_session` 停识别后用板端 `GET /api/detect/jobs` 按 `plan_id+point_index+task+mtime` 认回本窗口 `result.json`，补发 `ai_alert`/`ai_count` + 证据图 + 轮询 `evidence_video` 报 `ai_video`（`EVIDENCE_VIDEO_WAIT` 30s→45s），本地模型与云端模型同链路；服务端 `ClosedWindow` 保留完整窗口状态 + `resolve_count_action` 允许被新航点顶替/已关窗的旧窗口收迟到数量结论；板端 `detect.py::list_jobs` 连 `result.<模型>.json` 一起列（不列 `result_<时间戳>.json`），`ai_video.py` 逐帧画框改最多 4 线程并行；回归 `client leg::stop_time_plan_result_reports_count_alert_and_marked_video` / `server ai_client_mode::late_leg_count_alert_after_replacement_is_still_recorded` / `python3 tools/leg_count_selftest.py`） | 2026-12-28 19:17~19:18 发布：云端 `./deploy/external-hz/push.sh --only robodog-server`（rev `169ee8f6`，`DEPLOY_REV` 已更新；中台 / 前端 / mediamtx 未重启）；部署前 `tasks` 19 条全为异常、无执行中/已暂停/待执行；重启后 `mediamtx` / `rust-admin-zentai` / `rust-admin-robodog` 全 active、`:3007` 与 `:3008` HTTP 200、`/api/health` ok。隧道 `ssh -p 3002`（SN `0202222672400046`）：客户端升级 `bin sha256 469dceea…`（`GLIBC ≤ 2.35`，aarch64，`cargo zigbuild`），备份 `/opt/robodog/client/robodog-device-client.bak-20261228-191715`（旧 `f2721656…`）；板端热更 `detect.py`（sha256 `8fe9c649…`）/ `ai_video.py`（`9790a7e2…`），单文件备份 `*.bak-20261228-191741`，`py_compile` + 板端 `leg_count_selftest.py` ALL OK；`robodog-device-client` / `backpack-agent` / `backpack-relay` / `frpc` 全 active、日志 `握手成功` / `本体连接就绪` / `设备注册成功: 0202222672400046（园区 13）`；`/api/detect/status` 200（`state=stopped`、cloud 可用）；平台设备 `在线待命`、心跳 `19:18:07`、`body_online=1`、`backpack_ok=1`；本体 `loc_status=210` 为既有状态 |
| --- | --- | --- | --- |
| `0202222672400046`（`.236`，主用，仅云端控制台） | 客户端未变（`edd40596`）（仅 `robodog-web`：**计划管理列表视图分页展示**——新增页码 / 每页条数（默认 20，可选 10/20/50/100）与跳页控件；搜索 / 状态 / 发布状态 / 类型 / 园区 / 设备筛选变化回到第一页；自动刷新或删除导致总数变少、页码越界自动退回末页；看板视图仍全量拉取 | 2026-12-28 14:03 发布：`./deploy/external-hz/push.sh --only robodog-web`（rev `1ef8ad56`，`DEPLOY_REV` 已更新；中台 / 业务后端 / mediamtx 未重启）；部署前 `tasks` 18 条全为异常、无执行中/已暂停/待执行；重启后 `mediamtx` / `rust-admin-zentai` / `rust-admin-robodog` 全 active、`:3008` 与 `https://127.0.0.1:3443` HTTP 200、`/api/health` ok；线上 `tasks-U5N3zV4U.js`；设备 `0202222672400046` 重启后重连（`在线待命`、`body_online=1`、心跳 `14:03:22`） |
| `0202222672400046`（`.236`，主用，仅云端控制台） | 客户端未变（`edd40596`）（仅 `robodog-web`：新建路线「复制自现有路线」提示改为信息图标 + 悬停气泡，原地图不可用时用 warn 图标提示） | 2026-12-28 11:30 发布：`./deploy/external-hz/push.sh` 按需仅 `robodog-web`（rev `fe3b0687`，`DEPLOY_REV` 已更新；中台 / 业务后端 / mediamtx 未重启）；部署前 `tasks` 18 条全为异常、无执行中/已暂停/待执行；重启后三服务全 active、`:3008` 与 `https://127.0.0.1:3443` HTTP 200、`/api/health` ok；线上 `routes-BEP_Gj_g.js`；设备 `0202222672400046` 重启后 2s 重连注册（7 路视频 publisher 全部 attach） |
| `0202222672400046`（`.236`，主用，仅云端控制台） | 客户端未变（`edd40596`）（仅 `robodog-web`：**新建路线支持复制现有路线**——新建路线弹窗新增「复制自现有路线」下拉，列表项新增复制按钮，深拷贝园区 / 区域 / 地图基线 / 航点 / 航段与动作，路线名自动加「副本」并默认草稿；换地图基线自动清空复制来的航点，原地图不可用时只复制基础信息并提示） | 2026-12-28 11:27 发布：`./deploy/external-hz/push.sh` 按需仅 `robodog-web`（rev `fa9777f9`，`DEPLOY_REV` 已更新；中台 / 业务后端 / mediamtx 未重启）；部署前 `tasks` 18 条全为异常、无执行中/已暂停/待执行；重启后 `mediamtx` / `rust-admin-zentai` / `rust-admin-robodog` 全 active、`:3008` 与 `https://127.0.0.1:3443` HTTP 200、`/api/health` ok；线上 `routes-CUztMxLo.js` 已含「复制自现有路线」；设备 `0202222672400046` 重启后 2s 重连注册（7 路视频 publisher 全部 attach） |
| 正式环境 | `root@39.107.55.13` · `/opt/hz/rust-admin` | 中台（`x-rust` + 前端）+ 业务平台（`robodog-ops-server` + 控制台） | `deploy/external-hz/push.sh` |
| 现场设备（**现主用**） | `root@192.168.41.236`（隧道 `ssh -p 3002`）· `/opt/robodog/client` | 设备客户端 `robodog-device-client`（aarch64，systemd）+ relay + Agent + 现场控制台 + frpc `:3002` | `business/client/deploy/build-aarch64.sh` + `scp`；`deploy/backpack-236-frpc/` |
| 现场设备（原主用） | `root@192.168.41.246`（隧道 `ssh -p 3006`）· `/opt/robodog/client` | 同一套（客户端 + relay + Agent + 现场控制台）+ frpc `:3006` | 同上；[`backpack-246.md`](backpack-246.md) |
| 现场设备（第三台） | `root@192.168.41.249` · `/opt/robodog/client` | 同一套（客户端 + relay + Agent + 现场控制台）+ frpc 隧道 `:3005` | 同上；部署记录 [`backpack-249.md`](backpack-249.md)、[`backpack-249-frpc/`](backpack-249-frpc/) |
| 现场设备（第四台） | `root@192.168.40.170` · `/opt/robodog/client` | 同一套（客户端 + relay + Agent + 现场控制台）+ frpc 隧道 `:3002`（与 `.236` 同端口，见 README） | 同上；部署记录 [`backpack-170.md`](backpack-170.md)、[`backpack-170-frpc/`](backpack-170-frpc/) |
| 现场设备（第五台） | `root@192.168.43.39` · `/opt/robodog/client` | 同一套（客户端 + relay + Agent + 现场控制台），**未装 frpc**（只有 Wi-Fi 出网） | 同上；部署记录 [`backpack-39.md`](backpack-39.md) |
| 开发机 | 本机（`192.168.41.227`） | 中台 3000 / 业务平台 3100 / 前端 5198 · 5273 | `backend/run.sh`、`cargo run`、`pnpm dev` |

地址细节见 [环境与地址](#环境与地址)，正式环境的历史踩坑见
[`external-hz/README.md`](external-hz/README.md)。

---

## 环境与地址

| 环境 | 中台 | 业务平台 / 设备网关 | 备注 |
| --- | --- | --- | --- |
| **正式** | <http://39.107.55.13:3007> | <http://39.107.55.13:3008> · `ws://39.107.55.13:3008/ws/device` | 前端由 Rust 进程托管，**无 nginx、无 Redis**；3000 被本机 frps 占用所以中台用 3005 |
| **开发** | <http://127.0.0.1:3000>（前端 vite 5198 / 8848） | <http://127.0.0.1:3100>（前端 vite 5273） | `business/server/server.toml` 的 `[zentai]` 指向 `127.0.0.1:3000` |
| **现场内网** | 视部署而定，如 `ws://192.168.41.10:3000` | 设备客户端连 `ws://39.107.55.13:3008`（正式） | 机器狗本体 `192.168.234.234:10010`、文件服务 `:12000`、RTSP `192.168.234.1:8554` |

现场设备机 `192.168.41.246` 跑的是设备客户端，它再连机器狗本体：

```text
192.168.41.246 (aarch64 Ubuntu 22.04, systemd: robodog-device-client)
   ├─ ws://39.107.55.13:3008/ws/device   业务平台（正式环境外网）
   └─ ws://192.168.234.234:10010        机器狗本体（control + bulkdata）
```

设备编号不用配：客户端启动时读本体 SN 分区 `/dev/mmcblk0p5`（现场实测 `0202222672400230`）。

**第二台 `192.168.41.236`**（2026-12-02 装，SN `0202222672400046`）与 `.246` 同型号、同镜像，跑同一套服务，
差异只有两处：

- 外网运维隧道走 **`3002`**（`ssh -p 3002 root@39.107.55.13`，见
  [`backpack-236-frpc/README.md`](backpack-236-frpc/README.md)；`.246` 是 `3006`）。两台
  hostname 都叫 `ubuntu-arm64`，靠端口和 `wlp4s0` 的 IP 区分。
- ⚠️ 这台的**狗体软件比现场那台老**（`robots_dog_msgs 0.8.0` + `robot-alg-manager 0.2.6-r4`，
  control 通道只发 topic 信封 `{"head":{"type":"app_sub_topic",...}}`），而客户端要求数字
  信封（首帧 `1201`、之后 5009/1315…）。所以装完之后 `robodog-device-client` 会一直重试
  `连接智航本体失败: invalid type: string "app_sub_topic", expected u32` 并退出重启——
  **板端/平台侧都已就绪，等本体升级到 `robots_dog_msgs 0.9.8` + 配套 alg-manager 即可自动绑上**，
  不需要改任何配置。
  → **2026-12-07 复核：这台的本体已经升级好了**，客户端正常收到 5009、能读到本机上 4 张地图、
  已 `设备注册成功: 0202222672400046`（平台上是「未绑定园区」，图先入库为设备地图）。详见下面
  [「按 SN 认机器 / 隧道实测」](#按-sn-认机器--隧道实测2026-12-07)。

**第三台 `192.168.41.249`**（2026-12-03 装，SN `0202222672400242`）同一套服务，板端全部就绪
（六路视频、AI、中继、现场入口 `:8080`），外网隧道走 **`3005`**
（`ssh -p 3005 root@39.107.55.13`）；它的狗体软件与 `.236` 同批老版本
（`robots_dog_msgs 0.8.0`），同样要等本体升级到 `0.9.8` 才会在平台上出现。
细节见 [`backpack-249.md`](backpack-249.md)、[`backpack-249-frpc/README.md`](backpack-249-frpc/README.md)。

**第四台 `192.168.40.170`**（2026-12-03 装，SN `0202222672400239`）同一套服务，板端全部就绪
（六路视频、AI、中继、现场入口 `:8080`），外网隧道走 **`3002`**（与 `.236` 同端口，两台同时在线只有一台能占住）。
它的狗体软件与 `.236` / `.249` 同批老版本（`robots_dog_msgs 0.8.0`），同样要等本体升级到 `0.9.8`
才会在平台上出现。⚠️ 这台装机时还踩到「eth0 默认路由没 metric、抢走全部出网流量」（公网全断，
Wi-Fi 却是好的），已按 `.246` 口径改成 `metric: 1000`；且**这台 4G 没有 SIM，出网只有 Wi-Fi**。
细节见 [`backpack-170.md`](backpack-170.md)、[`backpack-170-frpc/README.md`](backpack-170-frpc/README.md)。

**第五台 `192.168.43.39`**（2026-12-09 装，SN `0202222672400005`）同一套服务，板端全部就绪
（四路 USB + 红外、AI 识别实测 4.9fps、中继 7 个房间已连上平台 `bp:0202222672400005:*`、
现场入口 `:8080`），**没有装 frpc 隧道**：这台 4G 模块在但没有 4G 默认路由，出网只有 Wi-Fi
（装的时候 22 端口多次 `connect timeout`，远程操作要带重试）。装完时**本体离线**
（`192.168.234.234:10010` / `192.168.234.1:8554` 都 `No route to host`），所以客户端在
12 次重试后重启循环、平台上暂时看不到这台设备；狗体上线后无需改配置。
细节见 [`backpack-39.md`](backpack-39.md)。

### 按 SN 认机器 / 隧道实测（2026-12-07）

四台背包机的 `hostname` 全是 `ubuntu-arm64`、`client.toml` 也一模一样，**从隧道登进去先读 SN 分区
再动手**（`sudo cat /dev/mmcblk0p5 | strings | head -1`）：

| SN | 哪台 | 隧道 | 2026-12-07 实测 |
| --- | --- | --- | --- |
| `0202222672400230` | `.246`（原主用，2026-12-07 起主力换到 `.236`） | `3006` | refused（隧道未建立） |
| `0202222672400046` | `.236`（**现主用**） | `3002` | **在线，3002 现在占着的是这台** |
| `0202222672400242` | `.249`（第三台） | `3005` | refused（隧道未建立） |
| `0202222672400239` | `.170`（第四台） | `3002`（与 `.236` 抢端口） | 未在线（3002 上是 `.236`） |
| `0202222672400005` | `.39`（第五台，`192.168.43.39`） | 无（未装 frpc） | 只能内网直连（Wi-Fi 单出口） |

登录（frps 没配 `auth.token`，**只走 key，别在隧道里发明文密码**）：

```bash
ssh -o StrictHostKeyChecking=accept-new -p 3002 root@39.107.55.13   # 首次
ssh -p 3002 root@39.107.55.13                                        # 之后
scp -P 3002 <本地文件> root@39.107.55.13:/tmp/
```

**客户端版本台账**（升级后按 `sha256sum /opt/robodog/client/robodog-device-client` 核对；
发布包在中台 `<upload_dir>/releases/`，设备页「发布包 → 升级」（包名含 `client`，按包名自动走 `install-client`）即可下发）：

| SN | 客户端 | 升级时间 / 状态 |
| --- | --- | --- |
| `0202222672400046`（`.236`，主用，仅客户端） | `6984dc33…`（**同一节点多个 AI 动作共用场景不能并行**：2026-12-29 广汇二期 P2「垃圾溢出」两个动作都用 `fire-lane`（hybrid/cam0/Car + cloud/cam1/未规范停车），板端 `_norm_models` / `_plan_set` 按场景名去重吃掉第二个，客户端两条 consume 又都按 `task=fire-lane` 收到同一批事件，同一 Car 检出被按 actionIndex 0/1 报两次（AL-3029 / AL-3030 同图同文、WO-1229-1224 / 1225）；`run_window` 检测到重复 scene 强制走切片降级（一次只给板端一个模型，按引擎 / 相机 / 类别依次 `config`），航段重复场景只跑第 1 个并写时间线；回归 `client ai_patrol::agent_flow::actions_sharing_one_scene_run_one_after_another`） | 2026-12-29 16:19 隧道 scp（`ssh -p 3002`，SN `0202222672400046`，`cargo zigbuild` GLIBC ≤ 2.35），备份 `/opt/robodog/client/robodog-device-client.bak-20261229-161906`（旧 `2528d739…`）；部署前 `TK-1229-48` 执行中，等 16:19 结束且无执行中 / 已暂停 / 待执行后才重启（`tasks` 已完成 1 / 异常 19）；重启后 `robodog-device-client` / `backpack-agent` / `backpack-relay` 全 active、`握手成功: client_id=3` / `bulkdata 绑定成功` / `本体连接就绪` / `板端 Agent 事件流已连接` / `设备注册成功: 0202222672400046（园区 13）`；16:20:15 心跳落库「在线待命」、`body_online=1`、`loc_status=100`、`backpack_ok=1`；云端未改动 |
| `0202222672400046`（`.236`，主用，仅云端 `robodog-server`） | 客户端未变（`f2721656`）（**设备状态变更同步中台台账**：业务平台新增 `zentai::try_sync_device_by_code`，在断连 / 心跳看门狗 / `刷新状态` / `mark_offline_if_online` / 任务下发 / 任务进度起止、暂停、异常 / 卡单看门狗 / 指令切状态改完 `devices.status` 后补推中台 `dog_device`；回归 `server tests/device_status_sync.rs` 4 条） | 2026-12-28 17:33 发布：`./deploy/external-hz/push.sh` 按需仅 `robodog-server`（rev `54515832`，`DEPLOY_REV` 已更新；中台 / 业务前端 / mediamtx 未重启）；部署时 `tasks` 19 条全为异常，无执行中 / 已暂停 / 待执行；重启后三服务 active、`:3008` / `https://127.0.0.1:3443` HTTP 200、`/api/health` ok；设备 `0202222672400046` 1s 重连注册并推中台、7 路视频 publisher 全部 attach；中台 `dog_device` 与业务 `devices` 状态逐台核对一致（历史漂移的 `0202222672400239` 已手工补推为「离线」） |
| `0202222672400046`（`.236`，主用，仅客户端） | `f2721656`（**规划类失败不再被写成「定位失效」**：2026-12-28 16:53 `TK-1228-47` P35 终点被障碍物占 → 每 5s 刷 `13380/13377 无有效绕障轨迹`，~2 分钟后 `13455/13452 等待超时` abort；同 120s 窗口里擦了 `13381 定位延迟` 噪声使 `describe_terminal_failure` 把它写成「定位失效」→ `failureKind=localization` → 走计划级定位重试（1/1 用完就停），P35 配的「跳过继续」永远轮不到。现在 `PLANNING_FAULT_CODES` 补 `13380/13452/13455`，`route::failure::describe_terminal_failure` 两类同在窗口时按条数取多、平手取规划类，写「航点进不去：…（不带「定位」/定位码值）」走航点 onFail；回归 `client zhpro::route::tests::a_blocked_target_is_never_reported_as_a_localization_failure` / `a_mid_route_stall_needs_a_next_point_time_and_planning_faults`） | 2026-12-28 17:01 隧道 scp（`ssh -p 3002`，SN `0202222672400046`）升级客户端 `bin sha256 f2721656…`（`GLIBC ≤ 2.35`，aarch64，`cargo zigbuild`），备份 `/opt/robodog/client/robodog-device-client.bak-20261228-170130`（旧 `edd40596…`）；部署时无执行中/已暂停/待执行任务（`tasks` 19 条全为异常）；重启后 `robodog-device-client` / `backpack-agent` / `backpack-relay` / `frpc` 全 active、`握手成功: client_id=3` / `本体连接就绪` / `板端 Agent 事件流已连接` / `设备注册成功: 0202222672400046（园区 13）`；云端 `rust-admin-robodog` / `rust-admin-zentai` / `mediamtx` 全 active（云端未改动、未重启）；心跳 17:01:51 落库、平台「在线待命」、`body_online=1`、`loc=100`、`backpack_ok=1`（`TK-1228-47` 仍异常待人工「从 P35 继续」；P35 点位被障碍物占，需挪点到净空 ≥0.5 m 或清障） |
| `0202222672400046`（`.236`，主用，仅云端控制台） | 客户端未变（`edd40596`）（仅 `robodog-web`：**「班次设置」表单的时间与行顺序改下拉**——开始时间 / 结束时间由 `type="time"` 改 30 分钟一档下拉（00:00~23:30，旧值不在档位时自动补进选项），行顺序由数字输入改 1~10 下拉（已有更大值自动补进） | 2026-12-28 11:19 发布：`./deploy/external-hz/push.sh` 按需仅 `robodog-web`（rev `23a7a2d9`，`DEPLOY_REV` 未变；中台 / 业务后端 / mediamtx 未重启，`MANIFEST` 只有 `robodog-web` + 安装脚本 meta）；部署前 `tasks` 18 条全为异常、无执行中/已暂停/待执行；重启后 `mediamtx` / `rust-admin-zentai` / `rust-admin-robodog` 全 active、`:3008` 与 `https://127.0.0.1:3443` HTTP 200、`/api/health` ok；线上 `schedules-D_nbwqFg.js` sha256 与本地构建一致（`78e7bc5c…`）；设备 `0202222672400046` 重启后 1s 重连注册（7 路视频 publisher 全部 attach） |
| `0202222672400046`（`.236`，主用，客户端 + 云端 `robodog-server`/`robodog-web`） | `edd40596`（**下发计划前背包服务门禁**：客户端 30s 探一次板端 `GET /api/cameras`，随心跳新增 `backpackOk` / `backpackError`（`core/backpack.rs`，runtime 启探针）；服务端迁移 `060_device_backpack_health.sql` 落 `devices.backpack_ok/backpack_error/backpack_at`，心跳更新；`dispatch::backpack_required_actions` 按本次真下发的 `routeData`（验收过滤/跳过点剔除后）+ 计划级灯光判「AI 识别/拍照/录像/语音播报/红外测温/灯光」；`dispatch::backpack_block_reason` 在快照新鲜（5min）且报过异常时拦截：人工 400 + 原因，建计划即下发只留时间线并保持待执行，自动下发/补发跳过；纯导航不拦，老客户端/过期/sim 放行；回归 `tests/backpack_gate.rs`、`dispatch::tests::backpack_*`、`client core::backpack::tests::*`） | 2026-12-28 10:21~10:23 发布：云端 `./deploy/external-hz/push.sh` 按需仅 `robodog-server` + `robodog-web`（rev `23a7a2d9`，`DEPLOY_REV` 已更新，中台 / mediamtx 未重启；迁移 `060` 已应用）；部署前无执行中/已暂停/待执行任务；重启后 `mediamtx` / `rust-admin-zentai` / `rust-admin-robodog` 全 active、`:3008` 与 `https://127.0.0.1:3443` HTTP 200、`/api/health` ok；隧道 `-p 3002`（SN `0202222672400046`）升级客户端 `bin sha256 edd40596…`（`GLIBC ≤ 2.35`，aarch64，`cargo zigbuild`），备份 `/opt/robodog/client/robodog-device-client.bak-20261228-102237`（旧 `abd7b383…`）；`robodog-device-client` / `backpack-relay` 全 active、新客户端日志「背包服务健康探针已启用」/「设备注册成功: 0202222672400046（园区 13）」；心跳已落库并验证 `backpack_ok=0`、`backpack_error=请求失败…127.0.0.1:8000/api/cameras`、`backpack_at=2026-12-28 10:23:13`（⚠️ `.236` 的 `backpack-agent` 10:01 被现场停成 inactive，非本次操作；恢复 `systemctl start backpack-agent` 后心跳会自动转 `backpack_ok=1`，当前含动作计划会按新门禁被拦下并给出原因）；本体 `loc=210` 与现场人工驾驶（`ctrl_source=1` / `motion=walk`）为既有状态 |
| `0202222672400046`（`.236`，主用，板端热更） | 客户端未变（`abd7b383`）（板端云端提示词交代取景几何：`cloud_ai.build_prompt` 的 `perspective_rule` 开头补「固定低机位广角相机拍的画面（离地低、近似平视、存在广角畸变，只能看到单视角、看不到被遮挡部分）」，**只写相机几何、不写「机器狗视角」**；`cloud_ai_selftest` 加断言「含低机位/单视角且不含机器狗」；同步 `business/backpack_dashboard/AGENTS.md` 与 `docs/agent-playbook.md` 提准口径） | 2026-12-28 09:58 隧道 scp（`ssh -p 3002`，SN `0202222672400046`，单文件备份 `.bak-20261228-0958`）：更新 `cloud_ai.py`（sha256 `60b22d37…`）/ `tools/cloud_ai_selftest.py`（`ca5152f1…`），覆盖前 diff 确认板端只差本次改动；`py_compile` 通过、板端 `cloud_ai_selftest.py` ALL OK；`backpack-agent` 重启后 active、`/api/detect/status` 200（`state=stopped`、`cloud.available=true`、`plans=[]`），客户端 09:58:52 `板端 Agent 事件流已连接`；`robodog-device-client` / `backpack-relay` / `frpc` 全 active；部署前无执行中/已暂停任务（`tasks` 18 条全为异常、0 待执行），本体 `loc=210` 为既有状态 |
| `0202222672400046`（`.236`，主用，板端热更） | 客户端未变（`abd7b383`）（板端 commit `a5c21927`：**停车规范类标签结构化 evidence 门禁**——新增 `parking_gate.py`，云端提示词要求停车类标签每条检出带 `evidence`（完整车位/侧边线/前端线/压线/占道/在车位内），`detect.py::_emit` 按保守规则裁决（无 evidence / 透视倾斜 / 只有前端 T 标 → 无法举证不保留）；`DETECT_PARKING_GATE` 默认 `shadow` 只写 `kind=parking_gate` 日志不丢框，设 `1` 才强制过滤；补 `cloud_ai_selftest.py` 第 12/13 组回归） | 2026-12-27 13:56 隧道 scp（`ssh -p 3002`，SN `0202222672400046`，备份单文件 `.bak-20261227-135623`）：更新 `cloud_ai.py` / `detect.py` / `config.py` / `parking_gate.py` / `tools/cloud_ai_selftest.py`，sha256 与本地一致；`py_compile` 通过、板端 `cloud_ai_selftest.py`（含停车 evidence 门禁断言）与 `plan_count_selftest.py` ALL OK；`DETECT_PARKING_GATE=shadow mode=shadow`；重启 `backpack-agent` 后 active、`/api/detect/status` 200（`state=stopped`、`cloud.available=true`、`plans=[]`）、客户端事件流 13:56:50 重连成功；`robodog-device-client` / `backpack-relay` / `frpc` 全 active；部署时无执行中/已暂停/待执行任务（`tasks` 仅已完成 1 / 异常 20），本体 `loc=210 Relocalization failed` 为既有状态 |
| `0202222672400046`（`.236`，主用，客户端 + 云端） | `abd7b383`（**数量核对带框标记视频按普通文件推送企业微信**：板端 `ai_video.py` 编码器按 `ffmpeg -encoders` 探测（无 libx264 时用 `h264_rkmpp`，修 `Unrecognized option 'preset'` 导致视频从来没生成）；客户端轮询 `plan_hit.evidence_video`（≤20MB、校验 MP4 头）补报 `ai_video`；服务端 `upload_media?type=file` → `msgtype=file` 补发（群机器人没有 video 消息类型），新增设置 `wecom_alert_video`（默认开）；回归 `tests/alert_video.rs` / client `evidence_video_polls_for_rendered_mp4_and_validates`） | 2026-12-25 18:09 发布：`./deploy/external-hz/push.sh --only robodog-server,robodog-web`（rev `eab738a1`，`DEPLOY_REV` 已更新；部署时无执行中/已暂停任务）；重启后 `mediamtx` / `rust-admin-zentai` / `rust-admin-robodog` 全 active、`:3008` 与 `https://127.0.0.1:3443` HTTP 200、`/api/health` ok、`settings.wecom_alert_video=true` 已播种；18:10 隧道 `-p 3002` 升级客户端 `bin sha256 abd7b383…`（`GLIBC ≤ 2.35`，aarch64，`cargo zigbuild`），备份 `/opt/robodog/client/robodog-device-client.bak-20261225-1810`（旧 `9c937f5a…`）；`robodog-device-client` / `backpack-agent` / `backpack-relay` / `frpc` 全 active、`设备注册成功: 0202222672400046（园区 16）`；板端 `ai_video.py` / `tools/leg_count_selftest.py` 17:50 已热更（见上一行），现场本体 `loc=210` + 软件急停为既有状态（需现场摆回位姿/解除急停） |
| `0202222672400046`（`.236`，主用，板端热更） | 客户端未变（`9c937f5a`）（板端 `ai_video.py`：**带框标记视频编码器按 `ffmpeg -encoders` 探测**（`libx264`→`h264_rkmpp`→`h264_v4l2m2m`→`mpeg4`），只有 libx264 才带 `-preset/-crf`；板端 ffmpeg（Rockchip 定制）**没有 libx264**，原先写死 `-c:v libx264 -preset veryfast` 每段都 exit 8 `Unrecognized option 'preset'`，`RECORD_DIR/<plan>/leg*-ai-*.mp4` 从未生成，数量核对告警只剩证据图；`tools/leg_count_selftest.py` 补「非 libx264 不带 -preset/-crf」断言） | 2026-12-25 17:50 隧道 scp（`ssh -p 3002`，SN `0202222672400046`）：`ai_video.py` md5 变更（单文件备份 `.bak-20261225-1755`）、`tools/leg_count_selftest.py`（备份 `.bak-20261225-1752`）；`py_compile` 通过、板端 `leg_count_selftest.py` ALL OK（`[ai_video] 标记视频已生成 … 帧=4 时长=3.0s`，ffprobe `codec_name=h264 640x360`）；`backpack-agent` 重启后 active、`/api/detect/status` 200，设备在线待命，升级时无执行中任务 |
| `0202222672400046`（`.236`，云端已发 / 现场待发） | 现场客户端与板端**尚未装上**（发布时设备离线、隧道 3002/3006/3005 全部 Connection refused，最后心跳 11:42）；已备好 aarch64 二进制（`sha256 9c937f5a…`，GLIBC ≤ 2.35）与中台发布包 | 2026-12-25 11:56 云端 `./deploy/external-hz/push.sh --only robodog-server,robodog-web`（rev `065bf1bf`，`DEPLOY_REV` 已更新；中台 / mediamtx 未重启）；部署时无执行中/已暂停任务（异常 16 / 待执行 4）；重启后三服务 active、`:3008` / `https://127.0.0.1:3443` HTTP 200、`/api/health` ok，线上 `index-BpBOX9Vm.js`。内容：云端 AI 提准（标签说明放宽 500 字 + 前端开放内置类别判定说明、提示词反例边界与 `temperature=0`、火焰版本别名归一去重、`fire-lane` 重叠占用门禁默认开、`synthetic` 占位框三层过滤、纯 `cloud` 数量采样取中位数帧、`hybrid` 可选漏报兜底 `DASHSCOPE_HYBRID_RECALL_INTERVAL_SECS`）。已上传中台 `releases/` 同名备份包。14:13 设备上线后经隧道 `-p 3002` 核实：现场客户端已被更新为本次新编译版本（运行进程 `/proc/<MainPID>/exe` sha256 = `9c937f5a…`，无需再装）；14:15 板端热更 `config.py` / `cloud_ai.py` / `detect.py` / `tools/cloud_ai_selftest.py`（单文件备份 `.bak-20261225-141520`），板端 `py_compile` + `cloud_ai_selftest.py`（含第 11 组提准断言）全 ALL OK；`backpack-agent` 重启后 active、`/api/detect/status` 200（`state=stopped`、`cloud.available=true`）、`/api/cameras` 200，客户端 14:16:07 `板端 Agent 事件流已连接`，`robodog-device-client` / `backpack-relay` / `frpc` 全 active，升级全程无执行中/已暂停任务（本体 `loc=210` 为升级前既有状态，需现场重新定位） |「时序卡之外」剩余高度并 `overflow:hidden` 去滚动条，工具条/底栏 `flex:none` 原位不动，`svg` 铺满剩余槽位按 800:460 等比缩放（左右 letterbox 留白不裁切），留白区点击不加点；≤900px 恢复文档流） | 2026-12-25 09:26 发布：`./deploy/external-hz/push.sh --only robodog-web`（rev `05bf15a9`，`DEPLOY_REV` 已更新；中台 / 业务后端 / mediamtx 未重启）；部署时无执行中 / 已暂停任务（异常 17 / 待执行 3）；发布后三服务全 active、`:3008` 与 `https://127.0.0.1:3443` HTTP 200、`/api/health` ok、线上 `index-BdUWTBit.css` 已含新 `.rt-canvas>svg` 规则；首版只写 `max-height` 导致 svg 绝对定位脱流后画布塌成 0px，随即修复为 `.rt-col-main` 写死 `height:var(--rt-col-max)`（时序展开体限高 `min(36vh,320px)`）并以 `0f2bb751` 重发 `robodog-web`，Playwright 实测 1440×900 画布 890×480、卡片无溢出 |
| `0202222672400046`（`.236`，主用，板端热更） | 客户端未变（`0a5500cf`）（板端 `config.py`：`DASHSCOPE_MAX_TOKENS` 1024→**1536**（单帧多目标长 reason 1024 也会截断）、`DASHSCOPE_TIMEOUT_SECS` 30→**45**（2048 token ≈ 28s，30s 会贴超时）；多帧仍 `+768*(帧数-1)`；selftest 加 token 预算断言） | 2026-12-25 16:53 隧道 scp（`ssh -p 3002`，SN `0202222672400046`）：`config.py` md5 `7ac09617…` / `tools/cloud_ai_selftest.py` `78b3aa11…`（单文件备份 `.bak-20261225-1653xx`），`py_compile` + 板端 `cloud_ai_selftest.py` ALL OK；`backpack-agent` 重启后 active、实测 `MAX_TOKENS=1536 TIMEOUT=45.0`、`/api/detect/status` 200（`state=stopped`、`cloud.available=true`）；升级时无执行中/已暂停任务 |
| `0202222672400046`（`.236`，主用，板端热更） | 客户端未变（`0a5500cf`）（板端补丁：**云端输出被 max_tokens 截断 / JSON 解析失败置 `cloud_error`**（2026-12-25 16:41:55 航段 2→3：模型回 8+ 辆 Car，3 帧 2048 token 截断成非法 JSON → 静默 0 框冒充「未检出」）；多帧每帧 token 预算 `+768*(帧数-1)`、多帧提示词每条框 `reason` 限 20 字（顶层 `judge_reason` 仍完整）；日志补 `finish_reason/content_chars/parse_ok`；selftest 写日志/事件改临时文件，不再污染正式 `cloud_ai_log.jsonl` / `detect_events.jsonl`） | 2026-12-25 16:49 隧道 scp（`ssh -p 3002`，SN `0202222672400046`）：板端 `cloud_ai.py` md5 `1fe08d05…` / `tools/cloud_ai_selftest.py` `ade01604…`（单文件备份 `.bak-20261225-1649xx`），`py_compile` + 板端 `cloud_ai_selftest.py` / `plan_count_selftest.py` 全 ALL OK；`backpack-agent` 重启后 active、`/api/detect/status` 200（`state=stopped`、`cloud.available=true`）；升级时无执行中/已暂停任务 |
| `0202222672400046`（`.236`，主用，客户端 + 云端 `robodog-server`） | `0a5500cf`（**航段速度优先于路线默认速度**：`legs[i].speed` / `returnLeg.speed` 配了就以航段速度为准，没配 / <=0 才退回 `speedLimit`（= `routes.default_speed`）；导航模式按到达速度变化处切段、每段 5000 `speed_limit.vx` 与段预算用该段航速，返程段用 `returnLeg.speed`；巡检 `kind=4` 整任务一个速度取已配航段最慢段（`patrol_speed()`）；平台时长估算 `domain::geo::route_metrics` 同口径按段计；回归 `route::tests::leg_speed_overrides_global_speed_limit` / `navigation_segments_break_at_speed_changes`、`task::dispatch::tests::leg_speeds_take_priority_over_global_speed_limit`、`server domain::geo::tests::duration_uses_leg_speeds_over_default_speed`） | 2026-12-24 17:53~17:54 发布：云端 `./deploy/external-hz/push.sh` 按需仅 `robodog-server`（rev `4ccdd4ae`，`DEPLOY_REV` 已更新；中台 / 业务平台前端 / mediamtx 未重启）；部署时无执行中 / 已暂停任务（异常 17 / 待执行 3）；重启后 `mediamtx` / `rust-admin-zentai` / `rust-admin-robodog` 全 active、`:3008` 与 `https://127.0.0.1:3443` HTTP 200、`/api/health` ok；设备 `0202222672400046` 重启后 1s 重连（7 路视频 publisher 全部 attach）。隧道 scp（`ssh -p 3002`，SN `0202222672400046`）升级 `.236` 客户端 `bin sha256 0a5500cf…`（`GLIBC ≤ 2.35`，`aarch64`，`cargo zigbuild`），备份 `/opt/robodog/client/robodog-device-client.bak-20261224-175440`（旧 `0b0a1a6b…`）；`robodog-device-client` / `backpack-agent` / `backpack-relay` 全 active、`握手成功` / `本体连接就绪` / `设备注册成功: 0202222672400046（园区 16）`、云端 17:54:40 重新 `device registered` 并心跳同步；本体 `loc=210` 为既有状态（需现场重新定位，非本次引入） |
| `0202222672400046`（`.236`，主用，客户端 + 板端热更） | `0b0a1a6b`（航段多 AI 识别客户端侧：航段窗口一窗多模型（`ai_start.models`，并行板端一次 `start` 起全部模型、每模型一条 SSE、逐模型 flush）；老板端只跑第 1 个并 `ai_end.models=1`；`ai_point` 上报 `agentMultiModel`；`AiModel` 支持按模型携带 `legNearZone/legAlertInterval/legMinBoxRatio`；板端 `detect.py::_plan_set` 按 `models[*]` 取各自航段策略，`plan_count_selftest.py` 补多模型航段策略校验） | 2026-12-24 16:58~16:59 隧道 scp（`ssh -p 3002`，SN `0202222672400046`）：客户端 `bin sha256 0b0a1a6b9880…`（`GLIBC ≤ 2.35`，`aarch64`，`cargo zigbuild`），备份 `robodog-device-client.bak-20261224-165849`（旧 `8b83f50d…`）；板端 `detect.py` md5 `847cad0c…`、`tools/plan_count_selftest.py` md5 `996089d5…`（单文件备份 `.bak-20261224-165930`），`py_compile` 通过、板端 `plan_count_selftest.py` ALL OK；`robodog-device-client` / `backpack-agent` / `backpack-relay` 全 active、`设备注册成功: 0202222672400046（园区 16）`、`/api/detect/status` 200（`state=stopped`、cloud 可用）、`/api/detect/tasks` count=14 ready=14、Agent 事件流重连成功（16:59:55）；升级时无执行中/已暂停任务（异常 17 / 待执行 3）；升级后 16:59:46 平台下发 `TK-1209-36`（他人触发，非本次部署，正在定位载图） |
| `0202222672400046`（`.236`，主用，仅云端） | 客户端未变（`8b83f50d`，现场 09:23 由他人升级，非本次）（云端 `robodog-server` + `robodog-web`：**航段支持多个「AI 识别」动作**——编辑器放开「一段只能配一个」的保存校验 / 批量追加限制；服务端按 `ai_point.agentMultiModel` 决定下发整段全部模型还是只第 1 个（老板端跳过的动作写 `task_events`）；`ai_end.models` = 实际跑了几个模型，没跑的动作不结算成「未检出 / 数量不一致」；客户端航段窗口支持一窗多模型（并行板端一次 `start` 带全部 `models`、每模型一条 SSE、逐模型 flush）与按模型航段策略；板端 `detect.py::_plan_set` 按 `models[*]` 取各自航段策略；回归见 `docs/agent-playbook.md`、`business/docs/ai-parallel.md`、`business/docs/official-app-parity.md` §5.7） | 2026-12-24 16:55 发布：`./deploy/external-hz/push.sh` 按需仅 `robodog-server` + `robodog-web`（rev `0b3a57d0`，`DEPLOY_REV` 已更新；中台 / mediamtx 未重启）；部署时无执行中 / 已暂停任务（异常 17 / 待执行 3）；重启后 `mediamtx` / `rust-admin-zentai` / `rust-admin-robodog` 全 active、`:3008` 与 `https://127.0.0.1:3443` HTTP 200、`/api/health` ok、线上 `routes-t0RNCht_.js` 已不含「一个航段只能配一个」旧文案；设备 `0202222672400046` 重启后重连（在线待命、`body_online=1`、心跳 16:55:24）；⚠️ 现场 `.236` 客户端（`8b83f50d`）/ 板端 `detect.py`（09:22 他人更新）**未含本次改动**，且 `backpack-agent` 16:22 被现场停掉（`inactive`，有人登录在操作）——需现场空闲后 `business/client/deploy/build-aarch64.sh` + 隧道 scp 升级客户端并热更板端 `detect.py`，航段多模型才会真正生效（老客户端 + 新平台安全：不上报 `agentMultiModel` → 只跑第 1 个 + 写时间线） |
| `0202222672400046`（`.236`，主用，仅云端控制台） | 客户端未变（`cb602027`）（仅 `robodog-web`：航点动作 / 行进任务弹框紧凑排版——宽 560→760px、动作类型与执行参数并排（只读摘要单行）、AI 选择器改两列网格（推理引擎｜识别场景、置信度与滑杆同行）、去掉与置信度滑杆 / 执行参数摘要重复的只读告警阈值、`dialog-scroll` 头尾固定主体内部滚动 + `dialog-compact` 收紧行距，批量设置 AI 识别弹框同享） | 2026-12-24 09:34 发布：`./deploy/external-hz/push.sh` 按需仅 `robodog-web`（rev `f40e3f51`，`DEPLOY_REV` 已更新；MANIFEST 只有 `robodog-web` → 中台 / mediamtx 未重启）；部署时无执行中 / 已暂停任务（异常 16 / 待执行 4）；重启后 `rust-admin-robodog` active、`:3008` 与 `https://127.0.0.1:3443` HTTP 200、`/api/health` ok、`:3007` 200、线上 CSS `index-C27mg_Io.css` 已含 `dialog-scroll` / `dialog-compact` / `field-inline`；设备 `0202222672400046` 重启后 2s 重连并重新注册，7 路视频发布者全部 attach |
| `0202222672400046`（`.236`，主用，板端热更） | 客户端未变（`cb602027`）（板端云端 AI **多帧批量多图一次请求**：`cloud_ai.py` 新增 `detect_frames()` 一次请求推多张图、`parse_frames()` 按 `frame` 序号拆回逐帧结果；`detect.py` 云端 worker 按相机攒批，默认最多 4 张 / 1.0s 窗口，仍受 `DASHSCOPE_MIN_INTERVAL_SECS` 限流，3 fps ≈ 每 1~2s 一个请求带 3~4 张图；`config.py` 新增 `DASHSCOPE_BATCH_MAX_FRAMES=4` / `DASHSCOPE_BATCH_WINDOW_SECS=1.0`；单帧 `detect()` 保留兼容） | 2026-12-23 19:15 隧道 scp（`ssh -p 3002`，SN `0202222672400046`）：板端 `cloud_ai.py` / `config.py` / `detect.py` / `tools/cloud_ai_selftest.py` 单文件备份 `.bak-20261223-191505`，`py_compile` 通过、板端 `cloud_ai_selftest.py`（含多图请求/逐帧解析/3 帧攒 1 请求）与 `plan_count_selftest.py` 全 ALL OK；`backpack-agent` 重启后 active、`/api/detect/status` 200（`state=stopped`、`cloud.available=true`、`model=qwen3.8-omni-flash`），`robodog-device-client` / `backpack-relay` / `frpc` 全 active；部署时无执行中/已暂停任务（仅已完成 / 异常 / 待执行） |
| `0202222672400046`（`.236`，主用，客户端升级） | `cb602027`（实时打点同时记录设备当前朝向：客户端心跳新增 `heading`（只取定位就绪 + 稳定窗后的可信 1401 位姿，归一化 `[0,360)`）；业务平台新增 `devices.heading`（迁移 059）并从 `/api/devices` 返回；路线编辑器实时打点把 `heading` 写为新航点「到点朝向」（手动模式），老客户端 / 无可信位姿时退回自动朝向） | 2026-12-23 16:54~16:56 发布：云端 `robodog-server` + `robodog-web`（rev `a3b3ef9d`，`DEPLOY_REV` 已更新，迁移 `059_device_heading.sql` 已应用，`:3008` / `:3443` 健康检查 HTTP 200、`rust-admin-zentai` / `rust-admin-robodog` / `mediamtx` 全 active）；部署时无执行中/已暂停任务；隧道 scp 升级 `.236` 客户端 `bin sha256 cb602027…`（`GLIBC ≤ 2.35`，`cargo zigbuild`），备份 `/opt/robodog/client/robodog-device-client.bak-20261223-165502`（旧 `f87f5f4f…`），`robodog-device-client` / `backpack-agent` / `backpack-relay` / `site-console` 全 active、`设备注册成功: 0202222672400046（园区 16）`；升级后心跳已上报 `heading=140.3`、`loc=100`、平台「在线待命」 |
| `0202222672400046`（`.236`，主用，客户端 + 板端热更） | `f87f5f4f`（AI 判断原因改为一句话总结本帧**所有**检出、不限制字数：板端 `cloud_ai.py` 顶层 `reason` 作为整体 `judge_reason`、逐框 `reason` 说明这一处，`detect.py` 同类别多处原因用 `；` 合并、去掉 120 字截断，客户端/服务端优先用整体 `judge_reason` 且告警正文不再截断；云端同批发布 `robodog-server`） | 2026-12-23 16:43~16:45 发布：云端 `robodog-server`（rev `d808080b`，`DEPLOY_REV` 仍 `d808080b`，`:3008` 健康检查 ok）；板端 `cloud_ai.py` / `config.py` / `detect.py` / `tools/cloud_ai_selftest.py` 单文件备份 `.bak-20261223-164350`，`py_compile` 通过、板端 `cloud_ai_selftest.py` ALL OK，`backpack-agent` 重启 active、`detect` stopped；客户端 `bin sha256 f87f5f4f…`（`GLIBC ≤ 2.35`，`aarch64`，`cargo zigbuild`），备份 `.bak-20261223-164445`，`robodog-device-client` / `backpack-agent` / `backpack-relay` / `site-console` 全 active、`设备注册成功: 0202222672400046（园区 16）`；部署时无执行中/已暂停任务 |
| `0202222672400046`（`.236`，主用） | `ba5ee808`（**到点停留期溜车 → 自动锁定驻车 + 站立解锁**：`nav.rs::hold_with_slip_guard`，停留期盯 1315 `speed` 连续 3 帧 ≥ 0.15 m/s 或里程涨 ≥ 0.3 m → `1302 cmd=13` 锁定；停留结束（含取消/低电/出错）一律 `1302 cmd=10` 站立解锁并等 1315 离开 `locked`（10s 超时）；锁了还在滑 / 解锁超时 → 断点留当前点并报「停留期溜车」；新增 `MockOptions::slip_while_idle` + 2 条回归用例（客户端 524 项全过） | 2026-12-23 10:37 隧道 scp（`ssh -p 3002`，SN `0202222672400046`）：`bin sha256 ba5ee808fe1b…`（`GLIBC ≤ 2.35`，`aarch64`，`cargo zigbuild`）；备份 `/opt/robodog/client/robodog-device-client.bak-20261223-103737`（旧 `303a81ec…`）；`systemctl is-active` = active；平台「在线待命」、`body_online=1`；部署时无执行中/已暂停任务；本体 `loc=210` 为既有状态 |
| `0202222672400046`（`.236`，主用） | `303a81ec`（新增「锁定」`1302 cmd=13` 与「步态行走」`cmd=19` 两个本体动作（协议枚举本来就有），设备页遥控面板可点，客户端 `BodyCommand` / 门禁 / 服务端 `BODY_ACTIONS` / web 动作按钮全链打通；`motion_status=locked` 与卧倒一样拦任务类指令（提示「点站立解锁」）；`mock_body` 按 `cmd=10/12/13/19` 回读 `stand/lie_down/locked/gait`。**现场实测（10:26:28 锁定）**：0.1s 后 1315 报 `motion_status=locked`、`estop.software` 不变（**锁定不是急停**，急停 `cmd=0` 才把 `motion_status` 打成 `unknown` 并置 `estop.software=true`）；解锁发「站立」`cmd=10` → 0.2s `stand_up` → 1s 后 `walk`，摇杆可用；锁定期间摇杆被 `canGait` 禁用属设计（第一版没给醒目提示，已补锁定横幅 + 「站立」高亮 + 锁定二次确认） | 2026-12-23 10:23 隧道 scp（`ssh -p 3002`，SN `0202222672400046`）：`bin sha256 303a81ec07d3…`（`GLIBC ≤ 2.35`，`aarch64`，`cargo zigbuild`）；备份 `/opt/robodog/client/robodog-device-client.bak-20261223-102310`（旧 `8a577173…`）；`systemctl is-active` = active、`设备注册成功: 0202222672400046（园区 16）`、`sdk_node=true`；平台「在线待命」、`body_online=1`；部署时无执行中/已暂停任务；本体 `loc=210 Relocalization failed` 为既有状态（需现场摆位/重新定位，非本次引入）。云端同批 `robodog-server`/`robodog-web`（`DEPLOY_REV=26174baf`），随后 `--only robodog-web` 补发锁定横幅/提示（`:3443` 200、三 unit active） |
| `0202222672400046`（`.236`，主用） | `8a577173`（修「切导航模式后延迟重置定位」与「重置成 120/121 时自相矛盾地拒发 4030」：`LOCATE_MODE_SETTLE` 3s→5s，覆盖 2026-12-22 现场固件 `Hermes_M_v0.3.2` 实测 `1302 cmd=62` 后 3.85s 才把 `loc` 从 100 变 121 的时序；切模式重置结果改用 `ModeSwitchOutcome::StillReady/Reset/Unknown`，重置成 120/121 时保留真实状态交给 `body_loading` 门禁、明确不再重复载图（避免多载一份 6.5~8.8 GB），重置成其他状态才走全量载图；新增 `mock_body` 延迟重置模拟 + 2 条回归用例，客户端 522+17+28 项通过） | 2026-12-22 15:23 隧道 scp（`ssh -p 3002`，SN `0202222672400046`）：`bin sha256 8a577173…`（`GLIBC ≤ 2.35`，`aarch64`，`cargo zigbuild`）；备份 `/opt/robodog/client/robodog-device-client.bak-20261222-152202`（旧 `aca38fe4…`）；`systemctl is-active` = active、PID 21145、`握手成功: client_id=3` / `bulkdata 绑定成功` / `本体连接就绪` / `载图留痕命中` / `设备注册成功: 0202222672400046（园区 16）`；平台「在线待命」、`body_online=1`、`loc=100`、心跳 15:23:22；部署时无执行中/已暂停任务 |
| `0202222672400046`（`.236`，主用） | `aca38fe4`（修「AI 识别窗口结束：启动失败: 识别已在运行，请先停止」（2026-12-22 `TK-1222-43` 航段「航段 4→5」/「航段 10→11」）：`ai_stop` 与航段起步赛跑时 `AiPatrol::stop()` 误清航段 `requested`/队列 → 120ms 内重复 `ai_point` → 两个窗口并发 `/api/detect/start`；现在 `ai_stop` 按 `scope`/`windowId` 只收对应窗口，旧窗口慢 stop 收尾不再抹新窗口槽位，被顶替窗口不再起停板端；服务端 `ai_stop` 带 `scope`/`windowId` + 同节点 3s 内重复 `ai_point` 去重；客户端全量 520+ 项、服务端 `ai_client_mode` 39 项回归通过） | 2026-12-22 11:39 隧道 scp（`ssh -p 3002`，SN `0202222672400046`）：`bin sha256 aca38fe4…`（`GLIBC ≤ 2.35`，`aarch64`，`cargo zigbuild`）；备份 `robodog-device-client.bak-20261222-113919`（旧 `2c55b822…`）；`robodog-device-client` / `backpack-agent` / `backpack-relay` / `site-console` 全 active、`握手成功: client_id=3` / `bulkdata 绑定成功` / `本体连接就绪` / `设备注册成功: 0202222672400046（园区 16）`、平台「在线待命」、`body_online=1`、`loc=100`、心跳 11:41:49；部署时无执行中/已暂停任务；云端同批发布 `robodog-server` / `robodog-web`（rev `054f458a`，`DEPLOY_REV` 已更新；⚠️ 11:24:03 重启时 `TK-1222-43` 刚在 11:24:00 被下发，设备 WS 断开后该轮 11:24:10 报异常（断点 P1，本体故障码 13381 定位延迟 / 13440 导航指令非法），自动重试 11:24:30 那轮 11:24:37 又因同一故障报异常，现无任务执行中，属本体定位侧问题，与本次客户端改动无关） |
| `0202222672400046`（`.236`，主用，客户端 + 板端热更） | `2c55b822`（云端 AI 自定义标签说明 `aiLabelNotes` → `ai_start.models[*].labelNotes` → 云端提示词；云端判断原因 `reason` / `plan_hit.judge_reason` → `ai_detect/ai_alert.reason` → 告警正文「判断原因」，企业微信与自动工单都带；同批更新板端 `agent.py` / `cloud_ai.py` / `detect.py` / `tools/cloud_ai_selftest.py`，并同步 `site-console/web`） | 2026-12-21 20:05 隧道 scp（`ssh -p 3002`，SN `0202222672400046`）：`bin sha256 2c55b822…`（`GLIBC ≤ 2.35`，`aarch64`，`cargo zigbuild`，备份 `.bak-20261221-200429`）；板端 `cloud_ai.py` / `detect.py` / `agent.py` 单文件备份 `.bak-20261221-200429`，`py_compile` 通过、`cloud_ai_selftest.py` 与 `plan_count_selftest.py` 板端 ALL OK；`robodog-device-client` / `backpack-agent` / `backpack-relay` / `site-console` 全 active、`设备注册成功: 0202222672400046（园区 16）`、平台状态「在线待命」、心跳 20:05:34、`detect=stopped`；部署时无执行中/已暂停任务；`site-console/web` 已换新并重启；云端同批发布 `robodog-server` / `robodog-web`（:3008 / :3443 HTTP 200） |
| `0202222672400046`（`.236`，主用） | `4d078b2b`（定位刚回到 `100` 后开 1 s 稳定窗，窗内 `1401` 不当起步位姿；修 2026-12-21 `TK-1208-34`：重定位收敛第一帧还是复位前旧位姿 `(-5.19, 2.61, -134°)`（建图起点附近），被记成起步点，任务跑完「返回起点」往建图起点开、17:47 人工取消；`departure_pose` 等待 1.5s→2.5s。含客户端 516 项回归通过） | 2026-12-21 17:59 隧道 scp（`ssh -p 3002`，SN `0202222672400046`）：`bin sha256 4d078b2b…`（`GLIBC ≤ 2.35`，`aarch64`，`cargo zigbuild`）；备份 `/opt/robodog/client/robodog-device-client.bak-20261221-175916`（旧 `9a03febe…`）；`systemctl is-active` = active、PID 13602、`握手成功: client_id=6` / `bulkdata 绑定成功` / `本体连接就绪` / `设备注册成功: 0202222672400046（园区 16）`；部署时无执行中/已暂停任务；本体 `loc=210 Relocalization failed`（17:54 前已存在，需现场人工摆位 / 重新定位，非本次部署引入）、`estop.software=true`（现场软件急停按下） |
| `0202222672400046`（`.236`，主用） | `9566bc95`（溜车不盖住控制权看门狗：导航段行进中 `ctrl_source != 3`（控制权没交回本体任务）时，不再被 `motion.moved=true` 挡住——溜车让 `progress` / 里程上涨也会进起步看门狗，按宽限期补 `1204 + 1302 cmd=62 + 5004→5006`，仍不就绪则提前报「没驱动底盘 + ctrl_source / mode」而不是干等 180 s 报笼统超时） | 2026-12-18 10:18 隧道 scp（`ssh -p 3002`，SN `0202222672400046`）：`bin sha256 9566bc95…`（`GLIBC ≤ 2.35`，`aarch64`，`cargo zigbuild`）；备份 `/opt/robodog/client/robodog-device-client.bak-20261218-101836`（旧 `f3b5e831…`）；`systemctl is-active` = active、PID 40514、`握手成功: client_id=6` / `bulkdata 绑定成功` / `本体连接就绪` / `设备注册成功: 0202222672400046（园区 16）`、平台「在线待命」心跳正常；部署时无执行中任务（`TK-1217-40` 已异常、`TK-1215-38` 待执行）；本体 `loc=210 Relocalization failed`（需现场人工摆位 / 重新定位，非本次部署引入） |
| `0202222672400046`（`.236`，主用，板端热更） | `0956b38b`（客户端未变，仅更新板端 `cloud_ai.py` / `config.py` / `tools/cloud_ai_selftest.py`：云端 AI 识别请求改为**非流式** + 结构化输出 `response_format:{"type":"json_object"}`，请求体顶层带 `enable_thinking:false`（`DASHSCOPE_ENABLE_THINKING` 默认 0，可设 1 打开），`Accept: application/json`；去掉 `stream` / `stream_options`） | 2026-12-17 19:09 隧道 scp（`ssh -p 3002`，SN `0202222672400046`）：板端 `cloud_ai.py` md5 `47e1a259…` / `config.py` md5 `8e6a586b…` / `tools/cloud_ai_selftest.py` md5 `c1ffec44…`；单文件备份 `.bak-20261217-190915`；`py_compile` 通过、板端 `cloud_ai_selftest.py` ALL OK；`backpack-agent` 重启后 active、`/api/detect/status` 200（`cloud.available=true`、`detect` 处于 `stopped`）；`robodog-device-client` / `backpack-relay` active |
| `0202222672400046`（`.236`，主用，客户端 + 板端热更） | `0956b38b`（新增 AI 混合引擎 `hybrid`：`normalize_engine` 认 `hybrid` / 中文别名；板端 `detect.py` 本地先筛、无检出或高置信度不请求云端、低置信度才发云端确认、云端失败回退本地；`config.py` 新增 `DASHSCOPE_HYBRID_HIGH_CONF=0.75`、`cloud_ai.py` `public_info` 暴露阈值；同时发布云端 `robodog-server` / `robodog-web` 与现场 `site-console/web`） | 2026-12-16 18:11~18:14 隧道 scp（`ssh -p 3002`，SN `0202222672400046`）：客户端 `bin sha256 0956b38b…`（`GLIBC ≤ 2.35`，`aarch64`，备份 `.bak-20261216-181151`）；板端 `detect.py` md5 `220fdaa0…` / `cloud_ai.py` md5 `5cd96136…` / `config.py` md5 `b3626169…`（单文件 `.bak-20261216-181124`），板端 `cloud_ai_selftest.py` ALL OK；`backpack-agent` / `robodog-device-client` / `backpack-relay` / `site-console` 全 active、`设备注册成功: 0202222672400046（园区 16）`、`/api/detect/status` `cloud.hybrid_high_conf=0.75`；部署时无执行中/已暂停任务、`detect` 处于 `stopped` |
| `0202222672400046`（`.236`，主用，客户端） | `72a8a3d9`（修同任务重复下发的旧收尾盖掉新下发：每次下发领一个编号，被更新的同任务下发顶替后旧那次不再上报「任务已取消（下发途中收到…）」也不再发 5000，prepare_runner 后再补一个取消检查点；另外 `evidence_by_label` 按路径去重、不再每帧读盘+base64 同张证据图） | 2026-12-16 16:41 隧道 scp（`ssh -p 3002`，SN `0202222672400046`）：`bin sha256 72a8a3d9…`（`GLIBC ≤ 2.35`，`aarch64`）；备份 `/opt/robodog/client/robodog-device-client.bak-20261216-163927`（旧 `9fbdd9ec…`）；`systemctl is-active` = active、`握手成功`（client_id=3）/ `bulkdata 绑定成功` / `本体连接就绪` / `设备注册成功: 0202222672400046（园区 16）` / `载图留痕命中` / `loc=100`；⚠️ 重启时 `TK-1215-38` 正在跑（16:39:38 下发，在 P2 停留中/前往 P3），客户端重启触发本体 `no client in control for 3000 ms` 取消该导航段，看门狗 16:43:12 判异常（断点 P2），需在任务详情点「从 P2 继续」 |
| `0202222672400046`（`.236`，主用，板端热更） | `2093f181`（客户端未变，仅更新板端 `detect.py` / `tools/cloud_ai_selftest.py`：`scan_tasks` 过滤 `_signature()` 里的 `__cloud__` 缓存哨兵，修「识别场景（模型包）」下拉多出一个 `__cloud__ · 校验未通过` 假场景） | 2026-12-16 15:56 隧道 scp（`ssh -p 3002`，SN `0202222672400046`）：板端 `detect.py` md5 `26e241ee…`、`cloud_ai_selftest.py` md5 `cac7586d…`；备份 `/opt/xjpt/backpack_dashboard/backend.bak-20261216-1556.tgz` + 单文件 `.bak-20261216-1556`；`py_compile` 通过、板端 `cloud_ai_selftest.py` ALL OK；`backpack-agent` 重启后 active、`/api/detect/tasks` `count=16 ready=16`（无 `__cloud__`、全部 `ok=true`）、`/api/detect/status` 200、`robodog-device-client` / `backpack-relay` active；部署时 `detect` 处于 `stopped` |
| `0202222672400046`（`.236`，主用，热修） | `2093f181`（修导航段多目标失败点：`segment_failed_target` 按段内实际到过的目标推进失败点，还没到本段第一个目标就失败时 `failedIndex` / 文案报**本段第一个目标**，不再拿段尾兜底——2026-12-15 `TK-1208-34`：P2 跳过 → P3+P4 同段，狗卡在去 P3 路上却被报成 P4，P4 是最后一个点跳不掉，任务停在异常。含客户端 493 项回归通过） | 2026-12-15 11:50 隧道 scp（`ssh -p 3002`）：`bin sha256 2093f181…`（`GLIBC ≤ 2.35`，`aarch64`）；备份 `/opt/robodog/client/robodog-device-client.bak-20261215-115017`（旧 `71a2a7ed`）；`systemctl is-active` = active、`握手成功` / `本体连接就绪: client_id=11` / `设备注册成功: 0202222672400046`、`载图留痕命中` / `loc=100`；部署时 `TK-1208-34` 已报异常（旧客户端 11:48:33 二次复现：P3+P4 同段仍报 P4），无任务在跑 |
| `0202222672400046`（`.236`，主用） | `71a2a7ed`（同 tick 全路取帧 / 每动作 `models[*].cams` / 数量采样不再锁第一路 / 证据文件名用抓帧时刻；板端 `detect.py` + `agent.py` 同批） | 2026-12-14 19:52 中台发布包 `install-client` + `install-backpack-agent`（GLIBC 2.35）：client sha256 `71a2a7ed…`、板端 `detect.py` md5 `2a53f5bf…`、`robodog-device-client` / `backpack-agent` / `frpc` 全 active、`握手成功` / `设备注册成功`、平台「在线待命」；板端备份 `/opt/xjpt/backpack_dashboard/backend.bak-20261214-195134.tgz`；发布前 `.236` 19:30–19:50 离线（恢复后补发），`loc=210`（需重新定位） |
| `0202222672400046`（`.236`，主用，板端热更） | `71a2a7ed`（客户端未变，仅更新板端 `detect.py` / `evidence.py` / `tools/plan_count_selftest.py`：画框失败显式 `evidence_drawn=false` + `evidence_error`、按类别图失败不登记（退回整帧图）、`label_evidence_meta` 记来源帧 `ts/cam/count/drawn`、`evidence_by_label` 契约不变、`save_frame` 支持字节 + 唯一临时文件原子写（去掉共享 `_plan_label.jpg` 等固定临时名，消除并发串帧）；`_track_label_evidence` 补 `cam/ts`（第一次出现就落盘的类别图文件改用抓帧时刻）） | 2026-12-15 10:35 隧道 scp（`ssh -p 3002`，SN `0202222672400046`）：板端 `detect.py` md5 `e4dae62a…`、`evidence.py` md5 `8dec562a…`、`plan_count_selftest.py` md5 `cc1cd8b0…`；板端备 `/opt/xjpt/backpack_dashboard/backend.bak-20261215-1035.tgz` + 单文件 `.bak-20261215-1035`；`py_compile` 通过、板端 `plan_count_selftest.py` ALL OK；`backpack-agent` 重启后 active、`/api/detect/status` 200、客户端事件流已重连；部署时 `detect` 处于 `stopped`（本体 `loc=210` 未动） |
| `0202222672400046`（`.236`，历史版本） | `5aab7806`（构建于 `55ebf7c3`「段首控制权复核 / 自愈暂停不上报」：① `5000`（`5001`）之后复核 1315，`ctrl_source` 没转成 3 就把起步宽限从 60 s 收到 15 s、结论时限 150 s → 90 s；② 看门狗自己补的 `5004/5006` 不再报成「任务已暂停」，改报「执行中 · 起步恢复中（本机自动）」/返程段「返回起步点」） | 2026-12-14 11:39 隧道 scp（`5aab7806…`，GLIBC 2.35）：`systemctl is-active` = active、PID 49755、`握手成功` / `bulkdata 绑定成功` / `本体连接就绪: client_id=5` / `载图留痕命中` / `设备注册成功: 0202222672400046`、`loc=100`，90 s 内无 ERROR / panic / 重连；备份 `robodog-device-client.bak-20261214-113913`（上一个 `36157ea1…`）。部署时本体空闲（上一轮 `TK-1208-34` 11:20:18 已完成） |
| `0202222672400046`（`.236`，历史版本） | `36157ea1`（构建于 `75ac8938`：返程段对外报 `patrol.returning` / 消息「返回起步点 · 已返回起步点」，事件流与任务详情停留倒计时不再把返程写成「前往航点 / 已到达航点」） | 2026-12-14 11:03 隧道 scp（`36157ea1…`，GLIBC 2.35）：`systemctl is-active` = active、`握手成功` / `本体连接就绪: client_id=4` / `载图留痕命中` / `设备注册成功: 0202222672400046`、`loc=100`、平台「在线待命」心跳刷新；备份 `robodog-device-client.bak-20261214-110330`（上一个 `9af36aef…`） |
| `0202222672400046`（`.236`，历史版本） | `582c4b0e`（构建于 `c80ae9cf` + 工作区「第一段预算延长」补丁：起步位姿**不管返不返起点都等**、预算到期但 1315 显示**还在走**就延长（最多 2 次），修的是 2026-12-10 14:59 `TK-1208-34`「走 P1 途中被判超时 → 平台按「跳过继续」把 P1 整点作业跳掉」） | 2026-12-10 15:05 隧道 scp（`582c4b0e…`，GLIBC 2.35）：unit active、`握手成功` / `本体连接就绪: client_id=3`、`载图留痕命中`、`设备注册成功: 0202222672400046`、`loc=100`、平台「在线待命」心跳刷新；备份 `robodog-device-client.bak-20261210-150359`（上一个 `31d652bd…` = `c80ae9cf`）。⚠️ 14:56 那轮验证了上一版的效果：`ctrl_source=3` 卡住时**不再** `restart dog_task`（没再趴下），但第一段预算仍只有 180s → 超时 → P1 被「跳过继续」跳掉；本版才把预算修对 |
| `0202222672400230`（`.246`） | 待发 | 隧道 `3006` 未建立；上线后用中台发布包（设备页「发布包 → 升级」，包名含 `client`）或隧道 scp。**旧客户端会在 `210/13138 Relocalization failed` 时反复发 `4030` 重载图**（ 2026-12-08 11:48–13:36 共 38 次，每次一份 6.7 GB，把 `.234` 连续 OOM 5 次），升级前别让它长时间对着本体跑 |
| `0202222672400242`（`.249`） | 待发 | 隧道 `3005` 未建立；同上 |
| `0202222672400239`（`.170`） | 待发（**今天 OOM 的元凶**） | 2026-12-08 11:47–13:44 它顶了 `.200` 接同一个本体：网关统计 `type=4030 app_rx=1` 从 11:48:31 到 13:36 共 38 次，时间线里反复 `13138 Relocalization failed`；`.234` 12:27/12:39/12:46/13:07/13:13 五次 `oom-kill robot_localizat`（anon-rss 7.3–7.5 GB）。升级到含「`210/203/13138` 不自动重载」「载图单飞」的版本前别再上线 |
| `0202222672400005`（`.39`，第五台） | `570923b6`（与 `.236` 同一份，2026-12-08 18:36 构建） | 2026-12-09 首次部署（`deploy/backpack-39.md`）：unit active、证书已钉、`--print-config` 正常；**本体离线未注册**（12 次重试后重启循环），狗体上线后自动绑上 |

在 `.236` 上核到的事实（2026-12-07 09:10~09:25）：`/dev/mmcblk0p5` = `0202222672400046`、
`eth0 192.168.234.200`、4G `enx020c29a39b6d 10.128.60.141`（到 `39.107.55.13` 走它，`frps` 不断流）、
`backpack-agent` / `backpack-relay` / `frpc` / `mediamtx` 全部 `active`，业务连接偶尔
`连接业务服务超时（>20s）` 后 1~2s 重连成功（4G 抖动，不是故障）。

**`.236` 确实推 `1401`**（2026-12-08 17:07 用 `ROBODOG_FRAME_DUMP` 抓 45 s：`1401` 88 帧 ≈ 2 Hz，
待命期也在推；同时 `5009` 91 / `1315` 174，`1405/1407` 待命期 0 帧 = 只在导航任务中按规划更新推）。
所以导航模式「返回起点」回起步位姿在现网是**生效**的（拿不到 1401 才退回路线 P1）。

⚠️ 连上 `3002` 后**不能只看 hostname**：`.170` 也配了 3002，两台同时在线只有先连上 frps 的那台占住端口
（另一台 `journalctl -u frpc` 里是 `port already used`）。SN 不对就别在上面改东西。「哪台机器」也可以从
`ip -4 -o addr show` 区分：`.236` 是 `eth0 192.168.234.200`（`.170` 出网只有 Wi-Fi，没有 4G 网卡地址）。

> 本体侧（背包 `.246` 之外的 Orin NX `.234` + RK3588 `.1`）的服务树、日志路径和排障顺序见
> [`robodog-body.md`](robodog-body.md)——`sdk_node=false` / 任务被拒 / 本体状态抖动先查那一份。
> 2026-11-14 现场那批问题（急停卡死、`dog_task` 崩溃、任务首点秒失败、**用官方 APK 可正常跑任务**）
> 的完整证据链、结论和给厂商的问题单见
> [`robodog-issues-2026-11-14.md`](robodog-issues-2026-11-14.md)。
> 2026-11-19 「平台出口钉死 4G」的实施实录（4G 上行实测 8.5Mbps、`dispatcher.d` 的 `.bak`
> 抢路由、慢链路压档的撤除、验收与回滚命令）见
> [`backpack-4g-pin-2026-11-19.md`](backpack-4g-pin-2026-11-19.md)。
> 背包机 `.246` 上跑了哪些服务、配置和日志在哪、哪些文件是本仓库装的（以及备份位置）见
> [`backpack-246.md`](backpack-246.md)。

---

## 一、正式环境发布

### 一键发布

```bash
cd <repo>
./deploy/external-hz/push.sh              # 全量：前端 + 两个二进制
./deploy/external-hz/push.sh --skip-web   # 只改了 Rust，跳过 pnpm build（快）
```

做的事：`build.sh` 在本机编 `x86_64-unknown-linux-musl` 静态二进制（目标机 CentOS 7 /
glibc 2.17，本机编出来直接跑会缺符号）+ 构建两份前端 → 打 tar 包 → `scp` 到
`/tmp/` → 远程跑 `install.sh`（幂等升级）。

### 前置条件（本机一次装好）

```bash
sudo apt install musl-tools                              # musl-gcc
rustup target add x86_64-unknown-linux-musl
pnpm install --dir frontend && pnpm install --dir business/web
ssh root@39.107.55.13 'hostname'                         # 免密登录
```

### install.sh 会做什么

1. 解包到 `/opt/hz/rust-admin`，旧文件保留、配置文件备份成 `*.bak.<时间戳>`；
2. **保留** `zentai.env` / `robodog.env`（不存在才生成，两个服务共用同一个
   `SERVICE_TOKEN`）；
3. 重装两个 systemd unit 并 `restart`（中台会话存 `auth_token` 表、业务平台用无状态 JWT，**重启/升级都不掉线**；只有把 `token_store` 从 `memory` 换成 `sqlite` 的那一次升级会掉线一次）；
4. 自检：打印 `:3007`、`:3008` 的 HTTP 状态和 `/api/health`。

### 发布后校验

```bash
# 服务与日志
ssh root@39.107.55.13 'systemctl is-active rust-admin-zentai rust-admin-robodog'
ssh root@39.107.55.13 'journalctl -u rust-admin-robodog -n 30 --no-pager'

# 外网可达 + 版本内容
curl -s -o /dev/null -w '%{http_code}\n' http://39.107.55.13:3007/
curl -s http://39.107.55.13:3008/api/health | python3 -m json.tool
```

`/api/health` 里要看到（正式环境）：

```json
{"status":"ok","database":"/opt/hz/rust-admin/robodog/data/robodog.db",
 "mapIngest":{"authMode":"service-token","ready":true,"zentaiUrl":"http://127.0.0.1:3007"}}
```

业务平台日志里应出现反向控制信道已连上中台：

```text
控制信道已连上中台: ws://127.0.0.1:3007/api/dogDevice/control-plane/ws
```

### 回滚

`install.sh` 只覆盖二进制和前端，数据库与密钥都保留。回滚 = 用上一版产物重跑
`install.sh`，或 `systemctl restart` + 把 `*.bak.<时间戳>` 换回来：

```bash
ssh root@39.107.55.13 'ls -lt /opt/hz/rust-admin/zentai /opt/hz/rust-admin/robodog | head'
```

---

## 二、现场设备客户端发布（主用 `.236`；`.246` 同流程）

### 0. 目标机是哪台、怎么登（2026-12-07 起主力是 `.236`）

```bash
H="ssh -p 3002 root@39.107.55.13"      # 主用 .236（frpc 隧道 :3002）
# H="ssh -p 3006 root@39.107.55.13"    # .246（原主用，隧道当前未建立）
$H 'cat /dev/mmcblk0p5 | strings | head -1'   # 先对 SN，别装错机器
```

现场内网也可以直接 `ssh root@192.168.41.236` / `ssh root@192.168.41.246`。
下面的命令统一用 `$H`（一次会话里先 `export H=...`，scp 用 `scp -P 3002` 那条链路）。

### 1. 交叉编译（本机）

目标机没有 Rust 工具链、也没有外网，必须本机编好再传。本机 glibc 比目标机
（2.35）新，所以要按 GLIBC 版本链接，否则报 `GLIBC_2.39 not found`：

```bash
cd business/client
rustup target add aarch64-unknown-linux-gnu     # 一次性
# 推荐：按 2.35 链接（脚本检测到 cargo-zigbuild + zig 会自动使用）
./deploy/build-aarch64.sh
```

脚本结尾会校验符号上限并打印产物路径 `target/aarch64-unknown-linux-gnu/release/robodog-device-client`。
看到 `✗ 产物要求 GLIBC_2.39 > 2.35` 就是没走 zigbuild，装 `cargo-zigbuild` + `zig` 后重跑。

### 2. 上传 + 重启

```bash
BIN=business/client/target/aarch64-unknown-linux-gnu/release/robodog-device-client
STAMP=$(date +%Y%m%d-%H%M%S)

# 先备份目标机上的在跑版本
ssh $H "cp -a /opt/robodog/client/robodog-device-client \
  /opt/robodog/client/robodog-device-client.bak-$STAMP"

# 注意：直接覆盖**正在运行**的二进制会 ETXTBSY（dest open: Failure），
# 必须先传成 .new 再 mv（mv 只换目录项，运行中的进程仍持有旧 inode）
scp -P 3002 "$BIN" root@39.107.55.13:/tmp/robodog-device-client.new
$H 'install -m 0755 /tmp/robodog-device-client.new /opt/robodog/client/robodog-device-client.new &&
  mv -f /opt/robodog/client/robodog-device-client.new /opt/robodog/client/robodog-device-client &&
  systemctl restart robodog-device-client && sleep 2 && systemctl is-active robodog-device-client'
```

不想开 ssh 时也可以走中台：把二进制放进 `<upload_dir>/releases/`（例如
`robodog-device-client-aarch64-6626f9f7`），设备页「发布包 → 升级」（按包名走 `install-client`），
中台生成 15 分钟签名链接让设备自己下载并安装，脚本先 `sha256sum -c` 再 `install`。

> 也可以把整个 `business/client` 目录 rsync 到目标机再跑 `sudo ./deploy/install.sh
> --skip-build`，但目标机没有 Rust，`install.sh` 的默认编译步骤要跳过；日常发布用上面的
> scp 三步即可。

### 3. 校验

```bash
# 服务状态与启动日志
ssh $H 'systemctl is-active robodog-device-client'
ssh $H 'journalctl -u robodog-device-client -n 40 --no-pager'

# 客户端自带自检（端口 / health / 本体 10010+12000 / 一次注册探针）
ssh $H 'cd /opt/robodog/client && ./deploy/check.sh'
```

日志里要看到这几行：

```text
启动设备客户端: device_id=0202222672400046, 业务服务=ws://39.107.55.13:3008, 本体=192.168.234.234
本体连接就绪: client_id=…, 型号=…
握手成功 / bulkdata 绑定成功
设备注册成功: 0202222672400046（园区 …）
```

再到正式环境控制台 <http://39.107.55.13:3008> → 设备管理，确认该设备「在线待命」、
心跳在刷新。

### 4. 现场配置在哪里

| 文件 | 内容 | 说明 |
| --- | --- | --- |
| `/etc/robodog/client.toml` | `[server] url`、`[robot] host`、`[mapping]` 等 | 首次安装由 `deploy/client.toml.template` 生成，之后**保留不覆盖**（旧的 `[video]` 段已废弃，留着也不会报错） |
| `/etc/robodog/client.env` | `ROBODOG_DEVICE_SECRET`、`ROBODOG_API_PASSWORD` | `chmod 600`，systemd 用 `EnvironmentFile` 加载 |
| `/opt/robodog/client/robodog-device-client` | 二进制 | 发布时先备份成 `.bak-<时间戳>` |

核对生效配置（敏感字段已脱敏）：

```bash
ssh $H '/opt/robodog/client/robodog-device-client \
  --config /etc/robodog/client.toml --print-config'
```

### 5. 回滚

```bash
ssh $H 'cd /opt/robodog/client &&
  cp -a robodog-device-client.bak-<时间戳> robodog-device-client &&
  systemctl restart robodog-device-client'
```

---

## 二·补充、数据采集背包：实时视频 + AI（2026-11-14 上线）

背包（`.246`，板端 `/opt/xjpt/backpack_dashboard`，仓库 `business/backpack_dashboard/`）自带 4 路 USB + 机器狗前置 RTSP + 红外，
板端 RKNN 单路识别。控制台新增「监控运维 → 实时视频」，但要分**三个组件**看：

| 组件 | 跑在哪 | 作用 |
| --- | --- | --- |
| `backpack-agent.service` | 板子 `.246` | 板端 Agent（`:8000`）：六路推流、AI 识别、板端画框、遥测/控制 |
| `backpack-relay.service` | 板子 `.246` | **板端推流中继**：按需把本地 RTSP 推到平台 mediamtx（浏览器 WHEP 看，WebRTC 是唯一媒体通路），公网入口也能看（见下方「推流中继」） |
| `site-console.service` | 板子 `.246`（可换任意内网机） | 内网托管同一份控制台 `dist`（`:8080`），见下方「为什么需要现场入口」 |
| `rust-admin-robodog` | 云端 `39.107.55.13:3008` | 业务平台；背包接入方式由 `ROBODOG_BACKPACK_BROWSER_URL` 决定（直连模式） |
| `robodog-device-client` | 板子 `.246` | 设备客户端。2026-11-16 起**兼任航点 AI 的本地代理**：到点自己调 `127.0.0.1:8000`，因为云端平台连不到内网 Agent |

### 板子连不上：本地模拟 `.246`（`deploy/backpack-sim/`）

`.246` 出差拔电 / 不在手边时，用 `deploy/backpack-sim/` 在本机复刻这台机器：
mediamtx + 假相机（ffmpeg testsrc2）+ 模拟 Agent（:8000，RKNN 用固定节拍假装检出）
+ **仓库原版** `relay_push.py` / `robodog-device-client` / `site-console`，可连本地
`business/server` 或已有平台。接口契约与证据图落盘跟真板子一致，能验隧道、中继按需
起流、AI 启停与 `plan_hit`/证据图；RKNN、相机、Wi-Fi/4G 出口切换仍要真机。

```bash
cd deploy/backpack-sim
python3 run.py setup && python3 run.py up     # 另开终端：python3 run.py status / smoke
```

细节与「能验 / 不能验」清单见 `deploy/backpack-sim/README.md`。

### 业务连接断开：客户端原地重连（2026-11-17）

平台重启 / 发布 / 网络抖动导致设备 WS 断开时，客户端**不再退出进程**（以前会被
systemd 5s 后拉起，日志是 `Deactivated successfully` → `Scheduled restart`，
设备白掉线 10s+）：`run_client` 现在返回错误，`main` 的重连循环按
1s → 2s → … → 30s 退避原地重连；连接稳定跑过 30s 后再断，退避从 1s 重新算
（`next_retry`）。日志关键字：`业务连接断开 (…)，1s 后原地重连`。

限制：`active` / `local_runner` 是 `run_client` 内的局部状态，**重连后任务上下文会重建**，
服务端会把断连期间的任务判异常；要做到「重连不打断在跑的任务」，得把这些状态提到
`run_client` 外面（未做，按需再谈）。

### 航点 AI 识别：由客户端代调（2026-11-16）

现场表现：路线里首点配了「AI 识别」，任务跑完平台一条 AI 告警都没有。原因是业务平台在
公网、Agent 只在内网（`39.107.55.13 → 192.168.41.246:8000` 实测超时），服务端直连逻辑
只能跳过（日志 `AI 识别：本部署的服务端访问不到背包 Agent，跳过航点…`）。

现在由同机的设备客户端代调，**服务端不用开任何到板端的入站通道**：

```text
客户端到点(5009) ──ai_point(带板端模型目录)──► 平台：算场景/类别/阈值/窗口
     ▲                                            │
     └──── ai_start ───────────────────────────────┘
     │  POST 127.0.0.1:8000/api/detect/start|config，读 /api/events
     └──── ai_detect / ai_end ────────────────────► 平台：alerts + task_events + 企微
任务终态/取消 ◄── ai_stop ──────────────────────── 平台
```

- 服务端配置：`[backpack] point_ai` / `ROBODOG_POINT_AI`（默认 `auto`）——`auto` 时
  **没配** `ROBODOG_BACKPACK_URL` 就走客户端代调，配了就走老的直连模式，两者不会重复开窗；
- 客户端配置：`/etc/robodog/client.toml` 的 `[ai] agent_url = "http://127.0.0.1:8000"`
  （默认值就是它，一般不用写），`--no-ai` 可关闭；
- **必须升级客户端二进制**才生效（旧客户端不会上报 `ai_point`，平台会一直按直连模式跳过）。
  发布方式同上「二、现场设备客户端发布」。

验收：

```bash
# 客户端日志（到点时应出现这三行）
ssh root@192.168.41.246 'journalctl -u robodog-device-client -f | grep -E "航点 AI 识别"'
#  航点 AI 识别：请求开窗 任务 TK-… 航点 0「…」场景=Some("firextinguisher") …
#  航点 AI 识别开始：场景=firextinguisher 类别=extinguisher 阈值=0.35 相机=dogcam 窗口=30s
#  航点 AI 识别结束：场景=firextinguisher 窗口到期（30s），上报 1 类目标

# 平台侧：窗口态（source 应为 client）
curl -s -H "Authorization: Bearer $TOKEN" http://39.107.55.13:3008/api/backpack/ai-window
# 平台侧：告警与任务时间线
sqlite3 /opt/hz/rust-admin/robodog/data/robodog.db \
  "SELECT alert_code,content,occurred_at FROM alerts WHERE content LIKE 'AI 识别%' ORDER BY id DESC LIMIT 5;"
```

### 推流中继（2026-11-16 上线，公网入口可看视频）

「现场入口」这条路有两个绕不过去的前提：**操作员电脑与背包同网段**、**浏览器放行本地
网络访问（LNA）**。实测：换一个 WiFi、出差远程、换台电脑或清一次浏览器数据，画面就黑
——这不是配置问题，是浏览器策略（Chrome 141+ 灰度强制，157 上确认拦截）。

所以把方向反过来：**由板子出公网推流**，浏览器只跟平台同源通信。

```text
本地 mediamtx :8554 ──ffmpeg 720p15/1.0Mbps / 或 -c:v copy──► backpack-relay
                                                                 │ RTSP/TCP :8554/bp_<stream>
                                                                 ▼
                                                        平台 mediamtx ──WHEP──► 浏览器
控制面（按需起流 / 换档）：板端 ⇄ ws://平台/ws/device/video（房间 bp:<stream>，只有文本帧）
```

- 延时 ~300ms；媒体是浏览器 ⇄ mediamtx 的 WebRTC（**不过业务后端**），所以操作员网络
  必须能到平台的 UDP 8189（或 TCP 8189）；
- **按需**：常驻 6 条 WS 连接（每条约 1KB），第一个观看者进来才起 ffmpeg，最后一个
  离开后平台留 30s 宽限再由看门狗 `video_stop`（切页签 / 刷新不用重新起 ffmpeg）；
  推流端重连时只要还有人在看，平台就补发 `video_start`（不然那条请求已打在死连接上
  丢了，观看端要黑到前端重连）；
- **默认转成 720p15 / 1.0Mbps**（`RELAY_PROFILE=light`，编码器自动挑
  `h264_rkmpp` → `h264_v4l2m2m` → `libx264`）：平台是阿里云 ECS，公网出口实测只有
  **≈2.5Mbps**，而 `dogcam` 是 1080p60、`-c:v copy` 会原样推 4~8Mbps —— 观看端追不上
  就被服务端判 `lagged` 踢掉重连，现场看到的就是「很卡」。带宽更紧再压
  `RELAY_BITRATE=800k RELAY_FPS=15`；真要在 6Mbps 以上的出口上看 1080p60 才用
  `RELAY_PROFILE=copy`；
- **Wi-Fi 掉线不再冻住画面**（2026-11-18）：relay 的分片发送有超时（`RELAY_SEND_TIMEOUT`，默认 5s；
  超时即判上行已死、断开重连；`RELAY_STALL_TIMEOUT`（默认 15s）内一个字节都没推出去就自己重启
  `ffmpeg`；每 5s 巡检平台出口网卡（`ip route get`），Wi-Fi 断开 / 恢复导致出口变更就重建连接；
  拥塞后自动降到 `640x360@12 / 500k`（`RELAY_DEGRADE_*`），**链路比 500k 还小（4G ~250k）时
  再降一档 `320x180@8 / 200k`**（`RELAY_DEGRADE2_*`，约 2~3fps 的慢刷新，但不会反复重连）；
  降档**不等超时**：5s 窗口内 `ws.send` 占用高 + 实测码率明显低于目标档位（或分片发送超时）就
  立刻换档，`video_reset` + 重启 ffmpeg，观看端不重连；积压**持续上涨**（`RELAY_LAG_DEGRADE`，
  出帧跟不上这一档）也降档。**升档一次只升一档**（极省流 → 省流 → 配置）并进 `RELAY_PROBATION`
  试用期，积压超限立即退回 + 把那一档封顶一段时间；没人在看时不升档，反复升降时窗口翻倍。
  细节见 `business/docs/backpack-video-integration.md` §6.10⑥⑨；
  路由脚本在 /32 路由变化后会 `systemctl try-restart backpack-relay`。细节见
  `business/docs/backpack-video-integration.md` §6.10⑤；
- 前端 `/monitor` 页顶部有「现场直连 / 平台中继」切换，**直连失败或页面在公网时自动切中继**；
- 中继流里浏览器画不出框（推上来的画面与浏览器抽帧没有坐标对应关系），要看框就切「背包烧录」——
  板端把中文标签烧进 `preview` 流，中继也推这一路（`RELAY_STREAMS` 默认已含 `preview`，
  改过默认值的部署记得补上并 `systemctl restart backpack-relay`）；只看检出数量则不用切。
- **AI 的启停 / 模型目录 / 运行态不再依赖浏览器同网段**（2026-11-17 起走设备客户端隧道，
  见下一节）。

部署（幂等）：

```bash
ssh root@192.168.41.246 'mkdir -p /opt/backpack-relay'
scp deploy/backpack-relay/relay_push.py root@192.168.41.246:/opt/backpack-relay/
scp deploy/backpack-relay/backpack-relay.service root@192.168.41.246:/etc/systemd/system/
# 平台流量走哪张网卡见「三、`.246` 的出网路由 → 方案 B」：默认给平台加 /32 走 Wi-Fi
# （上行 ~25Mbps）；钉死 4G 的话把安装后的 PIN_IFACE 改成 none
scp deploy/backpack-relay/50-platform-route.sh root@192.168.41.246:/etc/NetworkManager/dispatcher.d/50-backpack-relay-route
ssh root@192.168.41.246 'chmod 755 /etc/NetworkManager/dispatcher.d/50-backpack-relay-route && systemctl daemon-reload && systemctl enable --now backpack-relay'

# 验收：六条连接都在（journal 里应有 6 行「已连接平台，房间 bp:xxx」）
ssh root@192.168.41.246 'systemctl status backpack-relay --no-pager -n 10'
# 云端侧：来了观看者才会下发 video_start
ssh root@39.107.55.13 'journalctl -u rust-admin-robodog -f | grep -E "backpack stream|video stream reset|last viewer of bp"'
```

> **板子会硬复位（2026-11-18 当天 11:53 / 13:34 / 14:49 三次）**：`journalctl -b -1` 最后一条
> 停在应用日志、没有任何关机流程 = 断电式重启。`/proc/meminfo` 里 `CmaTotal: 16384 kB`、
> `CmaFree: 0 kB`，内核反复报 `cma: cma_alloc ... alloc failed`（开机时 + 每次有人看视频、
> 中继起转码时），而 cmdline 里**没有 `cma=`** —— 板上同时跑 5 个 rkmpp 编码器（4 路 USB 相机
> 常驻 `h264_rkmpp` + 中继按需转码），16MB CMA 根本不够。复位后 7 路推流静默 34s，平台
> 按 `PUBLISHER_SILENCE` 判死丢房间，现场看到的就是「画面突然冻住」。
>
> 处置优先级：① 现场确认 4 路 USB 相机是否需要常驻编码（改成按需 / 降到 640x360@15 400k，
> 脚本在 `/opt/xjpt/backpack_dashboard`）；② 把 boot 的 CMA 提到 64~128MB（Rockchip
> Android 风格 boot，需现场/串口改 boot 配置，别远程动）；③ 别同时看多路（每路多一个转码）。
> 中继侧已加的缓解：`-bf 0 -refs 1`（少占编码缓冲）+ 关键帧 1s + 按需起流。

排障对照：

| 现象 | 看哪里 | 说明 |
| --- | --- | --- |
| 板端整机重启过（画面冻住几分钟） | `journalctl -b -1 -n 5`、`grep cma /proc/meminfo`、`dmesg | grep cma_alloc` | 见上方「板子会硬复位」 |
| `板端推流服务未连接` | 板端 `backpack-relay` 是否 active | 房间名 `bp:` 由服务端 `BACKPACK_ROOM_PREFIX` 定义，两边必须一致 |
| 有画面但卡住/黑屏 | 板端 `ffmpeg:` 警告 | `Timestamps are unset` → 必须带 `-use_wallclock_as_timestamps 1`（脚本已带） |
| 只有第一次能看 | 平台日志 `新一轮流（板端起 ffmpeg）` | 板端 `StreamSession.start()` 幂等；流没起来就看板端 `开始拉流` 之后有没有字节 |
| 帧率偏低/断流 | 现场上行带宽 + 平台公网出口 | 单路默认 1.2Mbps；平台出口只有 ≈2.5Mbps，**同时看两路就会卡** |
| 画面很卡、反复重连 | 板端日志 `实测 xkbps（目标 y）` / `画面延迟 x.xs` | 上行吃不下当前档位（relay 会自己降档）；也可以手动降 `RELAY_BITRATE`/`RELAY_FPS` |
| 想先量中继码率 | 板端日志的 `实测 xkbps` / 平台 `curl -s 127.0.0.1:9997/v3/paths/list` 的 `bytesReceived` | 预期 light ≈1000kbps/15fps；`copy` 是 4000~8000kbps/60fps |
| 切了通道自己跳回「机器狗前置」 | 页面轮询 | 已修（2026-11-16）：直连模式后端不下发 `sources`，刷新时别拿它比对 |
| 每 23s 左右断一次 | 服务端是否还在下发 `video_start` | 已修（2026-11-18）：观看通道每次加入都重新要流，回归用例 `video_relay::stale_stream_does_not_block_video_start` |
| 码率只有 ~400kbps / 7fps | 板端 `ip route get 39.107.55.13`、`ethtool` | 走了 4G dongle（上行 ~0.5Mbps）；装 `50-platform-route.sh` 让平台流量走 Wi-Fi（上行 ~25Mbps），改完重启 relay。反过来「就是要走 4G」见「三 → 方案 B」 |
| 画面定格、重开页面也不动 | 板端 `journalctl -u backpack-relay` 搜 `上行阻塞` / `没有推出任何字节` | Wi-Fi 半开连接把管道反压死了（旧版 relay）；升级 relay 后会自动断开重连 / 重启 ffmpeg |
| Wi-Fi 断了再连上还是很卡 | 板端日志 `平台出口网卡 A → B` | 出口还挂在慢链路（4G / 狗体内网 eth0）；relay 每 5s 巡检、路由脚本也会重启它 |
| 想看房间/观看者状态 | `GET /api/backpack/video/state` | 返回每路的 `publisher/viewers/streaming/transport`，黑屏先看这张表（`transport` 不是 `rtsp` = 板端 relay 没升级） |

### 跨网段的接口 / AI：设备客户端隧道（2026-11-17 上线）

之前「操作员电脑与背包不同网段」等于「背包页只能看不能开 AI」：面板要读的模型目录、
运行态、AI 启停全靠浏览器直连 `192.168.41.246:8000`，而公网页面会被浏览器拦掉
（`corsError=InsecureLocalNetwork`）。

现在改用已有那条设备 WS：板端客户端本来就在背包那块板子上（`127.0.0.1:8000` 一定通），
注册成功后发一条 `agent_hello`，平台就把 `/api/backpack/*` 的请求（只放行 4 个只读接口 +
3 个 AI 动作）和检出事件挂到这条连接上：

```text
云端业务服务 ──agent_request(WS)──► 板端设备客户端 ──HTTP──► 127.0.0.1:8000
             ◄──agent_result──────             ◄──SSE───  /api/events（只转 detect 四类）
```

- 页面无感：`GET /api/backpack/status` 的 `mode` 变成 `tunnel`，`tunnel.device` 是承载隧道的设备号；
- 直连模式下（云端入口仍是 `ROBODOG_BACKPACK_BROWSER_URL` 形态）浏览器先自己探测，
  探不通且 `tunnel.available=true` 就自动带 `?transport=tunnel` 重拉，不需要改任何配置；
- 多背包园区必须配 `ROBODOG_BACKPACK_TUNNEL_DEVICE=<设备号>`，否则可能问到另一台狗。

上线要做的两件事：

```bash
# 1) 板端客户端升级到含 agent_relay 的版本（[ai] enabled 必须为 true，默认是）
#    编译与上传见本文「现场设备客户端」§1~2（aarch64-gnu + zigbuild，装到 /opt/robodog/client/）
cd business/client && ./deploy/build-aarch64.sh
#    按 §2 上传后：ssh root@192.168.41.246 'systemctl restart robodog-device-client'

# 2) 板端日志确认已登记（没有这行说明本机 Agent 不通，隧道不会生效）
ssh root@192.168.41.246 'journalctl -u robodog-device-client -n 80 | grep -E "板端 Agent 隧道"'
# 期望：板端 Agent 隧道已登记：http://127.0.0.1:8000（背包页的模型目录 / 运行态 / AI 启停…）

# 3) 平台侧验收：mode 应为 tunnel，agent.reachable=true
curl -s -H "Authorization: Bearer $TOKEN" http://39.107.55.13:3008/api/backpack/status \
  | python3 -c 'import sys,json;d=json.load(sys.stdin)["data"];print(d["mode"], d["agent"]["reachable"], d.get("tunnel"))'
```

排障：

| 现象 | 看哪里 | 说明 |
| --- | --- | --- |
| `tunnel.available=false` | 板端客户端日志有没有「板端 Agent 隧道已登记」 | 没有 → 本机 Agent 不通或 `[ai] enabled=false` |
| `available=true` 但 `reachable=false` | 板端 `curl 127.0.0.1:8000/api/cameras` | 客户端在线、Agent 挂了；重启 `backpack-agent` |
| 能开 AI 但页面没有框 | 是否切了「背包烧录」 | 中继流上浏览器画不了框；框靠板端烧进 `preview` |
| 页面问到了别的狗 | `tunnel.device` | 多背包必须配 `ROBODOG_BACKPACK_TUNNEL_DEVICE` |

### 为什么还需要「现场入口」

Chrome 的 **Local Network Access** 禁止**公网页面**访问**内网地址**（实测
`corsError=InsecureLocalNetwork`）：

```text
页面 http://39.107.55.13:3008  ──fetch──▶  http://192.168.41.246:8000   ✗ 被浏览器拦掉
页面 http://192.168.41.246:8080 ──fetch──▶  http://192.168.41.246:8000   ✓ 同为内网
```

视频更是浏览器直连板端 mediamtx（`:8889` WHEP，媒体走 UDP）。

「接口 / AI」现在有设备客户端隧道兜底（见上一节），「视频」有平台中继兜底，
所以现场入口不再是**唯一**能用的入口，但它仍是**延时最低、框最实时**的那条路：

- **常规后台**：<http://39.107.55.13:3008> —— 全部功能；视频走中继（~300ms，WebRTC），要看框得板端烧录；
- **现场入口**：<http://192.168.41.246:8080> —— 同一套后台，WHEP 直连（~200ms）、浏览器叠加可用。

两个入口共用同一份 `business/web/dist`；现场入口通过 `/runtime-config.js`
（运行时注入，不用重新构建）把 API 指回云端。

> ⚠️ **每次发布前端都要同步现场入口**：`push.sh` 只更新云端 `:3008` 的 `web/`，
> 现场入口 `/opt/site-console/web` 是**另一份拷贝**。忘了同步就会出现「云端已修、
> 现场入口还是旧界面」（2026-11-18：设备管理仍显示『未配置视频地址，请在设备档案中填写』）。
> `serve.py` 在**启动时**读一次 `index.html`，所以替换后必须 `systemctl restart site-console`。

### 部署步骤（幂等，可重复执行）

```bash
# 1) 云端：前端 + 两个二进制（含背包代理与直连模式）
./deploy/external-hz/push.sh

# 2) 云端：告诉业务服务「浏览器该往哪调背包 Agent」（写一次即可，install 会保留）
ssh root@39.107.55.13 'printf "%s\n"   ROBODOG_BACKPACK_BROWSER_URL=http://192.168.41.246:8000 >> /opt/hz/rust-admin/robodog.env &&
  systemctl restart rust-admin-robodog'

# 3) 板端：Agent 做成服务（开机自启 + 崩溃重启），并修掉 CORS 白名单
scp business/backpack_dashboard/backend/agent.py root@192.168.41.246:/opt/xjpt/backpack_dashboard/backend/
scp deploy/backpack-agent.service root@192.168.41.246:/etc/systemd/system/
ssh root@192.168.41.246 'systemctl daemon-reload && systemctl enable --now backpack-agent'

# 4) 板端：现场入口静态服务（每次前端发布后重跑这一段）
ssh root@192.168.41.246 'test -f /opt/site-console/web/index.html &&
  mv /opt/site-console/web /opt/site-console/web.bak-$(date +%Y%m%d-%H%M%S) || true'
scp deploy/site-console/serve.py root@192.168.41.246:/opt/site-console/serve.py
scp -r business/web/dist/. root@192.168.41.246:/opt/site-console/web/
scp deploy/site-console/site-console.service root@192.168.41.246:/etc/systemd/system/
ssh root@192.168.41.246 'chown -R developer:developer /opt/site-console/web;
  systemctl daemon-reload && systemctl enable --now site-console && systemctl restart site-console'
```

### 校验

```bash
# 板端：六路都在推（都要有分辨率输出）
ssh root@192.168.41.246 'for p in cam0 cam1 cam2 cam3 dogcam dog-ipcam; do   printf "%s: " $p; ffprobe -v error -rtsp_transport tcp -select_streams v:0   -show_entries stream=width,height -of csv=p=0 rtsp://127.0.0.1:8554/$p; done'

# 板端：CORS 放行现场入口来源
ssh root@192.168.41.246 'curl -s -o /dev/null -D - http://127.0.0.1:8000/api/cameras   -H "Origin: http://192.168.41.246:8080" | grep -i access-control-allow-origin'

# 云端：直连模式下发给页面的两个地址
TOKEN=$(curl -s -X POST http://39.107.55.13:3008/api/auth/login -H 'Content-Type: application/json'   -d '{"username":"admin","password":"admin123"}' | python3 -c 'import sys,json;print(json.load(sys.stdin)["data"]["token"])')
curl -s -H "Authorization: Bearer $TOKEN" http://39.107.55.13:3008/api/backpack/status   | python3 -c 'import sys,json;d=json.load(sys.stdin)["data"];print(d["mode"], d.get("direct"))'
# 期望：direct {'apiBase': 'http://192.168.41.246:8000', 'webrtcBase': 'http://192.168.41.246:8889'}'

# 现场入口
curl -s http://192.168.41.246:8080/healthz   # ok
curl -s http://192.168.41.246:8080/runtime-config.js
```

浏览器验收（必须在 **192.168.41.x/22** 网段的机器上）：

1. 打开 <http://192.168.41.246:8080/monitor>，默认「机器狗前置」出图；
2. 依次点六路源都能出图（红外是 256×192、无 AI）；
3. 点「AI 识别」开关 → 状态变「识别中」；
4. 画框方式切「背包烧录」→ 底部说明变「preview 流自带中文标签」，画面不中断；
5. 停 AI → 画面回到干净流、框清空。

### 运维注意

- **Agent 没有鉴权**：`AGENT_CORS_ORIGINS` 只放行云端控制台，内网来源用
  `AGENT_CORS_ORIGIN_REGEX` 放行（现场入口可能架在任意内网 IP/端口）。不要把 `:8000`
  映射到公网。
- **板子 IP 是 DHCP**：`ROBODOG_BACKPACK_BROWSER_URL` 写的是 `192.168.41.246`，
  换 IP 后要改这一行并 `systemctl restart rust-admin-robodog`（建议在路由器上做静态租约）。
- **OSD_FIFO_FPS=4**：板端纯 Python 渲染实测 ~200ms/帧、写入 3.7fps，按 8fps 会反压主视频
  （表现为 AI 那路慢几秒）。已在 unit 里降为 4；想更快只能减少类别数或换掉 Python 画框。
- 板端改代码后要 `systemctl restart backpack-agent`（别再用手工 `bash start.sh`，
  终端一断四路推流就没了）。
- AI 只在开启时占 NPU；关掉后 `preview` 流随之消失，页面自动回干净流。
- 中继要看框时依赖 `RELAY_STREAMS` 含 `preview`（默认已含）；少了这一路会报
  「板端推流服务未连接」，此时页面会提示「检出数量看右侧」。

---

## 三、`.246` 的出网路由（踩过）

这台机器有两个网卡，两条默认路由，**机器人那条会赢**：

```bash
root@ubuntu-arm64:~# ip route show default
default via 192.168.234.1 dev eth0 proto static          # ← netplan 写的，无 metric，优先
default via 192.168.40.254 dev wlp4s0 proto dhcp metric 600
```

结果：`ip route get 39.107.55.13` 走 `eth0`（机器人网关），SYN 被吞，客户端日志停在
「正在连接业务服务: ws://39.107.55.13:3008/ws/device」，平台侧一直「离线」，
而且**不会报错**（TCP 连接一直挂着）。

修复：给机器人网卡的默认路由加 metric，让 wifi 的 DHCP 路由（600）胜出。
`/etc/netplan/01-eth0.yaml`：

```yaml
      routes:
        - to: default
          via: 192.168.234.1
          metric: 1000          # ← 加这一行；不写时 metric=0，优先级高于 wifi
```

```bash
chmod 600 /etc/netplan/01-eth0.yaml    # netplan 会告警权限过宽
netplan apply
ip route get 39.107.55.13              # 应显示 via 192.168.40.254 dev wlp4s0
systemctl restart robodog-device-client
```

机器人网段（`192.168.234.0/24`）走的是链路路由，不受影响；本体 `192.168.234.234` 仍然直连。

### 元凶：`4g-connect.service`（2026-11-13 实测）

只加 netplan metric **还不够**：这台机器上厂商的 4G 兜底脚本每 30~60 秒跑一轮，
失败后 cleanup 会执行

```bash
ip route add default via "$ETH0_GW" dev eth0      # 没有 metric → metric 0
```

于是机器人网卡又被抬成最高优先级默认路由，wifi 出网被冲掉。现象是**周期性掉线**：
客户端心跳能刷一阵，然后整机连不上 `39.107.55.13`，看门狗（90s）把设备标「离线」。

修 `/usr/local/bin/4g-connect.sh` 的 cleanup 分支：

```bash
# 原来
ip route add default via "$ETH0_GW" dev eth0 2>/dev/null
# 改成（机器人网卡只做兜底，让 wifi 的 600 赢）
ip route replace default via "$ETH0_GW" dev eth0 metric 1000 2>/dev/null
```

```bash
cp -a /usr/local/bin/4g-connect.sh{,.bak-$(date +%Y%m%d-%H%M%S)}
systemctl restart 4g-connect.service      # 让新进程读补丁版
ip route del default via 192.168.234.1 dev eth0   # 清掉当前这条 metric 0
```

> 注意：`systemctl restart` 时**旧进程**的 SIGTERM cleanup 还会用老代码加一次
> metric 0 路由，所以要「先重启服务、再删那条路由」，或者删完再看一眼。

排查命令（现场直接抄）：

```bash
ip route show default                     # 有没有不带 metric 的 eth0 默认路由
ip route get 39.107.55.13                 # 走 eth0 就是错的
journalctl -t 4g-connect --since today    # "Restored eth0 as default route"
ip monitor route                          # 抓到路由被谁改的时刻，再对照 journal
```

`4g-connect.service` 本身还会重写 `/etc/resolv.conf`；4G 模块一直注册不上
（`AT+COPS: 0` / `Failed to get IP ... after 30s`）时它就是在空转，确不需要 4G 兜底可以
`systemctl disable --now 4g-connect.service`。

### 方案 B：钉死 4G（Wi-Fi 抖动频繁时，稳定优先）

现场一天掉 32 次 Wi-Fi，每次掉的那几秒里：平台流量回落 4G → relay 重连全部推流 + 压到
极省流档，Wi-Fi 回来再逐级升档；**设备客户端心跳走的是同一个平台 IP，也会一起断**
（平台侧直接看到设备「离线」，2026-11-18 19:58 那次就是）。
如果画质可以让步、稳定性优先，就不要给平台加 /32，让它跟着默认路由（4G）走：

```bash
ssh root@192.168.41.246 '
  sed -i "s/^PIN_IFACE=.*/PIN_IFACE=none/" /etc/NetworkManager/dispatcher.d/50-backpack-relay-route &&
  chmod 755 /etc/NetworkManager/dispatcher.d/50-backpack-relay-route &&
  ip route del 39.107.55.13/32 2>/dev/null;
  systemctl restart backpack-relay'
```

- `PIN_IFACE=none` 之后脚本的职责变成「一有网卡上线就把残留的 /32 清掉」，所以装了旧版
  脚本的机器重连 Wi-Fi 也不会再把平台钉回 Wi-Fi；
- ⚠️ 安装时**把 dispatcher.d 里旧副本清出去**（2026-11-19 现场踩过）：
  `50-backpack-relay-route.bak-*` 这种带点的可执行文件**也被 NetworkManager 执行了**，
  它在我删完之后又把 /32 加回去 → 表面看「钉死 4G 不生效、路由自己跑回 wlp4s0」。
  `mv /etc/NetworkManager/dispatcher.d/*.bak* /root/dispatcher-backup/` 后路由才稳定；
- 代价：4G 上行 0.25~0.6Mbps 时 relay 会把 `enx…` 判成慢链路、**一步压到极省流档
  `320x180@8/200k`**（约 2~3fps），约 90MB/小时流量；
- ⚠️ **先量 4G 上行再决定压不压档**（2026-11-19 现场实测这块板子 **8.5Mbps**）：
  够快就在 unit 里加 `Environment=RELAY_SLOW_IFACES=`（空 = 不按网卡名一刀切），
  这样平台流量固定走 4G、画质仍按页面档位 `light`（720p15/1000k）起流，不够再自适应降；
  只有 0.3~0.6Mbps 才保留默认的 `enx,wwan,usb`。
- **页面「系统设置 → 视频中继 → 按上行带宽自动降档」必须开着**，否则会按你选的档位
  （1000k）硬推，在 0.3Mbps 链路上必然卡。开着时平台下发的起点档位（省流 500k）也不会
  把慢链路判定覆盖掉：relay 会把起点拉回极省流档（不会每次开页面先卡 5~10s）；
- **不需要** `nmcli ... ipv4.never-default yes`：默认路由本来就是 4G（metric 100）优先于
  Wi-Fi（600），删掉 /32 就够了；设了反而让「4G 挂了」变成彻底没有出网；
- 回滚：`sed -i "s/^PIN_IFACE=.*/PIN_IFACE=wlp4s0/" …` + `systemctl restart backpack-relay`；
  实施实录（实测数据、踩过的坑、时间线）见 [`backpack-4g-pin-2026-11-19.md`](backpack-4g-pin-2026-11-19.md)；
- 验收：`ip route get 39.107.55.13` 应是 `via 10.128.x.x dev enx…`；板端日志只有一次
  `平台出口网卡：enx…`，之后**不再出现** `平台出口网卡 A → B`（那就是「Wi-Fi 又抖了一次」）。

> `ssh root@192.168.41.246` 走的是 Wi-Fi 网段的直连路由，不受这条 /32 影响，改完照样能连。

## 四、正式环境与设备客户端的联动检查

发布会话结束后，按这条链路验证一遍（不改数据，只看状态）：

```bash
# 1) 正式环境健康
curl -s http://39.107.55.13:3008/api/health | python3 -m json.tool

# 2) 客户端在线（.246 本机看日志）
ssh root@192.168.41.246 'journalctl -u robodog-device-client -n 5 --no-pager'

# 3) 中台台账同步（控制台 :3007 → 设备管理，或直接看库）
ssh root@39.107.55.13 'sqlite3 /opt/hz/rust-admin/zentai/data/users.db \
  "select device_id,status,device_ip,park_code,update_time from dog_device
   where is_deleted=0 order by update_time desc limit 5;"'
```

三处对不上时，排查顺序：客户端日志「注册成功/断开重试」→ 业务平台
`journalctl -u rust-admin-robodog` 的 `sent task dispatch` / 心跳看门狗 →
中台 `dog_device` 的 `update_time`。

---

## 五、常见问题

| 现象 | 原因 / 处置 |
| --- | --- |
| 目标机 `GLIBC_2.34 not found` | 必须用 musl 静态构建（`build.sh` 已默认）；不要直接 `cargo build` |
| 客户端 `GLIBC_2.39 not found` | 用 `build-aarch64.sh`（zigbuild 按 2.35 链接），别用普通交叉编译 |
| 正式环境打不开 3000 | 中台在 **3007**，3000 被 frps 占用；3005/3100 已被同机其它业务占用 |
| 业务平台报「无法校验设备分配关系」 | `zentai.env` 与 `robodog.env` 的令牌不一致，或只有地址没有令牌 |
| 客户端起来了但平台看不到 | 检查 `[server] url` 是否 `ws://39.107.55.13:3008`；`journalctl` 里找「设备注册成功」 |
| 任务下发后立刻「异常」 | 设备未绑园区 / 本体离线（`body_online=false`）/ 定位未就绪，原因在任务事件里 |
| 想在没有真机时验证全链路 | 本机 `--robot mock`（见 `business/client/README.md`），能看到真实 5000/5001/5009 报文 |
| 现场 journald 里看不到报文了 | 新版客户端把周期推送（`1315/1317/1325/1327/5009`）降到 TRACE，只保留应答类报文；看全量加 `RUST_LOG=robodog_device_client=debug,robodog_device_client::zhpro::client=trace`，或 `ROBODOG_FRAME_DUMP=/var/log/robodog-frames.jsonl` |
| 改了前端没生效（正式） | 正式环境前端由 Rust 进程托管，必须 `push.sh` 重新打包；`--skip-web` 不会更新前端 |
| 客户端「正在连接业务服务」之后没有任何日志、平台一直显示离线 | **`.246` 双默认路由**：机器人网卡 `eth0`（netplan，`via 192.168.234.1`，无 metric）抢了 wifi 的 DHCP 默认路由，出网流量被丢进机器人网关。排查 `ip route get 39.107.55.13`，修复见下节 |
| `scp` 报 `dest open ... Failure` | 目标二进制**正在运行**（ETXTBSY），传成 `.new` 再 `mv` |
| 平台提示「本体 SDK 节点未就绪（sdk_node=false）」 | 本体侧问题，不要先重启算法服务：先看 `.234` 的 `robot_sdk_node.stdout`（是否刷 `Model/transport not ready`）再看 `.1` 的 `dog_task` 与 `df -h /dev/shm`，完整链路与修法见 [`robodog-body.md`](robodog-body.md) §4 |
| 平台定位「未就绪」/「重新定位」报 4013 超时 / 位置 0,0 | 算法机（`.234`）的 `robot-alg-manager` 卡在等 `/robot_type`（`.1` 的机型上报）。先确认 `.1` 稳定，再 `ssh robot@192.168.234.234 'sudo systemctl restart robot-launch'`，然后点「重新定位」；完整判定与兜底见 [`robodog-body.md`](robodog-body.md) §8 |
| 任务全部回 `13897 capability busy` | 本体上还有未结束的任务（或本体栈崩了）。先按 [`robodog-body.md`](robodog-body.md) 看 `dog_task` 是否在崩溃循环，再考虑在官方 App 取消任务 / 重启本体栈 |
| 一下发导航任务，`sdk_node` 与 `estop` 每 5~15 秒抖一次、进度卡在 0/N | `.1` `dog_task.stdout` 里的 `Fast CDR ... NavigationState_. Not enough memory in the buffer stream` | 两机 `robots_dog_msgs` 版本不一致（`.234` 0.9.8 / `.1` 0.9.0），只能厂商升级；**期间用官方 APK 执行巡检任务**。证据与问题单见 [`robodog-issues-2026-11-14.md`](robodog-issues-2026-11-14.md) §3、§5 |

---

## 六、发布检查清单

- [ ] `cargo test` / `cargo clippy --all-targets -- -D warnings`（backend、business/server、business/client）
- [ ] `cd frontend && pnpm lint`、`cd business/web && pnpm typecheck`
- [ ] 正式环境：`push.sh` → 三个 unit `active`（含 mediamtx）→ `:3007` 200 → `:3008/api/health` 正常 → 控制信道日志
- [ ] 客户端：`build-aarch64.sh` 符号校验通过 → 备份旧二进制 → `systemctl restart` → 「设备注册成功」
- [ ] 控制台设备管理里该设备「在线待命」、心跳刷新
