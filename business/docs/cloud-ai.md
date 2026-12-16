# AI 识别「云端视觉大模型」推理引擎（Aliyun DashScope）

2026-12 起，路线动作 / 实时视频的「AI 识别」可以按动作选择推理引擎：

| 引擎 | 值 | 说明 |
| --- | --- | --- |
| 本地 RKNN 模型 | `local`（默认，历史数据不写字段） | 板端 NPU `--serve` 推理进程，行为完全不变 |
| 云端视觉大模型 | `cloud` | 复用同一个 `scene` 的类别目录，把抓帧发到阿里云 DashScope OpenAI 兼容接口，返回 boxes 后走**同一套** `detect` / `plan_hit` / 数量核对 / 证据图 / 媒体归档 |

用途：现场想验证本地模型（或某个场景的类别定义）时，给同一个航点 / 实时视频面板切到
「云端视觉大模型」，在相同停留时长、相同类别、相同阈值下跑一遍，结论进入相同的任务
时间线 / 告警 / 存证，方便对照。

## 配置（板端 `backpack_dashboard/backend/config.py`）

| 环境变量 | 默认 | 说明 |
| --- | --- | --- |
| `DASHSCOPE_API_KEY` | 空 | 阿里云 DashScope API Key（**敏感，不要写进仓库**） |
| `DASHSCOPE_API_KEY_FILE` | `backend/dashscope_api_key` | 没配环境变量时读这个文件（建议 `chmod 600`，已 gitignore） |
| `DASHSCOPE_API_URL` | 现场 workspace 的 `.../compatible-mode/v1` | OpenAI 兼容 base URL（换地域 / 工作空间改它） |
| `DASHSCOPE_MODEL` | `qwen3.8-omni-flash` | 模型名（支持图像输入） |
| `DASHSCOPE_TIMEOUT_SECS` | `20` | 单次请求超时（秒） |
| `DASHSCOPE_MIN_INTERVAL_SECS` | `2.0` | 两次云端请求最小间隔；每路只保留最新帧，不排队堆旧帧 |
| `DASHSCOPE_MAX_TOKENS` | `512` | 模型返回 JSON 的最大 token |

板端部署方式（任选其一，别把 key 提交到 git）：

```bash
# 方式 A：放板端本地文件（推荐，权限 600）
printf '%s\n' 'sk-...' > /opt/xjpt/backpack_dashboard/backend/dashscope_api_key
chmod 600 /opt/xjpt/backpack_dashboard/backend/dashscope_api_key
systemctl restart backpack-agent

# 方式 B：写进 systemd EnvironmentFile（文件不存在时不会报错）
printf 'DASHSCOPE_API_KEY=sk-...\nDASHSCOPE_MODEL=qwen3.8-omni-flash\n' \
  > /etc/robodog/backpack-agent.env
chmod 600 /etc/robodog/backpack-agent.env
systemctl restart backpack-agent

# 验证（不会返回 key，只返回 available / model）
curl -s 127.0.0.1:8000/api/detect/tasks | python3 -m json.tool | grep -A6 '"cloud"'
```

> ⚠️ API Key 一旦在聊天 / 工单 / 截图里出现过，就当已泄露处理，到阿里云控制台轮换后再填。

## 请求与解析

- `POST {DASHSCOPE_API_URL}/chat/completions`，请求头 `Authorization: Bearer <key>`；
- 内容：图片 `data:image/jpeg;base64,...` + 文本提示词（列出该场景 / 动作勾选的类别英文
  `name` 与中文 `zh`），`"modalities": ["text"]`、`"stream": true`（兼容普通 JSON）；
- 要求模型返回严格 JSON：`{"detections":[{"label":"<name>","confidence":0.9,"box":[x1,y1,x2,y2]}]}`；
  解析兼容 ```json 代码块、SSE 流式增量、`counts` 只给数量（生成占位框）、0~1 / 0~1000 /
  像素坐标；未知类别 / 列表外类别直接忽略；
- 使用 JPEG SOF 解析帧尺寸，不依赖 Pillow / OpenCV。

## 失败安全（红线）

- 未配置 key / 网络失败 / HTTP 4xx5xx / 模型返回非法 JSON → `cloud_ai.detect()` **仍然返回
  `ok=true` + 0 个框**，只记限流日志并在 `status.cloud` / `models[*].cloud.error` 展示原因；
  **绝不抛异常、绝不打断本地模型与巡检任务**；
- 云端推理在独立 worker 线程里跑，不阻塞本地 RKNN 调度；同一模型一个 worker，每个相机只保留
  最新帧，两次请求间隔 ≥ `DASHSCOPE_MIN_INTERVAL_SECS`；
- 云端槽没有本地推理进程；`engine=cloud` 时不需要板端 `yolov8_detector` 可执行文件（但仍需要
  ffmpeg 抽帧）；故障不影响其他动作的本地模型。

## 代码地图

| 文件 | 作用 |
| --- | --- |
| `business/backpack_dashboard/backend/cloud_ai.py` | key 读取 / 提示词 / DashScope 请求 / JSON 与坐标解析 / `public_info()`（不含 key） |
| `business/backpack_dashboard/backend/detect.py` | `scan_tasks.cloud`、`_norm_engine`、`_norm_models(... engine=)`、云端槽 `_spawn_cloud` / `_cloud_worker_loop`、`_detect_all` 混合本地 + 云端、`status.engine/cloud` |
| `business/backpack_dashboard/backend/agent.py` | `/api/detect/start|config` 透传 `engine` |
| `business/web/src/components/backpack/AiActionPicker.vue` / `AiPanel.vue` | 路线动作 / 实时视频的「推理引擎」选择器 + `DASHSCOPE_API_KEY` 未配置提示 |
| `business/server/src/ai_patrol/` | 路线动作 `aiEngine` → `ai_start.models[*].engine`（直连模式顶层 `engine`） |
| `business/client/src/actions/ai_patrol/` | `ai_point.aiEngine` → `ai_start.models[*].engine` → `/api/detect/start|config` |

## 回归

```bash
python3 business/backpack_dashboard/backend/tools/cloud_ai_selftest.py       # 含假 DashScope 服务 + 云端槽全链路
python3 business/backpack_dashboard/backend/tools/plan_count_selftest.py
python3 business/backpack_dashboard/backend/tools/detect_lifecycle_selftest.py
cd business/client && cargo test --bin robodog-device-client -- ai_patrol
cd business/server && cargo test --test ai_client_mode
cd business/web && pnpm typecheck
```
