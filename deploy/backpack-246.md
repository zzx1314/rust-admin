# `.246` 背包机：服务与文件位置清单（2026-11-19）

> 现场那台「背包机」上到底跑了什么、配置在哪、哪些文件是这套仓库装上去的、备份在哪。
> 出问题时按这份清单找日志和配置，**不要靠猜**。
>
> 相关文档：本体侧（Orin NX `.234` / RK3588 `.1`）见 [`robodog-body.md`](robodog-body.md)；
> 中继原理与排障见 [`../business/docs/backpack-video-integration.md`](../business/docs/backpack-video-integration.md) §6；
> 本次「钉死 4G」的实施记录见 [`backpack-4g-pin-2026-11-19.md`](backpack-4g-pin-2026-11-19.md)。
>
> **板子连不上时**：`deploy/backpack-sim/` 能在本机复刻这台机器（mediamtx + 假相机 +
> 模拟 Agent + 原版 relay / client / site-console），见该目录 `README.md`。
>
> ⚠️ **2026-12-07 起现场主力机已换成 `.236`（SN `0202222672400046`，隧道 `:3002`）**，
> 本文这些路径 / 目录名两台机器完全一样（只把主机换成 `.236` 即可），但**隧道端口不同**；
> 客户端版本台账与四台机器的对照见 [`README.md`](README.md)「按 SN 认机器」。

## 0. 机器身份

| 项 | 值 |
| --- | --- |
| 主机名 | `ubuntu-arm64`（Ubuntu 22.04.5 LTS, aarch64） |
| 现场内网地址 | `192.168.41.246/22`（Wi-Fi `wlp4s0`，网关 `192.168.40.254`） |
| 本体内网地址 | `192.168.234.200/24`（`eth0`，网关 `192.168.234.1`） |
| 4G 地址 | `10.128.43.32/8`（`enx020c29a39b6d`，网关 `10.128.43.223`） |
| 登录 | `ssh root@192.168.41.246`（Wi-Fi 内网走直连路由，**改平台出口不影响这条**） |
| 磁盘 | `/dev/root 29G，已用 43%` |
| 日志 | 全部走 journald：`journalctl -u <unit>` |

## 1. 出网：三条默认路由（优先级从高到低）

```bash
default via 10.128.43.223  dev enx020c29a39b6d  metric 100    # 4G dongle
default via 192.168.234.1  dev eth0            metric 200    # 厂商 4g-connect.sh 加的（狗体内网，出网是黑洞）
default via 192.168.40.254 dev wlp4s0          metric 600    # 现场 Wi-Fi（一天掉 32 次）
default via 192.168.234.1  dev eth0            metric 1000   # netplan 兜底
```

- **2026-11-19 起平台流量固定走 4G**：`39.107.55.13` 不再有任何 `/32` 特例
  （`ip route get 39.107.55.13` → `via 10.128.43.223 dev enx020c29a39b6d`）；
- Wi-Fi 只用来登录 / 传文件 / 现场控制台（`:8080`），**不承载**视频中继与设备心跳；
- 详细说理与回滚见 [`backpack-4g-pin-2026-11-19.md`](backpack-4g-pin-2026-11-19.md)。

## 2. 服务一览

| unit | 作用 | 端口 | ExecStart / 工作目录 | 仓库来源 |
| --- | --- | --- | --- | --- |
| `snap.mediamtx.mediamtx.service` | RTSP 分发中枢：把本体/网络摄像头的流变成 7 条本地 path，供 relay、Agent、浏览器共用 | `8554` RTSP、`8888` HLS/HTTP、`8889` WebRTC | snap 托管 | 不在仓库（厂商镜像 + 现场配置） |
| `backpack-agent.service` | 背包数据采集 Agent：FastAPI + 6 路流 + RKNN AI 识别（航点存证 `detect_jobs/`） | `8000` | `/opt/xjpt/backpack_dashboard/backend` → `python3 agent.py` | `business/backpack_dashboard/` |
| `camera-init.service` | USB 相机初始化（`/opt/xjpt/camera/testc.sh`，启动前 sleep 8） | — | `backpack-agent` 的 `ExecStartPre` 也会重启它 | 不在仓库（厂商） |
| `asr.service` | 聆思 USB 麦克风语音识别（`asr_usb_record`，腾讯云 ASR/TTS）；Agent 的「语音助手」页面在它上面发命令 | — | `WorkingDirectory=/opt/xjpt/lingsi`、`LD_LIBRARY_PATH=/opt/xjpt/lingsi/lib`、`ExecStart=/opt/xjpt/lingsi/asr_usb_record` | 不在仓库（厂商） |
| `alarmlight.service` | **LED 灯带（72 颗 WS2812）红蓝 100ms 爆闪**：Agent 的「LED 爆闪」按钮与航点 / 计划灯光都靠 `systemctl start/stop alarmlight` 启停 | — | `ExecStart=/opt/xjpt/led/alarmlight`（unit 里 `KillSignal=SIGINT`、`TimeoutStopSec=10`；**disabled 是对的，别 enable**） | 仓库 `deploy/backpack-alarmlight.service` |
| `led_blue.service` | 老的 LED 灯带闪烁程序（`test_rgbrun`，白/红/绿/蓝循环）；**当前 disabled，已被 `alarmlight` 取代**（`test_rgbrun` 只挂 SIGINT，Agent 老逻辑发 SIGTERM 关灯时灯珠会停在最后一帧亮着） | — | `ExecStart=/opt/xjpt/led/test_rgbrun` | 不在仓库（厂商） |
| `backpack-relay.service` | **视频中继**：按需把本地 RTSP 推到平台 mediamtx（`RELAY_RTSP_URL`，浏览器 WHEP 看）；控制面走 `ws://39.107.55.13:3008/ws/device/video` | 无常驻端口（纯出站 WS） | `/usr/bin/python3 /opt/backpack-relay/relay_push.py` | `deploy/backpack-relay/` |
| `robodog-device-client.service` | 设备客户端：连平台 `:3008` 做注册/心跳/任务，反代本体 `:10010`，转发 Agent 事件与 AI 证据图 | 无常驻端口（出站 WS） | `/opt/robodog/client/robodog-device-client --config /etc/robodog/client.toml` | `business/client/`（`build-aarch64.sh` 出包） |
| `site-console.service` | 现场控制台门户：静态页 + 把 `/api` 转到平台，给同网段的浏览器用 | `8080` | `/opt/site-console` → `python3 serve.py` | `deploy/site-console/` |
| `4g-connect.service` | 厂商脚本：管理 4G dongle 拨号与默认路由（`Restart=always`，每轮会重建默认路由） | — | `/usr/local/bin/4g-connect.sh` | 不在仓库（厂商） |
| `ota_service.service` | 厂商 OTA | — | — | 不在仓库（厂商） |
| `frpc.service` | **外网运维隧道**：本机 22 → 公网 `39.107.55.13:3006`（见 §4.2） | 无常驻端口（出站到 `frps:8090`） | `/opt/frp/frpc -c /etc/frp/frpc.toml` | `deploy/backpack-246-frpc/` |

`ss -lnt` 实测监听：`22`（ssh）、`8000`（Agent）、`8080`（site-console）、`8554`/`8888`/`8889`（mediamtx）。

## 3. 目录与文件位置

```text
/opt/backpack-relay/                     ← 中继（仓库：deploy/backpack-relay/）
├── relay_push.py                        主程序（2026-11-19 更新）
├── test_relay_push.py                   纯状态机回归（板端也留了一份，便于现场自测）
└── relay_push.py.bak-* / .bak.*         历史备份（9 份，见 §5）

/opt/robodog/client/                     ← 设备客户端（仓库：business/client/）
├── robodog-device-client                aarch64 静态二进制
├── README.md                            客户端说明
└── robodog-device-client.bak-*          历史备份（35 份，占 275M，见 §5）

/opt/site-console/                       ← 现场控制台（仓库：deploy/site-console/）
├── serve.py                             静态服务 + /api 反代
└── web/                                 构建产物（另有 web.bak-* 3 份）

/opt/xjpt/backpack_dashboard/         ← 背包 Agent（仓库：business/backpack_dashboard/，见同目录 AGENTS.md）
                                         2026-11-20 从 /root/261113/backpack_dashboard 迁来（见 §4.3）
├── backend/agent.py                     FastAPI :8000
├── backend/detect_jobs/<plan>/pt<n>/     AI 临时存证 + result.json（平台读不到，由客户端上报；
│                                         图进企业微信群后平台下发 ai_cleanup，客户端删掉该 pt 目录；
│                                         任务终态 / 取消时客户端再把整个 <plan>/ 删掉（没命中、
│                                         不推图的航点只靠 ai_cleanup 清不掉），启动时还会清
│                                         超过 3 天没动过的残留 —— 见 business/docs/wecom-alert-push.md）
├── /media/media-data/picture/<plan>/pt<n>/  媒体归档（N 帧画框图 + result.json）：中台设备页
│                                         「同步媒体」→ 客户端逐张传中台「媒体资源」→ 传成功才删。
│                                         目录/帧数在中台「参数配置」改（media_picture_dir / media_frames），
│                                         板端 `MEDIA_DATA_DIR` 只是兜底；`/media` 必须是可写挂载盘
├── rknn/                                RKNN 运行库（LD_LIBRARY_PATH）
└── frontend/                            厂商调试页

/opt/xjpt/camera/testc.sh                 ← USB 相机初始化（camera-init.service，原 /root/camera/）
/opt/xjpt/lingsi/                         ← 聆思语音（asr.service；原 /root/lingsi/）
├── asr_usb_record                       语音识别主程序 + `lib/` + `asr.conf`（腾讯云密钥）
└── device_selfcheck.sh                  厂商自检（已改为指向 /opt/xjpt/wenshidu）
/opt/xjpt/led/test_rgbrun                ← LED 灯带闪烁（白/红/绿/蓝循环；**已弃用**，只剩 Agent 没 unit 时的兜底；原 /root/led/）
/opt/xjpt/led/alarmlight (+ .c)          ← LED 灯带红蓝爆闪（`alarmlight.service` = Agent「LED 爆闪」/ 航点灯光；
                                          收到 SIGINT/SIGTERM 会先写全 0 + reset 再退出，所以 `systemctl stop` 才是真熄灯）
/opt/xjpt/LED/                           ← 厂商 LED 常亮服务源码/二进制（light_service、light_client；原 /root/LED/）
/opt/xjpt/wenshidu/sht4x_app             ← 温湿度传感器（Agent `/api/temp`；原 /root/wenshidu/）
/root/{LED,led,lingsi,wenshidu}          ← 已不存在（2026-11-20 搬进 /opt/xjpt 后软链也删了，见 §4.4）

/etc/systemd/system/
├── backpack-relay.service               中继 unit（仓库同名文件）
├── backpack-agent.service               Agent unit
├── camera-init.service                  相机初始化
├── robodog-device-client.service        客户端 unit（仓库：business/client/deploy/）
├── site-console.service                 控制台 unit
├── asr.service                         聆思语音 unit（WorkingDirectory=/opt/xjpt/lingsi）
├── led_blue.service                    LED 闪烁 unit（disabled，已被 alarmlight 取代；ExecStart=/opt/xjpt/led/test_rgbrun）
├── alarmlight.service                  LED 爆闪 unit（disabled；ExecStart=/opt/xjpt/led/alarmlight；KillSignal=SIGINT）
├── frpc.service                         外网 ssh 隧道 unit（仓库：deploy/backpack-246-frpc/）
├── 4g-connect.service                   厂商
└── *.bak-*                              历史备份（逐个看过再删，见 §5）

/etc/NetworkManager/dispatcher.d/
├── 01-ifupdown                          NetworkManager 自带
└── 50-backpack-relay-route              平台出口路由脚本（仓库：deploy/backpack-relay/50-platform-route.sh）
                                         ⚠️ 目录里别再放可执行的 .bak：NM 会照样执行（见 §6）

/etc/netplan/01-eth0.yaml                eth0 默认路由 metric（1000，避免抢 Wi-Fi/4G 出网）
/opt/frp/frpc                            frpc v0.68.0 aarch64（不在仓库，见 §4.2）
/etc/frp/frpc.toml                       frpc 配置（公网 frps + 22→3006 代理，600）
/etc/robodog/client.toml                 客户端配置（平台地址、token、本体地址）
/etc/robodog/client.env                  客户端环境变量（EnvironmentFile，含敏感项，600）
/usr/local/bin/4g-connect.sh             厂商 4G 拨号脚本（改过 eth0 metric，见 §6）
/var/snap/mediamtx/common/mediamtx.yml   mediamtx 活配置（7 条 path，见下）
/root/dispatcher-backup/                 2026-11-19 从 dispatcher.d 移出的旧脚本
```

### mediamtx 的 7 条 path（relay / 页面上的「摄像头」就是这些名字）

| path | 来源 | 说明 |
| --- | --- | --- |
| `dogcam` | `rtsp://user:***@192.168.234.1:8554/test`（本体前置 1080p60） | `sourceOnDemand: yes` + `StartTimeout 15s` + `CloseAfter 120s` + `rtspTransport: tcp` |
| `dog-ipcam` | `rtsp://192.168.234.201/live` | 常拉（`sourceOnDemand: no`） |
| `cam0`~`cam3`、`preview` | `all_others: source: publisher` | 由 `backpack-agent` 推进 mediamtx（USB 相机 / 烧录预览流） |

### `backpack-relay.service` 的关键环境变量（现行值）

```ini
Environment=RELAY_PLATFORM=http://39.107.55.13:3008
Environment=RELAY_STREAMS=cam0,cam1,cam2,cam3,dogcam,dog-ipcam,preview
# 设备编号**自动读本体 SN 分区**（/dev/mmcblk0p5，与设备客户端同一套规则），不需要配：
# 推流 path 变成 bp_<SN>_<stream>、房间 bp:<SN>:<stream>，多台背包互不干扰。
# 只有调试 / 非真机（读不到分区）才需要显式覆盖：
# Environment=RELAY_DEVICE_ID=RD-002
Environment=RELAY_RTSP_BASE=rtsp://127.0.0.1:8554
Environment=RELAY_PROFILE=light          # 配置档：1280x720@15 / 1000k
Environment=RELAY_BITRATE=1000k
Environment=RELAY_FPS=15
Environment=RELAY_WIDTH=1280
Environment=RELAY_HEIGHT=720
Environment=RELAY_GOP=15                 # 1s 一个关键帧（起流/切通道等待短）
Environment=RELAY_SLOW_IFACES=           # 空 = 不按网卡名一刀压档（4G 实测 8.5Mbps，见 §4）
```

## 4. 2026-11-19 这轮改动（平台出口钉死 4G）

