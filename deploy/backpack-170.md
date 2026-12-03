# `.170` 背包机（192.168.40.170）部署记录（2026-12-03）

第四台背包机，与 `.246`（现场）/ `.236`（实验室）/ `.249` 同型号、同厂商镜像。
本文记这台机器**实际装了什么、配成什么值、还差什么**；通用清单见
[`backpack-246.md`](backpack-246.md)，地址与环境见 [`README.md`](README.md)。

## 0. 机器身份

| 项 | 值 |
| --- | --- |
| 主机名 | `ubuntu-arm64`（四台重名，靠 IP 区分） |
| 内网地址 | `192.168.40.170/22`（Wi-Fi `wlp4s0`，网关 `192.168.40.254`） |
| 狗体内网 | `192.168.234.200/24`（`eth0`，本体 `192.168.234.234`、运控 `192.168.234.1`） |
| 设备编号（SN） | `0202222672400239`（`/dev/mmcblk0p5`，客户端 / 中继自动读） |
| 登录 | `ssh root@192.168.40.170`（内网直连，密码）；外网 `ssh -p 3002 root@39.107.55.13`（frpc 隧道，**只认 key**） |
| 系统 | Ubuntu 22.04.5 LTS aarch64，kernel 6.1.84，8 核 / 3.8G 内存 |
| 磁盘 | `/dev/root 114G`（已用 7%）；`/media/media-data` = NVMe 117G（已挂） |
| 4G | **无 SIM**（EC200A 在，`mmcli` 报 `sim-missing`，`4g-connect.service` inactive）→ **出网只有 Wi-Fi** |

## 1. ⚠️ 装机时先修的一条：eth0 默认路由抢了出网

出厂 `netplan` 里 eth0 的默认路由没有 metric（= 0），比 Wi-Fi 的 600 优先 →
`ip route get 39.107.55.13` 得到 `via 192.168.234.1 dev eth0`，那是狗体内网，
出公网是黑洞。**表现：`ping 223.5.5.5` 100% 丢包、`curl https://39.107.55.13:3443` 空响应**，
但 Wi-Fi 是连着的（网关 `192.168.40.254` 可达）。

修法（已生效，`/etc/netplan/01-eth0.yaml`，原文件备份 `*.bak-<时间戳>`）：把 eth0 的默认路由
加 `metric: 1000`，与 `.246` / `.236` / `.249` 同一口径——eth0 只做狗体内网兜底。

```bash
ip route            # 期望：wlp4s0 metric 600 在前，eth0 metric 1000 在后
ip route get 39.107.55.13   # 期望 via 192.168.40.254 dev wlp4s0
```

⚠️ 这台**没有 4G**（SIM 缺失），所以链路只有 Wi-Fi 一条：Wi-Fi 掉 = 心跳 / 中继 / 隧道全断，
不像 `.246` 那样有 4G 兜底。要塞卡并启用 `4g-connect` 时，把 eth0 的 metric 保持 1000 即可。

## 2. 装了什么

| unit | 仓库来源 | 板端位置 | 端口 | 状态 |
| --- | --- | --- | --- | --- |
| `backpack-agent.service` | `business/backpack_dashboard/` + `deploy/backpack-agent.service` | `/opt/xjpt/backpack_dashboard/` | `8000` | active / enabled |
| `backpack-relay.service` | `deploy/backpack-relay/` | `/opt/backpack-relay/` | 纯出站 WS | active / enabled |
| `robodog-device-client.service` | `business/client/`（`build-aarch64.sh` 交叉编译，GLIBC 2.35） | `/opt/robodog/client/` | 纯出站 WS | active / enabled（**本体连不上，见 §4**） |
| `site-console.service` | `deploy/site-console/` + `business/web/dist` | `/opt/site-console/` | `8080` | active / enabled |
| `snap.mediamtx.mediamtx.service` | 厂商 snap（1.16.0） | `/var/snap/mediamtx/common/mediamtx.yml` | `8554` / `8889` | active / enabled |
| `alarmlight.service` | 厂商镜像已带 | `/opt/xjpt/led/alarmlight` | — | disabled（**别 enable**，由 Agent 按需 start/stop） |
| `frpc.service` | `deploy/backpack-170-frpc/` | `/opt/frp/frpc` + `/etc/frp/frpc.toml` | 22 → 公网 `:3002` | active / enabled |
| `camera-init` / `asr` / `media-data` | 厂商 | `/opt/xjpt/{camera,lingsi}` | — | active / enabled |

