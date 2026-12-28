# 开发对接手册

本手册面向需要调用管理后台接口的开发者。所有接口均由 Rust 后端（axum + sea-orm + SQLite）提供，管理后台通过 Vite 代理把 `/api` 转发到 `http://127.0.0.1:3000`。

> 园区、设备、任务、路线、指令下发与服务编排已由 `business/` 独立业务平台承载，中台不再提供这些接口。

## 1. 服务地址与环境

| 环境     | 地址                                                           |
| -------- | -------------------------------------------------------------- |
| 后端     | `http://127.0.0.1:3000`（端口见 `backend/config/config.toml`） |
| 管理后台 | `pnpm dev` 后访问 Vite 输出地址，`/api` 自动代理到后端         |

数据库文件为 `backend/data/users.db`（SQLite），服务启动时自动执行 `backend/migrations` 下的 SQL 迁移。

---

## 2. 认证

### 2.1 获取 token

```http
POST /api/token
Content-Type: application/x-www-form-urlencoded
```

| 参数         | 必填 | 说明                                                                                                                |
| ------------ | ---- | ------------------------------------------------------------------------------------------------------------------- |
| `username`   | 是   | 用户名                                                                                                              |
| `password`   | 是   | 密码密文。为 AES-128-CBC + ZeroPadding 后的 Base64 字符串（与管理后台登录页一致，参考 `frontend/src/utils/aes.ts`） |
| `grant_type` | 是   | 固定 `password`                                                                                                     |
| `scope`      | 是   | 固定 `server`                                                                                                       |

响应（成功）：

```json
{
  "success": true,
  "data": {
    "avatar": null,
    "username": "admin",
    "nickname": "管理员",
    "roles": [1],
    "permissions": ["110"],
    "access_token": "eyJhbGciOi...",
    "refresh_token": "eyJhbGciOi...",
    "expires": "2025-11-05 20:00:00",
    "user_id": 1
  }
}
```

> 注意：`/api/token` 的响应字段是 **snake_case**（`access_token` / `refresh_token`），与管理后台其它接口的驼峰字段不同。

### 2.2 访问其它接口

除 `/api/token`（及刷新接口）外，所有接口都必须携带：

```http
Authorization: Bearer <access_token>
```

### 2.3 刷新 / 注销 / 校验

| 接口                                 | 方法 | 说明                                                                                             |
| ------------------------------------ | ---- | ------------------------------------------------------------------------------------------------ |
| `/api/token/refresh/{refresh_token}` | GET  | 用 refresh token 换新的 `accessToken`（响应为驼峰字段 `accessToken`/`refreshToken`/`expiresIn`） |
| `/api/token/logout`                  | GET  | 注销当前 token（需 Bearer）                                                                      |
| `/api/token/check_token`             | GET  | 校验 token 是否有效（需 Bearer）                                                                 |
| `/api/sysUser/info`                  | GET  | 当前登录用户信息（需 Bearer）                                                                    |
| `/api/sysMenu/user-menu`             | GET  | 当前用户可见菜单树（需 Bearer）                                                                  |

---

## 3. 通用约定

### 3.1 响应结构

```json
{ "code": 10200, "msg": "success", "data": {} }
```

- `code = 10200` 表示成功，其它值为错误码（HTTP 状态码同步为非 2xx）。
- 分页接口的 `data`：

```json
{ "records": [], "total": 0, "current": 1, "size": 10 }
```

### 3.2 请求体

除登录接口使用表单外，其余接口均为 `Content-Type: application/json`，字段使用 **小驼峰**（如 `mediaName`、`mapName`）。

### 3.3 其它约定

- 所有删除均为 **软删除**（`is_deleted = 1`），查询接口不会返回已删除数据。
- 时间字段在响应中统一为 **北京时间** 字符串 `YYYY-MM-DD HH:mm:ss`；查询条件 `beginTime` / `endTime` 也按北京时间解析（`YYYY-MM-DD` 或 `YYYY-MM-DD HH:mm:ss`，结束时间会自动补到当天 23:59:59）。
- 分页参数为 `current`（从 1 开始）与 `size`，默认 `1` / `10`。
- 主键 `id` 在创建时由服务端生成，客户端无需传入。
- 地图按创建者做数据隔离：普通用户只能读写 `userId = 当前用户` 的记录（详情 / 修改 / 删除他人数据返回 404）；管理员（角色编码 `110`）不受限制。`userId` 由服务端从 token 写入，请求体传了也会被忽略。
- 模型、媒体、参数配置为共享资源，不做用户级隔离。

