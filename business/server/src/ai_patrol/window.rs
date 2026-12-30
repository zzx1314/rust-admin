//! 识别窗口的生命周期：起窗、消费 Agent SSE、命中/数量/未检出的记账、收口与看门狗。

// 同一模块拆出来的几块共用一个词汇表（`Window` / `WindowConfig` / `Hit` …），
// 逐个列名只会在每次加类型时漏一个编译错误。
#[allow(clippy::wildcard_imports)]
use super::*;

/// 客户端窗口的超时看门狗。
///
/// 客户端进程崩了 / 业务 WS 断了，「窗口结束」就永远不来；不清窗口态的话
/// `GET /api/backpack/ai-window` 会一直显示「在识别」，下次到点还会被判成
/// 「这个点已经在识别」而跳过。窗口秒数 + 10s 兜底。
pub(crate) fn spawn_client_window_timeout(
    state: AppState,
    window_id: String,
    stop: Arc<Notify>,
    secs: u64,
) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(secs.saturating_add(10))).await;
        let ai = &state.ai_patrol;
        let taken = {
            let mut guard = ai.active.lock().await;
            match guard.as_ref() {
                Some(window) if Arc::ptr_eq(&window.stop, &stop) => guard.take(),
                _ => None,
            }
        };
        let Some(window) = taken else {
            return;
        };
        let hits = window.total_hits().await;
        warn!(
            "航点 AI 识别：客户端窗口 {window_id} 超过 {}s 未回报结束，服务端清掉窗口态",
            secs.saturating_add(10)
        );
        if window.closing.is_some() {
            // 已经在收尾宽限里（平台先下了 `ai_stop`，看门狗却先到点）：
            // 按已上报的检出结算，「没找到」不能因为客户端没回话就永远丢。
            ai.settle_and_remember(&state, window).await;
            return;
        }
        // 这里**不**记「没找到」：客户端的结论（有没有检出 / 停够了没有）全在它手里，
        // 它一句话都没回来说明链路己经断了，推“未检出”只会是误报。
        let content = format!("AI 识别窗口超时未收到客户端结束回报（已上报 {hits} 类目标）");
        let cfg = window.primary().cfg.clone();
        ai.remember(window).await;
        if let Err(error) = insert_task_event(&state.db, &cfg, &now(), &content).await {
            warn!("AI 识别：写任务事件失败: {error}");
        }
    });
}

/// 关窗后的收尾看门狗：等客户端把本窗口的结论说完，最多 [`CLOSE_GRACE`] 秒。
///
/// 正常路径是客户端 `ai_end` 先到（[`AiPatrol::on_client_end`] 摘窗口并结算），这里
/// 什么也不做。只有客户端进程崩了 / 业务 WS 断了才由这里按已上报的检出结算 ——
/// 「看满了却没找到」不能因为一条永远不来的 `ai_end` 就不告警。
pub(crate) fn spawn_close_grace(state: AppState, stop: Arc<Notify>) {
    tokio::spawn(async move {
        tokio::time::sleep(CLOSE_GRACE).await;
        let ai = &state.ai_patrol;
        let taken = {
            let mut guard = ai.active.lock().await;
            match guard.as_ref() {
                Some(window) if Arc::ptr_eq(&window.stop, &stop) && window.closing.is_some() => {
                    guard.take()
                }
                _ => None,
            }
        };
        let Some(window) = taken else {
            return;
        };
        let hits = window.total_hits().await;
        warn!(
            "航点 AI 识别：窗口 {} 收尾 {}s 内没等到客户端回报结束，按已上报的 {hits} 类目标结算",
            window.window_id,
            CLOSE_GRACE.as_secs()
        );
        ai.settle_and_remember(&state, window).await;
    });
}

