# 机器狗业务模块（dog）

中台保留 **地图、模型、媒体、参数配置** 四个资源域的增删改查与首页统计，并新增
**设备台账与用户分配**（设备接入、指令下发仍在业务平台）。

> 园区、任务、路线以及设备接入、指令下发、服务编排由仓库内的 `business/` 独立业务平台
> （Rust 后端 + Vue 控制台，见 `business/README.md`）负责。业务平台把设备同步到中台
> `dog_device` 台账，由中台管理员批量分配用户；业务平台用中台账号登录后只看到
> 自己管辖的设备与设备采集的地图。`business/server` 会直接读取中台 `dog_map` 表，
> 两边 SQLite 文件路径可通过 `ROBODOG_BACKEND_DB` 配置。

---

## 1. 组成

| 层 | 位置 |
| --- | --- |
| 后端业务代码 | `backend/src/business/dog/{map,media,model,config,statistics,device}/` |
| 后端路由 | `backend/src/api/routes.rs`（每个子域一个 `dog_*_routes`，统一挂 `require_auth`） |
| 远程终端（中台侧） | `backend/src/business/dog/device/shell/`（连接注册表 `hub` / 台账 `store` / WS + HTTP `handlers`） |
| 远程终端（现场代理） | `business/shell-agent/`（独立二进制 + 独立 systemd unit，见 `deploy/shell-agent/shell-agent.service`） |
| 服务装配 | `backend/src/app.rs` → `App::build_state_with_token_store` |
| 数据库迁移 | `.../7_create_dog_tables.sql`、`.../19_add_map_file_fields.sql`、`.../22_add_map_baseline_*.sql`、`.../23_add_map_dimensions.sql`、`.../24_drop_retired_dog_tables.sql`、`.../25_drop_command_services_tables.sql`、`.../26_add_map_park.sql`、`.../27_add_device_management.sql`（重建 `dog_device` / `dog_user_device`）、`.../29_add_map_device_code.sql`、`.../31_add_media_origin_fields.sql`（媒体来源字段 + 参数配置预置 `media_picture_dir` / `media_frames`）、`.../38_create_shell_exec.sql`（远程终端执行台账）、`.../32_media_sha_plain_unique_index.sql` + `.../33_media_sha_index_repair.sql`（sha256 去重键用**普通**唯一索引：正式机 sqlite3 3.7 不认 partial index）、`.../34_add_media_capture_switch.sql`（预置 `media_capture_enabled=0`，航点自动采集默认关）、`.../35_add_map_share.sql`（`dog_map_share`：地图分享给其他设备，不用重新建图）、`.../37_add_map_markers.sql`（`dog_map_marker`：垃圾桶 / 消防栓 / 灭火器 / 其他标注，只存平台、不进地图包） |
| 菜单 | `backend/migrations/p_sys/9_add_dog_menus.sql`、`.../21_remove_retired_dog_menus.sql`、`.../22_remove_command_services_menus.sql`、`.../27_add_device_management_menu.sql` |
| 前端页面 | `frontend/src/views/dog/{map,media,model,config,device}/` |
| 前端请求封装 | `frontend/src/api/dog{Map,Media,Model,Config,Statistics,Device}.ts` |
| 首页仪表盘 | `frontend/src/views/welcome/index.vue` + `frontend/src/api/dogStatistics.ts` |
| 在线手册 | `frontend/src/views/manual/admin.md`（管理员）、`developer.md`（接口对接） |

每个子域内部固定分层：`domain.rs`（请求/VO/字段映射）、`entity.rs`（SeaORM 实体）、`repository.rs`（SQL/条件构造）、`service.rs`（业务编排与错误映射）、`handlers.rs`（HTTP 层）、`mod.rs`。地图域额外有 `share_entity.rs`（`dog_map_share`，地图分享给多台设备的多对多关系）。

---

## 2. 数据表

