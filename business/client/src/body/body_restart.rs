//! 平台「重启算法服务」：在设备客户端机上用密码 ssh 到运控机 `.1`，执行
//! `robot-launch restart dog_task`。
//!
//! 这是「强制接管也拿不回控制权」时的最后一步（`deploy/robodog-body.md` §10.5）：
//! `ctrl_source=3` 且近 5 分钟有 `13897 capability busy` / `13440` 时，本体里残留的
//! 任务 / 卡住的算法节点占着导航能力，平台侧已经没有更强的手段——只能把 `.1` 上的
//! `dog_task` 重启掉（不动 `motion_control`，腿不掉力，会一并清掉卡死的急停）。
//!
//! 三条约束：
//!
//! 1. 现场 `.234` / `.1` **只开密码登录**（`.246` 是跳板机），所以走 `SSH_ASKPASS`
//!    免交互（不依赖 `sshpass`）：密码写进一个 `0700` 的临时脚本，进程退出即删；
//!    明文**绝不进日志**，`--print-config` 也只打掩码；
//! 2. 远端命令是**固定模板**（`[body] restart_cmd`），平台下发的参数只有 `force`，
//!    不接受任意 shell（[`RestartJob::from_config`] 不拼任何用户输入）；
//! 3. 整条 ssh 最长 45s，**必须在后台任务里跑**：主循环还要能处理急停 / 摇杆 /
//!    心跳（见 `handlers::command`）。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::process::Command;

use robodog_device_client::core::config::Config;

/// 整条命令的超时上限：ssh 连接 8s + `robot-launch restart` 通常 1~3s。
const RESTART_TIMEOUT: Duration = Duration::from_secs(45);
/// ssh 建链超时（现场 `.1` 在机器人内网，正常几十毫秒）
const SSH_CONNECT_TIMEOUT_SECS: u8 = 8;
/// 回执里带回的 ssh 输出上限（避免 `robot-launch` 刷几百行把平台文案撑爆）
const OUTPUT_CLIP_CHARS: usize = 400;

/// 同一进程内并发调用时区分临时文件名
static ASKPASS_SEQ: AtomicU64 = AtomicU64::new(0);

/// 一次重启请求的全部输入（**owned**：要 move 进后台任务，不能借用 `Config`）
#[derive(Debug, Clone)]
pub struct RestartJob {
    host: String,
    user: String,
    password: String,
    cmd: String,
}

impl RestartJob {
    pub fn from_config(config: &Config) -> Self {
        Self {
            host: config.body_ssh_host.clone(),
            user: config.body_ssh_user.clone(),
            password: config.body_ssh_password.clone(),
            cmd: config.body_restart_cmd.clone(),
        }
    }

    /// 「载图前重启定位节点」这条（算法机 `.234` 的 `localization` egg）。
    ///
    /// `None` = 功能关着（`[body] restart_locate_before_load` 默认关）。
    /// 与上面那条**目标机不同**：`.1`（firefly）跑 `dog_task`，`.234`（robot）跑
    /// `localization`——两台的账号密码也不一样，所以单独一组配置。
    pub fn locate_from_config(config: &Config) -> Option<Self> {
        config.body_restart_locate_before_load.then(|| Self {
            host: config.body_locate_ssh_host.clone(),
            user: config.body_locate_ssh_user.clone(),
            password: config.body_locate_ssh_password.clone(),
            cmd: config.body_locate_restart_cmd.clone(),
        })
    }

    /// 目标机 + 账号（日志 / 错误文案用，不带密码）
    pub fn target(&self) -> String {
        format!("{}@{}", self.user, self.host)
    }

    /// 固定命令原文（日志用；不接受外部参数）
    pub fn command(&self) -> &str {
        &self.cmd
    }

    /// 执行固定命令，返回可读结论（成功 / 失败的 ssh 退出码与输出）。
    pub async fn restart(&self) -> Result<String, String> {
        validate(self)?;
        let askpass = create_askpass(&self.password)?;
        let output = run_ssh(self, &askpass.path).await?;
        describe_output(self, &output)
    }
}

