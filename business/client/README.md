# RoboDog 设备客户端

连接 RoboDog OPS 业务服务的设备客户端，同时作为**智航 Pro 机器狗本体**的驱动层。

一条任务的完整链路：

```
OPS 业务服务 ──task_dispatch──► 本客户端 ──智航 Pro WS──► 机器狗本体
（园区/任务/路线）                （协议翻译 + 执行引擎）    （建图/导航/回充）
       ▲                                │
       └──────task_progress 上报────────┘
```

建图任务还多一段**地图回传链路**（A 方案，见下文「建图回传中台」）：

```
机器狗本体 ──4001 推送地图路径──► 本客户端
                                      │ ① HTTP GET 拉 .zip 包
                                      ▼
                                本体文件服务（额外开放）
                                      │ ② POST /api/map-versions/ingest
                                      ▼
                              OPS 业务服务 ──► 中台 dog_map（同时写 map_versions）
```

`--robot` 为空时退化为纯模拟模式（只回心跳，不驱动机器人），便于前端联调。

本体建链细节（`control` / `bulkdata` 双通道、`1201/1202/1203` 时序、心跳与重连）
见 [`../docs/client-connection-guide.md`](../docs/client-connection-guide.md)。

## 架构

```
┌──────────────────┐   ws://server:3100/ws/device   ┌────────────────────┐
│  本客户端         │ ◄════════════════════════════► │  OPS Server         │
│                  │                                │  gateway.rs         │
│  main.rs         │                                └────────────────────┘
│   ├ dispatch.rs  │ 业务载荷 → FlightPlan
│   └ zhpro/       │
│      ├ client    │ ──── ws://robot:10010/control ────┐
│      ├ protocol  │ ──── ws://robot:10010/bulkdata ───┤  智航 Pro 网关
│      ├ status    │                                     │  (机器狗本体)
│      ├ mapping   │  建图 / 地图管理                     │
│      └ route     │  航线执行引擎                        ┘
│   └ mapupload.rs │ 建图完成后拉包 + 回传中台
└──────────────────┘
```

## 快速开始

```bash
cd business/client

# 0) 现场默认值已内置，直接跑即可
#    业务服务 ws://39.107.55.13:3008（正式环境外网）
#    设备编号启动时自动读本体 SN 分区（/dev/mmcblk0p5）
#    本体     192.168.234.234:10010
cargo run --

# 1) 纯模拟模式（不接本体，只跑业务协议）
cargo run -- --robot sim

# 1.5) 假本体（离线联调）：进程内起一个智航 Pro 网关模拟器，
#      任务能真正跑完，能看到发给本体的真实 5000/5014 报文
cargo run -- --device-id RD-MOCK-01 --robot mock

# 2) 接其它本体：驱动智航 Pro
cargo run -- --device-id RD-001 --robot 192.168.10.21

# 3) 指定地图根目录与建图类型
cargo run -- --device-id RD-001 --robot ws://192.168.10.21:10010 \
  --map-root /ota/alg_data/map --map-kind indoor

# 4) 只做一次建图，结束即退出（运维手工建档用）
cargo run -- --robot 192.168.10.21 --map-only --map-name "B区-20261110"

# 5) 建图完成后自动回传中台（A 方案）
#    园区归属优先用控制台绑定的园区（注册回执下发），也可用 --park-id 覆盖；
#    都没有也能回传，地图会先入库为「设备地图」等人在控制台建园区时挑图
cargo run -- --device-id RD-001 --robot 192.168.10.21 \
  --robot-file-base http://192.168.10.21:12000 \
  --api-username admin --api-password admin123

# 查看全部参数
cargo run -- --help

# 6) 现场部署：用配置文件固定参数（推荐，见 deploy/）
cp client.toml.example client.toml   # client.toml 已被 .gitignore 忽略
cargo run -- --config client.toml
cargo run -- --print-config          # 打印脱敏后的生效配置
```

## 现场部署（192.168.41.246 + 机器狗 192.168.234.234）

| 项 | 值 | 来源 |
|----|----|------|
| 业务服务（外网） | `ws://39.107.55.13:3008` | 内置默认值 `DEFAULT_SERVER_URL` |
| 设备编号 | 启动时自动读本体 SN（现场实测 `0202222672400230`） | `device_sn` 模块读 `/dev/mmcblk0p5` |
| 机器狗本体 | `192.168.234.234:10010` | 内置默认值 `DEFAULT_ROBOT_HOST` |
| 设备地图/文件服务 | `http://192.168.234.234:12000` | 由本体地址 + `robot.file_port` 推导 |

设备编号是资产级 SN，协议里没有字段可回读，所以客户端**在代码里现算**：启动时读
本体 eMMC 的 `mmcblk0p5` 分区（`src/device_sn.rs`，等价下面这条命令），不需要写进
配置文件；读不到就报错并要求 `--device-id` 显式指定，避免注册出错误/幽灵设备。

```bash
root@ubuntu-arm64:~# hexdump -C /dev/mmcblk0p5 2>/dev/null \
  | sed -n '3s/.*|\(.*\)|.*/\1/p' | tr -d ' '
0202222672400230
```

> 注意 `hexdump -C` 会把开头全 0 的行折叠成 `*`，所以这条命令里的「第 3 行」在
> 现场分区上其实位于偏移 `0x200`；客户端不依赖行号，而是扫描前 4KB 里
> `hexdump -C` 的每条 16 字节行，优先取 16 位十六进制的行。

一项式安装（编译 release、装 systemd 单元，默认值即上表）：

```bash
sudo ./deploy/install.sh                    # 已按现场值装好，无需额外参数
sudo ./deploy/check.sh                      # 连接自检（服务端口 / health / 本体 10010+12000 / 注册探针）
sudo systemctl status robodog-device-client
journalctl -u robodog-device-client -f
```

`deploy/check.sh` 只读不写设备配置，会跑一次短时注册探针（业务服务会自动建档 / 刷心跳）；
`--no-probe` 时只查端口。临时换地址自检：
`SERVER_URL=ws://10.0.0.5:3100 ROBOT_HOST=192.168.1.10 ./deploy/check.sh`。

> 首次注册会在业务库自动建档为「待绑定」，还需要在控制台设备管理里把该设备绑定到园区，
> 否则心跳/任务不推进、建图也不会回传中台。

### 升级客户端（只换二进制，不动配置）

改完 `business/client/src/**` 后升级现场那台 `.246`。**不在现场同网段**时走它上面的
frpc 反向隧道（公网 frps `:8090` → `.246:22`，见 [`../../deploy/backpack-246.md`](../../deploy/backpack-246.md)
与 [`../../deploy/backpack-246-frpc/`](../../deploy/backpack-246-frpc/)）：把下面的
`root@192.168.41.246` 换成 `-p 3006 root@39.107.55.13` 即可（`scp` 用 `-P 3006`）。

```bash
cd business/client
./deploy/build-aarch64.sh            # 交叉编译 + 校验 GLIBC ≤ 2.35
scp -P 3006 target/aarch64-unknown-linux-gnu/release/robodog-device-client \
    root@39.107.55.13:/tmp/rdc.new
ssh -p 3006 root@39.107.55.13 '
  set -e
  chmod +x /tmp/rdc.new && /tmp/rdc.new --help >/dev/null   # 在目标机上先验能跑
  cp -p /opt/robodog/client/robodog-device-client \
        /opt/robodog/client/robodog-device-client.bak-$(date +%Y%m%d-%H%M%S)
  mv /tmp/rdc.new /opt/robodog/client/robodog-device-client
  systemctl restart robodog-device-client
  sleep 6; systemctl is-active robodog-device-client
  journalctl -u robodog-device-client -n 20 --no-pager | grep -E "注册成功|语音播报|已连接"'
```

要点：

- **先看有没有任务在跑**（`journalctl -u robodog-device-client --since '20 min ago' | grep 收到任务`）：
  重启会打断正在执行的计划；
- **留备份**（`.bak-<时间戳>`，现场惯例），回滚就是把 `.bak-*` 拷回去再 restart；
- 判断「装的是不是新版本」看启动那几行日志（例如语音播报那行的措辞、各模块
  `已启用` 文案都会随版本变），`--help` 里的参数说明也算一个便宜的对账点；
- `/etc/robodog/client.toml` 不动：配置解析是 `deny_unknown_fields`，**降级**回老二进制时
  先删掉它不认识的段/行（否则起不来，报 `unknown field`）。

## 离线联调：假本体（`--robot mock`）

`--robot sim` 只回心跳，拿到 `client` 那一步就 return 了，**5000 之类的报文一条都不会生成**。
`--robot mock` 补上这段：客户端在自己进程里起一个本地 WS 服务（默认随机端口），实现真机
必经的那几条链路，然后按真机的方式连它——所以日志里的 `5000 载荷`、`5001 应答`
和接真机时逐字段一致，唯一区别是对端是模拟器，不需要现场那台狗。

```bash
# 终端 1：业务服务（配好 server.toml 的 [zentai]）
cd business/server && cargo run

# 终端 2：客户端 + 假本体，把报文全打出来
cd business/client
RUST_LOG=robodog_device_client=debug \
  cargo run -- --server ws://127.0.0.1:3100 --device-id RD-MOCK-01 --robot mock
```

首次注册仍是「待绑定」，要在控制台把 `RD-MOCK-01` 绑到园区才能下发任务。

### 模拟器实现了什么

| 链路 | 行为 |
| --- | --- |
| `1201` / `1202` / `1203` | control + bulkdata 双通道建链，`client_id` / `session_id` / bind token 全走真协议 |
| `1300` / `1301` | 网关心跳每秒应答 |
| `1315` | 1Hz 本体状态（电量 / 温度 / 里程 / `mode` / `ctrl_source=1` / `motion_status=stand` / 急停未触发） |
| `1207` | `sdk_node` / `slam` / `planner` 全部 available（否则客户端会以「SDK 节点未就绪」拒任务） |
| `1204` → `1205` | 广播 `status_code=0, client_id=本端`，客户端据此认为已拿到 RoamerX 控制权 |
| `4012` → `4013` | 上报 `map_path_list`（`map_route_exist` / `charge_point_exist` 可配） |
| `4030` → `4031` | 载图定位，随后 `5009` 的 `loc_state.status` 恒为 100 |
| `4044` → `4045` | 避障等级回显 `effective_level` |
| `5000 kind=4`（巡检，也兼容 `kind=2`）→ `5001` | 返回 `task_id`，`5009` 先 `running` 再 `success`；巡检按 `4024` 写入的路径点数逐个 `patrol.point_arrived`，每点约 1.5s |
| `5000 kind=1` → `5002` → `4001` | 建图：取消后补一条保存结果（带 `map_path`） |
| `5000 kind=3/5`、`5014` → `5015` | 回充 / 出桩 / 返航充电，同样 1.5s 后 `success` |
| `5004` / `5006` / `5002` | 暂停 / 恢复 / 取消，生命周期同步进 `5009` |

一条巡检任务跑完，终端里能看到这样的序列（`-` 是客户端发的，`+` 是假本体回的）：

```text
+ 假本体已监听 ws://127.0.0.1:43995/control（联调模式，非真机）
- 连接智航 control 通道 / bulkdata 通道
+ 假本体: ← 4012 null            → 机器人地图就绪: ROS-MAP-… 目录=2026_11_10_16_15_06
+ 假本体: ← 4044 {"level":40}    → 导航避障等级已设置: 40
+ 假本体: ← 5000 {"kind":2,…}    → 5001 应答: {"code":0,"msg":"ok","task_id":"mock-1"}
+ 假本体: ← 5014 {"map_id":…}     → 巡检结束，返回充电点
```

### 可调项（环境变量）

| 变量 | 默认 | 说明 |
| --- | --- | --- |
| `ROBODOG_MOCK_PORT` | 0（随机空闲端口） | 固定端口，便于用别的工具连它看报文 |
| `ROBODOG_MOCK_STEP_MS` | 1500 | 单个航点「走完」耗时 |
| `ROBODOG_MOCK_DIRS` | `2026_11_10_16_15_06` | `4013` 里「本体现有地图目录」，逗号分隔 |
| `ROBODOG_MOCK_NO_ROUTE` | 空 | 设 1 时 `map_route_exist=false`，强制客户端回退 2D 栅格 |

不用现场默认地图时，用业务库里任一路线的 `map_versions.source_ref` 末段来填 `ROBODOG_MOCK_DIRS`，
否则客户端会因为「地图目录对不上」拒绝下发（那是真实行为，不是模拟器的 bug）。

### 报文对账：完整帧（head + data）

两侧都能看到**完整帧**，不需要真机：

```text
# 假本体侧（收到什么就打什么，与真机网关拿到的字节一致）
假本体: ← 5000 {"head":{"type":5000,"time":1794537199977,"src":1,"msg_id":5},
               "data":{"kind":2,"name":"… · 前往 新航点 1","params":{…}}}

# 假本体侧（发出去的帧，DEBUG；1315/5009 走 TRACE）
假本体: → {"head":{"type":5001,"time":…,"src":2,"msg_id":5},"data":{"code":0,"msg":"ok","task_id":"mock-1"}}

# 客户端侧（DEBUG）
→ 智航完整帧（含 head） msg_type=5000 msg_id=5 packet={"head":{…},"data":{…}}
← 智航完整帧（含 head） packet={"head":{"type":5001,…},"data":{"code":0,"msg":"ok","task_id":"mock-1"}}
```

想留档对账就加 `ROBODOG_FRAME_DUMP=/tmp/frames.jsonl`，双向逐帧落盘：

```bash
ROBODOG_FRAME_DUMP=/tmp/frames.jsonl RUST_LOG=robodog_device_client=debug \
  ./target/debug/robodog-device-client --server ws://127.0.0.1:3100 --device-id RD-001 --robot mock

jq -c 'select(.frame.head.type==5001)' /tmp/frames.jsonl     # 只看 5001 应答
jq -c 'select(.dir=="recv" and .frame.head.type==4013)' /tmp/frames.jsonl
```

