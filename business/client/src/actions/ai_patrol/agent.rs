//! 板端 Agent 的 HTTP 调用：拉 JSON、下发识别指令、回传检出与证据图。

use super::*;

impl AiPatrol {
    pub(crate) async fn fetch_json(&self, path: &str) -> Result<Value, String> {
        let response = self
            .probe
            .get(format!("{}{path}", self.agent))
            .send()
            .await
            .map_err(|error| format!("请求失败: {error}"))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!(
                "上游返回 {status}: {}",
                text.chars().take(160).collect::<String>()
            ));
        }
        serde_json::from_str(&text).map_err(|error| format!("响应不是合法 JSON: {error}"))
    }

    pub(crate) async fn post_json(&self, path: &str, body: &Value) -> Result<Value, String> {
        let response = self
            .action
            .post(format!("{}{path}", self.agent))
            .json(body)
            .send()
            .await
            .map_err(|error| format!("请求失败: {error}"))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        let payload: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if payload.get("ok").and_then(Value::as_bool) == Some(true) {
            return Ok(payload);
        }
        let reason = payload
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or(&text)
            .to_string();
        Err(if reason.trim().is_empty() {
            format!("上游返回 {status}")
        } else {
            reason
        })
    }

    /// 这个窗口是不是已经被下一个窗口顶替了（收尾 / 重试前先看一眼，别动别人）。
    pub(crate) async fn superseded(&self, start: &AiStart) -> bool {
        let guard = self.window.lock().await;
        guard
            .as_ref()
            .map(|window| window.id != start.window_id)
            .unwrap_or(true)
    }

    /// 开识别 / 热更新：按平台算好的 `action` 打，被板端**状态机**拒绝时换一条路补救。
    ///
    /// 平台的 `action` 来自 `ai_point` 里那一眼 `/api/detect/status.running`，而板端两个
    /// 判据并不一致：`status.running` 还要求推理进程活着，`start()` 只看 `state` ——
    /// 只要 `state` 是 `starting/running` 就回「识别已在运行，请先停止」。上一次 `stop`
    /// 还没收完尾（或推理进程自己崩了）时两者会打架：平台算出来的是 `start`，板端却
    /// 拒绝，那个航点的 AI 整窗起不来（2026-12-03 09:49 现场：航点 2
    /// 「启动失败: 识别已在运行，请先停止」，上报 0 类目标）。
    ///
    /// 板端 Agent 已经修好（`start` 会先收残留，见 `detect.py` 的 `_lifecycle`），
    /// 这里再兜一层是为了**还没升级的板子**：被拒时按另一条补救，别把这个航点丢掉。
    ///
    /// - `start` 被拒「已在运行」→ 先 `stop` 收掉那半个会话再 `start`；
    /// - `config` 被拒「未运行」→ 改走 `start`。
    pub(crate) async fn post_detect(
        &self,
        start: &AiStart,
        action: &str,
        body: &Value,
    ) -> Result<Value, String> {
        let path = if action == "config" {
            "/api/detect/config"
        } else {
            "/api/detect/start"
        };
        let error = match self.post_json(path, body).await {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        // 窗口已经被下一个窗口顶替：板端那个会话归它，不要在这儿停 / 重开。
        if self.superseded(start).await {
            return Err(error);
        }
        if path == "/api/detect/start" && error.contains("已在运行") {
            warn!(
                "航点 AI 识别：板端状态说识别已在运行（status.running 却是 false？），先停掉残留再重开: {error}"
            );
            if let Err(stop_error) = self.post_json("/api/detect/stop", &json!({})).await {
                debug!("航点 AI 识别：清理残留识别失败（仍按重试处理）: {stop_error}");
            }
            return self.post_json("/api/detect/start", body).await;
        }
        if path == "/api/detect/config" && error.contains("未运行") {
            warn!("航点 AI 识别：板端识别已不在运行，改走 /api/detect/start: {error}");
            return self.post_json("/api/detect/start", body).await;
        }
        Err(error)
    }
}

/// 上报数量核对的带框标记视频（`ai_video`）：平台按普通文件（`msgtype=file`）
/// 补发到企业微信群（群机器人没有 `video` 消息类型）。
pub(crate) async fn send_ai_video(
    out_tx: &mpsc::Sender<WsMessage>,
    start: &AiStart,
    kind: &str,
    evidence: &str,
    video: String,
) {
    let payload = json!({
        "windowId": start.window_id,
        "taskCode": start.task_code,
        "task": start.task,
        "actionIndex": start.action_index,
        "planId": start.plan_id,
        "pointIndex": start.point_index,
        "scope": start.scope.as_str(),
        "kind": kind,
        "evidence": evidence,
        "evidenceVideo": video,
    });
    let bytes = payload
        .get("evidenceVideo")
        .and_then(Value::as_str)
        .map(str::len)
        .unwrap_or(0);
    info!(
        "航点 AI 识别：标记视频已上报（kind={kind}，{} 字节 base64，{evidence}）",
        bytes
    );
    send(out_tx, "ai_video", payload).await;
}