---

## 4. 中台业务接口

### 4.1 模型 `/api/dogModel`

| 接口                    | 方法               | 说明                                                                |
| ----------------------- | ------------------ | ------------------------------------------------------------------- |
| `/api/dogModel/getPage` | GET                | `modelName`、`modelType`、`beginTime`、`endTime`、`current`、`size` |
| `/api/dogModel/getAll`  | GET                | 全量列表                                                            |
| `/api/dogModel`         | POST               | 新增，`modelName` 必填                                              |
| `/api/dogModel/{id}`    | GET / PUT / DELETE | 详情 / 修改 / 软删除                                                |

字段：`modelName`、`modelType`、`fileName`、`filePath`、`fileFormat`、`fileSize`、`remarks`、`createTime`、`updateTime`。

### 4.2 媒体 `/api/dogMedia`

| 接口                       | 方法               | 说明                                                                                                                                                               |
| -------------------------- | ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `/api/dogMedia/getPage`    | GET                | `mediaName`、`mediaType`、`deviceCode`、`planId`、`source`、`beginTime`、`endTime`、`current`、`size`                                                              |
| `/api/dogMedia/getAll`     | GET                | 全量列表                                                                                                                                                           |
| `/api/dogMedia`            | POST               | 新增，`mediaName` 必填                                                                                                                                             |
| `/api/dogMedia/{id}`       | GET / PUT / DELETE | 详情 / 修改 / 软删除                                                                                                                                               |
| `/api/dogMedia/{id}/image` | GET                | 单张预览：`{ image: "data:image/jpeg;base64,...", contentType, size }`；手工登记（无文件）返回 404                                                                 |
| `/api/dogMedia/{id}/file`  | GET                | 下载单张原图（`attachment`，`media-<id>.jpg`）；手工登记（无文件）返回 404                                                                                         |
| `/api/dogMedia/export`     | GET                | 批量下载 zip：`ids=1,2,3`（勾选优先）或 `deviceCode`/`planId`/`source`/`mediaName`/`beginTime`/`endTime`/`size`；包内是原图 + `manifest.json`；上限 200 张 / 100MB |

字段：`mediaName`、`mediaType`、`mediaPath`、`mediaSize`、`remarks`、`createTime`、`updateTime`，
以及设备回传带上的来源字段 `deviceCode`、`parkCode`、`planId`、`pointIndex`、`capturedAt`、`source`。

### 4.2.1 航点 AI 存证回传（`同步媒体`）

板端每一轮航点 AI 识别会固定保存 N 帧到 `/media/media-data/picture/<计划>/pt<航点>/`，
中台设备页点「同步媒体」后：

```text
中台 →（参数配置 media_picture_dir / media_frames）→ 业务平台 → 设备 WS
  → 客户端把 <计划>/pt<航点>/ 下的图**全部**回传（单轮上限 200 张），每包 8 张打成 zip
    → POST {业务平台}/api/media/ingest (file=zip + mediaInfo.entries)
      → 业务平台转发 POST /api/dogInternal/media/upload（x-service-token）
        → dog_media + <upload_dir>/media/<设备>/<计划>/pt<n>/<sha256>.<ext>
          → 上传成功才删板端文件；同一张图（sha256）重复回传只留一条
```

下发接口只回「已下发」（审计 `pending`，`requestId` 随 `params` 下发到设备）。真实进度与
结论由设备客户端回报：`command_progress`（每包一次）→ 业务平台 →
`POST /api/dogInternal/media/sync-status`（`status=running`，审计仍 pending）；
`command_result` → 同上 `status=succeeded|failed` + `detail{drained,scanned,uploaded,deleted,remaining}`。
设备页轮询 `GET /api/dogDevice/{id}/mediaSyncStatus` 显示状态（`pending` 超过 10 分钟
返回 `stale=true` → 显示「无回报」）。

内部接口（业务平台专用，共享服务令牌 `x-service-token`）：

