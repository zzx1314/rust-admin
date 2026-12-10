# 航点 / 航段「同时识别多个模型」（2026-12-10 起）

一个航点可以配**多个**「AI 识别」动作（例如「垃圾桶数量核对」+「垃圾溢出」）。
板端一个模型一个推理进程，**同一帧同时识别**；平台一个窗口带 N 个模型，客户端并发收
事件。老板端（单进程 + `SWITCH`）自动降级成「同一个窗口里按切片依次跑」。

> 现场事故（2026-12-10 `TK-1209-36` RT-036）：一个航点配了
> `model_1204_trash_bin`（数量核对）+ `model_1209_trash_overflow`（溢出），
> 两个模型都在板端 `rknn/models/` 里、都能跑，但**第二个从来没被启动过** ——
> 客户端 `parse_ai_points` 与平台 `PointRow::find_ai_action` 都只取第一个动作。
> 板端 `detect_events.jsonl` 里 `model_1209` 出现 0 次。

## 1. 为什么是「多进程同时」而不是「排队各跑一窗」

板端 `yolov8_detector` 是「一张图一次推理」的服务（`DETECT <id> <path>`），抓帧 / SSE /
存证都在 `detect.py` 里，所以「同时识别」不需要改 C++：**每个模型起一个 `--serve`
进程**，同一帧分别喂给它们。

实测（`.236`，RK3576）：

| 指标 | 数值 |
| --- | --- |
| 单模型一次推理 | 113~126 ms（`infer_ms`） |
| 两进程同一帧（并行） | 183 ms（串行要 226 ms） |
| 每进程 RSS | 90 MB（模型 27 MB + rknn 运行时） |
| NPU | 2 核（`/sys/kernel/debug/rknpu/load`），并行时两核分担 |

串行版（先做过的临时方案）每个动作各占 `dwell/N + 8s`，2 个动作就是 26s；同时识别
仍然是一个 `dwell + 8s` 的窗口。

## 2. 链路

```
路线动作 actions[]（一个航点 N 个「AI 识别」）
  → 客户端 ai_patrol：parse_ai_points 全部解析（AiPoint.ordinal）
  → 到点 ai_point {pointIndex, actionIndex:0, aiActions:N}
  → 平台 on_client_point：把整点的 N 个动作都算好参数
      ai_start { models:[{task,labels,conf,checkType,expectCount,actionIndex,…}], secs }
  → 客户端 run_window：一次 /api/detect/start {models:[…]}（板端起 N 个进程）
      + /api/detect/config {plan_id, point_index, models:[…]}（每个模型一份计划）
  → 板端 detect.py：同一帧 DETECT 给所有进程（线程池并发），每个模型各发一条
      detect / plan_hit / plan_miss（带 task）
  → 客户端：每个模型一条 SSE（板端 broadcaster 广播），按 task 过滤，
      回传 ai_detect / ai_alert / ai_count（带 task + actionIndex）
  → 平台：按 actionIndex 归到对应动作（阈值 / 数量核对 / 告警去重键各算各的）
      窗口结束（ai_end）时逐个动作结算「数量不一致 / 未检出」
```

**老客户端 + 新平台**：客户端不认 `models`，只用 `ai_start` 的单模型字段（= 主动作），
行为与以前一致（只跑第一个）。
**新客户端 + 老平台**：平台一窗一个动作（`models` 为空），客户端走 `AiPatrol::advance`
的队列（一窗跑完再请求下一个动作）。
**新客户端 + 老板端**：`/api/detect/status` 没有 `multi_model` → 同一个窗口里按切片
依次跑，每个切片 `config` 换成自己的模型（一次只跑一个）。

## 3. 停留时长（`hold_at_point` / 巡检路径点等待任务）

| 板端 | 停留 | 说明 |
| --- | --- | --- |
| 能同时识别（`multi_model=true`） | `max(dwell, recordSeconds)` | 一个窗口跑完全部模型 |
| 老板端（降级） | `N × (dwell/N + 8)` | 每片一窗，见 `node_hold_secs` |

板端能力位由客户端在派单前（`handlers/task`）和每次到点（`request_window`）探测，
写进 `ActiveTask.ai_parallel`；`hold_at_point` 只读它。**探不到就按「不能」**（多等
一会儿，结论不受影响）。

## 4. 协议字段

