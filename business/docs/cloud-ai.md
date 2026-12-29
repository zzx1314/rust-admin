# AI 识别「云端视觉大模型」推理引擎（Aliyun DashScope）

2026-12 起，路线动作 / 实时视频的「AI 识别」可以按动作选择推理引擎：

| 引擎 | 值 | 说明 |
| --- | --- | --- |
| 本地 RKNN 模型 | `local`（默认，历史数据不写字段） | 板端 NPU `--serve` 推理进程，行为完全不变 |
| 云端视觉大模型 | `cloud` | 复用同一个 `scene` 的类别目录，把抓帧发到阿里云 DashScope OpenAI 兼容接口，返回 boxes 后走**同一套** `detect` / `plan_hit` / 数量核对 / 证据图 / 媒体归档 |
| 本地优先 + 云端确认 | `hybrid` | 先用本地 RKNN 跑：**没检出**或**最高置信度 ≥ `DASHSCOPE_HYBRID_HIGH_CONF`** 不请求云端；命中但置信度低才把这一帧发云端确认，以云端结果为准（云端失败退回本地结果） |

用途：现场想验证本地模型（或某个场景的类别定义）时，给同一个航点 / 实时视频面板切到
「云端视觉大模型」，在相同停留时长、相同类别、相同阈值下跑一遍，结论进入相同的任务
时间线 / 告警 / 存证，方便对照。

## 配置（板端 `backpack_dashboard/backend/config.py`）

| 环境变量 | 默认 | 说明 |
| --- | --- | --- |
| `DASHSCOPE_API_KEY` | 空 | 阿里云 DashScope API Key（**敏感，不要写进仓库**） |
| `DASHSCOPE_API_KEY_FILE` | `backend/dashscope_api_key` | 没配环境变量时读这个文件（建议 `chmod 600`，已 gitignore） |
| `DASHSCOPE_API_URL` | 现场 workspace 的 `.../compatible-mode/v1` | OpenAI 兼容 base URL（换地域 / 工作空间改它） |
| `DASHSCOPE_MODEL` | `qwen3.8-omni-flash` | 板端默认模型名（支持图像输入；空 / 没选模型时用它） |
| `DASHSCOPE_MODELS` | `qwen3.8-omni-flash,deepseek-v4.1-flash-1214` | 可选模型清单（逗号分隔）：平台「云端模型」下拉用它；`DASHSCOPE_MODEL` 排最前 |
| `DASHSCOPE_TIMEOUT_SECS` | `45` | 单次请求超时（秒）；多帧多目标生成较慢（2048 token ≈ 28s），30s 会贴超时 |
| `DASHSCOPE_MIN_INTERVAL_SECS` | `2.0` | 两次云端请求最小间隔；间隔到了把攒下的多帧一起发 |
| `DASHSCOPE_BATCH_MAX_FRAMES` | `4` | 一次请求最多带几张图（DashScope 多图输入；`1` = 退回每路只留最新一帧） |
| `DASHSCOPE_BATCH_WINDOW_SECS` | `1.0` | 攒帧窗口（秒）：从这一批第一帧进缓冲起，攒满窗口或攒满最大帧数就发请求；`0` = 有帧就发 |
| `DASHSCOPE_MAX_TOKENS` | `1536` | 模型返回 JSON 的最大 token（普通模型；单帧多目标长 reason 1024 也可能截断；多帧每多一帧再加 768） |
| `DASHSCOPE_ENABLE_THINKING` | `0`（关） | 是否让云端模型思考。请求体顶层带 `enable_thinking: false`（DashScope 非标准字段，raw JSON 直接放顶层，相当于 OpenAI SDK 的 `extra_body`）；设 `1` 打开 |

