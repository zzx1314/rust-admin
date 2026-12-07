//! 执行一条命令：`/bin/sh -lc "<command>"`，stdout / stderr 实时回传。
//!
//! 几条硬约束（都是现场踩过的）：
//!
//! 1. **进程组**：`process_group(0)` + `kill(-pid)` 一起杀。只 `child.kill()`
//!    会留下 `sh -c` 的子进程（`ping`、`tail -f`、`ffmpeg`），终端显示「已取消」，
//!    机器上那个进程还在跑。
//! 2. **stdin 接 `/dev/null`**：否则 `cat` / `read` 这类命令会一直等输入，把超时
//!    预算吃满。
//! 3. **输出有上限**：`yes` / `tail -f` 能在几秒内刷出几十 MB，既撑爆上行带宽也
//!    撑爆中台内存。超过 `max_bytes` 只计数、标 `truncated`，不再转发。
//! 4. **UTF-8 按字符边界切**：一次 read 可能正好切在一个汉字中间，直接
//!    `from_utf8_lossy` 会把一个汉字变成两个替换符，日志看上去像乱码。

use crate::wire::Frame;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

/// 一次执行请求（来自中台的 `exec` 帧，已校验 / 夹紧）。
#[derive(Debug, Clone)]
pub struct ExecSpec {
    pub exec_id: String,
    pub command: String,
    pub cwd: Option<String>,
    pub shell: String,
    pub timeout_secs: u64,
    pub max_output_bytes: usize,
}

/// 执行结论（回给中台的 `result` 帧）。
#[derive(Debug)]
pub struct Outcome {
    pub status: &'static str,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub duration_ms: i64,
    pub bytes: usize,
    pub truncated: bool,
}

/// 跑一条命令。`tx` 用来回传输出帧；`cancel` 由中台的 `cancel` 帧或连接断开触发。
pub async fn run(
    spec: ExecSpec,
    tx: mpsc::Sender<Frame>,
    mut cancel: oneshot::Receiver<()>,
) -> Outcome {
    let started = Instant::now();
    let failed = |error: String| Outcome {
        status: "failed",
        exit_code: None,
        error: Some(error),
        duration_ms: started.elapsed().as_millis() as i64,
        bytes: 0,
        truncated: false,
    };

    let mut command = Command::new(&spec.shell);
    command
        .arg("-lc")
        .arg(&spec.command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // 独立进程组：取消 / 超时时整组杀掉（含 sh 派生的子进程）
    #[cfg(unix)]
    command.process_group(0);
    if let Some(cwd) = spec.cwd.as_deref().filter(|cwd| !cwd.trim().is_empty()) {
        command.current_dir(cwd);
    }

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return failed(format!(
                "启动 {} 失败：{error}（检查 SHELL_AGENT_SHELL / SHELL_AGENT_CWD）",
                spec.shell
            ));
        }
    };
    let pid = child.id();

    let (out_tx, mut out_rx) = mpsc::channel::<(usize, Vec<u8>)>(128);
    if let Some(stdout) = child.stdout.take() {
        spawn_reader(stdout, 0, out_tx.clone());
    }
    if let Some(stderr) = child.stderr.take() {
        spawn_reader(stderr, 1, out_tx.clone());
    }
    drop(out_tx);

    let mut pump = Pump {
        exec_id: spec.exec_id.clone(),
        tx,
        seq: 0,
        bytes: 0,
        max_bytes: spec.max_output_bytes,
        truncated: false,
        connected: true,
        pending: [Vec::new(), Vec::new()],
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(spec.timeout_secs);
    // 先被谁触发的（取消 / 超时 / 断链）；只认第一次
    let mut stop_reason: Option<&'static str> = None;
    // 两个读取任务都结束了（管道 EOF）。⚠️ 必须用它把 `recv()` 分支关掉：
    // 通道关闭后 `recv()` 会**立刻**返回 `None`，在 `biased` 的 select 里它会一直
    // 抢在 `child.wait()` 前面，把 select 变成死循环（进程早就退出了，测试却挂住）。
    let mut readers_done = false;

    let wait_result = loop {
        tokio::select! {
            biased;
            _ = &mut cancel, if stop_reason.is_none() => {
                stop_reason = Some("cancelled");
                kill_group(pid);
            }
            _ = tokio::time::sleep_until(deadline), if stop_reason.is_none() => {
                stop_reason = Some("timeout");
                kill_group(pid);
            }
            message = out_rx.recv(), if !readers_done => {
                match message {
                    Some((stream, data)) => {
                        pump.push(stream, &data).await;
                        if !pump.connected {
                            // 中台连接断了：没人要这些输出了，别把命令留在机器上
                            stop_reason = Some("aborted");
                            kill_group(pid);
                        }
                    }
                    // 两个管道都 EOF：继续等进程退出（它可能还在写文件）
                    None => readers_done = true,
                }
            }
            exit = child.wait() => break exit,
        }
    };

    // 进程退出后把管道里剩下的输出捞干净（最多再等 300ms）
    let drain = async {
        while let Some((stream, data)) = out_rx.recv().await {
            pump.push(stream, &data).await;
        }
    };
    let _ = tokio::time::timeout(Duration::from_millis(300), drain).await;
    pump.flush().await;

    let duration_ms = started.elapsed().as_millis() as i64;
    let (exit_code, wait_error) = match wait_result {
        Ok(status) => (
            status
                .code()
                .or_else(|| signal_exit_code(&status)),
            None,
        ),
        Err(error) => (None, Some(format!("等待进程结束失败：{error}"))),
    };

    let (status, error) = match stop_reason {
        Some("cancelled") => ("cancelled", None),
        Some("timeout") => (
            "timeout",
            Some(format!(
                "命令超过 {} 秒未结束，已强制结束（含派生子进程）",
                spec.timeout_secs
            )),
        ),
        Some(_) => (
            "failed",
            Some("与中台的连接已断开，命令已被终止".to_string()),
        ),
        None => match (wait_error, exit_code) {
            (Some(error), _) => ("failed", Some(error)),
            (None, Some(0)) => ("succeeded", None),
            _ => ("failed", None),
        },
    };

    Outcome {
        status,
        exit_code,
        error,
        duration_ms,
        bytes: pump.bytes,
        truncated: pump.truncated,
    }
}

