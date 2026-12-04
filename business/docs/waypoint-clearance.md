# 航点净空与「原地待命」的停车位

> 现场原话：「任务结束选原地待命时，常出现终点附近有障碍物，路径无法结束。」
> 这份文档记录 2026-11 的定位结论、判据、代码位置，以及**厂商侧还缺什么**。

## 1. 结论：不是狗不听话，也不是指令发错

- `endTaskMode = none`（原地待命）时，**最后一个航点就是停车位姿**——本体
  `5000 kind=4` 的 `params.end_task = 0` 就是这个意思（`business/client/src/zhpro/route.rs::patrol_end_task`）。
- 本体规划器要求目标点在 free 栅格上、离障碍留出膨胀余量。目标被判成占据时它
  **正确地拒绝出轨迹**，报 `13377 无有效绕障轨迹，搜索失败，等待中`，常伴
  `13446 全局规划失败，目标被障碍物占据` + `13440 导航指令非法`
  （判读表见 `deploy/robodog-body.md` §10.8）。
- 于是 5009 停在「前往 P{n}」，既不终态也不报错；平台一直显示「执行中」，
  计划灯、调度窗口、设备台账全跟着挂住。

责任划分：**本体拒绝是正确行为**；我们这边有三处缺口——终点净空从来不校验、
UI 没把「最后一点是停车位」说清楚、卡住之后没有兜底。前两处本项目已修，见下。

## 2. 判据（现场实测，不是拍脑袋）

| 阈值 | 含义 | 出处 |
| --- | --- | --- |
| **≥ 0.5 m** | 停车位 / 航点的建议净空 | 2026-11-14 复盘：0.50 m 的点本体可达，再近开始吃 `13377`（`deploy/robodog-body.md` §10.8） |
| **< 0.15 m** | 点基本落在障碍 / 膨胀层里，**任何**结束动作都规划不过去 | 同一份复盘里 `13446` 的判据 |

`clearance` 是**到最近占据格的欧氏距离**。地图栅格里 `0`=占据、`128`=未知、`254/255`=free：
**只认占据格**，未知格不算障碍——现场地图动辄 8 成是 unknown，把它算障碍会让
每个点都报净空不足，校验就没人看了。

## 3. 服务端：算净空 + 拦在发布/校验

`business/server/src/handlers/maps/clearance.rs`

- 从 `map_versions.file_path` 指向的地图包（zip）里读 `map_edit/map.pgm` / `map.pgm`，
  用 **Felzenszwalb 精确 EDT** 算平方距离场（两趟一维变换），再取 sqrt。
  不用多源 BFS 的曼哈顿距离：斜向会高估 41%，正好是「消息说 0.7 m、本体还是进不去」的误判方向。
- 坐标口径与 `coords::MapFrame` 完全一致（原点取 `map.yaml`、分辨率、图像 y 向下）。
- 栅格尺寸与 `map_versions.map_width/height` 差超过 1 格 → **返回 `None`**（图与几何
  不是同一份，宁可不给净空也不能给错的）；一个占据格都没有 → 同样 `None`。
- 结果按 `map_id|file_path` 缓存（`OnceLock<Mutex<HashMap<..>>>`），地图包换了 key 就变。

接线位置：

| 接口 | 行为 |
| --- | --- |
| `POST /routes/{id}/validate` | 新增两项：**终点停靠净空**（最后一个点）与**航点净空**（全路线最小值）。解不出栅格时两项都不出现（不让「没有地图包」变成校验失败） |
| `POST /routes/{id}/publish` | 任一点净空 `< 0.15 m` → **拒绝发布**（点落在障碍上，谁都跑不了）；终点 `< 0.5 m` → 允许发布但在 `task_events` 留痕（同一条路线也可能配「返回起点」） |
| 任务下发（`handlers/tasks.rs::warn_parking_clearance`） | 结束动作**真的会停在最后一点**（显式「原地待命」，或「跟随路线」+ 往返/单向）且终点 `< 0.5 m` → 在任务时间线写一行提醒（不改状态、不拦下发）。闭环 + 跟随路线仍会返航，不提醒 |

## 4. 客户端：卡在最后一点不再干等

`business/client/src/zhpro/route.rs::final_point_stall_reason`

判定条件（三个同时满足）：

1. 「只剩最后一个航点没到」：`5009 detail.last_arrived_point.index == total - 2`（0 基）；
2. 这个状态持续 `FINAL_POINT_STALL_WINDOW` = **150 s**；
3. 这段时间里 `4021` 故障码中**规划类**（`13377` / `13446` / `13440`）出现
   ≥ `FINAL_POINT_STALL_FAULTS` = **3** 次。