| 文件 / 对象 | 改成了什么 | 原值 / 备份 | 回滚 |
| --- | --- | --- | --- |
| `/etc/NetworkManager/dispatcher.d/50-backpack-relay-route` | 换成 `PIN_IFACE=none`：不再给平台加 `/32`，任何网卡上线都把残留 `/32` 清掉 | 旧脚本已移到 `/root/dispatcher-backup/50-backpack-relay-route.bak-20261118113748` | `PIN_IFACE=wlp4s0` |
| `/opt/backpack-relay/relay_push.py` | 新版：新增 `_last_egress_iface` 缓存 + `apply_remote_profile()` 末尾的慢链路压档兜底 | 旧版只在历史 `.bak` 里 | `scp` 回旧版后重启 |
| `/etc/systemd/system/backpack-relay.service` | 加 `Environment=RELAY_SLOW_IFACES=`（4G 实测 8.5Mbps，不再一刀压到 320x180） | 改动前内容见本文件 §3 的 env 列表 | 注掉该行 + `daemon-reload` |
| 路由 | `ip route del 39.107.55.13/32`（平台改走默认路由 = 4G） | 原 `via 192.168.40.254 dev wlp4s0` | `ip route replace 39.107.55.13/32 via 192.168.40.254 dev wlp4s0` |
| 服务 | `systemctl restart backpack-relay` + `restart robodog-device-client` | — | 同样两条命令 |

平台侧（`39.107.55.13`，不在 `.246` 上）只做了**确认**，未改动：
`settings.video_relay_profile=light`、`settings.video_relay_auto_degrade=true`
（库：`/opt/hz/rust-admin/robodog/data/robodog.db`）。

## 4.1 2026-11-19 晚：Agent 降帧率 30 → 15fps

起因：平台中继看着「不流畅」。先量清楚再改——**问题不在中继的码率，在板端 CPU**
（改前 load average 3.96，四路 `h264_rkmpp` + 四路 MJPG 软解）。

关键发现：**四路 USB 相机 MJPG 只报 30.000fps 的离散帧间隔**，
`v4l2-ctl --list-formats-ext -d /dev/usbcam0` 里所有尺寸都只有 `Interval: Discrete 0.033s`。
所以 `CAPTURE_FPS=15` 会让 v4l2 直接 EINVAL、四路全黑，降帧率**只能在编码前丢帧**。

| 对象 | 改成什么 | 回滚 |
| --- | --- | --- |
| `backend/config.py` | 新增 `CAPTURE_OUT_FPS`（默认 0=不转换）/ `CAPTURE_NOUT_FPS` | `.bak-20261119-152702` |
| `backend/stream.py` | `-vf fps=$CAPTURE_OUT_FPS`（采集仍 30fps） | 同上 |
| `backend/relay.py` | dogcam720 的 `fps=` 改用 `CAPTURE_NOUT_FPS` | 同上 |
| `/etc/systemd/system/backpack-agent.service` | `Environment=CAPTURE_OUT_FPS=15` + `Environment=OSD_FPS=15` | `/root/backpack-agent.service.bak-20261119-152702` |

为什么值 15：中继 `RELAY_FPS=15`，源给 30 是「白解 30 帧、丢一半再编 15 帧」；
AI 抽帧是 `max(8, min(12, DETECT_FPS))` = **8fps**，15fps 源完全喂得动。
**别压到 8 以下**，否则抽帧与源帧率打架、漏检变多。

`CAPTURE_GOP`（新增，默认 = `CAPTURE_NOUT_FPS` = **1s** 一个关键帧）同样是这套参数的一部分：
录像（`record.py`）是 `-c copy`，只能从**本路的下一个关键帧**开始写，GOP 大就会「前置
先出画面、左前/右前晚 8~13s」，多路内容差 ~10s，`-t seconds` 也会录不满（2026-11-26 现场
「前置与左前/右前视频差 10s」就是这个）。只有确实要压码率时才在 unit 里调大
（`Environment=CAPTURE_GOP=30`），**别设 0 / 负数**（会按 1s 处理）。改完
`systemctl restart backpack-agent` 生效，复测：`ffprobe ... -show_entries packet=pts_time,flags`
看 K 帧间隔应 ≤1s。

改后实测：`ffprobe` 四路 `1280,720,15/1`；load average 3.96 → 2.6，CPU idle 73%。

```bash
# 验证
for c in cam0 cam1 cam2 cam3; do printf "%s: " $c; ffprobe -v error -select_streams v:0 \
  -show_entries stream=width,height,avg_frame_rate -of csv=p=0 rtsp://127.0.0.1:8554/$c; done
ps -eo args | grep '[v]4l2' | head -1   # 应能看到 -framerate 30 ... -vf fps=15
```

⚠️ 同一时间段 `dogcam` 那一路仍在降档（`极省流档 320x180@8 200k`，15:12 日志
`省流窗口到期但实测 190kbps（本档目标 500kbps）`）——**这条跟四路 USB 无关**：
dogcam 是 mediamtx 直拉本体 1080p60，relay 用软解拉到 320x180（单进程 70% CPU）。
要查它得看 4G 上行实测和 `RELAY_DECODER`（是否真用上了 `h264_rkmpp` 硬解）。

### 4.1.1 顺手治了「吃 70% CPU 的那条 ffmpeg」

先纠正一个现场常见误判：吃 70% CPU 的**不是中继**，是 **Agent 的 `relay.py`** ——
`dogcam_profile` 停在 `720p30`，于是 Agent 常驻一条 `本体 1080p60 → 720p` 重编码
（`dogcam720`），给 AI / 调试页用。软解 1080p60 一个核就没了。

| 方案（.246 实测） | 单核占用 |
| --- | --- |
| 现状：软解 1080p60 + swscale + 硬编 | **71%** |
| 加 `-c:v h264_rkmpp` 硬解（已改） | **23%**（线上实测） |
| 硬解 + `scale_rkrga`（RGA 硬缩放） | ❌ `Error reinitializing filters`，三种写法都失败 |
| 干脆切回 `1080p60` 档（不做这路转码） | 0%（但 AI/调试页 拿 1080p60） |

改动：`backend/relay.py` 新增 `_probe_decoder()`（探一次真解出 2 帧才用，失败退回软解），
`_build_cmd()` 在 `-i` 前插 `-c:v h264_rkmpp`，`/api/relay/status` 多一个 `decoder` 字段。
输出仍为 `1280x720@15`（`CAPTURE_NOUT_FPS`）。

🔴 **真正的隐患：CMA 只有 16MB，已经长期打满**。改前后两次 boot 都大量刷
`cma: cma_alloc: reserved: alloc failed, req-size: 8~16 pages, ret: -12`（本次 boot 45 条），
而且 **15:46:33 板子无任何关机日志硬重启**——时间点紧挨着一次 1080p60 解码压测。
也就是说 `scale_rkrga` 失败和那次重启大概率是同一件事：CMA 被打爆。
要根治（按侵入性排序）：切回 `1080p60` 档省掉一整套 1080p 解码/720p 编码的 CMA；
或给内核 cmdline 加 `cma=256M`（需改 boot args + 重启，现场窗口要做）；
或把 AI 不跑时的 `dogcam720` 改成按需启停。

观测命令：
```bash
journalctl -b | grep -c cma            # 期望个位数，几十条就是快满了
cat /proc/meminfo | grep Cma
curl -s localhost:8000/api/relay/status   # decoder 应为 h264_rkmpp
```

## 4.2 2026-11-19 晚：装 frpc，公网 `3006` → 本机 `22`

现场不在同一网段时这台机器完全失联，于是复用了公网那台已有的 `frps`
（`39.107.55.13:8090`，就是占着 3000 的那个）做一条反向隧道：

```
ssh -p 3006 root@39.107.55.13  →  frps  →  .246 的 frpc  →  127.0.0.1:22
```

- 板端：`/opt/frp/frpc`（frp **v0.68.0 aarch64**，与公网 `frps` 同版本）、
  `/etc/frp/frpc.toml`、`/etc/systemd/system/frpc.service`（`enable --now` + `Restart=always`）；
  仓库副本 `deploy/backpack-246-frpc/`（含 README 的安装/验证/回滚）
- 公网侧**没改动**：`frps.toml` 只有 `bindPort = 8090`，没有 `allowPorts`，
  远端端口默认放开；3006 在阿里云安全组里本来就通
- 隧道跑在 4G 上（`ip route get 39.107.55.13` → `enx…`，metric 100），
  Wi-Fi 掉了不影响；4G 重拨时 `loginFailExit = false` + `Restart=always` 自己重连
- ⚠️ `frps` **没有配 `auth.token`**（历史和现有客户端都这样），任何能连 8090 的人都能
  抢占远端端口；隧道里只走 key 登录，别传明文密码。要收紧得给 `frps.toml` 加
  `auth.token` 并同步所有客户端（会重启 frps，3000/3007 那条隧道会短暂断）
- 验证：公网 `ss -lntp | grep 3006` 有 `frps` 监听 + 任意外网机器
  `ssh -p 3006 root@39.107.55.13 'hostname'` → `ubuntu-arm64`

## 4.3 2026-11-20：Agent 目录迁到 `/opt/xjpt`

`/root/261113/backpack_dashboard` → **`/opt/xjpt/backpack_dashboard`**（`/opt` 与 `/root`
同一文件系统 `/dev/root`，`mv` 是瞬时的，不用拷 267M）。同批把更早搬过去的
`/opt/xjpt/camera`（`camera-init.service` 已经指它）也算在这一套里。

Agent 代码里**没有写死绝对路径**（`config.py` 全部以 `_HERE` 相对推导：`detect_jobs/`、
`detect_events.jsonl`、`rknn/models`、`rknn/code/code/build/yolov8_detector`），`start.sh`
也是 `dirname $0` 推导，所以这次只需要改 unit 和客户端配置：

| 文件 | 改动 |
| --- | --- |
| `/etc/systemd/system/backpack-agent.service` | `WorkingDirectory=` 与 `LD_LIBRARY_PATH=` 换成新路径（备份 `*.bak-20261120-151458`） |
| `/etc/robodog/client.toml` | 新增 `[ai] jobs_dir = "/opt/xjpt/backpack_dashboard/backend/detect_jobs"` 钉死存证目录（备份 `*.bak-20261120-151458`），否则客户端只能靠 `DEFAULT_JOBS_DIRS` 猜或等板端 `plan_hit.evidence` 反推 |
| `rknn/code/code/build/**` | `CMakeCache.txt` / `Makefile` 里的绝对路径 `sed` 成新路径（只影响以后重新编译 detector，编译产物本来靠 `LD_LIBRARY_PATH`） |
| `/root/261113/backpack_dashboard` | 一开始留了指向新目录的软链做兼容，**2026-11-20 15:30 已删**（见 §4.4 末尾：「软链已删」）；回滚就是把它 `mv` 回来 |

回滚：`systemctl stop backpack-agent` → `mv /opt/xjpt/backpack_dashboard /root/261113/backpack_dashboard`
→ 恢复 unit / `client.toml` 的 `.bak-20261120-151458` → `daemon-reload` + `restart`。

验证（都是实测过的）：`systemctl is-active backpack-agent`=active、`curl -s 127.0.0.1:8000/api/detect/status`
里 `bin`/`models_dir`/`events_file` 全指向 `/opt/xjpt/…` 且 `bin_exists:true`、
`rknn/code/code/build/yolov8_detector --help` 能跑（带 `LD_LIBRARY_PATH`）、四路 `cam0~cam3`
ffmpeg 推流在、客户端日志 `ai.jobs_dir = /opt/xjpt/backpack_dashboard/backend/detect_jobs`。

> ⚠️ 顺便踩到的：`agent.py` 不处理 SIGTERM，`systemctl stop/restart backpack-agent`
> **要等满 `TimeoutStopSec`（默认 90s）再 SIGKILL**（journal 里是 `State 'stop-sigterm' timed out.
> Killing.`），这次迁移的“停服务”就是这样过的。影响：重启一次视频断约 1.5 分钟。
> 想快就在 unit 里加 `TimeoutStopSec=10`（反正最后还是 SIGKILL），本次没改。

## 4.4 2026-11-20：硬件目录也收进 `/opt/xjpt`（`LED` / `led` / `lingsi` / `wenshidu`）

跟 Agent 同一批：厂商那四个硬件程序目录从 `/root` 搬到 `/opt/xjpt`，
搬的时候先留了软链，**当天 15:30 全部删掉**（见本节末「软链已删」）。

| 原路径 | 现路径 | 谁在用 |
| --- | --- | --- |
| `/root/lingsi/` | `/opt/xjpt/lingsi/` | `asr.service`（`WorkingDirectory` + `LD_LIBRARY_PATH` + `ExecStart` 原本就已经指 `/opt/xjpt/lingsi`，优先搬的；旧目录是一份**内容完全相同的拷贝**，已改名为 `/root/lingsi.bak-20261120-152530`）|
| `/root/led/` | `/opt/xjpt/led/` | Agent 「LED 闪烁」（`config.py` 的 `LED_TEST_BIN`）+ `led_blue.service` 的 `ExecStart` |
| `/root/wenshidu/` | `/opt/xjpt/wenshidu/` | Agent `/api/temp`（`config.py` 的 `SHT4X_APP`）+ 两个厂商自检脚本 |
| `/root/LED/` | `/opt/xjpt/LED/` | 没人引用（厂商 `light_service`/`light_client` 源码与二进制），纯粹跟着搬 |

需要改引用的文件（均已备份 `*.bak-20261120-152530`）：

| 文件 | 改动 |
| --- | --- |
| `/etc/systemd/system/led_blue.service` | `ExecStart=/opt/xjpt/led/test_rgbrun`（已被 `alarmlight.service` 取代，留在盘上备查） |
| `/root/yd_test_v4.0.sh` | 厂商总自检脚本，11 处 `/root/led/`、`/root/wenshidu/` 全改成 `/opt/xjpt/…` |
| `/opt/xjpt/lingsi/device_selfcheck.sh` | 2 处 `/root/wenshidu/sht4x_app` → `/opt/xjpt/wenshidu/sht4x_app` |
| `/opt/xjpt/backpack_dashboard/backend/config.py` | `SHT4X_APP` / `LED_TEST_BIN` / `LINGS_PLAY_WAV` 三个默认值（仓库 `business/backpack_dashboard/backend/config.py` 同步改，两边 md5 一致）|

`asr.service` 本来就已经指向 `/opt/xjpt/lingsi`，**不用重启**（`ps` 里 `asr_usb_record`
一直跑在 `/opt/xjpt/lingsi/asr_usb_record`）；Agent 换了 `config.py` 所以要重启（这一轮
stop 又等了 90s 才 SIGKILL，见 §4.3 尾注）。

