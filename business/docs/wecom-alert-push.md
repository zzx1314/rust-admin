# 企业微信群机器人告警推送

> 状态：已上线（2026-11 落地并端到端验证；告警自动派单 2026-11 追加）
> 代码：`server/src/alert/notify/`（核心）、`server/src/alert/alert_flow.rs`（告警 → 责任人 → 工单）、
> `server/src/handlers/notifications.rs`（接口）、
> `server/migrations/019_notifications.sql`（推送记录表）、
> `server/migrations/021_alert_dispatch.sql`（告警派单列）
> 需求来源：执行任务时出现异常告警，要推到企业微信群，值班的人手机能收到；
> 并且**告警要落到具体责任人头上**（自动建工单），不能只是群里刷一条消息

本文是这份功能的**设计与扩展说明**，不是使用手册。使用手册在
[`../README.md`](../README.md) 的「企业微信告警推送」一节；本文记录的是
「为什么这么做」「参数在哪」「以后要加东西该改哪里」。

---

## 1. 先说结论：能做什么，不能做什么

| 能 | 不能 |
| --- | --- |
| 把告警 / 任务异常以 markdown 卡片推到**一个**企业微信群 | **用代码创建群机器人** —— 官方没有这个接口，只能在企微客户端里手动建 |
| 按级别过滤、按业务类型分开关、夜间只推严重 | 接收群里的回复（webhook 单向，只能发） |
| 失败时在页面上看到企业微信返回的 `errcode` | 保证送达（企业微信不返回 ACK，只有 `errcode: 0`） |
| 按**当天排班**把告警派给当班责任人、自动建工单，并 `@` 到人 | 猜到「谁真的在现场」—— 名单来自平台里的排班，没排班就只能兜底到园区负责人 |
| 把 AI 识别的**证据图**作为图片消息发到群里（`msgtype=image`，卡片之后一条） | 在 markdown 卡片里嵌图（群机器人 markdown 不支持 `![]()`），也不能让企微去拉我们的内网地址 |

**"建机器人"这一步是人工的**，代码只负责「配了地址就发」。所以需求里
"在一个群聊创建一个机器人"落地成：文档教人建 → 拿到 webhook → **粘贴到
平台设置页**（或部署方写环境变量）→ 页面点「发送测试消息」验证。
这三步之外的一切都自动化了。

### 建机器人（一次性人工操作）

1. 企业微信 PC 端 → 目标群 → 右上角「···」→ **添加群机器人** → 新建 → 起名 → 添加
2. 弹窗里点**复制地址**，形如
   `https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=94fdb35e-...`
3. 关掉窗口即完成

前置条件（三条任一不满足就看不到入口）：内部群（带「外部」标签的群不支持）、
群没开「仅群主/管理员可管理」、企业管理员没在管理后台禁用群机器人。

坑：
- **地址就是全部凭据**，无加签，谁拿到谁能往群里发消息
- 只有创建者能看到 webhook（其他人点开机器人详情看不到）
- 删掉机器人 → 地址永久失效，重新添加得到**新 key**
- 一个机器人绑一个群；要发两个群就建两个机器人

---

## 2. 架构

```
                    ┌─ gateway.rs  设备事件 error/fault/obstacle
                    ├─ gateway.rs  心跳看门狗（设备掉线）
  告警落库后的 6 处 ─┼─ gateway.rs  控制权抢占 AL-CTRL-*
      调用点        ├─ gateway.rs  心跳低电量 AL-BAT-*（唯一不看「执行计划期间」的）
                    ├─ ai_patrol.rs AI 识别检出
                    └─ handlers/alerts.rs 手动新建
                              │
                              ▼
                   notify::alert_created(state, alert_code)
                              │  ⓪ alert_flow::should_dispatch —— 不是「执行计划期间」
                              │     的告警（掉线 / 抢占 / 手动新建）到此为止：只落库
                              │  ① alert_flow::on_alert —— 按当天排班找责任人
                              │     并自动建工单（**不看推送开关**，先落单）
                              │  ② 查 notifications 开关（DB）
                              │  ③ 按 alert_code 回查设备/园区
                              │  ④ 渲染 Notice + 去重 → try_send
                    ┌─────────┴──────────┐
   任务异常 3 处 ────┤ notify::task_abnormal(task_code, level, reason)
   （客户端上报 / 看门狗 / 手动置异常不做）   │
                              ▼
                    mpsc::channel(256)   ← 同步 try_send，永不 await
                              │
                              ▼
                      单个 consumer task
                              │  · 令牌桶限流 18/min（@all 占 2 个额度，带证据图再 +1）
                              │  · 正文 markdown → 证据图 msgtype=image（各算一条消息）
                              │  · 4096 字节截断
                              │  · 45009 退避重试 / 9xxxx 直接放弃
                              ▼
                    POST qyapi.weixin.qq.com/cgi-bin/webhook/send
                              │
                              ▼
                    notifications 表（sent / failed + errcode）
```

### 四条不可让步的设计约束

1. **绝不在 WS handler / 看门狗里 await 外网 HTTP。**
   一次 `qyapi` 超时是 10s，`handle_heartbeat` 是每 10s 一帧的心跳路径，
   同步发消息会直接把设备网关拖垮。所以入队用 `try_send`，队列满就丢并计数。

2. **告警写入点必须收敛成一个出口。**
   改造前 5 处各写各的 SQL、各自生成 `alert_code`（`AL-WS-*` / `AL-HB-*` /
   `AL-CTRL-*` / `AL-{next_id:03}`）。推送如果跟着复制 5 遍，半年后就没人说得清
   "哪条告警会进群"。现在调用点只写一行 `notify::alert_created(state, &code)`，
   消息内容一律由 `alert_code` 回查得到 —— 调用点不需要知道消息长什么样。

3. **派单不能依赖推送通道。**
   现场很可能根本没配 webhook（内网部署、群机器人还没建），但「告警要有人管」
   不能跟着通道一起失效。所以 `alert_flow::on_alert` 跑在 `notify::alert_created`
   的最前面、`channel_enabled()` 判断之前，推送只是它后面的一条旁路。

4. **webhook 地址仍然不进 `server.toml`，但可以进库。**
   地址即凭据，写进配置文件就等于进 git。2026-11 起改为「平台设置页优先、环境变量兜底」：

   - 存 `settings.wecom_webhook`，`value_type = 'secret'` → **不出现在**
     通用 `GET /api/settings` 列表里，`PUT /api/settings` 直接拒收；
   - 读写走专用接口 `GET/PUT /api/notifications/webhook`，**读只回掩码**
     （`…?key=94fdb35e…`），完整地址不出后端；
   - 地址**不在启动时固化**：`Notifier` 持一个可写槽（`set_webhook`），
     设置页保存后下一条消息就用新地址，**不用重启进程**；
   - 日志只打 key 末 6 位（`notify::key_tail`），和其它凭据一致。

   为什么不再强制只走环境变量：现场改一次地址要 SSH + 改 env + 重启服务，
   而「群机器人被删了、换了个群」是最常见的一次性运维动作，全卡在运维手上。
   只信任部署方锁定的部署，把 `ROBODOG_WECOM_WEBHOOK` 写进 `robodog.env`
   并且**不在页面填**即可（平台配置为空时自动回退环境变量）。

---

## 3. 代码地图