命中就带一句人能看懂的原因结束任务（→ 平台「异常」+ 企业微信推送），而不是等
`180 s/点` 的总超时（5 个点要 15 分钟）。文案里点名 `code=`、「原地待命」的语义、
以及「把终点往空旷处挪 0.5 m / 清走障碍物」的改法。

为什么只认「只剩最后一个点」：中途点卡住由下一节的 `waypoint_stall_reason` 管
（任何点都适用，90 s，且要求本体真的停住）；「返回起点 / 返回充电点」时最后一个点
已经到过，`last_arrived` 变成 `total-1`，天然不会误判。定位类（`13120`/`13136`/`13381`）
与传感器类（`12672`/`13504`）故障码**故意不算**：那要修的是定位和传感器，
报成「终点被占」会把现场带偏。

故障码从哪来：`4021`（`T_FAULT_CODE`）在 `pump.rs` 里除了上报平台，还
`client.note_fault(code)` 记进客户端本地日志（`ZhProClient::recent_fault_codes`，
10 分钟 / 256 条封顶）。

### 4.1 客户端：中途点进不去也不再干等（2026-12）

`business/client/src/zhpro/route.rs::waypoint_stall_reason`

现场反馈：「前往下一个航点一直报 `无有效绕障轨迹，机器人离障碍物太近，等待中`
（code=13378, 级别=1），多半是设计的点位被占了；配了跳过执行就应该不抵达这个点、
执行下一个点」。以前客户端**只认最后一个点**，中途点卡住只能等段预算（`180 s/点` 起）
跑完才报「导航任务超时」，之后才轮到平台的航点异常策略——现场看到的就是「明明配了
『跳过继续』，狗还是在那儿干等十几分钟」。

判定（三条同时满足，导航模式 `kind=2` 与巡检 `kind=4` 都适用）：

1. 目标是**中途点**（`target + 1 < total`）；最后一个点仍归上一节那条
   `final_point_stall_reason`（文案讲的是「原地待命的停车位」）；
2. 本体至少 `WAYPOINT_STALL_WINDOW` = **90 s** 没动过
   （`RouteRunner::body_unmoved_for`，取 1315 里程 / `speed` 合成的 `moved_at`，
   `mile_data` 恒 0 的机器也能判）——在绕路 / 一直在走不算，只有停住才是进不去；
3. 这段时间里规划类故障 ≥ `WAYPOINT_STALL_FAULTS` = **3** 次
   （`PLANNING_FAULT_CODES`：`13377` / **`13378`** / `13440` / `13446`）。

故障计数窗也是从「最后一次动」起算的（`recent_fault_codes(stalled_for)`）：
上一段挤过障碍时那几下告警会被「还在走」持续推出窗口，所以到点后一段正常停留
（`dwell` / 录像）不会被误判成「这个点进不去」。

命中就带一句人能看懂的原因结束任务（→ 平台「异常」），文案点名 `P{n}`（0 基下标 + 1，
与路线编辑器一致）、`code=`、「跳过继续会从 P{n+1} 接着跑」以及「把点挪到净空 ≥0.5 m 处」。

⚠️ **客户端不自己跳点**：`onFail` 的消费方是平台，收到「异常」后按断点 + 策略重派
（载荷带 `startIndex`），语义见 `business/server/src/domain/waypoint.rs`。
所以文案里也不能出现「定位 / 低电 / 急停」这类词——那会被
`is_localization_failure` / `is_untouchable_failure` 分流掉，反而绕开航点策略。
「卡住的是哪个点」= 最近到过的点 + 1（`waypointIndex` / 断点都是「最近到过」的口径）；
导航模式还按**本段的目标范围**卡一下：有的固件段首就把 `last_arrived_goal.index` 填成 0，
不卡的话「往 P2 走」会被报成 P3。

## 5. 厂商侧还缺什么（2026-11 核实）

`business/docs/zhihang-pro-api-v1.0.3.txt` 里：

- `goal_tolerance`（到点容差）**只有 `5000 kind=2` 导航任务有**（§2.5.1.4 字段表）；
- `5000 kind=4` 巡检任务**没有字段表**（文档标注「暂不对外开放」，我们是从官方 App
  抓的报文反推的，见 `route.rs::patrol_task_payload`）；
- `4024 add_nav_path` 的路径点只有 `properties:{type, tasks}`（§2.2.3.7），
  **没有半径 / 容差字段**。