巡检（`5000 kind=4`）与导航（`5000 kind=2`）的字段对照见本文「航线执行流程」；
两种载荷由 `[robot] task_mode` 选择，同时保留。

### 边界

- **建图回传**仍然走 HTTP 文件服务（`--robot-file-base`），假本体不提供，所以联调建图任务时
  要么加 `--no-upload-map`，要么接受任务终态记「异常」（地图已保存但未入库）。
- 假本体只模拟协议时序，不做物理仿真：没有避障、坡道、定位跳变，因此**不能**当验收依据；
  真机联调前请至少跑一遍现场参数（速度、航点、回充点）。

## 配置文件

优先级：**命令行 > 环境变量 > `client.toml` > 内置默认值**。

- 默认读取工作目录下的 `client.toml`；可用 `--config <path>` 或 `ROBODOG_CLIENT_CONFIG` 指定。
- 默认路径不存在时静默使用默认值；**显式指定**的路径不存在则启动失败。
- 密钥推荐走环境变量：`server.secret_env` / `api.password_env` 填写变量名，不要写明文。
- 平台「重启算法服务」的目标机与密码在 `[body]`（`ssh_host` / `ssh_user` /
  `ssh_password` / `restart_cmd`，默认 `.1` / `firefly` / 出厂密码 /
  `robot-launch restart dog_task`）；密码优先用 `ROBODOG_BODY_SSH_PASSWORD`，
  `--print-config` 只打掩码。
  ⚠️ 厂商 2026-12 起**不再提供 `.1`（RK3588 运控机）的登录账号密码**：这类现场把
  `[body] restart_enabled = false`（或 `ROBODOG_BODY_RESTART_ENABLED=0`）关掉这条路
  ——客户端照常启动，自动恢复阶梯也不会再去试 ssh（那条只能白等 45s 超时）。
  残留任务 / 卡住的导航能力改走**协议**：下发门禁（以及 `13897` 的第 1 次重试）按 5009
  上报的 `current_task.task_id` 清（`zhpro::route::clear_body_task`：`5002` →
  `5004`+`5002` → `5006`+`5002`，以「本体回 idle」为准），关掉这个行为用
  `ROBODOG_CLEAR_FOREIGN_TASK=0`。⚠️ 卡死的**软件急停**（`estop.software` 恒 true）
  没有协议解：清除急停本身就是 `1302 cmd=1`，它失效的原因正是 sdk 通道 / `dog_task`
  卡住（`../../deploy/robodog-body.md` §10），只剩人工现场处理。
- 未知字段会直接报错（防止 `secrect` 这类拼写错误被忽略），`--print-config` 可核对生效值与来源。

完整字段、默认值与 systemd 示例见
[`../docs/client-connection-guide.md`](../docs/client-connection-guide.md) §11。

## 命令行参数

| 参数 | 默认值 | 说明 |
|------|--------|------|
| `--server` | `ws://39.107.55.13:3008` | 业务服务地址 |
| `--device-id` | 自动读本体 SN 分区 | 仅用于本地调试 / 多实例覆盖；默认取 `/dev/mmcblk0p5` |
| `--secret` | 无 | 设备密钥（推荐 `ROBODOG_DEVICE_SECRET`） |
| `--heartbeat` | `10` | 心跳间隔（秒） |
| `--battery` | `86` | 初始电量 |
| `--signal` | `4` | 信号强度 |
| `--position` | `0.0, 0.0` | 初始地图坐标 |
| `--firmware` | `Hermes_M_v0.3.2` | 固件版本 |
| `--robot` | `192.168.234.234` | **智航 Pro 本体地址**；填 `sim`/`none`/`off` = 纯模拟模式（不生成任何本体报文），填 `mock` = 进程内假本体（离线联调，见上文） |
| `--map-root` | `/ota/alg_data/map` | 本体地图根目录 |
| `--road-network` | `off` | `5000` 的 `map_type`/`goal_type`：`off`=强制 `1`（2D 栅格，默认，与协议文档示例一致）、`auto`=按航段与本体地图能力判定、`on`=强制 `3`（路网）；也可用 `ROBODOG_ROAD_NETWORK` 或 `client.toml` 的 `[robot] road_network` |
| `--task-mode` | `navigation` | 航线下发形态：`navigation`=`5000 kind=2` 按段导航（默认，平台主用、协议有正式文档）、`patrol`=`5000 kind=4` 巡检（备选：与官方 App 一致，但厂商没有 kind=4 文档）；也可用 `ROBODOG_TASK_MODE` 或 `client.toml` 的 `[robot] task_mode`（见本文「航线执行流程」） |
| `--model` | 空 | 设备型号：本体 `1201.type` 为空时用它（注册/心跳上报，中台台账展示） |
| `--map-only` | false | 只执行一次建图后退出 |
| `--map-name` | 时间戳 | `--map-only` 时的地图名 |
| `--map-kind` | `outdoor` | 建图类型：`outdoor` / `indoor` |

### 建图回传中台（A 方案）

| 参数 | 默认值 | 说明 |
|------|--------|------|
| `--robot-file-base` | 由 `--robot` 推导 | 本体文件服务基地址，如 `http://192.168.234.234:12000` |
| `--robot-file-port` | `12000` | 推导基地址时使用的端口（文档 §4 文件服务端口；`--robot-file-base` 显式给出时忽略） |
| `--no-upload-map` | false | 关闭建图后自动回传，只在本体落盘 |
| `--park-id` | 控制台绑定园区 | 地图归属园区：不填则用注册回执里下发的绑定园区；两者都没有时地图先入库为「设备地图」（`parkId` 为空），设备绑定人之后在控制台创建园区时挑图绑定。手动指定时优先生效 |
| `--ingest-map-name` | 用 4001 返回的目录名 | 入库到中台的地图名 |
| `--map-sync-interval` | `600` | 地图定时增量同步间隔（秒）：只把「平台还没有」的地图补上去，不覆盖已有记录；`0` = 关闭 |
| `--no-map-sync` | false | 显式关闭定时增量同步（中台「同步地图」按钮仍然可用） |
| `--api-base` | 由 `--server` 推导 | OPS 业务服务 HTTP 地址，如 `http://39.107.55.13:3008` |
| `--api-username` | `admin` | 业务服务登录用户名 |
| `--api-password` | `admin123` | 业务服务登录密码 |

中台地图页擦除噪点后，会通过业务平台下发 `下发地图` 指令：客户端
`GET /api/map-versions/{id}/package` 拉最新包，优先取包内 `map_edit/` 下的栅格
（遥控器编辑后的地图），把它转成本体命名的 `map.pgm` / `map.yaml`（yaml 的
`image:` 改写成 `map.pgm`）。本体上存在 `map_edit/` 时写进
`map/history_map/<目录>/map_edit/`，根目录的原始建图 `map.pgm` / `map.yaml`
保持不动；没有 `map_edit/` 的老固件才退回根目录。包内若带 `map_edit/edit_info.json`
（中台橡皮擦写进去的擦除圆），客户端会把它与本体现有记录**合并**后写入
（`merge_edit_info`：只追加新圆、保留遥控器的 `fences` / `forbidden_areas` / 未知字段，
去重、超限或解析不了就不写）——遥控器保存地图是按「根 `map.pgm` + 这些擦除圆」重算的，
不合并的话它一保存就把平台的编辑冲掉。`forbidden_areas`（禁止区域）与擦除圆相反：
**整表以中台包为准**——平台是这张图禁止区域的管理方，旧 `upsert_forbidden` 动作按 id
对齐清理（不清掉的话遥控器保存时会把删掉的区域画回来）。**中台「恢复原图」下发的包例外**：编辑版栅格与根目录栅格逐字节相同、且没有擦除圆时，客户端**覆盖**本体 `edit_info.json` 成空记录（`package_uses_original_raster`），否则旧擦除会被遥控器画回来。写完读回逐字节校验后再发 4030
重新载图。`map.pcd` / `map.geojson` / `nav_paths` 不动；任务 / 建图进行中、
或本体上没有该地图目录时直接报错。现场固件的上传接口没有正式文档，客户端按
「`POST /upload`（multipart）→ `PUT /files/<rel>` → `POST /files/<rel>`」三种形状
探测，并且**只以读回内容一致为准**，失败会回滚已写文件。

执行完（成功或失败）客户端都会发 `command_result`（`requestId` / `command` /
`ok` / `message`）给业务平台。业务平台据此等待「下发地图」的真实结果最长 60s，
不再把「帧已送达」当成「地图下发成功」；急停、任务占用、写文件失败、4030
载图失败都会原样回报到平台。

除了建图完成后的自动回传（4001），还有两条「把本体上的图补到平台」的路径：

| 触发 | 模式 | 行为 |
|------|------|------|
| 中台/控制台点「同步地图」 | `mode=refresh` | 4012 拉全量列表，**逐张比对内容**：本体上的图和平台副本一致就跳过，变了才覆盖中台同一条 `dog_map`（`mapInfo.mapId` 原地替换，不新增副本） |
| 设备空闲时定时轮询（`--map-sync-interval`） | `mode=incremental` | 先查 `GET /api/map-versions/synced-sources?deviceId=...`，只下载并回传平台**还没有**的地图，**绝不覆盖已有记录** |

两条路径共用 `/api/map-versions/ingest`，判重按设备 + `sourceRef`（本体地图目录）。
「内容变没变」用的是包内文件的内容指纹，与 zip 打包时间戳无关，所以客户端重打包
不会造成假更新。中台地图状态为「已发布 / 部分标定 / 已归档」的版本不可变，
刷新会被中台拒绝并在同步报告中给出原因（需先在中台派生新版本再同步）。

定时轮询只在设备空闲（无任务、无建图、本体状态新鲜、非重连中）时跑，且同一时间
只跑一轮；没有新增也没有失败时不发事件，避免每十分钟刷一条。遥控器或官方 App
建的图不走 4001，靠这个轮询补进平台。

两种同步都不会改写园区当前基线，也不会因 `--ingest-map-name` 把多张地图改成同一个
名字。**同步地图不要求设备绑定园区。**

`--robot` 支持三种写法，等价：裸 IP、`ws://ip:10010`、`ws://ip:10010/control`。

园区归属优先级：`--park-id` > 服务端注册回执 / `park_binding` 推送（控制台设备管理里绑定）
> 两者都没有也照常回传：地图先只跟设备挂钩（`map_versions.park_id` 为空），
> 设备绑定人之后在业务控制台创建园区时把自己的设备地图挑一张绑成基线。
> 控制台绑定 / 解绑会实时推送给在线设备，不需要重启客户端。

## 实时视频（已不由客户端回传）

2026-11-18 起客户端**不再拉本体 RTSP**：设备管理、计划管理、实时视频三处画面统一走
背包板端的 `dogcam`（`business/web/src/components/FrontCameraVideo.vue`），由板端
`backpack-relay` 推流到业务平台，浏览器直连 mediamtx（WHEP）或走平台中继。

- 删掉的东西：`src/video.rs`（ffmpeg 拉流回传）、`video_start` / `video_stop` 处理、
  `[video]` 配置段、设备档案里的 `video_url` / `video_type`。
- 客户端现在只需要 `[ai] enabled = true`（板端 Agent 代调），视频与本进程无关 —— 现场
  看视频排障请看 `business/README.md` 的视频章节 / `docs/backpack-video-integration.md`。

## 支持的任务类型

`task_dispatch` 的 `taskType` 决定分派路径（见 `dispatch.rs::TaskMode`）：

| taskType | 智航动作 | 说明 |
|----------|----------|------|
| `建图` / `地图构建` | 5000 `kind=1` | 建图任务，结束触发 4001 保存 |
| `巡检` / 其它 | 航线执行引擎 | `patrol`：先 `4024` 把路线写成本体 `nav_paths/<前缀>-<任务号>`，再下发 `5000 kind=4`；`navigation`：按段下发带 `params.goals` 的 `5000 kind=2` |
| `返航` / `返回充电` | 5014 | 返回已标定的回充点 |
| `回充` / `充电` | 5000 `kind=3` | 对桩充电 |
| `出桩` | 5000 `kind=5` | 从充电桩驶出 |

> 两种下发形态见本文「航线执行流程」：`patrol`（`kind=4`，航点 / 到点等待与拍照由本体
> 按 `nav_paths` 执行）与 `navigation`（`kind=2`，客户端分段下发 `goals`）。
> 到点作业（AI / 拍照 / 录像 / 播报 / 灯光 / 测温）两种形态都由客户端在 5009 帧上驱动，
> 不受 `tasks` 动作闭集（只有 `0=等待`、`1=拍照`）的限制。
>
> ⚠️ 导航模式：**一段连续航点只下发一条 `5000`**（`params.goals` 是有序数组）：
> 本体同一时刻**只允许一个导航任务**，逐点下发时上一个点还没结束，下一个点就会被回
> `13897 capability busy`。分段规则：只在需要停点作业（`dwell>0` / 拍照 / 其它动作）的
> 航点处断开，纯导航点全部合并（与已删除的旧实现同一套规则）。
>
> ⚠️ 导航模式的「返回起点」回的是**本体起步时站的那个点**：起步前从 `1401` 实测记一份位姿
> （`RobotState::standstill_pose`，要求「拍完之后本体没再动过」），跑完再发一段单目标
> 导航回那里——与巡检 `end_task=1` 由本体 `capture_origin_pose` 采的起点位姿同一口径，
> **不是路线 P1 的坐标**（狗可能停在 P1 之外的停车位 / 建图原点 / 断点继续的位置）。
> 拿不到可用位姿（固件不推 `1401`、或拍完之后本体又动过）才退回路线 P1，日志里写明
> 「返回起步点 …」还是「退回路线 P1」；**绝不会**退回地图原点。
>
> ⚠️ **只认定位就绪（`loc_status == 100`）时收到、且过了复位稳定窗的 `1401`**：
> 载图 / 重定位期间（`0/1/120/121/122`）的帧是 odom 系 / 上一张图的旧值，2026-12-08
> 17:53 现场就是拿这种帧（`0.00, 0.00`）当了起步位姿，任务结束直接往地图原点开。
> 另外定位刚从非就绪回到 `100` 时，本体把 `map->base_link` 复位晚一两帧才生效：
> 2026-12-21 `TK-1208-34` 现场 `localization` 第一帧 ACTIVE/100 的 `[base2map]` 还是
> `(-0.215, -0.007)`、下一帧才到真位姿 `(47.93, 121.80)`；客户端在两帧之间拿到
> `(-5.19, 2.61, -134°)` 当起步点，任务结束「返回起点」往建图起点开（人工取消）。
> 现在 `apply_pose` 不记非就绪帧，`set_loc_status` 从已知非就绪回到 `100` 时开
> `POSE_READY_SETTLE`(1 s) 稳定窗、窗内 `1401` 一律丢弃（重复的 100 心跳不重置窗口），
> 5009 一离开就绪仍作废缓存位姿；`standstill_pose` 另外拒绝地图原点；
> `departure_pose` 拿不到可信位姿时最多等 2.5 s（含 1 s 稳定窗）再退回 P1。

