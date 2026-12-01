# 航点红外测温（路线动作「红外测温」）

2026-12-02 起，巡检路线里可以给航点配「红外测温」：狗跑到该点，**板端**向热成像模组
要一次温度读数，超过告警阈值就上报平台（告警中心 + 企业微信 + 自动建单），正常读数
只在任务时间线留一行。模组自己那套 WEB API 见 `business/docs/热成像文档.txt`。

> 现场要点：热成像模组是**独立设备**——现场这台在狗体网段 **`192.168.234.201`**
> （背包板 eth0 直连能开 `/setting/thermal`；厂商文档示例是 `192.168.2.254`，
> 换模组/网段用板端 `THERMAL_HOST` 覆盖），不是背包相机。
> 红外相机 `dog-ipcam` 只出画面、读不到温度；要温度只能走这条链路。

## 1. 动作字段

路线编辑器「航点动作 → 红外测温」：

| 字段 | 默认 | 说明 |
|---|---|---|
| `thermalThreshold` | `65` | **告警阈值（℃，数字输入框）**：读数 ≥ 它就算超阈值；范围 -20~400 |
| `thermalRegion` | `null` | `null` = 全屏最高温（推荐）；`0`~`9` = 热成像模组上已配好的第 N 个测温区域 |

`threshold` 只当**展示文案**（卡片 / 列表上的「最高温 ≥ 65℃ 告警」），保存时由
`thermalThreshold` 生成；老数据只有文案（`> 65℃ 生成告警`）时，编辑器与客户端都从里面
抠数字兜底，所以升级不会丢阈值。

为什么阈值是数字框而不是文本框：原来那个自由文本没人解析，写「超过 65 度报警」也能存，
板端根本读不出数字——现场配了也等于没配。

## 2. 链路

```text
路线动作 thermalThreshold / thermalRegion → task_dispatch 的 routeData（原样下发）
  → 设备客户端在 5009 到点（patrol.point_arrived / waiting）
    → POST 板端 Agent /api/thermal/measure（`backend/thermal.py`）
      → GET 热成像 /setting/zoneTempInfo（全屏最高温 + 各区域温度）
        阈值 > 150℃ 时先 PUT /setting/thermal {"range":1} 切高量程
    → 客户端判 over 并上报 event(eventType = "thermal")
      → 业务平台：task_events 留一行；over = true 时落 alerts + 企业微信 + 自动建单
```

- **谁触发**：设备客户端（与 Agent 同机 `127.0.0.1:8000`）。测温时机只有 5009 的状态机
  知道；平台/浏览器不直接调模组（模组只在现场内网）。
- **到点同步测一次**：5009 每 500ms 一帧，按「(任务, 航点) 已经测过」去重；模组没上电时
  最多 `THERMAL_TIMEOUT_SECS`（默认 3s）超时，不会把 5009 处理链路拖死。
- **告警口径**：只有超阈值才落告警。读数正常 / 测温失败都只写 `task_events`
  （模组没上电不该半夜叫人；正常读数也不是处置事项）。
- **去重键**：`thermal:<设备>:<任务号>:<航点下标>`——同一处过热在 24h 内复用同一张工单，
  不拿带温度读数的标题比相等（每轮读数都会变）。

## 3. 代码地图

| 位置 | 作用 |
|---|---|
| `web/src/utils/constants.ts` | 阈值范围 / 默认值 / 展示文案（`clampThermalThreshold` / `thermalThresholdText`） |
| `web/src/views/routes/index.vue` | 动作表单（数字输入框 + 区域下拉）、保存时生成 `threshold` 文案 |
| `client/src/actions/thermal.rs` | 解析路线动作、到点调板端、判 `over`、上报 `event(thermal)` |
| `client/src/task/pump.rs` | 到点 / 终态 / 取消时的起停时机 |
| `backpack_dashboard/backend/thermal.py` | 调模组、解析读数、切量程、判定 `over` |
| `backpack_dashboard/backend/agent.py` | `GET /api/thermal/status`、`POST /api/thermal/measure` |
| `server/src/device/gateway/thermal.rs` | 落任务时间线 / 告警 / 推群 |

## 4. 板端参数

`backpack_dashboard/backend/config.py`（都可用同名环境变量覆盖）：

| 变量 | 默认 | 说明 |
|---|---|---|
| `THERMAL_ENABLED` | `1` | 板端总开关 |
| `THERMAL_HOST` | `192.168.234.201` | 热成像模组地址（可带端口；厂商文档示例是 `192.168.2.254`） |
| `THERMAL_TIMEOUT_SECS` | `3` | 单次 HTTP 超时（秒） |
| `THERMAL_DEFAULT_THRESHOLD` | `65` | 动作没配阈值时的默认值（℃） |
| `THERMAL_MIN_THRESHOLD` / `THERMAL_MAX_THRESHOLD` | `-20` / `400` | 阈值夹取范围（℃） |
| `THERMAL_SWITCH_RANGE` | `1` | 阈值 > 150℃ 时自动切高量程 |

客户端开关：`--no-thermal` / `ROBODOG_THERMAL_ENABLED=0`（没接模组的板子上省一次超时等待）。

## 5. 排查

1. **看到了「测温失败」时间线**：看客户端日志 `航点测温：… 调板端失败` 与板端
   `journalctl -u backpack-agent | grep thermal`；常见原因：模组没上电 / IP 不对 /
   `THERMAL_ENABLED=0`。
2. **指定区域报「没有第 N 个测温区域」**：区域是在**热成像模组自己的页面**上配的
   （`/setting/objectTemperature`），平台只按编号读；先配区域或改回「全屏最高温」。
3. **阈值 300℃ 但读数只有 140℃ 上下**：那是低量程封顶值。确认 `THERMAL_SWITCH_RANGE=1`，
   或手工在模组页面上把量程切到 0~400℃。
4. **没有告警但读数超阈值**：先看任务时间线里 `over` 是不是 true；再确认
   `settings.alert_only_in_task`（默认开）——测温发生在任务执行期间才会建单 + 推群。
5. **阈值改不动 / 显示成旧文案**：老路线只有 `threshold` 文案，编辑器打开后保存一次即可
   写入 `thermalThreshold`。

## 6. 回归

```bash
python3 business/backpack_dashboard/backend/tools/thermal_selftest.py   # 模组读数 / 区域 / 量程 / 失败兜底
cargo test --manifest-path business/client/Cargo.toml thermal           # 解析 / 去重 / 上报事件 / 假 Agent
cargo test --manifest-path business/server/Cargo.toml --test thermal_alert  # 告警 + 时间线 + 去重键
```

`thermal_selftest.py` 用本地假模组（`http.server`）跑真实实现，不需要硬件。