| 表 | 说明 | 关键字段 |
| --- | --- | --- |
| `dog_map` | 地图基线版本 | `map_name`、`map_type`、`file_name`、`file_path`、`file_format`、`file_size`、`remarks`、`user_id`(创建者)、`map_version`、`frame_id`、`crs`、`map_origin`、`resolution`、`floors`、`road_count`、`nogo_count`、`map_status`(草稿/部分标定/已发布/已归档)、`map_hash`(上传时计算的 SHA-256)、`map_width`/`map_height`、`publish_time`、`park_code`/`park_name`(业务园区归属，可选)、`device_code`(上报该地图的设备编号，可选)；地图以 `.zip` 包上传，文件落盘到 `<upload_dir>/maps/`。上传时后端解析 PGM/YAML 并回写 resolution/origin/尺寸/哈希，表单值与包内容冲突会被拒绝。发布后版本不可变 |
| `dog_map_share` | 地图分享（多对多） | `map_id`(中台 `dog_map.id`)、`device_code`(共享给哪台设备，与 `dog_map.device_code` 同口径)、`user_id`(操作人)；`(map_id, device_code)` 唯一索引覆盖软删除行，重复分享恢复旧行。分享不复制地图包，只让同一张图可被其他设备使用、且其管理者可见 |
| `dog_map_marker` | 地图标注点位（垃圾桶 / 消防栓 / 灭火器 / 其他） | `map_id`、`marker_type`(`trash`/`hydrant`/`extinguisher`/`other`)、`marker_name`(可选备注名)、`x`/`y`(栅格像素坐标，左上角原点)、`remarks`、`user_id`；**只存平台，不写进地图包、不改 `map_hash`、不随「下发到狗体」同步给本体**（已发布地图也能加）。整表替换：不在提交列表里的软删除 |
| `dog_model` | 模型 | `model_name`、`model_type`、`file_name`、`file_path`、`file_format`、`file_size`、`remarks` |
| `dog_media` | 媒体 | `media_name`、`media_type`、`media_path`、`media_size`、`remarks`；迁移 31 起还有来源字段：`device_code`、`park_code`、`plan_id`、`point_index`、`captured_at`、`source`(`ai-patrol`/`manual`)、`sha256`(去重键)。图片落盘 `<upload_dir>/media/<设备>/<计划>/pt<n>/<sha256>.<ext>` |
| `dog_config` | 参数配置 | `config_name`、`config_value`、`description`；媒体相关预置项：`media_picture_dir`（板端存证目录）、`media_frames`（每航点固定帧数）、`media_capture_enabled`（**巡检到点自动采集总开关，默认 `0` 关**；关着只写告警证据图，不攒训练数据） |
| `dog_device` | 设备台账（业务平台同步） | `device_id`(业务设备编号)、`device_name`、`model`、`status`、`firmware`、`device_ip`、`park_code`/`park_name`、`user_id`(创建者) |
| `dog_user_device` | 设备-用户分配（多对多） | `user_id`、`device_id`(dog_device.id)、`is_deleted` |
| `dog_command_audit` | 设备指令审计（中台控制面留痕） | `user_id`/`username`(操作人)、`device_code`、`action`、`request_id`(幂等键，唯一)、`params`、`status`(pending/succeeded/failed)、`result`、`message`、`latency_ms` |
| `dog_shell_exec` | 远程终端执行台账（独立 shell 代理，**与设备指令分开**） | `exec_id`(唯一)、`device_code`、`user_id`/`username`(操作人)、`command`、`cwd`、`status`(running/succeeded/failed/timeout/cancelled/interrupted)、`exit_code`、`output_text`(截断后 64 KiB)、`output_bytes`、`truncated`、`duration_ms`、`error`；默认保留 30 天 |

所有表都有 `id`（主键，创建时由服务端生成）、`create_time`、`update_time`、`is_deleted`（软删除标记），查询一律带 `is_deleted = 0`。

已删除的表：`dog_park`、`dog_task`、`dog_route_library`、`dog_workflow`、`dog_command`、`dog_services`。
`dog_device` / `dog_user_device` 在迁移 24 删除后由迁移 27 按新结构重建。

---

## 3. 接口

完整清单、请求字段与调用示例见 **`frontend/src/views/manual/developer.md`**，速查：