/// 一个窗口的启动参数（算好后窗口任务只负责执行）
#[derive(Clone)]
pub(crate) struct WindowConfig {
    /// 设备编号（`0202222672400230`）：告警去重键与文案都用它
    pub(crate) device_code: String,
    pub(crate) device_id: Option<i64>,
    pub(crate) park_id: Option<i64>,
    pub(crate) task_code: String,
    pub(crate) task_name: String,
    /// 航点下标 / 航段起点下标
    pub(crate) point_index: i64,
    /// 航点名 / 航段名（`航段 1→2` / `返航段`）
    pub(crate) point_name: String,
    /// 挂在航点还是航段（[`SCOPE_POINT`] / [`SCOPE_LEG`]）：决定去重键与文案
    pub(crate) scope: &'static str,
    /// 动作 `param` 里的场景提示，如「烟火 / 人员 / 仪表读数」
    pub(crate) hint: String,
    /// 动作 `scene`：编辑器从实时视频模型目录里选的模型包（优先于 `hint` 猜词）
    pub(crate) scene: Option<String>,
    /// 动作 `labels`：勾选的识别类别（英文 `name`，空 = 该场景全部类别）
    pub(crate) labels: Vec<String>,
    /// 动作 `threshold` 原文，如「置信度 > 0.85」
    pub(crate) threshold_text: String,
    /// 动作 `expectCount`：检查目标数量（数量任务必填）
    pub(crate) expect_count: Option<i64>,
    /// 任务类型：`exist`（是否存在）/ `count`（数量是否正确）
    pub(crate) check_type: String,
    /// 动作 `alertOn`：`exist` 任务的告警条件（`present` 检出触发 / `missing` 未检出触发）
    ///
    /// - `present`（默认）：检出目标就告警，适合「不该出现」的目标（明火、通道占用）；
    /// - `missing`：看满停留时长仍零检出才告警，适合「必须有」的目标（灭火器、钢瓶）；
    ///   命中只写任务时间线，**不落告警、不建工单、不推告警群**。
    ///
    /// `count` 任务自带「0 ≠ N」数量告警，不看这个字段。
    pub(crate) alert_on: String,
    /// 动作 `notifyWhenOk`：**未触发告警**时也推一条企业微信回执（巡检正常通知）
    ///
    /// 只发群消息：不进告警中心、不派单、不建工单（见 `notify::exist_normal` /
    /// `notify::count_matched`）。`count` 任务兼容老字段 `notifyWhenCountOk`。
    pub(crate) notify_when_ok: bool,
    /// 动作 `aiCameras`（多选，新字段）/ `aiCamera`（单选，历史数据）：这个航点 /
    /// 航段用哪几路识别（`dogcam` / `cam0`~`cam3`）
    ///
    /// 空 = 没配：**不下发 `cams`**，板端用它自己当前那几路（`DETECT_CAMS`，或
    /// 操作员在「实时视频」手动切的）。见 [`resolve_cameras`]。
    pub(crate) cams: Vec<String>,
    /// 航段目标占比过滤开关（`aiLegBoxRatioEnabled`，默认关；仅航段生效）
    pub(crate) leg_box_ratio_enabled: bool,
    /// 航段目标占比过滤下限（占整帧面积比例，默认 2%）
    pub(crate) leg_min_box_ratio: f64,
    /// 航段目标占比过滤上限（占整帧面积比例，默认 100%）
    pub(crate) leg_max_box_ratio: f64,
    /// 航段近距离判定方位（`bottom` 默认 / `top` / `left` / `right`）
    pub(crate) leg_near_zone: String,
    /// 航段近距离范围（占画面该轴比例，默认 1/3）
    pub(crate) leg_near_fraction: f64,
    /// 航段同类别采集 / 上报间隔（秒，默认 10）
    pub(crate) leg_alert_interval_secs: u64,
    /// 推理引擎：`local`（板端 RKNN）/ `cloud`（云端视觉大模型）/ `hybrid`（本地先筛 + 云端确认）
    pub(crate) engine: String,
    /// 云端模型名（`None` = 板端默认 `DASHSCOPE_MODEL`）
    pub(crate) cloud_model: Option<String>,
    /// 自定义标签说明 `{标签: 补充说明}`（云端 / 混合引擎写进提示词）
    pub(crate) label_notes: std::collections::BTreeMap<String, String>,
    pub(crate) secs: u64,
    /// 航点停留时长（秒）：窗口开了这么久还没检出，才把「一个都没找到」算成结论
    ///
    /// 多动作节点这里是**单动作分摊到的停留**（`dwell / 动作数`），不是路线上的总停留。
    pub(crate) dwell: u64,
    /// 这是这个节点上的第几个「AI 识别」动作（0 基）。
    ///
    /// 板端单模型，一个航点配几个模型就按顺序各开一窗；告警去重键 `ai_dedup_key`
    /// 带上它，否则第二个动作的「未检出 / 数量不一致」会被第一个的键顶掉。
    pub(crate) action_index: usize,
    /// 这个节点一共配了几个「AI 识别」动作（客户端代调模式下由 `ai_point.aiActions`
    /// 与路线数据核对；服务端直连模式据此决定要不要接着开下一窗）。
    pub(crate) actions: usize,
}