请求为非流式 OpenAI Chat Completions，带结构化输出 `response_format: {"type":"json_object"}`
（提示词里已要求只输出一个 JSON 对象）；不再使用 SSE。
| `DASHSCOPE_REASONING_MIN_TOKENS` | `3072` | **推理模型**（名称含 `deepseek` / `reason` / `thinking`）的最小输出预算：它先输出 `reasoning_content` 与正文共用 `max_tokens`，512 时 `finish_reason=length` 且正文为空；实际取 `max(MAX_TOKENS, 本值)` |
| `DASHSCOPE_HYBRID_HIGH_CONF` | `0.75` | 混合引擎（`hybrid`）高置信度阈值：本地通过 `conf` 过滤后的最高分 ≥ 它就不请求云端；低于它才发云端确认 |
| `DASHSCOPE_TEMPERATURE` | `0` | 云端采样温度：识别 / 计数默认低温求稳，减少同一画面结果漂移 |
| `DASHSCOPE_LABEL_NOTE_MAX_CHARS` | `500` | 标签说明长度上限（与前端输入框 / `ai_label_memory` 的 500 字一致；服务端与客户端 `parse_label_notes` 也放宽到 500） |
| `DETECT_FIRELANE_GATE` / `DETECT_FIRELANE_OVERLAP` | `1` / `0.10` | 消防通道占用几何门禁（`fire-lane`）：只输出与 `FirelaneArea` 重叠 ≥ 阈值（分母为障碍物面积）的障碍物（车/电动车/路障等），不含行人与通道区本身；旁边停车不再误报。**模型没回 `FirelaneArea` 时原样放行**（2026-12-25 航段 2→3 模型只回 Car 被门禁清空成「未检出」）；只勾 `FirelaneArea` 时退回纯框区域显示；设 `0` 关闭 |
| `DETECT_PARKING_GATE` | `shadow` | 停车规范类标签（未规范停车/违停/占道等）的**结构化 evidence 门禁**：云端提示词要求每条检出带 `evidence`（`full_stall_visible` / `side_lines_visible` / `front_line_visible` / `wheel_or_body_cross_line` / `occupies_lane` / `in_parking_area`），板端按保守规则裁决——只有明确占用通道、不在车位内、或有可见侧边线/完整车位且压线才保留；仅前端 T 标/透视倾斜/无 evidence 一律视为无法举证。`shadow`（默认）只写 `kind=parking_gate` 日志不丢框；`1`/`enforce` 才真正过滤；`0`/`off` 关闭。2026-12-25 AL-2922（白色 SUV 完整在车位内因广角透视被误判） |
| `DASHSCOPE_LOG_FILE` / `_MAX_BYTES` / `_RAW_CHARS` | `backend/cloud_ai_log.jsonl` / `8MB` / `2000` | 云端请求排查日志（jsonl，按大小轮转 `.1`）：每次请求一行，含 `task/cam/model/帧数/耗时/finish_reason/content_chars/parse_ok/逐帧 boxes/judge_reason/cloud_error` + 原始回复截断；`_emit` 过滤成 0 框/门禁丢框再写 `kind=detect_filter`。写失败不影响识别，不记 API Key |
| `DASHSCOPE_HYBRID_RECALL_INTERVAL_SECS` | `0` | `hybrid` 漏报兜底：默认 0 = 本地无检出不上云（省流量）；设正数（如 10）后本地持续无检出时每 N 秒送 1 帧给云端复核，云端检出则采用 |
| `DETECT_CLOUD_COUNT_AGG` | `median` | `engine=cloud` 的点级数量任务：多帧采样取「总框数最接近中位数的一帧」做结论，避免单帧幻觉多框把 `found_count` 定死；本地 / `hybrid` 仍取最大帧，设 `max` 可恢复 |
| `DETECT_LEG_TRACK_SAME_CAM` / `_VELOCITY` / `_MIN_HITS` | `1` / `1` / `1` | 航段数量跨帧跟踪稳健性：`SAME_CAM=1` 不同相机不互相关联（归一化坐标跨相机没有几何意义）；`VELOCITY=1` 按 track 速度外推下一帧位置再关联（抵消机器狗行进造成的框平移断轨，`DETECT_LEG_TRACK_PREDICT_MAX_GAP_SECS` 默认 3s、`DETECT_LEG_TRACK_MAX_SPEED` 1.5 归一化/秒）；`MIN_HITS` > 1 时只算命中 ≥ N 帧的 track（本地 3fps 可设 2 压单帧误检，但只露 1 帧的目标会漏计） |

