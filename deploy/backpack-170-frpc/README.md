# `.170` 背包机的 frpc（公网 3002 → 本机 ssh 22）

`192.168.40.170` 只在实验室 Wi-Fi 内网可达，开发机不在同一网段时完全失联。这里用**已有的
公网 frps**（`39.107.55.13:8090`）做一条反向隧道：

```
ssh -p 3002 root@39.107.55.13   →   frps    →   .170 的 frpc   →   127.0.0.1:22
```

- 公网侧：`39.107.55.13:3002`（阿里云安全组只放通 **3000~3007**，3009+ SYN 直接被丢）
- 内网侧：`.170` 的 `frpc`（`aarch64` v0.68.0），出网**只有 Wi-Fi**（这台 4G 没 SIM），
  和视频中继 / 设备心跳同一条链路
- frps 侧没有配 `auth.token`，**别在隧道里传明文密码**——隧道只走 key 登录

⚠️ **端口冲突风险**：`3006` = `.246`（现场）、`3005` = `.249`、`3002` = `.236`（实验室，当前离线）。
安全组只开 3000~3007，没有多余的端口号，所以这台先用 `.236` 的 **3002**：
两台同时在线时只有一台能占住远端端口（后连的那台 frps 回
`port already used`，日志在 `journalctl -u frpc`）。真要同时用，得在阿里云安全组再放一个
端口（`3008` 已被业务平台占用，`3007` 是中台），然后改本目录 `frpc.toml` 的 `remotePort`。

## 文件

| 文件 | 板端位置 | 说明 |
| --- | --- | --- |
| `frpc.toml` | `/etc/frp/frpc.toml`（600） | 服务端地址 + `backpack-170-ssh` 代理 |
| `frpc.service` | `/etc/systemd/system/frpc.service` | `Restart=always`，随开机自启 |

二进制：`/opt/frp/frpc`（frp **v0.68.0**，必须与公网 `frps` 版本一致）。

## 安装 / 升级

板子能上 GitHub 时可直接下载；不能时在开发机下载 `arm64` 包再 scp（注意别拿公网那份 `amd64`）：

```bash
curl -fLO https://github.com/fatedier/frp/releases/download/v0.68.0/frp_0.68.0_linux_arm64.tar.gz
tar xzf frp_0.68.0_linux_arm64.tar.gz
scp frp_0.68.0_linux_arm64/frpc root@192.168.40.170:/tmp/frpc.new
scp deploy/backpack-170-frpc/frpc.toml root@192.168.40.170:/etc/frp/frpc.toml
scp deploy/backpack-170-frpc/frpc.service root@192.168.40.170:/etc/systemd/system/

# .170
install -m 755 /tmp/frpc.new /opt/frp/frpc && rm -f /tmp/frpc.new
chmod 600 /etc/frp/frpc.toml
/opt/frp/frpc -v            # 0.68.0
systemctl daemon-reload
systemctl enable --now frpc
```

## 公网侧只留 key 登录（已配）

隧道进来的连接源地址是 `127.0.0.1`，所以：

```bash
# 板端：放开发机的公钥
install -d -m 700 /root/.ssh
cat id_ed25519.pub >> /root/.ssh/authorized_keys     # chmod 600

# /etc/ssh/sshd_config 末尾（Match 必须在文件末尾，不能塞进 sshd_config.d/*.conf）
Match Address 127.0.0.1
    PasswordAuthentication no
    KbdInteractiveAuthentication no

sshd -t && systemctl reload ssh
```

局域网直连（源地址是 `192.168.40.x`）仍可用密码；隧道只认 key。

## 验证

```bash
# .170
journalctl -u frpc -n 20 --no-pager       # login to server success / start proxy success
ip route get 39.107.55.13                 # via 192.168.40.254 dev wlp4s0（这台没有 4G）

# 公网机器
ss -lntp | grep 3002                      # frps 在 [::]:3002 监听

# 任意外网机器
ssh -p 3002 -i ~/.ssh/id_ed25519 root@39.107.55.13 'hostname'   # ubuntu-arm64
ssh -p 3002 root@39.107.55.13 'hostname'                        # 期望 Permission denied (publickey)
```

首次从新机器连要 `-o StrictHostKeyChecking=accept-new`，否则会报
`Host key verification failed`（`[39.107.55.13]:3002` 是另一台机器的 host key）。

## 排障

| 现象 | 原因 / 处理 |
| --- | --- |
| `ssh -p 3002` 卡住无响应 | frps 在监听但没有客户端：到 `.170` 看 `systemctl status frpc`；Wi-Fi 掉了就没有默认路由 |
| `Connection refused` | 隧道没建立（frps 上 3002 没有监听）→ frpc 日志里找 `login to server failed` |
| 日志 `port already used` | `.236`（3002）也上线了 → 改本目录 `frpc.toml` 的 `remotePort` 后 `systemctl restart frpc` |
| `ssh: Permission denied (publickey)` | 隧道是通的，问题在 `.170` 的 sshd 授权：`/root/.ssh/authorized_keys` |
| 启动即退出 | 二进制拿错了架构（`amd64` 装到 `aarch64` 上）；`file /opt/frp/frpc` 应为 `ARM aarch64` |

## 回滚 / 卸载

```bash
systemctl disable --now frpc
rm -f /etc/systemd/system/frpc.service /etc/frp/frpc.toml /opt/frp/frpc
systemctl daemon-reload
```

公网侧不用动：`frps.toml` 里没有 `allowPorts`（默认放开所有远端端口），
3002 只是被这条隧道占用、隧道一断就释放。