```text
GET    /api/<module>/getPage        分页（current/size + 各模块筛选项）
GET    /api/<module>/getAll         全量
POST   /api/<module>                新增
GET    /api/<module>/{id}           详情
PUT    /api/<module>/{id}           修改
DELETE /api/<module>/{id}           软删除
POST   /api/dogMap/upload           上传 .zip 地图包（multipart：file + mapInfo）
GET    /api/dogMap/{id}/image       地图栅格 PNG + 分辨率 / 原点
GET    /api/dogMedia/{id}/image     单张预览（JSON + base64 data URL；手工登记的行返回 404）
GET    /api/dogMedia/{id}/file      下载单张原图（attachment；手工登记的行返回 404）
GET    /api/dogMedia/export         批量下载 zip（ids 或筛选条件；原图 + manifest.json；上限 200 张 / 100MB）
POST   /api/dogMap/{id}/restore       恢复原图：编辑版栅格换回建图原图 + 清空遥控器编辑记录
POST   /api/dogMap/{id}/forbidden     禁止区域：整表替换（栅格刷占据 + edit_info 同步）
GET    /api/dogMap/{id}/markers       地图标注点位（垃圾桶 / 消防栓 / 灭火器 / 其他，平台独有）
POST   /api/dogMap/{id}/markers       设置标注点位：整表替换（不写地图包、不同步狗体）
POST   /api/dogMap/{id}/edit        橡皮擦：按像素笔画改写包内 model.pgm 噪点
POST   /api/dogMap/{id}/push        把编辑后的地图下发到狗体（本体）并重新载图
POST   /api/dogMap/{id}/share       把地图分享给其他设备使用（`deviceCodes` + `mode: append|replace`）
GET    /api/dogMap/{id}/shares      当前分享给了哪些设备
DELETE /api/dogMap/{id}/share/{deviceCode}  取消分享给单台设备（幂等）
POST   /api/dogMap/{id}/publish     发布地图版本（记录发布时间）
POST   /api/dogMap/{id}/newVersion  派生下一个版本（草稿，可编辑 / 覆盖包，确认后 publish）
GET    /api/dogStatistics/all       地图 / 模型 / 媒体 / 参数配置总量与本周曲线
GET    /api/dogStatistics/allType   上周 / 本周数量趋势

GET    /api/dogDevice/getPage       设备分页（deviceId/deviceName/status/parkCode/userId）
GET    /api/dogDevice/getAll        设备全量（含已分配用户）
POST   /api/dogDevice               新增设备
POST   /api/dogDevice/upsert        业务平台按 deviceId 幂等同步设备
GET    /api/dogDevice/{id}          设备详情
PUT    /api/dogDevice/{id}          修改设备
DELETE /api/dogDevice/{id}          软删除设备
GET    /api/dogDevice/users         可分配用户下拉
GET    /api/dogDevice/byCode/{code} 按设备编号查询（业务平台内部使用）
POST   /api/dogDevice/{id}/syncMaps  中台手动触发设备同步地图
POST   /api/dogDevice/{id}/command  中台向设备下发指令（经业务平台转发；`同步媒体` 会按参数配置自动带上 `pictureDir`/`frames`/`requestId`，审计先停在 pending）
POST   /api/dogDevice/{id}/tasks    中台给设备下发一条巡检任务（选路线 + 计划时间）
GET    /api/dogDevice/{id}/runtime  设备运行态只读视图（在线/任务/进度/电量）
GET    /api/dogDevice/{id}/mediaSyncStatus  最近一次「同步媒体」的状态（pending / succeeded / failed + 进度文案 + `stale`）
POST   /api/dogDevice/assignUsers   批量分配 { deviceIds, userIds, mode: append|replace }
POST   /api/dogDevice/unassignUsers 批量解除分配 { deviceIds, userIds }

# 远程终端：现场 **独立** 的 shell 代理（不走业务平台、不经过设备客户端）
GET    /api/dogDevice/{id}/shell/status            代理在线状态 + 机器信息 + 正在跑的命令 + 最近历史
POST   /api/dogDevice/{id}/shell/exec              下发一条命令（异步，只回 execId；`[dog] shell_token` 未配置 = 未启用）
GET    /api/dogDevice/{id}/shell/exec/{execId}     增量读输出（`?afterSeq=`；已回收的命令回 `replay=true` 的整段输出）
POST   /api/dogDevice/{id}/shell/exec/{execId}/cancel  取消（现场 SIGKILL 整个进程组）
GET    /api/dogDevice/shell/ws                     现场 shell 代理拨入（WebSocket，共享服务令牌，不经过 JWT）

# 发布包：中台托管安装包，设备用**一次性签名 URL**自己下载（通道只执行命令，不传字节）
GET    /api/dogDevice/{id}/releases                可下发的包列表（大小 / sha256 / 更新时间 / upgradeAction=按包名推断的升级目标）
POST   /api/dogDevice/{id}/releases/dispatch       {name, action?, unit?, postInstall?} → 经终端通道执行「下载 → sha256 校验 → 安装」，回 execId（action 省略=按包名推断升级目标）
GET    /api/dogDevice/release/{name}?exp=&sig=     设备侧下载（签名 + 15 分钟有效，支持 Range 断点续传，不经过 JWT）

# 业务平台专用（共享服务令牌 x-service-token，不走 JWT）
GET    /api/dogInternal/devices/assignments  设备台账 + 分配关系（批量）
POST   /api/dogInternal/devices/upsert       设备台账幂等同步
DELETE /api/dogInternal/devices/{deviceCode} 删除设备台账（幂等）
POST   /api/dogInternal/maps/exists          地图 id 是否仍存在（业务平台判重）
POST   /api/dogInternal/maps/upload          地图包回传（multipart：file + mapInfo）
GET    /api/dogInternal/media/config         板端媒体目录 / 固定帧数 / 采集开关（参数配置页，业务平台 60s 缓存）
POST   /api/dogInternal/media/upload         航点 AI 存证图片回传（multipart：单张 JPG/PNG 或 zip 批量；按 sha256 去重）
POST   /api/dogInternal/media/sync-status    「同步媒体」进度 / 结论回报（写 dog_command_audit，供设备页轮询）
GET    /api/dogDevice/control-plane/ws       反向控制信道（WebSocket，业务平台拨入）
```

### 3.0.1 地图编辑与写回狗体