所以「原地待命」目前只能是**严丝合缝地到点**，没有办法「差 0.3 m 就收尾」。
要根治得向厂商要：巡检（kind=4）的 `goal_tolerance`，或路径点的停靠容差
（等同「到达半径内即视为到点」）。拿到之前，只能靠上面的校验 + 兜底。

⚠️ **编辑器里没有「到达半径 / 必经点」这两个航点属性**（2026-11-26 移除）：
`4024` 路径点只认 `position/orientation/properties`，没有容差字段，`must` 也只被
「建议至少设置 1 个必经点」那条校验读，留着只会让人以为「调小到达半径就能提前收尾」。
等内容真能下发（厂商补 `goal_tolerance` / 路径点容差）再连字段一起加回来，不要只加 UI。

✅ **「异常策略」（`points[].onFail`）2026-11-28 加回来了，而且这次真的有消费方**：
它不需要本体协议支持——平台按「断点 + 策略」把任务重派一次（载荷带 `startIndex`），
`跳过继续` 就从下一个点跑、`重试 N 次` 就从同一个点重跑、`终止任务`（缺省）不动。
语义、三条边界与回归用例见 `business/README.md`「航点异常策略」。

## 6. 还没做（下一步）

真正的解耦是把**停车位从最后一个巡检点里拆出来**：任务级可选「收尾停靠点」，
下发时作为路线末尾多追加一个无动作的途径点，`end_task = 0` 就停在那里。
现在没做的原因：会多一个点位下标，`task_progress` 的「N/N」、航点 AI 窗口
（按 `waypointIndex` 索引动作）都要跟着对齐，属于跨平台/客户端/板端的改动，
要先设计再动（见 `AGENTS.md` 里关于 `waypointIndex` 的那段事故记录）。

## 7. 回归

```bash
cd business/server && cargo test --lib handlers::maps::clearance handlers::routes
cd business/server && cargo test --test route_clearance
cd business/client && cargo test --bins final_point fault_log
```

- `tests/route_clearance.rs`（黑盒）：现造一张「一堵墙」的 PGM 地图包 →
  终点离墙 0.1 m 的路线校验「终点停靠净空」不通过、发布被 400 拒绝且原因写明「障碍」；
  离墙 0.5 m 的路线两项都通过并发布成功；**地图包缺失时净空项直接不出现、也不拦发布**
  （否则没地图包的园区永远发布不了）；

- `handlers::maps::clearance::tests::*`：距离场（障碍格为 0、邻格一格距、斜向走欧氏）、
  未知格不算障碍、图与几何不一致直接放弃、图外点不给净空、点序号从 1 开始；
- `handlers::routes::tests::*`：终点净空不足 → 「终点停靠净空」不通过且文案带 `13377`、
  中间点贴障碍也要报、空点列表不产生校验项；
- `zhpro::route::tests::final_point_stall_*`：只剩最后一点 + 3 次规划故障才判；
  中途点 / 故障次数不够 / 窗口没到 / 只有定位类故障 / 单点航线 / 返程任务都不误判；
- `zhpro::route::tests::a_blocked_mid_route_point_is_reported_before_the_segment_budget_expires` /
  `a_mid_route_stall_needs_a_next_point_time_and_planning_faults` /
  `the_stalled_target_is_the_point_we_are_heading_to`：中途点进不去的判据、点名与
  「文案不能出现定位 / 低电 / 急停」；
- `zhpro::route::tests::a_blocked_waypoint_fails_fast_with_the_point_name`（假本体
  `start_blocked_navigation`：`13378` 一直重推 + 本体停在原地 → 段预算没到就报 P{n}）；
- `zhpro::client::tests::fault_log_keeps_recent_codes_only`：同一故障重推各自计数。

## 8. 航段穿越（直连）与「未知 205」的语义（2026-11-24 追加）

### 8.1 事故：两个航点都干净，中间却横穿 40 m 不可通行区

`TK-1124-17`「广汇二期-test1」/ 路线 `RT-011` v0.4 / 地图
`ROS-MAP-1795402650069@v1.0`（本体目录 `2026_11_23_10_49_02`）：

- P6 `(60.839, 9.575)` → P7 `(6.586, 1.538)` 是 **55 m 直线**；
- 按 `map_edit/map.pgm` 采样，其中 **39.8 m（72.6%）** 落在平台标的「未知/不可通行」区；
- 两个端点净空分别是 2.13 m / 1.42 m，逐点校验全部通过 → 路线正常发布；
- 16:03:58 本体开始走这一段，16:04:08 报 `13377 无有效绕障轨迹`，操作员随后暂停、
  遥控器接管、16:06:39 取消（6/7，85%）。