> 默认模型仍是 `qwen3.8-omni-flash`；它的免费额度会用尽（HTTP 403
> `insufficient_quota: Free quota exhausted`），这时可在平台改选
> `deepseek-v4.1-flash-1214`（支持图像输入，有免费额度；推理模型需要的
> `max_tokens` 更高，见上表）。模型返回 `HTTP 200` 才算成功，额度耗尽 / 不可用由
> `cloud_error` 暴露。

### 选择云端模型（平台可选，2026-12 起）

- 配置：`DASHSCOPE_MODELS` 是候选清单，`DASHSCOPE_MODEL` 是默认；`cloud_ai.public_info()`
  返回 `model`（默认）与 `models`（清单），`GET /api/detect/tasks` / `status.cloud` 都带；
  平台 `GET /api/ai/scenes` 的 `cloud` 字段从设备上报的模型目录快照里汇总（取最新一份），
  路线编辑器离线也能选。
- 路线动作字段 `aiCloudModel`（空 = 板端默认）→ 平台 `ai_start.models[*].model` /
  顶层 `model`（客户端代调与直连两条路都带）→ 设备客户端 → 板端
  `/api/detect/start|config` 的 `model` / `models[*].model`；
- 实时视频面板「云端模型」下拉直接带顶层 `model`（`engine=cloud|hybrid` 时生效）；
- 板端 `detect.py` 的 `_norm_models` 把模型名存进每个槽（`cloud_model`），云端 worker
  用它请求；运行中改模型（`/api/detect/config`）会重建云端槽（worker 线程里的模型是
  固定的，热更新只改别名 / 阈值）；状态 `models[*].cloud.model` 报实际在用的模型。
- **不静默换模型**：显式选了某个模型就原样发；板端不可用时接口回 `cloud_error`
  （失败安全仍返回 0 框，不影响本地模型与巡检）。没选（字段空）才用板端默认。

### 自定义标签说明与告警「判断原因」（云端 / 混合引擎）

- 路线动作（Web）在「类别判定说明」下可以为**已勾选的内置类别和自定义标签**各填一句
  `aiLabelNotes`（`{标签: 补充说明}`，最多 500 字；实时视频 AI 面板同样支持内置类别说明）；
  提示词同时内置「反例边界」约束（蒸汽/白雾之于烟雾、灯光/夕阳/红色物体之于火焰等拿不准宁可不报）
  与二维透视几何约束（广角/低机位/侧视角会让平行线汇聚、车身显得倾斜，不能据此推断
  真实三维朝向/角度；证据不足或需要猜测宁可不报）；识别「未规范停车/违停/占道」类标签时
  再追加停车判定边界（完整停在车位内、未压线/跨线/占道时，即使画面里车身因视角显得
  倾斜也不算违规；只看到车位前端 T 形标记、没有完整侧边线时禁止判「未与标线平行」）；
  火焰模型包的版本别名通道（`fire - v1/v2 ...`）在云端提示词、解析和 `_emit` 里统一归并为 `fire`
  并对重叠框去重（本地 C++ 通道下标契约不动）；链路：动作 `aiLabelNotes` →
  `ai_start.models[*].labelNotes`（+ 顶层 `labelNotes`）→ 板端 `/api/detect/start|config`
  的 `model(s)[*].labelNotes` → `cloud_ai.build_prompt()`，写进提示词当判定依据。
  本地 RKNN 引擎忽略该字段（模型包类别固定）。
- 云端提示词要求模型输出两级 `reason`（中文，**不限制字数**，不再 30 字 / 120 字截断）：
  顶层 `reason` 是**一句话总结本帧所有检出**（所有类别、每处实例的位置 / 数量 / 状态
  都要覆盖，不能只描述一处）；每条检出各自的 `reason` 说明这一处（同类别多处实例要
  分别写清位置，不能复用同一句）。板端把顶层总结作为 `detect.judge_reason` /
  `plan_hit.judge_reason` 优先下发，`reasons` 里同类别多处原因用 `；` 合并，逐框
  `reason` 放进 `boxes[*].reason`（注意 `plan_hit.reason` 仍是「窗口结束 / 计划切换」
  原因，两者别混）。设备客户端 / 平台都优先把 `judge_reason`（整体总结）写进告警
  「判断原因」，逐框 `reason` 只是兜底，告警正文不再按 120 字截断。