## 业务侧下发载荷

`task_dispatch.payload` 的关键字段：

```json
{
  "taskId": 12,
  "taskCode": "TK-1110-01",
  "taskName": "A区上午例行巡检",
  "taskType": "巡检",
  "executeMode": "返航充电",
  "route": { "routeId": 3, "routeCode": "RT-003", "routeName": "A区产线" },
  "routeData": {
    "schemaVersion": 3,
    "coordFrame": "map",
    "loop": "闭环",
    "points": [
      { "name": "起点", "x": 0.0, "y": 0.0, "dwell": 0, "heading": 0,
        "onFail": "跳过继续", "actions": [] },
      { "name": "配电柜", "x": 5.0, "y": 2.0, "dwell": 15, "heading": 90,
        "onFail": "重试 2 次",
        "actions": [{ "type": "可见光拍照", "param": "1080P", "retry": 1 }] }
    ],
    "legs": [{ "mode": "沿道路", "speed": 1.5, "avoid": "标准" }],
    "returnLeg": null
  },
  "map": {
    "mapId": "ROS-MAP-3@v1.0",
    "mapDir": "2026_11_10_16_15_06",
    "mapPath": "2026_11_10_16_15_06",
    "mapType": 1,
    "parkId": 1,
    "mapName": "ROS-MAP-3",
    "version": "v1.0"
  },
  "speedLimit": 1.5,
  "avoidLevel": 40,
  "endTask": "return_to_charge"
}
```

- `map` 由服务端组装：优先用路线冻结的 `routes.map_version_id`，回退到园区当前基线
  `parks.map_version_id`。都没有则不下发，客户端会拒绝执行并上报异常。
- `routeData.points[].x/y` 是**地图坐标系下的米**（`coordFrame: "map"`，`schemaVersion: 3`），
  与 `5000 goals[].position` 同一坐标系（`map_path` 那张图的 `frame_id`）；
  `heading` 是度（客户端转弧度四元数）。服务端会拒发像素坐标 / 示意坐标 / 越界航点，
  客户端不需要也不会做任何比例换算。
- `mapDir` / `mapPath` 是**本体侧目录名**（4013 `path` 的最后一段，由建图会话决定），
  不是业务 `mapId`。服务端优先用 `map_versions.source_ref` 的真实目录名，缺失才退回
  `mapId` 的合成名（`@` → `_`）。**客户端不会直接信任它**：先拿 4012/4013 列表核对
  `mapDir` → `mapPath` → 合成名，命中就用本体上报的绝对 `path`（L2/M1 根目录不同，
  不能靠平台拼）；全都不命中就**拒绝下发**并在任务事件里列出本体现有目录，
  不再让 5000 指向空目录（那只会得到 `13898 map not found or invalid (missing map.yaml)`）。
  「重新定位」（4030）与返充（5014 的 `map_id` 也是目录名）走同一套解析。
- `endTask`：`return_to_charge` / `return_to_start` / `none`。
  缺省时客户端退化为按 `executeMode` 文案推断。
- `endTaskMode`：任务里**显式配置**的结束动作（含显式 `none`），优先级高于 `endTask`。
  没有这个字段才走兜底。为什么要分两个字段：老服务端对**所有**任务都发 `endTask: "none"`，
  客户端只能把 `none` 当「没指定」再按闭环回落返回起点；把显式语义挂在 `endTask` 上会让
  新旧版本混合部署时所有闭环路线静默停止返航。
- 最终下发到巡检 `5000 kind=4` 的 `params.end_task` 数字枚举：
  `endTaskMode`（或 `endTask`）显式给了就用它；否则 `loop_mode == "闭环"` → `1`（返回起点），
  其余 → `0`（原地待命）。详见 `src/zhpro/route.rs::patrol_end_task`。
  ⚠️ `0`（原地待命）意味着**最后一个航点就是停车位姿**：终点贴障碍（净空 <0.5 m）时
  本体规划器会把目标判成被占据（`13377` / `13446`），5009 停在「前往 P{n}」永远不终态。
  客户端对此有兜底：只剩最后一个点没到且 150 s 内 `4021` 报了 ≥3 次规划类故障，就
  提前以一句可执行的原因结束任务（`src/zhpro/route.rs::final_point_stall_reason`），
  不再干等 `180 s/点` 的总超时。判据与平台侧校验见 `business/docs/waypoint-clearance.md`。
- `avoidLevel`：10 关闭 / 20 仅急停 / 30 感知 / 40 全避障。**任务级**固定 `40`，
  进入 STANDBY 后本体自动恢复 40。路线编辑器里的航段级「避障等级」从来没被读取过，
  2026-11-26 已移除（连同从来不下发的「过渡方式」）。
- `routeData.legs[]` / `map_type`：**默认一律下发 `1`（2D 栅格）**，与协议文档的
  导航任务示例完全一致；`goal_type` 与 `map_type` 相同（协议只允许 `1` 和 `3`，`2` 是 3D
  预留、下发了会被拒，两者不一致导航不会启动）。客户端按 `--road-network` 策略自己定：
  - `off`（默认）：恒 `1`；
  - `auto`：服务端判这张图有路网（`mapType=3`）且本体地图 `4013 map_route_exist=true`
    （目录下有 `map.geojson`）时用 `3`；
  - `on`：恒 `3`（验证本体路网能力用，本体没路网会被固件拒）。

  每次派发都会打一行判定原因：

  ```text
  INFO 5000 地图类型 map_type/goal_type = 1（road_network 策略=off，这张图有路网=true，本体 map.geojson=true）
  ```
- `routeData.fencePath` / `payload.fencePath`：非空时作为 5000 `params.fence_path`
  下发；空串/空白不下发，避免固件把它当非法路径（现场会回“导航指令非法”）。

### 本体健康门禁

任务下发、`command`、`teleop` 入口统一检查（对应官方 App 的 ready 门禁）：

| 状态 | 判据 | 拒绝时提示 |
| --- | --- | --- |
| 本体 1315 超时 | `body_online=false` | 本体离线或算法节点未启动 |
| SDK 节点未就绪 | `1207 sdk_node=false` | 等待初始化 / 重启本体算法节点 |
| 软件急停 | `1315 estop.software=true` | 先点「解除急停」（1302 cmd=1） |
| 控制权被抢占 | `1315 ctrl_source=3` | 断开外部遥控器后重试 |
| 卧倒姿态 | `1315 motion_status=lie_down` | 先点「站立」再执行任务/导航模式 |

急停/解除急停/避障开关属于恢复类动作，不受接管态和上述门禁限制。
1205 失败、`ctrl_source` 变成 0/3 时客户端会清掉本地 `control_owned` 标记，**并且同步清掉
`TeleopState` 的接管态与摇杆缓存**（`teleop::reset_after_control_lost`，顺带补一帧零摇杆），
下一次接管/摇杆/定位/任务会重新发 1204，不会再“误以为还持有控制权”。

> 为什么必须清两处：`engaged` 只是本地缓存，1204 是否真的持权以 `ZhProClient::control_owned` 为准。
> 遥控器抢权后只清后者时，下一次推摇杆会因为 `engaged == true` 跳过 1204，1304 在没有 owner
> 的情况下被网关静默丢弃——现场表现就是「平台显示已接管、摇杆按下不动，且没有任何报错」。

**本端不是 owner 时要告诉平台**：`1205` / `1523` 是广播，`client_id` 是当前 owner。
客户端不再只打日志：`ZhProClient::external_control_owner()` 把「别的 client_id 在持有」
抛出来，随心跳 `controlOwner` 上报（0 = 本端 / 无人 / 还没收到通知），平台据此弹
「控制权被其他客户端接管」。这补的是 `ctrl_source` 补不上的那个口子：官方 App 走
control 通道抢权时固件可能仍报 `ctrl_source=1`，而物理遥控器硬件通道不走 1205，
两条判据平台都收（见 `business/README.md`「控制权不在平台」）。

摇杆被门禁拒绝时（`ctrl_source=3`、卧倒、急停等），客户端会按「原因变化或 30s」限频上报一条
`warn` 事件（`摇杆被拒绝: <原因>`），落在设备事件流里，不再只是 `debug` 日志。

## 上报载荷

`task_progress.payload`：

```json
{
  "taskCode": "TK-1110-01",
  "status": "执行中",
  "progress": 60,
  "pointIndex": 3,
  "totalPoints": 5,
  "message": "已完成 3/5 个航点",
  "stage": "navigation.path_running",
  "robotTaskId": "task-8f3a1c"
}
```

- `stage` 直接透传智航 5009 快照里的阶段串，服务端落到 `tasks.robot_stage`。
- `robotTaskId` 是 5001 返回的本体任务 ID，落 `tasks.robot_task_id`，用于对账机器人日志。
- 上报节奏：5009 推送是 500ms，客户端合流成 **5s 一次**；内容没变时按 **30s** 窗口重发，
  避免刷爆业务库（同时保证服务端 `tasks.updated_at` 不超过 120s 的看门狗阈值）。
- **每条真正发出去的进度都会打印整份载荷**（`info`，默认 `journalctl` 就能看到）：

```text
→ 上报 task_progress(定时): {"taskCode":"TK-1110-01","status":"执行中","progress":60,...}
→ 上报 task_progress(5009): {"taskCode":"TK-1110-01","status":"执行中","stage":"patrol.point_arrived",...}
→ 上报 task_progress(事件): {"taskCode":"TK-1110-01","status":"已完成","progress":100,...}
```

  括号里是来源：`定时`（5s 进度定时器）/ `5009`（本体快照驱动，返充出桩等无 runner 的任务也走这里）/
  `事件`（终态、定位未就绪、执行失败等一次性上报）。内容未变而跳过的那部分降到 `debug`。
  排查时把这一行和上面 `5009 任务(...)` 的快照行对着看，就能直接判断「本体给了什么 → 上报了什么」。

`task_control` 支持 `pause` / `resume` / `cancel`，客户端收到后：
- 航线任务 → `RouteRunner::control`，暂停时同步给本体 5004，恢复 5006，取消 5002；
- 建图任务 → `cancel` 会触发 5002 并等待 4001 保存结果。

## 5009 快照消费规则（协议 §2.6.10）

| 规则 | 实现 |
| --- | --- |
| 每帧整体替换，不跨帧拼接 | `StatusFrame::parse` 每帧重建结构体，不保存累加状态 |
| 同 `boot_id` 内按 `snapshot_seq` 丢弃重复 / 更旧帧 | 长期消费循环用 `TaskMonitor`（内部 `SeqGate`）；一次性等待（等航点终态、等定位收敛）各自带一个 `SeqGate` |
| `boot_id` 变化 = 算法进程重启 | 清空事件游标与终态去重键，并清 `RobotState.current_task`；正在等的航点直接判失败（本体任务已不存在，继续等只能等 600s 超时） |
| `lifecycle` 判运行 / 暂停 / 终态，`stage` 判业务阶段 | `classify_stage` 只看这两个字段 |
| `robot.task_state` 只表示任务占用 | 只出现在 `5009 任务(...)` 日志行，**不**用来判底盘运动 / 充电 / 定位；定位看 `robot.loc_state` |
| `pending_task` 也可取消 | `nav_task_id` 取自 5001 应答，`cancel` 直接 5002 该 id，不区分是否已驱动底盘 |
| 终态可能在 `current_task`，回收后留在 `recent_terminal_tasks` | `StatusFrame::task_for` 三处都查；业务上报考 `current_task` 缺失时按已绑定的 `nav_task_id` 回落最近终态 |
| 终态幂等（`task_id + lifecycle`） | `TaskMonitor::take_terminal`，同一条终态只上报一次（否则 500ms 心跳会重复推「已完成」） |
| `5017` / `5019` 不能被 `last_event` 替代 | `5019` 独立分支处理；`5017` 本版协议文档未给出报文（只被 §2.5.6.1 引用），暂未实现 |

> `1501` 是「网关 → 外部端」的上线通知，客户端不用发；ALG 收到后会**立即**补一帧完整
> `5009`，所以建链后读定位（`latest_loc_status` 的 2s 窗口）不必等周期心跳。

### 报文日志（双向，含 head）

- **收到的每一帧**：DEBUG，`client: ← 智航完整帧（含 head） packet={"head":{…},"data":{…}}`，
  覆盖 `1207 / 1301 / 4013 / 4045 / 5001 / 1205 / 1523 / 1303 / 4001` 等；
  高频推送（`1401/1403/1405/1407`、`1315`、`5009`）降到 TRACE，避免把响应刷没；
- **落盘成 JSON 文件**：`ROBODOG_FRAME_DUMP=/tmp/frames.jsonl` → 一行一帧
  `{"ts":<毫秒>,"dir":"send|recv","frame":{…原始 head+data…}}`，双向都记，可直接 `jq` 过滤；
- `5000` 任务载荷：DEBUG，`zhpro::route: 5000 载荷（第 x/y 点 …）: {…}`（只有 `data`，便于看目标点）；
- 任务类请求的**完整帧**：DEBUG，`client: → 智航完整帧（含 head） msg_type=5000 msg_id=5 packet={"head":{…},"data":{…}}`，
  与协议文档 §2.5.1.4 的示例逐字段对账就用这行（`4044/4030/5000/5002/5004/5006/5014` 都会打）；
