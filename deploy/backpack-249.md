# `.249` 背包机（192.168.41.249）部署记录（2026-12-03）

第三台背包机，与 `.246`（现场）/ `.236`（实验室）同型号、同厂商镜像
（`ubuntu-arm64`，Ubuntu 22.04.5 LTS aarch64，8 核，29G `/dev/root`）。
本文记这台机器**实际装了什么、配成什么值、还差什么**；通用清单见
[`backpack-246.md`](backpack-246.md)，地址与环境见 [`README.md`](README.md)。

## 0. 机器身份

| 项 | 值 |
| --- | --- |
| 主机名 | `ubuntu-arm64`（与另外两台重名，靠 IP 区分） |
| 内网地址 | `192.168.41.249/22`（Wi-Fi `wlp4s0`，网关 `192.168.40.254`） |
| 狗体内网 | `192.168.234.200/24`（`eth0`，本体 `192.168.234.234`） |
| 4G | `10.212.2.134/8`（`enx020c29a39b6d`，平台流量走它，metric 100） |
| 设备编号（SN） | `0202222672400242`（`/dev/mmcblk0p5` 偏移 `0x200` 起 16 字节，客户端/中继自动读） |
| 登录 | `ssh root@192.168.41.249`（内网直连）；外网 `ssh -p 3005 root@39.107.55.13`（frpc 隧道，见 [`backpack-249-frpc/README.md`](backpack-249-frpc/README.md)） |
| 磁盘 | `/dev/root 29G`，已用 27%；`/media/media-data` = NVMe 117G（已挂） |

## 1. 装了什么

| unit | 仓库来源 | 板端位置 | 端口 | 状态 |
| --- | --- | --- | --- | --- |
| `backpack-agent.service` | `business/backpack_dashboard/` + `deploy/backpack-agent.service` | `/opt/xjpt/backpack_dashboard/` | `8000` | active / enabled |
| `backpack-relay.service` | `deploy/backpack-relay/` | `/opt/backpack-relay/` | 纯出站 WS | active / enabled |
| `robodog-device-client.service` | `business/client/`（`build-aarch64.sh` 交叉编译） | `/opt/robodog/client/` | 纯出站 WS | active / enabled（**本体连不上，见 §3**） |
| `site-console.service` | `deploy/site-console/` + `business/web/dist` | `/opt/site-console/` | `8080` | active / enabled |
| `snap.mediamtx.mediamtx.service` | 厂商 snap（1.16.0） | `/var/snap/mediamtx/common/mediamtx.yml` | `8554` / `8889` | active / enabled |
| `alarmlight.service` | 厂商镜像已带（与仓库 unit 一致，`KillSignal=SIGINT`） | `/opt/xjpt/led/alarmlight` | — | disabled（**别 enable**，由 Agent 按需 start/stop） |
| `frpc.service` | `deploy/backpack-249-frpc/` | `/opt/frp/frpc` + `/etc/frp/frpc.toml` | 22 → 公网 `:3005` | active / enabled |
| `camera-init.service` / `asr.service` / `media-data.service` | 厂商 | `/opt/xjpt/{camera,lingsi}` | — | 原样 |

外网运维隧道是 `frpc`（公网 `:3005`），细节见
[`backpack-249-frpc/README.md`](backpack-249-frpc/README.md)（注意别和 3002 / 3006 撞端口）。

## 2. 关键配置（照抄现场口径）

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

`/etc/robodog/client.env`（600）：`ROBODOG_API_PASSWORD=admin123`（建图回传 / 同步地图 / 同步媒体用）。

`/etc/robodog/platform.crt`：正式环境 `/opt/hz/rust-admin/tls/server.crt` 原样拷贝，
`sha256 ae500860…203610`（设备 WS、录像/照片/媒体回传、中继控制信道共用这一份）。

`/etc/robodog/relay.env`（600）：`RELAY_RTSP_URL=rtsp://relay:<口令>@39.107.55.13:8554/bp_`
（口令在正式环境 `/opt/hz/rust-admin/mediamtx-publish-url.txt`）。
`backpack-relay.service` 用仓库默认值：`RELAY_PLATFORM=https://39.107.55.13:3443`、
`RELAY_PLATFORM_CA=/etc/robodog/platform.crt`、`RELAY_PROFILE=light`（720p15/1000k）、
`RELAY_SLOW_IFACES=`（不按网卡名一刀压档）。

`/etc/NetworkManager/dispatcher.d/50-backpack-relay-route`：`PIN_IFACE="none"`
（平台流量跟默认路由 = 4G，不给平台加 `/32`，Wi-Fi 抖不影响心跳与推流；同 `.246` 口径）。

外网运维隧道 `frpc`（`/etc/frp/frpc.toml`，600）：`39.107.55.13:8090`，
`backpack-249-ssh` → `remotePort = 3005`（`.246` 是 3006、`.236` 是 3002，
安全组只开 3000~3007）。隧道只走 key 登录，`/root/.ssh/authorized_keys` 里是开发机的
`id_ed25519.pub`；`sshd_config` 末尾用 `Match Address 127.0.0.1` 把隧道里的**密码登录关掉**
（公网只留 key，局域网直连仍可用密码）。