中台地图页的「地图」按钮打开预览 / 橡皮擦弹窗（`dogMap/{id}/image` +
`dogMap/{id}/edit`）：坐标是栅格像素坐标，擦除值 `254` = 可通行（默认）、
`205` = 未知。擦除值**按笔画记录**（`strokes[].value`，缺省回退请求体
`eraseValue`）：同一次编辑允许先擦成可通行再擦成未知，撤销/重绘/保存都不能
把旧笔画改成当前选中的值。

弹窗支持**视图旋转**（90° 一档，顺时针 / 逆时针）：只转显示，栅格、`yaml`、原点、
分辨率、`map_hash` 全都不动，下发和遥控器侧与旋转前完全一致。旋转后橡皮擦 /
禁止区域的落点由前端逆变换回**栅格像素坐标**再提交；直角旋转下轴对齐矩形转回去
仍是轴对齐的，所以禁区自身的 `rotation` 依旧写 0（遥控器只认轴对齐那块）。

本体回传的地图包通常同时有两份栅格：根目录 `map.pgm`（建图**原始地图**）和
`map_edit/map.pgm`（遥控器**编辑后的地图**）。平台预览、尺寸/分辨率解析、
橡皮擦与下发一律以 `map_edit/` 为准；包内没有 `map_edit/`（例如手工上传的
ROS `model.pgm` 包）时才退回 `model.pgm` / `map.pgm`。编辑只改写编辑版，
根目录原始 `map.pgm` 一个字节都不动；`yaml` 与其余条目原样保留，`map_hash`
按新包重算，旧包留在磁盘上。只有 `草稿` / `部分标定` 版本可编辑：
已发布 / 已归档请先 `POST /api/dogMap/{id}/newVersion` 派生一版**草稿**（可直接编辑 / 覆盖包），
确认后 `publish`。

⚠️ **刚建好图的地图上 `map_edit/` 只有 `map.yaml`，没有 `map_edit/map.pgm`**
（栅格要等遥控器第一次编辑才生成）。这种包第一次做橡皮擦 / 禁止区域时，平台会
**派生**一份 `map_edit/map.pgm`（内容 = 建图原图 + 本次编辑），根目录 `map.pgm`
照旧不动。2026-11-26 现场那两个坑就是漏了这一步：禁止区域直接报「这张地图没有
编辑版（手工上传的地图包）」存不进去；橡皮擦则写进了根目录，既毁掉「恢复原图」的
依据，又因为包内没有 `edit_info.json` 被遥控器下一次保存整体冲掉。
回归：`package::tests::forbidden_area_on_fresh_robot_package_derives_the_edit_raster` /
`erase_on_fresh_robot_package_derives_the_edit_raster`。

擦除的笔画还会**同时记进包内 `map_edit/edit_info.json`**（`erase_areas` 追加
`{x,y,r}` + 一条 `edit_ops{type:"erase",circles}`，像素坐标）：遥控器保存地图时按
「根目录 `map.pgm` + 这些擦除圆」重算栅格，不记的话它一保存就把平台的编辑整体冲掉。
只登记**擦成可通行 254** 的笔画——遥控器的橡皮擦只有这一种落值，`擦成未知 128`
表达不了（那类编辑只能靠栅格本身传达）。包内没有 `edit_info.json` 时，只有
`map_edit/` 存在才补一份；根目录栅格（老固件）不建档。

「禁止区域」（`POST /api/dogMap/{id}/forbidden`，请求体 `{ areas: [...] }`）是**整表替换**：
遥控器界面上那块红色禁区，结构是 `edit_info.json` 的
`forbidden_areas: [{id, center:{x,y}, width, height, rotation, kind:"area"}]`（像素坐标、
`rotation` 按弧度），栅格上把该矩形刷成 **`0`（占据）**，导航规划绕开；同时写一条
`edit_ops {type:"upsert_forbidden", area}`。提交的列表就是最终状态：不在列表里的按建图
原图还原那块像素，并清掉对应的 `upsert_forbidden`（否则遥控器保存时会把它画回来）。
`GET /api/dogMap/{id}/image` 会带回 `forbiddenAreas`，前端据此在预览里画出红块。

「恢复原图」（`POST /api/dogMap/{id}/restore`）把 `map_edit/map.pgm` 换回根目录的
**建图原图**，并把 `map_edit/edit_info.json` 重置成空记录——遥控器保存时按「根图 +
擦除圆」重算栅格，不清空它的编辑历史，下次一保存就把作废的擦除又画回来。
状态约束同橡皮擦（只有草稿 / 部分标定可恢复，已发布请先派生新版本）；只改平台侧的包，
写回本体仍需「下发到狗体」。设备客户端识别这种包（编辑版栅格与根目录栅格逐字节相同
且无擦除圆）后**覆盖**本体的编辑记录，而不是合并。

编辑完点「下发到狗体」（`POST /api/dogMap/{id}/push`，也可在地图列表「更多」里触发）
才会真正写回机器人，链路：