- `5001/5015/5003/5005/5007` 任务类响应：DEBUG，`← 智航响应 response=5001 data={…}`；
- `5001 code!=0` 的错误文案现在是 `5001 响应失败: code=...`，不再误写成 `5000 失败`；
- `5009` 任务快照：DEBUG，`5009 任务(current/pending/terminal): id=… lifecycle=… stage=… error=… stop=…`，
  只在 lifecycle/stage/error 变化时打印，不跟 500ms 心跳刷屏；
- 所有 `request` / `send`：TRACE，打印完整出站 JSON（含 `5000/4030/4012/1302/1204`）；
- `1304` 摇杆是 50Hz，只有 TRACE 才打印，默认不会刷日志；
- 现场默认 `RUST_LOG=robodog_device_client=debug`：

```bash
# 看 5000/5001，和本文档字段逐项对账
journalctl -u robodog-device-client -f | grep -E "5000 载荷|5001 应答"

# 临时看所有出站报文（含 1302/1304/4030），注意 1304 会很多
RUST_LOG=robodog_device_client::zhpro::client=trace   /opt/robodog/client/robodog-device-client --config /etc/robodog/client.toml
```

## 目标字段使用说明

`goals[]` 按段下发（`MapManager` 前置校验通过后；一段 = 一条 `5000`）：

| 业务字段 | 智航字段 | 说明 |
|----------|----------|------|
| `x` / `y` | `goals[].pose.position` | 地图坐标系（米） |
| `heading` | `goals[].pose.orientation` | 度 → 四元数 |
| `radius` | `goal_tolerance.x/y` | 到达判定半径，默认 0.25 |
| `dwell` | 客户端 sleep | 停留秒数 |
| `onFail` | **平台**的异常策略 | 客户端不读：平台收到「异常」后按断点重派（`跳过继续` / `重试 N 次` / `终止任务`），见 `business/README.md`「航点异常策略」 |
| `actions[].type` | 客户端作业 | `可见光拍照` → `PointAction::Photo` |

`params` 里三个不能想当然的取值（都踩过）：

| 字段 | 取值 | 坑 |
|------|------|-----|
| `speed_limit.vz` | `1.5`（文档示例值） | 它是**角速度上限**。以前写死 `0.0` 等于告诉本体「不允许转向」，需要拐弯的航点会被规划器判为「无有效绕障轨迹，搜索失败，等待中」 |
| `fence_path` | **不传**（没围栏时） | 以前发空串 `""`，固件可能拿它当路径去打开，失败就回「导航指令非法」。业务侧还没建模围栏，将来接入时再补 |
| `goal_type` | 与 `map_type` 相同 | `map_type=1` 是 2D 栅格、`3` 是路网；两者不一致时导航不会启动 |

排查这两个故障码时把 `RUST_LOG=robodog_device_client=debug` 打开，客户端会打出完整的
`5000` 载荷和 `5001` 应答（成功也打）；失败时错误消息还带上该航点的
`goal / heading / need_locate / vx / vz / map_path`，直接进平台任务事件。

## 智航 Pro 协议对接要点

```
1. control 连上 → 收 1201（client_id / session_id / bulkdata_bind_token）
2. 带 token 建 bulkdata → 首帧 1202 → 收 1203 才算可用
3. 1207 模块可用性：sdk_node 3s 内无 1525 心跳即判不可用
4. 1299 网关传输层错误、1300/1301 网关心跳（**间隔 1s**，见下）
5. 4000~5999 自由数据区间需先 1204 取得 RoamerX 控制权
```

### 请求/响应如何关联（msg_id）

协议 §2.1 的约定是「用 `msg_id` 关联同一请求的响应，客户端应先校验 `head.type` **和**
`msg_id`，再解析 `data`」，实现分三层：

| 类别 | 归类方式 | 覆盖的报文 |
| --- | --- | --- |
| 请求-响应 | `pending: msg_id → (预期响应类型, 一次性通道)`；要求 `head.type == 请求 type + 1` 才交付 | `4012→4013`、`4030→4031`、`4044→4045`、`5000→5001`、`5002→5003`、`5004→5005`、`5006→5007`、`5014→5015` |
| 控制类应答（不带 `msg_id`） | `pending_types: 响应类型 → 一次性通道`，只接受登记过的类型 | `1303`（1302 的应答）、`1311`（1310 的应答） |
| 通知 / 状态 / 推送 | 不走 pending，直接广播给订阅者，各模块**按 `head.type` 分发** | `5009`、`1315`、`1205`/`1523`、`1207`、`4001`、`4035`、`1401`、`1403`、`1405`、`1407` |

其中 `1405` / `1407`（局部 / 全局规划路径）与执行期的 `1401`（位姿）会被转发给业务平台
（`path` / `body_pose` 两条 WS 消息，1Hz 节流 + 去重），任务监控地图据此画「本体自己打算
怎么走」那条线——**仅上报，不参与任何任务判断**，拿不到就是少画一条线。详见
[`docs/body-planned-path.md`](../docs/body-planned-path.md)。

`msg_id` 是客户端自己的计数器（`msg_seq: AtomicU32` 从 1 递增，进程内全局、跨重连继续，
`wrapping_add` 回绕），与 `time` / `src=1` 一起写进 `head`；本体只需原样回显。

两处细节都是踩过坑才加上的：

- **心跳不再借用请求号段**：`1300` 按文档示例不带 `msg_id`（发成 notify）。以前借了请求的
  `msg_id` 并从 1Hz 本地递增，和 `5000/4030` 撞号后，回显了同号的 `1301` 会被当成
  `5001` 交给调用方，`5000` 于是报「导航任务未返回 `task_id`」——现场很难复现、也难定位。
- **交付前校验 `head.type`**：`msg_id` 命中但响应类型不符时**不消费**待应答请求，只打一条
  DEBUG（`响应的 msg_id 命中但 head.type 不符，按推送处理`）并继续等真正的应答。

### 网关心跳与「control 通道已关闭」

网关对 `1300` 的超时窗口**不同固件/不同状态下不一样**：2026-11-12 白天实测约 `10s`，
而同一台本体**重启后**约 `3s` 就踢（`18:57:00` 建链、`18:57:02.88` 被断开，原因串
`heartbeat timeout`）。所以 `GATEWAY_HEARTBEAT` 取 **1s**：一条空 JSON 的开销可忽略，
但能吃得下任何一版固件的超时窗口。

客户端**会自己重连本体**。链路一断（本体重启 / 网线抖动 / 网关踢会话），后续所有
`4000~5999` 请求都只会回「control 通道已关闭」，而在平台看来设备仍然「在线」——这是
最坑的一种状态。`ZhProClient::body_link()` 把断开事件抛给主循环后，客户端会：

1. 停掉旧推送任务、把正在跑的任务标为异常、废弃建图会话；
2. 补一帧停车清接管态，并上行 `teleop_state{holder:false}`（业务 WebSocket 没断，
   服务端等不到断连回调，不清就会留下「幽灵接管」）；
3. 带退避（1s→10s）重连 `control`/`bulkdata`，成功后重新挂推送任务。

**业务 WebSocket 全程不断**，设备不会因为一次抖动就从平台上掉线重登记，恢复窗口从
「systemd 重启 + 重新握手」的 5~15s 缩到 1~3s。只有 `BODY_RECONNECT_WINDOW`（120s）内
仍连不上（例如本体根本没起来）才退出进程，交给 systemd `Restart=always` 兜底。

实现文件：

| 文件 | 职责 |
|------|------|
| `zhpro/protocol.rs` | 全部消息类型常量、枚举、`Envelope` 信封 |
| `zhpro/client.rs` | 双通道建链、单写循环、请求-响应关联、网关心跳 |
| `zhpro/status.rs` | 5009 V2 快照解析、`TaskMonitor` 去重与终态判定 |
| `zhpro/mapping.rs` | 建图会话（5000/4035/4001）与地图管理（4012~4045） |
| `zhpro/route.rs` | 航线执行引擎 `RouteRunner`、`FlightPlan`、`Waypoint` |
| `dispatch.rs` | 业务载荷 `routeData` → `FlightPlan` |

## 建图流程

```
--map-only 或 taskType=建图
  → 5000 kind=1, params.map_type=0(室外)/2(室内)
  → 4035 实时位姿与剩余里程（日志）
  → 结束原因：Ctrl+C / task_control cancel
  → 5002 取消建图
  → 等 4001 保存结果（含 map_path）
  → 上报 task_progress 90，stage=mapping.saved
  → 地图回传中台（见下节）
  → 上报 task_progress 终态（已完成/异常）
```

### 建图回传中台（A 方案）

智航 Pro 协议 40xx 全是操作类消息（列表/改名/删除/设回充点/载图定位），
**没有下载地图文件的接口**，所以地图包不能通过 WS 取回。A 方案的做法是：
本体额外开放一个 HTTP 文件服务，客户端在建图完成后自行拉包并上传。

```
4001 成功 ──► 取得地图目录名（见下方「注意」）
           ──► GET {base}/.../history_map/{dir}.zip   ← 依次探测 6 种 URL，校验 PK 魔数
           ──► POST {api_base}/api/map-versions/ingest  （multipart: file + mapInfo）
           ──► 业务服务转推中台 dog_map，同时写 map_versions
```

文档 §4「文件服务」明确：**HTTP 端口 12000**，L2 文件根 `/userdata/alg_data`、
M1 文件根 `/ota/alg_data`；文档 §2.2.4.1「4013 地图列表」明确单张地图路径为
`<map_dir_prefix>/history_map/<目录名>`，其中 `map_dir_prefix = /ota/alg_data/map`。
据此探测的 6 种 URL 依次为（命中即停，全部要求返回 `PK` 开头的 zip）：

```
{base}/ota/alg_data/map/history_map/{dir}.zip       ← 文档 M1 绝对路径
{base}/userdata/alg_data/map/history_map/{dir}.zip  ← 文档 L2 绝对路径
{base}/history_map/{dir}.zip                        ← base 已含 map 根目录
{base}/{dir}.zip
{base}/history_map/{dir}?format=zip
{base}/{dir}?format=zip
```

`{base}` 由 `--robot-file-base` 显式给出，否则从 `--robot` 推导成
`http://<host>:12000`。探测失败时错误信息会带上最后一次尝试的 URL 与失败原因
（HTTP 状态码 / 非 zip 内容），便于对着本体路由排查。

**现场固件（`robot_http_server` / `http-fileserver 3.0.0`）没有任何 zip 端点**，
只提供 `GET /api/list?path=<相对 alg_data 的路径>` 列目录和 `GET /files/<path>`
单文件下载。这种情况下 6 种 zip 探测全部 404，客户端会退到「本机打包」：

1. `GET {base}/api/list?path=/map/history_map/<目录名>` 递归列目录（深度 ≤3）；
2. `GET {base}/files/<entries[].path>` 逐文件下载；
3. 在本机打成 zip 后再走 `POST /api/map-versions/ingest`。

打包会跳过 `map.static/`（建图逐帧点云，实测单张地图 1700+ 个 pcd）、单文件
>64MB（`model_map.bin` 222MB、`map.bin` 121MB）、总量 >200MB，最多 64 个文件。
实测一张地图：16 个文件、原始 32.7MB → zip 11.7MB（含 `map.yaml`、`map.pgm`、
`map.geojson`、`map.txt`、`map.pcd`、`map_edit/`、`nav_paths/`）。

> **注意：地图路径来源尚未与文档对齐**
> 文档 §2.2.1.1 的 4001 **只返回 `data.code` 和 `data.msg`，不含地图路径**。
> 当前 `MappingSaved` 里的 `map_path` / `map_name` 提取属于兼容性兜底：若本体固件
> 额外回了路径就能用，按标准 v1.0.3 则取不到，拉包会失败并把任务记「异常」。
> 权威来源是 **4013 的 `map_path_list[].path`**（绝对路径）。真机联调前需在
> 4001 之后主动发一次 4012，按目录名/最新时间从列表里取到新地图路径再拉包。
> `zhpro/mapping.rs::RobotMap` 已经解析好 `path`，可直接复用。

回传结果直接决定任务终态：

| 结果 | 任务状态 | progress | 说明 |
|------|----------|----------|------|
| 上传成功 | 已完成 | 100 | 消息里带中台 `mapId` |
| 跳过（`--no-upload-map`） | 已完成 | 100 | 消息注明跳过原因 |
| 拉包或上传失败 | **异常** | 90 | 地图已在本体落盘，但未入库中台 |

之所以失败记「异常」而不是「已完成」：地块已建但没入库，后续无法绑定路线，
按成功上报会掩盖问题。包在业务服务 `data/map_ingest/` 留档，可凭日志路径重放。

建好的地图落盘在本体 `--map-root` 下。若走 A 方案自动回传，中台 `dog_map` 与业务库
`map_versions` 都会写入，无需再手工导入；否则业务侧需要用
`POST /api/map-versions/import-backend`（仅限中台已发布的地图）才能在园区里绑定路线——
控制台的园区表单已不再提供「backend 地图库」这个入口。

## 航线执行流程

下发形态由**配置**决定（`[robot] task_mode` / `--task-mode` / `ROBODOG_TASK_MODE`）：

| `task_mode` | 下发 | 适用 |
|-------------|------|------|
| `navigation`（默认） | `5000 kind=2` 导航（按段带 `params.goals`） | **平台主用形态**：协议有正式文档（§2.5.1.4 / §2.6.6），到点作业全在客户端可见可控 |
| `patrol` | `5000 kind=4` 巡检 | **备选**：与官方 App 一致，但厂商**没有 kind=4 文档**（字段是从官方 App 报文反推的），导航形态出问题时现场一行配置切回来 |

两种实现**同时保留**，只切配置、不用换二进制。2026-12-02 起默认 `navigation`
（现场那台 `.246` 的 `client.toml` 也是 `task_mode = "navigation"`）。

### `patrol`（`5000 kind=4`，备选）

