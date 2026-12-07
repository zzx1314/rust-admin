# `.236` 背包机（192.168.41.236）的 frpc（公网 3002 → 本机 ssh 22）

第二台背包机（实验室那台，SN `0202222672400046`）与 `.246` 一样需要外网运维入口：
它只在现场/实验室 Wi-Fi 内网可达，开发机不在同一网段时完全失联。这里复用**已有的公网
frps**（`39.107.55.13:8090`，`/root/frp/frp_0.68.0_linux_amd64/frps.toml` 只配了
`bindPort = 8090`，**没有 auth.token**）做反向隧道：

```
ssh -p 3002 root@39.107.55.13   →   frps:3002   →   .236 的 frpc   →   127.0.0.1:22
```

`.246` 占的是 `3006`，两台各占一个端口，互不影响。

## 端口为什么是 3002

阿里云安全组只放通 **3000~3007 / 3443**（2026-12-02 实测：3012 及以上从公网超时，
3002 / 3005 返回 refused = 放通但没人监听）。已占用的：`3000/3001/3003/3004/3006/3007`。
`3005` 在 `deploy/README.md` 里记为「同机其它业务占用」，所以这台取 **`3002`**。
要换端口就改 `frpc.toml` 的 `remotePort`，并确认安全组放通。

## 文件

| 文件 | 板端位置 | 说明 |
| --- | --- | --- |
| `frpc.toml` | `/etc/frp/frpc.toml`（600） | frps 地址 + `backpack-236-ssh` 代理 |
| `frpc.service` | `/etc/systemd/system/frpc.service` | `Restart=always`，随开机自启 |

二进制：`/opt/frp/frpc`（frp **v0.68.0**，必须与公网 `frps` 版本一致）。

## 安装 / 升级

`.236` 上不了 GitHub，**在开发机拿 aarch64 包再 scp**；最快的是直接从 `.246` 抄一份
（同版本、同架构）：

```bash
# 开发机（.246 走 4G 反向隧道）
ssh -p 3006 root@39.107.55.13 'cat /opt/frp/frpc' > /tmp/frpc
scp /tmp/frpc root@192.168.41.236:/tmp/frpc          # 或走下面的 3002 隧道
ssh root@192.168.41.236 '
  install -Dm755 /tmp/frpc /opt/frp/frpc && rm -f /tmp/frpc &&
  install -m600 /etc/frp/frpc.toml   # 见下
  systemctl daemon-reload && systemctl restart frpc'

# 首次安装
scp deploy/backpack-236-frpc/frpc.toml  root@192.168.41.236:/etc/frp/frpc.toml
scp deploy/backpack-236-frpc/frpc.service root@192.168.41.236:/etc/systemd/system/
ssh root@192.168.41.236 'chmod 600 /etc/frp/frpc.toml && systemctl daemon-reload &&
  systemctl enable --now frpc'
```

> 也可以照 `deploy/backpack-246-frpc/README.md` 的做法从 GitHub 下
> `frp_0.68.0_linux_arm64.tar.gz`（开发机可能要 `export https_proxy=http://127.0.0.1:7890`）。

## 验证

```bash
# 板子
ssh root@192.168.41.236 'journalctl -u frpc -n 20 --no-pager'
#   要看到：login to server success → proxy added: [backpack-236-ssh] → start proxy success

# 公网机器
ss -lntp | grep 3002        # 在 39.107.55.13 上，frps 监听 [::]:3002

# 任意外网机器
ssh -p 3002 root@39.107.55.13 'hostname; ip -4 addr show wlp4s0 | grep inet'
#   → ubuntu-arm64 + 192.168.41.236/22
```

⚠️ **所有背包机的 hostname 都叫 `ubuntu-arm64`**（厂商镜像原样），靠端口 + 网卡 IP 区分：
`3006` = `192.168.41.246`（现场那台），`3002` = `192.168.41.236`（这台）。
需要更好认就把这台改成 `backpack-236`（`hostnamectl set-hostname`），不影响任何服务。

### 先确认自己登的是哪一台（2026-12-07）

3002 是 **`.236` 与 `.170` 共用**的远端端口（两台同时在线只有先连上 frps 的那台占住，另一台
`journalctl -u frpc` 里是 `port already used`），而所有背包机的 `hostname` / `client.toml` 都一样。
登进去先读 SN 分区再动手：

```bash
sudo cat /dev/mmcblk0p5 | strings | head -1   # 0202222672400046 = .236
ip -4 -o addr show | grep -v 127.0.0.1         # .236: eth0 192.168.234.200 + 4G enx…
```

SN 与端口对照表、2026-12-07 实测（3002 上当时是 `.236`；`.246`/`3006`、`.249`/`3005` 隧道均未建立）、
以及登录命令（`ssh -p 3002 root@39.107.55.13`）见 [`../README.md`](../README.md) 的
「按 SN 认机器 / 隧道实测」。SN 不对就别在上面改东西。

⚠️ 隧道里**只走 key 登录**（frps 没配 `auth.token`，别在隧道里传明文密码）。
这台机器的 `/root/.ssh/authorized_keys` 已含开发机的 `id_ed25519.pub`。