| 接口                                 | 方法 | 说明                                                                                                                                                                                                                                                                                                |
| ------------------------------------ | ---- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `/api/dogInternal/media/config`      | GET  | `{ pictureDir, frames }`（业务平台组装 `ai_start` 时取，缓存 60s）                                                                                                                                                                                                                                  |
| `/api/dogInternal/media/sync-status` | POST | `{deviceCode, requestId, status: running/succeeded/failed, message, detail}` → 写 `dog_command_audit`（只认 `同步媒体` 且设备编号要对得上）                                                                                                                                                         |
| `/api/dogInternal/media/upload`      | POST | multipart。**单张**：`file`=JPG/PNG + `mediaInfo{deviceCode,planId,pointIndex,capturedAt,source}` → `{created, media}`；**压缩包**：`file`=zip + `mediaInfo{deviceCode,entries:[{name,planId,pointIndex,capturedAt,remarks}]}` → `{created,total,failed,results:[{name,ok,created,mediaId,error}]}` |

### 4.3 参数配置 `/api/dogConfig`

| 接口                     | 方法               | 说明                                                    |
| ------------------------ | ------------------ | ------------------------------------------------------- |
| `/api/dogConfig/getPage` | GET                | `configName`、`beginTime`、`endTime`、`current`、`size` |
| `/api/dogConfig/getAll`  | GET                | 全量列表                                                |
| `/api/dogConfig`         | POST               | 新增，`configName` 必填                                 |
| `/api/dogConfig/{id}`    | GET / PUT / DELETE | 详情 / 修改 / 软删除                                    |

字段：`configName`、`configValue`、`description`、`createTime`、`updateTime`。

### 4.4 统计 `/api/dogStatistics`

| 接口                         | 方法 | 说明                                                          |
| ---------------------------- | ---- | ------------------------------------------------------------- |
| `/api/dogStatistics/all`     | GET  | 地图 / 模型 / 媒体 / 参数配置总量与本周每日新增、周同比百分比 |
| `/api/dogStatistics/allType` | GET  | 上周 / 本周四类资源的新增数量序列（各 7 天）                  |

`/api/dogStatistics/all` 返回 4 个对象，字段为 `name`、`value`、`percent`、`data`、`bgColor`、`color`、`duration`。

`/api/dogStatistics/allType` 返回 2 个对象（上周、本周），字段为 `mapCount`、`modelCount`、`mediaCount`、`configCount`。

### 4.5 地图 `/api/dogMap`