/// 校验 ssh 目标与固定命令（防止配置把 `-oProxyCommand=…` 之类的东西拼进 argv）。
fn validate(job: &RestartJob) -> Result<(), String> {
    for (label, value) in [
        ("body.ssh_host", job.host.as_str()),
        ("body.ssh_user", job.user.as_str()),
    ] {
        if value.is_empty()
            || value.starts_with('-')
            || value
                .chars()
                .any(|ch| ch.is_whitespace() || ch == '@' || ch == '/')
        {
            return Err(format!(
                "{label} 不合法（{value:?}）：不能为空 / 不能以 - 开头 / 不能含空白、@ 或 /"
            ));
        }
    }
    let cmd = job.cmd.trim();
    if cmd.is_empty() {
        return Err("body.restart_cmd 为空：请在 [body] restart_cmd 配一条固定命令".to_string());
    }
    if job
        .cmd
        .chars()
        .any(|ch| ch == '\n' || ch == '\r' || ch == '\0')
    {
        return Err("body.restart_cmd 不能含换行 / NUL（只接受单条固定命令）".to_string());
    }
    if job.password.is_empty() {
        return Err(
            "body.ssh_password 为空：用 ROBODOG_BODY_SSH_PASSWORD 或 [body] ssh_password 配置"
                .to_string(),
        );
    }
    Ok(())
}

/// `SSH_ASKPASS` 脚本内容：把密码原样 `printf` 出去（密码里的单引号要转义）。
fn askpass_script(password: &str) -> String {
    format!(
        "#!/bin/sh\nprintf '%s\\n' {}\n",
        shell_single_quote(password)
    )
}