| 方向 | 字段 | 含义 |
| --- | --- | --- |
| 客户端 → 平台 | `ai_point.actionIndex` / `aiActions` | 从第几个动作开始 / 这个节点一共几个 |
| 平台 → 客户端 | `ai_start.models[]` | 同时识别的模型（`task` / `labels` / `conf` / `checkType` / `expectCount` / `actionIndex`） |
| 客户端 → 板端 | `/api/detect/start|config` 的 `models[]` | 同上 + 计划参数（`plan_id` / `point_index`） |
| 板端 → 客户端 | `detect.task` / `plan_hit.task` / `plan_miss.task` | 哪个模型的事件 |
| 客户端 → 平台 | `ai_detect|ai_alert|ai_count.actionIndex` | 归到哪个动作 |
| 板端 → 客户端 | `/api/detect/status.models[]` + `multi_model` | 每个模型的运行态 / 能力位 |

## 5. 存证与告警（多模型时**必须**分开）

- `evidence_by_label` 的键：单模型仍是 `<类别>`；多模型是 `<模型>|<类别>`
  （`trash_bin` 在 `model_1204_trash_bin` / `model_1204_hydrant` 里都有，只按类别会串图）。
- `labels/<类别>_<时间戳>.jpg` → 多模型时 `<模型>__<类别>_<时间戳>.jpg`。
- 媒体归档文件名同样带模型前缀（多模型同一秒写同一个 `pt<n>/` 会互相覆盖）。
- `result.json`：单模型不变；多模型时主模型额外写一份 `result.json`（`/api/detect/jobs`
  只认这个文件名），每个模型另有 `result.<模型>.json`。
- 告警去重键：`ai:<设备>:<任务>:<航点>:<scope><aN:><what>` —— 第 2 个及以后的动作用
  `a2:` / `a3:` 前缀，**第 1 个不加**（历史键完全不变，老工单复用不受影响）。
  `evidence_cleanup` 只反解前三段，加了前缀照样认得出存证目录。
- 每个模型各自的 `expect_count` / `check_type`：数量核对、未检出结论都按动作算。

## 6. 板端（`detect.py`）红线

1. **一个模型一个进程**，`_procs` 是列表；`stop()` / 进程自己退出要按进程收口
   （`_lifecycle` 互斥的坑见 `detect_lifecycle_selftest.py`，多模型只是从 1 个变 N 个）。
2. `configure(models=…)`：**模型集合没变就不重启**（客户端每个航点开窗都会发一次
   `config`），变了才 `stop()` + `start()`（多进程没法靠 `SWITCH` 增量加）。
3. 同一帧 `DETECT` 用线程池并发发给所有进程（墙钟 ≈ max 而不是 sum），每个进程一个
   独立响应队列。
4. 板端 OSD 一次画完所有模型的框（`osd.update` 是整表替换，必须合并后调用）。
5. 每个模型一份计划（`self.plans = {task: plan}`），`plan_hit` / `plan_miss` 各发一条；
   某个模型的存证写失败只丢那个模型。

## 7. 回归

```bash
python3 business/backpack_dashboard/backend/tools/plan_count_selftest.py     # 含多模型计划/证据/结论
python3 business/backpack_dashboard/backend/tools/detect_lifecycle_selftest.py  # 含多模型启停
cd business/client && cargo test --bin robodog-device-client -- ai_patrol
cd business/server && cargo test --test ai_client_mode
```

关键用例：

- `several_ai_actions_on_one_point_are_all_parsed_in_order`（客户端解析全部动作）
- `several_models_are_started_together_and_hits_keep_their_action`（一次 start 起两个模型、
  检出按 `actionIndex` 归位、只报一条 `ai_end`）
- `old_board_runs_the_models_one_after_another_in_one_window`（老板端降级：切片 + 热切换）
- `several_ai_actions_at_one_point_share_one_window`（平台：一个窗口两个模型、各自动作参数、
  第二个动作的「未检出」用自己的去重键 `…:a2:missing`）
- `dedup_keys_keep_the_actions_apart`（去重键：第一个动作的键与历史一致）

## 8. 部署顺序

1. **板端**：`install-backpack-agent`（新 `backend/detect.py` + `agent.py` + `config.py`）。
   升级前 `/api/detect/status` 没有 `multi_model`，平台/客户端会自动降级（切片），不会坏。
2. **业务平台 + 设备客户端**：按 `deploy/external-hz/push.sh` 发；客户端与板端同机，
   两者任一先升级都能工作（矩阵见 §2）。
3. 升级后现场自查：`GET /api/detect/status` 有 `multi_model: true`、
   `models` 长度 = 该航点配置的动作数；`GET /api/backpack/ai-window` 的 `models[]`。