| 接口                                  | 方法               | 说明                                                                                                                                                                                                                                                                                                |
| ------------------------------------- | ------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `/api/dogMap/getPage`                 | GET                | `mapName`（模糊）、`mapType`、`mapStatus`、`fileName`（模糊）、`deviceCode`（模糊）、`parkCode`（精确）、`beginTime`、`endTime`、`current`、`size`                                                                                                                                                  |
| `/api/dogMap/getAll`                  | GET                | 全量列表（仅当前用户可见范围）                                                                                                                                                                                                                                                                      |
| `/api/dogMap`                         | POST               | 新增，`mapName` 必填；`mapType`、`parkCode`、`parkName`、`deviceCode`、`remarks`、`mapVersion`、`frameId`、`crs`、`mapOrigin`、`resolution`、`floors`、`roadCount`、`nogoCount`、`mapStatus`（草稿 / 部分标定）可选                                                                                 |
| `/api/dogMap/upload`                  | POST               | 上传 `.zip` 地图包（`multipart/form-data`）：`file` = 地图包，`mapInfo` = JSON 字符串，字段同新增；带 `id`（或 `mapId`）时原地覆盖已有地图的包与信息，否则新建；覆盖只允许草稿 / 部分标定的版本，已发布 / 已归档返回 400 并提示先派生新版本                                                         |
| `/api/dogMap/{id}/image`              | GET                | 返回地图包栅格图（PNG base64）与 `resolution` / `origin` / 宽高                                                                                                                                                                                                                                     |
| `/api/dogMap/{id}/edit`               | POST               | 橡皮擦：按笔画改写编辑版栅格（优先 `map_edit/map.pgm`，没有时才用 `model.pgm` / `map.pgm`）的噪点，并把**擦成 254 的笔画**记进包内 `map_edit/edit_info.json`（遥控器保存地图按「根图 + 这些擦除圆」重算，不记就会被它一保存冲掉），返回新 PNG、`mapHash` 与 `erasedPixels`。仅草稿 / 部分标定可编辑 |
| `/api/dogMap/{id}/restore`            | POST               | 恢复原图：`map_edit/map.pgm` 换回根目录建图原图，`map_edit/edit_info.json` 重置成空记录（遥控器的编辑历史一并作废），返回新 PNG 与 `mapHash`。只改平台侧的包，写回本体仍需 `push`；仅草稿 / 部分标定可用                                                                                            |
| `/api/dogMap/{id}/forbidden`          | POST               | 禁止区域（**整表替换**）：`{ areas: [{ id?, center: {x,y}, width, height, rotation }] }`，坐标/边长是栅格像素、`rotation` 按弧度；该矩形在编辑版栅格上刷成 `0`（占据），不在列表里的按建图原图还原，`edit_info.json` 的 `forbidden_areas` / `edit_ops` 同步替换。仅草稿 / 部分标定可用              |
| `/api/dogMap/{id}/markers`            | GET                | 地图标注点位（垃圾桶 / 消防栓 / 灭火器 / 其他）：`[{ id, markerType, markerName, x, y, remarks }]`，坐标为栅格像素。**只存平台**，不同步给狗体                                                                                                                                                      |
| `/api/dogMap/{id}/markers`            | POST               | 设置标注点位（**整表替换**）：`{ markers: [{ id?, markerType, markerName?, x, y, remarks? }] }`；不在地图包里、不改 `mapHash`、不随 `push` 同步，所以**已发布 / 已归档的地图也能加**；类型只认 `trash` / `hydrant` / `extinguisher` / `other`，越界坐标直接 400                                     |
| `/api/dogMap/{id}/push`               | POST               | 把编辑后的地图下发到狗体（本体）：`{ deviceCode?, requestId? }`，经业务平台 + 设备客户端写回本体并重新载图；`deviceCode` 缺省用上报设备，可选被分享的设备                                                                                                                                           |
| `/api/dogMap/{id}/share`              | POST               | 把地图分享给其他设备使用（不复制地图包、不新建地图）：`{ deviceCodes: ["RD-002"], mode: "append"\|"replace" }`；`replace` 以本次提交为准（空数组 = 清空分享）                                                                                                                                       |
| `/api/dogMap/{id}/shares`             | GET                | 当前分享给了哪些设备：`[{ mapId, deviceCode, createTime }]`                                                                                                                                                                                                                                         |
| `/api/dogMap/{id}/share/{deviceCode}` | DELETE             | 取消分享给单台设备（幂等，没分享过也返回成功）                                                                                                                                                                                                                                                      |
| `/api/dogMap/{id}/publish`            | POST               | 发布版本：状态推进为「已发布」（草稿 / 部分标定发布后都是已发布）并记录发布时间；业务平台会跟着同步状态                                                                                                                                                                                             |
| `/api/dogMap/{id}/newVersion`         | POST               | 基于当前版本派生下一个版本号（新版本是**草稿**：可继续编辑 / 覆盖地图包，确认后调 `publish` 发布）                                                                                                                                                                                                  |
| `/api/dogMap/{id}`                    | GET / PUT / DELETE | 详情 / 修改 / 软删除                                                                                                                                                                                                                                                                                |