- 设备客户端把 `reason` / `judge_reason` 回传成 `ai_detect.reason` / `ai_alert.reason`；
  平台写进 `alerts.content`：`（判断原因：…）`，因此企业微信卡片正文与自动工单的
  「告警内容」都自带这句话（`without_evidence_path` 只去掉板端证据路径）。本地模型
  没有 `reason` 时正文保持原样。
- 实时视频面板同样可以把自定义标签说明随 `/api/detect/start|config.labelNotes` 下发；
  该模式没有告警链路。

板端部署方式（任选其一，别把 key 提交到 git）：

```bash
# 方式 A：放板端本地文件（推荐，权限 600）
printf '%s\n' 'sk-...' > /opt/xjpt/backpack_dashboard/backend/dashscope_api_key
chmod 600 /opt/xjpt/backpack_dashboard/backend/dashscope_api_key
systemctl restart backpack-agent

# 方式 B：写进 systemd EnvironmentFile（文件不存在时不会报错）
printf 'DASHSCOPE_API_KEY=sk-...\nDASHSCOPE_MODEL=qwen3.8-omni-flash\nDASHSCOPE_MODELS=qwen3.8-omni-flash,deepseek-v4.1-flash-1214\n' \
  > /etc/robodog/backpack-agent.env
chmod 600 /etc/robodog/backpack-agent.env
systemctl restart backpack-agent

# 验证（不会返回 key，只返回 available / model）
curl -s 127.0.0.1:8000/api/detect/tasks | python3 -m json.tool | grep -A6 '"cloud"'
```

> ⚠️ API Key 一旦在聊天 / 工单 / 截图里出现过，就当已泄露处理，到阿里云控制台轮换后再填。

## 请求与解析

- `POST {DASHSCOPE_API_URL}/chat/completions`，请求头 `Authorization: Bearer <key>`；
- **多帧批量**：DashScope 一条消息支持多张图片，`cloud_ai.detect_frames()` 把一批
  （最多 `DASHSCOPE_BATCH_MAX_FRAMES` 张）按顺序放进同一个 `content`（每张前有
  `第 N 帧：` 文字 + `image_url`），只发一次请求；提示词要求模型按帧返回
  `{"frames":[{"frame":1,"reason":"...","detections":[...]}, ...]}`（`frame` 从 1 起，
  没检出的帧也要保留空 `detections`）。`detect.py` 云端 worker 按相机把连续帧攒批：
  从这一批第一帧进缓冲起等满 `DASHSCOPE_BATCH_WINDOW_SECS` 或攒够
  `DASHSCOPE_BATCH_MAX_FRAMES` 张，再受 `DASHSCOPE_MIN_INTERVAL_SECS` 限流发一次请求；
  worker 把逐帧结果放进 `cloud["results"]` 队列，调度端每 tick 取一帧消费。
  3 fps 巡检时 ≈ 1 个请求带 3~4 帧，请求数不变但处理的帧数翻倍；单帧 `detect()`
  保留原接口（内部走 `detect_frames([jpg])`）；
- 内容：图片 `data:image/jpeg;base64,...` + 文本提示词（列出该场景 / 动作勾选的类别英文
  `name` 与中文 `zh`），`"modalities": ["text"]`（非流式，兼容普通 JSON）；
