# 外网正式环境部署（root@39.107.55.13 · `/opt/hz/rust-admin`）

中台（`backend` + `frontend`）与业务平台（`business/server` + `business/web`）
同机部署，**不需要 nginx、不需要 Redis**：

| 服务 | 端口 | 内容 | 对外地址 |
| --- | --- | --- | --- |
| `rust-admin-zentai` | 3007 | 中台 API + 管理前端（前端由 Rust 进程自己托管） | <http://39.107.55.13:3007> |
| `rust-admin-robodog` | 3008 | 业务平台控制台 + 设备 WebSocket 网关 | <http://39.107.55.13:3008>，设备网关 `ws://39.107.55.13:3008/ws/device` |
| `mediamtx` | TCP 8554 | 板端 relay 推 RTSP 上来（WebRTC 出口的入口，Basic 认证） | `rtsp://relay:<口令>@39.107.55.13:8554/bp_<stream>` |
| `mediamtx` | **UDP 8189** | 浏览器 ⇄ mediamtx 的 WebRTC 媒体（ICE-Lite 单端口） | — |
| `mediamtx` | TCP 8189 | 上面那条的 ICE-TCP 回退（企业网/代理封 UDP 时） | — |

> 3000 端口已被本机 `frps` 占用，3005/3100 已被同机其它业务占用，所以中台用 **3007**、业务平台用 **3008**。
> **阿里云安全组要放通**：
> `3007/tcp`、`3008/tcp`、`8554/tcp`（板端推流）、`8189/udp`（WebRTC 媒体，最容易漏）、
> 可选 `8189/tcp`（ICE-TCP 回退）。8554 / 8189 都是对 `0.0.0.0/0` 开：板端走 4G，
> 出口 IP 不固定，靠 mediamtx 的 Basic 口令保护（见 `mediamtx/mediamtx.yml`）。
>
> ⚠️ **2026-11-26 起公网只开 https `3443`**（`3008/tcp` 已关闭）：浏览器用
> <https://39.107.55.13:3443>，设备客户端必须连 `wss://39.107.55.13:3443`，并且因为
> 平台证书是自签的，要配 `server.tls_ca` 把那张证书钉住（详见 `deploy/backpack-246.md`
> §4.8 与 `business/client/src/core/tls.rs`）。**只关 3008 不开 3443 / 不给客户端配证书 =
> 所有机器人上线即离线**（2026-11-26 18:05 就是这么掉的）。
>
> WHEP **信令**不占新端口：浏览器打的是业务平台 `/api/backpack/whep/*`（3008 或 3443），
> 由 Rust 进程反代到只绑回环的 mediamtx `127.0.0.1:8889`。

## 目标机环境与构建方式

目标机是 CentOS 7：**glibc 2.17、systemd 219、2 核 3.6G 内存**。因此：

- 二进制编成 **x86_64-unknown-linux-musl 静态**（不依赖目标机 glibc / libssl）；
- systemd unit 只用 219 支持的指令（`StartLimitInterval` 在 `[Service]` 段，
  不写 `ReadWritePaths` / `TasksMax`，否则日志里全是 `Unknown lvalue`）。

构建在本机（22 核）完成，首次约 30 秒，之后增量几秒：

```bash
sudo apt install musl-tools                      # 一次性：提供 musl-gcc
rustup target add x86_64-unknown-linux-musl      # 一次性
```

## 一键发布

```bash
./deploy/external-hz/push.sh              # 按需发布：只发改过的组件，只重启受影响的服务
./deploy/external-hz/push.sh --all        # 全量（中台 + 业务平台 + mediamtx）
./deploy/external-hz/push.sh --plan       # 只看会构建 / 重启哪些组件
./deploy/external-hz/push.sh --skip-web   # 前端没改时的快速发布
```

详见下一节「按需发布」。

分步等价于：

```bash
./deploy/external-hz/build.sh             # → /tmp/rust-admin-out
tar czf /tmp/rust-admin-deploy.tgz -C /tmp/rust-admin-out .
scp /tmp/rust-admin-deploy.tgz root@39.107.55.13:/tmp/
ssh root@39.107.55.13 'rm -rf /tmp/ra-deploy && mkdir /tmp/ra-deploy &&
  tar xzf /tmp/rust-admin-deploy.tgz -C /tmp/ra-deploy &&
  cd /tmp/ra-deploy && bash install.sh'
```