`asr.service` 第一次查是 inactive（开机后没起来），`systemctl start asr` 后正常（`/api/asr` =
`{"state":"active"}`）；它只是语音（TTS 播报 / 语音助手）依赖，挂了不影响巡检。

AI 运行库 `librknnrt.so` 与模型在 `/opt/xjpt/backpack_dashboard/rknn/`，
推理程序 `rknn/code/code/build/yolov8_detector` **仓库里没有编译产物**（`build/` 被 gitignore），
本次是在板端现编的（板上有 gcc 11 / cmake 3.22 / OpenCV 4.5.4 / RKNPU 驱动 v0.9.8）：

```bash
cd /opt/xjpt/backpack_dashboard/rknn/code/code && mkdir -p build && cd build
cmake -DCMAKE_BUILD_TYPE=Release \
      -DRKNN_INC=/opt/xjpt/backpack_dashboard/rknn \
      -DRKNN_LIB=/opt/xjpt/backpack_dashboard/rknn/librknnrt.so .. && make -j8
```

## 3. 关键配置（照抄现场口径）

`/etc/robodog/client.toml`（600）：

```toml
[server]
url = "wss://39.107.55.13:3443"          # 公网明文 3008 已关闭
tls_ca = "/etc/robodog/platform.crt"     # 平台自签证书（逐字节钉死）
[robot]
host = "192.168.234.234"
task_mode = "navigation"
[ai]
agent_url = "http://127.0.0.1:8000"
jobs_dir = "/opt/xjpt/backpack_dashboard/backend/detect_jobs"
```

`/etc/robodog/client.env`（600）：`ROBODOG_API_PASSWORD=admin123`。
`/etc/robodog/platform.crt`：正式环境 `/opt/hz/rust-admin/tls/server.crt` 原样拷贝，
`sha256 ae500860…203610`（设备 WS、录像/照片/媒体回传、中继控制信道共用这一份）。

`/etc/robodog/relay.env`（600）：
`RELAY_RTSP_URL=rtsp://relay:<口令>@39.107.55.13:8554/bp_`（口令见正式环境
`/opt/hz/rust-admin/mediamtx-publish-url.txt`）。`backpack-relay.service` 用仓库默认值：
`RELAY_PLATFORM=https://39.107.55.13:3443`、`RELAY_PLATFORM_CA=/etc/robodog/platform.crt`、
`RELAY_PROFILE=light`（720p15/1000k）、`RELAY_SLOW_IFACES=`。

`/etc/NetworkManager/dispatcher.d/50-backpack-relay-route`：`PIN_IFACE="none"`
（无可用的 4G，平台流量跟默认路由 = Wi-Fi，不给平台加 `/32`；`ip route | grep 39.107` 应为空）。

`backpack-agent.service` 与仓库单位置一致，板端另加了两个值：
`AGENT_CORS_ORIGINS` 里带上 `https://39.107.55.13:3443` 与 `http://192.168.40.170:8080`
（现场入口与云端都要能跨源调 Agent）、`TimeoutStopSec=15`（`agent.py` 不处理 SIGTERM）。

`site-console.service`：`CONSOLE_API_BASE=https://39.107.55.13:3443/api`。
访问 `http://192.168.40.170:8080`，**首次要先用浏览器打开 <https://39.107.55.13:3443>
接受自签证书**，否则页面里的 fetch 全部失败。

mediamtx path（`/var/snap/mediamtx/common/mediamtx.yml`，原文件已留 `.bak-<时间戳>`）：
把厂商默认的 `dog-front-cam` 换成 `dogcam`（本体 RTSP `rtsp://192.168.234.1:8554/test`，
**无账号密码**，`sourceOnDemand: yes` + 30s 超时 + 120s 关闭），`dog-ipcam` 保持常拉
（`rtsp://192.168.234.201/live`，实测 256x192@25），`cam0~cam3` / `dogcam720` / `preview`
走 `all_others`（publisher，由 Agent 推）。