字段与调用顺序全部按 2026-11-14 抓到的官方报文实现（见
[`../docs/official-app-parity.md`](../docs/official-app-parity.md) §三.1）。

> ⚠️ 厂商**没有**巡检（`kind=4`）的正式文档，这一套是从官方 App 报文反推的，
> 所以 2026-12-02 起只作**备选**形态（默认改成 `navigation`）。

```text
1. 解析 routeData → FlightPlan
2. 1204 取控制权 + 1302 cmd=62 切导航模式（失败只 warn）
   —— **一条任务只切这一次，而且必须在「载图定位」之前**：切模式会重置已收敛的定位，
   4030 之后再切等于把位姿作废（见下节第 7 条）
3. 4044 设置任务级避障等级（导航每次回 STANDBY 会恢复成 40）
4. 把航线写成本体路径（4024 add_nav_path）：
     data.add_nav_path = [map_id(本体目录名), "<前缀>-<task_code>", points, []]
     points = [[点名, {position, orientation, properties:{type, tasks}}], …]
       type  = 1（有停留/拍照/其它动作）否则 0（途径点）
       tasks = [0 等待 ×N] + [1 拍照]；途径点给空数组（本体忽略途径点的 tasks）
       —— 「等待」本体固定 2 s，**秒数不可配**；平台配的 dwell 靠重复 0 表达：
          dwell=6 → [0,0,0]（实际停 6 s），粒度 2 s，单点上限 300 s
          （为什么不用 5004/5006 暂停来计时，见 ../docs/official-app-parity.md 第五章）
     4024 失败（路径已存在等）→ 4028 modify_nav_path 覆盖
5. 等 5009 robot.task_state=idle，下发一条 5000 kind=4：
     {"kind":4,"name":<任务名>,"schedule":0,
      "execute_at":"YYYY-MM-DD HH:MM:SS",      ← 本地时间字符串，不是毫秒
      "priority":0,"record":true,              ← 巡检要落 5010/5011 记录
      "params":{"map_id":<本体目录名>,
                "map_type":0|1,                 ← 巡检枚举：0=2D 栅格、1=路网
                "end_task":0|1|2,               ← 0 原地 / 1 返回起点 / 2 返回充电
                "min_recharge_battery":25.0,
                "speed_limit":{"vx":…,"vy":0.0,"vz":1.5},
                "path_id":"<前缀>-<task_code>"}}
6. 跟 5009 到终态，进度用 detail.last_arrived_point.index（0-based，到点即 +1）：
     patrol.preparing → capturing_origin → navigating → point_arrived
     → photographing → point_completed → completed → returning
7. 到点停留/拍照、返程全部由本体 ALG 执行，客户端不再逐点作业
   （拍照失败码 14005 会落在巡检记录里，不影响导航与整体成功）
8. 终态后**确认本体真的把导航能力放掉了**（2026-11-21 补，在 5009 pump 里统一做，
   不是 runner）：终态帧里 `robot.task_state` 不是 `idle` 就后台补一条 `5002`
   （已结束的任务通常回 `13896 task not found`，视为已收尾）再等 `5009` 回 idle。
   以前只在失败路径 `abort_task`，成功路径什么都不发，残留的 `task_state=running` 会让：
   ① 下一条 `5000` 直接回 `13897 capability busy`（任务起不来、尾巴灯不变任务色）；
   ② 狗体一直停在「任务 / SDK 控制」状态，物理遥控器接不回来。
   日志里对应 `任务 … 已终态，但本体 task_state=…（导航能力未释放）`。
   **必须 spawn 到后台**：`5002 + 等 idle` 最长 15s，卡在 5009 处理链路上会把 1315
   心跳一起堵住（平台会把设备判离线）。

> `pending_task`（已受理、等旧任务停稳 / 释放资源）现在也会被跟随并上报：
> 只查 `current_task` 时它完全不可见，平台一直显示「执行中」而底盘根本没被驱动。
> 排队超过 `PENDING_TIMEOUT`（60s）直接判「任务未真正执行」，不必等到 180s/点 的截止时间。

**起步看门狗（2026-12 现场补，`START_STALL_GRACE` / `START_STALL_TIMEOUT`）**：
现场症状是「`5000` 已经被受理（`5001` 给了 task_id）、平台侧定位也收敛了、手柄能看到任务地图，
狗就是不动，尾巴灯停在**普通遥控色（蓝）**，平台只能看到「执行中 0%」」；此时人工在平台上点一次
「暂停」再点「继续」，本体立刻变绿起步。也就是说本体收下了任务却没把它接上 —— `5009` 里要么
**根本没有这条任务**，要么 `stage` 停在 `pending` / `patrol.preparing` /
`patrol.localizing` / `patrol.capturing_origin`。

所以 `create_patrol_task` 现在自带一个看门狗：受理 60s 还没驱动底盘就**自动补一对 `5004` → `5006`**
（等价人工点「暂停 → 继续」，日志 `巡检任务 … 已受理 60s 但本体一直没驱动底盘`），一条任务只补一次；
补完到 150s 仍不动就给出结论（带 `5009 lifecycle/stage` / `task_state` / `loc` 与处置建议），
不再对着一条永远不会开始的任务干等到总超时。回归：
`zhpro::route::tests::accepted_but_stalled_task_gets_an_automatic_pause_resume`
（假本体 `--robot mock` 的 `MockOptions::stall_patrol` 复刻这个症状）。

**总超时预算按航段几何算（2026-11-27 补，`patrol_timeout_secs`）**：`180 s/点` 只是
**下界**，实际预算 = `90 s 固定开销 + (里程 / 0.4 m/s + 各点 dwell / 录像时长) × 1.15`，
与 `180 × 本轮点数` 取大。以前死写 `180 s/点`，一条 181 m 的航段就吃掉两个点的全部预算
（现场狗差 1 秒跑完却被判「巡检任务超时」）；现在日志里会打一行
`巡检超时预算: …s（本轮 N 个航点，总里程 … m，估速 0.4 m/s）`，超时文案也带上预算。

**本体链路一断，正在跑的 runner 立刻失败（`BODY_LINK_LOST`）**：断链后重连会换一个
**新的 `ZhProClient`**，旧 runner 握着死链——收不到 5009、发不出 5002，以前只能等满预算
然后误报「超时」（2026-11-27 `TK-1127-22`：17:14:03 遥控器抢权断链 → 17:18:46 平台判超时 →
狗 17:22:23 还在跑）。现在 runner 同时盯 `body_link()`，断链当场失败；它失败的 `5002`
会把任务号登记进 `src/orphan.rs`，重连后 `body::finish_relink` → `flush_pending_cancels`
**按任务号**补发（UUID 不复用，补错只会拿到 13896）。

**同一 `taskCode` 被反复下发时旧一轮不许再动共享状态**：下发前先
`previous.mark_superseded()`，旧 runner 收尾**不上报终态、不动 AI / 灯光 / 播报 / 拍照**；
`active` 上下文只在 `clear_local_runner` 返回 `true`（槽位里还是自己）时才清。以前旧 runner
会报一条「任务已取消」把平台任务翻成「异常」，新一轮的「执行中」上报被「终态不可回退」
全部丢掉（现场 17:12~17:16 平台一条进度都没有）。

可调项：`--task-mode`（默认 `navigation`，`patrol` 是备选，见「航线执行流程」）、
`--patrol-path-prefix`（默认 `平台`，本体路径名 = `<前缀>-<task_code>`，只对 patrol 生效）、
`--min-recharge-battery`（默认 25）。

**低电守卫（2026-11-14 现场踩过）**：`min_recharge_battery` 在本体侧的语义是
「**巡检进行中**电量不高于阈值 → 中断巡检、回巡检起点」，**不是**「低于阈值不许开始」。
所以如果**起步时**就已经不高于阈值，本体会先中断、再因为起点位姿还没采（`capture_origin_pose`
是任务第 2 步）而报一个完全看不出原因的错：

```text
导航失败: patrol step failed: origin pose unavailable for return-to-start
```

客户端现在做了两件事（都不需要现场改本体）：

1. **下发前守卫**：`本体可用电量（双电池取较低那节） ≤ min_recharge_battery` 时**直接拒发**，并给出：
   `本体可用电量 23% 不高于巡检阈值 25%（min_recharge_battery）：本体低电保护会在起步阶段中断巡检…请先充电到 35% 以上，或调低 --min-recharge-battery`；
2. **终态错误翻译**：万一还是收到本体那句 `origin pose unavailable`，消息里会补上
   「最常见原因是低电保护（电量 X% ≤ 阈值 Y%），其次才是定位未收敛/地图未载好」；
   `capture_image(/capture_image): service not ready`（14005）也会翻成
   「到点拍照会失败，但不影响导航与整体成功」。

> 电量口径：平台/心跳上报的 `battery` 取**两节里较高的一节**（展示用）；低电判断用的是
> `battery_min`（较低那节）。两节差异 ≥5% 时会打 WARN——现场出现过「平台显示 52%、本体 ALG 读 23%」
> 的误判，就是因为平台取的是较高那节。

### `navigation`（`5000 kind=2`）

把路线按「到点要做作业的航点」切成若干段（`plan_segments`），每段下发一条带
`params.goals` 有序目标点的导航任务；连续纯导航点合并进同一条任务。

```text
1. 派单链路已 ensure_localized（「这张图 + 100」）→ 每段都 need_locate=false
   （再载一次图白花 10~30s，还会把位姿重置掉）
2. 段内 goals = 这一段的航点位姿（position + orientation），map_type = goal_type = 1|3
3. 5009 跟到本段终态（success）；路线各段的终态**不是**业务终态：
   上报「执行中 · 航段完成」，阶段仍报 navigation.goal_arrived，AI 窗口 / 录像 / 播报 /
   灯光都继续（狗正停在段尾）；业务终态由 runner 收尾上报
4. 段尾按 max(dwell, recordSeconds) 停住（`hold_at_point`），下一段一开
   （navigation.navigating）才走「离开航点」收口
5. 本体任务号 / 段起点 / 终态是否直接收口业务任务（`nav_final_segment`）由 runner 实时写给
   5009 pump（`ActiveTask.nav_offset` / `nav_final_segment`），段内下标换算回原始路线下标
6. 结束动作：返充 5014；返起点再发一段单目标导航（`nav_return_trip`，不重跑起点作业）；
   原地待命不发