/// 打开识别 → 收 SSE → 检出即告警 → 到期/抢占收尾
pub(crate) async fn run_window(
    state: AppState,
    config: WindowConfig,
    stop: Arc<Notify>,
    hits: Arc<Mutex<Vec<Hit>>>,
    alerted: Arc<AtomicBool>,
    notified: Arc<AtomicBool>,
) {
    let started = Instant::now();
    let Ok(base) = backpack::agent_base(&state.config).map(str::to_string) else {
        // 用 WARN 而不是 DEBUG：配了「只给浏览器直连地址」（`ROBODOG_BACKPACK_BROWSER_URL`）
        // 的部署里，服务端根本连不到 Agent，航点 AI 永远起不来；现场只看得到「没告警」，
        // 必须让这条原因出现在日志里。
        warn!(
            "AI 识别：本部署的服务端访问不到背包 Agent，跳过{}「{}」。\
             需要服务端与板端同网段并配置 ROBODOG_BACKPACK_URL（浏览器直连模式不够）",
            scope_label(&config),
            config.point_name
        );
        // 没接背包时不要把窗口留在状态里（否则 `/backpack/ai-window` 会一直说「在识别」）
        stop_if_current(&state, &stop).await;
        return;
    };
    let Ok(client) = backpack::api_client() else {
        return;
    };

    // 1) 现状：是否已经在跑（操作员手动开的识别），以及可用的模型场景
    let tasks_json = backpack::fetch_json(&client, &format!("{base}/api/detect/tasks"))
        .await
        .ok();
    // 路线里配的模型包在板端目录里找不到（被删 / 改名）：**不许**退回关键词匹配跑
    // 别的模型 —— 告警正文写着配的那个场景、实际跑的是另一个，数量核对与「未检出」
    // 结论全是错的。跳过本窗口并写任务时间线，让现场在「执行记录」里看得到。
    if let Some(missing) = missing_scene(tasks_json.as_ref(), config.scene.as_deref()) {
        warn!(
            "AI 识别：任务 {} {}「{}」配的模型包「{missing}」不在板端模型目录里\
             （已删除 / 改名？），跳过本窗口",
            config.task_code,
            scope_label(&config),
            config.point_name
        );
        let content = format!(
            "AI 识别未执行：{}配的模型包「{missing}」在板端不存在（模型包已删除 / 改名），\
             本{}该动作没有运行；请到路线编辑里重选识别场景",
            place_label(&config),
            scope_label(&config)
        );
        if let Err(error) = insert_task_event(&state.db, &config, &now(), &content).await {
            warn!("AI 识别：写任务事件失败: {error}");
        }
        stop_if_current(&state, &stop).await;
        return;
    }
    let status = backpack::fetch_json(&client, &format!("{base}/api/detect/status"))
        .await
        .ok();
    let was_running = status
        .as_ref()
        .and_then(|value| value.get("running"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let scene = resolve_scene(tasks_json.as_ref(), &config.hint, config.scene.as_deref());
    let threshold = parse_conf(&config.threshold_text)
        .or_else(|| scene.as_ref().map(|item| item.conf))
        .unwrap_or(0.5)
        .clamp(0.05, 0.95);
    // 本地引擎只保留该场景真实存在的类别；云端 / 混合引擎保留自定义标签
    // （提示词按类别清单生成，板端模型包没有也能跑）。
    let labels = scene
        .as_ref()
        .map(|item| {
            scene_labels_for_engine(
                tasks_json.as_ref(),
                &item.task,
                &config.labels,
                &config.engine,
            )
        })
        .unwrap_or_default();
    let cams = config.cams.clone();
    let task_name = scene
        .as_ref()
        .map(|item| item.task.clone())
        .unwrap_or_else(|| config.hint.clone());

    update_resolved(&state, &stop, &task_name, &labels, threshold, &cams).await;

    // 2) 启动（已在跑就热更新，避免「识别已在运行」被拒）
    //    计划 id / 航点下标 / 检查目标数量一并下发：板端命中即按计划目录存证，
    //    数量与 expect_count 不符就在 SSE 的 plan_hit 里带 count_alert。
    //    `capture_enabled` 是航点自动采集总开关（中台 `media_capture_enabled`，默认关）：
    //    直连模式以前不带媒体参数，板端按自己的 `MEDIA_DATA_DIR` 默默攒图，这条一并收口。
    let capture_enabled =
        crate::device::zentai::media_capture_config(&state.config, &state.caches.media_config)
            .await
            .enabled;
    let mut body = json!({
        "task": task_name,
        // 推理引擎：服务端直连模式只下发单模型，顶层 `engine` 让板端决定走本地 RKNN
        // 还是云端视觉大模型（默认 local，历史行为不变）。
        "engine": config.engine,
        "labels": if labels.is_empty() {
            Value::Null
        } else {
            json!(labels)
        },
        "conf": threshold,
        "fps": DETECT_FPS,
        "plan_id": config.task_code,
        "point_index": config.point_index,
        "check_type": config.check_type,
        "expect_count": config.expect_count,
        "capture_enabled": capture_enabled,
        // 航段识别策略（只对 scope=leg 生效）：近距方位 + 采集间隔（与客户端代调 / 板端同口径）
        "scope": config.scope,
        "legBoxRatioEnabled": config.leg_box_ratio_enabled,
        "legMinBoxRatio": config.leg_min_box_ratio,
        "legMaxBoxRatio": config.leg_max_box_ratio,
        "legAlertInterval": config.leg_alert_interval_secs,
        "legNearZone": config.leg_near_zone,
        "legNearFraction": config.leg_near_fraction,
    });
    if let Some(model) = &config.cloud_model {
        // 云端模型名（路线动作 `aiCloudModel`；空 = 板端默认 `DASHSCOPE_MODEL`）
        body["model"] = json!(model);
    }
    if !config.label_notes.is_empty() {
        // 自定义标签说明（云端 / 混合引擎写进提示词当判定依据）
        body["labelNotes"] = json!(config.label_notes);
    }
    // 相机只在路线动作里**明确配了**才下发（多选数组）：没配时板端用它自己那几路，
    // 不能拿 `/api/detect/status` 的 `default_cam` 顶上去（那是配置默认值，不是
    // 正在跑的那一路，会把操作员手动切的相机每次开窗都改回 dogcam）。
    if !cams.is_empty() {
        body["cams"] = json!(cams);
    }

    if let Err(error) = start_detect(&client, &base, &body, was_running).await {
        warn!(
            "AI 识别：启动失败（{}「{}」场景 {task_name}）: {error}",
            scope_label(&config),
            config.point_name
        );
        stop_if_current(&state, &stop).await;
        return;
    }
    info!(
        "航点 AI 识别开始：任务 {} 航点 {}「{}」场景={task_name} 类别={} 阈值={threshold:.2} 相机={} 窗口={}s 第 {}/{} 个 AI 动作",
        config.task_code,
        config.point_index,
        config.point_name,
        if labels.is_empty() {
            "全部".to_string()
        } else {
            labels.join("/")
        },
        cam_label(&cams),
        config.secs,
        config.action_index + 1,
        config.actions
    );

    // 3) 收事件（到期或被打断就收尾）
    let deadline = tokio::time::Instant::now() + Duration::from_secs(config.secs);
    let cloud_failed = Arc::new(AtomicBool::new(false));
    let sink = WindowSink {
        hits: hits.clone(),
        alerted: alerted.clone(),
        cloud_failed: cloud_failed.clone(),
    };
    let expired = consume_events(&state, &base, &config, threshold, &stop, &sink, deadline).await;
    // 结算本轮结论：数量任务算「数量不一致」，exist + alertOn=missing 算「未检出」；
    // 未触发告警且勾了 notifyWhenOk 时推巡检正常回执。
    // 到期算看满；被「已离开航点」提前摘掉时，只要窗口已开够 dwell 也算看满
    // （否则这类告警永远报不出来，见 [`watched_enough`]）。
    let hit_seen_now = hits.lock().await.len();
    let hit_seen = hit_seen_now > 0;
    // 云端调用失败（本窗口收到过 `cloud_error`）的云端 / 混合引擎：不能把「没调成功」
    // 当成「没找到 = 0 ≠ N / 未检出」。本地引擎照常结算。
    let cloud_unreliable = cloud_failed.load(Ordering::Relaxed)
        && matches!(config.engine.as_str(), "cloud" | "hybrid");
    let enough = (expired || watched_enough(&config, started.elapsed())) && !cloud_unreliable;
    settle_no_hit(
        &state,
        &config,
        hit_seen,
        &alerted,
        &notified,
        enough,
        hit_seen_now,
    )
    .await;

    // 只在「本窗口还是当前窗口」时才去停 Agent：
    // - 被新窗口顶替时，新窗口已经接管（且可能有操作员的识别在跑），不能停；
    // - 操作员本来开着识别（was_running）时，窗口结束也不该把人家的停掉。
    if was_running {
        info!("航点 AI 识别窗口结束（保留操作员已开启的识别）");
        // 识别留着，但计划必须摘掉：否则之后画面再命中会继续写这个航点的存证/告警
        let _ = client
            .post(format!("{base}/api/detect/plan/clear"))
            .json(&json!({}))
            .send()
            .await;
        return;
    }
    if !state.ai_patrol.replaced_by_other(&stop).await {
        let _ = client
            .post(format!("{base}/api/detect/stop"))
            .json(&json!({}))
            .send()
            .await;
        info!(
            "航点 AI 识别结束：任务 {} 航点 {}「{}」，上报 {} 类目标",
            config.task_code,
            config.point_index,
            config.point_name,
            hits.lock().await.len()
        );
    }
}

/// 读 SSE（`/api/events`），把窗口内的 `detect` 事件里的目标写进告警中心。
pub(crate) async fn consume_events(
    state: &AppState,
    base: &str,
    config: &WindowConfig,
    threshold: f64,
    stop: &Arc<Notify>,
    sink: &WindowSink,
    deadline: tokio::time::Instant,
) -> bool {
    // 返回值：窗口是否「正常到期」（false = 被 stop 打断 / 事件流断了）
    let hits = &sink.hits;
    let alerted = &sink.alerted;
    let Ok(client) = backpack::stream_client() else {
        return false;
    };
    let mut response = match client
        .get(format!("{base}/api/events"))
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => response,
        Ok(response) => {
            warn!("AI 识别：Agent 拒绝事件流 HTTP {}", response.status());
            return false;
        }
        Err(error) => {
            warn!("AI 识别：连不上 Agent 事件流: {error}");
            return false;
        }
    };

    let notified = stop.notified();
    tokio::pin!(notified);
    let mut buffer = String::new();
    let mut tracker = DirectHitTracker::new(config);
    // 本窗口已写过的调用失败原因（同一错误只写一条，避免每帧刷时间线）
    let mut reported_errors: HashSet<String> = HashSet::new();

    loop {
        tokio::select! {
            _ = &mut notified => return false,
            _ = tokio::time::sleep_until(deadline) => return true,
            chunk = response.chunk() => {
                match chunk {
                    Ok(Some(bytes)) => {
                        buffer.push_str(&String::from_utf8_lossy(&bytes));
                        if buffer.len() > SSE_BUF_LIMIT {
                            warn!("AI 识别：SSE 缓冲超过上限，丢弃重来");
                            buffer.clear();
                            continue;
                        }
                        for payload in take_sse_events(&mut buffer) {
                            let Ok(event) = serde_json::from_str::<Value>(&payload) else {
                                continue;
                            };
                            // 云端模型调用失败（额度 / key / 网络 / 超时）：板端把原因放在
                            // `detect.cloud_error` 上，这里写任务事件流（不落告警、不打断巡检）。
                            if let Some(error) = event
                                .get("cloud_error")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|text| !text.is_empty())
                            {
                                sink.cloud_failed.store(true, Ordering::Relaxed);
                                let engine = event
                                    .get("engine")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|text| !text.is_empty())
                                    .unwrap_or(config.engine.as_str());
                                let model = event
                                    .get("cloud_model")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|text| !text.is_empty())
                                    .or(config.cloud_model.as_deref());
                                let key = format!(
                                    "{engine}|{}|{error}",
                                    model.unwrap_or("")
                                );
                                if reported_errors.insert(key) {
                                    record_ai_error(state, config, engine, model, error).await;
                                }
                            }
                            // 板端已判定的「数量不一致」：每个窗口只落一条告警
                            if let Some((expect, found, evidence, cam, cam_title, reason)) =
                                plan_hit_alert(&event)
                            {
                                if !alerted.swap(true, Ordering::Relaxed) {
                                    record_count_alert(
                                        state, config, found, expect, &evidence, &reason,
                                        None, &cam, &cam_title,
                                    )
                                    .await;
                                }
                                continue;
                            }
                            // 板端已判定的「数量一致」：勾了「一致也通知」才推一条企业微信回执
                            // （不落告警、不建工单，见 [`record_count_ok`]）
                            if let Some((expect, found, evidence, cam, cam_title)) =
                                plan_hit_count_ok(&event, config)
                            {
                                if !alerted.swap(true, Ordering::Relaxed) {
                                    record_count_ok(
                                        state, config, found, expect, &evidence, None, &cam,
                                        &cam_title,
                                    )
                                    .await;
                                }
                                continue;
                            }
                            for hit in tracker.take(&event, threshold) {
                                record_hit(
                                    state,
                                    config,
                                    &hit.label,
                                    hit.conf,
                                    &hit.reason,
                                    hits,
                                    "",
                                    None,
                                    &hit.cam,
                                    &hit.cam_title,
                                )
                                .await;
                            }
                        }
                    }
                    Ok(None) => return false,
                    Err(error) => {
                        warn!("AI 识别：事件流中断: {error}");
                        return false;
                    }
                }
            }
        }
    }
}