mediamtx path（`/var/snap/mediamtx/common/mediamtx.yml`，原文件留了 `.bak-*`）：
`dogcam`（本体 RTSP `192.168.234.1:8554/test`，按需拉流）、`dog-ipcam`（红外常拉）、
`cam0~cam3` / `dogcam720` / `preview`（publisher，由 Agent 与 relay.py 推）。
**厂商原来的 `dog-front-cam` 已删除**（与 `dogcam` 重复拉同一路 1080p）。

`backpack-agent.service` 的 `AGENT_CORS_ORIGINS` 加了 `https://39.107.55.13:3443`、
`http://192.168.41.249:8080`、`http://127.0.0.1:8080`（现场入口与云端都要能跨源调 Agent）。

`site-console.service`：`CONSOLE_API_BASE=https://39.107.55.13:3443/api`。
访问 `http://192.168.41.249:8080`，**首次要先用浏览器打开
<https://39.107.55.13:3443> 接受自签证书**，否则页面里的 fetch 全部失败。

`/opt/xjpt/backpack_dashboard/backend/dog_rtsp_url`：`rtsp://192.168.234.1:8554/test`
（这块板子的本体 RTSP **没有账号密码**）。给了它 `/api/relay/status` 才是
`enabled=true`，页面上才有「机器狗前置」卡、AI 相机里才能选 `dogcam`；
不配只是隐藏那一项，四路 USB 与红外不受影响。

## 3. ⚠️ 还没通的那一段：本体协议版本

`robodog-device-client` 每轮都报：

```
WARN 连接智航本体失败（第 1/12 次）: invalid type: string "app_sub_topic", expected u32
```

即本体还在发 **topic 信封**（`{"head":{"type":"app_sub_topic",...}}`），客户端要求数字信封。
实测这台狗体的软件是：

```
robots_dog_msgs 0.8.0
robot-alg-manager 0.2.6-r4
```

与 `.236` 同一批老软件，**要厂商把本体升到 `robots_dog_msgs 0.9.8` + 配套 alg-manager**
（见 [`README.md`](README.md)「第二台 `192.168.41.236`」那段）。升级后客户端会自动绑上，
不需要改任何配置。

在此之前的影响范围：

- 板端本身**全部就绪**：6 路视频在 mediamtx 里可播（`cam0~cam3` 720p15、`dogcam` 1080p30、
  `dog-ipcam`），Agent 的 AI 识别可正常起停（实测 `garbage_can` 5fps、单帧 ~124ms），
  中继已连上平台（`bp:0202222672400242:<stream>` 房间全部 connected）。
- **中台 / 业务平台看不到这台设备**：客户端注册要等本体连上，本体连不上就退出重启
  （`Restart=always`），所以设备列表里不会出现 `0202222672400242`；
  平台侧的实时视频（WHEP）也就没有 `video_start`，中继不会真的推流（日志无「起流」）。

## 4. 验证命令

```bash
ssh root@192.168.41.249

# 服务
systemctl status backpack-agent backpack-relay robodog-device-client site-console --no-pager

# 六路流（板端自己读回来）
for p in cam0 cam1 cam2 cam3 dogcam dog-ipcam; do
  timeout 12 ffprobe -v error -rtsp_transport tcp -i rtsp://127.0.0.1:8554/$p \
    -show_entries stream=codec_name,width,height,avg_frame_rate -of csv=p=0; done

# Agent / AI
curl -s 127.0.0.1:8000/api/detect/tasks | head -c 200
curl -s -X POST 127.0.0.1:8000/api/detect/start -H 'Content-Type: application/json' \
     -d '{"task":"garbage_can","cams":["cam0"],"fps":5}'
curl -s 127.0.0.1:8000/api/detect/status
curl -s -X POST 127.0.0.1:8000/api/detect/stop

# 中继
journalctl -u backpack-relay -f | grep -E "已连接平台|起流|档位|降档"

# 现场入口
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8080/

# 外网隧道（公网机器上 / 任意外网机器）
ssh root@39.107.55.13 'ss -lntp | grep 3005'
ssh -p 3005 root@39.107.55.13 'hostname; ip -4 addr show wlp4s0 | grep inet'
```

## 5. 回滚 / 清理

- mediamtx：`/var/snap/mediamtx/common/mediamtx.yml.bak-*` 拷回 + `snap restart mediamtx`。
- 四个 unit：`systemctl disable --now <unit>`（文件留在 `/etc/systemd/system/`）。
- 代码目录：`/opt/xjpt/backpack_dashboard`、`/opt/backpack-relay`、`/opt/robodog/client`、
  `/opt/site-console` 都是新建的，直接删不影响厂商镜像。
- 厂商镜像里自带的旧 Agent 副本 `/root/backpack_dashboard/`（11 月版本，**未运行**）
  没有删：它的 `rknn/code/code/build/yolov8_detector` 是仓库里没有的编译产物
  （`build/` 被 gitignore），这次就是从这里带过去给 `/opt/xjpt/` 用的。
  确认新目录能跑之后可以删掉，但删之前先把那个 detector 备份。