| 位置 | 职责 |
| --- | --- |
| `notify.rs:39-43` | 三个常量：`MARKDOWN_LIMIT=4000` / `TEXT_LIMIT=2000` / `RATE_PER_MIN=18` |
| `notify.rs` `enum Level` | `Info < Warning < Critical`，`parse()` 容错（未知→警告） |
| `notify.rs` `enum Channel` | `Alert` / `Task`，各绑一对 settings 键 |
| `notify.rs:142` `Notice::markdown()` | 渲染，只使用企微支持的语法 |
| `notify.rs` `Notice::mention_text()` | @责任人 / @所有人用的**单行提醒**：只拼级别 + 标题 + 前两个字段 |
| `notify.rs:193` `truncate_bytes()` | 按字节截断且不切半个汉字 |
| `notify.rs` `struct Dedupe` | 5 分钟静默窗，键 `alert:{code}` / `task:{code}`；跟单用 `alert-repeat:{工单}`（连刷合并）。**AI 命中例外：按结构化键 `ai:<设备>:<任务>:<航点>:<类别>` + 1 分钟** |
| `notify.rs:243` `struct RateGate` | 固定窗口令牌桶 |
| `notify.rs:313` `Notifier::channel()` | 装配句柄 + 消费端；无 webhook 返回 `None` |
| `notify.rs` `Notifier::enqueue()` | **同步**：级别过滤 → 去重（被挡时打 info，带剩余秒数）→ `try_send` |
| `notify.rs:394` `run_consumer()` | 单消费者循环，`select!` 收消息 + 60s tick 刷溢出汇总 |
| `notify.rs` `deliver()` | @all 那条 + markdown 那条，含重试与落库；有 `mentions` 时改发 `mentioned_mobile_list` |
| `notify.rs:551` `post()` | HTTP + `errcode` 分类（45009 / 其他 / 传输错误） |
| `notify.rs` `channel_enabled()` | 读两个 settings 键，缺行视为开启 |
| `notify.rs` `repeat_push_enabled()` | 读 `wecom_alert_repeat_push`：跟单告警还推不推（缺行 = 推） |
| `notify.rs` `alert_created()` | 告警入口：**先判「是不是执行计划期间的告警」**（`should_dispatch`）→ 派单（`alert_flow`）→ 推送 |
| `notify.rs` `alert_created_with_image()` | 同上，额外把证据图作为**第二条**消息发（`msgtype=image`）；开关 `wecom_alert_image` |
| `notify.rs` `evidence_image()` / `NoticeImage` | 证据图校验（base64 / ≤2MB / JPG-PNG）+ 算 md5（**base64 之前**的字节） |
| `notify.rs` `send_image()` | 卡片发成功后再发图片；失败只打 WARN（正文已送达） |
| `client/src/ai_patrol/evidence.rs` `evidence_image_base64()` | 客户端从板端磁盘读数量告警的证据图 → `ai_alert.evidenceImage`（平台读不到那个文件系统） |
| `client/src/ai_patrol/{window,evidence}.rs` `window_evidence()` / `newest_evidence_file()` | 实时检出：扫 `<jobs_dir>/<plan>/pt<n>/` 取本轮最新命中帧（退路）+ 窗口收尾时补扫 |
| `client/src/ai_patrol/{evidence,agent}.rs` `plan_hit_evidence()` / `send_detect()` | 实时检出：挂起命中 → `plan_hit.evidence` 一到就读图带 `ai_detect.evidenceImage` 上报 |
| `client/src/ai_patrol/window.rs` `Leftover` + `client/src/ai_patrol/agent.rs` `send_evidence()` | 卡片已发、图晚到：停识别扫到图后补一条 `ai_evidence` |
| `server/src/ai_patrol/` `on_client_evidence()` | `ai_evidence` 入口：本窗口还没带过图的那条告警 → `notify::alert_evidence` |
| `notify.rs` `alert_evidence()` / `Notice.image_only` | 只补一张 `msgtype=image`（不重发卡片、不写 notifications） |
| `notify.rs` `count_matched()` | **数量核对一致**的回执：只推群，**不落告警、不建工单**（`ref_type=count`，不走 `alert_flow`）；航点动作 `notifyWhenCountOk` 才开 |
| `server/src/ai_patrol/` `on_client_count()` / `record_count_ok()` / `plan_hit_count_ok()` | `ai_count` / 直连 SSE 的「一致」结论 → `notify::count_matched` + 任务时间线 |
| `server/src/ai_patrol/` `record_hit()` | 检出告警入口：告警正文带「（证据：路径）」，有字节就走 `alert_created_with_image`（群卡片正文会去掉路径，见 `notify::without_evidence_path`） |
| `notify.rs` `task_abnormal()` | 任务异常入口：同样带「当班责任人」并 @ 到人 |
| `alert_flow.rs` `should_dispatch()` | 第一道门：只有「执行计划期间」的告警才建单 + 推群（`alert_only_in_task`） |
| `alert_flow.rs` `IGNORE_CODES_SETTING` / `parse_ignored_codes()` / `fault_code_ignored()` / `message_ignored()` | 告警白名单：读 `alert_ignore_fault_codes`，命中的故障码**连告警都不落**（见下面「告警白名单」） |
| `gateway.rs` `fault_code()` | 从本体文案抽故障码：白名单与自动工单去重键**共用这一份解析** |
| `gateway.rs` `handle_device_event()` | 设备事件入口：先过白名单，再落 `alerts` → `notify::alert_created()` |
| `alert_flow.rs` `in_task_execution()` | 判据：告警绑定的设备当时有 `执行中` 的任务 |
| `alert_flow.rs` `only_in_task_enabled()` | 读 `alert_only_in_task` 开关（缺行视为开启，关掉就回到「所有告警都建单推群」） |
| `alert_flow.rs` `on_alert()` | 告警 → 责任人 → 自动建工单 → 回写 `alerts` 四列 |
| `alert_flow.rs` `candidate_score()` | 排班匹配打分（同任务 40 / 同区域 20 / 同园区 10 / 已发布 4 / 有责任人 2 / 在岗 1） |
| `alert_flow.rs` `responsible_for_task()` | 任务异常推送复用同一套匹配（只找人，不建单） |
| `alert_flow.rs` `auto_workorder_enabled()` | 读 `alert_auto_workorder` 开关（缺行视为开启） |
| `handlers/workorders.rs` `create_order_core()` | 建单核心（人工转单 `promote_alert=true`，自动派单 `false`） |
| `notify.rs:787` `send_test()` | 同步发测试消息，返回企微原文 |
| `notify.rs` `stored_webhook()` | 启动时从 `settings` 读平台侧地址（空 = 未配） |
| `notify.rs` `validate_webhook()` | 保存前校验：http(s)、必须带 `key=`、不能有空白 |
| `notify.rs` `mask_webhook()` / `key_tail()` | 读接口回显前 8 位 / 日志只打末 6 位 |
| `notify.rs` `Notifier::set_webhook()` | 热更新地址（设置页保存后立即生效） |
| `notify.rs` `Notifier::webhook_snapshot()` | 当前地址 + 来源（`Platform` / `Env`） |
| `handlers/notifications.rs` | `GET /api/notifications`、`POST /api/notifications/test`、`GET/PUT /api/notifications/webhook` |
| `handlers/settings.rs` | 通用设置列表过滤 `value_type='secret'`，并拒收此类键 |
| `config.rs` | `wecom_enabled` / `wecom_webhook`（环境变量兜底） / `wecom_min_level` / `wecom_mention_all` / `public_url` |
| `main.rs` | `stored_webhook()` → 装配 `Notifier`，`notify::spawn(state, rx)` |
| `seed.rs` | 播种 `wecom_alert_push` / `wecom_task_abnormal` / `alert_auto_workorder` / `alert_ignore_fault_codes`（默认 `12608,13440`） + `wecom_webhook`（secret，空值） |
| `web/src/views/settings/index.vue` | 开关 + 告警白名单输入框 + webhook 地址配置（掩码 + 来源）+ 「发送测试消息」+ 最近 5 条推送记录 |

### 触发点清单

