# `.249` 背包机（192.168.41.249）的 frpc（公网 3005 → 本机 ssh 22）

第三台背包机，与 `.246` / `.236` 一样需要外网运维入口：它只在现场/实验室 Wi-Fi 内网
可达，开发机不在同一网段时完全失联。复用**已有的公网 frps**
（`39.107.55.13:8090`，`/root/frp/frp_0.68.0_linux_amd64/frps.toml` 只配了
`bindPort = 8090`，**没有 auth.token**）：

```
ssh -p 3005 root@39.107.55.13   →   frps:3005   →   .249 的 frpc   →   127.0.0.1:22
```

## 端口为什么是 3005

阿里云安全组只放通 **3000~3007 / 3443**（3012 及以上从公网超时）。2026-12-03 实测占用：

| 端口 | 谁 |
| --- | --- |
| 3000 / 3003 / 3004 | frps 上其它代理（`rust-admin-backend` / `test-tcp` 等） |
| 3001 | docker（happy chat） |
| 3007 | 中台 `x-rust` |
| 3008 / 3443 | 业务平台（http / https） |
| 3002 | `.236`（`deploy/backpack-236-frpc/frpc.toml`，当时未连） |
| 3006 | `.246`（`deploy/backpack-246-frpc/frpc.toml`，当时未连） |

`.236` / `.246` 随时可能重新上线占回 3002 / 3006，所以这台取 **3005**。
要换端口就改 `frpc.toml` 的 `remotePort`，并确认安全组放通、frps 上没人监听。

## 文件

| 文件 | 板端位置 | 说明 |
| --- | --- | --- |
| `frpc.toml` | `/etc/frp/frpc.toml`（600） | frps 地址 + `backpack-249-ssh` 代理 |
| `frpc.service` | `/etc/systemd/system/frpc.service` | `Restart=always`，随开机自启 |

二进制：`/opt/frp/frpc`（frp **v0.68.0**，必须与公网 `frps` 版本一致，
`sha256 f443f046…621448`）。

⚠️ 公网机器上那份 `frp_0.68.0_linux_arm64.tar.gz` 是**截断的**（1.5MB，`tar` 报
`unexpected end of file`），别从那里拷；用开发机从 GitHub 下：

```bash
curl -sSL -o /tmp/frp_arm64.tar.gz \
  https://github.com/fatedier/frp/releases/download/v0.68.0/frp_0.68.0_linux_arm64.tar.gz
tar xzf /tmp/frp_arm64.tar.gz -C /tmp        # → /tmp/frp_0.68.0_linux_arm64/frpc
scp /tmp/frp_0.68.0_linux_arm64/frpc root@192.168.41.249:/tmp/frpc
```

## 安装 / 升级

```bash
# 首次安装（在开发机）
scp deploy/backpack-249-frpc/frpc.toml deploy/backpack-249-frpc/frpc.service root@192.168.41.249:/tmp/
ssh root@192.168.41.249 '
  install -Dm755 /tmp/frpc /opt/frp/frpc &&
  install -d -m755 /etc/frp &&
  install -m600 /tmp/frpc.toml /etc/frp/frpc.toml &&
  install -m644 /tmp/frpc.service /etc/systemd/system/frpc.service &&
  systemctl daemon-reload && systemctl enable --now frpc'

# 只换二进制（升级）
scp /tmp/frp_0.68.0_linux_arm64/frpc root@192.168.41.249:/tmp/frpc
ssh root@192.168.41.249 'install -m755 /tmp/frpc /opt/frp/frpc && systemctl restart frpc'
```

⚠️ **隧道里只走 key 登录**（frps 没配 `auth.token`，别在隧道里传明文密码）。
`/root/.ssh/authorized_keys` 已加开发机的 `id_ed25519.pub`。

为了不让弱口令被公网爆破，`/etc/ssh/sshd_config` **末尾**加了（2026-12-03，备份 `sshd_config.bak-*`）：

```
# frpc 隧道（frps → frpc → 127.0.0.1:22）的连接源地址都是回环
Match Address 127.0.0.1
    PasswordAuthentication no
    KbdInteractiveAuthentication no
```

效果（实测）：隧道（`-p 3005`）只认 key，密码登录回 `Permission denied (publickey)`；
局域网直连 `ssh root@192.168.41.249` 的密码登录不受影响。
⚠️ 加这段之前先把开发机公钥写进 `authorized_keys`，否则会把自己锁在隧道外。

## 验证

```bash
# 板子
ssh root@192.168.41.249 'journalctl -u frpc -n 20 --no-pager'
#   要看到：login to server success → proxy added: [backpack-249-ssh] → start proxy success

# 公网机器
ssh root@39.107.55.13 'ss -lntp | grep 3005'      # frps 监听 [::]:3005

# 任意外网机器（无需密码）
ssh -p 3005 root@39.107.55.13 'hostname; ip -4 addr show wlp4s0 | grep inet'
#   → ubuntu-arm64 + 192.168.41.249/22
```

三台板子 hostname 都叫 `ubuntu-arm64`，靠端口 + `wlp4s0` 的 IP 区分：
`3006` = `.246`、`3002` = `.236`、`3005` = `.249`。