```text
中台 POST /api/dogMap/{id}/push
  → 反向控制信道 push-map（或直连 POST /api/zentai/devices/{code}/push-map）
     → 业务平台 apply_push_map
        ① 按 source_id 找到业务库 map_versions（未导入过就直接报错）
        ② 读中台最新包，暂存到业务 ingest 目录并刷新 file_path / map_hash / 尺寸
        ③ 下发「下发地图」指令（带 mapId / mapDir / packagePath / mapHash / requestId）
            → 设备客户端 GET /api/map-versions/{id}/package
            → 本体有 map_edit/ 就写 map_edit/map.pgm + map_edit/map.yaml，
              并把包内 edit_info.json 的擦除圆**合并**进本体的编辑记录
              （只追加、不覆盖遥控器自己的记录；解析不了就不写）；
              没有 map_edit/ 的老固件才写根目录 map.pgm + map.yaml（读回校验）
            → 4030 重新载图
            → 客户端回 command_result（requestId + ok + message）
        ④ 业务平台等设备真实回执（最长 60s）后才返回：
           成功 → 中台审计 succeeded，接口返回设备侧 message；
           失败 / 超时 → 返回 400，中台审计 failed，不再把「已送达」显示成「已下发」
```

设备必须在业务平台在线、本体上没有同名目录以外的猜测路径、且当前没有执行任务 /
建图，否则直接报错而不是「静默下发」。有 `map_edit/` 时只覆盖编辑版（外加合并
`edit_info.json` 的擦除圆），
根目录的原始 `map.pgm` / `map.yaml` 保持不变；`map.pcd` / `map.geojson` /
`nav_paths` 始终原样保留，不影响已有路线。

> 「下发地图」现在会等设备真正写回并重新载图后才返回；如果本体急停、任务占用、
> 写文件失败或 60s 内没回执，中台会显示具体失败原因，而不是只提示「已下发」。

- `module` ∈ `dogMap`、`dogMedia`、`dogModel`、`dogConfig`，均提供 `getPage` + `getAll`。
- 统计接口同样需要登录（`require_auth`）。

### 3.0.2 地图分享（同一张图给多台设备用）

一张地图可以分享给多台设备，**不复制地图包、不新建地图记录**：

- `dog_map.device_code` 仍然只记「上报（采集）这张图的设备」，分享关系落在
  `dog_map_share`；上报设备本身天然可用，不进分享表（提交里带它会被忽略）。
- 前端：地图列表「更多 → 分享设备」打开 `MapShareDialog`，多选设备（`/api/dogDevice/getAll`
  的设备台账）后一次保存（`mode: replace`，清空即取消全部分享）。列表新增「共享设备」列。
- 分享后：
  - **可见性**：分配给目标设备的中台用户也能在地图列表 / 详情里看到这张图（只读）；
    `GET /api/dogMap/getPage` 的 `deviceCode` 过滤同时匹配上报设备与分享设备。
  - **下发**：「下发到狗体」的目标设备 = 上报设备 + 分享设备，前端按设备列成多个下拉项；
    对未关联也未分享的设备下发会被拒绝（提示先分享）。
  - **写权限不变**：改 / 删 / 发版 / 擦除 / 覆盖地图包仍只认地图归属人（或管理员），
    分享不会把别人的地图变成可编辑的。
- 业务平台（`business/server` 的 `/api/map-versions/backend` 与 `import-backend`）也按同一口径
  放开：分享给「分配给当前中台账号的设备」的地图，目标设备的管理员在业务控制台里能看到并
  导入，不需要重新建图。业务平台读取前会先探测 `dog_map_share` 是否存在，旧库退回原行为。
- 删除地图时分享记录一并软删除（`repo.delete` → `delete_shares`）。

### 3.0.3 地图标注点位（垃圾桶 / 消防栓 / 灭火器 / 其他）

地图预览 / 编辑弹窗（`MapEditorDialog.vue`）的「标注」工具可以在图上点放提示图标：
垃圾桶 / 消防栓 / 灭火器 / 其他，仅用于在图上提示「这里有什么」，右侧列表可改备注名、
定位、删除；**按住已有图标拖动即可改位置**（改的是同一条记录的 `x` / `y`，不会变成
「删一个加一个」；拖动只在「标注」工具里生效，浏览 / 删除模式下不会误改）。

- **只存在平台，不同步给狗体**：标注落 `dog_map_marker`（`map_id` / `marker_type` /
  `marker_name` / `x` / `y` / `remarks`），**不写进地图包、不改 `map_hash`、
  也不随「下发到狗体」同步给本体**（本体既不认识也不需要）。所以它和禁止区域
  有两个关键区别：
  - **不受地图状态限制**：已发布 / 已归档的基线也能加标注（栅格与禁止区域仍然不可改）；
  - **保存后不需要下发**：前端只在栅格 / 禁止区域改过时才提示「下发到狗体」。