- 单帧要求模型返回严格 JSON：`{"detections":[{"label":"<name>","confidence":0.9,"box":[x1,y1,x2,y2]}]}`；
  多帧返回 `{"frames":[{"frame":1,...,"detections":[...]}, ...]}`（也兼容 `detections`
  每条自带 `frame` 分组；模型仍按单帧格式回时整个结果归到最新一帧，不会错位到旧帧）；
  解析兼容 ```json 代码块、SSE 流式增量、`counts` 只给数量（生成占位框）、0~1 / 0~1000 /
  像素坐标；未知类别 / 列表外类别直接忽略；
- 使用 JPEG SOF 解析帧尺寸，不依赖 Pillow / OpenCV。

## 失败安全（红线）

- 未配置 key / 网络失败 / HTTP 4xx5xx / 模型返回非法 JSON → `cloud_ai.detect()` **仍然返回
  `ok=true` + 0 个框**，只记限流日志并在 `status.cloud` / `models[*].cloud.error` 展示原因；
  **绝不抛异常、绝不打断本地模型与巡检任务**；
- **但错误必须进任务事件流**：`detect` SSE 事件带 `engine` / `cloud_model`，失败时带
  `cloud_error`（`hybrid` 退回本地结果时也挂上）；客户端把它转成 `ai_error`，平台写一条
  `task_events`（`AI 识别调用失败：…（云端推理 HTTP 403: Free quota exhausted (insufficient_quota)）`，
  同一窗口 / 动作 / 模型 / 同一错误只写一条），**不落告警、不建工单、不推企业微信**。
  额度用尽时以前现场只能看到「没找到目标」，现在时间线上能直接看出是云端没调成功；
- 云端推理在独立 worker 线程里跑，不阻塞本地 RKNN 调度；同一模型一个 worker，每个相机
  把连续帧攒批（最多 `DASHSCOPE_BATCH_MAX_FRAMES` 张，攒批窗口 `DASHSCOPE_BATCH_WINDOW_SECS`），
  两次请求间隔 ≥ `DASHSCOPE_MIN_INTERVAL_SECS`；缓冲只保留最新 max 帧，不堆旧帧；
- 云端槽没有本地推理进程；`engine=cloud` 时不需要板端 `yolov8_detector` 可执行文件（但仍需要
  ffmpeg 抽帧）；故障不影响其他动作的本地模型。

## 航段数量核对（`scope=leg` + `check_type=count`，2026-12 起）

航段不能用「3 帧采样取最大」当整段结论，也不能拿单张静态图当凭据：

- **整段累计不早结算**：`detect.py` 对 `scope=leg` 的 count 计划不提前置 `done`，
  窗口收口（到达下一个航点 / 终态 / 取消）才用 `leg_count.LegCounter.snapshot()` 出
  `plan_hit` / `plan_miss`；收口前会把云端 worker 已完成但未被调度 tick 取走的结果
  `drain` 算进来。
- **单帧先去重**：`cloud_ai._dedup_boxes` 仅抑制同一实例的重复框（同 label + IoU ≥
  `DASHSCOPE_DEDUP_IOU` + 面积比 ≥ `DASHSCOPE_DEDUP_AREA_RATIO`），并排/堆叠的真实
  目标不合并；`counts` 占位框（`synthetic`）不去重。
- **跨帧口径**（`DETECT_LEG_COUNT_MODE`）：
  - `unique`（默认）= 整段不同目标数：**同相机**（`DETECT_LEG_TRACK_SAME_CAM`，不同相机
    归一化坐标没有几何意义、不互相关联）+ 同 label + 时间窗 ≤ `DETECT_LEG_TRACK_MAX_GAP_SECS`
    + 面积比接近 +（IoU ≥ `DETECT_LEG_TRACK_MIN_IOU` 或中心距 ≤ `DETECT_LEG_TRACK_MAX_DIST`）
    归同一 track；机器狗行进时按 track 速度外推预测位置再关联（`DETECT_LEG_TRACK_VELOCITY`，
    外推最多 `PREDICT_MAX_GAP_SECS`=3s，避免自运动断轨重复计数）；`DETECT_LEG_TRACK_MIN_HITS`
    > 1 只算命中 ≥N 帧的 track（默认 1 保持老行为）；多帧请求提示词要求每条检出带 `track`
    整数编号（同目标跨帧相同），count 任务的批量请求还会带上上一批最后一帧作**锚帧**
    （`DASHSCOPE_TRACK_ANCHORS` 默认 1）让模型跨批保持编号；同一 `(batch, track)` 强制归
    同一目标，跨批沿用同编号只在 2× 门限内放宽（防编号重置撞号）。
  - `max` = 全程单帧最大同时可见数（不跨帧合并）。
  - 多类别动作的 `found_count` 仍是各 label 合计（count 任务建议只勾一个类别）。
- **带框标记视频**（`ai_video.py`，默认开）：窗口期间保留模型真正判过的帧（有检出的帧
  全留，空帧按 `DETECT_LEG_VIDEO_FPS` 降密，上限 `DETECT_LEG_VIDEO_MAX_FRAMES`，超出均匀
  降采样），收口后台线程逐帧画框（标签带 `#track`）并拼 mp4（640x360 h264，编码器按
  `ffmpeg -encoders` 探测 `libx264`→`h264_rkmpp`→`h264_v4l2m2m`→`mpeg4`；板端没有
  libx264，写死 libx264 会 exit 8「Unrecognized option 'preset'」导致视频永远出不来），落
  `RECORD_DIR/<plan>/leg<n>-ai-<cam>-<ts>-000.mp4` + 边车（`kind=ai_mark`、`scope=leg`、
  `pointName` 带「AI标记」、`foundCount/countOk/countMode`），由现有「回传录像」上传到
  平台任务录像；同时客户端轮询该 mp4（≤20MB）补报 `ai_video`，平台按**普通文件**
  （`msgtype=file`，群机器人没有 video 类型）补发到企业微信群（开关 `wecom_alert_video`）；**长视频走观看链接（2026-12-28 起）**：客户端先报
  `ai_video.state=uploading`（uploadId/大小/时长）→ 平台 `ai_video_jobs` + 7 天有效观看链接
  `${public_url}/api/recordings/watch?vt=`（页面显示回传中/预计剩余，每 2s 轮询）→ 客户端异步
  `POST /api/recordings/ingest`（`scope=ai_mark`、`meta.uploadId`）→ 落库标 ready → 观看页自动切
  `<video>`（Range，播放令牌 12h）；不再受企业微信 20MB 文件限制（老客户端 base64 文件消息保留兼容）；
  `plan_hit/result.json` 带 `evidence_video` / `evidence_timeline`（
  `ai_timeline_<ts>.jsonl`）与 `leg_count` 明细（`unique/max/per_frame/tracks`）。
  **本地 RKNN 与云端大模型同一套**（都走 `leg_count` + `ai_video.py`；本地模型 3fps 判过
  的帧多，逐帧画框按线程池并行，客户端等视频上限 45s）。⚠️ 数量结论（`plan_hit` /
  `plan_miss`）只在窗口收口 `_plan_flush` 落盘，设备客户端此时已退出 SSE 读取循环，
  所以收尾（`close_session` 停识别之后）按板端 `GET /api/detect/jobs` 的 `result.json`
  补发 `ai_alert` / `ai_count` + 证据图 + `ai_video`；多模型的 `result.<模型>.json`
  也由客户端按 `task` 认领，服务端 `recent` 允许被顶替的旧窗口收迟到结论。
  **不做实时烧框**：云端结果 1~5s 才回，实烧会把框画到已经走远的画面上；现在每帧只画
  它自己的框，视频与判定帧一一对应。
