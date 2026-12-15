# 本体规划路径（1405 局部 / 1407 全局）→ 任务监控地图

> 2026-12 起。给「任务执行实时监控」的地图加一条**本体自己打算怎么走**的线：
> 我们下发的航点只是计划直连，真正绕开墙 / 走廊障碍的路径只有本体的规划器知道。

## 1. 数据从哪来

协议 `docs/zhihang-pro-api-v1.0.3.txt` §2.2.2.4（第 465~514 行）：

| type | 名称 | 触发 | 数据 |
| --- | --- | --- | --- |
| 1405 | `kLocalPath` 局部规划路径 | 「规划更新」时 | `data.poses[]`（position + orientation） |
| 1407 | `kGlobalPath` 全局规划路径 | 「规划更新」时 | `data.poses[]` |

两条都走 **bulkdata** 通道，`data.header.frame_id` 一般是 `map`，与下发到本体的
`goals[].position` **同一个地图米制坐标系**（所以前端直接用 `mapToCanvas` 画）。

### 全局 vs 局部（别搞混，这是两个东西）

| | 1407 全局规划 | 1405 局部规划 |
| --- | --- | --- |
| 谁算 | 全局规划器（静态代价地图） | 控制器（狗周围几米的局部代价地图） |
| 范围 | 当前位姿 → 目标点，**整段** | 未来 1~3 s / 几米 |
| 更新 | 只在「新目标 / 路径失效（冒出障碍 / 偏离）」时 | 每个控制周期都重算 |
| 形状 | 一条稳定的长折线 | 短弧；脱困 / 转向时是原地弧或抖动 |
| 页面上 | **常显**（靛蓝细实线，画在计划航点下面） | 默认**不画**，勾「局部路径（调试）」才显示 |

局部路径的正确用途是排障，不是给人看路线：
局部路径一直在但狗不动 → 底盘 / 控制权（`ctrl_source`）问题；局部路径是一圈原地弧
→ 在脱困 / 反复转向；局部路径空了 / 一直超时 → 控制器放弃，通常伴随
`13377 / 13446`。

## 2. 链路（四段，任何一段拿不到都只是少画一条线）

```
本体 1405/1407 ──bulkdata──▶ 设备客户端(cell) ──WS path──▶ 业务平台(进程内缓存) ──GET /api/devices/{id}/path?taskCode=…──▶ 任务监控地图
本体 1401     ──bulkdata──▶ 设备客户端(cell) ──WS body_pose──▶ 同上（同一份缓存）
```

| 位置 | 做了什么 |
| --- | --- |
| `client/src/task/body_path.rs` | 解析 `poses[]`、**1Hz 节流 + 形状去重 + 20 s 保活重发**、降采样到 600 点；换任务时清节流痕迹 |
| `client/src/task/pump.rs` | `T_GLOBAL_PATH` / `T_LOCAL_PATH` → `path` 消息；`T_CURRENT_POSE` → `body_pose`（1Hz）；1 s 节拍把待发 / 需保活的那条补发（`keepalive_paths`） |
| `server/src/device/body_path.rs` | 进程内缓存（按设备、按 `taskCode`）；60 s 没更新就不返回；10 min 没动过自动回收 |
| `server/src/device/gateway/mod.rs` | `path` / `body_pose` 两条消息的路由（**不落库**）；设备断连时清缓存 |
| `server/src/device/gateway/tasks.rs` | 任务终态（完成 / 异常 / 取消）清缓存（`已暂停` **不清**，暂停后还要继续跑） |
| `server/src/handlers/devices.rs` | `GET /api/devices/{id}/path?taskCode=…` |
| `web/src/components/TaskLiveMap.vue` | 全局路径常显图层 + 局部路径调试图层；狗的点位优先用执行期位姿（朝向经 `mapYawToCanvas` 翻符号） |
| `web/src/components/TaskLiveMonitor.vue` | 「规划 N 点」chip + 「局部路径（调试）」开关 + 未上报原因 |
| `web/src/views/tasks/index.vue` | 监控 / 详情弹窗打开且任务在跑时，**2 s** 轮询一次这条接口 |

## 3. 四条硬约束（改动时别破坏）

1. **按任务号认领**：记录里存 `taskCode`，接口查询带 `taskCode`，对不上就返回空。
   否则上一轮巡检的路径会画在新一轮的地图上，看着像「狗要绕回上一轮的地方去」。
2. **不落库**：1Hz、上千个点的瞬态数据，进 SQLite 只会把库写胖；丢了只影响「这一次
   少画一条线」。要回放请用 `tasks.last_waypoint_index` / `task_events`，不是这条路径。