/// 云端模型调用失败（额度不足 / key 无效 / 断网 / 超时）→ 写任务事件流。
///
/// 不落 `alerts`、不建工单、不推企业微信：它只是「这次识别没有有效结果」的运维留痕，
/// 不应该被当成一个现场处置事项；但绝不能只在日志里，否则现场只看到「没找到目标」。
pub(crate) async fn record_ai_error(
    state: &AppState,
    config: &WindowConfig,
    engine: &str,
    model: Option<&str>,
    error: &str,
) {
    let at = now();
    let engine_label = if engine == "hybrid" {
        "云端大模型（混合确认）"
    } else {
        "云端大模型"
    };
    let model = model.map(str::trim).filter(|text| !text.is_empty());
    let model_note = match model {
        Some(name) => format!("「{name}」"),
        None => String::new(),
    };
    let scene_note = config
        .scene
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(|name| format!("（场景 {name}）"))
        .unwrap_or_default();
    let content = format!(
        "AI 识别调用失败：任务「{}」{}使用的{}{model_note}{scene_note}没有调用成功（{}）；\
         本次识别没有有效结果，请检查云端额度 / API Key / 网络或改用其它模型",
        config.task_name,
        place_label(config),
        engine_label,
        error.trim()
    );
    info!("{content}");
    if let Err(error) = insert_task_event(&state.db, config, &at, &content).await {
        warn!("AI 识别：写调用失败任务事件失败: {error}");
    }
}