```

**段预算把「进入本段的那条腿」算进去（2026-12-03 补，`patrol_timeout_secs_from`）**：
段是**按目标点**切的，`points` 里只有本段的目标，从上一个航点走到本段第一个目标的
那段路原先不在预算里 —— 于是「一段一个目标」永远只有 `180 s/点` 的下界，跟这一腿
有多长无关。现场 `TK-1203-30`：P8→P9 直线 **114.4 m**（实际跑了 ~145 s，只差 35 s 就误判）、
P9→P10 直线 **80.8 m**，两段预算都是 180 s（按 0.4 m/s 估 80.8 m 要 202 s，正确预算 ≈351 s）。
现在 `run_navigation` 把 `plan.waypoints[absolute_start - 1]`（上一段的最后一个点 /
断点前那个点）当 `entry` 传下去，**只算里程、不算作业**（那个点的停留 / 拍照 / AI 已经在
上一段做完了）。回归：`zhpro::route::tests::navigation_budget_counts_the_leg_into_the_segment`。

**导航段也会补「暂停 → 继续」（2026-12-03 补，`MotionWatch`）**：巡检那套「受理了但没驱动
底盘」的看门狗以前只对 `lifecycle=pending` / `stage=navigation.localizing` 生效，而导航段
第一帧就是 `lifecycle=running` + `navigation.navigating` —— 现场 2026-12-03 `TK-1203-30`
第 10 点就是这样：本体给了 task_id、5009 一路说在跑，狗在 P9 上**一厘米没动**
（`.234` 的 `base2map` 三分钟不变、取消时 `progress` 才 3.2%），客户端只能等满 180 s 报
一句「导航任务超时」，而真因是本体停在 `remote` 模式、`ctrl_source=1`（APP / 平板占着
控制权），nav2 的 `cmd_vel` 全被丢掉。现在：

1. **每段 5000 前对齐控制权**（`ensure_segment_control`）：段与段之间本体会把控制权交回
   APP（`ctrl_source` 3 → 1），这时本地「持有 RoamerX」的缓存会让 `ensure_control` 直接
   返回、不发 `1204`；现在只要 `ctrl_source` 不是 3 就作废本地标记并重发 `1204`。
   **返程段（`navigate_back_to_start`）也算一段**：2026-12-14 `TK-1208-34` 返程段漏了这
   一步，P3 到点后控制权交回 APP，「返回起步点」5000 被受理但底盘 60 s 没动，才被看门狗
   用 `1204 + 1302 cmd=62 + 5004/5006` 踢起来。
   **补发 `1204` / `1302` 不等于本体真的接手**：这个固件不回 `1303`，效果只看 1315，而
   `ctrl_source=3` 是**导航任务被受理那一刻**才出现的。所以 `5000`（`5001` 之后）会再复核
   一次 1315（`SEGMENT_CONTROL_CONFIRM` = 3 s）：正常段 0.1~0.3 s 就变 3（同日 11:14:07 /
   11:14:42 两段都是）；返程段 11:15:19 那次 60 s 都是 1 —— 那时**把起步宽限从 60 s 收到
   15 s**（`CONTROL_UNALIGNED_GRACE`，结论时限 150 s → 90 s），不再对着它白等一整分钟。
   段首 `Sent` 才复核，`Ready` / 读不到 1315 一律不缩短（「不知道 ≠ 有问题」）。
2. **`MotionWatch` 判「到底有没有在走」**：`progress` 涨够 3 点 / 1315 里程涨够 0.5 m /
   到点下标 ≥ 1 三个信号任一成立才算真的起步（不看阶段串）。grace（`START_STALL_GRACE`，
   默认 60 s）内一点没动 → 对齐控制权 + 补一次 `5004` → `5006`；还不动到
   `START_STALL_TIMEOUT`（150 s）就当场给结论，文案带 `lifecycle/stage/progress` /
   `ctrl_source` / 模式并给出下一步，不再报成笼统的「导航任务超时」。
3. **看门狗自己补的暂停不许上报成「任务已暂停」**：那对 `5004 → 5006` 会让 5009 冒一帧
   `lifecycle=paused`，平台事件流里就成了「进度更新 100% · 任务已暂停」，现场以为是谁
   按了暂停（2026-12-14 `TK-1208-34` 11:16:20）。现在 `RouteRunner::mark_auto_nudge` 记下
   时刻（`ActiveTask::nudging_since`），pump 在 3 s 窗口内按
   「执行中 · 起步恢复中（本机自动）」报，阶段也不落到 `*.paused`；返程段照旧报
   「返回起步点」。超过窗口的暂停（人或平台按的）仍照实报。
4. **只在 `ctrl_source` 已知且 ≠ 3 时才判**：本体自己在跑任务时报 3，那种固件的
   `progress` 可能是「到点数」口径（一段一个目标时永远是 0），拿它判死会错杀健康任务。
   （`ctrl_source=3` 但 1315 说它一直没动时，另有 `stood_still` 那条来源，见
   `navigation_segment_nudges_a_body_driven_task_that_stands_still`。）

回归：`zhpro::route::tests::navigation_segment_nudges_when_the_body_never_moves` /
`navigation_segment_reports_no_drive_instead_of_a_bare_timeout` /
`navigation_segment_owned_by_the_body_is_never_nudged` /
`motion_watch_needs_real_movement_not_the_stage_string` /
`navigation_return_trip_aligns_control_before_the_5000` /
`unaligned_segment_control_shrinks_the_start_watchdog` /
`navigation_segment_rechecks_the_takeover_after_the_5000` /
`task::pump::tests::the_runner_nudge_is_not_reported_as_a_paused_task` /
`a_real_pause_is_still_reported_as_paused`
（假本体 `MockOptions::stall_navigation` / `ctrl_source` /
`navigation_mode_switch_ignored` 复刻这些症状；健康任务跑起来时假本体的 1315 里程也跟着涨，
否则看门狗会把它判成「没动」）。

⚠️ 导航模式的历史坑仍在：`.1` 的 `dog_task`（`robots_dog_msgs 0.9.0`）与 `.234`
（`0.9.8`）的 `NavigationState` 消息定义不一致时会 `bad_alloc`，表现是任务首点就失败、
`sdk_node`/`estop` 每 5~15 秒抖（巡检 `kind=4` 走本体自己的状态机，只记 ERROR 不崩）。
切 `navigation` 前先确认两台机器消息定义一致：

```bash
md5sum /opt/ros/humble/share/robots_dog_msgs/msg/NavigationState.msg   # .234 与 .1 各跑一次
bash deploy/robodog-body/check-nav-mode.sh                            # A~E 全 PASS
```

完整证据链见 [`../../deploy/robodog-issues-2026-11-14.md`](../../deploy/robodog-issues-2026-11-14.md) §3；
功能验证步骤见 [`../../deploy/robodog-body.md`](../../deploy/robodog-body.md) §11。

导航实现已经在树里（`route.rs` 的 `run_navigation` / `plan_segments` / `navigation_task_payload`），
而且**已经是默认形态**（2026-12-02 起）：不写 `task_mode` 就是 `navigation`。上面前置条件
（两台机器 `NavigationState.msg` 一致）没满足时，用一行配置切回备选的巡检形态：
`task_mode = "patrol"`（或 `--task-mode patrol` / `ROBODOG_TASK_MODE=patrol`）后重启客户端即可。
回滚同样只改这一行配置。

> 那条 `/navigation_state` 裁剪桥（`deploy/navstate-bridge/`）已经删掉了：厂商修好版本后它就没用了；
> 真要再拿它应急，从 git 历史里取（`58538330` 那次删除提交里）。

## 业务协议速查

统一信封：`{ msgType, ts, payload }`

### 设备 → 服务端

| msgType | 说明 |
|---------|------|
| `register` | 设备注册（带上型号 / 固件版本，供中台台账同步） |
| `heartbeat` | 心跳（10s） |
| `task_progress` | 任务进度（5s） |
| `event` | 设备事件 / 告警 |
| `pong` | 心跳响应 |

注册 / 心跳里上报的台账字段（服务端落 `devices` 后同步中台 `dog_device`）：

```json
// register
{ "deviceId": "0202222672400230", "secret": null,
  "model": "ZSL-2-Ultra", "firmware": "Hermes_M_v0.3.2" }

// heartbeat（model 仅在取到本体 1201 的 type 时才带；signal / signalSource 见下）
{ "battery": 86, "firmware": "Hermes_M_v0.3.2", "model": "ZSL-2-Ultra",
  "bodyOnline": true, "mode": "robot", "charging": false, "robotMode": "remote",
  "signal": 66, "signalSource": "wifi" }
```

- `model` 取本体 `1201` 的 `type`；本体没在 `device_json_path` 配型号时用 `robot.model` / `--model` 兜底，两者都空则不报该字段。
- `device_ip` 不需要客户端上报：业务服务取 WebSocket 对端 IP。
- 型号 / 固件 / 状态只在变化时触发中台重同步，心跳频率不影响中台接口压力。
- `bodyOnline` / `mode`：本体 `1315` 30s 内没上报 → `bodyOnline=false`（本体掉线或模拟模式），
  `mode` 为 `robot` / `sim`。业务平台据此不再展示假电量。**本体连不上时客户端直接退出**，
  由 systemd `Restart=always` 带退避重启，不会带着模拟数据冒充真机。
- `robotMode`：取本体 `1315` 的 `mode`（协议里的 MachineStatus，实测 `remote`），
  业务平台「工作模式」列直接展示；`1235/machine_status` 若存在也兼容。
- `signal` / `signalSource`：**联网信号强度 0-100 + 来源（`wifi` / `cellular`）**。
  来源是**背包板子自己**（`src/signal.rs`：每 30s 读同机 Agent 的 `GET /api/network`，
  板端已把「WiFi 优先、没连 WiFi 退 4G」统一好：WiFi 用 `nmcli` 的 SIGNAL，
  4G 用 `AT+CSQ` 按 −113~−51 dBm 线性折算）。业务平台「设备管理 / 信号」列按
  80 / 60 / 40 分 优 / 良 / 中 / 差，并标明 `WiFi` / `4G`。
  智航 `1315` 里没有 rssi/csq 指标，所以**不从本体取**；没连网（WiFi 和 4G 都没数据连接）、
  Agent 不可达时**不带这两个字段**（页面显示 `—`），不要用配置值或 0 冒充。
  老 Agent（没有 `/api/network`）只退回 `/api/wifi` 报 WiFi，不做 4G 兜底。
  与 `--no-ai` 共用开关（Agent 地址也是 `[ai] agent_url`）。
  > 升级注意：配置解析是 `deny_unknown_fields`，老机器的 `/etc/robodog/client.toml`
  > 里如果还留着历史配置 `[simulation] signal = 4`，新客户端会启动失败并提示
  > `unknown field 'signal'`。升级前先删掉这一行（或整段 `[simulation]`）。
- `charging`：取本体 `1315 kRobotStatus` 的 `charging_pile_connect` 或电池
  `power_supply_status1/2`（1=充电中、2=充满）；电量取 `battery.power1/power2`，
  温度取 `temp`（为 0 退回 `battery.temperature1`），里程取 `mile_data`。
  这些数值**只来自 1315**，没收到就报 `bodyOnline=false`，不做推断。

### 服务端 → 设备

| msgType | 说明 |
|---------|------|
| `register_ack` | 注册确认 |
| `heartbeat_ack` | 心跳确认 |
| `task_dispatch` | 任务下发 |
| `task_control` | 暂停 / 恢复 / 取消 |
| `command` | 远程指令 |
| `error` | 错误信息 |

### 远程指令

`command.payload.command` 取值：

| 指令 | 客户端动作 |
|------|-----------|
| `开始巡检` | 1204 取得 RoamerX 控制权 + 1302 `cmd=62` 切导航模式 |
| `远程接管` | 1204 取得控制权 + 1302 `cmd=60` 切通用模式（1304 摇杆才生效） |
| `释放接管` | 停车 + 1302 `cmd=62` 切回导航模式（本体停在通用模式下导航任务会被拒） |
| `暂停任务` | 5004 暂停当前本体任务（**必须用真实 task_id**） |
| `继续任务` | 5006 恢复当前本体任务（**必须用真实 task_id**） |
| `召回充电` | 5014 返回回充点 |
| `同步地图` | 4012 拉地图列表并回传中台 |
| `下发地图` | 从业务平台拉最新地图包 → 写本体文件服务 `map.pgm` / `map.yaml` → 4030 重新载图 |
| `重新定位` | 4030 载图 + 定位，等 `loc_state` 收敛到 100 |
| `本体重连` | 原地重建 control/bulkdata（**不退出进程**，平台连接保持），接管、任务、建图进行中会拒绝；120s 内仍连不上才退出交给 systemd |
| `重启算法服务` | **密码 ssh 到运控机 .1** 执行 `robot-launch restart dog_task`（不动 `motion_control`，腿不掉力，会一并清掉卡死的急停）。「强制接管也拿不回控制权」时的最后一步；本地有巡检在跑时必须带 `force=true`（平台二次确认后才会带）。目标 / 密码 / 固定命令见 `[body]` |

本体动作（`payload.params.action`）除站立/卧倒/急停/灯光外，新增 1302 的三种模式：
`generic_mode`(60 通用，1304 的 lx/ly 才生效) / `in_place_mode`(61) / `navigation_mode`(62)。

> **不要用 `task_id: "current"`**：现场固件不认这个别名，会回 `13896 task not found`，
> 以前「暂停 / 继续」按钮因此实际上什么都没做。一律用 `RouteRunner::current_nav_task()`
> 拿到的真实 id。

### 完全接管（摇杆走不动怎么办）

`handle_teleop` 的接管流程是三步，缺一步就会出现「能站立但摇杆不走」：

1. `1204` 取控制权（等 `1205.status_code = 0`）；
2. `1302 cmd=60` 切通用模式——1304 的 `lx/ly` 在原地模式下无作用；
3. 摇杆按 50Hz 重发（`spawn_republisher`），松手立即发零帧。

另外两处现场因素靠日志排查：

- `1315 ctrl_source = 3`：硬件遥控器仍持权（协议没有禁用它的消息，只能关遥控器电源）；
- `1315 motion_status = lie_down`：卧倒状态下不会迈步，先站立。

接管态失效与恢复（防「接管了却走不动」）：

| 触发 | 客户端动作 |
| --- | --- |
| `1205.status_code != 0` | 清 `control_owned`，报「获取 RoamerX 控制权超时」 |
| `ctrl_source` 变成 0/3（遥控器抢权） | 清 `control_owned` + 清 `TeleopState`（含摇杆缓存），补一帧零摇杆 |
| 摇杆首帧、或重新点「远程接管」 | 只要 `control_owned` 或 `engaged` 任一为 false，就**重发** `1204` + `1302 cmd=60` |
| 摇杆被门禁拒绝 | 补停车帧 + 限频上报 `warn` 事件 |

### 接管后「对方」能看到什么

| 对方 | 能否收到「控制权被拿走」的通知 |
| --- | --- |
| 另一个平台 / 官方 APP（gateway `control` 通道的客户端） | **能**。`1205` 在 owner 切换成功时**广播**给所有 `control` 通道客户端，`client_id` 是新的 owner；`1523 kRoamerXControlNotify` 也会推送当前 owner。客户端只认 `client_id == 本端` 的成功通知，否则丢弃本地 `control_owned`。 |
| 物理遥控器（2.4G 硬件通道，`ctrl_source = 3`） | **不能**。协议里没有任何发往遥控器的下行消息，也没有禁用它的命令；而且方向是遥控器单向优先——官方 APP 的做法也只是暂停摇杆并提示「当前狗的控制权被其他遥控器抢断」。 |

所以「遥控器先控、平台再点接管」这个顺序**拿不到遥控器的手柄**：

- 服务端 `ensure_ready` 在 `ctrl_source == 3` 时直接 400「请断开外部遥控后重试」，连接管都点不成；
- 即使 `ctrl_source` 尚未刷新到 3，`1204` 在网关侧可能“成功”（owner 变成我们），但本体仍按遥控器给的指令走，
  平台摇杆会被客户端门禁拦下（现已上报 `warn` 事件，不再静默）；
- 唯一可靠的交接方式是**物理层**：关遥控器电源 / 切回软件控制，等 `1315 ctrl_source` 不再为 3 后再接管。

### 强制接管（遥控器已断电，本体还在报 `ctrl_source = 3`）

遥控器关电源后，本体未必马上把 `ctrl_source` 刷回 1/2（有的固件会一直停在 3）。
这时运维可以在控制台点「强制接管」，链路如下：

| 环节 | 行为 |
| --- | --- |
| 控制台 | 按钮变成「强制接管」，二次确认「遥控器已关闭」后 `POST /teleop/take {"force": true}` |
| 服务端 | 落库 `devices.teleop_force = 1`，只跳过 `ctrl_source` 这一条门禁；本体还在走（`motion_status` = walk/crawl_walk）时先补 `1302 cmd=0` 急停，然后下发 `command: 远程接管`（带 `payload.force = true` 与 `requestId`） |
| 客户端 | 收到 `force` 后置 `RobotState.teleop_force`，`motion_block_reason_with` 只放行 `ctrl_source`，其余门禁（离线 / `sdk_node` / 急停 / 卧倒）照旧 |
| 1204 回报 | `command_result.data.bodyControl = { ok, status, message, owner }`（`1205` 原文）；服务端最多等 6s，把结果放进接管响应的 `bodyControl`（`ok=false` + `owner` = 本体没交出控制权），并落一条「远程接管未取得本体控制权」事件 |
| 心跳 | `heartbeat_ack.teleopForce` 每轮同步，客户端重启后不会再被自己拦下 |
| 释放 / 超时 / 掉线 | 标记清零，恢复遥控器抢占检测 |

> ⚠️ 自动急停只在「本体确实在走」时发：急停在固件上是**锁定**的（`estop.software=true`，
> 要 `1302 cmd=1` 才解除）。停着的时候自动发会把「本来能动的接管」变成「还得先点解除急停」。
> 因此接管响应里有 `stoppedFirst`，控制台据此提示先「解除急停」。

默认（不带 `force`）行为不变：`ctrl_source = 3` 一律拒绝，避免遥控器还在使用时两边抢控制。

`重新定位` 的附加参数在 `payload.params.params`：

```json
{ "command": "重新定位", "params": { "params": { "mapId": "ROS-MAP-3@v1.0",
  "pose": { "x": 1.5, "y": -2.0, "heading": 90 } } } }