验证（实测）：`/opt/xjpt/wenshidu/sht4x_app` → `Temperature: 28.88 °C…`、`/api/temp` 同值；
`timeout 2 /opt/xjpt/led/test_rgbrun` 正常跑（`ldd` 无缺失）、`/api/asr` → `active`、
`/api/lingsi` → `asr_running:true`；`grep -rI '/root/\(LED\|led\|lingsi\|wenshidu\)'`
除备份文件外无残留（`/root/261117/…` 是另一份历史快照，不算）。

> 顺带发现：`LINGS_PLAY_WAV`（默认 `/opt/xjpt/lingsi/call.wav`）在 `telemetry.py` 里
> **只 import 未使用**，而且那个 `call.wav` 目录里从来没有（只有 `tencent_test.pcm`）——
> 死配置，改路径只是为了不留旧路径。

### 软链已删（2026-11-20 15:30）

两个迁移（§4.3 / §4.4）最初都留了 `/root/…` 旧路径软链做过渡，当天就删了：

```
/root/261113/backpack_dashboard  /root/LED  /root/led  /root/lingsi  /root/wenshidu   ← 均已 rm
```

删前确认过没人再依赖旧路径：

- 板端 `grep -rIl '/root/\(261113\|LED\|led\|lingsi\|wenshidu\)'`（`/etc`、`/usr/local`、
  `/opt/{xjpt/camera,backpack-relay,site-console}`、`/root`）只剩 `*.bak-*` 与
  `/etc/robodog/client.toml` 里**一句注释**，没有活引用；
- 厂商 `yd_test_v4.0.sh` / `device_selfcheck.sh` 已改成 `/opt/xjpt/…`；
- 客户端不再靠候选路径猜：`[ai] jobs_dir` 钉死在 `/opt/xjpt/…`，而且当天把
  aarch64 客户端重新编了（`DEFAULT_JOBS_DIRS` 多了 `/opt/xjpt/…` 这一项）并装上：

```bash
cd business/client && ./deploy/build-aarch64.sh        # GLIBC_2.34 ≤ 目标机 2.35
scp target/aarch64-unknown-linux-gnu/release/robodog-device-client \
  root@192.168.41.246:/tmp/robodog-device-client.new   # 直接覆盖会 ETXTBSY，先传 /tmp
# 板上：install -m 0755 /tmp/robodog-device-client.new /opt/robodog/client/robodog-device-client
#       systemctl restart robodog-device-client
#       旧二进制备份：robodog-device-client.bak-20261120-153044（md5 f6905d4a…→ 新 33c6fd2c…）
```

删完复测：6 个 unit 全 active（`backpack-agent`/`asr`/`backpack-relay`/`robodog-device-client`/
`site-console`/`camera-init`）、`/api/temp` 仍读到 `28.9 °C`（走 `/opt/xjpt/wenshidu`）、
`ls -ld /root/{LED,led,lingsi,wenshidu}` 全部 `No such file`。
> 若真要回滚到旧路径，需要**手动** `ln -s /opt/xjpt/<名字> /root/<名字>` 或改回引用——
> 软链已经不在了。

## 4.5 2026-11-25：LED 灯带改由 systemd 管（`alarmlight.service`）

以前 Agent 自己 `Popen(/opt/xjpt/led/test_rgbrun)`，关灯 = 按进程组 `SIGTERM`。两个坑：

1. **关灯不灭**：`test_rgbrun` 只在 SIGINT 里写「全 0 + reset」，SIGTERM 是默认终止 ——
   进程没了，72 颗灯珠停在最后一帧亮着；
2. **孤儿进程**：`Popen(..., start_new_session=True)` 的子进程不会随 Agent 退出，
   `systemctl restart backpack-agent` 后它继续抢 SPI，再开灯就是两个写者。

所以板端新增 `alarmlight.service`（`ExecStart=/opt/xjpt/led/alarmlight`，`alarmlight.c`
由厂商 `test_blue_red.c` 改的：红蓝 100ms 爆闪 + **SIGINT/SIGTERM/SIGHUP/SIGQUIT
都会先熄灯再退出**），unit 里再配 `KillSignal=SIGINT` / `KillMode=process` /
`TimeoutStopSec=10`。Agent 改成：

```bash
systemctl start alarmlight    # 开（幂等，已在跑是空操作）
systemctl stop  alarmlight    # 关（SIGINT → 程序先写全 0 + reset 再退）
systemctl is-active alarmlight # /api/lights 的 led / led_service_state 就是问它
```

部署（仓库 → 板端）：

```bash
# 1) unit（仓库 deploy/backpack-alarmlight.service 与板端 /etc/systemd/system/alarmlight.service 同内容）
scp deploy/backpack-alarmlight.service root@192.168.41.246:/etc/systemd/system/alarmlight.service
ssh root@192.168.41.246 'systemctl daemon-reload'
# 2) Agent 代码（control.py + config.py；⚠️ agent 不处理 SIGTERM，restart 要等 90s，视频断 1.5min）
rsync -av business/backpack_dashboard/backend/{control.py,config.py} \
  root@192.168.41.246:/opt/xjpt/backpack_dashboard/backend/
ssh root@192.168.41.246 'systemctl restart backpack-agent'
# 3) 验证
ssh root@192.168.41.246 'curl -s 127.0.0.1:8000/api/lights | python3 -m json.tool'   # led_control=systemd
curl -s -XPOST 127.0.0.1:8000/api/led/blink                                       # 灯红蓝爆闪
systemctl is-active alarmlight                                                     # active
curl -s -XPOST 127.0.0.1:8000/api/lights/off -H 'Content-Type: application/json' -d '{"reason":"manual"}'
systemctl is-active alarmlight; pgrep -af 'test_rgbrun|alarmlight'                  # inactive，无进程
```

⚠️ **不要 `systemctl enable alarmlight`**：灯由 Agent 按需 start，enable 等于一上电就一直爆闪。
`led_blue.service` 保留在盘上（已 disabled），它跑的是老 `test_rgbrun`，别再启。
升级后第一次开关灯时，Agent 会自动 `pkill -f /opt/xjpt/led/test_rgbrun` 清掉
老版本留下的孤儿进程（只按完整路径匹配）；现场也可手动清。

## 4.6 2026-11-26 晚：四路推流加关键帧间隔（1s），修「前置与左前/右前录像差 10s」

**起因**：现场反馈航点 / 航段录像里「前置摄像头与背包左前、右前的内容差 ~10s」。
根因不在起录时序（四路是同一时刻 `Popen` 的）：录像走 `-c copy`，ffmpeg 默认丢掉
首个关键帧之前的包，所以每个 mp4 都从**那一路自己的下一帧关键帧**开始写；而
`stream.py` 的四路推流**从来没设过 `-g`**，走编码器默认 keyint 250 → 15fps 下
**16.66s** 一个关键帧（改前实测：cam1 的 K 帧在 5.08s / 21.75s / 38.42s），
`dogcam` 那边 relay 是 1s 一个 → 两路内容起点差 8~13s，`-t seconds` 的窗口还被吃掉一截。

| 对象 | 改成什么 | 回滚 |
| --- | --- | --- |
| `backend/config.py` | 新增 `CAPTURE_GOP`（默认 = `CAPTURE_NOUT_FPS` = 1s） | `config.py.bak-20261126-193811` |
| `backend/stream.py` | 四路 `-c:v … -b:v 2000k` 后面加 `-g str(CAPTURE_GOP)` | `stream.py.bak-20261126-193811` |
| `backend/relay.py` | `-g 30`（配 `CAPTURE_OUT_FPS=15` 其实是 2s）改成 `-g str(CAPTURE_GOP)` | 同名 `.bak-20261126-193811` |
| `backend/tools/record_selftest.py` | 新增「四路推流带 `-g`」/「relay 关键帧间隔与四路一致」；两条真 ffmpeg 用例不再写死 libx264（板端只有 rkmpp）；「每路各拉各的流」改按 `stream_of()` 比（720p30 档位下 `dogcam`→`dogcam720`） | 同上 |

生效：`systemctl restart backpack-agent`（会重启 stream / relay / 相机流，视频断 ~1.5min；
`agent.py` 不处理 SIGTERM）。实测（2026-11-26 19:46，同一时刻起录、都配 15s）：

```
改前（K 帧 16.66s）：cam0 14.8s / cam1 15.0s / dogcam 13.6s        ← relay 还是 -g 30（2s）
改后（K 帧  1.00s）：cam0 14.9s / cam1 14.7s / dogcam 14.6s        ← 差 ≤0.3s
```

日志可验：`journalctl -u backpack-agent | grep 'gop'` → `fps [15:1:fix] … gop 15`；
中继进程 `pgrep -af dogcam720` → `-g 15`；K 帧间隔见 §4.6 开头那条 `ffmpeg -skip_frame nokey`。

## 4.7 2026-11-26 晚：空壳 mp4（一帧都没录到）不再当录像回传

**起因**：现场反馈「航点 1 配了狗头 + 左前录像 5s，狗头只有 3s，另一路干脆没有」。
翻 `TK-1126-20`（17:44:56 起录，路线里那条动作实际配的是 `dogcam` + `cam1`（右前）5s）：

| 相机 | 文件 | 大小 | 边车 `durationSec` |
| --- | --- | --- | --- |
| dogcam | `pt0-dogcam-20261126-174456.mp4` | 804 KB | 3.1s（= 5s 减去等 relay 2s 关键帧） |
| cam1 | `pt0-cam1-20261126-174456.mp4` | **293 B** | 5.3s（**墙钟**，不是画面） |

293 B 那个只有 `ftyp` + 空 `moov`（一帧都没有）：当时 `stream.py` 还没 `-g`（keyint 250 →
16.7s 一个关键帧），5s 窗口里等不到 I 帧。真因已在 §4.6 修掉，但**空壳本身被当成
正常录像**这件事是个独立缺陷——`_finalize` 读不到 `mvhd` 就退回墙钟时长，回传到平台
就是一段「进度条 5.3s 但打不开」的假视频，还会把真凶掩掉。

| 对象 | 改成什么 | 备份 |
| --- | --- | --- |
| `backend/record.py` | 新增 `_is_empty_capture()`（体积 `< 4KB` **且** 读不出 `mvhd`）+ `_MIN_PLAYABLE_BYTES`；`_finalize` 把空壳删掉、不写边车、不进 `list`，日志写「窗口内没有关键帧」；`stop` 回执多一个 `discarded:[{camera,name,size,windowSec}]` | `record.py.bak-20261126-195310` |
| `backend/tools/record_selftest.py` | 假 ffmpeg 改成写带 `mvhd` 的真 mp4（同时钉住「小体积但有 `mvhd` 不许误删」），新增「空壳 mp4」4 条 | `tools/record_selftest.py.bak-20261126-195310` |
| `robodog-device-client` | `stop` 回执里的 `discarded` 写一行 warn（哪一路没画面、为什么） | `robodog-device-client.bak-20261126-1954xx`（`md5 b658a487…`，GLIBC_2.34） |

实测（2026-11-26 19:54，板端当前代码）：

```
# 现场那三个文件直接用新口径判
现场空壳(293B)      size=293     mvhd=None  empty=True     ← 会被丢掉
现场正常(804KB/3.1s) size=804416  mvhd=3.134 empty=False
现场航段(8MB)       size=8184115  mvhd=32.734 empty=False
# 同一时刻起录、配 5s：dogcam 5.0s / cam0 4.4s，stop 回执 discarded=[]
```

回归：`python3 backend/tools/record_selftest.py`（板端 ok，只有「造不出空 edit」那条 skip）、
`cargo test record::`。回滚：把上表两个 `.bak` 拷回去 + `systemctl restart backpack-agent`
（客户端回滚后 `discarded` 只烂在回执里，不影响任何行为）。

## 4.8 2026-11-26 晚：公网只留 https（3008 关闭）→ 设备改走 `wss://…:3443` + 钉证书

**起因**：现场把业务平台的公网明文端口 `3008` 关了，只开 <https://39.107.55.13:3443>。
结果板子从 **18:05:36** 起在平台上一直`离线`（`devices.last_heartbeat` 不再更新），
客户端日志一直是：

```
WARN 业务连接断开 (IO error: Connection timed out (os error 110))，1s 后原地重连
INFO 正在连接业务服务: ws://39.107.55.13:3008/ws/device
```

平台侧一切正常（`robodog-ops-server` 在 `0.0.0.0:3008` 监听、本机 `curl 127.0.0.1:3008`
= 200、iptables 无拦截）——**只是安全组把 3008 关了**。

| 对象 | 改成什么 | 备份 |
| --- | --- | --- |
| `business/client/src/core/tls.rs`（新增） | `server.tls_ca` 读 PEM → **钉死那张证书**（逐字节比）+ `WebPkiServerVerifier` 标准链兑底；同一份 `rustls::ClientConfig` 同时给设备 WS（`connect_async_tls_with_config` + `Connector::Rustls`）和回传 HTTP（`reqwest::ClientBuilder::use_preconfigured_tls`） | — |
| `business/client/src/core/config.rs` | 新增 `[server] tls_ca` / `ROBODOG_SERVER_TLS_CA`；`--print-config` 多一行 `server.tls_ca` | — |
| `record.rs` / `photo.rs` / `media_sync.rs` / `mapupload.rs` | 平台侧 HTTP 客户端一律走 `tls::http_builder()`（本地 Agent 客户端不动） | — |
| `/etc/robodog/client.toml` | `url = "wss://39.107.55.13:3443"` + `tls_ca = "/etc/robodog/platform.crt"` | `client.toml.bak-20261126-200513` |
| `/etc/robodog/platform.crt` | 平台 `/opt/hz/rust-admin/tls/server.crt` 原样拷过去（`sha256 14:0C:3B:74…`，与 3443 实际出示的那张指纹一致，别拷错） | — |
| `/opt/robodog/client/robodog-device-client` | 新二进制（`md5 b77c5957…`）；**先传 `/tmp` 再 `install`**（直接覆盖会 ETXTBSY） | `robodog-device-client.bak-20261126-2006xx` |

⚠️ **坑：那张证书不能当普通根用**。平台的 `server.crt` 是**同一张证书既当 CA 又当
leaf**（`basicConstraints=critical,CA:TRUE` + `subjectAltName=IP:39.107.55.13` +
`serverAuth`）。把它塞进 `RootCertStore` 后握手报：

```
IO error: invalid peer certificate: Other(OtherError(CaUsedAsEndEntity))
```

所以不能只 `add_root_certificate`：现在做的是**证书钉死**（出示的证书与
`server.tls_ca` 里那张逐字节相同就放行），同时保留 webpki 根 + 标准链校验。
⛔ 也别用 `danger_accept_invalid_certs` / 「跳过校验」：设备令牌就走这条 WS。
回归：`cargo test tls::`（含 `ca_used_as_end_entity_is_accepted_only_when_pinned`）。

另外：`wss://` 之后 `resolve_api_base()` 推出 `https://39.107.55.13:3443`，回传录像 /
同步媒体 / 照片 / 地图上传全走 https，所以**这四处**的 reqwest 客户端必须共享同一份
信任库（`tls::http_builder()`），否则就会出现「WS 连上了但回传 500 / 一直重试」。