/// 告警正文里的「判断原因」：`（判断原因：…）`；没有就空串。
///
/// 只有云端 / 混合引擎的模型会返回（`plan_hit.judge_reason` / `detect` 的
/// `judge_reason`）：**一句话总结本帧所有检出**（多处位置 / 数量 / 状态都要覆盖）。
/// 写进 `alerts.content` 后企业微信卡片正文与自动工单的「告警内容」里都会带上。
/// 去掉换行压成一行，**不限制字数**（以前截断到 120 字会把后面几处描述切掉）。
pub(crate) fn reason_note(reason: &str) -> String {
    let text: Vec<&str> = reason.split_whitespace().collect();
    if text.is_empty() {
        String::new()
    } else {
        format!("（判断原因：{}）", text.join(" "))
    }
}

/// 告警正文里的「是哪一路相机识别的」：` · 摄像头 左后(cam3)`；没有就空串。
///
/// 现场是多路（机器狗前置 `dogcam` + 背包四路 `cam0`~`cam3`，路线动作里还能多选），
/// 只写「检出灭火器」看不出这张证据图该去哪一路回看（2026-12-03 现场反馈）。
/// `title` 是板端 `config.CAMERAS[*].title`（如「左后」）；老客户端 / 直连模式不带
/// 就返回空串，**文案保持原样、不出现空括号**。
pub(crate) fn cam_note(cam: &str, title: &str) -> String {
    let cam = cam.trim();
    let title = title.trim();
    if cam.is_empty() {
        return String::new();
    }
    if title.is_empty() || title == cam {
        format!(" · 摄像头 {cam}")
    } else {
        format!(" · 摄像头 {title}({cam})")
    }
}