- 坐标与禁止区域同口径：**栅格像素坐标**（左上角原点、`y` 向下），前端按
  `resolution` / `origin` 换算成米展示。服务层按 `dog_map.map_width` / `map_height`
  校验越界（越界直接 400，不静默裁剪），类型只认 `trash` / `hydrant` /
  `extinguisher` / `other`。
- 接口（都要登录，写权限只认地图归属人 / 管理员）：
  - `GET /api/dogMap/{id}/markers` → `[{ id, markerType, markerName, x, y, remarks }]`；
  - `POST /api/dogMap/{id}/markers`，请求体 `{ markers: [...] }`，**整表替换**
    （保留已有 `id`、新增的 `id` 缺省 / 0、不在列表里的软删除）；
  - `GET /api/dogMap/{id}/image` 也会带回 `markers`，弹窗一次请求拿到底图 +
    禁止区域 + 标注。
- 删除地图时标注一并软删除。回归：`tests/business/dog_map_marker_tests.rs`
  （`markers_never_touch_the_map_package` 就是「不用于狗体同步」那条红线）。

### 3.0 地图归属园区与上报设备

园区台账在 `business/` 业务平台（`parks` 表），中台不建园区表、不做外键约束，
`dog_map` 只保存业务侧的 `park_code` / `park_name`（均可空）：

- 设备端建图回传时，业务平台会把设备绑定的园区随 `mapInfo` 写入
  （`parkCode` / `parkName`），因此每张机器人地图都自带园区归属。
  **设备尚未绑定园区时不传这两个字段**（`NULL`）：地图先按「设备地图」入库，
  设备绑定人之后在业务控制台创建园区时再把这张图认领给园区，中台地图跟着改。
- `GET /api/dogMap/getPage` 支持 `parkCode` 精确过滤；`GET /api/dogMap/getAll` 同样返回这两个字段。
- 上报设备：`dog_map.device_code` 保存采集这张地图的设备编号（业务平台
  `devices.device_id`），同样由业务平台随 `mapInfo.deviceCode` 写入，中台不建外键、
  也不校验设备是否存在。前端地图列表显示该编号，`deviceCode` 查询参数按模糊匹配过滤；
  手工上传的地图为空（列表显示「手工上传」），派生新版本时自动继承。
- 这两个字段只代表「采集 / **主归属**园区」：业务平台允许**多个园区把同一张地图绑为
  各自基线**（`parks.map_version_id` 各指各的，`map_versions.park_id` 仍是那张图的主
  归属），所以中台看到 `parkCode` 不要当成「只能属于这一个园区」。
- 业务平台拉取地图（`business/server` 的 `/api/map-versions/backend`）时可按 `parkCode` 过滤，
  导入业务库时未指定园区也能按 `parkCode` 自动回填。
- **发布语义**：`POST /api/dogMap/{id}/publish` 把「草稿 / 部分标定」一律推进为「已发布」
  并写 `publish_time`（「部分标定」只是入库时的标定完整度，发布 = 人工确认可用），
  同时把**同一张本体图**（同 `device_code` + 同 `map_name`）的旧已发布版本归档——
  「发布」= 这张图的新版本生效，历史版本退役成 `已归档`。
  业务平台会通过 `sync_map_statuses` 跟随这个状态（启动 + 30s 扫描 + 地图列表 10s 节流），
  所以中台发布后业务平台显示「已发布」、园区基线显示「已标定」。
  **地图状态只有中台一个主库**：业务平台不再自己改状态 / 归档（`publish_map` 现在只做
  「把已发布的图设为园区基线」，非已发布直接 400）。
- **同步（遥控器改完 → 中台）的版本规则**：带 `id` 的 `/api/dogMap/upload`（含内部接口）
  按状态分流，不再直接 400：
  - 目标记录是 `草稿` / `部分标定` → **原地覆盖**（同一 id、同一版本号）；
  - 目标记录是 `已发布` / `已归档` → 已发布版本不可变，**自动新建下一个版本**
    （`map_version` 自动 +1、状态 `部分标定`、备注写明由哪个版本派生），等发布后生效。
  业务平台跟着这个结果走：中台返回新 id → 业务库也新增一行（`source_id` 指新版本），
  旧行继续指向旧版本（路线 / 任务还引用它）；只有「中台那条记录被删了」的重传才复用
  原业务行。业务库的版本号直接取中台返回的 `mapVersion`。
- 编号对照：业务库 `map_versions.id` 是 `ROS-MAP-<首次入库时的 dog_map.id>@版本`，
  地图在中台删掉后重传时业务编号不变、中台新 id 写回 `map_versions.source_id`。
  因此**两边对图看 `source_id` / 地图名称 / 设备编号**，不看业务编号里的数字；
  中台地图列表已增加「地图编号」列，业务控制台地图基线详情里也有直达链接。
- 历史地图没有园区信息，落为 `NULL`，不影响现有查询。

### 3.1 设备地图同步

中台设备列表的「同步地图」按钮调用 `POST /api/dogDevice/{id}/syncMaps`：