同一次改动还带上了两个「跟着 3008 一起断」的东西（同一个根因：平台地址写死在
`http://…:3008`）：

| 对象 | 改成什么 | 备份 |
| --- | --- | --- |
| `deploy/backpack-relay/relay_push.py` | 新增 `RELAY_PLATFORM_CA`：`wss://` 时用 `ssl.create_default_context(cafile=…)` 钉住自签证书（Python 的 ssl 不受 webpki 那套 `CA:TRUE` 限制，`cafile` 就够）；`RELAY_PLATFORM` 默认改 `https://…:3443` | 板端 `relay_push.py.bak-20261126-2008xx` |
| `/etc/systemd/system/backpack-relay.service` | `RELAY_PLATFORM=https://39.107.55.13:3443` + `RELAY_PLATFORM_CA=/etc/robodog/platform.crt`（仓库 unit 同步） | `backpack-relay.service.bak-20261126-2008xx` |
| `/etc/systemd/system/site-console.service` | `CONSOLE_API_BASE=https://39.107.55.13:3443/api`（现场看板原来反代 `:3008/api`），`videoWsBase` 随之变 `wss://…:3443` | `site-console.service.bak-20261126-2009xx` |

⚠️ 现场看板（板端 `:8080`）改成 https 之后，**浏览器首次要先把
<https://39.107.55.13:3443> 打开并接受自签证书**，否则看板里的 fetch 全部失败（浏览器
不信任证书，跟服务端配置无关）。

实测（2026-11-26 20:06 ~ 20:09）：

```
INFO 平台证书已钉为信任根: /etc/robodog/platform.crt
INFO 正在连接业务服务: wss://39.107.55.13:3443/ws/device
INFO 设备注册成功: 0202222672400230（园区 12）
# 平台库：status=在线待命  last_heartbeat 20:07:09  body_online=1
# 板端 curl --cacert /etc/robodog/platform.crt https://39.107.55.13:3443/api/health → 200
# 中继：平台下发中继档位 / 平台有观看者，开始拉流 / 起流 2.5s 后出首帧（wss 控制信道通）
```

回滚：`client.toml.bak-*` 拷回去 + 旧二进制 + `systemctl restart robodog-device-client`
（前提是 3008 重新开）。平台换证书（重新生成 `tls/server.crt`）后要重新拷一次到板上，
否则启动直接报「读不到 / 令牌不匹配」级别的错误（这是故意的，比默默连不上好查）。

## 4.9 2026-11-30 上午：设备客户端只切一次导航模式（修「定位后位姿又被重置」）

现场反馈：每次下发任务，**5 s 内定位准确一次 → 1~2 s 后位姿飘走 → 再过半分钟才重新收敛、
狗开始动**。根因在设备客户端：`handlers/task.rs` 已在定位守卫**之前**切过一次导航模式
（`1302 cmd=62`），而 `run_patrol` 在 `4030` 收敛之后又补了一发——切模式会把已收敛的定位
上下文重置，于是白做一次全量重定位（30 s 上下）。顺带把「定位失效」看门狗在起步阶段
（`patrol.localizing` 等）的 30 s 计时也去掉了，免得卡在边界上把刚收敛的任务判异常。

| 对象 | 改成什么 | 备份 |
| --- | --- | --- |
| `business/client/src/zhpro/route.rs` | `run_patrol` 不再补 `1302 cmd=62`，只补幂等 `1204`（`ensure_control`）；切模式挪进 `13897` 重试分支；`in_patrol_start_stage()` 让起步阶段不算定位失效 | — |
| `business/client/src/maps/mod.rs` / `handlers/command.rs` | 「下发地图」「重新定位」改成**先切模式 → 再 4030**（原来是反的） | — |
| `/opt/robodog/client/robodog-device-client` | 新二进制（`md5 523ff6d5…`，上一版 `495ec6e9…`，2026-11-30 10:53）；**先传 `/tmp` 再 `install`**（直接覆盖会 ETXTBSY） | `robodog-device-client.bak-20261130-1134` |

发版方式：`business/client/deploy/build-aarch64.sh`（cargo-zigbuild，GLIBC 2.35）→
`scp -P 3006` 走 frpc 隧道到 `/tmp` → `install -m 0755` → `systemctl restart`。

实测（11:34）：`握手成功 client_id=2` → `本体连接就绪` → `wss://39.107.55.13:3443` →
`设备注册成功: 0202222672400230（园区 13）`，`sdk_node=true`、急停已解除，无 ERROR/panic。

下次下发时验证点：日志里一轮只应出现**一句**「已切导航模式（控制权已持有，1302 cmd=62）」，
且它在 `4030 载图定位` 之前；`4030` 之后到 `5000 kind=4` 之间不应再有切模式。

回滚：`install -m 0755 /opt/robodog/client/robodog-device-client.bak-20261130-1134
/opt/robodog/client/robodog-device-client && systemctl restart robodog-device-client`。

## 4.10 2026-11-30 傍晚：设备客户端「起步看门狗」（任务受理了却不动底盘）

现场反馈：平台派单后**定位已经准确、手柄也能看到任务地图**，但狗不开始执行，尾巴灯是**蓝的**
（= 普通遥控模式、不是 SDK 任务色）；此时在平台上点一次「暂停」再点「继续」，立刻变绿运动。

判读：`5000 kind=4` 已被受理（`5001` 回了 `task_id`）、`4030` 载图定位也成功了，卡的是**本体没把
这条任务接上**——`5009` 里要么根本没有它，要么 `lifecycle/stage` 停在
`pending` / `patrol.preparing` / `patrol.localizing` / `patrol.capturing_origin`，底盘一次都没被驱动
（与 `pump` 里「`pending_task` 期间底盘未驱动、尾巴灯非任务色」同一判据）。人工「暂停 → 继续」
之所以好使，是 `5006` 会让本体重新驱动当前任务（若平台当时 `robot_task_id` 为空，那次「继续」
按 `!resumable` 走的是**整条重新下发**，还会补发一发 `1302 cmd=62` 切导航模式）。

客户端改法（把人工解法自动化 + 不再无声挂住）：

| 对象 | 改成什么 | 备份 |
| --- | --- | --- |
| `business/client/src/zhpro/route.rs` | `create_patrol_task` 加起步看门狗：`5000` 受理后 `START_STALL_GRACE`（60 s）还没驱动底盘、且本体**不在**重定位（`loc=121` / 状态不新鲜）时，自动补一对 `5004 → 5006`（一条任务只补一次）；`START_STALL_TIMEOUT`（150 s）仍不动则返回带 `5009 lifecycle/stage` + `task_state` + `loc` 的结论。补过之后 `PENDING_TIMEOUT` 不再抢在前面判死 | — |
| `business/client/src/body/mock_body.rs` | 假本体新增 `MockOptions::stall_patrol` / `start_stalled_patrol()`，复刻该症状（受理后停在 `pending` + `patrol.preparing`，收到 `5006` 才起步） | — |
| `/opt/robodog/client/robodog-device-client` | 新二进制（`md5 4c5cf922…`，上一版 `523ff6d5…`）；**先传 `/tmp` 再 `install`**（直接覆盖会 ETXTBSY） | `robodog-device-client.bak-20261130-1719` |

发版方式：`business/client/deploy/build-aarch64.sh`（cargo-zigbuild，GLIBC 2.35）→
`scp -P 3006` 走 frpc 隧道到 `/tmp` → `install -m 0755` → `systemctl restart`。

实测（17:19 用一键脚本：`--dry` 确认在线 → 备份 → 上传 → 安装 → 重启）：
`本体连接就绪: client_id=4` → `正在连接业务服务: wss://39.107.55.13:3443/ws/device` →
`设备注册成功: 0202222672400230（园区 13）`、`sdk_node=true`、`急停已解除`、`ctrl_source=1`，
近 15 分钟无 WARN/ERROR；板上 `grep -ac 起步卡住 <bin>` = 4，确认跑的是新包。

下次派单时的验证点：

- 正常一轮：`巡检任务已受理: …` → `5009 … stage=patrol.navigating`，**不应**出现「起步卡住」；
- 复现老问题时：60 s 出现 `巡检任务 … 已受理 60s 但本体一直没驱动底盘（5009 lifecycle=… stage=…）
  → 自动补一次「暂停 / 恢复」` + `起步卡住：已发 5006 恢复 …`，灯应变绿起步；
- 150 s 仍不动：平台收到「本体受理了巡检任务但 150s 都没开始执行（… stage=… task_state=…
  loc=…）」——**这条日志就是钉真根因的证据**（候选：停在普通遥控模式 / 导航能力被其它任务
  占着 / 遥控器抢权）。

⚠️ 派单前本体必须**站立**：本次重启后 1315 报 `lie_down`，门禁会以「本体当前为卧倒姿态，
请先点「站立」再执行」直接拒单（与本改动无关）。

回滚：`install -m 0755 /opt/robodog/client/robodog-device-client.bak-20261130-1719
/opt/robodog/client/robodog-device-client && systemctl restart robodog-device-client`。

## 4.11 2026-12-01 下午：13897 重试不再重置刚收敛的定位（修「准过一次 → 飘走 → 过半分钟」）

现场反馈仍然是「每次下发后 5 s 内定位准过一次 → 1~2 s 后飘走 → 再过半分钟才动」。
这次板端 `journalctl -u robodog-device-client` 的「定位状态」时间线把链路钉死了（`TK-1201-24`）：

```text
11:45:46.345  已切导航模式（1302 cmd=62）            # 派单链路第一发
11:46:05.649  定位状态 121 → 100 / 定位已就绪          # 4030 收敛（冷启动，用了 19 s）
11:46:06.151  5001 code=13897 capability busy        # 本体刚收尾，能力还没释放
11:46:11.152  已切导航模式（1302 cmd=62）            # ← 13897 重试分支补的第二发
11:46:11.654  5000 → 5001 ok，任务受理
11:46:12.649  定位状态 100 → 0（本体阶段 patrol.preparing）  # cmd=62 生效，定位被重置
11:46:31.651  定位状态 121 → 100                     # 白做一次 18 s 全量重定位
11:46:33.354  patrol.capturing_origin → 前往航点      # 狗这时才动
```

根因：11-30 把 `1302 cmd=62` 从 `run_patrol` 主流程挪进 `13897` 重试分支，以为「任务已经失败，
重置定位不亏」；但这次 13897 只是瞬时忙，**重试是成功的**，而 cmd=62 发在 `4030` 收敛之后，
把刚拿到的 `100` 又清掉了。

| 对象 | 改成什么 | 备份 |
| --- | --- | --- |
| `business/client/src/zhpro/route.rs` | `13897` 的**第 1 次**重试只补 `1204`（`ensure_control`），**不切导航模式**；连续 2 次以上才 `enter_navigation_mode`（保留「本体停在通用模式」的兜底） | — |
| `business/client/src/body/mock_body.rs` | `MockOptions::busy_patrol_creates` + `start_busy_patrol_once()`，让假本体开头拒一次 `5000 kind=4` | — |
| `business/client` 回归 | `zhpro::route::tests::capability_busy_retry_does_not_reset_localization`（断言 `4030` 之后不再出现 `1302:62`，且 `5000:4` 至少两次） | — |
| `/opt/robodog/client/robodog-device-client` | 新二进制（`md5 4181fd59194d056e9fa94c975d58d8b3`，上一版 `4c5cf922910f31146c8dc7eb44eee828`）；**先传 `/tmp` 再 `install`** | `robodog-device-client.bak-20261201-1447` |

发版方式：`business/client/deploy/build-aarch64.sh`（cargo-zigbuild，GLIBC 2.35）→
`scp -P 3006` 走 frpc 隧道到 `/tmp` → `install -m 0755` → `systemctl restart robodog-device-client`。

实测（14:47）：`握手成功 client_id=3` → `本体连接就绪` → `wss://39.107.55.13:3443` →
`设备注册成功: 0202222672400230（园区 13）`，`sdk_node=true`、急停已解除、`ctrl_source=1`，
平台 `在线待命` / `body_online=1`，近 2 分钟无 ERROR/panic；板上
`grep -ac "只补控制权，不切导航模式"` = 1，确认跑的是新包。

下次派单的验证点：

- 一轮只应有**一句** `已切导航模式`；
- 若 `5000` 再回 13897，日志应出现 `本体能力忙（13897）第 1 次重试：只补控制权，不切导航模式`
  且**不**应再出现 `定位状态 100 → 0`；第二次仍 busy 才会切模式；
- 正常一轮应为 `定位已就绪 → 5000 → patrol.preparing → capturing_origin`，中间不再有
  `100 → 0 → 120 → 121` 的重置段。

回滚：`install -m 0755 /opt/robodog/client/robodog-device-client.bak-20261201-1447
/opt/robodog/client/robodog-device-client && systemctl restart robodog-device-client`。

## 4.12 2026-12-01 19:00：航点红外测温上线（服务端 + 板端 Agent + 设备客户端）

新功能：路线动作「红外测温」——到点由板端读热成像模组的区域温度，超阈值上报平台
（告警中心 + 企业微信 + 自动建单），阈值是**数字输入框**（`thermalThreshold`，℃）。
链路口径与排查见 `business/docs/waypoint-thermal.md`。

### 线上服务端（中台 + 业务平台）

`./deploy/external-hz/push.sh`（全量：前端 + musl 静态二进制）→ 19:00 完成。

| 对象 | 改成什么 | 备份 |
| --- | --- | --- |
| `/opt/hz/rust-admin/robodog/robodog-ops-server` | 新二进制 `md5 5b1e19bd…`（上一版 `f409cde3…`）；含 `gateway/thermal.rs`（`AL-THERM-` 告警码） | 二进制无备份（可重新发布） |
| `/opt/hz/rust-admin/robodog/web/` | 新控制台产物（`routes-fnQRGdUh.js` 里可查到 `thermalThreshold`） | `--delete` 同步，无备份 |
| `/opt/hz/rust-admin/robodog/server.toml`、`zentai/config/config.toml` | 版本未变（安装脚本照例备份） | `*.bak.20261201185441` |
| `/opt/hz/rust-admin/zentai/x-rust` | **未变**（中台这次没有改动） | — |

### 板端 `.246`（Agent + 设备客户端）