外网运维隧道 `frpc`（`/etc/frp/frpc.toml`，600）：`39.107.55.13:8090`，
`backpack-170-ssh` → `remotePort = 3002`（⚠️ `.236` 文档上也写着 3002，那台当前离线；
两台同时上线只有一台能占住端口，见 [`backpack-170-frpc/README.md`](backpack-170-frpc/README.md)）。
隧道只走 key 登录：`/root/.ssh/authorized_keys` 里是开发机的 `id_ed25519.pub`，
`sshd_config` 末尾用 `Match Address 127.0.0.1` 把隧道里的**密码登录关掉**（局域网直连仍可用密码）。

## 4. ⚠️ 还没通的那一段：本体协议版本（与 `.236` / `.249` 同一个问题）

`robodog-device-client` 每轮都报：

```
WARN 连接智航本体失败（第 N/12 次）: invalid type: string "app_sub_topic", expected u32
```

即本体还在发 **topic 信封**（`{"head":{"type":"app_sub_topic",...}}`），客户端要求数字信封
（首帧 `1201`、之后 5009/1315…）。这台与 `.236` / `.249` 同一批老软件
（`robots_dog_msgs 0.8.0` + `robot-alg-manager 0.2.6-r4`），**要厂商把本体升到
`robots_dog_msgs 0.9.8` + 配套 alg-manager**（见 [`README.md`](README.md)「第二台 `.236`」那段）。
升级后客户端会自动绑上，不需要改任何配置。

在此之前的影响范围：

- 板端本身**全部就绪**：六路视频在 mediamtx 里可播（`cam0~cam3` 720p15、`dogcam` 1080p30、
  `dog-ipcam`），Agent 的 AI 识别可正常起停（实测 `garbage_can` @5fps、单帧 ~121ms、OSD 正常），
  中继已连上平台（`bp:0202222672400239:<stream>` 房间 7 条全部 connected）；
- **中台 / 业务平台看不到这台设备**：客户端注册要等本体连上，连不上就 12 次重试后退出重启
  （`Restart=always`），所以设备列表里不会出现 `0202222672400239`；
  平台侧实时视频（WHEP）也就没有 `video_start`，中继不会真的推流。

## 5. 验证命令

```bash
# 内网直连（密码）或外网隧道（key）
ssh root@192.168.40.170
ssh -p 3002 -i ~/.ssh/id_ed25519 root@39.107.55.13

# 服务
systemctl is-active backpack-agent backpack-relay robodog-device-client site-console frpc

# 六路流（板端自己读回来）
for p in cam0 cam1 cam2 cam3 dogcam dog-ipcam; do printf "%-10s " $p
  timeout 12 ffprobe -v error -rtsp_transport tcp -i rtsp://127.0.0.1:8554/$p \
    -show_entries stream=codec_name,width,height,avg_frame_rate -of csv=p=0 | head -1; done

# Agent / AI / OSD
curl -s 127.0.0.1:8000/api/detect/status | head -c 300
curl -s -X POST 127.0.0.1:8000/api/detect/start -H 'Content-Type: application/json' \
     -d '{"task":"garbage_can","cams":["cam0"],"fps":5}'
curl -s 127.0.0.1:8000/api/detect/stop

# 中继
journalctl -u backpack-relay -f | grep -E "已连接平台|起流|档位|降档"

# 现场入口 / 隧道
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8080/
ssh root@39.107.55.13 'ss -lntp | grep 3002'
```

## 6. 回滚 / 清理

- netplan：`cp /etc/netplan/01-eth0.yaml.bak-* /etc/netplan/01-eth0.yaml && netplan apply`
  （会退回「eth0 抢出网」，公网全断，只在完全同网段可用）。
- mediamtx：`/var/snap/mediamtx/common/mediamtx.yml.bak-*` 拷回 + `snap restart mediamtx`。
- 五个 unit：`systemctl disable --now <unit>`（文件留在 `/etc/systemd/system/`）。
- 代码目录：`/opt/xjpt/backpack_dashboard`、`/opt/backpack-relay`、`/opt/robodog/client`、
  `/opt/site-console`、`/opt/frp` 都是新建的，直接删不影响厂商镜像。
- frpc 硬化：删 `sshd_config` 末尾的 `Match Address 127.0.0.1` 段 + `systemctl reload ssh`
  （`sshd_config.bak-*` 有原文件），公网侧不用动。