/// POSIX shell 单引号字符串（`'` → `'\''`）
fn shell_single_quote(raw: &str) -> String {
    let mut quoted = String::with_capacity(raw.len() + 2);
    quoted.push('\'');
    for ch in raw.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

/// `ssh` 的 argv（`setsid -w` 只是前缀，参数不变）。
///
/// `SSH_ASKPASS` 走环境变量，不在这里出现——密码文件路径也不该进日志。
fn ssh_args(job: &RestartJob) -> Vec<String> {
    vec![
        "-q".to_string(),
        "-o".to_string(),
        // 现场 `.1` 重装 / 换机后 host key 会变；这是内网运维通道，不写 known_hosts
        "StrictHostKeyChecking=no".to_string(),
        "-o".to_string(),
        "UserKnownHostsFile=/dev/null".to_string(),
        "-o".to_string(),
        format!("ConnectTimeout={SSH_CONNECT_TIMEOUT_SECS}"),
        "-o".to_string(),
        "PreferredAuthentications=password".to_string(),
        "-o".to_string(),
        "PubkeyAuthentication=no".to_string(),
        format!("{}@{}", job.user, job.host),
        job.cmd.clone(),
    ]
}

/// 临时密码脚本：文件一删，密码就不在盘上了。
struct Askpass {
    path: PathBuf,
}

impl Drop for Askpass {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(unix)]
fn create_askpass(password: &str) -> Result<Askpass, String> {
    use std::os::unix::fs::OpenOptionsExt;

    let path = std::env::temp_dir().join(format!(
        "robodog-askpass-{}-{}.sh",
        std::process::id(),
        ASKPASS_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(&path)
        .map_err(|error| {
            format!(
                "创建 SSH_ASKPASS 临时文件失败（{}）：{error}",
                path.display()
            )
        })?;
    file.write_all(askpass_script(password).as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("写入 SSH_ASKPASS 临时文件失败：{error}"))?;
    Ok(Askpass { path })
}

#[cfg(not(unix))]
fn create_askpass(_password: &str) -> Result<Askpass, String> {
    Err("密码 ssh 只在 Linux / macOS 上支持（需要 /bin/sh 与 SSH_ASKPASS）".to_string())
}

/// 跑 ssh：优先 `setsid -w`（老版本 OpenSSH 只有在没有控制终端时才用 `SSH_ASKPASS`），
/// 没有 util-linux 时退回裸 `ssh`（`SSH_ASKPASS_REQUIRE=force` 已能强制使用）。
async fn run_ssh(job: &RestartJob, askpass: &Path) -> Result<std::process::Output, String> {
    let args = ssh_args(job);
    let mut setsid = Command::new("setsid");
    setsid.arg("-w").arg("ssh").args(&args);
    prepare(&mut setsid, askpass);
    match setsid.spawn() {
        Ok(child) => wait(child).await,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut ssh = Command::new("ssh");
            ssh.args(&args);
            prepare(&mut ssh, askpass);
            let child = ssh.spawn().map_err(|error| {
                format!("无法启动 ssh（.246 上是否装了 openssh-client？）：{error}")
            })?;
            wait(child).await
        }
        Err(error) => Err(format!("无法启动 setsid：{error}")),
    }
}

fn prepare(command: &mut Command, askpass: &Path) {
    command
        .env("SSH_ASKPASS", askpass)
        .env("SSH_ASKPASS_REQUIRE", "force")
        // 没有 DISPLAY 时部分 OpenSSH 版本会跳过 askpass
        .env("DISPLAY", ":0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // 超时 / 任务被取消时别把 ssh 留在后台
        .kill_on_drop(true);
}

async fn wait(child: tokio::process::Child) -> Result<std::process::Output, String> {
    match tokio::time::timeout(RESTART_TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => Err(format!("等待 ssh 退出失败：{error}")),
        Err(_) => Err(format!(
            "执行超时（{}s 没返回）：`robot-launch` 可能卡住了，去 .1 上看 `robot-launch list`",
            RESTART_TIMEOUT.as_secs()
        )),
    }
}

/// 把 ssh 的结果翻译成给运维看的一句话（失败时带常见原因）。
fn describe_output(job: &RestartJob, output: &std::process::Output) -> Result<String, String> {
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let destination = format!("{}@{}", job.user, job.host);
    if output.status.success() {
        let mut message = format!(
            "已在 {destination} 执行 `{}`：重启通常 10~20 秒生效，平台会看到 sdk_node / estop / \
             ctrl_source 重新上报",
            job.cmd
        );
        if !stdout.is_empty() {
            message.push_str(&format!("；ssh 输出：{}", clip(&stdout)));
        }
        return Ok(message);
    }

    let code = output
        .status
        .code()
        .map(|code| code.to_string())
        .unwrap_or_else(|| "被信号终止".to_string());
    let detail = clip(if stderr.is_empty() { &stdout } else { &stderr });
    let hint = if detail.contains("Permission denied")
        || detail.contains("Authentication failed")
        || detail.contains("Too many authentication failures")
    {
        "（密码不对 / 账号被禁用：检查 [body] ssh_password 或 ROBODOG_BODY_SSH_PASSWORD）"
    } else if detail.contains("Name or service not known")
        || detail.contains("Could not resolve")
        || detail.contains("Connection timed out")
        || detail.contains("No route to host")
        || detail.contains("Connection refused")
    {
        "（.246 连不到 .1：检查 [body] ssh_host 与机器人内网 / 网线）"
    } else if detail.contains("command not found") {
        "（.1 上没有这个命令：检查 [body] restart_cmd 与 robot-launch 是否装了）"
    } else {
        ""
    };
    Err(format!(
        "重启算法服务失败（ssh 退出码 {code}）：{detail}{hint}"
    ))
}

/// 按字符截断（中文不会被切成半个字）
fn clip(raw: &str) -> String {
    if raw.chars().count() <= OUTPUT_CLIP_CHARS {
        return raw.to_string();
    }
    let mut clipped: String = raw.chars().take(OUTPUT_CLIP_CHARS).collect();
    clipped.push('…');
    clipped
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job<'a>(host: &'a str, user: &'a str, password: &'a str, cmd: &'a str) -> RestartJob {
        RestartJob {
            host: host.to_string(),
            user: user.to_string(),
            password: password.to_string(),
            cmd: cmd.to_string(),
        }
    }

    fn output(code: i32, stdout: &str, stderr: &str) -> std::process::Output {
        std::process::Output {
            status: exit_status(code),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    fn exit_status(code: i32) -> std::process::ExitStatus {
        use std::os::unix::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(code << 8)
    }

    /// 密码里的单引号不能把脚本拼坏（`printf '%s\n' 'a'\''b'`）
    #[test]
    fn askpass_script_escapes_single_quotes() {
        let script = askpass_script("a'b");
        assert_eq!(script, "#!/bin/sh\nprintf '%s\\n' 'a'\\''b'\n");
    }

    /// 目标 / 固定命令的护栏：不接受 `-oProxyCommand=…`、多行命令、空密码
    #[test]
    fn rejects_unsafe_or_empty_targets() {
        let bad_host = job("-oProxyCommand=curl evil", "firefly", "firefly", "true");
        assert!(validate(&bad_host).is_err());
        let bad_user = job("192.168.234.1", "fire fly", "firefly", "true");
        assert!(validate(&bad_user).is_err());
        let newline = job("192.168.234.1", "firefly", "firefly", "true\nrm -rf /");
        assert!(validate(&newline).is_err());
        let no_password = job("192.168.234.1", "firefly", "", "true");
        assert!(validate(&no_password).is_err());
        assert!(
            validate(&job(
                "192.168.234.1",
                "firefly",
                "firefly",
                "robot-launch restart dog_task"
            ))
            .is_ok()
        );
    }

    /// argv 里只有目标与**固定**命令，密码 / askpass 路径都不出现
    #[test]
    fn ssh_args_end_with_the_fixed_command() {
        let args = ssh_args(&job(
            "192.168.234.1",
            "firefly",
            "s3cret",
            "robot-launch restart dog_task",
        ));
        assert_eq!(
            args[args.len() - 2..],
            [
                "firefly@192.168.234.1".to_string(),
                "robot-launch restart dog_task".to_string()
            ]
        );
        assert!(!args.iter().any(|arg| arg.contains("s3cret")));
        assert!(args.contains(&"PreferredAuthentications=password".to_string()));
    }

    /// 认证失败要指向密码配置，而不是让运维去猜
    #[test]
    fn auth_failure_points_at_the_password_setting() {
        let error = describe_output(
            &job("192.168.234.1", "firefly", "xxx", "true"),
            &output(
                255,
                "",
                "firefly@192.168.234.1: Permission denied (publickey,password).",
            ),
        )
        .expect_err("ssh 失败必须是 Err");
        assert!(error.contains("ssh_password"), "{error}");
        assert!(error.contains("Permission denied"), "{error}");
    }

    /// 成功回执写清目标 / 命令 / 生效时间，方便控制台直接展示
    #[test]
    fn success_reports_target_and_command() {
        let message = describe_output(
            &job(
                "192.168.234.1",
                "firefly",
                "xxx",
                "robot-launch restart dog_task",
            ),
            &output(0, "restart dog_task ok", ""),
        )
        .expect("退出码 0 应为 Ok");
        assert!(message.contains("firefly@192.168.234.1"), "{message}");
        assert!(
            message.contains("robot-launch restart dog_task"),
            "{message}"
        );
        assert!(message.contains("10~20 秒"), "{message}");
        assert!(message.contains("restart dog_task ok"), "{message}");
    }

    /// 「载图前重启定位节点」默认关：不给配置就不该凭空去 ssh 打机器
    #[test]
    fn locate_restart_is_off_by_default() {
        use robodog_device_client::core::config::{CliArgs, Config, EnvConfig, FileConfig};
        let config = Config::resolve(
            &FileConfig::default(),
            &EnvConfig::default(),
            &CliArgs {
                device_id: Some("TEST-DEVICE".to_string()),
                ..CliArgs::default()
            },
            None,
        )
        .expect("测试配置应能解析");
        assert!(!config.body_restart_locate_before_load);
        assert!(RestartJob::locate_from_config(&config).is_none());
    }

    /// 打开后目标机是**算法机 `.234`**（`localization` egg），不是 `.1` 的 `dog_task`
    #[test]
    fn locate_restart_targets_the_algorithm_machine() {
        use robodog_device_client::core::config::{
            BodySection, CliArgs, Config, EnvConfig, FileConfig,
        };
        let file = FileConfig {
            body: BodySection {
                restart_locate_before_load: Some(true),
                ..BodySection::default()
            },
            ..FileConfig::default()
        };
        let config = Config::resolve(
            &file,
            &EnvConfig::default(),
            &CliArgs {
                device_id: Some("TEST-DEVICE".to_string()),
                ..CliArgs::default()
            },
            None,
        )
        .expect("测试配置应能解析");
        let job = RestartJob::locate_from_config(&config).expect("开了就该有这条");
        assert_eq!(job.host, "192.168.234.234");
        assert_eq!(job.user, "robot");
        assert_eq!(job.cmd, "robot-launch restart localization");
        assert_eq!(job.target(), "robot@192.168.234.234");
        // `.1` 那条（平台「重启算法服务」）不能被它改掉
        assert_eq!(config.body_ssh_host, "192.168.234.1");
        assert_eq!(config.body_restart_cmd, "robot-launch restart dog_task");
    }
}
