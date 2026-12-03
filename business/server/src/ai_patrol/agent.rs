//! 调板端 Agent 启停识别（`POST /api/detect/*`）。

// 同一模块拆出来的几块共用一个词汇表（`Window` / `WindowConfig` / `Hit` …），
// 逐个列名只会在每次加类型时漏一个编译错误。
#[allow(clippy::wildcard_imports)]
use super::*;

/* ------------------------------- 启停 ------------------------------- */

pub(crate) async fn start_detect(
    client: &reqwest::Client,
    base: &str,
    body: &Value,
    was_running: bool,
) -> Result<(), String> {
    // 已在跑（操作员开的识别 / 上一个窗口没收干净）→ 热更新，别硬停人家的会话
    let action = if was_running { "config" } else { "start" };
    let error = match post_detect(client, base, action, body).await {
        Ok(()) => return Ok(()),
        Err(error) => error,
    };
    // `config` 被拒（例如识别没在跑）时补一次 `start`
    if was_running {
        return post_detect(client, base, "start", body).await;
    }
    // `start` 被拒「已在运行」：板端 `state` 说在跑、推理进程却已经没了（上一次 `stop`
    // 的收尾被下一次 `start` 插队 / 进程自己崩了，见板端 `detect.py` 的 `_lifecycle`）。
    // 这种会话下 `/api/detect/status` 报 `running=false`（平台因此走 `start` 这条路），
    // 而 `start` 又按 `state` 拒绝 —— 不停一次重开，这个航点（以及后面每个航点）的 AI
    // 都起不来（2026-12-03 09:49 `TK-1202-28` 现场；客户端代调模式同理，见
    // `client/src/actions/ai_patrol` 的 `post_detect`）。
    if error.contains("已在运行") {
        warn!(
            "AI 识别：板端状态说识别已在运行（status.running 却是 false？），先停掉残留再重开: {error}"
        );
        let _ = client
            .post(format!("{base}/api/detect/stop"))
            .json(&json!({}))
            .send()
            .await;
        return post_detect(client, base, "start", body).await;
    }
    Err(error)
}

/// 打一次 `/api/detect/{action}`；失败时把板端的 `error` 原文带回来
/// （上面按「已在运行 / 未运行」决定怎么补救，判的是文案）。
async fn post_detect(
    client: &reqwest::Client,
    base: &str,
    action: &str,
    body: &Value,
) -> Result<(), String> {
    let response = client
        .post(format!("{base}/api/detect/{action}"))
        .json(body)
        .send()
        .await
        .map_err(|error| format!("请求失败: {error}"))?;
    let text = response.text().await.unwrap_or_default();
    let payload: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if payload.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        return Ok(());
    }
    Err(payload
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or(&text)
        .to_string())
}