```

`pose` 缺省（或 `null`）时下发零四元数，由 SLAM 读上一份位姿文件做完整重定位；
`heading` 单位是度。`mapId` 缺省时用机器人当前已载入地图（`state.active_map`）。

### 巡检起步前的定位守卫（自动，不需要人工点「重新定位」）

航线下发（`task_dispatch` 且 `routeData.points` 非空）后，客户端在发 `5000 kind=4`
之前会做一次定位预检（巡检的载图与起点位姿采集由本体 `load_localization_map` /
`capture_origin_pose` 负责，这里只保证「图对 + 定位能收敛」，避免下发后秒失败）：

0. 先 `1204` 取 RoamerX 控制权——`4030` / `4044` / `5000` 全在 4000~5999 非白名单区间，
   没控制权时网关**直接丢弃**，表现为「等 4031 超时」而本体那边什么都没做；
   （白名单只有 `4012` / `4022` / `5010`，见协议 §4000~5999）
1. 判据是「**这条路线绑的那张图** + `robot.loc_state.status == 100`」，两者缺一就重定位：
   - 已 `100` 但 `active_map` 不是这条路线绑的图（`MAP-ZJ-01@v2.1` / `MAP-ZJ-01_v2.1` /
     目录名三种写法都认，见 `map_matches()`）→ 也要载图；否则本体会在错的地图坐标系里
     跑完整条航线才报错；
   - 已经是「这张图 + 100」→ 直接起步，**不重载、也不切导航模式**（重载会把位姿重置回
     上一份位姿文件；`1302 cmd=62` 会把已收敛的定位上下文重置，见下面第 2 条）；
2. 只有确定要走 `4030` 时，才**先** `1302 cmd=62` 切导航模式、**再** `4030 op=1` 载图并等收敛
   （默认 60s）。`4031` 只等 3s，**等不到不判失败**，
   判据是 5009 `loc_state` 收敛到 100（现场固件的回执经常更慢）。
   ⛔ 切模式**不能**贴在守卫前面无条件发：那样「这张图 + 100」的短路永远命中不了，
   每轮重新下发都会白花 10~30s 全量重定位，设备页/任务监控一直挂着「重定位中」
   （2026-12 现场反馈，回归 `locate_guard_tests::ready_localization_on_the_same_map_needs_neither_mode_switch_nor_map_load`）；
   ⚠️ **被人工遥控过**（`RobotState::manual_drive_at`：本体**空闲时**动过就留痕、**不过期**）时，
   「这张图 + 100」仍然**要**先补一发 `1302 cmd=62`——遥控模式下本体照样报 `loc=100`，但 nav2 的
   `cmd_vel` 被运控丢掉（2026-12-03 `TK-1202-26`：受理了 `5000`、5009 一路 `navigating/loc=100`，
   底盘一厘米不动）；但**不再跟着 `4030` 重载地图**：载一次在 `robot_localization` 里常驻
   6.5~8.8 GB，2026-12-04 那张 5.9 GB 的图被「遥控留痕 → 强制重定位」载了三遍就把 `.234`
   打进 OOM（整栈重启、任务报「定位未就绪」）。切完模式用
   `mapping::loc_status_after_mode_switch` 看 3s 的 `5009`（`LOCATE_MODE_SETTLE`）：还是 `100`
   就 `clear_manual_drive` 销账、直接起步；真被重置了（有些固件切模式会把定位上下文清掉）/
   窗口内一帧都没等到 / 切模式本身失败 → **照旧**走全量载图重定位（不能退回「受理了任务却不动
   底盘」）。日志：`本体 Ns 前被人工遥控过…只切导航模式、不重载地图` /
   `切导航模式后定位仍然就绪…本次不载图`。回归
   `locate_guard_tests::a_body_driven_by_hand_only_switches_the_navigation_mode` /
   `a_mode_switch_that_resets_localization_still_reloads_the_map`；
3. `initial_pose` **缺省时下发零四元数**（`Pose::unspecified()`）：协议 §2.4.1 里这才表示
   「不指定初始位姿，SLAM 读上一份位姿文件做完整重定位」。**不能用 `Pose::default()`**——
   那是单位四元数（`w = 1`），协议当它是**合法位姿 = 原点 + 0°**，载完图机器人被种在地图
   原点，巡检 `capture_origin_pose` 采到的起点位姿也就成了原点，于是 `end_task=1`
   「返回起点」会跑回**地图原点**而不是出发时站的位置（2026-11 修复，回归用例：
   `zhpro::mapping::tests::load_map_without_pose_sends_zero_quaternion`）；
4. 不收敛会自动**再试一次**（间隔 5s，共 `LOCATE_ATTEMPTS = 2` 次）：现场 SLAM 有一定
   概率第一轮不收敛，重试能消掉绝大部分「必须人工重新定位」的情况；SLAM 明确失败
   （`203` / `210`）不重试，直接判异常；
5. 两次都不成 → **不发 5000**，任务置为「异常」，进度消息写明「定位未就绪：...（已自动重定位
   2 次）。请远程接管把设备移回地图覆盖范围，或下发「重新定位」并给出初始位姿后重试」；
6. 巡检任务里不再传 `need_locate`（那是 `kind=2` 的字段）：本体自己载图并按路径执行；
7. 真正发 `5000 kind=4` 前**只**补 `1204`（已持有时自动跳过）并 `5002` 取消上一轮残留的本体任务。
   ⛔ **不能在这里再补一发 `1302 cmd=62`**：切导航模式会把**已经收敛的定位上下文重置**，
   放在 4030 之后等于把刚定位好的位姿作废。2026-12 现场就是这样：
   「下发后 5 s 内定位准确一次 → 1~2 s 后位姿飘走 → 再过半分钟才重新收敛、狗才开始动」，
   那半分钟全是白花的全量重定位。**同样不能把它挪到守卫之前无条件发**（以前的写法）：
   「这张图 + 100」的短路永远命中不了，每轮重新下发都重定位一次，设备页一直显示「重定位中」
   —— 现在切模式只在**确定要走 4030** 时才发（见上面第 2 条），派单链路里只留 `1204`。
   现在 `13897` 的**第 1 次重试只补 `1204`、不切模式**
   （2026-12-01 `TK-1201-24` 现场：4030 刚收敛到 100、5000 回 13897，重试前补的 cmd=62
   又把定位重置成 0，11:46:12→11:46:31 白做一次全量重定位）；连续 2 次以上才切回导航。回归：
   `locate_guard_tests::ready_localization_on_the_same_map_needs_neither_mode_switch_nor_map_load` /
   `relocalizing_switches_navigation_mode_before_loading_the_map` /
   `zhpro::route::tests::navigation_mode_is_switched_before_locating_not_after` /
   `capability_busy_retry_does_not_reset_localization`
   （假本体记录 `1302:62 / 4030 / 4024 / 5000:4` 的顺序来断言）。

所以「设备没动过、只是重启 / 定位丢了 / 载的是别的图」都会在派单时自愈，`active_map`
也只在**定位真的成功之后**才更新（它同时被心跳的 `map_id` 和「召回充电」5014 的校验参数复用，
不能按计划里的 `mapId` 乐观写入）。

**定位时间线（现场排障，2026-12 起）**：`5009` 的 `robot.loc_state.status` 变化现在会打一条
`info`（同 `boot_id` 内只在变化时打，不跟 500ms 心跳刷屏）：

```text
定位状态 100(定位正常) → 121(重定位中)：fresh=true 本体阶段=patrol.localizing task_state=busy
```

带上「本体此刻跑哪一步」是关键——它直接区分两种完全不同的情况：

| 日志 | 结论 |
| --- | --- |
| `→ 121` 时 `本体阶段=-`（没有任务） | 是我们发的报文把已经收敛的定位重置了：看这条**之前**最后一条出站帧是 `1302 cmd=62` 还是 `4030`（`RUST_LOG=…::zhpro::client=debug` 能看全部出站）。现在只在**确定要重定位**时才发这两条，所以这种情况应该只剩「确实在重定位」 |
| `→ 121` 时 `本体阶段=patrol.localizing` / `capturing_origin` | 是**本体在任务起步**里自己重定位（我们拦不住，只能确认服务端没把它当故障、别触发「定位重试」重派） |

配合下面几条（都是默认 `info`）就能把一轮下发的时间线排出来，不必开全帧落盘：

```bash
journalctl -u robodog-device-client --since '2026-12-01 09:00' | \
  grep -E "已切导航模式|4030|定位已就绪|导航避障等级|巡检任务已受理|定位状态|航线计划|5000 载荷"