`install.sh` 幂等：重复执行即升级。数据库（`data/`）与密钥（`*.env`）保留，
旧配置文件先备份成 `*.bak.<时间戳>`。

## 按需发布（只发 / 只重启改过的组件）

```bash
./deploy/external-hz/push.sh                 # 默认：只发上次上线之后改过的组件
./deploy/external-hz/push.sh --plan          # 只预览会构建 / 重启哪些组件
./deploy/external-hz/push.sh --all           # 全量（老行为）
./deploy/external-hz/push.sh --only robodog-web,zentai-server
./deploy/external-hz/push.sh --since <commit> # 手工指定基线
```

怎么算「改过的」：`install.sh` 每次上线把 commit 写到目标机
`/opt/hz/rust-admin/DEPLOY_REV`，`push.sh` ssh 读回来当基线，交给
`build.sh --since` 做 `git diff <rev>`（含工作区未提交 + 未跟踪文件），再按目录
映射成组件：

| 组件 | 对应目录 | 安装内容 |
| --- | --- | --- |
| `zentai-server` | `backend/src`、`backend/migrations`、`backend/Cargo.*`、`config/zentai.config.toml`、其 unit | 二进制 + migrations + 配置 |
| `zentai-web` | `frontend/` | `zentai/web/` 静态产物 |
| `robodog-server` | `business/server/`、`config/robodog.server.toml`、其 unit | 二进制 + migrations + 配置 |
| `robodog-web` | `business/web/` | `robodog/web/` 静态产物 |
| `mediamtx` | `deploy/external-hz/mediamtx/`、其 unit | SFU 二进制 + 渲染后的 yml |
| （meta） | `install.sh` / `build.sh` / `push.sh` / 客户端配置样例 | 只随包上传，**不重启任何服务** |

要点：

- 发布包里的 `MANIFEST` 写清本次组件；`install.sh` 据此**只停 / 只装 / 只重启**那几个
  服务 —— 改个控制台前端不会再顺手重启 mediamtx（视频流）和另一个后端（设备 WS）。
  没有 `MANIFEST` 的老包 / 手工组包 = 全量，行为与以前一致。
- 只改了 `deploy/external-hz/` 里的脚本时，仍会打一个 `components=` 为空的小包
  上传（安装脚本是随包在服务器上直接执行的），只做目录 / 密钥 / 证书的幂等检查，
  不重启服务。
- `business/client/`、`business/backpack_dashboard/`、`deploy/backpack*/` 的改动
  **不在这一套发布里**（板端现场单独发），`build.sh` 会把这些文件列出来只提示不打包。
- 读不到 `DEPLOY_REV`（首次发布 / 换机器）或显式 `--all` → 全量，不会漏东西。
- 体积差很大：全量包 ~90MB（mediamtx 56MB + 两个二进制），只发 `robodog-web` 约 3MB。

## 背包视频的 WebRTC 出口（mediamtx）

板端 `backpack-relay` 把 6 路流按需推到平台 mediamtx（RTSP/TCP），浏览器用 WHEP 拉。
**这是平台中继唯一的媒体通路**（2026-11-19 删除了 FLV over WS 那条备路），所以
`ROBODOG_MEDIAMTX_URL` + 8554/8189 放通是**必需项**，不是可选的优化。
`install.sh` 会一并安装并渲染配置：

```text
/opt/hz/rust-admin/
├── mediamtx.env                  # MEDIAMTX_PUBLISH_PASS（600，口令的唯一真源）
├── mediamtx-publish-url.txt      # 给板端抄的 RELAY_RTSP_URL（600）
└── mediamtx/
    ├── mediamtx                 # 官方静态二进制（发布包里带，目标机不联网）
    └── mediamtx.yml             # 由 deploy/external-hz/mediamtx/mediamtx.yml 渲染（0640）
```

- 配置模板在 `mediamtx/mediamtx.yml`（进 git 的版本没有口令，占位符 `__PUBLISH_PASS__` /
  `__PUBLIC_HOST__`）；`MEDIAMTX_PUBLIC_HOST` 环境变量可覆盖公网地址（默认 39.107.55.13）。