/// 上报一条检出（`ai_detect`）。/// 上报一条检出（`ai_detect`）。
///
/// `evidence` = （板端路径, base64）：拿到命中帧就带图，没拿到就只发卡片
/// （见 [`EVIDENCE_PENDING_WAIT`]——先挂起等板端落盘，等不到也不能把告警拖没了）。
///
/// `detected` 里带着是哪一路相机拍的（`cam` / `cam_title`）：平台写进告警正文，
/// 现场才知道该去回看哪一路画面（多路时只写类别根本对不上号）。
pub(crate) async fn send_detect(
    out_tx: &mpsc::Sender<WsMessage>,
    start: &AiStart,
    detected: &Detected,
    evidence: Option<&(String, String)>,
) {
    let mut detect = json!({
        "windowId": start.window_id,
        "task": start.task,
        // 哪个动作（一个航点配了几个模型就同时识别几个，平台按它归位）
        "actionIndex": start.action_index,
        "planId": start.plan_id,
        "pointIndex": start.point_index,
        "label": detected.label,
        "conf": detected.conf,
    });
    if !detected.cam.is_empty() {
        detect["cam"] = json!(detected.cam);
    }
    if !detected.cam_title.is_empty() && detected.cam_title != detected.cam {
        detect["camTitle"] = json!(detected.cam_title);
    }
    if let Some(ratio) = detected.box_ratio {
        detect["boxRatio"] = json!(ratio);
    }
    if !detected.reason.trim().is_empty() {
        // 云端模型给的判断原因（平台写进企业微信 / 工单告警的「判断原因」）
        detect["reason"] = json!(detected.reason.trim());
    }
    if let Some((path, image)) = evidence {
        detect["evidence"] = json!(path);
        detect["evidenceImage"] = json!(image);
    }
    send(out_tx, "ai_detect", detect).await;
}

/// 上报云端模型调用失败（`ai_error`）：板端 `detect.cloud_error` 不能只在日志里。
///
/// 例如阿里云额度用尽（HTTP 403 `insufficient_quota`）时云端每一帧都返回 0 框，
/// 如果不上报，平台只能看到「一个都没找到」，现场分不清是没目标还是没调通。
/// 平台收到后写进任务事件流（不落告警、不打断巡检）。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn send_ai_error(
    out_tx: &mpsc::Sender<WsMessage>,
    start: &AiStart,
    engine: &str,
    model: Option<&str>,
    error: &str,
    cam: &str,
    cam_title: &str,
) {
    let mut payload = json!({
        "windowId": start.window_id,
        "taskCode": start.task_code,
        "task": start.task,
        "actionIndex": start.action_index,
        "planId": start.plan_id,
        "pointIndex": start.point_index,
        "engine": engine,
        "error": error,
    });
    if let Some(model) = model.map(str::trim).filter(|text| !text.is_empty()) {
        payload["model"] = json!(model);
    }
    if !cam.is_empty() {
        payload["cam"] = json!(cam);
    }
    if !cam_title.is_empty() && cam_title != cam {
        payload["camTitle"] = json!(cam_title);
    }
    send(out_tx, "ai_error", payload).await;
}

/// 补发一张命中帧（`ai_evidence`）：卡片已经发过了，平台只发 `msgtype=image`。
///
/// 只在「告警早就发出去、板端到窗口收尾才把图落盘」时用（见 [`Leftover`]）：
/// 平台不会重发卡片，所以群里看到的就是「卡片在前、图在后」，与正常情况一致。
///
/// `label` = 这张图属于哪一类（新版客户端都带）：一个窗口里两类告警各自补图时，
/// 平台按它把图挂到**对应那条**告警上（`AiEvidencePayload.label`）——不带的话就只能
/// 「本窗口还没带过图的那条」，两类都会往后错一位。
pub(crate) async fn send_evidence(
    out_tx: &mpsc::Sender<WsMessage>,
    start: &AiStart,
    label: Option<&str>,
    path: &str,
    image: &str,
) {
    let mut payload = json!({
        "windowId": start.window_id,
        "taskCode": start.task_code,
        "task": start.task,
        "actionIndex": start.action_index,
        "planId": start.plan_id,
        "pointIndex": start.point_index,
        "evidence": path,
        "evidenceImage": image,
    });
    if let Some(label) = label {
        payload["label"] = json!(label);
    }
    send(out_tx, "ai_evidence", payload).await;
}
