# `.39` 背包机（192.168.43.39）部署记录（2026-12-09）

第五台背包机，与 `.246` / `.236` / `.249` / `.170` 同型号、同厂商镜像。
本文记这台机器**实际装了什么、配成什么值、还差什么**；通用清单见
[`backpack-246.md`](backpack-246.md)，地址与环境见 [`README.md`](README.md)。

## 0. 机器身份

| 项 | 值 |
| --- | --- |
| 主机名 | `ubuntu-arm64`（五台重名，靠 IP / SN 区分） |
| 内网地址 | `192.168.43.39/22`（Wi-Fi `wlp4s0`，SSID `HuaZhi`，网关 `192.168.40.254`） |
| 狗体内网 | `192.168.234.200/24`（`eth0`，本体 `192.168.234.234`、运控 `192.168.234.1`） |
| 设备编号（SN） | `0202222672400005`（`/dev/mmcblk0p5`，客户端 / 中继自动读） |
| 登录 | `ssh root@192.168.43.39`（内网直连，密码）；**没有装 frpc 隧道** |
| 系统 | Ubuntu 22.04.5 LTS aarch64，kernel 6.1.84，8 核 / 3G 内存 |
| 磁盘 | `/dev/root 29G`（已用 8.8G / 33%）；`/media/media-data` **不是独立盘**，就在根分区上 |
| 4G | `4g-connect.service` active、EC200A 在（`enx020c29a39b6d`），但**没有它的默认路由** → 出网只有 Wi-Fi |

⚠️ 这台只有 Wi-Fi 一条出网路径，装的过程中 22 端口多次 `connect timeout`（`ping` 一直通），
远程操作要带重试；Wi-Fi 一掉，心跳 / 中继 / 现场入口一起断。

## 1. 装了什么

| unit | 仓库来源 | 板端位置 | 端口 | 状态 |
| --- | --- | --- | --- | --- |
| `backpack-agent.service` | `business/backpack_dashboard/` + `deploy/backpack-agent.service` | `/opt/xjpt/backpack_dashboard/` | `8000` | active / enabled |
| `backpack-relay.service` | `deploy/backpack-relay/` | `/opt/backpack-relay/` | 纯出站 WS | active / enabled |
| `robodog-device-client.service` | `business/client/`（aarch64 交叉编译，GLIBC ≤ 2.35） | `/opt/robodog/client/` | 纯出站 WS | active / enabled（**本体连不上，见 §5**） |
| `site-console.service` | `deploy/site-console/` + `business/web/dist` | `/opt/site-console/` | `8080` | active / enabled |
| `snap.mediamtx.mediamtx.service` | 厂商 snap（741） | `/var/snap/mediamtx/common/mediamtx.yml` | `8554` / `8889` | active / enabled |
| `alarmlight.service` | 厂商镜像已带（与 `deploy/backpack-alarmlight.service` 一致） | `/opt/xjpt/led/alarmlight` | — | inactive（**别 enable**，由 Agent 按需 start/stop） |
| `camera-init` / `asr` / `media-data` | 厂商 | `/opt/xjpt/{camera,lingsi}` | — | active / enabled |

板端**没有 rsync**（只有 `wget` / `cp`），文件是 `tar -cf - … | ssh 'tar -xf -'` 过去的。
`/opt/xjpt/backpack_dashboard` 合计 229 MB（其中 `rknn/` 218 MB = 模型 + `librknnrt.so`）。

AI 运行库与模型在 `/opt/xjpt/backpack_dashboard/rknn/`，推理程序
`rknn/code/code/build/yolov8_detector` **仓库里没有编译产物**（`build/` 被 gitignore），
本次在板端现编（板上有 gcc 11 / cmake 3.22 / OpenCV 4.5.4 / 系统 `librknnrt.so` +
`/usr/include/rknn_api.h`）：

```bash
cd /opt/xjpt/backpack_dashboard/rknn/code/code && mkdir -p build && cd build
cmake -DCMAKE_BUILD_TYPE=Release .. && make -j4
# 产物 build/yolov8_detector（84 KB），/api/detect/status 里 bin_exists=true
```