| 对象 | 改成什么 | 备份 |
| --- | --- | --- |
| `/opt/xjpt/backpack_dashboard/backend/thermal.py` | 新增 → 19:26 更新为 `md5 86e6a449…`：调模组 `GET /setting/zoneTempInfo`（兼容 `fullscreen_max` 与 `full_temp.max` 两种固件、区域 id 0 基/1 基），阈值 >150℃ 自动切高量程 | 新文件 |
| `/opt/xjpt/backpack_dashboard/backend/agent.py` | `md5 5c1af3c4…`：`import thermal` + `GET /api/thermal/status` + `POST /api/thermal/measure` | `agent.py.bak-20261201-1857` |
| `/opt/xjpt/backpack_dashboard/backend/config.py` | `md5 960ac46b…` → 19:22 更正为 `17431460…`：`THERMAL_*` 段，模组地址改为现场实际 `192.168.234.201` | `config.py.bak-20261201-1857` / `.bak-20261201-1922` |
| `/opt/xjpt/backpack_dashboard/backend/tools/thermal_selftest.py` | 新增（现场无硬件也能自检：`python3 tools/thermal_selftest.py`） | 新文件 |
| `/opt/robodog/client/robodog-device-client` | 新二进制 `md5 4ed8e48d…`（上一版 `948e87e5…`）：到点测温 + 上报 `event(thermal)`；启动日志多一行「航点红外测温已启用」 | `robodog-device-client.bak-20261201-1900` |

⚠️ **这次没有整目录 `rsync backend/`**：板上的 `agent.py` 里有仓库里当时还没有的
`POST /api/led/off`（手动熄 LED，只关爆闪不碰补光灯）。做法是把仓库改动**增量补丁**到
板上那份文件，并把该端点**补进仓库**（`business/backpack_dashboard/backend/agent.py`
→ `control.led_off()`），现在两边 `agent.py` / `config.py` / `thermal.py` 的 md5 完全一致，
下次可以直接 rsync。

### 验证

- 19:22 定位到模组实际地址：狗体网段 **`192.168.234.201`**（厂商文档示例的
  `192.168.2.254` 在本网段不可达）。`thermal.py` 补了对这台固件的解析
  （`full_temp.max/min` + `zones[{id,max,min}]`，区域 id 从 1 开始），板端实测：
  - 全屏最高温：`{"ok":true,"temperature":16.8,"over":false,...}`
  - 区域 1（阈值 5℃）：`{"ok":true,"temperature":16.5,"over":true,"minTemperature":7.5}`
  - 不存在的区域 2：`{"ok":false,"error":"热成像上没有第 2 个测温区域…"}`
  - 阈值 >150℃ 的自动切高量程逻辑照旧（本次未触发，现场温升远低于 150℃）
  - 板端 `python3 backend/tools/thermal_selftest.py` 全过（含这台固件的口径）
- 原有接口回归：`/api/photo/status`、`/api/lights`、`/api/led/off`、`/api/detect/status` 全部 200。
- 客户端：`航点红外测温已启用：板端 Agent = http://127.0.0.1:8000` →
  `设备注册成功: 0202222672400230（园区 13）`，4013 / 1315 正常，无 ERROR/panic。
- 现场观察（**不是本次引入**）：17:54 开机起 USB 总线只枚举到 **1 台**摄像头
  （`usbcam3`，`dmesg` 里 `Found UVC` 只有 1 次、18:50 之后没有 USB 事件），
  `cam0`~`cam2` 没有设备节点；relay 仍会为这 3 路连平台房间，所以平台日志里的
  「cam0/1/2 attached」**不代表有画面**。需要现场检查 USB 相机供电 / 线缆。

### 回滚

```bash
# 板端 Agent
cd /opt/xjpt/backpack_dashboard/backend
install -m 0644 agent.py.bak-20261201-1857 agent.py
install -m 0644 config.py.bak-20261201-1857 config.py
rm -f thermal.py && systemctl restart backpack-agent

# 设备客户端
install -m 0755 /opt/robodog/client/robodog-device-client.bak-20261201-1900 \
  /opt/robodog/client/robodog-device-client && systemctl restart robodog-device-client

# 线上服务端：重新跑一次 ./deploy/external-hz/push.sh（用回滚后的仓库）
```

## 4.13 2026-12-02 上午：下发链路提速（业务平台 + 设备客户端）

现场诉求：**「平台点开始执行 → 狗真正开始动」太慢**。逐段排查后把「定位」从派单关键路径上
挪走，并干掉链路上所有「为等一帧 5009 空转」。

| 对象 | 改成什么 |
| --- | --- |
| `business/client` | ① **载图留痕**（`task/body_map_state.rs` + `RobotState::set_active_map/seed_active_map`）：`(boot_id, 确认载入的图, 目标图)` 落 `/var/lib/robodog/state.json`，客户端重启后 `boot_id` 未变 + 定位 100 + 图还在 4013 里就直接认回，不再白做一次 10~30s 全量重定位；② **定位看门狗**（`body/locate_watch.rs`）：启动 8s 后启动自检、之后每 15s 巡检，定位持续不健康（10s；`120/121` 给 90s）就按目标图自动载图定位，失败 `20/40/80…`（封顶 600s）退避；任务 / 建图 / 派单期间与遥控器接管时一律旁观；③ 三处「等一帧 5009」改成用缓存快照（`RobotState::status_fresh`，3s 窗口）；④ 取消上一轮不再硬睡 2s，改成「等本体 idle，最多 2s」；⑤ `1204` 先查标志再睡；⑥ `task_dispatch` 后台化（`handlers::dispatch_gate`）+ 下发途中的取消不丢（`cancel_while_dispatched`）；⑦ 耗时日志（`机器人地图就绪 … 4013 耗时`、`定位已就绪 … 收到任务后 Nms`、`下发前置就绪`、`任务下发耗时`、`任务起步耗时`） |
| `business/server` | 「终点净空提醒」（`warn_parking_clearance`，首次要读整张 PGM + 算 EDT）从下发关键路径挪进 `tokio::spawn`（只写一行 `task_events`，不拦下发） |

发版（09:00 / 09:02）：

| 对象 | 新版本 | 备份 / 回滚 |
| --- | --- | --- |
| `/opt/hz/rust-admin/robodog/robodog-ops-server` | `0648a97d…`（09:00，`./deploy/external-hz/push.sh --skip-web`） | `robodog-ops-server.bak.20261202-085845`（`5b1e19bd…`） |
| `/opt/robodog/client/robodog-device-client` | `9e129ced…`（09:02，`build-aarch64.sh` → `scp -P 3006` 到 `/tmp` → `install -m 0755` → `systemctl restart`） | `robodog-device-client.bak-20261202-0900`（`4ed8e48d…`） |

验证（09:00~09:03）：

- 平台：`3007` / `3008` / `3443` 均 200，`/api/health` ok，`mediamtx`/两服务 active（`install.sh` 自检通过）；
- 客户端：`本体连接就绪 client_id=4` → `wss://39.107.55.13:3443` → `设备注册成功: 0202222672400230（园区 13）`、
  `sdk_node=true`、`本体软件急停已解除`、`定位看门狗已启动`；板上 `grep -ac 定位看门狗 <bin>` = 10（确认跑的是新包）；
- 台账：设备 `在线待命`、`body_online=1`、`loc_status=0`（本体没载图）、无在跑任务；
- 部署期间唯一一条 ERROR 是打服务器时预期的「业务 WS 被平台重启断开 → 原地重连」，之后无 WARN/ERROR/panic。

### 4.13.1 2026-12-02 09:10~09:20：补上「目标图从哪来」+ `4030` 前置（现场验证）

首次上线暴露两个问题，当天修完并重新发版：

1. **看门狗没有目标图**：现场设备当时 `loc_status=0`（本体未载图），而留痕文件还不存在，看门狗
   只能打「不知道要载哪张图」。→ 服务端 `register_ack` 增加 `mapId` + `mapDir`
   （按 `devices.active_map_id` → 园区基线解析，`mapDir` 是 `map_versions.source_ref` 末段的
   **本体目录名**），客户端收到就采纳为目标图（`adopt_locate_target`，忙的时候不覆盖）。
   改完注册后立刻能看到 `平台下发定位目标图: 2026_11_27_09_54_17（mapId=ROS-MAP-…@v1.0）`。
2. **`4030` 被网关静默丢弃**：看门狗第一次实现只发了 `4030`，本体没回 `4031`、`loc` 一直停在 0，
   看门狗一路「超时 → 退避」。补上与派单守卫相同的两道前置：**先 `1302 cmd=62` 切导航模式、
   再 `1204` 取 RoamerX 控制权**，然后才 `4030`（回归用例断言 `1204` / `1302:62` 都在 `4030` 之前）。
   改完立刻 `4030 已受理（4031 回执）` → `0 → 1 → 120 → 121`。

| 对象 | 新版本 | 备份 |
| --- | --- | --- |
| `robodog-ops-server`（09:12 重发，含 `register_ack` 的 `mapId`/`mapDir`） | `56764d63…` | `robodog-ops-server.bak.20261202-0909*` |
| `robodog-device-client`（09:19 最终版：目标图采纳 + `4030` 前置 + 失败提示） | `617449f0…` | `robodog-device-client.bak-20261202-0918`（`aa9d79dd…`） |

（当天连发了 5 次客户端：`928ded41` → `9e129ced` → `a1d2dc46` → `aa9d79dd` → `617449f0`，
逐次修的是「日志文案 / 目标图采纳 / 4030 前置 / 失败提示」。）

⚠️ **现场遗留（不是客户端问题）**：本体的定位本身收敛不了 —— 日志里是
`定位状态 121(重定位中) → 210(定位失败)` + 故障码 `13138 Relocalization failed, please reset`。
也就是说客户端该做的都做到了（目标图有、`4030` 受理、本体开始载图 + 重定位），是 SLAM 认为
「狗现在的位置和这张地图对不上」。处置：现场把狗摆回该地图覆盖的范围（或确认地图选错——
`2026_11_27_09_54_17` 是否是它现在所在的园区），再点「重新定位」；看门狗这边会按 20→40→80…
（封顶 600s）继续重试，收敛后自动写回 `active_map`。

> 留痕文件此时长这样：`{"boot_id":"…","map":"","target":"2026_11_27_09_54_17"}`
> —— `map` 空表示「还没确认载进去过」，`target` 是希望它载的那张（定位成功后两个都会更新）。

下次派单时的验证点：

```bash
journalctl -u robodog-device-client | grep -E "载图留痕命中|定位看门狗|定位已就绪|前置就绪|下发耗时|起步耗时"
```

- 第一轮：`定位已就绪（…本次载图重定位…）` + `任务下发耗时：… 共 10 000~30 000ms`（本体没载图，必须定位）；
- 之后同一张图：`定位已就绪（…本次未触发重定位…）` + `任务下发耗时：… 共 300~1500ms`；
- 重启 / 本体重启后：`载图留痕命中：沿用上次载入的地图 …`（boot 未变）或 `定位看门狗：启动自检——…按目标图主动载一次`。

回滚：

```bash
# 业务平台
cp -a /opt/hz/rust-admin/robodog/robodog-ops-server.bak.20261202-085845 \
      /opt/hz/rust-admin/robodog/robodog-ops-server && systemctl restart rust-admin-robodog
# 设备客户端（.246）
install -m 0755 /opt/robodog/client/robodog-device-client.bak-20261202-0900 \
      /opt/robodog/client/robodog-device-client && systemctl restart robodog-device-client
```

## 4.14 2026-12-02 16:25：暂停不再被判超时（客户端）+ 暂停中异常不自动重派（业务平台）

两件事同一个现场：`TK-1127-21` 16:05:45 人工点「暂停」→ 16:08:22 客户端发 `5002`
（导航段 180s 预算是纯墙钟，暂停时长照算）→ 16:08:45 上报「异常」→ 平台把它按 P1 的
「跳过继续」20s 后自动重派（16:09:05），狗在暂停期间又跑了起来；16:10:46 只能人工取消。
当天 16:25:50 又出现第二条：`TK-1202-28` 下发后 5s 进度定时器把 `active` 当孤儿清掉，
一条进度都不发 → 16:28:04 平台 120s 看门狗判「超过 120s 未收到进度上报」→ 16:29:17
任务其实跑完了。两处都在这一版修掉。

| 对象 | 改成什么 | 备份 |
| --- | --- | --- |
| `business/client/src/zhpro/route.rs` | 两个 5009 跟随循环共用 `PauseClock`：暂停期间不判超时，恢复时退回预算并后移 `accepted_at` / `pending_since` / `final_point_since` / `loc_lost_since`；暂停期间不判起步看门狗（`5004`→`5006` 会替操作员解暂停） | — |
| `business/client/src/net/session.rs` | 进度定时器用 `no_context_action()` 分三种情况：本体任务在跑 / **后台下发中**（报「任务下发中：地图 / 定位准备（已 Ns）」）/ 真没上下文才清占位 | — |
| `business/client/src/task/state.rs` | 新增 `dispatching_since` + `dispatching_for()`（`begin_dispatch` 记时刻、`finish_dispatch` 清） | — |
| `business/server/src/device/gateway/tasks.rs` | 「已暂停 → 异常」只落库 + 写一条 `task_events`（「暂停期间的异常 · 不自动重派」），不再走 `maybe_auto_redispatch`（老客户端不升级也不会再把暂停的任务拉起来） | — |
| `/opt/hz/rust-admin/robodog/robodog-ops-server` | 新二进制 `md5 cd38199b9b5ca7719a85ea34b033841b`（上一版 `56653561b64417e0dfd03095be28fe2d`） | `robodog-ops-server.bak.20261202-162355` + `db-backup/robodog.db.pre-pause-fix.20261202-162355` |
| `/opt/robodog/client/robodog-device-client` | 新二进制 `md5 da576f9915c306208b340af72f38a447`（上一版 `53838166c5528889000d64b3841105d0`）；**先传 `/tmp` 再 `install`**（直接覆盖会 ETXTBSY） | `robodog-device-client.bak-20261202-163402` |

发版：`./deploy/external-hz/push.sh --skip-web`（16:25 完成，`mediamtx`/`zentai` 未变）→
`business/client/deploy/build-aarch64.sh`（cargo-zigbuild，GLIBC 2.35）→ `scp -P 3006` →
`install -m 0755` → `systemctl restart robodog-device-client`（16:34 完成）。

验证点（下次派单 / 下次暂停）：

- 下发那一段（定位守卫 10~60s）日志应有 `→ 上报 task_progress(下发中): {…"任务下发中：地图 / 定位准备（已 5s）"…}`，
  且**不应**再出现 `本地没有执行上下文，停止进度上报`；平台不应再报「超过 120s 未收到进度上报」。
- 点「暂停」后日志应有 `导航段暂停 Ns（累计 Ns，本轮预算 Ns）不计入超时…`，暂停期间不应再出现
  `导航任务超时` / `5002`；恢复后预算顺延。
- 暂停期间若客户端仍上报异常，平台时间线是「任务 xxx 暂停期间的异常 … 平台不自动重派」，
  且**不会** 20s 后自动 `task_dispatch`。

回滚：