- **输出截断 / JSON 解析失败算云端失败**：`finish_reason=length` 或返回不是合法 JSON 时返回 `cloud_error`
  （不再 `ok=True + 0 框` 冒充「未检出」）；多帧每帧 token 预算 `+768*(帧数-1)`，多帧提示词每条框的
  `reason` 限 20 字以内（每帧顶层 `judge_reason` 不限制字数）。
- **云端失败不报 0 ≠ N**：窗口内出现过 `cloud_error` 时，整段零命中的 `plan_miss`
  `count_alert=false` 并带 `cloud_error`（存在性计划同样记 `cloud_failed/cloud_error`，不再只报「未检出」）；
  收口 drain 阶段拿到的 `cloud_error` 也会发带 `cloud_error` 的 `detect` 事件（不再静默 `continue`）；
  客户端随 `ai_end.cloudError=true` 上报，服务端
  对 `cloud/hybrid` 动作跳过 `settle_no_hit`（客户端代调与直连两条路都堵）。

配置：`DETECT_LEG_COUNT_MODE`、`DETECT_LEG_TRACK_MIN_IOU` / `_MAX_DIST` / `_MAX_GAP_SECS`、
`DETECT_LEG_VIDEO_ENABLED` / `_FPS` / `_MAX_FRAMES`、`DASHSCOPE_DEDUP_IOU` /
`_AREA_RATIO` / `_CENTER_DIST`、`DASHSCOPE_TRACK_ANCHORS`。
回归：`leg_count_selftest.py`、`cloud_ai_selftest.py`、`plan_count_selftest.py`、
client `ai_patrol`、server `ai_client_mode` / `ai_patrol`。