`librknnrt.so` 用仓库自带的（`LD_LIBRARY_PATH` 由 unit 注入），系统里那份也能用。

## 2. 关键版本 / 文件指纹

| 文件 | 值 |
| --- | --- |
| `/opt/robodog/client/robodog-device-client` | `570923b6f824c1b2cc154b3f4db1434addb2f6a0b29aebffdf14e4327dfe021a`（= 仓库 `target/aarch64-unknown-linux-gnu/release/`，2026-12-08 18:36 构建，最高要求 `GLIBC_2.35`） |
| `/opt/backpack-relay/relay_push.py` | `3ba68279e4cc4afe94600e2e9dd36704`（2026-12-01 10:40） |
| `/etc/robodog/platform.crt` | `ae500860a1e78fce11912feea264e6034659c957fb8df0fa982b6038bf203610`（正式环境 `/opt/hz/rust-admin/tls/server.crt` 原样） |
| `/opt/site-console/web` | 仓库 `business/web/dist`（`index.html` 2026-12-08 18:48，3.2 MB） |
| mediamtx 配置备份 | `/var/snap/mediamtx/common/mediamtx.yml.bak-20261209-093141` |

## 3. 关键配置（照抄现场口径）

`/etc/robodog/client.toml`（600）：

```toml
[server]
url = "wss://39.107.55.13:3443"          # 公网明文 3008 已关闭
tls_ca = "/etc/robodog/platform.crt"     # 平台自签证书（逐字节钉死）
heartbeat_secs = 10
[api]
base = ""                                # 由 server.url 推导 https://…:3443
username = "admin"
password_env = "ROBODOG_API_PASSWORD"
[robot]
host = "192.168.234.234"
task_mode = "navigation"
[ai]
agent_url = "http://127.0.0.1:8000"
enabled = true
jobs_dir = "/opt/xjpt/backpack_dashboard/backend/detect_jobs"
[log]
filter = "robodog_device_client=info"
```

`/etc/robodog/client.env`（600）：`ROBODOG_API_PASSWORD=admin123`。

`/etc/robodog/relay.env`（600）：`RELAY_RTSP_URL=rtsp://relay:<口令>@39.107.55.13:8554/bp_`
（口令取自正式环境 `/opt/hz/rust-admin/mediamtx-publish-url.txt`）。
`backpack-relay.service` 用仓库默认值：`RELAY_PLATFORM=https://39.107.55.13:3443`、
`RELAY_PLATFORM_CA=/etc/robodog/platform.crt`、`RELAY_PROFILE=light`（720p15/1000k）、
`RELAY_SLOW_IFACES=`（不按网卡名一刀压档，交给自适应）。

`/etc/NetworkManager/dispatcher.d/50-backpack-relay-route`：**默认值**
（`PIN_IFACE` 空 → 跟随 `UPSTREAM_IFACE=wlp4s0`），即平台流量钉在 Wi-Fi 上（画质优先）。
这台有 4G 模块但当前没有 4G 默认路由，Wi-Fi 是唯一出口；将来要是把平台流量改成
稳定优先，按脚本注释把 `PIN_IFACE` 改成 `none`。

`site-console.service`：`CONSOLE_API_BASE=https://39.107.55.13:3443/api`。
访问 `http://192.168.43.39:8080`，**首次要先用浏览器打开 <https://39.107.55.13:3443>
接受自签证书**，否则页面里的 fetch 全部失败。

`backpack-agent.service` 与仓库单位置一致，只改了 CORS：
`AGENT_CORS_ORIGINS` 加了 `http://192.168.43.39:8080` / `http://192.168.43.39:8000`
（现场入口与直连都要能跨源调 Agent）。

mediamtx path（`/var/snap/mediamtx/common/mediamtx.yml`）：厂商默认的 `dog-front-cam`
换成 `dogcam`（本体 RTSP `rtsp://192.168.234.1:8554/test`，**无账号密码**，与
`.170` / `.249` 同口径；`sourceOnDemand: yes` + 30s 超时 + 120s 关闭 + `rtspTransport: tcp`），
`dog-ipcam` 保持常拉（`rtsp://192.168.234.201/live`，实测 256x192@25），
`cam0~cam3` / `dogcam720` / `preview` 走 `all_others`（publisher，由 Agent 推）。