```bash
# 业务平台
cp -a /opt/hz/rust-admin/robodog/robodog-ops-server.bak.20261202-162355 \
      /opt/hz/rust-admin/robodog/robodog-ops-server && systemctl restart rust-admin-robodog
# 设备客户端（.246）
install -m 0755 /opt/robodog/client/robodog-device-client.bak-20261202-163402 \
      /opt/robodog/client/robodog-device-client && systemctl restart robodog-device-client
```

## 4.15 2026-12-02 17:20：导航模式成为**代码默认**（巡检降为备选）

产品口径调整：以后平台一律用**导航模式**（`5000 kind=2`，协议有正式文档 §2.5.1.4 / §2.6.6）；
巡检模式（`5000 kind=4`）厂商**没有文档**，字段是从官方 App 报文反推的，降为**备选**，
只在导航形态出问题时用一行配置切回去。

现场 `.246` 的 `/etc/robodog/client.toml` 今天上午就已经是 `task_mode = "navigation"`，
所以**行为不变**，这次只把代码默认值、模板与文档改过来（新装 / 删掉这个键的机器也走导航）。

| 对象 | 改成什么 | 备份 |
| --- | --- | --- |
| `business/client/src/core/config.rs` | `DispatchMode` 的 `#[default]` 从 `Patrol` 改成 `Navigation`；`--task-mode` 帮助文案、字段注释一起改 | — |
| `business/client/src/zhpro/route.rs` | 模块文档按「navigation 默认 / patrol 备选」重写；三条断言巡检（kind=4）报文顺序的用例显式 `set_mode(DispatchMode::Patrol)` | — |
| `business/client/tests/config_tests.rs` | `task_mode_defaults_to_navigation_and_still_accepts_patrol`（默认导航；`ROBODOG_TASK_MODE=patrol`、`[robot] task_mode = "patrol"` 都能切回） | — |
| `business/client/client.toml.example`、`business/client/deploy/client.toml.template`、`deploy/external-hz/config/client.toml.example` | `task_mode = "navigation"` + 注释改成「导航默认 / 巡检备选（厂商无文档）」 | — |
| `/opt/hz/rust-admin/client.toml.example` | 同步上面的示例（纯文档，不需要重启平台） | — |
| `/opt/robodog/client/robodog-device-client` | 新二进制 `md5 70609225e770836796b91df12246927f`（上一版 `da576f9915c306208b340af72f38a447`，含 §4.14 的两处修复） | `robodog-device-client.bak-20261202-172145` |

验证（17:22）：

- 板上 `grep "task_mode" /etc/robodog/client.toml` → `task_mode = "navigation"`；
- `./robodog-device-client --config /etc/robodog/client.toml --print-config` → `task.mode = navigation`；
- **删掉 `task_mode` 那一行**再 `--print-config` → 仍是 `task.mode = navigation`（新默认生效）；
- 重启后 `本体连接就绪: client_id=5` → `设备注册成功: 0202222672400230（园区 14）`。

回滚：`install -m 0755 /opt/robodog/client/robodog-device-client.bak-20261202-172145
/opt/robodog/client/robodog-device-client && systemctl restart robodog-device-client`。

⚠️ 默认值换成 navigation 之后，**上线的前置条件也变成默认条件**：`.234` 与 `.1` 的
`robots_dog_msgs/NavigationState.msg` 必须一致（不一致时 `dog_task` 会 `bad_alloc`，
表现是任务首点就失败、`sdk_node`/`estop` 每 5~15s 抖），见 `business/client/README.md`
「航线执行流程」与 `deploy/robodog-issues-2026-11-14.md` §3。

## 4.16 2026-12-02 17:40：导航模式的**点级 AI 窗口**终于活了（只有航段有告警的锅）

现场反馈：`功能测试-广汇二期-完整-标注`（`TK-1202-28`）跑完，微信群只有「航段 1→2」的
检出，航点一条消息都没有。排查结论：**航点动作本身执行了**（语音播报 17:13:26.645、
红外测温 17:13:26.698 读数 17.7℃、`mark_settled` 也发了），但**点级 AI 窗口只活了 300ms**，
一帧都没识别完；而航段窗口在第一段 `5000` 一发出（17:13:14，狗还没到 P1）就开了，
P1 停留期间的检出全被算成「航段 1→2」。

时间线（本体到点那一秒，`journalctl -u robodog-device-client`）：

```text
17:13:26.611  5009 revision=26 stage=navigation.goal_arrived   ← 开点级窗口
17:13:26.664  航点 AI 识别：请求开窗 航点 0「新航点 1」
17:13:26.665  航点 0 已停稳，开始计数/上报
17:13:26.698  航点测温：航点 0 全屏最高温 17.7℃
17:13:26.699  5009 revision=27 stage=navigation.settling        ← 被当成「已离开航点」
17:13:26.942  航点 AI 识别窗口关闭（已离开航点）：航点 0        ← 只活了 278ms
17:13:26.960  航点 AI 识别：请求开窗 航段 0「航段 1→2」          ← 航段窗口重新开
```

两条根因（客户端 / 平台**两边**都有）：

1. **`navigation.settling` / `navigation.succeeded` 不在「还在航点上」的白名单里**。本体到点
   后连发 `goal_arrived` → `settling`（`lifecycle` 还是 running），狗其实还站着做
   `hold_at_point` 停留，但两个 `is_point_stage` 都返回 false → 点级窗口当场被关。
   平台侧同理：17:13:26.787 开窗 → 17:13:26.876「窗口关闭（已离开航点）」。
2. **航段窗口用「当前要去哪个点」当出发点了**。导航模式段首 `detail_index` 还是空，
   `index` 是「本段第一个目标」（`nav_offset`），而出发点是 `nav_offset - 1`；第一段没有
   上一个航点 → 根本不该开航段窗口。所以第一段一发出 `5000` 就开了 `legs[0]`（P1→P2）。

| 对象 | 改成什么 | 备份 |
| --- | --- | --- |
| `business/client/src/actions/ai_patrol/mod.rs` | `is_point_stage` 加 `navigation.settling` / `navigation.succeeded` | — |
| `business/client/src/task/pump.rs` | 5009 跟随里多算一个 `leg_from`（「从哪个航点出发」）：导航段首用 `nav_offset - 1`（`0` = 没有 → 不开窗）、返程段用 `nav_offset`、段内用已到达的点；航段开窗改用它，不再用 `task.point_index` | — |
| `business/server/src/ai_patrol/parse.rs` | 平台的 `is_point_stage` 同步加这两个阶段（否则平台会把窗口提前关掉） | — |
| `/opt/hz/rust-admin/robodog/robodog-ops-server` | 新二进制 `md5 041c20e6a93ce4d55eda83d75b1851f5`（上一版 `cd38199b9b5ca7719a85ea34b033841b`） | 二进制无备份；回滚 = revert 这两处改动后 `push.sh --skip-web` |
| `/opt/robodog/client/robodog-device-client` | 新二进制 `md5 f99d6cf78a7c34a48c815d926030daaf`（上一版 `70609225e770836796b91df12246927f`） | `robodog-device-client.bak-20261202-173941` |

回归：`client task::pump::tests::navigation_mode_keeps_the_point_window_until_the_next_segment`
（第一段不许开航段窗、`settling`/`succeeded` 之后点级窗口还在、第二段起步才开 leg）、
`client actions::ai_patrol::tests::point_stages_keep_window_others_do_not`、
`server ai_patrol::tests::point_stages_keep_window_others_do_not`。
（用例先按老逻辑跑过一遍：`settling` 去掉白名单就失败，是有效的回归。）

**下次跑一轮的验证点**：

- 客户端：到点后 `请求开窗 航点 N` → 之后**不应**紧接着出现「窗口关闭（已离开航点）」；
  要等到下一段起步才有 `请求开窗 航段 …`；第一段出发**不应**出现航段窗口。
- 平台：`航点 AI 识别（客户端代调）开始：… 航点 N` 之后窗口要活满停留（`dwell+8`），
  不应 30~300ms 就被「窗口关闭（已离开航点）」收掉。
- 微信群：航点动作 `exist` 的检出会出现「AI 识别：任务… 航点…检出 xxx」。

## 4.17 2026-12-02 17:55：段尾收尾帧不再被当成「离开航点」（点级 AI 窗口第二次修）

§4.16 之后现场又跑了一轮（17:48:59 下发）：点窗终于开出来了，但**只活了 3 秒**
（17:49:21.656 开 → 17:49:24.617 关），航段窗口又是在 P1 停留期间就开了。看 5009 原始帧：

```text
17:49:21.611  lifecycle=running stage=navigation.succeeded
17:49:21.618  lifecycle=running stage=navigation.goal_arrived
17:49:21.678  lifecycle=running stage=navigation.settling
17:49:24.617  lifecycle=running stage=navigation.navigating      ← 被当成「已离开航点」
17:49:24.765  lifecycle=success stage=navigation.navigating      ← 段终态
```

本体到点后是 `goal_arrived → settling → navigating → 段终态` 这么收尾的：那串
`navigation.navigating` **狗根本没走**（runner 正在 `hold_at_point` 睡 10s），
但 `navigating` 是真正的行进阶段，不能进白名单 —— 只能靠 runner 告诉 pump。

| 对象 | 改成什么 | 备份 |
| --- | --- | --- |
| `business/client/src/task/state.rs` | `ActiveTask` 新增 `holding_point`（狗停在航点上做作业） | — |
| `business/client/src/zhpro/route.rs` | 到达**本段最后一个目标**（`goal_arrived` + `detail_index+1 >= 本段目标数`）时置 `holding_point = true`；每段开始（`mark_active_nav`）清掉 | — |
| `business/client/src/task/pump.rs` | `holding_point` 为真时：① 不走「离开航点」分支（点窗保留、航段窗口不开）；② 对外 `stage` 与 `active.stage`（5s 定时摘要也读它）都记 `navigation.goal_arrived`，否则平台 `on_progress` 一看到 `navigating` 就关窗 | — |
| `/opt/robodog/client/robodog-device-client` | 新二进制 `md5 8cdf4cd224cd72edd02ecd3a39a88614`（上一版 `f99d6cf78a7c34a48c815d926030daaf`） | `robodog-device-client.bak-20261202-175510` |
| 业务平台 | **这次没改**（`is_point_stage` 的修正已在 §4.16 上线） | — |

回归（负向验证过：去掉 `!holding_point` 这条用例会 FAILED）：
`client task::pump::tests::navigation_mode_keeps_the_point_window_until_the_next_segment`
第 ④ 步（收尾帧）与第 ⑤ 步（`holding_point` 清掉 + `nav_offset=1` 才开航段窗）。

**下一轮验证点**：点窗从到点一直活到 `hold_at_point` 结束（≈ `dwell+8`，本路线 18s），
期间没有「窗口关闭（已离开航点）」；航段窗口只在第二段（离开 P1）出现。

## 4.18 2026-12-02 18:28：同一点「航点播报 + 航段播报」两条都播（先停航点、再起航段）

现场反馈「航点 2 配了语音播报但没执行」，查到两层：

1. 17:13 / 17:14 / 17:26 那几轮板端 asr 日志是 `启动播报` → `已停止` → **`播报已被取消`**
   （TTS 合成还没完成就被 `call stop` 打断）——根因是「到点后本体收尾帧被当成离开航点」，
   §4.17 的 `holding_point` 已修；17:48 / 17:57 两轮合成成功并循环播放。
2. 真正没执行的是**航段播报**：这条路线 `legs[0]` 配了「设备巡检，请勿围观」，但起点
   「新航点 1」自己也配了航点播报，而 `speak.rs` 的规则是「同点航点优先、航段那条忽略」
   → 航段播报永远不播。

按要求改成：**同一点两条都播** —— 到点播航点那条；离开该点时先 `stop` 掉航点循环播报、
再起这一段的航段播报。

| 对象 | 改成什么 | 备份 |
| --- | --- | --- |
| `business/client/src/actions/speak.rs` | `start_leg_here()` 不再走 `say_at`（它会优先返回同点的航点动作），改成只查 `plan.leg_at(起点)`；新增 `State::point_said_at` + `POINT_SINGLE_SHOT_TAIL`（2s）：单次航点播报（`speakSeconds = 0`）不会被 stop 收口，先等它说完再切航段播报，免得把一句话截断 | — |
| 文档 | `business/docs/plan-speech.md`、`AGENTS.md` 的「航点优先」口径改成「按顺序两条都播」 | — |
| 回归 | `speak::tests::point_speech_then_leg_speech_on_departure`（到点 1 条 → 离开 `speak/stop/speak` 顺序 + 不重复起播）、`leg_speech_waits_for_a_single_shot_point_speech` | — |
| `/opt/robodog/client/robodog-device-client` | 新二进制 `md5 9f8aa5bd44e9e90a1b9380332220e391`（上一版 `8cdf4cd224cd72edd02ecd3a39a88614`） | `robodog-device-client.bak-20261202-182817` |
| 业务平台 | **未改** | — |

验证点（下一轮）：

- 客户端日志在到点那一帧只有一条 `航点 N 播报「…」`；到「离开航点」时应出现
  `语音播报：已停止（已离开航点）` 紧跟一条 `航点 N 播报「<航段文本>」（航段，循环 …）`；
- 板端 `journalctl -u asr -g ANNOUNCE` 应看到两段 `启动播报` → `合成完成 … 开始循环播放`。

回滚：`install -m 0755 /opt/robodog/client/robodog-device-client.bak-20261202-182817
/opt/robodog/client/robodog-device-client && systemctl restart robodog-device-client`。

## 4.19 2026-12-03 16:42：导航段「受理了但没驱动底盘」看门狗 + 段预算算上进入腿

现场背景：`TK-1203-30`（广汇二期-完整-标注，17 点）15:52 下发，跑到**第 10 点**失败，
群里是「航点 新航点 10 执行失败: 导航任务失败: 导航任务超时（本段 1 个目标，超时预算 180s）」。
排查结论：**不是跑得慢，是底盘一厘米没动**——

- `.234` 的 `localization.stdout`（`base2map`）从 16:05:45 到 16:13:40 一直 `(-97.40,-130.33)`
  （= 第 9 点），而这一段目标 `(-16.984,-136.827)` 在 80.8 m 外；
- 5009 一路 `lifecycle=running stage=navigation.navigating`、`point=None`，取消时 `progress=3.2%`；
- 平台 `task_events`：16:05:03 本体 `unknown → remote`、`ctrl_source 3 → 1`（「控制权已收回」），
  直到 16:16:07 才回到 `unknown`；期间**没有**任何「控制权被本体内部任务占用」——
  其它每个航段下发后 5~10s 必有那一条，所以这一次本体根本没把控制权交给算法，
  nav2 在 16:08:49 已经在发 `CMD: [1.00, 0.00, -0.05]`（collision_monitor 也放行），底盘不执行；