## 混合引擎（`hybrid`）

路线动作 / 实时视频面板的「推理引擎」新增「本地优先 + 云端确认（混合）」：

- 板端一个 `hybrid` 槽同时有**本地 RKNN 进程**和**云端 worker 线程**（`detect.py::_attach_cloud`），
  同一帧先过本地；
- 本地结果按该动作的类别 / `conf` 过滤后：
  - **没有通过过滤的框** → 直接按「没检出」处理，**不发云端请求**；
  - **有框且最高置信度 ≥ `DASHSCOPE_HYBRID_HIGH_CONF`** → 直接采用本地结果，**不发云端请求**；
  - **有框但最高置信度 < 阈值** → 把这一帧交给云端 worker 确认（按相机攒批多图一次请求、
    受 `DASHSCOPE_BATCH_WINDOW_SECS` / `DASHSCOPE_MIN_INTERVAL_SECS` 限流）；确认结果到了
    以后以云端 boxes 为准上报，等待期间不上报本地低分框（避免低置信度误报）；
- 云端请求失败（未配 key / 断网 / 超时）时**退回本地结果**，不会把检出吞掉，也不影响巡检；
- 云端确认结果同样走 `_emit` / `plan_hit` / 数量核对 / 证据图 / 媒体归档，下游无需改动；
- 状态接口 `models[*].engine = "hybrid"`，`models[*].cloud` 仍带云端调用统计 / 最后一次错误。

## 代码地图

| 文件 | 作用 |
| --- | --- |
| `business/backpack_dashboard/backend/cloud_ai.py` | key 读取 / 提示词 / DashScope 请求 / JSON 与坐标解析 / `public_info()`（不含 key） |
| `business/backpack_dashboard/backend/detect.py` | `scan_tasks.cloud`、`_norm_engine`、`_norm_models(... engine=)`、云端槽 `_spawn_cloud` / `_attach_cloud` / `_cloud_worker_loop`、`_detect_all` 混合本地 + 云端 + `hybrid` 本地先筛/低置信度云端确认、`status.engine/cloud` |
| `business/backpack_dashboard/backend/parking_gate.py` | 停车规范类标签关键词 + `evidence` 归一 / 保守裁决（`split_boxes` / `gate_mode`），供 `cloud_ai.py` 提示词与 `detect.py::_emit` 门禁共用 |
| `business/backpack_dashboard/backend/agent.py` | `/api/detect/start|config` 透传 `engine` |
| `business/web/src/components/backpack/AiActionPicker.vue` / `AiPanel.vue` | 路线动作 / 实时视频的「推理引擎」+「云端模型」选择器 + `DASHSCOPE_API_KEY` 未配置提示 |
| `business/server/src/ai_patrol/` | 路线动作 `aiEngine` / `aiCloudModel` → `ai_start.models[*].engine|model`（直连模式顶层 `engine` / `model`）；`handlers/ai_scenes.rs` 顺带汇总 `cloud`（含 `models` 清单） |
| `business/client/src/actions/ai_patrol/` | `ai_point.aiEngine` / `aiCloudModel` → `ai_start` → `/api/detect/start|config`（`model` / `models[*].model`） |

## 回归

```bash
python3 business/backpack_dashboard/backend/tools/cloud_ai_selftest.py       # 含假 DashScope 服务 + 云端槽全链路
python3 business/backpack_dashboard/backend/tools/plan_count_selftest.py
python3 business/backpack_dashboard/backend/tools/detect_lifecycle_selftest.py
cd business/client && cargo test --bin robodog-device-client -- ai_patrol
cd business/server && cargo test --test ai_client_mode
cd business/web && pnpm typecheck
```