```

判据：一轮下发要么**一句「已切导航模式」都没有**（定位已是「这张图 + 100」，日志里是
`定位已就绪（…本次未触发重定位（已是「本任务地图 + 100」，连 1302 cmd=62 一起跳过）…）`），
要么只有**一句**、且在 `4030` **之前**（真要重定位）；`4030 已受理` →
`定位已就绪` 之后到 `5000 载荷` 之间不该再出现 `定位状态 → 121`。要逐帧对时间戳时再开
`ROBODOG_FRAME_DUMP=/tmp/frames.jsonl`（双向全帧，见「报文日志」一节）。

这样「机器狗不在地图上」就不会再以一条含义不明的 5000 失败收场。

### 下发耗时（现场说「点了开始执行、狗很久才动」先看这里）

客户端把「收到 `task_dispatch`」到「本体开始执行」拆成三行 `info`，默认就在，不用改日志级别：

```text
机器人地图就绪: ROS-MAP-3@v1.0 目录=2026_11_10_16_15_06 路网=true 回充点=true（4013 耗时 42ms，收到任务后 38ms）
定位已就绪（status=100，本次未触发重定位（已是「本任务地图 + 100」，连 1302 cmd=62 一起跳过），单次上限 60s），…；收到任务后 128ms
任务 ROS-MAP-3@v1.0-… 下发前置就绪：收到 task_dispatch 后 331ms（避障等级 12ms，写本体路径 96ms）
任务下发耗时：收到 task_dispatch → 本体受理 5000 共 578ms（含等本体空闲）
任务起步耗时：收到 task_dispatch → 本体开始执行共 1236ms（阶段=patrol.navigating）
```

```bash
journalctl -u robodog-device-client --since '2026-12-02 09:00' | grep -E "收到任务|地图就绪|定位已就绪|前置就绪|下发耗时|起步耗时|定位状态"
```

读法（三行分别对应「客户端准备 / 本体受理 / 本体真的动」）：

| 现象 | 卡在哪 | 处置 |
| --- | --- | --- |
| `定位已就绪` 那句写「本次载图重定位」 | 全量重定位（10~30s，走廊 90s+） | 正常自愈，不是 bug；`active_map` 只在内存里，**客户端重启后的第一条任务必然走这一遍** |
| `定位已就绪` 之后到 `前置就绪` 之间很久 | 等可信电量（坏帧 / 刚重连，最多 5s） | 看 1315 是不是在报 `power1=power2=0` |
| `本体受理 5000` 之后很久才 `起步耗时` | **本体**在 `patrol.preparing|localizing|capturing_origin` | 客户端已到极限：看 `5009 任务(...)` 的 stage；永远卡在起步看门狗 150s 会给出处置建议 |
| 两行「下发耗时」之间出现 `13897` 重试 | 上一轮本体任务没释放 | 见下面「本体能力忙」 |

三处「为等一帧 5009 空转」（定位守卫、5000 前的 idle、位姿快照）现在都用**缓存的 5009
快照**（`RobotState::status_fresh`，3s 窗口），过期才回去等帧；取消上一轮也不再硬睡 2s，
而是「等到本体 idle，最多 2s」。

### 客户端重启后的第一条任务不再白做一次全量重定位（载图留痕）

5009 里**没有**地图字段，所以「本体载的是不是这条路线绑的图」只存在客户端内存里
（`RobotState::active_map`）。以前客户端一重启（升级 / systemd 拉起）这份记忆就没了，
派单守卫只能判「不知道」→ 无条件走一次 `4030` 载图重定位：现场 10~30s（走廊 / 特征重复
的路段 90s+），而设备很可能一动都没动过。

现在每次「真的载进一张图」（`4030` 收敛 / 下发地图 / 手动载图）都会把
`(本体 boot_id, 地图)` 落一个小 JSON（`src/task/body_map_state.rs`），重启后**三个条件
同时成立**才恢复 `active_map`：

1. `boot_id` 与落盘时一致（算法节点没重启过，载的图还是它载的那张）；
2. `loc_state.status` 已收敛到 `100`；
3. 这张图还在本体 4013 列表里（列表还没刷新时不约束）。

命中时日志是 `载图留痕命中：沿用上次载入的地图 …（boot_id 未变、定位已 100）`，紧接着的
`定位已就绪` 里会写「本次未触发重定位」。⛔ 认错了（客户端停机期间有人用遥控器换了图）
的后果只是「没在派单前提前拦下来」：巡检 `5000 kind=4` 起步时本体自己还会
`load_localization_map` + `capture_origin_pose`，5009 上能看到 `patrol.localizing`。

落盘位置：`ROBODOG_STATE_FILE`（显式指定）> `/var/lib/robodog/state.json`（板子上以 root
跑，目录自动建）> 系统临时目录（开发机 / 模拟器）；一处都写不了就只记日志，行为退化成
「重启后重定位一次」。不想留痕 / 要换位置就加：

```bash
ROBODOG_STATE_FILE=/opt/robodog/state.json   # 或任何可写路径
```

### 定位看门狗：启动自检 + 空闲自愈（`body/locate_watch.rs`）

定位是巡检的前置条件，但「本体此刻载的是哪张图」只存在客户端内存里（5009 没有地图字段）。
所以「客户端刚起来 / 本体重启过 / 跑着跑着 SLAM 漂了」这些情况下，**第一个点「开始执行」
的人**要替所有人吃一次 10~30s（走廊 90s+）的全量重定位。看门狗把这件事挪到没人等的时刻：

| 时机 | 动作 |
| --- | --- |
| 客户端启动（8s 后，`STARTUP_DELAY`） | 定位正常但**确认不了载的哪张图**（本体重启过 / 没有留痕）→ 按目标图主动载一次（`4030`） |
| 运行期每 15s（`WATCH_INTERVAL`） | 定位**持续**不健康（10s；`120/121` 一直等它出结论）→ 按目标图重新载图定位；失败 `20s → 40s → 80s …`（封顶 600s）退避 |

⚠️ **只给「能自愈」的状态自愈**：`0 Idle` / `1 Standby`（图没载）和 `122`（图在、定位丢了）才重载；
**`210 Relocalization failed` / `203 定位异常` 一律不自动重载**——那意思是「图载进去了、但 SLAM
在这张图上认不出自己在哪」，同一张图再载一遍只会复现 `120 → 121 → 210`，每次白吃一份
6.5~8.8 GB（2026-12-04 18:04–18:16 就这么每 2~3 分钟重载一次，把 `.234` 推到 OOM 边上）。
这种只能人工：把狗摆回地图范围，或用遥控器摆好位姿后点「重新定位」（平台指令那条路走
`ensure_localized`，不受这条限制）。客户端只打**一次** warn。

⚠️ **同图连续失败后的重试要先重启定位节点**（`restart_locate_node(.., force = failures > 0)`）：
失败的那种载图（`120 → 121 → 210`）那一份 6.5~8.8 GB 会一直挂在 `robot_localization` 里，
不重启就一份叠一份。

「目标图」= `RobotState::locate_target`（**存本体目录名**，看门狗按它推
`<map_root>/history_map/<目录>`），来源三处，按先后：

1. **平台注册回执**（`register_ack` 的 `mapId` + `mapDir`）：服务端按
   `devices.active_map_id`（设备上次上报）→ 园区地图基线解析，客户端启动就能拿到目标
   ——所以「装完 / 留痕被清」的机器也能**启动即定位**（日志
   `平台下发定位目标图: …（mapId=…）`）；
2. **派单**时写计划地图（失败也写，留给看门狗后台重试）；
3. **载图成功**后写实际载入的目录名。

随留痕落盘（`ROBODOG_STATE_FILE`）。**没有目标图就不动手**——我们不知道要载哪张
（日志写「不知道要载哪张图」）。

⚠️ `4030` 有两道前置，少一条会被网关**静默丢弃**（现场表现：`4030` 收不到 `4031`、
`loc_state` 一直停在 `0`，看门狗一路超时退避）——所以看门狗与派单守卫一样，先
`1302 cmd=62` 切导航模式、再 `1204` 取 RoamerX 控制权、最后才 `4030`（回归用例
`watch_tests::successful_self_heal_confirms_the_active_map` 断言了这个顺序）。

本体自己报重定位失败时日志会点名（**只打一次**，不再自动重载）：
`定位看门狗：本体报重定位失败（status=210）——狗多半不在建图时的位姿 / 地图覆盖范围内。
不再自动重载地图（每次常驻 6.5~8.8 GB，而且重载也解决不了这个问题）；请把狗摆回地图范围，
或用遥控器摆好位姿后点「重新定位」`（本体日志里常是 `13138 Relocalization failed, please reset`）。

四条硬约束（改之前先读模块头注释）：

1. **任务 / 建图 / 派单期间一律旁观**：那几段时间本体会自己 `load_localization_map` +
   `capture_origin_pose`（5009 上看得见 `patrol.localizing`），旁边再发一条 `4030` 只会把
   它的定位上下文重置；
2. **`120/121`（本体自己在载图 / 重定位）不算异常**，一直等它出结论，不抢它的 `4030`；
3. **人在控制 / 人正在开就不动手**：`4030` 会重置位姿，而且发之前那一套 `1204`（抢
   RoamerX 控制权）+ `1302 cmd=62`（切导航模式）会让人**当场失去控制权**、狗当场停住
   ——所以 `ctrl_source = 3`（遥控器 / 第三方 App）一律不动；`ctrl_source = 1`
   （APP / 平板）在**待命时也是 1**（`deploy/robodog-body.md` §4.7 的在线待命就是它），
   光看控制源分不清「人正在开」和「App 只是挂着」，所以再看里程：本体动过之后
   `MOVED_GRACE`（120s）内一律不动手。**动手前还要再判一次**（等锁 / 重启定位节点
   最长 ~26s，这段时间里人可能刚把遥控器拿起来）：见 `locate_watch::takeover_guard`；
4. **和派单守卫共用一把锁**（`RobotState::locate_lock`）：两边同时发 `4030` 会互相推翻。

「本体动过」的记账在 `RobotState`：1315 `mile_data` 单帧涨 ≥ `MOVED_STEP_METERS`（5cm）
**或** `speed{x,y}` ≥ `MOVED_SPEED_MPS`（0.05 m/s）/ `yaw` ≥ `MOVED_TURN_RPS`（0.15 rad/s）
都刷新 `moved_at`（`moved_for()` 供看门狗判），**第一帧只当基准**——否则客户端刚起来时
里程从 0 跳到 42 m 会白等一整个宽限窗口。⚠️ 只看里程不够：现场 `.246` 那台的 `mile_data`
**恒为 0**，只有 `speed` 能判出「人在开」。

⚠️ **一个进程只允许一个看门狗**（`body::link`）：`BodyLink::drop` 与 `attach()` 都会先把
`pump` / `republisher` / `locate_watch` abort 掉。`JoinHandle` 被 drop **不会**取消任务，
而 `main` 在业务连接断开后是重新 `run_client`（旧的 `body` 直接丢）——漏了这一步就是
**每次平台重连多一个僵尸看门狗**：现场 2026-12-03 `.246` 一个进程里活着 4 个，各自到点就
发 `1204` + `1302 cmd=62` + `4030`，人正遥控时狗每隔十几秒被抢一次控制权。回归：
`body::link::body_reconnect_tests::dropping_the_link_aborts_its_background_tasks`。

于是派单时的定位守卫（`body/locate.rs::ensure_localized`）常见路径就是「**问一眼状态 →
一致 → 直接放行**」；只有「计划地图 ≠ 本体载的图」才重新载图（那不是浪费时间，是防跑错图）。

关掉：`ROBODOG_LOCATE_WATCH=0`（排查时不想让它插手）。日志：

```text
定位看门狗已启动：8s 后做启动自检，之后每 15s 巡检一次（10s 持续不健康才动手，120/121 不算异常；…）
定位看门狗：启动自检——定位正常但确认不了本体载的哪张图（本体重启过 / 没有留痕），按目标图主动载一次 map=…
定位看门狗：定位持续不健康（status=122），自动重新载图定位 map=… → /ota/alg_data/map/history_map/…
定位看门狗：动手前现场变了（本体刚在动（人工遥控还没收手），不重位姿），这次不载图、不抢控制权（map=…）
定位看门狗：重新载图定位成功（map=…，status=100）
定位看门狗：定位正常（status=100，本体载的是 …）
```

回归：`body::locate_watch::watch_tests::*`（每条护栏一条用例，纯判定函数，不用起假本体），
其中「人正在开」三条：`a_body_that_just_moved_is_never_relocalized` /
`startup_pass_does_not_interrupt_someone_driving` /
`a_human_who_picks_up_the_remote_before_the_4030_is_left_alone`（断言一个 `1204` /
`1302:62` / `4030` 都没发）+ `the_last_check_before_taking_control_catches_a_human`；
里程记账：`task::state::moved_tests::odometer_growth_marks_the_body_as_moving`。

### 下发是后台任务：重定位期间心跳 / 摇杆 / 取消不再被挡住

`task_dispatch` 以前是**内联在业务 WS 主读循环里** `await` 的：真要走重定位时那 10~60s
里心跳、摇杆、平台的取消 / 暂停全排在队列里（心跳超时 90s，不会误判离线，但「点了取消要
等这一轮重定位跑完」现场很难解释）。现在下发抛到后台，用一把全局锁
（`handlers::dispatch_gate`）保证**两条下发不交叉**（快速点两次「开始执行」会各发一条
5000，后一条被 13897 拒还互相顶替）。

代价是下单那一段里 `local_runner` 还是上一轮的、甚至还没有，`Control::Cancel` 会落到
别人头上——所以 `RobotState::cancel_while_dispatching` 记一笔，下发流程在两个检查点
（进入慢段前、定位守卫跑完）自己收口：日志是
`下发途中收到取消，不再下发 5000（本轮未下发给本体）`，平台收到「任务已取消（下发途中
收到，尚未下发给本体）」。回到「建 runner → 5000」之后，取消走原来的路径。

### 本体能力忙（13897 / 13896）

| 码 | 文案 | 含义与处置 |
|----|------|-----------|
| `13897` | `resource conflict (capability busy)` | 本体上还有没结束的任务占着导航能力，新的 `5000` 被拒。**两个来源**：① 我们自己的上一段任务还没释放（历史 bug：逐点下发 + 不 5002 收尾）；② 本体残留任务/算法节点卡住。现在：分段下发（一段一条任务）+ 建任务前等 `5009 task_state=idle` + 失败时 `5002` 取消并等 idle，先消掉①；仍失败按 5s × 6 次退避重试，最后在事件里提示「先在本体 APP 取消该任务或重启本体算法服务」 |
| `13896` | `task not found` | 本体上已经没有这个任务（已终态 / 固件不认这个 id），取消时视为已收尾 |

平台侧对应约束：远程接管期间**不下发任务**（本体在通用/手动模式下，导航能力被判给手动控制），
服务端 `dispatch_task` 会直接返回 400 而不是让本体拒五次。

### 尾巴灯与「控制权归谁」（2026-11-21 现场问题）

现场三类反馈（任务完成后尾巴灯还是任务色 / 灯变回来了但平台和遥控器都控不了 /
下发后狗没进入任务状态）指向同一条链：**本体侧的导航能力 / 控制权没跟着平台任务收尾**。
客户端能做的、也已经补上的部分：

| 现象 | 客户端侧根因 | 现状 |
| --- | --- | --- |
| 任务完成后尾巴灯停住、遥控器接不回来 | 成功终态不 `5002`、`robot.task_state` 一直 running | 5009 pump 在终态帧上按 `task_state` 补 `5002` + 等 idle（见上面第 8 步） |
| 平台显示已完成、狗其实没起步 | 刚下发（`nav_task_id` 还空）时把 `recent_terminal_tasks` 里上一轮的终态当成本单上报 | 只跟随 `5001` 返回的 `task_id`，不再按 `type == patrol` 兜底（回归：`pump::tests::stale_terminal_is_not_attributed_to_a_fresh_dispatch`） |
| 下发后没有任何进度 | 任务落在 `pending_task`（等旧任务停稳），以前只查 `current_task` | `pending_task` 也跟随上报 + 60s 超时判「未真正执行」 |
| 新任务进度被清空 | 上一轮收尾（runner / 建图 / 取消）无条件 `*active = None` | 一律按自己的 `task_code` 清（`clear_active_task_if`） |

灯色语义以厂商手册为准（同系列手册：**蓝＝开机完成/普通遥控模式，绿＝SDK 控制模式**，
即「外部程序（我们的客户端）握着控制权」）。所以绿灯常亮更像是「SDK 还占着」，不是「任务在跑」。
如果收尾后长时间仍不回落，按 `deploy/robodog-body.md` §5 查：`.246` 客户端日志里的
`本体 task_state / ctrl_source / mode`、`.1` 的 `dog_task` 是否健康（`ctrl_source=3` 也可能是
本体自己占着导航能力，不是遥控器）。

### 「设备正在执行任务，请先暂停/结束任务后再下发地图」但平台显示没任务

中台点「下发地图」被设备回绝，而任务列表里该设备早已是「已完成/异常」、设备状态「在线待命」——
这是客户端 `local_runner` 槽位里**残留了上一轮的 runner**（2026-11-19 现场
`0202222672400230`，13 号任务 16:13:48 取消后连续 6 次下发地图都被这句话挡住）。

- 判据只能是 `RouteRunner::is_running()`（任务真的在跑），**不是槽位是否为空**；
  槽位只在任务收尾时由 `clear_local_runner` 按 `Arc::ptr_eq` 摘掉自己那一份。
- 现场临时解法：`systemctl restart robodog-device-client`（重启即清空进程内状态），
  再点「下发地图」。根治要升级客户端二进制。
- 同一时期若还夹着「本体软件急停已触发」：那条门禁（`motion_block_reason`）在
  「下发地图」的**总线门禁**里、先于上面这条执行，说明本体当时确实报过急停，
  与本 bug 无关（见 `deploy/robodog-body.md` §10）。
- 回归用例：`cargo test map_push_guard`（`business/client/src/maps/mod.rs` 的
  `map_push_guard_tests`）。

## 与 REST API 的联动

| REST API | WebSocket 行为 |
|----------|---------------|
| `POST /api/tasks`（带 `deviceId`） | → 推送 `task_dispatch` |
| `POST /api/devices/{id}/command` | → 推送 `command` |
| `POST /api/devices/{id}/locate` | → 推送 `command: 重新定位`（载图 + 定位） |
| `PUT /api/tasks/{id}/status`（`已暂停`/`执行中`/`已完成`） | → 推送 `task_control` |
| 设备注册 | ← 补发所有 `待执行` 任务 |

## 校验

```bash
cd business/client
cargo clippy --all-targets -- -D warnings
cargo fmt -- --check
cargo test
```