## 4. 验证结果（2026-12-09 装完实测）

```bash
# 服务
systemctl is-active backpack-agent backpack-relay robodog-device-client site-console
# → active active active active

# 六路流（板端自己读回来）
for p in cam0 cam1 cam2 cam3 dog-ipcam dogcam; do
  timeout 10 ffprobe -v error -rtsp_transport tcp -i rtsp://127.0.0.1:8554/$p \
    -show_entries stream=codec_name,width,height,avg_frame_rate -of csv=p=0; done
# cam0~cam3 h264,1280,720,15/1 · dog-ipcam h264,256,192,25/1 · dogcam 无源（本体离线）

# Agent / AI（真起真停，RKNN 可用）
curl -s -X POST 127.0.0.1:8000/api/detect/start -H 'Content-Type: application/json' \
     -d '{"task":"garbage_can","cams":["cam0"],"fps":5}'
# → ok=true；8s 后 stats.cam0 = frames 34 / fps 4.9 / last_ms 114；OSD preview 同时起来
curl -s -X POST 127.0.0.1:8000/api/detect/stop

# 中继（7 个房间全部连上平台，出口 wlp4s0）
journalctl -u backpack-relay | grep 已连接平台
# [cam0|…|dog-ipcam|dogcam|preview] 已连接平台，房间 bp:0202222672400005:<stream>

# 现场入口
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8080/          # 200
curl -s http://127.0.0.1:8080/runtime-config.js
# {"apiBase":"https://39.107.55.13:3443/api","videoWsBase":"wss://39.107.55.13:3443"}
```

`--print-config` 核对：`server.url=wss://39.107.55.13:3443`、`server.device_id=0202222672400005`、
`server.tls_ca` 已钉、`task.mode=navigation`、`ai.jobs_dir=/opt/xjpt/backpack_dashboard/backend/detect_jobs`。

## 5. ⚠️ 还没通的部分

1. **本体连不上**（`192.168.234.234:10010` / 运控 `192.168.234.1:8554` 都是 `No route to host`，
   狗体没上电 / 没接）：客户端按 12 次 × 5s 重试后退出重启（`Restart=always`），
   **平台设备列表里暂时看不到 `0202222672400005`**；中继的 `dogcam` 房间已连上平台但没有媒体。
   狗体上线后无需改配置，客户端会自动注册、`dogcam` 会自动拉起来。
2. `[body] ssh_password` 用的是模板默认 `firefly`（运控机出厂默认），现场改过密码的话要覆盖，
   否则平台「重启算法服务」会失败。
3. 没有装 `frpc` 隧道，人不在现场同网段时只能走 Wi-Fi 直连（`192.168.43.39`）；
   要隧道就按 [`backpack-236-frpc/`](backpack-236-frpc/) 复制一份，端口别和已用的
   `3002 / 3005 / 3006` 冲突。
4. `/opt/xjpt/lingsi/call.wav` 不在镜像里（`LINGS_PLAY_WAV` 的默认值），只影响
   `GET /api/asr/play` 这类测试音，语音播报走 FIFO 不受影响。

## 6. 回滚 / 清理

```bash
systemctl disable --now backpack-agent backpack-relay robodog-device-client site-console
rm -rf /opt/xjpt/backpack_dashboard /opt/backpack-relay /opt/robodog /opt/site-console
rm -f /etc/systemd/system/{backpack-agent,backpack-relay,robodog-device-client,site-console}.service
rm -rf /etc/robodog
cp /var/snap/mediamtx/common/mediamtx.yml.bak-20261209-093141 /var/snap/mediamtx/common/mediamtx.yml
rm -f /etc/NetworkManager/dispatcher.d/50-backpack-relay-route
systemctl daemon-reload && snap restart mediamtx
```