- 客户端两个缺口：导航段第一帧就是 `running` + `navigating`，旧的起步看门狗（只认
  `pending` / `navigation.localizing`）永远不会触发；段预算用 `patrol_timeout_secs(points)`
  只算目标之间的里程，漏了「上一个航点 → 本段第一个目标」这条腿，单目标段永远只有 180 s。

| 对象 | 改成什么 | 备份 |
| --- | --- | --- |
| `business/client/src/zhpro/route.rs` | ① `patrol_timeout_secs_from(entry, …)`：段预算算上进入腿（**只算里程、不算作业**），`run_navigation` 传 `plan.waypoints[absolute_start-1]`、返起点段传最后一个点；② 每段 `5000` 前 `ensure_segment_control()`（`ctrl_source` 已知且 ≠ 3 就作废本地 RoamerX 标记 + 重发 `1204`）；③ `MotionWatch`（`progress` +3 点 / 1315 里程 +0.5 m / 到点下标 ≥ 1）+ 60 s 没动补 `5004`→`5006`、150 s 还不动给「没驱动底盘」结论（带 `lifecycle/stage/progress/ctrl_source/模式`），只在 `ctrl_source` 已知且 ≠ 3 时判；④ 预算耗尽且一次没动时也改用这条文案 | — |
| `business/client/src/body/mock_body.rs` | 假本体新增 `StallNavigation`（`UntilNudge` / `Forever`）与 `MockOptions::ctrl_source`；跑任务时 1315 `mile_data` 跟着涨（否则看门狗把健康任务判成「没动」） | — |
| 回归 | `client zhpro::route::tests::navigation_segment_nudges_when_the_body_never_moves` / `navigation_segment_reports_no_drive_instead_of_a_bare_timeout` / `navigation_segment_owned_by_the_body_is_never_nudged` / `navigation_budget_counts_the_leg_into_the_segment` / `motion_watch_needs_real_movement_not_the_stage_string`（关掉看门狗时前两条会 FAIL，负向验证过） | — |
| `/opt/robodog/client/robodog-device-client` | 新二进制 `md5 39a61e90cd79ed57b611cc548a3efca3`（上一版 `77722d827bfb54ffa5532f0418328090`）；`./deploy/build-aarch64.sh`（zigbuild GLIBC 2.35）→ `scp -P 3006` 到 `/tmp` → `install -m 0755` | `robodog-device-client.bak-20261203-164200` |
| 业务平台 | **未改** | — |

发版记录：16:42 构建（`build-aarch64.sh`，GLIBC 2.35）/ 上传到 `/tmp` / `install`（备份
`bak-20261203-164200`），16:42:37 重启（PID 10237）。校验：
`systemctl is-active` = active、`设备注册成功: 0202222672400230`、`--print-config` → 
`task.mode = navigation`、二进制 md5 与本地构建产物一致。下发时设备无执行中任务
（`tasks` 里 执行中 / 待执行 / 已暂停 都是 0）。

验证点（下一轮巡检）：

- 健康航段：日志里不应出现 `导航段起步卡住` / `本段下发前 ctrl_source=…`，也不应多出
  5004/5006；单目标长航段应打一行 `导航段超时预算 351s（1 个目标，含进入本段的那条腿）`
  （80.8 m 那种腿；老逻辑是 180s）。
- 再遇到「本体受理了但不动」：60 s 内应看到 `导航段起步卡住：… 先对齐控制权，再补一次
  「暂停 → 继续」`，然后 5004→5006；群里的异常文案变成「本体受理了导航任务但一直没驱动底盘
  （… progress=… ctrl_source=1（APP / 平板占着控制权），模式=remote）…」，不再是「超时」。

回滚：`install -m 0755 /opt/robodog/client/robodog-device-client.bak-20261203-164200
/opt/robodog/client/robodog-device-client && systemctl restart robodog-device-client`。

⚠️ 本次**没动**的两件事：本体（`.1` / `.234`）时钟比平台 / 背包快 **~48 s**（16:26:15 vs 16:25:26），
跨设备对日志会错位（这次「已到达航点」看起来比实际早 45 s 就是它），需要在两台机器上修 NTP；
`.234` 的 nav2 / `localization` 日志按 5MB 截断，`nav2.stdout` 里故障时段的记录会被冲掉
（这次只剩 16:08:49 之后的），排查时要先把日志拉出来再复现。

## 4.20 2026-12-03 17:46 / 17:51：遥控着「走着走着就停了、要重新拿控制权」——定位看门狗抢权

现场反馈：**没有任务在跑**，用遥控器操控狗，走一会儿就停（要重新去取控制权）。

排查结论（`.246` 上 PID 36266 的日志是铁证）：

- 同一个进程里**同时活着 4 个定位看门狗**。`journalctl | grep "本轮不动作"` 的 15s 节拍
  分成 4 条**互不重合**的时间线（同毫秒偏移、各自维护自己的 `bad_since` / 退避），
  `定位看门狗已启动` 在 17:21 / 17:28:18 / 17:29:44 / 17:30:19 各打一次；
- 这 3 次多余启动与 **3 次 `业务连接断开`**（17:28:16 / 17:29:43 / 17:30:17）一一对应：
  业务 WS 断开后 `main` 重新 `run_client`，新的 `BodyLink` 再 `attach` 一个看门狗，
  而旧的 `BodyLink` 是被 **drop** 掉的 —— `JoinHandle` 被 drop **不会**取消任务；
- 每个僵尸看门狗都会自己动手：`1204`（抢 RoamerX 控制权）+ `1302 cmd=62`（切导航模式）
  + `4030`（重置位姿）。于是「谁到点谁抢一次」—— 人正遥控着走，狗每隔十几秒被抢一次
  控制权、当场停住（页面上还要重新接管）；
- 为什么当时定位一掉就动手：本地定位是 `210 定位失败`（`13138 Relocalization failed,
  please reset`），看门狗永远修不好，退避到 600s 又继续，一直循环。

| 对象 | 改成什么 | 备份 |
| --- | --- | --- |
| `business/client/src/body/link.rs` | ① `impl Drop for BodyLink` + `abort_background()`：链路被丢掉时把 `pump` / `republisher` / `locate_watch` 一起 abort（业务重连不再漏僵尸循环）；② `attach()` 开头先幂等 abort 旧的三条，任何路径都只能有一套 | — |
| `business/client/src/body/locate_watch.rs` | ③ **人在控制 / 人正在开就不动手**：`ctrl_source=3` 一律不动；本体动过（里程或 `speed`）后 `MOVED_GRACE`=120s 内不动；④ 真正发 `1204` 前再判一次（`takeover_guard`，等锁 / 重启定位节点最长 ~26s 里人可能刚拿起遥控器），现场变了就 `GaveWay`（不进退避、不登记载图在飞） | — |
| `business/client/src/task/state.rs` | ⑤ 「本体在动」的记账：1315 `mile_data` 单帧涨 ≥5cm **或** `speed{x,y}` ≥0.05 m/s、`yaw` ≥0.15 rad/s 都刷新 `moved_at`。⚠️ `.246` 实测 **`mile_data` 恒为 0**，只看里程永远判不出人在开 | — |
| `/opt/robodog/client/robodog-device-client` | 17:46:12 发 `9f72032708c832aeb0afc1621234c65d`（上一版 `11d39bda70e1297620109bdcf9c0a2c0`，备份 `bak-20261203-174612`）；17:51:12 再发 `eeebe09391803d593424a3b254a1b12b`（补 `speed` 判定，备份 `bak-20261203-175112`）。两次都是 `build-aarch64.sh`（zigbuild GLIBC 2.35）→ `scp -P 3006` 到 `/tmp` → `install -m 0755` → `systemctl restart` | 见左 |
| 业务平台 / 中台 | **未改** | — |

回归：`body::link::body_reconnect_tests::dropping_the_link_aborts_its_background_tasks`、
`body::locate_watch::watch_tests::{a_body_that_just_moved_is_never_relocalized,
startup_pass_does_not_interrupt_someone_driving,
the_last_check_before_taking_control_catches_a_human,
a_human_who_picks_up_the_remote_before_the_4030_is_left_alone}`、
`task::state::moved_tests::*`（含「里程恒 0 靠 speed 判」）。

部署校验：`systemctl is-active` = active、`设备注册成功: 0202222672400230（园区 14）`、
`定位看门狗已启动` **只有 1 条**、二进制 md5 与本地构建产物一致。

现场验证方式（下一轮遥控）：`journalctl -u robodog-device-client | grep -E
"本体刚在动|动手前现场变了|定位看门狗已启动"` —— 人开着狗时应看到
`本轮不动作（本体刚在动（人工遥控还没收手），不重位姿）`，且 `定位看门狗已启动` 在
**多次 `业务连接断开` 之后仍然只有 1 条**。

回滚：`install -m 0755 /opt/robodog/client/robodog-device-client.bak-20261203-175112
/opt/robodog/client/robodog-device-client && systemctl restart robodog-device-client`。

⚠️ 本次**未解决**的现场问题（与看门狗无关，需现场处理）：

1. 定位是 `210 定位失败`（本体 `13138 Relocalization failed, please reset`），看门狗怎么重载
   都好不了 —— 要用遥控器把狗摆回建图时的位置（P1 附近）再点平台「重新定位」，
   或先「同步地图 / 下发到狗体」把 `2026_11_27_09_54_17` 补回本体 4013 列表（当天日志出现过
   `目标图不在本体上`）；
2. 电量只剩 **12%**，先充电；
3. `.236`（`:3002`）/ `.249`（`:3005`）两台隧道 `Connection refused`（机器不在线），
   本次**未**发；它们上线后同样发 `eeebe093…` 即可（同架构同 GLIBC 2.35）。

## 4.21 2026-12-03 18:49：删计划不再留孤儿任务 + 起步不动上「强制恢复」（平台 + 客户端）

现场复盘（`TK-1202-26` → `TK-1203-30`）：18:05:41 人工暂停、18:06:48 取消，
`5002` 发两次本体**不回 `5003`**，那条暂停任务在本体上挂了 11 分钟（`task_state=paused`），
之后每次下发都被客户端门禁拒成「本体正在执行上一轮任务」，连点 5 次还把熔断计数刷满；
18:09 之后那条计划又被删掉 —— 删计划只删库、不给本体发取消，孤儿任务彻底没人收。

| 对象 | 改成什么 | 备份 |
| --- | --- | --- |
| `business/server/src/handlers/tasks.rs` | `delete_task`：`执行中 / 已暂停` 的计划**先推 `cancel`** 再删（`reason=计划被删除`） | — |
| `business/server/src/device/gateway/tasks.rs` | 「本体正在执行上一轮任务」这类被拒下发**不再计入 `fail_streak`**（它本来就不触发自动重派，计进去只会让别人的问题把计划熔断掉） | — |
| `business/client/src/body/orphan.rs` / `link.rs` | 登记簿带时刻 + **60s 定时补发 `5002`**（`spawn_retry`，随链路 abort）；链路没断也会补，不再只等重连 | — |
| `business/client/src/handlers/task.rs` | 派单门禁：本体忙但**本地没有任何执行上下文** → 先补发登记过的 `5002` 再判；拒单文案带上本体任务名 + 任务号（`describe_busy_task`） | — |
| `business/client/src/zhpro/route.rs` | 「起步不动」强制恢复阶梯：60s → `1204` + **`1302 cmd=62`** + `5004/5006`；150s → **重启 `.1` 的 `dog_task`** → 等本体回到可发任务的状态（`0/1` 或连续满宽限的 `100`）→ `ensure_localized`（**定位没丢就不载图**）→ **重发本段**（一条任务只重启一次） | — |
| `business/client/src/core/config.rs` | 新增 `[body] force_control` / `auto_restart`（`ROBODOG_BODY_FORCE_CONTROL` / `ROBODOG_BODY_AUTO_RESTART`），**默认都开** | — |
| `/opt/hz/rust-admin/robodog/robodog-ops-server` | 新二进制 `md5 3f26308520bc513663c8b3deffdc7e20`（rev `cf7e6fcf`，上一版 `450987e5`） | 发布脚本自动备份 |
| `/opt/robodog/client/robodog-device-client` | 新二进制 `md5 eb17830237711ffa380aadba26b6cfcb`（上一版 `eeebe09391803d593424a3b254a1b12b`）；**先传 `/tmp` 再 `install`** | `robodog-device-client.bak-20261203-1849` |

发版：`./deploy/external-hz/push.sh`（按需，只重建 `robodog-server` / `robodog-web`，18:49 完成）→
`business/client/deploy/build-aarch64.sh`（cargo-zigbuild，GLIBC 2.35）→ `scp -P 3006` →
`install -m 0755` → `systemctl restart robodog-device-client`（18:50 完成）。

验证点：

- 启动日志（`--print-config` 段）应出现 `body.force_control = true` / `body.auto_restart = true`；
- 段起步 60s 不动：日志 `导航段起步卡住 … 强制拿控制权` → `已切导航模式（控制权已持有，1302 cmd=62）`
  → `起步卡住：已发 5004 暂停` / `5006 恢复`；
- 150s 还不动：`强制恢复：在 firefly@192.168.234.1 执行 robot-launch restart dog_task` →
  `定位节点已就绪` → `重新载图完成` → `重发本段`；同一条任务不应出现第二次重启；
- 删「执行中 / 已暂停」的计划：设备收到 `task_control cancel`（服务端日志
  `task control 'cancel' pushed …`），本体不再留暂停任务。

回滚：

```bash
# 业务平台
git -C /opt/hz/rust-admin checkout 450987e5 2>/dev/null || true   # 或用发布包里的旧二进制
# 设备客户端（.246）
install -m 0755 /opt/robodog/client/robodog-device-client.bak-20261203-1849 \
      /opt/robodog/client/robodog-device-client && systemctl restart robodog-device-client
```

⚠️ 现场仍待处理（与本次发布无关）：`estop_software=1`（狗处于软件急停，`motion_control` 是
`JOINT_FREE`）、`loc` 在 `120/121/210` 之间循环。**先解除急停、让狗站起来、等 `loc=100`**，
否则任何任务都会栽在 `CheckLocalization`。

## 4.22 2026-12-04 18:59：临时遮挡不再「几秒就跳走一个航点」（设备客户端）

现场反馈：「最近一次计划执行中有人遮挡了一下，立马就跳到另一个航点去执行，一会儿那个人
就走了」——按「跳过继续」跳掉的航点里，AI 识别 / 播报 / 测温 / 拍照整套作业都没跑。

根因是 12-04 刚上的「中途航点卡住判定」（`route.rs::waypoint_stall_reason`，commit
`cf3e4a3d`）两个判据太急：

1. 「停住时长」的基线是**上一次动**（`RobotState::moved_at`）。航点停留 + AI + 拍照 /
   录像本来就一动不动，段与段之间那几十秒被算进「停住时长」——新一段刚下发就已经
   「停了 80 s」；行人一挡，规划器每 5 s 推一条 `13378 离障碍物太近，等待中`，3 条只要
   15 s，凑满 90 s 就判「航点 P{n} 进不去」→ 平台 20 s 后按 `跳过继续` 带
   `startIndex=n+1` 重派，整个航点被跳掉；