fn spawn_reader<R>(reader: R, stream: usize, tx: mpsc::Sender<(usize, Vec<u8>)>)
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut reader = BufReader::new(reader);
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send((stream, buf[..n].to_vec())).await.is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
}

#[cfg(unix)]
fn kill_group(pid: Option<u32>) {
    let Some(pid) = pid else { return };
    // 负的 pid = 这个进程组（`process_group(0)` 让子进程自成一组）
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}

#[cfg(not(unix))]
fn kill_group(_pid: Option<u32>) {}

#[cfg(unix)]
fn signal_exit_code(status: &std::process::ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    status.signal().map(|signal| 128 + signal)
}

#[cfg(not(unix))]
fn signal_exit_code(_status: &std::process::ExitStatus) -> Option<i32> {
    None
}

/// 输出转发器：编号、限流、UTF-8 边界都在这里。
struct Pump {
    exec_id: String,
    tx: mpsc::Sender<Frame>,
    seq: u64,
    bytes: usize,
    max_bytes: usize,
    truncated: bool,
    connected: bool,
    /// stdout / stderr 各自的半个 UTF-8 字符
    pending: [Vec<u8>; 2],
}

impl Pump {
    async fn push(&mut self, stream: usize, data: &[u8]) {
        if data.is_empty() || !self.connected {
            return;
        }
        self.bytes += data.len();
        let Some(text) = self.decode(stream, data) else {
            return;
        };
        if text.is_empty() {
            return;
        }
        self.seq += 1;
        if self.bytes > self.max_bytes {
            self.truncated = true;
            return;
        }
        let name = if stream == 1 { "stderr" } else { "stdout" };
        if self
            .tx
            .send(Frame::output(&self.exec_id, self.seq, name, &text))
            .await
            .is_err()
        {
            self.connected = false;
        }
    }

    /// 只输出完整的 UTF-8 字符：末尾不完整的字节留到下一次。
    fn decode(&mut self, stream: usize, data: &[u8]) -> Option<String> {
        let buffer = &mut self.pending[stream];
        buffer.extend_from_slice(data);
        match std::str::from_utf8(buffer) {
            Ok(text) => {
                let out = text.to_string();
                buffer.clear();
                (!out.is_empty()).then_some(out)
            }
            Err(error) if error.error_len().is_none() => {
                let valid = error.valid_up_to();
                let out = String::from_utf8_lossy(&buffer[..valid]).to_string();
                buffer.drain(..valid);
                (!out.is_empty()).then_some(out)
            }
            Err(_) => {
                let out = String::from_utf8_lossy(buffer).to_string();
                buffer.clear();
                (!out.is_empty()).then_some(out)
            }
        }
    }