- 关键两条：`webrtcIPsFromInterfaces: false` + `webrtcAdditionalHosts: ["39.107.55.13"]`。
  这台机器是 **EIP + NAT**，网卡上只有 `172.29.62.144`；不显式告诉它公网地址，
  它会把内网 IP 当 ICE 候选发给浏览器 → 协商成功但没画面。
- 排障：`curl -s 127.0.0.1:9997/v3/paths/list`（`publisher` / `readers` / `bytesReceived`）、
  `journalctl -u mediamtx -f`。
- 板端接入与故障对照表见 `business/docs/backpack-video-integration.md` §7。

## 目录布局

```text
/opt/hz/rust-admin/
├── zentai.env                     # APP_JWT_SECRET / APP_DOG__BUSINESS_API_TOKEN（600）
├── robodog.env                    # ROBODOG_JWT_SECRET / ROBODOG_SERVICE_TOKEN /
│                                  # （可选）ROBODOG_WECOM_WEBHOOK：企业微信告警地址兜底，
│                                  #   一般直接在控制台「系统设置」里填，不用改这个文件
├── client.toml.example            # 机器狗客户端要用的配置片段
├── zentai/
│   ├── x-rust                     # 中台二进制（静态）
│   ├── config/config.toml
│   ├── migrations/                # 启动时从工作目录读取并执行
│   ├── web/                       # frontend/dist
│   └── data/{users.db,device_uploads/}
└── robodog/
    ├── robodog-ops-server         # 业务平台二进制（静态）
    ├── server.toml
    ├── migrations/
    ├── web/                       # business/web/dist
    └── data/{robodog.db,map_ingest/}
```

## 运维

```bash
systemctl status rust-admin-zentai rust-admin-robodog
journalctl -u rust-admin-zentai -f
journalctl -u rust-admin-robodog -f
systemctl restart rust-admin-zentai        # 会话在 auth_token 表里，重启/升级不掉线
# 注意：在 auth_token 表上线（token_store = "sqlite"）之前的那次升级仍会掉一次线，
# 之后不再受重启影响。zentai.config.toml 每次升级会被覆盖，里面已固定 sqlite。
```

## 机器狗客户端

现场机器人上的 `business/client/client.toml` 指向外网地址。**2026-11-26 起公网明文
`3008` 已关闭，只留 https `3443`**，所以设备走 `wss://`，并把平台自签证书钉住：

```toml
[server]
url = "wss://39.107.55.13:3443"
tls_ca = "/etc/robodog/platform.crt"    # 平台 /opt/hz/rust-admin/tls/server.crt 拷过来
```

`[robot] host` 仍是机器狗自己的内网地址（默认 `192.168.234.234`），不受影响。
也可以只用命令行 / 环境变量覆盖、不改文件：

```bash
ROBODOG_SERVER_TLS_CA=/etc/robodog/platform.crt \
  cargo run -- --server wss://39.107.55.13:3443      # 其余参数按现场需要
```

⚠️ **没有「跳过证书校验」这个开关**（故意的：设备令牌就走这条 WS）。平台换证书
（重新生成 `tls/server.crt`）就把新文件再拷一次到板端 `/etc/robodog/platform.crt` 并
`systemctl restart robodog-device-client`；没换就不用动。

## 已验证（2026-11-12 首次上线）

- `GET http://39.107.55.13:3007/` → 200，前端 index.html；`/static/js/*` 命中长缓存 + gzip（2.7MB → 913KB）；
- 深链 `/dogDevice` → 200（SPA 回落）；`/api/不存在` → 404 JSON（不会被回落成 HTML）；
- 登录 `POST /api/token`（前端 AES 加密密码）→ 返回 access/refresh token（落 `auth_token` 表，重启不掉线）、错误 token 401；
- 业务平台 `GET :3008/api/health` → 200；控制台首页 200；
- 业务平台反向控制信道已连上中台：`ws://127.0.0.1:3007/api/dogDevice/control-plane/ws`；
- 模拟客户端从外网连 `ws://39.107.55.13:3008/ws/device` 注册成功，设备自动同步到中台台账。