**平台下发的是相邻航点直连**（每条线段由本体一个 navigation 子任务自己规划），
所以「每个航点净空达标」不等于「中间能走」。以前只逐点算净空，航段完全没看。

### 8.2 判据

`business/server/src/handlers/maps/clearance.rs`：

| 项 | 阈值 | 处置 |
| --- | --- | --- |
| 连续 **占据**（`v < 100`） | ≥ `MAX_LEG_OCCUPIED_RUN_M` = **0.5 m** | 发布 400 拒绝 |
| 连续 **未知/不可通行**（`100..=205`） | ≥ `MAX_LEG_UNKNOWN_RUN_M` = **5.0 m** | 发布 400 拒绝 |
| 短距离（墙边、路口零星几格） | 低于上面阈值 | 校验项报警 + 发布事件留痕，不拦 |
| 航段走出地图范围 | 任意 | 发布 400 拒绝 |

为什么未知要单独算阈值：现场地图大半是 unknown，把未知当障碍会让所有路线都发布不了
（净空那套「只认占据格」也是这个理由）；但**一整段连续穿过去**一定是没沿着可走区域画。

只检查平台**实际下发**的相邻航点（`P1→P2→…`），返航段由本体按 `end_task` 自己规划，
平台不下发那一段，所以不查（查了只会误报）。

### 8.3 为什么刷成 205 不叫「不可通行」

本体按地图包 `map.yaml` 做 trinary 判定：`p = (255-v)/255`，
`free_thresh: 0.2 / occupied_thresh: 0.5`。

| 灰度 | p | 本体判定 |
| --- | --- | --- |
| 0 | 1.000 | 占据 |
| **128** | **0.498** | **未知（规划器不走）** |
| **205** | **0.1961** | **自由（`v > 204` 就算 free）** |
| 254 / 255 | ≈0 | 自由 |

205 是 ROS `map_saver` 配 `free_thresh: 0.196` 的约定；我们的 yaml 是 `0.2`，差 0.004
就翻到了自由一侧。所以在平台/遥控器上「擦成未知 (205)」标出来的禁行区，**本体一直当
可通行**——事故里狗就是这么开进去的。

已于 2026-11-24 改掉：

- 中台橡皮擦只写 **254（可通行）/ 128（未知）**，旧的 205 提交后归一到 128
  （`backend/src/business/dog/map/package.rs`：`ERASE_FREE` / `ERASE_UNKNOWN` /
  `normalize_erase_value`），其它灰度值直接 400；
- 前端画笔改成「擦成未知 (128)」（`frontend/src/views/dog/map/MapEditorDialog.vue`）；
  **2026-11-26 起又把这个选项去掉**：平台橡皮擦只写 254，与遥控器一致（遥控器保存时按
  「根图 + 擦除圆」重算，表达不了未知，两边口径不同就会被它冲掉），要标禁行用
  「禁止区域」（栅格刷成 `0`）；接口仍接受 `128` / 旧 `205`；
- 存量包用 `business/tools/map_unknown_value.py` 把 205 批量改成 128（干跑 → `--apply`），
  再走「修改 / 派生版本 → 上传 → 发布 → 下发地图 → 4030 载图」；
- 平台校验把 205 也算未知，所以即使有人还在用旧值，发布时也能看到报警/拦截。

> 注意：地图包里的**原始建图** `map.pgm` 用的是 `0/128/255`，128 本来就是它的未知值；
> 205 只出现在 `map_edit/`（平台 / 遥控器编辑版）。改 205→128 是在向原始约定靠拢。

### 8.4 回归

```bash
cd business/server && cargo test --lib handlers::maps::clearance
cd business/server && cargo test --test route_clearance
cd backend && cargo test --lib business::dog::map
```

- `handlers::maps::clearance::tests::leg_crossing_*`：未知/205 长度、最长连续段、
  128 与 205 的区分、零长度航段；
- `tests/route_clearance.rs`（黑盒）：12 m×2 m 的合成地图，横穿 7 m 未知区 →
  「航段穿越未知区域」不通过、发布 400 且文案点出「205 本体当可通行」；
  横穿 2 m 未知 → 报警但可发布、发布事件留痕；横穿 0.6 m 障碍 → 发布 400；
- `business::dog::map::package::tests::legacy_unknown_205_is_rewritten_as_128` /
  `rejects_unsupported_erase_values`：旧值归一、非法灰度拒绝。