| # | 触发 | 位置 | 级别 |
| --- | --- | --- | --- |
| 1 | 设备事件 `error` / `fault` / `obstacle` | `gateway.rs:1587` | `error`→严重，`fault` 看 `severity>=2` |
| 2 | 心跳超时被置离线 | `gateway.rs:625` | 警告 |
| 3 | `ctrl_source=3` 控制权被抢 | `gateway.rs:1363` | 警告 |
| 3b | 心跳电量 **<** `battery_threshold`（默认 20%；等于阈值不报，`0` / 负数按读取异常忽略） | `gateway.rs` `check_low_battery` | 警告（接入充电桩 / 回升到阈值 +5% 自动结案；**不看执行计划期间**） |
| 4 | AI 识别检出 / 数量核对不一致 /**未检出** | `ai_patrol.rs` `record_hit` / `record_count_alert` / `record_missing_alert` | 警告（前两个带证据图） |
| 4b | 数量核对**一致**（航点勾了 `notifyWhenCountOk`） | `ai_patrol.rs` `record_count_ok` → `notify::count_matched` | 提示（`bypass_min_level`：显式开关优先于全局级别过滤） |

> ⚠️ **数量核对任务（`checkType=count`）只推「数量核对不一致」那一条**：检出（`record_hit`）
> 是过程数据，一个航点检出 3 类目标就会产生 3 条告警 / 3 张工单 / 3 条群消息，
> 把真正要处置的「检查 N 个、实际检出 M 个」淹掉。这些检出只写任务时间线留痕，
> 不落告警、不建工单、不推群（`exist` 任务的检出照旧推）。
>
> 核对**一致**默认也不出声；想留一条「这轮核对上了」的回执，给航点动作勾
> `notifyWhenCountOk`：`ai_start` 把它下发给客户端，板端 `plan_hit.count_ok=true` 时
> 客户端转 `ai_count`（服务端直连模式自己从 SSE 的 `plan_hit` 认），
> `record_count_ok` → `notify::count_matched` **只推企业微信群，不落 `alerts`、不建工单**
> （`notifications.ref_type=count`，设置页推送记录显示为「数量核对回执」）。
| 5 | 页面手动新建告警 | `handlers/alerts.rs` `create_alert` | 按填写 |
| 6 | 客户端上报任务 `异常` | `gateway.rs:1492` | 警告 |
| 7 | 任务看门狗判异常 | `gateway.rs:752` | 设备离线→**严重**，否则警告 |

**故意不推的**：急停解除 / 控制权收回 / 告警被标记已处理（状态反转，纯刷屏）；
运营在页面上手动把任务改成异常（自己点的，不用通知自己）；**命中告警白名单的故障码**
（见下面「告警白名单」，连 `alerts` 都不落）。

### 告警白名单（忽略的故障码）

`gateway::handle_device_event` 在落库**之前**先过一道白名单（`alert_flow::message_ignored`）：
命中 `settings.alert_ignore_fault_codes` 的故障码**不落 `alerts`、不建工单、不推企业微信**，
只在 `task_events` 事件流里留一行（排查时要能证明「本体确实报过」）。

> 事件流那行**不能一起省**：`ctrl_source=3` 的文案判断
> （`gateway::recent_capability_busy`）正是翻 `task_events` 里的 `13440` / `13897`
> 才能区分「本体能力被占」和「遥控器被接管」。

| 故障码 | 现场表现 | 为什么默认压掉 |
| --- | --- | --- |
| `12608` RS 与 lidar 时间不同步（级别 1） | 每 ~90s 一条 | 一直是它，真正要处置的是根因；不去重时 5 分钟两张工单 |
| `13440` 导航指令非法（级别 2） | 跟着 `13897 capability busy` | 派生现象，看根因（控制权 / 能力占用）那条 |

几条不能松的口径：

- **默认值就是上表两条**（`seed.rs`，`INSERT OR IGNORE`，老库升级自动补上）；
  留空 = 全部告警照旧（**不能**把「没配」当成「全静默」）。
- **只认故障码，不认文案**：解析复用 `gateway::fault_code`（与自动工单去重键同一份），
  取不到 `code=` 的事件（人工事件 / 翻译文案）一律不过滤。
- 白名单是**更靠前的一道门**，不替代 `alert_only_in_task`：白名单命中的根本不会走到
  `notify::alert_created`，所以也不会有 `assignee` / `work_order_id` 回写。
- 每次事件读一次库（和 `channel_enabled()` 一个口径），设置页保存立即生效。
- `task_events` 那行**必须保留**（见上）：一起过滤掉，`ctrl_source=3` 就退化成
  「可能是遥控器」。
- 回归用例：`server/tests/alert_whitelist.rs`（默认白名单、非白名单照旧、运行时改配置、
  无码事件不过滤）+ `alert_flow::tests::ignored_codes_parse_tolerates_what_people_paste`。

### 只有「执行计划期间」的告警才建单 + 推群

`notify::alert_created` 的第一道门（`alert_flow::should_dispatch`，2026-11 加）判的是
「告警绑定的设备当时有没有 `执行中` 的任务」：

| 触发点 | 算执行计划期间 | 结果 |
| --- | --- | --- |
| 1 设备事件 `error`/`fault`/`obstacle`（任务在跑） | 是 | 建单 + 推群 |
| 4 AI 识别检出 / 数量核对 / 未检出 | 是 | 建单 + 推群（`count` 任务只推「数量不一致」，检出只进任务时间线） |
| 1 设备事件（没跑任务时） | 否 | 只落库 |
| 2 心跳超时掉线 | 否 | 只落库 |
| 3 控制权被抢占 | 否 | 只落库 |
| 3b 低电量（`battery:`） | 有无都行 | **建单 + 推群**（唯一例外） |
| 5 页面手动新建（含未绑设备） | 否 | 只落库 |

「只落库」= 告警中心照常能看、能筛选、能人工转工单，但不自动建单、不进群，
`assignee` / `work_order_id` 也不回写。夜里掉线 / 遥控器抢占不再刷群，
值班的人只需要盯「巡检时发现的问题」。

开关是 `notification.alert_only_in_task`（默认开）；关掉退回老口径。
回归用例：`server/tests/alert_in_task.rs`（含开关关闭一侧）。

#### 例外：低电量一定要进群

`battery:` 键（`gateway::check_low_battery` 写的心跳低电量告警）由
`alert_flow::always_dispatched_key` 直接放行，**不经过** `in_task_execution`：
狗闲置时电量掉光，下一次派单会直接因为电量不足失败，等到「执行计划期间」再报就来不及了。

- 阈值：`settings.battery_threshold`（设置页「平台参数 → 低电量阈值」，默认 20%，非法值退回 20）。
- 边沿触发：已有一条未处理的 `AL-BAT-*` 就不再新建（心跳 10s 一帧，不能每帧一条）；
  接入充电桩（`charging=true`）或电量回到「阈值 + 5%」以上自动结案。
- 不判的情况：客户端 `mode=sim`（假电量）、`bodyOnline=false`（上一帧残留值）、设备还没绑园区
  （没有责任人可派）、心跳电量 `<= 0`（**读不到**：本体重连后的第一帧 `1315` 会带
  `power1 = power2 = 0`，BMS 还没出数 —— 2026-11-27 18:10 的
  `AL-BAT-0202222672400230-20261127181011907`「电量 0%」就是这一帧，10 秒后回升自动结案；
  现在这种帧既不落告警、也不写 `devices.battery`）。
- 回归用例：`server/tests/battery_alert.rs`。

---

## 4. 数据模型

### `notifications` 表（migration 019）

```sql
id, channel('wecom'), ref_type('alert'|'task'|'summary'|'test'), ref_id,
level('严重'|'警告'|'提示'), dedupe_key, payload,       -- payload = 实际发出的 markdown
status('sent'|'failed'), attempts, last_error, created_at, sent_at
```

为什么要落库而不是只打日志：现场问得最多的两件事是「告警到底推没推出去」和
「为什么群里没看到」。`journalctl` 里翻不到三个月前的失败记录，`last_error`
里存的是企业微信原文（`errcode 93000: invalid webhook url`），照着就能改配置。

`payload` 存**已截断的实际内容**，排查时能直接对着群里那条消息比对。

### 新增的 settings 键（`notification` 组）

| key | 默认 | 说明 |
| --- | --- | --- |
| `wecom_webhook` | `''` | **平台内配置的 webhook 地址**（`value_type='secret'`）。空 = 用环境变量；填了就以它为准，保存即生效 |
| `wecom_alert_push` | `true` | 设备异常告警推企业微信 |
| `wecom_alert_repeat_push` | `true` | 挂回在办工单的**跟单告警也推**（每次任务执行都算一次告警）。关掉 = 24h 内同一问题只推第一条 |
| `wecom_alert_image` | `true` | 告警证据图作为 `msgtype=image` 跟着卡片发（原图 ≤2MB、JPG/PNG）；关掉只发文字 |
| `wecom_task_abnormal` | `true` | 任务执行异常推企业微信 |
| `alert_auto_workorder` | `true` | 告警按当班排班自动派单并建工单（关掉只停建单，责任人解析与推送照旧） |
| `alert_only_in_task` | `true` | **只有执行计划期间**的告警才建单 + 推群；掉线 / 控制权抢占 / 手动新建只落库 |
| `alert_ignore_fault_codes` | `12608,13440` | **告警白名单**：命中的故障码不落告警、不建工单、不推群（逗号分隔；留空 = 不过滤） |

### `alerts` 派单列（migration 021）

```sql
staff_id, assignee, work_order_id, assignee_note
```

为什么放告警行而不新建表：派单结果是告警的一次性派生数据，独立表只会让告警列表
多一次 JOIN；`work_order_id` 非空同时充当**幂等守卫**（一条告警只派一单）。

`seed.rs` 用 `INSERT OR IGNORE` 每启动跑一次，所以**老库升级后自动补上**，
不需要手写迁移。

### 三层开关（都得为真）

```
wecom.enabled + webhook(平台配置 > 环境变量)  部署级：这套部署有没有这个通道
alert_push / task_timeout_notice        运营级：站内提示总开关
wecom_alert_push / wecom_task_abnormal  渠道级：这一类事件推不推企微
```

在此之上还有一层**范围**门（`alert_only_in_task`，默认开）：告警如果不是
「执行计划期间」产生的（掉线 / 控制权抢占 / 手动新建），连 `alert_auto_workorder`
的建单都不会走——三层开关全开也不会推。

再往上还有一层**白名单**（`alert_ignore_fault_codes`）：命中的故障码在**落库之前**
就被丢掉，所以三层开关全开也不会有告警行、工单和群消息。

拆三层是因为职责不同：改**有没有**通道（`wecom.enabled`）是部署决策，改**发到哪个群**
是运维在设置页里粘地址（DB，立即生效），改"这个班次别吵了"是值班长点开关（DB）。
`channel_enabled()` 每次入队都查一次库，所以页面改完**立即生效**，
代价是每次告警多 1 条索引查询（SQLite 亚毫秒，告警频率下无所谓）。

缺行视为**开启** —— 新键在旧库还没播种时，不能把告警静默掉。

---

## 5. 消息模板

```
## 🔴 <font color="warning">严重</font> · 设备异常告警
> 设备：RD-002
> 园区：张江智造园区
> 时间：2026-11-15 18:37:47
> 告警码：AL-006

**内容**：导航指令非法（13440），航点 3 无法到达

[查看详情 →](http://39.107.55.13:3008/alerts)
```

告警自动派单之后多四行（区域 / 关联计划 / 当班责任人 / 工单），`处置建议` 变成
一段话，链接改指 `/workorders?focus={id}`：

```
## 🔴 <font color="warning">严重</font> · 设备异常告警（已自动派单）
> 设备：RD-002
> 园区：张江智造园区
> 区域：装卸区
> 关联计划：装卸平台早班巡查
> 当班责任人：陈志远（运维一组） · 早班 08:00 - 16:00（SH-012）
> 工单：WO-1115-03（已自动派单）
> 时间：2026-11-15 18:37:47
> 告警码：AL-006

**内容**：导航指令非法（13440），航点 3 无法到达

**处置建议**：已按当班排班派给 陈志远（运维一组） · 早班 08:00 - 16:00（SH-012），
工单 WO-1115-03 已自动生成（当班排班 SH-012），请责任人到场确认并把处置结果回填到工单

[查看详情 →](http://39.107.55.13:3008/workorders?focus=12)
```

### 跟单告警（同一问题已挂在在办工单上）

`wecom_alert_repeat_push`（默认开）为真时，挂回老单的告警**照样推**，只是标题、
工单后缀和处置建议不同：

```
## 🟠 <font color="comment">警告</font> · 设备异常告警（跟单：同一问题第 3 次）
> 设备：RD-002
> 园区：张江智造园区
> 区域：装卸区
> 关联计划：装卸平台早班巡查
> 当班责任人：陈志远（运维一组） · 早班 08:00 - 16:00（SH-012）
> 工单：WO-1115-03（原工单，未新建）
> 时间：2026-11-16 09:12:04
> 告警码：AL-021

**内容**：AI 识别：任务「装卸平台早班巡查」航点「货架 A」检出 extinguisher · 摄像头 左后(cam3)

**处置建议**：同一问题仍在办（第 3 次告警），本次不新建工单，继续挂在原单上。
请责任人按最新情况处置并把结果回填到工单

[查看详情 →](http://39.107.55.13:3008/workorders?focus=12)
```

为什么要推：**一次任务执行就是一次告警**。周期计划跑完会回到「待执行」重跑
（`schedule::rearm_finished`），`task_code` 不变 → 去重键不变 → 老口径第二天
直接静默，群里一片安静，现场以为「巡检没跑 / 没有告警」。

跟单消息的特别处理：

- **不 @ 人**：第一条消息已经 @ 过了，每轮都 @ 等于骚扰（数量变化那条仍 @，因为它带新信息）；
- **去重键共用 `alert-repeat:{工单}`**：5 分钟窗口内的连刷仍会合并成一条，
  机器人每 90s 报一次 `12608` 不会把群刷爆；
- ⚠️ **AI 命中不走这个键**（`alerts.dedup_key` 以 `ai:` 开头 → 用
  `ai:<设备>:<任务>:<航点>:<类别>` + **1 分钟**，`AI_HIT_DEDUPE_WINDOW`）：
  一轮巡检就是一次结论，同一航点下一轮又命中是**新信息**；1 分钟只用来防抖
  （窗口抖动 / 客户端重开识别时那几秒重复上报）。2026-11-19 现场：
  取消任务后 4 分钟重跑，`AL-879/880/881` 三条 AI 告警全被上一轮的同工单推送
  （246/243/242 秒前）合并掉，群里一条都没有，看着就是「重跑后 AI 没上报」；
- **标题带「第 N 次」**：N 是这张单上的告警条数（`SELECT COUNT(*) ... WHERE work_order_id`）。

### 证据图（图片消息）

AI 识别**检出**、以及**数量核对不一致**时，群里会多一条图片——**卡片之后**的第二条 HTTP
请求，正文不变。

为什么不能嵌在卡片里：群机器人的 `markdown` 语法子集**没有图片**（`![]()` 不渲染），
只有 `markdown_v2` 支持网络图，但那个要求图片有**公网 URL** 且客户端 ≥ 4.1.36；
我们手上只有板端磁盘上的文件，所以走官方给的 `msgtype=image`：

```json
{ "msgtype": "image", "image": { "base64": "<原图字节的 base64>", "md5": "<原图字节的 md5>" } }
```

| 硬约束（企业微信） | 我们的处理 |
| --- | --- |
| 原图（base64 前）**≤ 2MB** | `notify::IMAGE_MAX_BYTES`；客户端先看文件大小，服务端再校一次，超了就只发卡片 |
| 只收 **JPG / PNG** | 两边都按**文件头**判（不信扩展名），不合格就不带图 |
| `base64` 不能带换行 | 服务端重新编码一遍（顺手吃掉客户端 `base64` 命令默认的 76 列换行） |
| `md5` 算的是 **base64 之前**的字节 | `md5::Md5::digest(&bytes)`，算错企业微信回参数错误 |
| 消息条数 20 条/分钟 | 带图的告警在本地令牌桶里占 **2 个额度** |

**图片字节怎么到服务端**（关键：平台读不到板端磁盘）：

```
板端 detect_jobs/<plan>/pt<n>/dogcam_1.jpg            ← 整帧图（框最多的那一帧）
板端 detect_jobs/<plan>/pt<n>/labels/<类别>_<时间戳>.jpg  ← 按类别各一张（只画该类的框）
        │  客户端与 Agent 同机（127.0.0.1），只有它能读盘
        ├─ 数量核对（plan_hit.evidence 直接给路径）
        │    ai_patrol::evidence_image_base64() → ai_alert.evidenceImage
        │    → 服务端 ai_patrol::on_client_alert
        └─ 实时检出（SSE detect 只有框、没有路径）
             命中先挂起（不发空卡片），等板端 plan_hit（图在它之前已落盘）
             ai_patrol::event_label_evidence() 按类别取图（evidence_by_label），
             这一类没有就退整帧图（plan_hit.evidence **且它的 counts 里有这一类**）；
             都读不到再 window_evidence() 扫 <jobs_dir>/<plan>/pt<n>/ 取本轮最新一张
             → ai_detect.evidence（路径）+ ai_detect.evidenceImage（base64）
             → 服务端 ai_patrol::on_client_detect
             等不到图（板端只命中 1 帧、采样跑不完 → plan_hit 到窗口收尾才发）：
             8s 兜底先发卡片；停识别后按类别扫 labels/ 补图 → ai_evidence（只补图，
             带 label，服务端按类别挂到对应那条告警）
             → 服务端 ai_patrol::on_client_evidence → notify::alert_evidence
        ▼
notify::evidence_image()（校验）→ Notice.image
        ▼
消费端：先发 markdown 卡片 → 再发 msgtype=image
```

约定与边界：

- **图按类别分，不能让两类共用一张**：板端一个航点写两种图 —— `pt<n>/<cam>_<时间戳>.jpg`
  是框最多的那一帧（数量结论告警用它），`pt<n>/labels/<类别>_<时间戳>.jpg` 是
  **每个类别各一张、只画该类的框**（`exist` 任务第一次命中就落盘，不等 3 帧采样；
  `count` 任务的检出不推群，不写），路径随 `evidence_by_label` 下发（`plan_hit` 与之后
  每帧 `detect` 事件都带），客户端 `event_label_evidence()` / `label_evidence()` 按类别取。为什么必须分：同一航点
  同时检出车和垃圾桶时，整帧图往往只有其中一类的框，2026-11-30 现场 AL-1673（car）
  与 AL-1674（trash_bin）两条消息内容不同、图一模一样，看图的人根本分不清哪条是哪条。
  老版本板端没有这个字段 → 空表，客户端退回整帧图（行为与以前一致，升级客户端不丢图）。
  文件名前缀口径在板端 `_safe_label` / 客户端 `safe_label` 各一份，改一边要同步改另一边。
- **航段窗口里 `plan_hit` 只写一次，后面命中的类别要各自补一张**（2026-12-03 现场
  AL-1715 / AL-1716，导航模式「航段 1→2」）：`_plan_write` 打完结论就把
  `plan["done"]` 置真、之后 `_plan_frame` 直接返回，而航段窗口能开几十分钟 ——
  先检出的灭火器把整个窗口的证据图锁死，3 秒后检出的垃圾桶只能共用那张（图上画的
  是灭火器）。现在板端 `_track_label_evidence` 不受 `done` 限制，每个类别各写
  `labels/<类别>_<时间戳>.jpg`，并把路径挂到**之后每帧 `detect` 事件**的
  `evidence_by_label` 上（不只在 `plan_hit` 上）。客户端两条例规：整帧图只给
  `plan_hit.counts` 里真有它的类别；没有自己的图就只发卡片，**不拿别人的画面顶替**。
  补图 `ai_evidence` 带 `label`，服务端按类别认领，类别对不上就不补。
- **有人能读盘的时候两类 AI 告警都带图**：检出（实时）+ 数量核对。未检出、设备故障
  这类本来就没有命中帧，仍然只发卡片（卡片里有路径就写路径）。
- **检出告警的图要等板端「采样收尾」**：板端 `_plan_frame` 命中后要连采
  `DETECT_PLAN_COUNT_SAMPLE`（默认 3）帧命中、画框存证，才发带 `evidence` 的 `plan_hit`。
  现场实测命中帧比**第一帧检出**晚 **4.6s**（2026-11-18 18:54 任务 `TK-1112-11` 航点 1 那条
  「检出 Broken trash can」因此只有卡片；客户端当时只等 2.4s）。所以客户端把命中先挂起，
  等 `plan_hit` 送证据图来**一起**上报（卡片晚几秒，但后面跟得上图）；一直等不到
  （老板端 / 画框失败）就在 `EVIDENCE_PENDING_WAIT`=8s 到期时先发卡片保告警。
- **图从哪读**：`plan_hit.evidence` 给的路径优先（板端自己写的，唯一真相），读不到再扫
  `<jobs_dir>/<planId>/pt<航点下标>/` 取**窗口开始之后**写下的最新一张（`EVIDENCE_MTIME_SLACK`=5s
  容错）。路径同时写进告警正文（`（证据：…）`，告警中心 / 工单详情可回看），
  **但企业微信群卡片的正文不带**（`notify::without_evidence_path`：图紧跟卡片后面，路径只是噪点）。
- **窗口结束时还在等图的命中**：`finish()` **先停识别再扫盘**（板端 `_plan_flush` 正是停的时候
  才把采样中的命中画框写盘）后补发，所以「狗刚命中就走向下一个点」也不会丢图。
- **卡片已经发了、图才落盘**（2026-11-18 19:35 现场：`Trash over flow` 0.29 整个窗口只命中
  1 帧，板端「连采 3 帧」的采样跑不完，`plan_hit` 到窗口收尾才发）：8s 兜底那条卡片照发，
  停识别扫到图后单独报 `ai_evidence`，服务端 `notify::alert_evidence` 只补一张
  `msgtype=image`（`Notice.image_only`：不重发卡片、不写 `notifications`、同一个告警只补一张，
  去重键 `alert-image:<告警码>`）。因为企业微信的图本来就是独立一条消息，群里看到的还是
  「卡片在前、图在后」，只是图晚了几十秒。
- **检出卡片的时延**：正常跟着 `plan_hit` 走（命中后 1~5s），比「立刻发卡片」晚几秒；
  代价是换来群里那条卡片后面必有图（真等不到图时 8s 兜底只发卡片）。
- **`jobs_dir` 从哪来**：`[ai] jobs_dir` / `ROBODOG_AI_JOBS_DIR` 优先（配了就**不**再被
  板端事件覆盖），其次从板端 `plan_hit.evidence` 反推（`<存证根>/<计划>/pt<n>/<图>`，
  见 `jobs_root_from_evidence`），最后才是内置候选 `/root/backpack_dashboard/backend/detect_jobs`、
  `/opt/xjpt/backpack_dashboard/backend/detect_jobs`、`/root/261113/backpack_dashboard/backend/detect_jobs`。
  一个都不中就不带图，告警照发。
- **推完即删板端存证**：图片那条回 `errcode 0` 之后，服务端在同一条设备 WS 上下发
  `ai_cleanup {planId, pointIndex, reason}`，客户端删掉 `detect_jobs/<计划ID>/pt<航点>/`
  （画框 JPG + `result.json` + `labels/` 里按类别那几张；计划目录空了连它一起删）。
  为什么要删：板端每个航点写「整帧一张 + 每类各一张」，
  一天几十轮巡检很快把板子存储写满，而图进了群之后没有第二次用途（平台读不到板端磁盘）。
  三条安全线：
  1. **只在推送成功后删**（`send_image` 返回 `true` 才发指令）：图片被拒 / webhook 失效 /
     设备不在线都不删，文件留着还能人工补推；
  2. **窗口还开着先记账**（`AiPatrol::pending_cleanup`）：告警往往在窗口中间就推完了，那时
     板端可能还在写图、客户端收尾还要扫盘补图（`ai_evidence`），窗口收尾（停识别 → 扫盘 →
     `ai_end`）之后才真删；
  3. **只删安全路径**：只认字母 / 数字 / 汉字 / `-` / `_` 的 `planId`，航点下标必须 ≥ 0，
     其余一律拒绝（删目录不可逆）。
  要清理哪一轮由告警的结构化去重键反推（`ai:<设备>:<任务>:<航点下标>:<what>`），设备以键里
  那个为准（报警的那个客户端，存证在它的盘上）；非 AI 告警（`fault:` / `hb:` / `ctrl:`）没有
  存证可删。
- **计划跑完就删整个计划目录**（2026-11-21 起）：`ai_cleanup` 只覆盖「推过图的那个航点」，
  `count` 任务的检出（只进任务时间线、不建单不推群）、一个都没命中的航点、图被拒 / 设备当时
  不在线——这些点永远等不到 `ai_cleanup`，`detect_jobs/<计划>/` 就一直堆在板子上，越攒越多。
  所以客户端在**任务终态 / 取消**时调 `AiPatrol::finish_plan`，把 `detect_jobs/<计划>/`
  整个删掉（`remove_plan_dir`）；本地跑的任务（`RouteRunner` 收尾）同样清。三条安全线：
  1. **等窗口收尾**：任务终态那一刻最后一个窗口可能还在收尾（停识别 → 板端 `_plan_flush`
     落盘 → 扫盘补图），先记账（`AiPatrol::ending_plans`）再起个短任务轮询，窗口跑完才删；
  2. **新一轮同名计划开始就撤销**（`AiPatrol::start` 从 `ending_plans` 里摘掉）：任务号复用 /
     重跑时目录里装的是新存证，不能删；
  3. **启动兜底清扫**（`AiPatrol::sweep_stale_plans`，`STALE_PLAN_AGE` = 3 天）：收尾没跑到
     （客户端被 kill / 断电 / 老版本）的残留，超过 3 天没动过才删，正在跑的不碰。
  板端 `evidence.cleanup_old(days)` 仍然**不自动调用**（那是另一个进程，判断不了「计划跑完没」）。
- **排查时把存证留住**（`[ai] keep_evidence` / `ROBODOG_AI_KEEP_EVIDENCE=1`，默认关）：
  打开后上面三条清理（`ai_cleanup` / `finish_plan` / `sweep_stale_plans`）**一条都不跑**，
  板端 `detect_jobs/` 原样留着给人看「告警判断对不对 / 当时到底拍到了什么」。
  关闸做在三个真删的地方（`evidence.rs::remove_point_dir` / `remove_plan_dir` /
  `sweep_plans_older_than`），所以以后新加的清理路径也绕不过去；`--print-config` 里
  `ai.keep_evidence` 能确认是否生效。代价是板子存储只增不减——排查完改回 `false` 并手动清
  `detect_jobs/`。回归：`client ai_patrol::agent_flow::keep_evidence_skips_every_cleanup_path`、
  `tests/config_tests.rs::ai_keep_evidence_defaults_to_off_and_can_be_turned_on`。
- **图片发失败不影响正文**：卡片已入群，图片只打一行 WARN（`wecom: 证据图推送失败（正文已发送）`）。
- **服务端直连板端 Agent 的模式（`ROBODOG_BACKPACK_URL`）没有图**：服务端读不到板端
  磁盘，隧道白名单也没取文件接口，只能发卡片（现场以客户端代调为主，不受影响）。
- **客户端不在板端时也没有图**：读文件失败只打 `debug`（每轮巡检都重试，不刷 WARN），
  告警本身照发。
- 开关：设置页「企业微信 · 告警证据图」（`notification.wecom_alert_image`，默认开）。
  关掉只影响图片那条，卡片/@/建单全不变。
- 回归用例：`server/tests/alert_image.rs`（入队带图 / 开关关掉 / 坏图不影响告警）、
  `server/tests/ai_client_mode.rs::hit_alert_carries_the_relayed_evidence_image`
  （检出带图走完整 WS 链路）、`notify::tests::evidence_image_*`（md5、2MB、JPG-PNG 校验）、
  `client ai_patrol::tests::evidence_image_reads_board_file_and_skips_unusable_ones`、
  `client ai_patrol::agent_flow::hit_alert_carries_the_board_evidence_frame`（扫目录取命中帧）、
  `client ai_patrol::agent_flow::evidence_landing_seconds_late_still_rides_with_the_alert`
  （2026-11-18 事故回归：图比第一帧检出晚 4.6s 也要跟着告警发）、
  `client ai_patrol::agent_flow::evidence_written_on_plan_flush_is_picked_up_at_window_end`
  （窗口收尾时板端 flush 才写图，先停再扫也要带上）、
  `client ai_patrol::agent_flow::card_sent_without_image_is_followed_by_ai_evidence` +
  `server/tests/ai_client_mode.rs::late_evidence_is_pushed_as_an_image_only_message`
  （卡片先发、图晚到 → `ai_evidence` 只补一张图，不重发卡片/不重复落告警）、
  `client ai_patrol::tests::newest_evidence_file_skips_stale_and_picks_freshest`（不拿上一轮的图）、
  `notify::tests::evidence_cleanup_parses_only_ai_keys`（反解清理目标）、
  `server/tests/ai_client_mode.rs::pushed_evidence_image_triggers_board_cleanup`（推送成功 →
  设备 WS 收到 `ai_cleanup`）、`alert_without_image_keeps_the_board_evidence` +
  `rejected_evidence_image_keeps_the_board_evidence`（没图 / 图被拒 → 不删）、
  `client ai_patrol::tests::ai_cleanup_removes_the_point_dir_after_the_image_is_pushed` +
  `ai_cleanup_while_the_window_is_open_is_deferred` + `evidence_paths_refuse_unsafe_plan_ids`、
  `client ai_patrol::agent_flow::finish_plan_removes_the_whole_plan_dir`（任务跑完整删计划目录）+
  `finish_plan_while_the_window_is_open_defers_to_the_reaper`（窗口还在收尾就先记账）+
  `sweep_removes_only_stale_plan_dirs`（启动兜底只清旧残留）。

### @ 提醒那条
有责任人手机号（或开了 `wecom_mention_all`）时，**卡片前面**还会有一条一行 `text`
专门用于 @：markdown 不支持提及，只能另发。它只做提醒、**不重复卡片内容**：

```
【严重】设备异常告警（已自动派单）　设备：RD-002　园区：张江智造园区
```

正文、工单号、处置建议只留在 markdown 卡片里——两边都拼全的话，群里每条告警
都会变成两条几乎一样的消息，现场会以为是重复告警。

「谁去处理」来自**当天排班**（`shifts`）而不是计划（`tasks`）：计划只描述
「哪个设备在什么时候跑哪条路线」，谁负责是按天、按班次排出来的。匹配打分见
`alert_flow.rs::candidate_score`，兜底 **园区负责人 → 未指派**（兜底也会建单，
让值班长在看板上改派，而不是把告警闷掉）。

任务异常多两行（任务名+编号、进度）、一行「当班责任人」和一段**处置建议**，
链接指向 `/tasks?focus={id}`。链接的前缀来自 `ROBODOG_PUBLIC_URL`，
**不配就不带链接**（猜一个地址比不给更容易误导人）。

### 企业微信的硬约束 → 代码里的处理

| 约束（官方） | 处理 | 参数 |
| --- | --- | --- |
| 20 条/分钟/机器人，超了 `45009` | 本地令牌桶 18/min，超出的**排队不丢** | `RATE_PER_MIN` |
| markdown 正文 ≤ 4096 **字节**（中文 3 字节/字），超了整条被拒 `40058` | 按字节截断 + `…（已截断）`，断言不切半个汉字 | `MARKDOWN_LIMIT=4000` |
| text ≤ 2048 字节 | 同上 | `TEXT_LIMIT=2000` |
| markdown **不支持 @ 提及** | `mention_all` 时**另发一条 text** 带 `mentioned_list:["@all"]`；否则有责任人手机号时用 `mentioned_mobile_list` @ 到人（两种都算多发一条）。**这条 text 只做提醒**：级别 + 标题 + 设备/园区，不拼正文 | `wecom_mention_all` / `staff.phone` |
| 只能发不能收 | 消息带链接，处理仍在控制台 | — |
| 支持语法有限 | 只用 `##` / `>` / `**粗**` / `[文字](url)` / `<font color>`；**不用 `-` 列表**（有单测守着） | — |

`<font color>` 只认三个值，映射：`严重→warning`（橙红）、`警告→comment`（灰）、
`提示→info`（绿）。所以严重/警告靠 emoji + 颜色双重区分。

---

## 6. 去重、限流、重试、溢出

这四个是"不被现场骂"的关键，参数都在 `notify.rs` 顶部。

| 机制 | 行为 | 为什么必须 |
| --- | --- | --- |
| **同类告警不刷屏** | 同一设备 + 同一**结构化去重键**（`alerts.dedup_key`：`ai:<设备>:<任务>:<航点>:<类别>` / `fault:<设备>:<故障码>` / `hb:` / `ctrl:`）+ 24h 内已有**在办**自动派单工单 → 新告警挂到那张单上，**不新建单**（`alert_flow::find_open_order` + `Assignment.repeated`）；没给键的来源退回旧行为（标题完全相等） | 机器人会每 90s 重复报同一个 `12608`，光靠 `alert_code` 去重无效（每次 code 都不同）；AI 告警内容带置信度/证据路径，**按标题比等于没去重**（2026-11-17 起改用结构化键，见迁移 024） |
| **跟单照推**（上面那条不再顺带静默） | 挂回老单的告警默认**照样入队**，标题带「跟单：同一问题第 N 次」，工单后缀「（原工单，未新建）」，不 @ 人；去重键共用 `alert-repeat:{工单}`，同一问题 5 分钟内的连刷合并。**AI 命中（`ai:` 键）例外**：按结构化键 + 1 分钟推，每轮一条。`wecom_alert_repeat_push=false` 退回旧口径 | 一次任务执行就是一次告警：周期计划第二天再跑同一航点必须能在群里看到（之前 24h 只推第一条，现场以为巡检没跑）。连刷保护重新交给 5 分钟窗口，而不是 24h 工单复用 |
| **跟单补推 · 数值变化** | 跟单里如果**数量核对的检出数变了**（1 个 → 2 个），消息额外带一行「数量变化：上次 1 个 → 本次 2 个」。`alert_flow::count_change` + `Assignment.follow_up` | 2026-11-17 现场：同一航点先报「检查 3 个，实际检出 1 个」，下一轮报 2 个被完全吞掉，现场以为「配了 3 个却没告警」。置信度抖动不带这行（没有信息量） |
| **去重** | 同 `dedupe_key` 5 分钟内只放行一次（`DEDUPE_WINDOW`）；被挡时打 info（含剩余秒数），`notifications` **不落行** | 心跳看门狗 15s 一轮、客户端 5s 一报进度，同一件事会被"发现"很多次；且看门狗和客户端上报都会判任务异常，靠它合并成一条 |
| **限流** | 令牌桶 18/min，满了 `sleep` 到下一窗口 | 超 20 条/分钟企微直接拒，多余的消息会丢 |
| **@all 计双份** | `cost = mention_all ? 2 : 1` | @all 实际发两条，按"消息条数"占额度 |
| **重试** | `45009` → 等到下一窗口重试一次；传输错误 → 1s/3s 退避共 3 轮；`9xxxx`（key 失效）→ 立即放弃 | 网络抖动值得重试，配置错误重试一万次也没用 |
| **溢出汇总** | 队列满时丢并计数，60s 汇总一条「另有 N 条未逐条推送」 | 宁可在群里说"积压了 47 条"，也不能静默吞掉 |

单消费者串行发送是刻意的：并发发只会更快撞限流，且顺序会乱。
代价是一条慢请求会阻塞后面的消息 —— 队列 256 深，10s 超时 × 最坏情况也可接受。

---

## 7. 排查手册

### 页面

「系统设置 → 企业微信群机器人」：

- **地址配置**：显示「已配置 / 未配置 + 来源（平台配置 / 服务端环境变量）+ 掩码地址」，
  粘贴新地址保存即生效；「清除」把平台配置置空、回退环境变量；
- **「显示原文」**：找回上次配的完整地址（只管理员，仅本次显示，不落 localStorage）；
  输入框留空**不会**清除已有配置 —— 它只是「要覆盖成什么」的入口；
- 右上按钮发测试消息（同步发，失败直接显示 errcode）；
- 下面列最近 5 条推送记录（带 `last_error`）。

### SQL

```sql
-- 最近 20 条推送：失败的看 last_error
SELECT created_at, status, level, ref_type, ref_id, attempts, last_error
  FROM notifications ORDER BY id DESC LIMIT 20;

-- 某个告警推了几次、什么时候推的
SELECT * FROM notifications WHERE dedupe_key = 'alert:AL-006';

-- 平台里配了地址没有？**不要 SELECT setting_value**（那是凭据，会进终端历史 / 截图）
SELECT setting_key, length(setting_value) AS value_len, updated_at
  FROM settings WHERE setting_key = 'wecom_webhook';
-- value_len = 0 → 平台没配，按环境变量走
```

### 接口

```bash
GET  /api/notifications?limit=20&status=failed&refType=task
POST /api/notifications/test
GET  /api/notifications/webhook            # configured / source(db|env) / masked / enabled
GET  /api/notifications/webhook?reveal=true   # 管理员取一次原文（响应多一个 url 字段）
PUT  /api/notifications/webhook            # {"webhook":"…"}；空串 = 清除并回退环境变量
```

`url` 字段用 `skip_serializing_if` 抹掉，普通读取**连 null 都没有** —— 前端拿到的
响应里根本不存在这个键，避免「顺手 console.log 就泄漏」。`reveal` 要管理员
（`claims.role == "admin"` 或中台管理员），否则 403；日志只记用户名。

### 错误码

| errcode | 含义 | 怎么办 |
| --- | --- | --- |
| `93000` | webhook 地址无效 | 机器人被删了或地址复制不全：重新建一个，把新地址粘到设置页保存（不用重启） |
| `45009` | 超频 | 调低 `RATE_PER_MIN`，或收紧 `min_level` |
| `40058` | 内容超长 | 理论上已被截断兜住；真出现说明 `MARKDOWN_LIMIT` 被改大了 |
| `connection refused` / `timeout` | 服务器出不了公网 | 见 §9「内网部署」 |

### 群里只看到一次，后面的告警没进群

先分辨是「**根本没入队**」还是「**入队了但只推了一次**」：

```sql
-- 告警到底挂在哪张单上（work_order_id 非空 = 跟单）
SELECT alert_code, occurred_at, work_order_id, dedup_key
  FROM alerts ORDER BY id DESC LIMIT 10;

-- 推送记录里有没有后面的告警（ref_id = alerts.id）
SELECT created_at, ref_type, ref_id, dedupe_key FROM notifications
 ORDER BY id DESC LIMIT 10;
```

| 现象 | 原因 | 怎么办 |
| --- | --- | --- |
| 告警有 `work_order_id`，`notifications` 里没有后来那几条 | `wecom_alert_repeat_push` 被关了 | 设置页把「企业微信 · 重复告警也推」打开（缺行 = 开） |
| 跟单消息共用的键在 5 分钟内 | `alert-repeat:{工单}` 刷屏保护，日志打 `去重窗口内，跳过`（info，带剩余秒数） | 正常；隔 5 分钟以上的下一轮会推。AI 告警不受影响（按告警码推） |
| 告警里 `dedup_key` 为空、标题又被截成同一句 | 没带结构化键的来源退回「标题相等」 | 新告警源请写 `alerts.dedup_key`（见 §10） |
| `notifications` 里根本没有 | 通道/开关/级别被拦（见 §4 三层开关） | 按上一节的排查顺序逐层看 |

### 日志

```bash
journalctl -u rust-admin-robodog -f | grep -i wecom
```
启动时打 `企业微信告警推送已配置 enabled=… min_level=… source=db|env key_tail=2c1314`
（**只打 key 末 6 位**，够核对是哪一个，又不把凭据写进日志）。
发送失败打 `wecom: 推送失败 key=… error=…`。
跟单被去重/开关拦下时分别打 `wecom: 去重窗口内，跳过`（info，带 `key` 与 `remaining_secs`）/
`wecom: 同类告警已有在办工单且关闭了重复推送，跳过`。

---

## 8. 端到端验证记录（2026-11）

真实群里收到 4 条：

1. `curl` 裸测 markdown —— 验证地址可用
2. 🔴 设备异常告警（`AL-006` / `RD-002` / 张江智造园区）—— 验证告警路径
3. 🟠 任务执行异常（`装卸平台早班巡查` / 进度 42% / silent 120s）—— 验证看门狗路径
   （手法：临时库里把任务的 `updated_at` 推回 2020，等看门狗自己判）
4. 🟢 测试消息（`/api/notifications/test`）—— 验证页面按钮

外加一次假 key 测试，页面正确显示
`errcode 93000: invalid webhook url`，且**没有**写进 `notifications` 的 sent 行。

自动化覆盖：`cargo test` 171 通过（含 `notify` 单测 10 个、`config` 单测 18 个，其中 4 个是本次新增的企微配置用例），
`cargo clippy --all-targets` 0 警告，`pnpm typecheck` + `pnpm build` 通过。
单测重点：markdown 只用企微支持的语法（断言不出现 `- ` 列表）、空字段不渲染、
超长必被压到限制内、截断点落在字符边界、去重窗口内外行为、令牌桶容量与等待时间。

---

## 9. 内网部署：发送方选择

企业微信是公网服务（`qyapi.weixin.qq.com:443`），**出站**必须通。

| 部署形态 | 能否直发 | 做法 |
| --- | --- | --- |
| 外网正式环境（`39.107.55.13:3008`） | 能 | 当前实现，业务平台直发 |
| 现场内网（无入站端口，靠反向控制信道拨中台） | **要确认** | 若不能出公网，需要中台代发 |

中台代发的改动面（预埋好了）：`notify.rs` 的出口只有 `post()` 一个函数，
将来加一个「转发到中台内部接口」的 `post` 实现即可，其余逻辑不用动 —— 
在 `crates/backend` 加 `POST /api/dogInternal/notify/wecom`，业务平台用已有的
`ROBODOG_SERVICE_TOKEN` 调它。

先确认：在业务平台机器上 `curl -m 5 https://qyapi.weixin.qq.com` 通不通。

---

## 10. 后续可做的（按性价比排序）

| 想法 | 说明 | 量级 |
| --- | --- | --- |
| **推送记录页** | 后端 `GET /api/notifications` 已就绪，设置页现在只显示最近 5 条；做成「告警中心」的一个页签，支持按状态/类型筛选、手动重发 | 半天 |
| **多群路由** | 严重 → 运维群，一般 → 值班群。现在 `Notifier` 只持有一个 `tx`，扩成 `Vec<(Channel, Sender)>` + 每个目标一套限流；配置从单 `webhook` 变成 `[[wecom.targets]]` | 1 天 |
| **恢复通知** | 设备恢复在线 / 急停解除 / 控制权收回时补一条"已恢复"。要解决"给哪条消息回复"的问题（企微不支持消息引用），建议用独立的 `ref_type='recover'` + 原 `dedupe_key` 关联 | 半天 |
| ~~**@ 具体人**~~ | ✅ 已做：按当天排班取 `staff.phone`，用 `mentioned_mobile_list` @ 到人（`alert_flow` + `Notice.mentions`）。责任人库没填手机号时只在卡片里显示姓名 | 已完成 |
| **夜间静音联动** | `night_silent` 开关已存在于 settings，可以在 `channel_enabled()` 里带上「22:00-07:00 只放行严重」 | 2 小时 |
| **告警聚合** | 同一设备连续 N 条告警折叠成一条"设备 X 在过去 10 分钟触发 N 次告警" | 半天 |

### 想加一个告警源

三种情况，按代价从低到高：

1. **新代码里 insert 告警** → 落库后加一行：
   ```rust
   crate::notify::alert_created(state, &alert_code).await;
   ```
   前提：`alert_code` 必须**全局唯一**（`alerts.alert_code` 有 UNIQUE 约束）。
   ⚠ 历史上 `handle_device_event` 用的是 `AL-WS-{日期}-{小时}`，不带设备号，
   导致同一小时全平台第二条故障插入就失败 —— 已改为 `AL-WS-{device_id}-{秒级时间戳}`。
   **新写的 alert_code 一定要带设备号和秒级/毫秒级时间戳。**

2. **不是告警，但是业务上"出事"** → 直接构造 `Notice` 入队，参考 `task_abnormal`：
   ```rust
   state.notifier.enqueue(Notice { level, ref_type: "…", dedupe_key, title, fields, .. });
   ```
   记得给 `dedupe_key` 一个能代表"同一件事"的键，否则看门狗会刷屏。

3. **新的推送渠道（钉钉/飞书/短信）** → 不动 `Notice` 和调用点，只加一个
   `enum Channel` 分支和一个 `post_xxx()`；`notifications.channel` 列已经预留。

> 白名单（`alert_ignore_fault_codes`）目前只对**设备故障事件**（带 `code=` 的 1301/1317 文案）
> 生效。新加的告警源如果也有「码」的概念，在落库前自己接一次
> `alert_flow::fault_code_ignored()`，**别加到推送层**（否则告警行、工单已经建了）。

---

## 11. 踩过的坑（别再踩）

| 坑 | 现象 | 结论 |
| --- | --- | --- |
| 告警 `alert_code` 不含设备号 | 同一小时第二条故障**静默丢失** | UNIQUE 约束 + `.ok()` 吞错 = 无声数据丢失。凡是 `.ok()` 放弃错误的地方都值得回头看 |
| 在 handler 里直接 `reqwest::post().await` | 企微超时 → 心跳处理卡 10s → 设备全掉线 | 外网调用一律入队 |
| markdown 里用 `- ` 写列表 | 群里显示字面量 `- xxx` | 群机器人 markdown 只支持部分语法 |
| 假设 markdown 能 @ | @ 不生效，没人收到提醒 | 必须另发 text + `mentioned_list` |
| @ 那一条 text 也拼上正文和前两个字段外的全部内容 | 群里每条告警都是两条几乎一样的消息（卡片 + 一长行），现场误以为告警重复了 | `Notice::mention_text()` 只当提醒：级别 + 标题 + 设备/园区；正文只留在 markdown 卡片里 |
| 长文本直接发 | `40058 content exceed max length` 整条被拒 | 企微按**字节**算，中文 3 字节/字 |
| 前端传 `ref_type` 后端收 `refType` | 筛选静默不生效 | 这个项目里模型统一 `#[serde(rename_all="camelCase")]`，Query 结构体也要加 |
| 改 `AppState` 加字段 | 7 个集成测试编译失败 | 新增字段记得改 `tests/*.rs` 的 `AppState { .. }` 字面量；`Notifier::disabled()` 就是为这个准备的 |
| 自动派单复用「告警转工单」时顺手把告警置「处理中」 | `control_source` 三个用例全红：抢占告警刚建出来就被改成「处理中」，「未处理」计数变 0 | 人工转单 = 已接手 → 推进告警状态；**自动派单的工单还在「待接单」，告警必须留在「未处理」**（`create_order_core(..., promote_alert)`） |
| 派单逻辑写在推送开关后面 | 没配 webhook 的环境里告警不建单也没人管，功能等于不存在 | 派单在建单前、`channel_enabled()` 判断之前执行 |
| 把「工单复用」当成「推送去重」 | 24h 内同一结构键只推一条：周期计划第二天再跑同一航点，群里什么都没有，现场以为「巡检没跑 / 没告警」 | 建单去重（`find_open_order`）和推不推是两件事：跟单默认照推（`wecom_alert_repeat_push`），连刷交给 5 分钟窗口 `alert-repeat:{工单}` |
| AI 命中跟设备故障共用「按工单」的跟单键 | 取消后 4 分钟内重跑同一个航点：告警入库了、工单也挂上了，但群里一条都没有（`notifications` 无行，日志只有 debug），现场判成「重跑后 AI 没上报」（2026-11-19 AL-879/880/881） | 5 分钟窗口的目标是**设备故障 90s 连刷**，不是「一轮巡检一次结论」。AI 告警（`ai:` 键）改用结构化键 + 1 分钟（只防抖，跨轮次照推），并给「去重窗口内跳过」补一条 info 日志 |
| 跟单消息也 @ 当班责任人 | 一次任务里重复告警每条都 @ 一遍，手机响个不停 | 跟单不发 mentions；只有第一条和「数量变化」那条才 @ 人 |
| 一条告警一张工单，不看去重 | 上线当天机器人每 90s 报一次 `12608`，5 分钟堆 2 张单 + 2 条群消息 | 先去重再建单：同设备 + 24h 内在办 → 复用老单并不推群 |
| 拿工单标题当「同一件事」的判据 | AI 告警内容带置信度（0.41 → 0.77）/ 证据图路径，标题一变就每轮巡检新建一张单，24h 去重等于没有 | 告警写入时带 `dedup_key`（`alerts` + `work_orders` 两列，迁移 024），`find_open_order` 优先按它比；只有无键来源才退回标题 |
| 只改 `handlers/alerts.rs` 的 SELECT | `/dashboard/summary` 500（驾驶舱自己拼了一份 `Alert` 查询） | `Alert` 结构体加列时，全仓搜一遍 `query_as::<Alert>` / `build_query_as::<Alert>` |
| webhook 只在启动时从环境变量读 | 「换个群」要 SSH 改 env 再重启，现场只能等运维 | 地址放进 `settings`（secret）+ `Notifier` 可写槽：页面保存即生效；环境变量保留为兜底 |
| 把「不想看的故障码」写在推送层 | 群里是安静了，但告警中心里还是一秒一条、还自动建单派给人 | 白名单必须卡在**落库之前**（`gateway::handle_device_event`），语料只认故障码；留空不能等于「全静默」 |
| 页面只显示掩码 + 空输入框 | 现场以为「之前配的地址丢了」，反复重新粘贴，甚至以为被清空 | 输入框 placeholder 写清「当前已配置（来源）：<掩码>」，再加「显示原文」（`?reveal=true`，仅管理员） |
| 把 secret 直接塞进通用 `settings` 行 | `GET /api/settings` 明文回显地址（地址即凭据，进页面就上屏幕） | `value_type='secret'` 的行从通用列表过滤掉，专用接口只回掩码；`PUT /api/settings` 拒收 secret 键 |

---

## 12. 部署清单

```bash
# 1. 服务器能出公网
curl -m 5 -sS https://qyapi.weixin.qq.com -o /dev/null && echo ok

# 2. 填 webhook —— 两条路，二选一
#    a) 平台里填（推荐，运维自己就能改）：系统设置 → 企业微信群机器人 → 粘贴地址 → 保存地址
#    b) 环境变量（想锁定不让页面改时用）：robodog.env 权限 600，不进 git
ssh root@39.107.55.13
vi /opt/hz/rust-admin/robodog.env
#   ROBODOG_WECOM_WEBHOOK=https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=xxx
#   ROBODOG_PUBLIC_URL=http://39.107.55.13:3008

systemctl restart rust-admin-robodog
journalctl -u rust-admin-robodog -n 20 | grep 企业微信   # 应看到"已配置 … source=… key_tail=xxxxxx"

# 3. 页面验证：系统设置 → 企业微信群机器人 → 发送测试消息
#    （平台配置改完立即生效，只有改环境变量才需要 restart）
```

`deploy/external-hz/install.sh` 的 `robodog.env` 模板已带注释占位；
`write_env` 遇到已存在的文件会**保留**，所以重新发布不会冲掉现场填的 key。
`deploy/external-hz/config/robodog.server.toml` 已配好 `public_url` 与 `[wecom] enabled`。

### 相关环境变量

| 变量 | 默认 | 说明 |
| --- | --- | --- |
| `ROBODOG_WECOM_WEBHOOK` | 空 | webhook 地址（**兜底**：平台设置页为空时才用它）。两边都空 = 整个通道关闭 |
| `ROBODOG_WECOM_ENABLED` | `true` | 部署级总开关 |
| `ROBODOG_WECOM_MIN_LEVEL` | `警告` | 推送下限（`严重`/`警告`/`提示`） |
| `ROBODOG_WECOM_MENTION_ALL` | `false` | 严重级别是否 @所有人（占双倍额度） |
| `ROBODOG_PUBLIC_URL` | 空 | 控制台对外地址，拼消息里的链接 |