- 地图包仅支持 `.zip`，保存到 `[dog] upload_dir` 下的 `maps/` 目录；响应中的 `fileName`、`filePath`、`fileFormat`、`fileSize` 由服务端写入。
- **园区归属**：`parkCode` / `parkName` 来自 `business/` 业务平台的园区台账（`parks.park_code` / `parks.park_name`），中台不建园区表、不做外键约束。设备端建图回传时由业务平台随 `mapInfo` 写入，业务平台可用 `parkCode` 反查某个园区下的地图；历史地图为空。
- **上报设备**：`deviceCode` 是采集这张地图的设备编号（业务平台 `devices.device_id`），同样由业务平台随 `mapInfo` 写入，中台只做冗余存储、不建外键。手工上传的地图可以留空；派生新版本时自动继承。
- 响应字段：`id`、`mapName`、`mapType`、`parkCode`、`parkName`、`deviceCode`、`sharedDeviceCodes`（分享给了哪些其他设备）、`mapData`、`userId`、`fileName`、`filePath`、`fileFormat`、`fileSize`、`remarks`、`mapVersion`、`frameId`、`crs`、`mapOrigin`、`resolution`、`floors`、`roadCount`、`nogoCount`、`mapStatus`、`mapHash`、`mapWidth`、`mapHeight`、`publishTime`、`createTime`、`updateTime`。
- **上传即解析**：后端优先从地图包内 `map_edit/map.pgm` / `map_edit/map.yaml`（遥控器编辑后的地图）解析 `resolution`、`origin: [x, y, yaw]`、像素宽高；没有编辑版时才用 `model.pgm` / `model.yaml`。同时计算整个 `.zip` 的 SHA-256 写入 `mapHash`、`mapWidth`、`mapHeight`。前端表单里的 `resolution` / `mapOrigin` 只用于校验：与包内容不一致会返回 400，留空则由服务端解析结果回写。
- **版本不可变**：版本一旦发布（`已发布`；未发布的 `部分标定` 也按不可变处理，避免刷掉现场正在用的包），`mapVersion`、`frameId`、`mapOrigin`、`resolution`、地图包不再允许修改；需要改这些字段时请 `newVersion` 派生一个**草稿**版本（新版本可直接编辑 / 覆盖包，确认后再 `publish`）。
- **写回狗体**：`POST /api/dogMap/{id}/push`，请求体 `{ "deviceCode": "RD-201", "requestId": "可选幂等键" }`（`deviceCode` 缺省用地图上的 `deviceCode`，没有上报设备时用第一个被分享的设备；目标必须是上报设备或被分享的设备，否则 400）。中台把 `mapId` 发给业务平台，业务平台刷新自己的地图包副本后向设备下发「下发地图」指令；设备客户端从 `GET /api/map-versions/{id}/package` 拉包，**本体有 `map_edit/` 时写 `map_edit/map.pgm` + `map_edit/map.yaml`（并把包内 `map_edit/edit_info.json` 的擦除圆合并进本体的编辑记录，只追加不覆盖），根目录的建图原始地图保持不动**；没有 `map_edit/` 的老固件才写根目录 `map.pgm` / `map.yaml`。写完读回校验，最后 4030 重新载图，并由客户端上报 `commandResult`。业务平台等待真实执行结果（最长 60s）后才返回：成功时 `data.result.message` 是设备侧结果；急停 / 任务占用 / 写文件失败 / 未回执返回 4xx，中台审计记 `failed`。
- **地图分享**：`POST /api/dogMap/{id}/share`，请求体
  `{ "deviceCodes": ["RD-002", "RD-003"], "mode": "replace" }`。分享不复制地图包，
  只是让同一张图也能被其他设备使用：分配给目标设备的中台用户能在地图列表里看到它（只读），
  `getPage` 的 `deviceCode` 过滤同时匹配上报设备与分享设备，下发时可选被分享的设备。
  `mode = append`（默认）只追加；`replace` 以本次提交为准，空数组 = 清空分享。
  `dog_map.deviceCode` 本身就是可用设备，提交里带它会被忽略。
- **橡皮擦**：`POST /api/dogMap/{id}/edit` 的请求体为
  `{ "strokes": [{ "points": [{ "x": 120.5, "y": 88 }], "radius": 6 }], "eraseValue": 254 }`，
  坐标是**栅格像素坐标**（左上角为原点，`x` 向右、`y` 向下，与 `/image` 返回的 `width` / `height` 同一坐标系）。
  弹窗里的「旋转视图」只转显示（90° 一档），提交的坐标仍是栅格像素坐标，
  地图数据 / 原点 / `map_hash` 一概不变。
  `eraseValue` 是擦除后写入的灰度值：`254` = 可通行（默认，用来擦掉自由空间里的噪点）、
  `128` = 未知（旧的 `205` 由服务端归一成 `128`）。平台页面只传 `254`（与遥控器一致，
  遥控器橡皮擦只写 254），`128` / `205` 仅为历史客户端保留。
  服务端只改写包内编辑版 `map_edit/map.pgm`（没有 `map_edit/` 时才改 `model.pgm` /
  `map.pgm`），并把擦成 `254` 的笔画追加进 `map_edit/edit_info.json` 的 `erase_areas` /
  `edit_ops`（遥控器保存地图时按「根图 + 这些擦除圆」重算，不记就会被它覆盖；擦成
  `128`「未知」表达不了，只改栅格）。**刚建好图的地图包**（`map_edit/` 里只有
  `map.yaml`、还没有 `map_edit/map.pgm`）第一次编辑时，服务端会从根目录原图
  **派生**一份 `map_edit/map.pgm`，根目录 `map.pgm` 仍然一个字节不动（禁止区域同样）。
  根目录原始地图与 `model.yaml` 等其余条目原样保留，落盘为新包并回写
  `filePath` / `mapHash` / 尺寸，旧包保留在磁盘上。仅 `草稿` / `部分标定` 可编辑，
  已发布 / 已归档返回 400（请在列表里点「新版本」派生一版草稿，编辑完再「发布」）；单次最多 2000 笔 / 20 万个采样点。