/// 检出 → 告警 + 任务事件
///
/// **数量核对任务（`checkType=count`）例外**：检出只写任务事件，不落告警、不建工单、
/// 不推企业微信——数量任务只有「检查 N 个、实际检出 M 个」这一个结论要处置，
/// 把每个检出类别都报一遍会把那条结论淹掉（见 [`record_count_alert`]）。
///
/// `evidence` / `image` 是这一帧命中图的「板端路径」和「字节」：企业微信的图片消息
/// 要字节不要路径（见 [`crate::alert::notify::evidence_image`]），路径只留在告警正文
/// （告警中心 / 工单详情能回看）与任务时间线里，**群卡片正文不带**
/// （`notify::without_evidence_path`：图就紧跟在卡片后面，路径是噪点）。
/// 客户端代调模式下由客户端扫板端存证目录给出；服务端直连模式
/// （`ROBODOG_BACKPACK_URL`）读不到板端磁盘，两个都是空 → 只发卡片。
///
/// ⛔ **正文不写置信度**（2026-12-03 现场 AL-1735）：文字里那个 `conf` 是客户端
/// **这一帧**（第一次命中）的分值，而证据图是板端采样 3 帧后挑出来的「检出最多」
/// 那一帧（并列时取最后一帧），图上画的框带的是**那一帧**的分值 —— 两张不是同一帧，
/// 同一条告警里「文字 0.61、图上 0.78」，现场没法解释。板端默认把分值画在证据图的
/// 每个框上（`DETECT_SHOW_CONF`），图上的才是可以对着框看的那个数，正文不重复。
/// `conf` 仍保留在 `Hit` 里（窗口状态 / `ai_evidence` 认领用），只是不进文案。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn record_hit(
    state: &AppState,
    config: &WindowConfig,
    label: &str,
    conf: f64,
    reason: &str,
    hits: &Arc<Mutex<Vec<Hit>>>,
    evidence: &str,
    image: Option<NoticeImage>,
    cam: &str,
    cam_title: &str,
) {
    let at = now();
    let key = ai_dedup_key(config, label);
    let mut content = format!(
        "AI 识别：任务「{}」{}检出 {}{}{}",
        config.task_name,
        place_label(config),
        label,
        cam_note(cam, cam_title),
        reason_note(reason)
    );
    if !evidence.trim().is_empty() {
        content.push_str(&format!("（证据：{}）", evidence.trim()));
    }
    info!("{content}");

    // 检出**是否触发告警**由任务类型 + 告警条件决定：
    // - `count`：只认数量结论（「检查 N 个，实际检出 M 个」），检出本身只留任务时间线；
    // - `exist` + `alertOn=missing`：命中是「目标存在」（未触发告警），同样只留时间线，
    //   勾了 `notifyWhenOk` 时在窗口结算推一条巡检正常回执；
    // - `exist` + `alertOn=present`（默认）：检出即告警 / 建单 / 推群。
    let count_task = config.check_type == "count";
    let alert_on_hit = !count_task && config.alert_on != ALERT_ON_MISSING;
    let has_image = image.is_some();
    let alert_code = if !alert_on_hit {
        None
    } else {
        match insert_alert(&state.db, config, &content, &key).await {
            Ok(alert_code) => {
                // 平台侧留档一份证据图：板端推完群就删，告警正文里的路径点不开，
                // 工单详情要能真的看到这张图（见 `alert::evidence`）。
                crate::alert::evidence::store(
                    state,
                    &alert_code,
                    Some(label),
                    evidence,
                    image.as_ref(),
                )
                .await;
                crate::alert::notify::alert_created_with_image(&state.notify(), &alert_code, image)
                    .await;
                Some(alert_code)
            }
            Err(error) => {
                warn!("AI 识别：写告警失败: {error}");
                None
            }
        }
    };
    hits.lock().await.push(Hit {
        at: at.clone(),
        label: label.to_string(),
        conf,
        alert_code,
        // 没落告警的检出没有告警可补图（`ai_evidence` 认领的是「还没带过图的检出」），
        // 标记成已带图，免得晚到的图白认领一次、还打一条「都已带过图」的日志
        image: has_image || !alert_on_hit,
    });
    if let Err(error) = insert_task_event(&state.db, config, &at, &content).await {
        warn!("AI 识别：写任务事件失败: {error}");
    }
}

/// 数量核对不一致 → 告警中心 + 任务时间线 + 企业微信（带证据图）
///
/// 与 [`record_hit`] 平级：检出是「找到了」，这里是「找到了但数量对不上」，
/// 两者都要能推企业微信，所以告警入库后同样走 `notify::alert_created*`。
///
/// `image` 是板端证据图（客户端从磁盘读出后随 `ai_alert` 带上）：企业微信的图片消息
/// 要字节不要路径，见 [`crate::alert::notify::evidence_image`]。服务端直连板端 Agent 的模式下
/// 平台读不到板端磁盘，这时只有路径、没有图，卡片照发。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn record_count_alert(
    state: &AppState,
    config: &WindowConfig,
    found: i64,
    expect: i64,
    evidence: &str,
    reason: &str,
    image: Option<NoticeImage>,
    cam: &str,
    cam_title: &str,
) {
    let at = now();
    let mut content = format!(
        "AI 识别数量核对不一致：任务「{}」{}检查 {} 个，实际检出 {} 个{}{}",
        config.task_name,
        place_label(config),
        expect,
        found,
        cam_note(cam, cam_title),
        reason_note(reason)
    );
    if !evidence.trim().is_empty() {
        content.push_str(&format!("（证据：{}）", evidence.trim()));
    }
    info!("{content}");

    let key = ai_dedup_key(config, "count");
    match insert_alert(&state.db, config, &content, &key).await {
        Ok(alert_code) => {
            crate::alert::evidence::store(state, &alert_code, None, evidence, image.as_ref()).await;
            crate::alert::notify::alert_created_with_image(&state.notify(), &alert_code, image)
                .await;
        }
        Err(error) => warn!("AI 识别：写数量告警失败: {error}"),
    }
    if let Err(error) = insert_task_event(&state.db, config, &at, &content).await {
        warn!("AI 识别：写任务事件失败: {error}");
    }
}