0. 反向（业务平台 → 中台）走 `/api/dogInternal/maps/upload`，用共享服务令牌鉴权，
   **不需要中台账号**：业务平台不再持有任何中台口令，也没有会话过期问题；
1. 中台用 `[dog] business_api_url` + `APP_DOG__BUSINESS_API_TOKEN` 调用业务平台
   内部接口 `POST /api/zentai/devices/{deviceId}/sync-maps`；
2. 业务平台向在线设备下发 `同步地图` 指令；
3. 客户端用 4012 拉取本体地图列表，先查询业务库已同步的 `source_ref`
   （`GET /api/map-versions/synced-sources?deviceId=...`），
   只从文件服务下载缺失地图并回传；**不要求设备已绑定园区**；
4. 自动回传（4001）与手动同步共用 ingest，服务端按 `deviceCode + sourceRef`
   二次判重，重复请求返回 `{ skipped: true }`。

判重不能只看业务库：中台才是地图主库，某张图在中台被删掉（`dog_map.is_deleted = 1`）后，
业务库里的历史行不能算「已同步」，否则设备端永远跳过、中台列表里也永远看不到这张图。
因此业务平台在返回 `synced-sources` 前会调 `POST /api/dogInternal/maps/exists` 复核
（只传 `map_versions.source_id`，中台只回 id），中台已删除的路径重新交给设备上传；
ingest 侧同样先复核：中台已删就走正常上传并把业务行指向新的 `dog_map.id`，
**业务地图 id 保持不变**（路线 / 任务通过 `map_version_id` 引用它）。
中台不可达时退回旧行为（按业务库记录判定已同步），不把网络抖动放大成整机重传。

业务平台需配置 `ROBODOG_SERVICE_TOKEN`，值与中台 `APP_DOG__BUSINESS_API_TOKEN` 一致。

### 3.2 设备控制面（指令 / 任务 / 运行态）

中台**不持有设备 WebSocket 连接**，设备注册与连接都在 `business/` 的 `/ws/device`。
中台承担的是控制面：授权、审计、统一入口；真正的载荷组装与下发在业务平台。

中台提供两种传输，**调用方无感知**（返回形状完全一致），按部署形态自动选择：

```text
① 反向信道（内网部署，业务平台只能出站）
业务平台 ──dial(出站)──▶ 中台 GET /api/dogDevice/control-plane/ws
        ◀── request 帧（command / task / runtime / sync-maps）──
        ──── result 帧（ok / error）──────────────▶

② 直连 HTTP（同网部署 / 已打通的入站）
中台 → POST /api/zentai/devices/{device_code}/command（或 /tasks）

两条链路都落到业务平台的同一实现：
   services::apply_command / apply_task / runtime_snapshot
   → dispatch.rs 组装航点/航段/地图绑定 → 已有 WS 连接下发
```

- **信道优先**：中台只要检测到有业务平台拨入（`control_channel.online()`）就走信道，
  断线瞬间自动回退到 HTTP；两条都不可用时返回明确错误，不会静默丢弃。
  「同步地图」（`syncMaps`）同样走这条信道，内网部署时不会失效。
- **中台零配置**：信道是业务平台主动拨入，中台不需要知道业务平台地址。
  业务平台侧配 WS 地址 + 共享令牌，两项任一为空 → 不建信道，继续用 HTTP 直连模式。
  这两项可以走环境变量（`ROBODOG_ZENTAI_WS_URL` + `ROBODOG_SERVICE_TOKEN`），
  也可以写进 `business/server/server.toml` 的 `[zentai] ws_url` / `service_token`
  （优先级：环境变量 > 文件 > 默认值）。
- **鉴权**：握手请求头带 `x-service-token`，与中台 `APP_DOG__BUSINESS_API_TOKEN` 一致；
  不一致直接 401，连升级都不会发生。
- **回执超时 8s**（`control_channel::DEFAULT_TIMEOUT`）：超时报错并把审计记为
  `failed`，不会显示成「已下发」。业务平台的重连退避 1s→30s 指数增长。
- **授权**：管理员可操作全部设备，普通用户只能操作 `dog_user_device` 里分配给他的设备；
  业务平台会用中台分配关系再做一次校验。
- **审计**：每次下发在 `dog_command_audit` 留痕（操作人、设备、指令、参数、结果、耗时）。
  业务平台的 `task_events` 里也会记操作人，两侧可对账。
- **幂等**：前端/调用方为一次操作生成 `requestId`，重试时原样回传。中台命中
  `dog_command_audit.request_id` 直接回放上次结果，业务平台命中 `zentai_requests`
  同样回放——设备不会收到两条相同指令。
- **未送达必须报错**：设备不在线时业务平台返回 4xx，中台把审计记为 `failed`，
  不会把「未送达」显示成「已下发」。
