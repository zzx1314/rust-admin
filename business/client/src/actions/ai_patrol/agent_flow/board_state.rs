//! 板端状态机自愈：`status.running` 与 `start` 判据打架（running 但进程没了）、
//! 以及 `config` 打在已停的板端上回退成 `start`。

use super::super::*;
use super::support::*;

/// 现场事故回归（2026-12-03 09:49，`TK-1202-28` 航点「新航点 2」）：
///
///     AI 识别窗口结束：启动失败: 识别已在运行，请先停止（上报 0 类目标，客户端回报 0）
///
/// 板端的上一次 `stop` 还没收完尾（或推理进程自己崩了），状态停在
/// `state == "running"` 而进程已经没了：`/api/detect/status` 报 `running=false`
/// （平台据此算出 `action = start`），`/api/detect/start` 却回「识别已在运行」。
/// 客户端必须自己把板端那半个会话停掉重开，而不是把这个航点的 AI 整个丢掉。
#[tokio::test]
async fn board_state_says_running_while_the_process_is_gone_is_recovered() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    // 现场现场：state=running（start 会拒绝），但推理进程已经没了（status.running=false）
    let agent = spawn_stateful_agent(calls.clone(), "running", false).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, mut rx) = mpsc::channel(16);

    ai.start(&tx, start_payload(1, false)).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(8)).await;

    let kinds: Vec<String> = calls
        .lock()
        .await
        .iter()
        .map(|(kind, _)| kind.clone())
        .collect();
    assert_eq!(
        kinds,
        ["start", "stop", "start", "config", "stop"],
        "start 被拒 → 停掉残留 → 重开 → 停稳后登记计划 → 收尾停识别"
    );
    assert!(
        messages
            .iter()
            .any(|(kind, payload)| kind == "ai_detect" && payload["label"] == "extinguisher"),
        "补救回来的窗口要能正常上报检出: {messages:?}"
    );
    let end = messages
        .iter()
        .find(|(kind, _)| kind == "ai_end")
        .map(|(_, payload)| payload.clone())
        .expect("要收尾");
    assert!(
        !end["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("启动失败"),
        "窗口不能因为板端状态不一致就判启动失败: {end}"
    );
}

/// 反向：平台按 `ai_point.agentRunning=true` 下发了 `config`（复用已开的识别），
/// 但那一眼之后操作员把识别停了 —— 热更新回「识别未运行」，要改走 `start` 重开，
/// 而不是让这个航点的识别窗口空着。
#[tokio::test]
async fn config_on_a_stopped_board_falls_back_to_start() {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_stateful_agent(calls.clone(), "stopped", false).await;
    let ai = Arc::new(AiPatrol::new(agent, true));
    let (tx, mut rx) = mpsc::channel(16);

    ai.start(&tx, start_payload(1, true)).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(8)).await;

    let kinds: Vec<String> = calls
        .lock()
        .await
        .iter()
        .map(|(kind, _)| kind.clone())
        .collect();
    assert_eq!(
        kinds,
        ["config", "start", "config"],
        "热更新被拒 → 改走 start → 停稳后登记计划；`wasRunning=true` 时收尾不停识别"
    );
    assert!(
        messages.iter().any(|(kind, _)| kind == "ai_detect"),
        "补救回来的窗口要能正常上报检出: {messages:?}"
    );
}
