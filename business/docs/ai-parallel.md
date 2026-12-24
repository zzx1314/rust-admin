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

## 2.1 航段（`scope=leg`）上的多个 AI 动作

航段窗口的终点是「到达下一个航点」，**窗口寿命 = 走完这一段的时间**（`secs` 只是
30 min 兜底），没有可均分的停留时长 —— 所以**不能**像航点那样在老板端做顺序切片。

- 新板端（`multi_model=true`）：一次 `start` 带整段全部 `models[]`，同一帧同时识别，
  到达下一个航点 / 任务结束 / 到期时逐模型结算（与航点并行路径同一套）。
- 老板端 / 老客户端（`multi_model` 缺失或 `false`）：**只跑第一个**。平台在
  `ai_point.agentMultiModel` 看到能力位后只下发第 1 个模型，其余动作写一条
  `task_events`（「AI 识别未执行：…板端不支持同时识别…」），不静默跳过。
- `ai_end.models` = **实际跑了几个模型**（老客户端不发 = 1）；平台只结算
  `index < models` 的动作，没跑的动作不结算成「未检出 / 数量不一致」。
- 每个动作自己的航段策略（`models[*].legNearZone` / `legAlertInterval` /
  `legMinBoxRatio`，路线动作 `aiLegNearZone` 等）随 `models[]` 下发，板端
  `_plan_set` 按模型取、缺了才用窗口级那份。
- 服务端直连模式（`point_ai=server`）仍只跑第一个（没有客户端那套多模型事件流）。

## 3. 停留时长（`hold_at_point` / 巡检路径点等待任务）

| 板端 | 停留 | 说明 |
| --- | --- | --- |
| 能同时识别（`multi_model=true`） | `max(dwell, recordSeconds)` | 一个窗口跑完全部模型 |
| 老板端（降级） | `N × (dwell/N + 8)` | 每片一窗，见 `node_hold_secs` |

板端能力位由客户端在派单前（`handlers/task`）和每次到点（`request_window`）探测，
写进 `ActiveTask.ai_parallel`；`hold_at_point` 只读它。**探不到就按「不能」**（多等
一会儿，结论不受影响）。

**保存路线时校验 `dwell ≥ 航点录像 recordSeconds`**（前端路线编辑器 + 平台
`domain::route_hold`，创建 / 更新都拦）：实际停留是 `max(dwell, recordSeconds)`，
「停留 10 s + 录像 300 s」会悄悄停满 5 分钟，现场看着像卡住。报错点明哪个航点、
两个时长各是多少，并给出「调大停留 / 调小录像」两条改法；航段录像不参与校验。
改这块回归 `tests/route_hold.rs`。

## 4. 协议字段

| 方向 | 字段 | 含义 |
| --- | --- | --- |
| 客户端 → 平台 | `ai_point.actionIndex` / `aiActions` | 从第几个动作开始 / 这个节点一共几个 |
| 客户端 → 平台 | `ai_point.agentMultiModel` | 板端能不能同时识别（`/api/detect/status.multi_model`，未知 = `false`；航段据此决定下发几个模型） |
| 客户端 → 平台 | `ai_end.models` | 本窗口**实际跑了几个**模型（老客户端不发 = 1；平台只结算跑过的动作） |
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

## 9. 多路相机：同一 tick 取帧 + 每个动作自己的路（2026-12-14）

现场（`TK-1209-36` RT-036 P9 / P10）：「航点用背包右前 + 右后识别，两个相机的证据图
实际差 3~4s」。板端事件流核对后分成两层：

1. **抓帧**：旧 `_sched_loop` 每 tick 只轮询**一路**相机（`cams[i % len]`），右前这一轮
   推理完，右后要等下一轮（3 路 + 2 模型时每路约 1.3s 才轮到一次）。两路第一帧差 0.7s，
   数量任务还要连采 3 帧（`DETECT_PLAN_COUNT_SAMPLE`），结论帧可能再晚 2s。
2. **文件名 / 上报时间**：证据图一直用 `time.strftime()`（**写盘时间**），`exist` 第一次
   命中就写、`count` 等 3 帧采样完才写；平台 `created_at` 又是到达时间（客户端等
   `plan_hit.evidence` / base64 再发）。于是文件名差 4s，实际帧差只有 0.7s。
3. **每条动作的相机没生效**：`ai_start.cams` 以前只取主动作，同一航点第二个动作的
   `aiCameras` 被忽略 —— 配了 `dogcam` 的灭火器动作实际在 `cam2` 出证据。

现在：

- `detect.py::_sched_loop` **每 tick 先取全部 `cfg["cams"]` 的当前帧**（各自抓帧线程
  8~12fps，帧龄 ≤ ~125ms），再逐路推理。同一 tick 的右前 / 右后就是同一时刻；每路帧率
  仍是 `DETECT_FPS / 路数`（总量不变，只是把「隔 tick 轮询」改成「同 tick 一起过」）。
- `_plan_frame` **不再锁第一个命中的相机**（旧代码 `st["cam"] != cam → st = None`）：
  同一 tick 两路命中都推进同一个采样，结论帧 / `found_cam` 跟着 `best_cam`，媒体归档
  文件名用每帧自己的 `cam` + `ts`。
- 证据图文件名统一走 `_evidence_stamp(ts)`（**抓帧时刻**）；`plan_hit` 多一个
  `captured_ts`（epoch），排查「图到底差几秒」别再拿 `created_at` / 文件名当帧时刻。
- **`models[*].cams`**：平台 `resolve_action` 把每个动作解析后的相机写进 `ai_start`
  的 `models[]`（顶层 `cams` 仍是主动作，老客户端只认它）；客户端 `AiModel.cams` →
  `/api/detect/start|config` 的 `models[*].cams`；板端 `_norm_models` 收进
  `slot["cams"]`，`_detect_all(path, cam)` 只跑包含这一路的模型（空 = 不限，老平台
  行为不变）。一个航点「模型 A 右前 / 模型 B 右后」终于各看各的。
- `configure()` 比较模型时**连 `cams` 一起比**，相机变了才重建（抓帧路 = 各模型相机并集）。

回归：

```bash
python3 business/backpack_dashboard/backend/tools/plan_count_selftest.py      # 多路混采 / 文件名用抓帧时刻
python3 business/backpack_dashboard/backend/tools/detect_lifecycle_selftest.py # §7 每模型相机、§8 同 tick 全路
cd business/client && cargo test ai_patrol::   # ai_models_carry_their_own_cameras
cd business/server && cargo test --test ai_client_mode several_ai_actions_at_one_point_share_one_window
```

边界：目标物理上只在右后可见时，右前当然不会出框（不是丢帧）；每路帧率仍受 NPU 限制，
别把 5 路同时开满还指望每路 6fps。多路证据图只按类别写一张（同一类别不因两路命中重复写），
`ai_detect` 的 `cam/camTitle` 仍是「这一帧是哪一路」。