3. **`frame` 原样带出、前端按 `frame` 决定画不画**：nav2 的局部代价地图常在 `odom` 系，
   套进地图米制会整体偏掉（还随累计里程漂）。`global` / `local` **各自带自己的 `frame`**
   （两条可能是不同的帧），只有 `map` 才叠到栅格上，`odom` 时页面上给出文字说明。
4. **只有任务执行期间才上报**：客户端没有业务任务上下文就不发（平台认不出归属），
   任务终态 / 设备离线平台侧立刻清。老客户端不发这两条消息 → 接口返回空数组，
   页面退回「计划航点直连」，**不是 404 / 500**。
5. **形状没变也要保活重发**（2026-12-04 现场「1405 轨迹有时候会丢」）：协议 §2.2.2.4
   的 1405 / 1407 是**「规划更新时」推送**，不是 1Hz 流——全局规划只在「新目标 /
   路径失效」时重算，长直道、到点停留（AI / 拍照 / 录像）、暂停期间可能几十秒甚至
   整段都不变；局部规划在狗停住时也常是同一串点。而平台侧按 `STALE_MS`（60 s）
   判过期，超过就不再返回，地图上那条线会在任务跑到一半时**凭空消失**。所以客户端
   1 s 节拍（`Pump::run` 的 `PATH_TICK`）调 `BodyPathReporter::tick`：
   - 形状没变、距上次发送满 `PATH_KEEPALIVE_MS`（20 s）→ 重发最后一条（平台的 `at`
     跟着刷新，页面不会再把「有效」误当成「过期」）；
   - 节流窗口（1 s）里到达的**最新一帧不再直接丢**，先记着，窗口一过由节拍补发
     —— 否则那恰好是这一段最后一条规划时（刚到点 / 脱困结束 / 暂停），平台永远停在
     上一条形状；
   - 没有任务上下文不发；换任务清掉待发值（不能把上一轮的路径挂到新任务上）。
   - **任务上下文消失时把节流痕迹一起清掉**：平台在任务终态时清缓存，而「从断点继续 /
     人工重新下发 / 异常自动重派」的同一条任务 `taskCode` 不变、规划形状也可能一模一样，
     不清的话新一轮的第一帧会被「形状没变」压掉，地图上一直是空的。
6. **`1407` 的范围是「当前位姿 → 目标点」，而导航模式是一段一条 5000**：`5000 kind=2`
   只带**本段**的 `params.goals`（`plan_segments` 在每个「到点有作业」的航点切开，
   `dwell > 0` / 有拍照 / 有动作都算），所以本体的全局规划**天然只规划到本段目标**：
   一条 3 点路线在「前往 P1」时，靛蓝线止于 P1，不是 P3。这是设计要求（到点要停下来做
   AI / 拍照 / 播报），**不是规划失败**；巡检备选形态（`kind=4`，整条路径一次写入
   `nav_paths`）才会规划到最后一个点。
   ⚠️ 2026-12-14 现场反馈「规划只到半路」就是它：那时前端只要看到 `path.global` 就
   **整组直连航段都不画**，于是 P1 之后没有任何线，看着像「狗只打算走一半」。现在
   `TaskLiveMap.vue` 按「规划终点离哪个航点最近」（米制，容差 `PLAN_END_MATCH_M`=2 m）
   判：终点就是路线最后一点 → 让位（同旧行为）；不是 → 剩下没被盖住的航段照常画成
   蓝色虚线（压暗一档 `planLegsFaded`，避免抢靛蓝线的戏）。返程段（终点是起步位姿，
   不一定是路线上任何一点）同理走「不是最后一点」这条路。
7. **航点坐标用「下发时冻结」的那份**（迁移 048 `tasks.route_snapshot`）：`push_task_dispatch`
   与心跳补发发帧前把 `{routeId, routeCode, routeName, mapVersionId, routeData, frozenAt}`
   写进任务（`device::dispatch::freeze_route_snapshot`；写失败只记日志）。`GET /tasks/{id}`
   返回、`/tasks` 列表**不带**（不分页，会把列表撑成几 MB），前端打开监控 / 详情时取一次。
   不冻结的话，路线一改（拖点 / 换朝向 / 重排），历史任务的规划线 / 狗点位 / 跳过航点标号
   就和当前路线图标整体错位 —— 2026-12-14 现场路线 39 在 11:29:45 改过（旧 P1
   `17.43,-78.40` → 新 `11.582,-76.85`，差 6.3 m），回看 11:15 那轮看着像「只规划到半路」。
   ⚠️ 弹窗开着期间也一样：详情 / 监控只在打开时取一次快照，5s 轮询的列表不带整份
   `routeData`。所以另有轻量版本号 `tasks.route_snapshot_version`（迁移 050，
   `freeze_route_snapshot` 每次写快照 +1，`/tasks` 列表带 `routeSnapshotVersion`）——
   前端发现列表里的版本号与已加载快照的版本不一致就重取 `/tasks/{id}`，避免「盯着旧
   路线看、狗已按改后的新路线在跑」。回归：`cargo test --test task_route_snapshot`。