- **标注点位**：`POST /api/dogMap/{id}/markers` 的请求体为
  `{ "markers": [{ "id": 0, "markerType": "trash", "markerName": "东门垃圾桶", "x": 120.5, "y": 88 }] }`，
  `markerType` 只认 `trash`（垃圾桶）/ `hydrant`（消防栓）/ `extinguisher`（灭火器）/
  `other`（其他），坐标同样是**栅格像素坐标**。它是**整表替换**：保留已有 `id`、
  `id` 缺省 / 0 的是新增、不在列表里的会被软删除。
  ⚠️ 标注**只存在中台数据库**（`dog_map_marker`）：不写进地图包、不改 `mapHash`、
  也不会随「下发到狗体」同步给本体。因此它**不受地图状态限制**（已发布 / 已归档也能加，
  栅格与禁止区域仍然不可改），保存后也**不需要** `push`。

---

### 4.6 远程终端 `/api/dogDevice/{id}/shell/*`

中台设备页「更多 → 远程终端」用的接口。现场跑的是**独立**的 shell 代理
（`/opt/robodog/shell-agent`，自己的 systemd unit），它出站连中台：
**不经过业务平台、也不经过设备客户端** —— 客户端重启 / 升级 / 崩溃都不影响这条通道，
因为终端正是「客户端本身出问题」时要用的。

| 接口                                         | 方法 | 说明                                                                 |
| -------------------------------------------- | ---- | -------------------------------------------------------------------- |
| `/api/dogDevice/{id}/shell/status`           | GET  | `{enabled, allowed, online, agent{hostname,user,cwd,version,sinceSecs}, running[], recent[]}` |
| `/api/dogDevice/{id}/shell/exec`             | POST | `{command, cwd?, timeoutSecs?}` → `{execId}`（异步，只回受理）        |
| `/api/dogDevice/{id}/shell/exec/{execId}`    | GET  | `?afterSeq=` 增量输出；已回收的命令回 `replay=true` 的整段输出         |
| `/api/dogDevice/{id}/shell/exec/{execId}/cancel` | POST | 取消（现场 `SIGKILL` 整个进程组）                                 |
| `/api/dogDevice/shell/ws`                    | WS   | 现场代理拨入（`x-service-token`，不经过 JWT）                          |

约定：命令由 `/bin/sh -lc` 执行、stdin 接 `/dev/null`、不提供交互式 PTY（`vim` / `top`
请用 ssh）；输出超过上限只标 `truncated`；单条命令超时上限 `[dog] shell_timeout_secs`；
同一设备最多 3 条并发；每条命令落 `dog_shell_exec`（操作人 / 设备 / 命令 / 退出码 /
截断输出，保留 30 天）。中台没配 `APP_DOG__SHELL_TOKEN` 时 `enabled=false`，
`exec` 直接 400；默认只允许管理员（`[dog] shell_admin_only`），设备可见性沿用
`dog_user_device`。现场部署见 `business/shell-agent/README.md`。

### 4.6.1 发布包 `/api/dogDevice/{id}/releases/*`

终端通道**不传字节**（`exec` 没有上传帧，输出还有 256 KiB 截断），所以安装包走
「中台托管 + 设备自己下载」：