2. 满窗一次判死。`13377` / `13378` 的原文就是「…等待中」，临时障碍物会自己消失，
   但客户端不给第二次机会。

| 对象 | 改成什么 | 备份 |
| --- | --- | --- |
| `business/client/src/zhpro/route.rs` | 新增 `StallWatch`：基线 = 本段进入行进阶段（`navigation.navigating` / `patrol.navigating`）的时刻，与「本体多久没动」取小；暂停恢复重新起算；**第一次满窗只让一次**（warn + 时钟归零），第二次仍不动才报「进不去」（总等待 2 × 90 = 180 s，与老的 `180 s/点` 同量级）；「终点进不去」也改用同一套时钟 | — |
| `/opt/robodog/client/robodog-device-client` | 新二进制 `md5 c864cebd15ce06f2dcdb35db0f30eb97`（上一版 `bd74a9637e74153baf1c4a431316f24f`）；**先传 `/tmp` 再 `install`** | `robodog-device-client.bak-20261204-1858` |

发版：`./deploy/external-hz/push.sh --plan` 确认 11 个改动文件全在
`business/client/`（板端单独发，服务端无需发布）→ `business/client/deploy/build-aarch64.sh`
（cargo-zigbuild，GLIBC 2.35）→ `scp -P 3006` → `install -m 0755` →
`systemctl restart robodog-device-client`（18:59 完成，`设备注册成功: 0202222672400230`）。

验证点：

- 航点作业停留之后再起步，日志里**不该**出现「P{n} 已经 …s 没动」；
- 真被挡住：先出现 `先给障碍物让开的机会（再等 90s 才给「进不去」的结论）`（warn，
  不报平台），人走开后狗自己继续走；
- 挡满两轮（≈180 s）才出现 `判定航点 P{n} 到不了`，此时平台才按 `onFail` 处理；
- 暂停 → 恢复不会接着算停住时长（`StallWatch::restart`）。

回滚：

```bash
install -m 0755 /opt/robodog/client/robodog-device-client.bak-20261204-1858 \
      /opt/robodog/client/robodog-device-client && systemctl restart robodog-device-client
```

⚠️ 重启后板上 `loc` 报 `210(定位失败)`（`Relocalization failed, please reset`），与本次
发布无关（12-04 白天起就是这个状态）：按 `docs/agent-playbook.md` 的看门狗口径，`210` **不会**自动
重载地图，需要人工把狗摆回地图范围 / 遥控器摆好位姿后点「重新定位」，否则任务会栽在
定位守卫。

## 4.23 2026-12-04 19:25：「跳过继续」跳掉的航点跑完也看得见（业务平台 + 控制台）

现场反馈：「异常跳过之后，页面显示的是已完成，看着很疑惑」。原因是按 `onFail = 跳过继续`
跳掉一个航点后，狗从下一个点接着跑，跑完平台照旧写「已完成」——卡片 / 列表 / 看板全是绿的，
而那个航点的 AI 识别 / 播报 / 测温 / 拍照 / 录像**一次都没跑**，只能点进「执行记录」一行行
翻才发现。

| 对象 | 改成什么 | 备份 |
| --- | --- | --- |
| 业务平台 `migrations/045_task_skipped_waypoints.sql` | `tasks.skipped_waypoints`（本轮跳过了几个航点） | 启动时自动迁移（19:25:07 日志 `applied database migration ... 045`） |
| `device/gateway/tasks.rs` | 跳过分支与断点前移同一条 CAS：`skipped_waypoints + 1`；**任务「已完成」不清零**，并在时间线补一行「任务 X 已完成（跳过 N 个航点）」+ 怎么补跑 | — |
| `handlers/tasks.rs` | `TASK_SELECT` 带新列；新一轮（`startIndex = 0` 的下发 / 人工下发 / 拖回待执行）清零——自动重派带 `resume_index`，不清 | — |
| 控制台（`views/tasks/index.vue` + `styles/prototype.css`） | 卡片角标「跳过 N 个航点」、列表状态列副行、任务详情顶部黄色提示条 `.skip-banner`（说明作业没做 + 去哪看 + 怎么补 / 建议改成「重试 N 次」） | — |
| `/opt/hz/rust-admin/robodog/robodog-ops-server` | 新二进制 `md5 ff6fdf8ad5ad696756727f3490ce57b4`（rev `e22faecd`） | 二进制无备份；回滚 = revert `e22faecd` 后 `push.sh --skip-web`（多出来的那一列留着无害） |
| `/opt/hz/rust-admin/robodog/web/` | 新产物（`tasks-By3pcvxN.js` 带 `skip-banner`，`index-CE87Wtv5.css` 带 `.skip-waypoint`） | — |

发版：`./deploy/external-hz/push.sh`（按需 → 只重建 `robodog-server` / `robodog-web`，
19:25 完成，`rev e22faecd` 记进 `/opt/hz/rust-admin/DEPLOY_REV`）。

验证点：

- 任务列表 / 卡片：本轮跳过过航点的计划多一个琥珀色「跳过 N 个航点」角标（已完成也显示）；
- 任务详情顶部有黄色提示条「本次执行已结束，但有 N 个航点按异常策略被跳过」；
- 「执行记录」里能看到「航点异常·已跳过」和新的「已完成（跳过 N 个航点）」；
- 存量任务**没有回填**（`skipped_waypoints = 0`）：`航点异常·已跳过` 事件还在时间线里，
  下次跑这一轮才从 0 开始按新口径计数。

## 4.24 2026-12-04 19:37：地图上标出「被跳过的航点」（业务平台 + 控制台）

接 4.23 的下一问：「在地图上可以看到没有执行的航点吗」。4.23 只记了**数量**，说不出是哪几个点；
而任务详情的地图按 `progress` 比例算「走过没有」，跳过的点会和正常完成的点一样是绿的。

| 对象 | 改成什么 | 备份 |
| --- | --- | --- |
| 业务平台 `migrations/046_task_skipped_waypoint_indexes.sql` | `tasks.skipped_waypoint_indexes`（0 基下标，CSV；对外 `Vec<i64>`） | 启动时自动迁移（19:36:58 `applied database migration ... 046`） |
| `device/gateway/tasks.rs` | 跳过分支同一条 CAS 追加下标；完成事件文案带「（第 2、5 个航点）」 | — |
| `handlers/tasks.rs` | `TASK_SELECT` 带新列；清零口径与 `skipped_waypoints` 一致 | — |
| 控制台 `components/TaskLiveMap.vue` | `skippedIndexes` prop：跳过的点 = 红圈 + 虚线圈 + 斜杠，图例「已跳过（作业未执行）」；起点被跳过的航段不画「待执行」箭头 | — |
| `components/TaskLiveMonitor.vue` / `views/tasks/index.vue` | 透传 `task.skippedWaypointIndexes`；详情横幅列出 `P2 新航点2、P5` | — |
| `/opt/hz/rust-admin/robodog/robodog-ops-server` | 新二进制 `md5 fa93cf943c52f0cf1eff31dca530df90`（rev `78333703`） | 二进制无备份；回滚 = revert `78333703` 后 `push.sh --skip-web`（两列留着无害） |
| `/opt/hz/rust-admin/robodog/web/` | 新产物 `tasks-PMAuZLRo.js`（含 `已跳过（作业未执行）`） | — |

验证点：跑一轮带「跳过继续」的计划 → 任务详情 / 实时监控地图上被跳过的航点是**红圈 + 斜杠**，
图例多一条「已跳过（作业未执行）」，横幅里列出具体是哪几个点；存量任务没有下标（NULL）→ 不画红圈。

## 5. 备份文件现状与清理建议

| 位置 | 数量 / 体积 | 说明 |
| --- | --- | --- |
| `/opt/backpack-relay/relay_push.py.bak*` | 9 份，约 0.5M | 11-18 反复调试留下的，**留最近 2 份即可** |
| `/opt/robodog/client/robodog-device-client.bak*` | **40 份，`/opt/robodog/client/` 整目录 406M** | 每次发布都留一份（最新 `bak-20261203-164200`），建议只留最近 3 份（`ls -t … \| tail -n +4 \| xargs rm -f`），腾出 ~380M |
| `/var/snap/mediamtx/common/mediamtx.yml.bak*` | 5 份 | 现状稳定，留 1 份即可 |
| `/etc/systemd/system/*.service.bak-*` | 4 份 | 与本仓库 unit 重复，可删（最新一份是 2026-11-20 迁移前的 `backpack-agent.service.bak-20261120-151458`） |
| `/etc/robodog/client.toml.bak-*` | 1 份 | 2026-11-20 迁移前（没有 `[ai] jobs_dir`）的副本，确认新配置生效后可删 |
| `/root/lingsi.bak-20261120-152530/` | 1 份，21M | 2026-11-20 搬 `lingsi` 前留下的旧拷贝（与 `/opt/xjpt/lingsi` 内容完全相同），**可删** |
| `/root/yd_test_v4.0.sh.bak-*`、`/opt/xjpt/lingsi/device_selfcheck.sh.bak-*`、`/opt/xjpt/backpack_dashboard/backend/config.py.bak-*` | 各 1 份 | 2026-11-20 改硬件路径前的副本，可删 |
| `/root/dispatcher-backup/` | 1 份 | **别删**：这是那次把路由抢回 Wi-Fi 的元凶，留作证据（也别放回 `dispatcher.d`） |

清理时只删「可执行且不在生效路径」的备份；**`/etc/NetworkManager/dispatcher.d/` 里不要留任何可执行文件**（见 §6 第 1 条）。

## 6. 踩过的坑（在这台机器上）

1. **`dispatcher.d` 里的 `.bak` 会被 NetworkManager 执行。** 2026-11-19 出现「钉死 4G 不生效、
   路由自己跑回 `wlp4s0`」，就是 `50-backpack-relay-route.bak-20261118113748` 每次事件把 `/32`
   加回去。装这类脚本时**旧副本必须移出该目录**。
2. **改完路由必须重启服务。** 已建立的 TCP 绑在旧网卡/旧源地址上，改路由不会让它搬家；
   `50-platform-route.sh` 里「路由真变了才 `try-restart backpack-relay`」就是为此。
3. **`4g-connect.sh` 会重排默认路由。** 它每轮先 `ip route del default`，再把 eth0 按 **metric 200**
   加回来 —— 4G 重拨的那几秒里，平台流量可能被送进狗体内网（黑洞），表现为推流/心跳短暂失败。
   建议把那行改成 `metric 5000`（让 Wi-Fi 600 兜底），改前 `cp -a` 备份。
4. **mediamtx 的 `dogcam` 是 `sourceOnDemand`。** 板子刚启动时本体 RTSP 可能没就绪，浏览器直连
   会拿到 WHEP 404，10~30 秒内自动恢复；改了 `mediamtx.yml` 要
   `snap restart mediamtx`（或重启 `snap.mediamtx.mediamtx`）。
5. **`backpack-agent` 起不来会连带没有 `cam0~cam3`。** 这几路是 Agent 推给 mediamtx 的
   （`all_others: source: publisher`），Agent 挂了中继就只会剩 `dogcam`/`dog-ipcam` 有画面。

## 7. 命令速查

```bash
# 状态
systemctl status backpack-relay backpack-agent robodog-device-client site-console frpc --no-pager

# 外网 ssh 隧道（frpc → 39.107.55.13:3006）
journalctl -u frpc -f | grep -E "login|proxy|start"
systemctl restart frpc
ip route get 39.107.55.13; ip route show default; ip route show 39.107.55.13/32

# 视频中继
journalctl -u backpack-relay -f | grep -E "出口|开始拉流|实测|延迟|降档|慢速"
# 媒体走 RTSP→平台 mediamtx：板上可以直接读回来验有没有在推（本机 mediamtx 上的 bp_<stream>）
ffprobe -v error -rtsp_transport tcp -i rtsp://127.0.0.1:8554/dogcam -show_entries stream=codec_name
python3 /opt/backpack-relay/test_relay_push.py          # 状态机回归，不需要网络

# 设备客户端
journalctl -u robodog-device-client -f
cat /etc/robodog/client.toml | sed 's/token.*/token=***/'

# 采集 / AI
journalctl -u backpack-agent -f
ls -lt /opt/xjpt/backpack_dashboard/backend/detect_jobs | head

# mediamtx
ffprobe -v error -rtsp_transport tcp -i rtsp://127.0.0.1:8554/dogcam -show_entries stream=codec_name,width,height,avg_frame_rate
snap restart mediamtx

# 发布（开发机上）
scp deploy/backpack-relay/relay_push.py root@192.168.41.246:/opt/backpack-relay/
scp deploy/backpack-relay/backpack-relay.service root@192.168.41.246:/etc/systemd/system/
ssh root@192.168.41.246 'systemctl daemon-reload && systemctl restart backpack-relay'
```

重启顺序（改了 mediamtx 配置时）：`camera-init` → `backpack-agent` → `backpack-relay`；
`backpack-relay` 只依赖 `mediamtx`，`robodog-device-client` 与它们互不依赖，可单独重启。

## 8. 与本仓库的对应关系

| 仓库文件 | 板端位置 | 发布方式 |
| --- | --- | --- |
| `deploy/backpack-relay/relay_push.py` | `/opt/backpack-relay/relay_push.py` | `scp` + `systemctl restart backpack-relay` |
| `deploy/backpack-relay/backpack-relay.service` | `/etc/systemd/system/backpack-relay.service` | `scp` + `daemon-reload` + `restart` |
| `deploy/backpack-relay/50-platform-route.sh` | `/etc/NetworkManager/dispatcher.d/50-backpack-relay-route` | `scp` + `chmod 755` |
| `deploy/backpack-relay/test_relay_push.py` | `/opt/backpack-relay/`（可选，现场自测用） | `scp` |
| `business/client/` | `/opt/robodog/client/robodog-device-client` | `business/client/deploy/build-aarch64.sh` 交叉编译 + `scp` |
| `deploy/site-console/` | `/opt/site-console/`（`serve.py` + `web/`） | `scp` 构建产物 + `restart site-console` |
| `deploy/backpack-246-frpc/frpc.toml`、`frpc.service` | `/etc/frp/frpc.toml`、`/etc/systemd/system/frpc.service` | `scp` + `daemon-reload` + `restart frpc`（二进制手工 `scp`，见其 README） |
| — | `/opt/xjpt/backpack_dashboard/`（Agent） | `business/backpack_dashboard/` | 改完 `rsync backend/` + `systemctl restart backpack-agent`（模型/so 一并同步，见该目录 AGENTS.md） |
| — | `/var/snap/mediamtx/common/mediamtx.yml` | 不在本仓库，现场按 §3 的 7 条 path 配 |