## 4. 现场怎么确认固件到底推不推

真机固件里 `1401/1403/1405/1407` 是**可选**推送（`client/src/body/mock_body.rs` 的
注释就是这么写的），我们只在协议文档里见过它。上现场先抓帧跑一轮任务：

```bash
# 设备客户端上打开帧落盘（重启客户端生效）
ROBODOG_FRAME_DUMP=/tmp/frames.jsonl            # 或写进 client.toml 的环境
grep -c '"type":1407' /tmp/frames.jsonl
grep -c '"type":1405' /tmp/frames.jsonl
```

- 有 `1407` → 地图上会直接出现靛蓝色的「本体规划」线；
- 只有 `1405` → 勾「局部路径（调试）」能看到短线（`odom` 系的话会给出提示，不画）；
- 一条都没有 → 页面显示「本体还没上报规划路径（老客户端或不推 1405/1407 的固件）」，
  这是**已知边界**，不是故障。巡检 `kind=4`（备选形态）由本体 ALG 自己执行，
  未必跑 nav2 的 planner；`navigation`（默认形态，`kind=2`）命中率更高。

**已实测（`.236`，SN `0202222672400046`，2026-12-08）**：待命状态下抓 45 s —— `1401` 88 帧
（≈2 Hz，**不管有没有任务都在推**）、`5009` 91、`1315` 174，而 `1405` / `1407` 是 0 帧
（只在导航任务中按「规划更新」推，与协议一致）。所以「返回起点回起步位姿」这类
**待命期就要位姿**的功能在现网可用（它只依赖 `1401`，见 `task/state.rs::standstill_pose`）。

## 5. 狗的朝向：地图系 yaw 与画布旋转**差一个符号**

`body_pose` 的 `yaw`（来自 `1401 pose.orientation` 四元数）是**地图系**的：+X 为 0°、
**逆时针**为正（栅格图 map y 轴向上）。而画布（`mapToCanvas` 之后的 SVG）y 轴向下、
`rotate()` 顺时针为正 —— 所以 `web/src/utils/coords.ts::mapYawToCanvas` 要取负，
与路线编辑器画航点朝向是同一套口径（`views/routes/index.vue` 的 `rotate(-headingOf(...))`）。

⚠️ 2026-12 现场反馈「计划管理里看详情，狗在运动时朝向有时候不对」就是这里少了个负号：
直接把 `pose.yaw`（度）喂给 `rotate()`，等于把狗画成**镜像方向** —— 朝北（+90°）显示成
朝南、往前走显示成往后退；而往 ±X 方向走（yaw ≈ 0 / 180°）时又碰巧是对的，所以看着像
“有时候”不对。另外心跳退回分支（`devices.position` 相邻两帧推的 `atan2(-dy, dx)`）本来
就是画布角度，两个分支口径不一致时会让箭头每隔两三秒翻一次方向。

⚠️ **四元数不可用时不要发 `yaw`**：协议 §2.4.1 里全零四元数表示「这一帧没有位姿」，
以前客户端缺字段 / 读不全就 `unwrap_or(0.0)` → 地图上的箭头会突然指正东。现在
`client/src/task/body_path.rs::yaw_of` 返回 `Option`，不可用就**这一帧不发**（保留上一次的
位置与朝向），与 `state.rs::quaternion_of` 同一套判据。

## 6. 回归

```bash
cd business/client && cargo test body_path          # 解析 / 节流 / 去重 / 保活 / 降采样 / 位姿
cd business/server && cargo test --test body_path   # 端到端：WS → 缓存 → 接口 → 清缓存
cd business/web && npx vue-tsc --noEmit
```

客户端保活两条用例：`an_unchanged_plan_is_kept_alive_so_the_platform_does_not_expire_it`
（形状不变满 20 s 必重发）、`the_latest_frame_is_not_lost_when_it_lands_inside_the_throttle_window`
（节流窗口里的最后一条由节拍补发）、`a_new_task_never_reuses_the_previous_pending_path`。
瞄向相关：`pose_is_throttled_to_one_per_second`（四元数 90° → `yaw ≈ π/2`）、
`a_pose_without_a_usable_heading_is_not_reported`（零四元数 / 缺 `orientation` 不发，
且坏帧不占节流窗口）。
服务端用例覆盖：全局路径 + 位姿能查到、任务号对不上返回空、任务终态清掉、设备断连清掉、
不发路径的老客户端返回空数组。