    /// 收尾时把残留的半个字符（用替换符）也发出去，避免最后一段看不到。
    async fn flush(&mut self) {
        for stream in 0..2 {
            if self.pending[stream].is_empty() {
                continue;
            }
            let text = String::from_utf8_lossy(&self.pending[stream]).to_string();
            self.pending[stream].clear();
            if text.is_empty() || !self.connected {
                continue;
            }
            self.seq += 1;
            let name = if stream == 1 { "stderr" } else { "stdout" };
            if self
                .tx
                .send(Frame::output(&self.exec_id, self.seq, name, &text))
                .await
                .is_err()
            {
                self.connected = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(command: &str, timeout_secs: u64, max_output_bytes: usize) -> ExecSpec {
        ExecSpec {
            exec_id: "e1".to_string(),
            command: command.to_string(),
            cwd: None,
            shell: "/bin/sh".to_string(),
            timeout_secs,
            max_output_bytes,
        }
    }

    /// 收集输出帧，返回（stdout, stderr, 结论）
    async fn run_and_collect(mut spec: ExecSpec) -> (String, String, Outcome, Vec<u64>) {
        spec.exec_id = "e1".to_string();
        let (tx, mut rx) = mpsc::channel::<Frame>(64);
        let (_cancel_tx, cancel_rx) = oneshot::channel();
        let collector = tokio::spawn(async move {
            let mut stdout = String::new();
            let mut stderr = String::new();
            let mut seqs = Vec::new();
            while let Some(frame) = rx.recv().await {
                seqs.push(frame.payload["seq"].as_u64().unwrap_or(0));
                let data = frame.payload["data"].as_str().unwrap_or_default().to_string();
                if frame.payload["stream"] == "stderr" {
                    stderr.push_str(&data);
                } else {
                    stdout.push_str(&data);
                }
            }
            (stdout, stderr, seqs)
        });
        let outcome = run(spec, tx, cancel_rx).await;
        let (stdout, stderr, seqs) = collector.await.unwrap();
        (stdout, stderr, outcome, seqs)
    }

    #[tokio::test]
    async fn captures_stdout_stderr_and_exit_code() {
        let (stdout, stderr, outcome, _) =
            run_and_collect(spec("echo out; echo err >&2; exit 3", 10, 4096)).await;
        assert!(stdout.contains("out"), "{stdout}");
        assert!(stderr.contains("err"), "{stderr}");
        assert_eq!(outcome.status, "failed");
        assert_eq!(outcome.exit_code, Some(3));
    }

    #[tokio::test]
    async fn successful_command_is_succeeded() {
        let (stdout, _, outcome, seqs) =
            run_and_collect(spec("echo hello", 10, 4096)).await;
        assert_eq!(outcome.status, "succeeded");
        assert_eq!(outcome.exit_code, Some(0));
        assert!(stdout.contains("hello"));
        assert!(seqs.windows(2).all(|pair| pair[0] < pair[1]), "seq 必须递增");
    }

    #[tokio::test]
    async fn timeout_kills_the_whole_group() {
        let started = Instant::now();
        let (_, _, outcome, _) =
            run_and_collect(spec("echo start; sleep 30; echo never", 1, 4096)).await;
        assert_eq!(outcome.status, "timeout");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "超时必须真的杀掉进程，而不是等 sleep 自然结束"
        );
        assert!(outcome.error.unwrap_or_default().contains("1 秒"));
    }

    #[tokio::test]
    async fn cancel_stops_a_long_command() {
        let (tx, mut rx) = mpsc::channel::<Frame>(64);
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let task = tokio::spawn(run(spec("sleep 30", 60, 4096), tx, cancel_rx));
        // 等它真的起来，再取消
        tokio::time::sleep(Duration::from_millis(200)).await;
        cancel_tx.send(()).unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("cancel must not hang")
            .unwrap();
        assert_eq!(outcome.status, "cancelled");
        while rx.try_recv().is_ok() {}
    }

    #[tokio::test]
    async fn output_beyond_the_limit_is_truncated() {
        let (stdout, _, outcome, _) =
            run_and_collect(spec("for i in 1 2 3 4 5 6 7 8 9 10; do echo 0123456789; done", 10, 30))
                .await;
        assert!(outcome.truncated, "超过上限必须标记截断");
        assert!(stdout.len() < 200, "只转发上限以内的输出");
        assert!(outcome.bytes > 30);
    }

    #[tokio::test]
    async fn cwd_is_honoured() {
        let (stdout, _, outcome, _) = run_and_collect(ExecSpec {
            cwd: Some("/tmp".to_string()),
            ..spec("pwd", 10, 4096)
        })
        .await;
        assert_eq!(outcome.status, "succeeded");
        assert_eq!(stdout.trim(), "/tmp");
    }

    #[tokio::test]
    async fn broken_shell_reports_a_useful_error() {
        let outcome = {
            let (tx, _rx) = mpsc::channel::<Frame>(8);
            let (_cancel_tx, cancel_rx) = oneshot::channel();
            run(
                ExecSpec {
                    shell: "/definitely/not/a/shell".to_string(),
                    ..spec("true", 5, 4096)
                },
                tx,
                cancel_rx,
            )
            .await
        };
        assert_eq!(outcome.status, "failed");
        assert!(outcome.error.unwrap_or_default().contains("启动"));
    }
}