/// 数量核对一致 → 企业微信回执 + 任务时间线（**不落告警、不派单、不建工单**）
///
/// 与 [`record_count_alert`] 是两条路：那条是「对不上，要处置」，这条是「对上了，
/// 留个回执」。只在动作勾了 `notifyWhenOk`（数量任务，老字段 `notifyWhenCountOk`）时才会被调用（见
/// [`AiPatrol::on_client_count`] 与 `plan_hit_count_ok`）。
///
/// 为什么不能复用 `insert_alert` + `alert_created`：那条链路的第一步就是自动派单
/// （`alert_flow::on_alert`），工单列表里多一条「检查 3 个、检出 3 个」只会让真正
/// 要处置的单淹掉。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn record_count_ok(
    state: &AppState,
    config: &WindowConfig,
    found: i64,
    expect: i64,
    evidence: &str,
    image: Option<NoticeImage>,
    cam: &str,
    cam_title: &str,
) {
    let at = now();
    let mut content = format!(
        "AI 识别数量核对一致：任务「{}」{}检查 {} 个，实际检出 {} 个{}",
        config.task_name,
        place_label(config),
        expect,
        found,
        cam_note(cam, cam_title)
    );
    if !evidence.trim().is_empty() {
        content.push_str(&format!("（证据：{}）", evidence.trim()));
    }
    info!("{content}");

    crate::alert::notify::count_matched(
        &state.notify(),
        crate::alert::notify::CountMatched {
            device_code: &config.device_code,
            task_code: &config.task_code,
            task_name: &config.task_name,
            point_index: config.point_index,
            point_name: &config.point_name,
            scope_label: scope_label(config),
            expect,
            found,
            content: &content,
            image,
        },
    )
    .await;
    if let Err(error) = insert_task_event(&state.db, config, &at, &content).await {
        warn!("AI 识别：写任务事件失败: {error}");
    }
}

/// 目标描述（告警 / 回执正文用）：勾了类别写类别，否则写场景 / 提示词。
fn target_label(config: &WindowConfig) -> String {
    let text = if config.labels.is_empty() {
        config.scene.clone().unwrap_or_else(|| config.hint.clone())
    } else {
        config.labels.join("/")
    };
    if text.trim().is_empty() {
        "目标".to_string()
    } else {
        text
    }
}

/// 未触发告警 → 企业微信回执 + 任务时间线（**不落告警、不派单、不建工单**）
///
/// 两种「正常」都走这里：
/// - `hit_seen=true`：规则是「未检出时才告警」（`alertOn=missing`），本轮检出了目标；
/// - `hit_seen=false`：规则是「检出时才告警」（`alertOn=present`），本轮看满停留仍零检出。
///
/// 与 [`record_count_ok`] 同一条路：只推群 + 留痕，不能走 `insert_alert` 那条自动建单链路。
pub(crate) async fn record_exist_ok(
    state: &AppState,
    config: &WindowConfig,
    hit_seen: bool,
    found: usize,
) {
    let at = now();
    let targets = target_label(config);
    let content = if hit_seen {
        format!(
            "AI 识别未触发告警：任务「{}」{}检出 {}（共 {} 类目标；告警条件：未检出时告警）",
            config.task_name,
            place_label(config),
            targets,
            found.max(1),
        )
    } else {
        format!(
            "AI 识别未触发告警：任务「{}」{}窗口 {}s 内未检出 {}（告警条件：检出时告警）",
            config.task_name,
            place_label(config),
            config.secs,
            targets,
        )
    };
    info!("{content}");

    crate::alert::notify::exist_normal(
        &state.notify(),
        crate::alert::notify::ExistNormal {
            device_code: &config.device_code,
            task_code: &config.task_code,
            task_name: &config.task_name,
            point_index: config.point_index,
            point_name: &config.point_name,
            scope_label: scope_label(config),
            alert_on: &config.alert_on,
            action_index: config.action_index,
            hit_seen,
            found,
            content: &content,
        },
    )
    .await;
    if let Err(error) = insert_task_event(&state.db, config, &at, &content).await {
        warn!("AI 识别：写任务事件失败: {error}");
    }
}

/// 「应该有、但一个都没找到」→ 告警中心 + 任务时间线 + 企业微信。
///
/// 只给 `exist` + `alertOn=missing` 的航点用：命中只记任务时间线，未检出才是要
/// 处置的结论。与数量告警同理，只在「狗看够了」时才算（见 [`watched_enough`]）
/// ——被任务结束/新航点打断且停留时间没走完时，狗可能还没看够。
pub(crate) async fn record_missing_alert(state: &AppState, config: &WindowConfig) {
    let at = now();
    let targets = target_label(config);
    let scene = config
        .scene
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("-");
    let content = format!(
        "AI 识别未检出：任务「{}」{}窗口 {}s 内没找到 {}（场景 {}）",
        config.task_name,
        place_label(config),
        config.secs,
        targets,
        scene
    );
    info!("{content}");

    let key = ai_dedup_key(config, "missing");
    match insert_alert(&state.db, config, &content, &key).await {
        Ok(alert_code) => crate::alert::notify::alert_created(&state.notify(), &alert_code).await,
        Err(error) => warn!("AI 识别：写未检出告警失败: {error}"),
    }
    if let Err(error) = insert_task_event(&state.db, config, &at, &content).await {
        warn!("AI 识别：写任务事件失败: {error}");
    }
}