```text
运营 scp → <upload_dir>/releases/<pkg>（如 /opt/hz/rust-admin/zentai/data/device_uploads/releases/）
设备页「发布包」→ POST /api/dogDevice/{id}/releases/dispatch
  → 终端通道执行：curl -C - <签名 URL> && sha256sum -c - && install/restart
  → GET /api/dogDevice/release/<pkg>?exp=&sig=   （设备出站拉包，15 分钟有效）
```

| 接口 | 方法 | 说明 |
| --- | --- | --- |
| `/api/dogDevice/{id}/releases` | GET | `{dir, packages:[{name,size,sha256,updatedAt,upgradeAction}]}` |
| `/api/dogDevice/{id}/releases/dispatch` | POST | `{name, action?, unit?, postInstall?}` → `{execId, command, package, action, urlExpiresAt}` |
| `/api/dogDevice/release/{name}?exp=&sig=` | GET | 设备下载（HMAC 签名 + 有效期；支持 `Range`，响应带 `X-Package-SHA256`） |

升级目标由**包名**决定（页面只有一个「升级」按钮，`upgradeAction` 由后端按包名推断）：
含 `client` → `install-client`、含 `shell-agent` → `install-agent`、含 `backpack` →
`install-backpack-agent`；认不出的包名 `upgradeAction=null`，只能 `download`。下发时
`action` 省略 = 按包名升级，显式传的安装动作与包名不匹配回 400。
`action` 语义：`download`（只拉到 `/tmp/release/` 并校验）、`install-client`
（覆盖 `/opt/robodog/client/robodog-device-client` 并 `systemctl restart <unit>`）、
`install-agent`（终端代理自升级，`setsid nohup` detach，连接会断开几秒）、
`install-backpack-agent`（背包 Agent：覆盖 `/opt/xjpt/backpack_dashboard/backend`，
先打 `backend.bak-<时间>.tgz` 备份、保留 `cell_keys.json` / `*.jsonl` / `detect_jobs`，
重启 `backpack-agent` 后验 `is-active` + `/api/temp`；包顶层 `backend/`，可选
`frontend/`，**`rknn/` 模型不在里面**）、`custom`（校验通过后执行 `postInstall`）。**校验永远在安装之前**（`set -e` + `sha256sum -c`），
签名覆盖文件名，链接不能跨目录。下载地址默认按请求 `Host` 拼，可用
`[dog] release_base_url` 固定。

## 5. 调用示例

```bash
# 1. 登录（password 需替换为前端 AES 加密后的密文）
TOKEN=$(curl -s -X POST http://127.0.0.1:3000/api/token \
  -H 'Content-Type: application/x-www-form-urlencoded' \
  --data-urlencode 'username=admin' \
  --data-urlencode 'password=<AES_BASE64>' \
  --data-urlencode 'grant_type=password' \
  --data-urlencode 'scope=server' | jq -r '.data.access_token')

# 2. 分页查询模型
curl -s 'http://127.0.0.1:3000/api/dogModel/getPage?current=1&size=10' \
  -H "Authorization: Bearer $TOKEN"

# 3. 新增模型
curl -s -X POST http://127.0.0.1:3000/api/dogModel \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"modelName":"巡检模型","modelType":"detection","fileFormat":"onnx"}'

# 4. 分页查询地图
curl -s 'http://127.0.0.1:3000/api/dogMap/getPage?current=1&size=10' \
  -H "Authorization: Bearer $TOKEN"
```

---

## 6. 本地开发命令

```bash
# 后端（默认 3000 端口，启动时自动执行迁移）
cd backend && ./run.sh

# 前端
cd frontend && pnpm dev

# 后端自测
cd backend && cargo test && cargo clippy -- -D warnings
```

新增菜单/页面时需要同时维护：

1. `backend/src/api/routes.rs` 注册路由；
2. `backend/migrations/*` 中的菜单数据（左侧菜单由数据库 `p_sys_menu` 驱动，并需在 `p_sys_role_menu` 中授权）；
3. `frontend/src/views/**` 页面与 `frontend/src/api/*.ts` 请求封装，菜单的 `component` 字段需能在 `frontend/src/views` 下唯一匹配到 `index.vue`；
4. 若菜单用到的图标是离线图标，还需在 `frontend/src/components/ReIcon/src/offlineIcon.ts` 注册。

地图上传目录通过 `backend/config/config.toml` 的 `[dog] upload_dir` 配置（默认 `data/device_uploads`）。