- **指令白名单**：`开始巡检`/`暂停任务`/`继续任务`/`召回充电`/`远程接管`/`释放接管`，
  与业务平台 `teleop::BUSINESS_COMMANDS` 对齐；`同步地图` 仍走独立接口。
- 运行态接口只读，不做幂等与审计。

> 反向（中台 → 设备）只有这一条路。不要把设备的 `/ws/device` 迁到中台：载荷依赖业务库
> `routes.route_data`，迁过去会引入 SQLite 双写与急停/遥控的额外一跳延迟。
> 反向控制信道（`/api/dogDevice/control-plane/ws`）只跑控制面消息，不转发设备帧。
>
> 急停 / 遥控不走中台：那是秒级安全动作，必须留在业务平台本地控制台的直连路径上。

### 3.3 数据权限

`dog_map` 与 `dog_device` 都带 `user_id`：地图按“谁创建谁可见”做行级隔离，
**分配给自己的设备上报的地图（`dog_map.device_code`）与分享给「分配给自己的设备」的地图对普通用户只读可见**；
设备按 `dog_user_device` 分配关系隔离（一个设备可分配给多个用户）。模型 / 媒体 / 参数配置为全局共享。

| 操作 | 普通用户 | 管理员 |
| --- | --- | --- |
| 新增地图 | `user_id` 由服务端从 JWT 写入（忽略请求体） | 同左；可通过 `mapInfo.ownerUserId` 指定归属 |
| 地图列表 / 详情 | `user_id = 当前用户`，或该图的上报设备 / 分享设备分配给了自己；否则 404 | 全部 |
| 地图修改 / 删除 / 发布 / 擦除 | 仅 `user_id = 当前用户` | 全部 |
| 地图分享 / 取消分享 | 仅 `user_id = 当前用户`，且目标设备需分配给自己 | 允许，设备不限 |
| 设备列表 / 详情 / 修改 / 删除 | 仅被分配的设备 | 全部 |
| 设备分配 / 解除分配 | 拒绝 | 允许，支持批量 |
| 首页统计 | 全部资源总量 | 同左 |

管理员判定：用户拥有内置角色 `p_sys_role.code = '110'`（`sysadm`，种子角色 id 1）。判定在 `require_auth` 中完成，`RequestUser { user_id, username, is_admin }` 同时写入请求与响应 extensions。

`DataScope`（`common/data_scope.rs`）是统一的过滤载体：`owner_filter()` 对管理员返回 `None`，对普通用户返回 `Some(user_id)`。

---

## 4. 运行约定

- **鉴权**：除 `/api/token*` 外全部接口需要 `Authorization: Bearer <token>`（Redis 存储会话，见 `system/auth`）。
- **响应**：`{ code: 10200, msg: "success", data }`；分页 `data` 为 `{ records, total, current, size }`。
- **字段命名**：请求/响应使用小驼峰（登录接口 `/api/token` 例外，为 snake_case）。
- **时间**：数据库存 UTC，响应统一转北京时间（UTC+8）字符串；查询区间按北京时间解析。
- **数据库迁移**：启动时先清理 `seaql_migrations` 中“文件已删除”的历史记录，再执行待应用迁移。删除业务迁移后老库仍可平滑升级。
- **主键生成**：dog 业务统一使用 `common::util::generate_id()`（毫秒 + 原子递增）。
- **上传目录**：`backend/config/config.toml` 的 `[dog] upload_dir`（默认 `data/device_uploads`），地图包存放在其 `maps/` 子目录；该目录只由地图上传使用。
- **菜单**：左侧菜单由数据库驱动（`p_sys_menu` + `p_sys_role_menu`），保留的一级菜单为 设备管理、地图管理、模型管理、媒体资源、参数配置。菜单图标使用离线图标，需在 `frontend/src/components/ReIcon/src/offlineIcon.ts` 注册。

---

## 5. 当前限制 / 待补功能

| 项 | 现状 |
| --- | --- |
| 设备接入 | 已迁移到 `business/`；根后台不提供 WebSocket / 设备 token / 文件上传接口 |
| 设备台账 | 业务平台通过 `/api/dogDevice/upsert` 单向同步到中台；中台侧只维护分配关系，不反向覆盖业务运行状态 |
| 指令下发 | 中台有控制面入口（`/api/dogDevice/{id}/command` 与 `/tasks`，带审计与幂等），实际下发由 `business/` 业务平台完成；中台不持有设备连接 |
| 文件上传 | 仅地图包有上传接口；模型 / 媒体的管理页面仍只填写路径 |
| 地图状态 / 版本 | **状态只有中台一个主库**（草稿 / 部分标定 / 已发布 / 已归档），业务平台只照搬；园区基线只能选中台「已发布」的图（当前基线原样提交时例外）。版本由中台在同步时决定：未发布原地覆盖，已发布自动新建下一版 |
| 按钮级权限 | 已初始化 `dog_*_find` 权限码并挂到超级管理员角色，但页面暂未使用 `v-auth` 做按钮控制 |