/// 窗口结算入口：判定「告警」还是「未触发告警（正常回执）」。
///
/// 调用前提由调用方给：
/// - `hit_seen` / `found`：本窗口有没有报过检出、报了几类；
/// - `enough`：狗在这个点上看够了没有（见 [`watched_enough`]）；
/// - `alerted` / `notified`：每个动作各一份，保证一个窗口只落一条结论。
///
/// 三条路（直连到期 / 客户端 `ai_end` / 平台「已离开航点」关窗）都会走到这里。
pub(crate) async fn settle_no_hit(
    state: &AppState,
    config: &WindowConfig,
    hit_seen: bool,
    alerted: &Arc<AtomicBool>,
    notified: &Arc<AtomicBool>,
    enough: bool,
    found: usize,
) {
    if hit_seen {
        // exist + alertOn=missing：命中 = 目标存在（没触发告警）；勾了通知就发正常回执
        if config.check_type == "exist"
            && config.alert_on == ALERT_ON_MISSING
            && config.notify_when_ok
            && !notified.swap(true, Ordering::Relaxed)
        {
            record_exist_ok(state, config, true, found.max(1)).await;
        }
        return;
    }
    if !enough {
        return;
    }
    if config.check_type == "count" {
        if let Some(expect) = config.expect_count {
            if !alerted.swap(true, Ordering::Relaxed) {
                // 未命中/数量为 0：没有结论帧，也就没有「哪一路拍的」
                record_count_alert(state, config, 0, expect, "", "", None, "", "").await;
            }
        } else if !notified.swap(true, Ordering::Relaxed) {
            // 配了数量核对却没填「检查目标数量」：以前这里静默什么都不做，现场只看到
            // 任务全绿、以为计数不生效。写一条任务时间线把原因说清（不落告警）。
            let content = format!(
                "AI 识别未生效：{}配置为「检测数量是否正确」但没填检查目标数量，                 本窗口不判定数量、不落告警；请到路线编辑里补上检查目标数量",
                place_label(config),
            );
            info!("任务 {} {content}", config.task_code);
            if let Err(error) = insert_task_event(&state.db, config, &now(), &content).await {
                warn!("AI 识别：写数量任务配置缺失事件失败: {error}");
            }
        }
    } else if config.check_type == "exist" {
        if config.alert_on == ALERT_ON_MISSING {
            if !alerted.swap(true, Ordering::Relaxed) {
                record_missing_alert(state, config).await;
            }
        } else if config.notify_when_ok && !notified.swap(true, Ordering::Relaxed) {
            // present 模式看满停留仍零检出 = 未触发告警（正常）
            record_exist_ok(state, config, false, 0).await;
        }
    }
}

/// 告警文案里的位置名：航点窗口写「航点」、航段窗口写「航段」。
///
/// 段级窗口的 `point_name` 是 `航段 1→2` / `返航段`，前面再接「航点」会让人以为
/// 平台把航段当成航点处理了（现场排查时很难一眼对上）。
pub(crate) fn scope_label(config: &WindowConfig) -> &'static str {
    if config.scope == SCOPE_LEG {
        "航段"
    } else {
        "航点"
    }
}

/// 告警正文 / 任务时间线里的**位置标识**：`航点 P3「新航点 5」` / `航段「航段 2→3」`。
///
/// P 编号是**1 基的路线下标**，与路线编辑器（「航点 P{selIdx+1}」）同一口径。
/// 为什么必须带：航点名是操作员自己填的，删点 / 插点后不会自动重编号——现场
/// 2026-12-04 `TK-1203-29` 的路线三个点就叫「新航点 2 / 新航点 3 / 新航点 3」，
/// 告警里只写名字的话「在第二个点上识别」会被读成「航点 3」，根本对不上。
///
/// ⚠️ 不能写成裸的「航点 3」：页面上按 1 基编号（P1、P2…），`航点 3` 会让人以为
/// 凭空多了一个点（2026-11-19 那条 `航点 3「新航点 5」` 其实是 P4）。`P{n}` 与页面一致。
pub(crate) fn place_label(config: &WindowConfig) -> String {
    if config.scope == SCOPE_LEG {
        // 航段名本身就是 `航段 1→2`，再补 P 编号只会更乱
        return format!("航段「{}」", config.point_name);
    }
    format!(
        "航点 P{}「{}」",
        config.point_index.max(0) + 1,
        config.point_name
    )
}

/// 狗在这个点上看够了没有：窗口开了至少 `dwell.max(4)` 秒。
///
/// 为什么不用「窗口到期」当唯一标准：窗口时长是 `dwell + 8`（给 Agent 加载模型留的余量），
/// 而狗停到 `dwell` 就往下一点走了——平台收到「已离开航点」时窗口往往还差几秒没到点，
/// 于是 `expired` 恒为 false、窗口也早被摘掉，「没找到也告警」永远报不出来
/// （2026-11-18 办公室巡检「垃圾桶溢出」漏报：pt1 停 65 s、窗口 68 s）。
/// 反过来，停留 0 秒的「路过点」`dwell.max(4)` 要求至少看 4 秒，也不至于误报。
pub(crate) fn watched_enough(config: &WindowConfig, watched: Duration) -> bool {
    watched >= Duration::from_secs(config.dwell.max(4))
}

/// 把解析出来的场景/阈值/相机回填到窗口记录（`GET /api/backpack/ai-window` 看得到）
pub(crate) async fn update_resolved(
    state: &AppState,
    stop: &Arc<Notify>,
    scene: &str,
    labels: &[String],
    threshold: f64,
    cams: &[String],
) {
    let mut guard = state.ai_patrol.active.lock().await;
    if let Some(window) = guard.as_mut()
        && Arc::ptr_eq(&window.stop, stop)
    {
        window.scene = scene.to_string();
        window.labels = labels.to_vec();
        window.threshold = threshold;
        window.cams = cams.to_vec();
    }
}

/// 启动失败时把自己从状态里摘掉（只摘自己，不误伤已经接管的新窗口）
pub(crate) async fn stop_if_current(state: &AppState, stop: &Arc<Notify>) {
    let mut guard = state.ai_patrol.active.lock().await;
    if guard
        .as_ref()
        .map(|window| Arc::ptr_eq(&window.stop, stop))
        .unwrap_or(false)
    {
        guard.take();
    }
}
