//! 客户端代调模式的入口：`ai_point` / `ai_detect` / `ai_alert` / `ai_count` /
//! `ai_end` / `ai_evidence` 落到窗口状态机的处理。
// 同一模块拆出来的几块共用一个词汇表（`Window` / `WindowConfig` / `Hit` …），
// 逐个列名只会在每次加类型时漏一个编译错误。
#[allow(clippy::wildcard_imports)]
use super::*;

/// 一个动作解析出来的窗口配置 + 板端模型条目
struct ResolvedAction {
    state: ActionState,
    /// 板端模型名（= 场景 id）；空表示这个动作没有可用模型（调用方跳过）
    model_task: String,
    /// 随 `ai_start.models` 下发给设备客户端的条目（板端据此起一个推理进程）
    model_json: Value,
    /// 动作里配的模型包在板端目录里找不到时的那个名字（`Some` = 跳过这个动作 + 记时间线）
    missing_scene: Option<String>,
}

/// 解析一个「AI 识别」动作：场景 / 类别 / 阈值 / 数量核对 / 相机。
///
/// 一个航点 / 航段上的多个动作**各算各的**（板端一个模型一个进程同时识别）：
/// 动作自己的 `scene` / `labels` / `threshold` / `checkType` / `expectCount` /
/// `alertWhenMissing` / `notifyWhenCountOk` / `aiCameras` 优先，缺了才用整点请求
/// （`ai_point`）兜底 —— 兜底只对客户端这次上报的那个动作（`is_start`）有意义，
/// 别的动作拿它的参数只会张冠李戴。
#[allow(clippy::too_many_arguments)]
fn resolve_action(
    device_code: &str,
    task: &TaskRow,
    payload: &AiPointPayload,
    tasks: Option<&Value>,
    scope: &'static str,
    point_name: &str,
    action: Option<&AiAction>,
    index: usize,
    total: usize,
    secs: u64,
    dwell: u64,
    client_cams: &[String],
    is_start: bool,
) -> ResolvedAction {
    let pick_text = |own: Option<&str>, fallback: &str| -> String {
        match own.map(str::trim).filter(|text| !text.is_empty()) {
            Some(text) => text.to_string(),
            None if is_start => fallback.to_string(),
            None => String::new(),
        }
    };
    let hint = pick_text(action.map(|a| a.hint.as_str()), &payload.hint);
    let scene_ref = action
        .and_then(|a| a.scene.clone())
        .filter(|text| !text.trim().is_empty())
        .or_else(|| {
            if is_start {
                payload.scene.clone().filter(|text| !text.trim().is_empty())
            } else {
                None
            }
        });
    let threshold_text = pick_text(action.map(|a| a.threshold.as_str()), &payload.threshold);
    // 告警条件 / 正常通知 / 数量核对：路线动作优先，缺了用客户端随 `ai_point` 带的那一份
    // （只有主作用得上）。老客户端只发 `alertWhenMissing` / `notifyWhenCountOk`，照样兼容。
    let (expect_count, check_type, alert_on, notify_when_ok) = match action {
        Some(action) => (
            action.expect_count,
            action.check_type.clone(),
            action.alert_on.clone(),
            action.notify_when_ok,
        ),
        None => {
            let expect = payload.expect_count.filter(|value| *value > 0);
            (
                expect,
                normalize_check_type(payload.check_type.as_deref(), expect),
                normalize_alert_on(
                    payload.alert_on.as_deref(),
                    payload.alert_when_missing.unwrap_or(false),
                ),
                payload
                    .notify_when_ok
                    .or(payload.notify_when_count_ok)
                    .unwrap_or(false),
            )
        }
    };
    let requested_labels: Vec<String> = match action.map(|a| a.labels.clone()) {
        Some(labels) if !labels.is_empty() => labels,
        _ if is_start => payload.labels.clone(),
        _ => Vec::new(),
    };
    let route_cams = match action {
        Some(action) if !action.ai_cameras.is_empty() => action.ai_cameras.clone(),
        _ if is_start => client_cams.to_vec(),
        _ => Vec::new(),
    };
    // 航段识别策略：路线动作优先；读不到路线（老平台 / 脏数据）才用客户端上报兜底。
    let (
        leg_box_ratio_enabled,
        leg_min_box_ratio,
        leg_max_box_ratio,
        leg_alert_interval_secs,
        leg_near_zone,
        leg_near_fraction,
    ) = match action {
        Some(action) => (
            action.leg_box_ratio_enabled,
            action.leg_min_box_ratio,
            action.leg_max_box_ratio,
            action.leg_alert_interval_secs,
            action.leg_near_zone.clone(),
            action.leg_near_fraction,
        ),
        None if is_start => {
            let (min_ratio, max_ratio) = normalize_leg_box_ratio_range(
                payload
                    .leg_min_box_ratio
                    .filter(|ratio| ratio.is_finite())
                    .unwrap_or(DEFAULT_LEG_MIN_BOX_RATIO),
                normalize_leg_max_box_ratio(payload.leg_max_box_ratio),
            );
            (
                payload.leg_box_ratio_enabled.unwrap_or(false),
                min_ratio,
                max_ratio,
                payload
                    .leg_alert_interval
                    .map(|secs| secs.min(3600))
                    .unwrap_or(DEFAULT_LEG_ALERT_INTERVAL_SECS),
                normalize_leg_near_zone(payload.leg_near_zone.as_deref()),
                normalize_leg_near_fraction(payload.leg_near_fraction),
            )
        }
        None => (
            false,
            DEFAULT_LEG_MIN_BOX_RATIO,
            DEFAULT_LEG_MAX_BOX_RATIO,
            DEFAULT_LEG_ALERT_INTERVAL_SECS,
            DEFAULT_LEG_NEAR_ZONE.to_string(),
            DEFAULT_LEG_NEAR_FRACTION,
        ),
    };

    // 配了却在板端找不到的模型包：**不换模型跑**（关键词兜底会挑到别的模型，
    // 告警正文却写着配的那个场景），调用方跳过这个动作并写任务时间线。
    let missing = missing_scene(tasks, scene_ref.as_deref());
    let scene = if missing.is_some() {
        None
    } else {
        resolve_scene(tasks, &hint, scene_ref.as_deref())
    };
    let model_task = if missing.is_some() {
        String::new()
    } else {
        scene
            .as_ref()
            .map(|item| item.task.clone())
            .unwrap_or_else(|| hint.clone())
    };
    // 推理引擎：路线动作 `aiEngine` 优先；读不到路线（老平台 / 脏数据）时才用客户端
    // `ai_point.aiEngine` 兜底。默认 `local`（历史行为不变）。
    let engine = match action {
        Some(action) => action.ai_engine.clone(),
        None if is_start => normalize_engine(payload.ai_engine.as_deref()),
        None => "local".to_string(),
    };
    // 云端模型名：路线动作 `aiCloudModel` 优先；读不到路线才用客户端 `ai_point` 兜底；
    // 空 = 板端默认 `DASHSCOPE_MODEL`（只对 cloud / hybrid 有意义）。
    let cloud_model = match action {
        Some(action) => action.ai_cloud_model.clone(),
        None if is_start => normalize_cloud_model(payload.ai_cloud_model.as_deref()),
        None => None,
    };
    // 自定义标签说明（路线动作 `aiLabelNotes` 优先；读不到路线才用客户端
    // `ai_point.aiLabelNotes` 兜底）：云端 / 混合引擎写进提示词当判定依据。
    let label_notes = match action {
        Some(action) if !action.label_notes.is_empty() => action.label_notes.clone(),
        _ if is_start => payload
            .ai_label_notes
            .as_ref()
            .map(|notes| parse_label_notes(Some(&json!(notes))))
            .unwrap_or_default(),
        _ => std::collections::BTreeMap::new(),
    };
    // 云端 / 混合引擎允许动作里带自定义标签（板端模型包没有也能跑，见 cloud_ai）；
    // 本地 RKNN 的类别由模型包 labels.txt 固定，未知类别照旧丢掉。
    let labels = scene
        .as_ref()
        .map(|item| scene_labels_for_engine(tasks, &item.task, &requested_labels, &engine))
        .unwrap_or_default();
    let threshold = parse_conf(&threshold_text)
        .or_else(|| parse_conf(&payload.threshold))
        .or_else(|| scene.as_ref().map(|item| item.conf))
        .unwrap_or(0.5)
        .clamp(0.05, 0.95);
    let cameras = resolve_cameras(&route_cams, client_cams);

    let cfg = WindowConfig {
        device_code: device_code.to_string(),
        device_id: task.device_id,
        park_id: task.park_id,
        task_code: payload.task_code.clone(),
        task_name: task.name.clone(),
        point_index: payload.point_index,
        point_name: point_name.to_string(),
        scope,
        hint,
        scene: scene_ref.or_else(|| payload.scene.clone()),
        labels: labels.clone(),
        threshold_text,
        expect_count,
        check_type: check_type.clone(),
        alert_on: alert_on.clone(),
        notify_when_ok,
        cams: cameras.clone(),
        leg_box_ratio_enabled,
        leg_min_box_ratio,
        leg_max_box_ratio,
        leg_near_zone: leg_near_zone.clone(),
        leg_near_fraction,
        leg_alert_interval_secs,
        engine: engine.clone(),
        cloud_model: cloud_model.clone(),
        label_notes: label_notes.clone(),
        secs,
        dwell,
        action_index: index,
        actions: total,
    };
    let legacy_alert_when_missing = alert_on == ALERT_ON_MISSING;
    let legacy_notify_count_ok = notify_when_ok && check_type == "count";
    ResolvedAction {
        model_json: json!({
            "task": model_task,
            "labels": labels,
            "conf": threshold,
            // 推理引擎：local = 板端 RKNN；cloud = 云端视觉大模型（按这个动作的
            // 场景 / 类别目录做推理验证）
            "engine": engine,
            // 云端模型名（空 / null = 板端默认 DASHSCOPE_MODEL）
            "model": cloud_model,
            // 自定义标签说明（云端 / 混合引擎写进提示词当判定依据）
            "labelNotes": label_notes,
            "checkType": check_type,
            "expectCount": expect_count,
            "alertOn": alert_on,
            // 老客户端 / 老板端只认这两个旧字段
            "alertWhenMissing": legacy_alert_when_missing,
            "notifyWhenOk": notify_when_ok,
            "notifyWhenCountOk": legacy_notify_count_ok,
            "actionIndex": index,
            // 这个动作自己的识别相机（路线动作 `aiCameras`）：同一航点两个
            // 「AI 识别」动作可以各配右前 / 右后，板端只跑自己那一路。
            // 顶层 `cams`（主动作）只为老客户端 / 老板端保留。
            "cams": cameras,
            "legBoxRatioEnabled": leg_box_ratio_enabled,
            "legMinBoxRatio": leg_min_box_ratio,
            "legMaxBoxRatio": leg_max_box_ratio,
            "legNearZone": leg_near_zone,
            "legNearFraction": leg_near_fraction,
            "legAlertInterval": leg_alert_interval_secs,
        }),
        model_task,
        missing_scene: missing,
        state: ActionState {
            cfg,
            hits: Arc::new(Mutex::new(Vec::new())),
            alerted: Arc::new(AtomicBool::new(false)),
            notified: Arc::new(AtomicBool::new(false)),
            errors: Arc::new(Mutex::new(HashSet::new())),
        },
    }
}

/// 客户端代调模式的上报入口（`ai_point` / `ai_detect` / `ai_alert` /
/// `ai_count` / `ai_end` / `ai_evidence`）。
impl AiPatrol {
    /// 客户端到点后的开窗请求（`ai_point`）。
    ///
    /// 场景解析、类别过滤、阈值、窗口时长全部复用直连模式的函数；客户端只提供
    /// 「板端有什么模型、当前在不在跑」这两件服务端看不到的事实。
    pub async fn on_client_point(
        &self,
        state: &AppState,
        device_code: &str,
        payload: &AiPointPayload,
    ) {
        if payload.task_code.is_empty() {
            return;
        }
        if source_for(&state.config) != PointAiSource::Client {
            debug!(
                "航点 AI 识别：point_ai={} 由服务端直连，忽略设备 {device_code} 的开窗请求",
                state.config.point_ai
            );
            return;
        }
        let task = match load_task(&state.db, &payload.task_code).await {
            Ok(Some(task)) => task,
            Ok(None) => {
                warn!(
                    "航点 AI 识别：任务 {} 不存在，忽略设备 {device_code} 的开窗请求",
                    payload.task_code
                );
                return;
            }
            Err(error) => {
                warn!("航点 AI 识别：查任务 {} 失败: {error}", payload.task_code);
                return;
            }
        };

        let scope = normalize_scope(payload.scope.as_deref());
        // 同一节点的重复开窗（现场：客户端 `ai_stop` 与起步帧赛跑，120ms 内发了两条
        // `ai_point`）：当前窗口就是同一个节点、刚开出来且还没进收尾，第二条直接忽略。
        // 不能让它把上一个窗口顶掉——两个窗口并发调板端 `/api/detect/start`，后到的必吃
        // 「识别已在运行，请先停止」，整段识别丢失（2026-12-22 `TK-1222-43`）。
        {
            let guard = self.active.lock().await;
            if let Some(window) = guard.as_ref()
                && window.closing.is_none()
                && window.device_code == device_code
                && window.task_code == payload.task_code
                && window.point_index == payload.point_index
                && window.scope == scope
                && window.started.elapsed() < DUPLICATE_POINT_WINDOW
                // 客户端说板端已经在识别（`agentRunning=true`）是要 `config` 热更新参数，
                // 不是突发重复，照旧开窗
                && payload.agent_running != Some(true)
            {
                debug!(
                    "航点 AI 识别：任务 {} {} {}「{}」的重复开窗请求（窗口 {} 刚开 {}ms），忽略",
                    payload.task_code,
                    if scope == SCOPE_LEG {
                        "航段"
                    } else {
                        "航点"
                    },
                    payload.point_index,
                    window.point_name,
                    window.window_id,
                    window.started.elapsed().as_millis()
                );
                return;
            }
        }
        // 路线数据先读出来：一个节点配了几个「AI 识别」动作、这次要跑哪些，都以路线为准
        // （新平台 + 老客户端也认得出来）。
        let route = match (task.route_id, scope) {
            (Some(route_id), SCOPE_LEG) => {
                match load_leg(&state.db, &payload.task_code, route_id, payload.point_index).await {
                    Ok(point) => point,
                    Err(error) => {
                        warn!("航段 AI 识别：读路线 {route_id} 航段失败: {error}");
                        None
                    }
                }
            }
            (Some(route_id), _) => {
                match load_point(&state.db, &payload.task_code, route_id, payload.point_index).await
                {
                    Ok(point) => point,
                    Err(error) => {
                        warn!("航点 AI 识别：读路线 {route_id} 航点失败: {error}");
                        None
                    }
                }
            }
            _ => None,
        };
        // 要同时识别几个模型：以路线为准，读不到才用客户端上报的 `aiActions`（再不行 1 个）。
        // 老客户端不认 `models`，只会跑第一个动作 —— 与今天的行为一致。
        let route_actions = route
            .as_ref()
            .map(PointRow::ai_action_count)
            .filter(|count| *count > 0);
        let configured = route_actions
            .or_else(|| {
                payload
                    .ai_actions
                    .filter(|count| *count > 0)
                    .map(|count| count as usize)
            })
            .unwrap_or(1)
            .clamp(1, MAX_AI_ACTIONS_PER_NODE);
        // 航段（`scope=leg`）：段级窗口只有「走完这一段」这一条时间线（起步开、到达下一个
        // 航点关），**没有可均分的停留时长**——老板端（单模型）没法像航点那样顺序切片，
        // 所以只能跑第一个模型；新板端（`multi_model`）一个窗口同时跑全部模型。
        // 板端能力位由客户端随 `ai_point.agentMultiModel` 上报（未知 = 老客户端 = 只能单模型）。
        let board_parallel = payload.agent_multi_model.unwrap_or(false);
        let leg_single_only = scope == SCOPE_LEG && configured > 1 && !board_parallel;
        let total = if leg_single_only { 1 } else { configured };
        // 客户端从第几个动作开始（老客户端 = 0）。它只影响「日志里说的是哪个动作」：
        // 平台总是把**整点**的动作都开出去（同时识别），不再一个动作一窗。
        let start_index = payload
            .action_index
            .unwrap_or(0)
            .clamp(0, MAX_AI_ACTIONS_PER_NODE as i64 - 1) as usize;
        let start_index = start_index.min(total - 1);

        // 用哪几路：动作 `aiCameras`（多选）/ 老字段 `aiCamera` 优先（客户端从路线数据
        // 里带上来），两级都没有就 **不指定**相机。不能拿 `agentCam`（板端 `default_cam`）
        // 顶上：那是配置默认值，不是正在跑的那一路，每次开窗都写回 dogcam 会让操作员在
        // 「实时视频」里手动切到背包相机的动作白做（挡住机器狗前置时 AI 就只能看黑画面）。
        let mut client_cams = payload.ai_cameras.clone();
        if client_cams.is_empty()
            && let Some(cam) = payload.ai_camera.as_deref()
            && !cam.trim().is_empty()
        {
            client_cams = vec![cam.trim().to_string()];
        }
        let was_running = payload.agent_running.unwrap_or(false);
        let point_name = payload
            .point_name
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| {
                if scope == SCOPE_LEG {
                    "航段".to_string()
                } else {
                    "航点".to_string()
                }
            });

        // 窗口时长：**一个窗口同时识别全部模型**，所以还是「停留时长 + 8s 余量」。
        // 每个动作的「看满了没有」也用完整停留时长（它们看的是同一段时间）。
        let secs = if scope == SCOPE_LEG {
            LEG_WINDOW_SECS
        } else {
            window_secs(payload.dwell.unwrap_or(0), state.config.ai_window_max_secs)
        };
        let dwell = if scope == SCOPE_LEG {
            0
        } else {
            payload.dwell.unwrap_or(0).max(0) as u64
        };

        // 逐个动作算参数：每个模型有自己的 scene / labels / 阈值 / 数量核对 / 相机。
        let tasks = payload.tasks.as_ref();
        let mut actions: Vec<ActionState> = Vec::new();
        let mut models: Vec<Value> = Vec::new();
        // 配了却在板端找不到的模型包（跳过 + 写时间线）
        let mut missing: Vec<(usize, String, WindowConfig)> = Vec::new();
        for index in 0..total {
            let route_action = route.as_ref().and_then(|point| point.ai_action_at(index));
            let is_start = index == start_index;
            let resolved = resolve_action(
                device_code,
                &task,
                payload,
                tasks,
                scope,
                &point_name,
                route_action.as_ref(),
                index,
                total,
                secs,
                dwell,
                &client_cams,
                is_start,
            );
            // 路线里配的模型包在板端目录里找不到：**不换一个模型跑**（以前退回关键词
            // 匹配，跑的是另一个模型、告警正文却写着被删掉的那个场景），跳过并记账。
            if let Some(name) = resolved.missing_scene.clone() {
                warn!(
                    "航点 AI 识别：任务 {} 第 {} 个动作配的模型包「{name}」不在板端模型目录里\
                     （已删除 / 改名？），本动作不启动",
                    payload.task_code,
                    index + 1
                );
                missing.push((index, name, resolved.state.cfg.clone()));
                continue;
            }
            // 板端模型名（= 场景 id）为空的动作跳过：板端没法按空 task 起进程
            if resolved.model_task.is_empty() {
                warn!(
                    "航点 AI 识别：任务 {} 第 {} 个动作没有可用模型（scene/hint 都空），跳过",
                    payload.task_code,
                    index + 1
                );
                continue;
            }
            models.push(resolved.model_json.clone());
            actions.push(resolved.state);
        }
        // 配了却不存在的模型包必须留痕：否则现场看到的是「任务全绿、这个航点的 AI
        // 什么也没做」，没人知道是模型包被删了（2026-12 广汇园区二期 v1.1-东区 P3 / P8）。
        for (index, name, cfg) in &missing {
            let content = format!(
                "AI 识别未执行：{}第 {} 个「AI 识别」动作配的模型包「{name}」在板端不存在\
                 （模型包已删除 / 改名），本{}该动作没有运行；请到路线编辑里重选识别场景",
                place_label(cfg),
                index + 1,
                scope_label(cfg),
            );
            info!("任务 {} {content}", payload.task_code);
            if let Err(error) = insert_task_event(&state.db, cfg, &now(), &content).await {
                warn!("航点 AI 识别：写任务事件失败: {error}");
            }
        }
        if actions.is_empty() {
            warn!(
                "航点 AI 识别：任务 {} {} {}「{point_name}」没有可识别的动作，跳过",
                payload.task_code,
                if scope == SCOPE_LEG {
                    "航段"
                } else {
                    "航点"
                },
                payload.point_index
            );
            return;
        }
        // 航段配了多个「AI 识别」但板端只支持单模型（老板端 / 老客户端）：只跑第 1 个，
        // 其余动作必须写进任务时间线——否则现场看到的是「配了不生效」（与模型包缺失
        // 同一个道理：静默跳过比报错更难查）。
        if leg_single_only {
            let skipped: Vec<String> = (1..configured)
                .map(|index| {
                    let action = route.as_ref().and_then(|point| point.ai_action_at(index));
                    let name = action
                        .as_ref()
                        .map(|action| {
                            action
                                .scene
                                .clone()
                                .filter(|text| !text.trim().is_empty())
                                .unwrap_or_else(|| action.hint.clone())
                        })
                        .unwrap_or_default();
                    if name.trim().is_empty() {
                        format!("第 {} 个动作", index + 1)
                    } else {
                        format!("第 {} 个「{}」", index + 1, name.trim())
                    }
                })
                .collect();
            if !skipped.is_empty() {
                let cfg = &actions[0].cfg;
                let content = format!(
                    "AI 识别未执行：{}配了 {} 个「AI 识别」动作，板端不支持同时识别多个模型\
                     （`/api/detect/status` 没有 `multi_model`），只跑了第 1 个；未执行：{}；\
                     请升级背包 Agent 或把类别合到一个模型里",
                    place_label(cfg),
                    configured,
                    skipped.join("、"),
                );
                info!("任务 {} {content}", payload.task_code);
                if let Err(error) = insert_task_event(&state.db, cfg, &now(), &content).await {
                    warn!("航点 AI 识别：写任务事件失败: {error}");
                }
            }
        }

        // 老字段（`task` / `labels` / `conf` / `checkType` …）取**主动作解析后**的值：
        // 老客户端只认这几项，拿未解析的 scene 会让它去板端找一个不存在的场景
        // （`unknown_scene_falls_back_to_keyword…`）。
        let primary_model = models[0].clone();
        let primary = &actions[0];
        let seq = WINDOW_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let window_id = format!(
            "AIW-{device_code}-{}-{scope}-{}-{seq}",
            payload.task_code, payload.point_index
        );
        let stop = Arc::new(Notify::new());
        let previous = {
            let mut guard = self.active.lock().await;
            let previous = guard.take();
            *guard = Some(Window {
                window_id: window_id.clone(),
                device_code: device_code.to_string(),
                task_code: payload.task_code.clone(),
                point_index: payload.point_index,
                point_name: point_name.clone(),
                scope,
                scene: primary.cfg.scene.clone().unwrap_or_default(),
                labels: primary.cfg.labels.clone(),
                threshold: parse_conf(&primary.cfg.threshold_text).unwrap_or(0.0),
                cams: primary.cfg.cams.clone(),
                started_at: now(),
                started: Instant::now(),
                stop: stop.clone(),
                actions,
                closing: None,
            });
            previous
        };
        if let Some(previous) = previous {
            previous.stop.notify_one();
            // 被顶替时要看上一窗的结论有没有说完：
            // - `closing`：上一个点还在收尾宽限里（新航点已经到点，客户端来不及回结论）；
            // - `leg`：航段窗口没有「已离开航点」这个收口点——它的终点正是**下一个航点
            //   到点**，而那一刻新窗口已经建起来了。不结算就永远等不到 `ai_end`
            //   （那时窗口已被顶替，客户端回报会被当成失效丢掉），数量核对 / 未检出
            //   这类「看满了才下结论」的告警就永远不报。
            // 先把它结算掉，不能因为被顶替就把「有/没找到」吞掉；
            // `alerted` 是每窗一份的，重复结算也不会多报一条。
            if previous.closing.is_some() || previous.scope == SCOPE_LEG {
                self.settle_and_remember(state, previous).await;
            }
        }

        let window = {
            let guard = self.active.lock().await;
            guard.as_ref().map(|window| window.actions[0].cfg.clone())
        };
        let Some(primary_cfg) = window else {
            return;
        };
        // 板端媒体目录 / 固定帧数：中台参数配置是唯一真源（带 60s 缓存），
        // 客户端原样转给板端 Agent 决定「存哪、存几张」，「同步媒体」按同一目录回传。
        let media =
            crate::device::zentai::media_capture_config(&state.config, &state.caches.media_config)
                .await;
        let mut body = json!({
            "windowId": window_id,
            "action": if was_running { "config" } else { "start" },
            "task": primary_model["task"],
            "taskCode": payload.task_code,
            "scope": scope,
            "pointIndex": payload.point_index,
            "pointName": point_name,
            "planId": payload.task_code,
            "checkType": primary_model["checkType"],
            "expectCount": primary_model["expectCount"],
            "alertOn": primary_model["alertOn"],
            "notifyWhenOk": primary_model["notifyWhenOk"],
            // 老客户端 / 老板端只认 `alertWhenMissing`
            "alertWhenMissing": primary_model["alertWhenMissing"],
            // 数量一致也通知：客户端据此把板端 `plan_hit.count_ok=true` 转成 `ai_count`
            // （平台只推企业微信回执，不落告警、不建工单）
            "notifyWhenCountOk": primary_model["notifyWhenCountOk"],
            "labels": primary_model["labels"],
            "conf": primary_model["conf"],
            "fps": DETECT_FPS,
            "secs": secs,
            "wasRunning": was_running,
            "mediaDir": media.picture_dir,
            "mediaFrames": media.frames,
            // 航点自动采集总开关（中台 `media_capture_enabled`，默认关）：
            // 关时板端只写告警证据图，不再往媒体归档目录攒训练图。
            "captureEnabled": media.enabled,
            // 航段 AI 识别策略（只对 scope=leg 生效）：近距方位（默认下方 1/3）+ 采集间隔
            "legBoxRatioEnabled": primary_cfg.leg_box_ratio_enabled,
            "legMinBoxRatio": primary_cfg.leg_min_box_ratio,
            "legMaxBoxRatio": primary_cfg.leg_max_box_ratio,
            "legNearZone": primary_cfg.leg_near_zone,
            "legNearFraction": primary_cfg.leg_near_fraction,
            "legAlertInterval": primary_cfg.leg_alert_interval_secs,
            // 主动作的推理引擎（老客户端 / 老板端只看顶层单模型字段）：
            // local = 板端 RKNN，cloud = 云端视觉大模型；每模型真正生效的是 models[*].engine
            "engine": primary_model["engine"],
            // 主动作的云端模型名（每模型真正生效的是 models[*].model）
            "model": primary_model["model"],
            // 主动作的自定义标签说明（每模型真正生效的是 models[*].labelNotes）
            "labelNotes": primary_model["labelNotes"],
            // **同时识别的模型列表**：一个航点配了几个「AI 识别」就几个，
            // 板端每个模型一个推理进程、同一帧同时识别（新客户端认它；
            // 老客户端只读上面的单模型字段 = 只跑第一个动作，行为不变）。
            "models": models,
        });
        // 相机只在路线动作里明确配了才下发（`cams` 数组 + 老客户端认的 `cam` 首路）：
        // 没配时客户端原样不带这个字段，板端就用它当前那几路（`DETECT_CAMS` /
        // 操作员手动切的），不会被改回 dogcam。
        if !primary_cfg.cams.is_empty() {
            body["cams"] = json!(primary_cfg.cams);
            body["cam"] = json!(primary_cfg.cams[0]);
        }
        if !crate::device::gateway::send_message_to_device(
            &state.device_connections,
            device_code,
            "ai_start",
            body,
        )
        .await
        {
            warn!(
                "航点 AI 识别：设备 {device_code} 不在线，{} {}{}「{point_name}」跳过",
                if scope == SCOPE_LEG {
                    "航段"
                } else {
                    "航点"
                },
                payload.point_index,
                if scope == SCOPE_LEG {
                    "（起点航点下标）"
                } else {
                    ""
                }
            );
            stop_if_current(state, &stop).await;
            return;
        }
        info!(
            "航点 AI 识别（客户端代调）开始：任务 {} {} {}「{point_name}」同时识别 {} 个模型 {} 窗口={secs}s 模式={}",
            payload.task_code,
            if scope == SCOPE_LEG {
                "航段"
            } else {
                "航点"
            },
            payload.point_index,
            models.len(),
            models
                .iter()
                .map(|model| {
                    let task = model["task"].as_str().unwrap_or("");
                    let labels = model["labels"]
                        .as_array()
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|item| item.as_str())
                                .collect::<Vec<_>>()
                                .join("/")
                        })
                        .unwrap_or_default();
                    let check_type = model["checkType"].as_str().unwrap_or("exist");
                    let expect = model["expectCount"]
                        .as_i64()
                        .map(|count| format!("x{count}"))
                        .unwrap_or_default();
                    let notify = model["notifyWhenOk"].as_bool().unwrap_or(false);
                    let mode = if check_type == "count" {
                        format!("count{expect}{}", if notify { "+notify" } else { "" })
                    } else if notify {
                        "exist+notify".to_string()
                    } else {
                        format!("exist/{}", model["alertOn"].as_str().unwrap_or("present"))
                    };
                    if labels.is_empty() {
                        format!("{task}[{mode}]")
                    } else {
                        format!("{task}({labels})[{mode}]")
                    }
                })
                .collect::<Vec<_>>()
                .join(" + "),
            if was_running {
                "config（复用已开的识别）"
            } else {
                "start"
            }
        );
        spawn_client_window_timeout(state.clone(), window_id, stop, secs);
    }

    /// 客户端回传的检出（`ai_detect`）：写告警 + 任务事件 + 企业微信推送。
    ///
    /// 客户端已按阈值过滤、并按类别去重过一次；这里再做一次双保险（窗口可能已被
    /// 新航点顶替，迟到的事件必须丢掉）。
    pub async fn on_client_detect(
        &self,
        state: &AppState,
        device_code: &str,
        payload: &AiDetectPayload,
    ) {
        let (cfg, hits) = {
            let guard = self.active.lock().await;
            let Some(window) = guard.as_ref() else {
                debug!("航点 AI 识别：没有活动窗口，丢弃检出 {}", payload.label);
                return;
            };
            if window.device_code != device_code
                || (!window.window_id.is_empty() && window.window_id != payload.window_id)
            {
                debug!(
                    "航点 AI 识别：窗口 {} 已失效，丢弃检出 {}",
                    payload.window_id, payload.label
                );
                return;
            }
            // 多模型：检出归到它所属的那个动作（老客户端不带 = 主动作）
            let Some(action) = window.action(payload.action_index) else {
                debug!(
                    "航点 AI 识别：窗口 {} 的动作 {} 不存在，丢弃检出 {}",
                    payload.window_id,
                    payload.action_index.unwrap_or(0),
                    payload.label
                );
                return;
            };
            (action.cfg.clone(), action.hits.clone())
        };
        let threshold = parse_conf(&cfg.threshold_text).unwrap_or(0.0);
        if payload.conf + 1e-9 < threshold {
            debug!(
                "航点 AI 识别：类别 {} 置信度 {:.2} 低于阈值 {threshold:.2}，忽略",
                payload.label, payload.conf
            );
            return;
        }
        // 航点窗口同类别整窗只报一次；航段窗口允许同一类别在走近 / 过了时间间隔后
        // 再次上报（客户端已按画面下方 1/3 近距 + 采集间隔去重，这里不能把后面那条丢掉）
        if cfg.scope != SCOPE_LEG
            && hits
                .lock()
                .await
                .iter()
                .any(|hit| hit.label == payload.label)
        {
            return;
        }
        // 客户端随检出带上来的命中帧（路径 + base64）：读不到图就只发卡片
        let image = payload.evidence_image.as_deref().and_then(|raw| {
            match crate::alert::notify::evidence_image(raw) {
                Ok(image) => Some(image),
                Err(error) => {
                    warn!("AI 识别：客户端上报的检出证据图不可用，只发卡片: {error}");
                    None
                }
            }
        });
        record_hit(
            state,
            &cfg,
            &payload.label,
            payload.conf,
            &payload.reason,
            &hits,
            &payload.evidence,
            image,
            &payload.cam,
            &payload.cam_title,
        )
        .await;
    }

    /// 客户端回报云端模型调用失败（`ai_error`）：写一条任务事件流（不落告警、不派单）。
    ///
    /// 板端 `cloud_ai.detect()` 失败时仍返回 `ok=true + 0 框 + cloud_error`（失败安全），
    /// 如果平台不把这条拿出来，额度用尽 / key 失效 / 断网在时间线上就只能看到
    /// 「一个都没找到」——现场分不清是没目标还是模型根本没调通。
    pub async fn on_client_error(
        &self,
        state: &AppState,
        device_code: &str,
        payload: &AiErrorPayload,
    ) {
        let error = payload.error.trim();
        if error.is_empty() {
            return;
        }
        let (cfg, errors, engine, model) = {
            let guard = self.active.lock().await;
            let Some(window) = guard.as_ref() else {
                debug!("航点 AI 识别：没有活动窗口，丢弃云端调用失败报告");
                return;
            };
            if window.device_code != device_code
                || (!window.window_id.is_empty() && window.window_id != payload.window_id)
            {
                debug!(
                    "航点 AI 识别：窗口 {} 已失效，丢弃云端调用失败报告",
                    payload.window_id
                );
                return;
            }
            let Some(action) = window.action(payload.action_index) else {
                debug!(
                    "航点 AI 识别：窗口 {} 的动作 {} 不存在，丢弃云端调用失败报告",
                    payload.window_id,
                    payload.action_index.unwrap_or(0)
                );
                return;
            };
            let engine = payload.engine.trim();
            let engine = if engine.is_empty() {
                action.cfg.engine.clone()
            } else {
                engine.to_string()
            };
            let model = payload
                .model
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
                .or_else(|| action.cfg.cloud_model.clone());
            (action.cfg.clone(), action.errors.clone(), engine, model)
        };
        let key = format!("{engine}|{}|{error}", model.as_deref().unwrap_or(""));
        if !errors.lock().await.insert(key) {
            debug!("航点 AI 识别：云端调用失败 {error} 已记录过，忽略重复上报");
            return;
        }
        record_ai_error(state, &cfg, &engine, model.as_deref(), error).await;
    }

    /// 客户端回报窗口结束（`ai_end`）：收尾 + 记一条任务事件。
    pub async fn on_client_end(&self, state: &AppState, device_code: &str, payload: &AiEndPayload) {
        let taken = {
            let mut guard = self.active.lock().await;
            let matches = guard
                .as_ref()
                .map(|window| {
                    window.device_code == device_code
                        && (window.window_id.is_empty() || window.window_id == payload.window_id)
                })
                .unwrap_or(false);
            if !matches {
                // 服务端已关窗（任务终态 / 离开航点 / 被新航点顶替）后才到的 ai_end：
                // 不重复记事件，但留一行 debug——排查「窗口为什么没结束记录」时能对上
                debug!(
                    "航点 AI 识别：窗口 {} 已失效或已关闭，忽略 ai_end（{}）",
                    payload.window_id, payload.reason
                );
                return;
            }
            guard.take()
        };
        let Some(window) = taken else {
            return;
        };
        let hits = window.total_hits().await;
        let at = now();
        // 「看满了一个都没找到」：数量任务算数量不一致，exist + alertOn=missing 算未检出。
        // 看满 = 客户端回报窗口正常到期，或窗口实际已开够 `dwell` 秒（见 [`settle_no_hit`]）。
        //
        // **每个动作各结算自己的结论**（板端多个模型同时识别，各自有检查数量）：
        // 主动作沿用客户端上报的 `hits`（老客户端只有它），其余动作按自己收到过的
        // 检出判断（没报过就按「看满没找到」走，去重键带动作序号不会互相顶掉）。
        let enough = payload.expired || watched_enough(&window.primary().cfg, window.watched());
        let multi = window.actions.len() > 1;
        // 本窗口**实际跑了几个模型**（老客户端不发 `models` = 1：只跑了第一个）。
        // 平台下发了多个模型但客户端 / 板端只跑了一个时，没跑的动作不能结算成
        // 「未检出 / 数量不一致」（那是凭空告警），只写一条任务时间线留痕。
        let ran = payload
            .models
            .map(|count| count.max(1) as usize)
            .unwrap_or(1)
            .min(window.actions.len());
        let mut skipped: Vec<usize> = Vec::new();
        for (index, action) in window.actions.iter().enumerate() {
            if index >= ran {
                skipped.push(index);
                continue;
            }
            // 老客户端（单动作）只报总检出数 `payload.hits`；多模型时每个动作各算各的
            // ——不能拿窗口总检出数去顶主动作，否则「另一个模型看到了」会把主动作的
            // 「数量不一致」吞掉。
            let action_hit_count = action.hits.lock().await.len();
            let action_hits = action_hit_count > 0;
            let seen = if index == 0 && !multi {
                payload.hits > 0 || action_hits
            } else {
                action_hits
            };
            let found = if index == 0 && !multi {
                payload.hits.max(action_hit_count as i64).max(0) as usize
            } else {
                action_hit_count
            };
            // 云端调用失败时（本窗口收到过 `cloud_error`），云端 / 混合引擎动作
            // 不能结算「看满没找到」：那是没调成功，不是数量 0 ≠ N（本地引擎照常）。
            let cloud_unreliable =
                payload.cloud_error && matches!(action.cfg.engine.as_str(), "cloud" | "hybrid");
            settle_no_hit(
                state,
                &action.cfg,
                seen,
                &action.alerted,
                &action.notified,
                enough && !cloud_unreliable,
                found,
            )
            .await;
        }
        if !skipped.is_empty() {
            let names: Vec<String> = skipped
                .iter()
                .map(|index| format!("第 {} 个动作", index + 1))
                .collect();
            let cfg = window.primary().cfg.clone();
            let content = format!(
                "AI 识别未执行：{}配了 {} 个「AI 识别」动作，本窗口只跑了前 {} 个\
                 （老客户端 / 板端不支持同时识别）；未执行：{}；结论未计入告警",
                place_label(&cfg),
                window.actions.len(),
                ran,
                names.join("、"),
            );
            info!("任务 {} {content}", window.task_code);
            if let Err(error) = insert_task_event(&state.db, &cfg, &at, &content).await {
                warn!("AI 识别：写任务事件失败: {error}");
            }
        }
        info!(
            "航点 AI 识别结束（客户端回报）：任务 {} 航点 {}「{}」{}，上报 {hits} 类目标（{} 个模型，实际跑了 {} 个）",
            window.task_code,
            window.point_index,
            window.point_name,
            payload.reason,
            window.actions.len(),
            ran
        );
        let content = format!(
            "AI 识别窗口结束：{}（上报 {hits} 类目标，客户端回报 {}）",
            if payload.reason.trim().is_empty() {
                "无原因"
            } else {
                payload.reason.as_str()
            },
            payload.hits
        );
        if let Err(error) = insert_task_event(&state.db, &window.primary().cfg, &at, &content).await
        {
            warn!("AI 识别：写任务事件失败: {error}");
        }
        // 客户端已经收尾了，但图可能还在后面（`ai_evidence` 跟着 `ai_end` 到）：留下窗口痕迹
        self.remember(window).await;
    }

    /// 客户端转发的「数量不一致」（`ai_alert`）：告警中心 + 任务时间线 + 企业微信。
    ///
    /// 判定在板端做（Agent 知道本帧到底画出了几个框，也有证据图和 `result.json`）；
    /// 这里只做归属校验与去重：同一个窗口只落一条告警，迟到（窗口已被新航点顶替）
    /// 的直接丢弃，避免旧航点的结论污染新航点。
    pub async fn on_client_alert(
        &self,
        state: &AppState,
        device_code: &str,
        payload: &AiAlertPayload,
    ) {
        let Some((cfg, alerted, expect, check_type)) = self
            .resolve_count_action(device_code, &payload.window_id, payload.action_index)
            .await
        else {
            debug!(
                "航点 AI 识别：窗口 {} 已失效（不在活动窗口 / recent 里），丢弃数量告警",
                payload.window_id
            );
            return;
        };
        if check_type != "count" {
            // 存在性任务不判数量：脏数据/旧客户端误报一律丢弃
            debug!("航点 AI 识别：本窗口是存在性任务，忽略数量告警");
            return;
        }
        let Some(expect) = payload.expect_count.filter(|value| *value > 0).or(expect) else {
            // 没配「检查目标数量」却收到告警：按脏数据丢弃（不猜数量）
            warn!("航点 AI 识别：收到数量告警但本窗口没配检查数量，忽略: {payload:?}");
            return;
        };
        if alerted.swap(true, Ordering::Relaxed) {
            debug!("航点 AI 识别：本窗口已报过数量告警，忽略重复上报");
            return;
        }
        let found = payload.found_count.unwrap_or(0).max(0);
        // 客户端随告警带上来的证据图（base64）；校验不过就只发卡片
        let image = payload.evidence_image.as_deref().and_then(|raw| {
            match crate::alert::notify::evidence_image(raw) {
                Ok(image) => Some(image),
                Err(error) => {
                    warn!("AI 识别：客户端上报的证据图不可用，只发卡片: {error}");
                    None
                }
            }
        });
        record_count_alert(
            state,
            &cfg,
            found,
            expect,
            &payload.evidence,
            &payload.reason,
            image,
            &payload.found_cam,
            &payload.found_cam_title,
        )
        .await;
    }

    /// 客户端转发的「数量核对一致」（`ai_count`）：**只推企业微信回执**。
    ///
    /// 数量任务默认只有「不一致」才出声（[`record_count_alert`]）；有的现场想把
    /// 「这轮核对上了」也留在群里，动作里勾了 `notifyWhenOk`（老字段 `notifyWhenCountOk`）才走到这里。
    /// 这类消息不是告警：不落 `alerts`、不派单、不建工单（见 [`crate::alert::notify::count_matched`]）。
    pub async fn on_client_count(
        &self,
        state: &AppState,
        device_code: &str,
        payload: &AiCountPayload,
    ) {
        let Some((cfg, alerted, expect, _check_type)) = self
            .resolve_count_action(device_code, &payload.window_id, payload.action_index)
            .await
        else {
            debug!(
                "航点 AI 识别：窗口 {} 已失效（不在活动窗口 / recent 里），丢弃数量一致通知",
                payload.window_id
            );
            return;
        };
        if cfg.check_type != "count" {
            // 存在性任务没有「数量一致」这种结论：脏数据 / 旧客户端误报一律丢弃
            debug!("航点 AI 识别：本窗口是存在性任务，忽略数量一致通知");
            return;
        }
        if !cfg.notify_when_ok {
            // 动作里没勾「数量一致也通知」：客户端本不该发（新客户端会按 `ai_start` 自己门控）
            debug!("航点 AI 识别：本窗口未开启「数量一致也通知」，忽略 ai_count");
            return;
        }
        let Some(expect) = payload.expect_count.filter(|value| *value > 0).or(expect) else {
            warn!("航点 AI 识别：收到数量一致通知但本窗口没配检查数量，忽略: {payload:?}");
            return;
        };
        // 只认「确实对上了」的结论：不一致（或没带检出数）走 `ai_alert` 那条路，
        // 这里**不能**拿 expect 当成 found 凑一个一致出来
        let Some(found) = payload.found_count.filter(|value| *value >= 0) else {
            warn!("航点 AI 识别：数量一致通知没带 foundCount，忽略: {payload:?}");
            return;
        };
        if found != expect {
            debug!(
                "航点 AI 识别：数量一致通知的检出色数 {} ≠ 检查数量 {expect}，忽略（不一致走 ai_alert）",
                found
            );
            return;
        }
        // 与数量告警共用「本窗口结论已上报」标志：`plan_hit` 只发一次，抖动重发也合并
        if alerted.swap(true, Ordering::Relaxed) {
            debug!("航点 AI 识别：本窗口结论已上报过，忽略重复的数量一致通知");
            return;
        }
        let image = payload.evidence_image.as_deref().and_then(|raw| {
            match crate::alert::notify::evidence_image(raw) {
                Ok(image) => Some(image),
                Err(error) => {
                    warn!("AI 识别：数量一致通知的证据图不可用，只发卡片: {error}");
                    None
                }
            }
        });
        record_count_ok(
            state,
            &cfg,
            found,
            expect,
            &payload.evidence,
            image,
            &payload.found_cam,
            &payload.found_cam_title,
        )
        .await;
    }

    /// 客户端补发的命中帧（`ai_evidence`）：告警卡片早就发过，这里**只补一张图**。
    ///
    /// 什么时候会走这条路：板端 `_plan_frame` 要连采 3 帧命中才画框存证，命中帧稀疏时
    /// 采样一直到窗口收尾（客户端 POST `/api/detect/stop` → `_plan_flush`）才结束，
    /// 那时客户端已经用 8s 兜底把卡片发出去了。停识别后图才落盘，所以单独补报。
    ///
    /// 归到哪条告警：先找还开着的窗口，再找刚关掉的（`recent`）——平台「已离开航点」
    /// 关窗在前、客户端扫盘上报在后，所以**后者才是常态**；两边都按「本窗口里还没
    /// 带过图的那条检出」定位，已带过就不重复发。
    pub async fn on_client_evidence(
        &self,
        state: &AppState,
        device_code: &str,
        payload: &AiEvidencePayload,
    ) {
        let Some(image) = payload.evidence_image.as_deref().and_then(|raw| {
            match crate::alert::notify::evidence_image(raw) {
                Ok(image) => Some(image),
                Err(error) => {
                    warn!("AI 识别：补发的证据图不可用，跳过: {error}");
                    None
                }
            }
        }) else {
            return;
        };
        let Some(alert_code) = self
            .claim_alert_for_evidence(device_code, &payload.window_id, payload.label.as_deref())
            .await
        else {
            // 窗口既不在 `active` 也不在 `recent`，或者本窗口的检出都带过图：
            // 前者是真丢图（现场只看得到「没图」），用 info 留一条线索
            info!(
                "航点 AI 识别：窗口 {} 的检出都带过图（或窗口已过期），忽略补发的证据图",
                payload.window_id
            );
            return;
        };
        info!(
            "航点 AI 识别：补发命中帧证据图（{} 字节，告警 {alert_code}，任务 {} 航点 {:?}，证据：{}）",
            image.bytes,
            payload.task_code,
            payload.point_index,
            payload.evidence.trim()
        );
        // 晚到的图同样留档到平台：工单详情 / 告警中心要能看到这张图（不只是群里那一张）
        crate::alert::evidence::store(
            state,
            &alert_code,
            payload.label.as_deref(),
            &payload.evidence,
            Some(&image),
        )
        .await;
        crate::alert::notify::alert_evidence(&state.notify(), &alert_code, image).await;
    }

    /// 客户端补发数量核对的**带框标记视频**（`ai_video`）：企业微信群机器人没有
    /// `video` 消息类型，只能当普通文件（`upload_media?type=file` → `msgtype=file`）
    /// 发到群里（卡片/图片早已发过，不重发）。
    ///
    /// `kind = alert` 归到本窗口那条数量告警（去重键与 `ai_dedup_key(config, "count")`
    /// 同一口径，直接查 `alerts.dedup_key`）；`kind = ok` 是数量一致回执（不落告警）。
    pub async fn on_client_video(
        &self,
        state: &AppState,
        device_code: &str,
        payload: &AiVideoPayload,
    ) {
        // 新流程（长视频）：先报 `state=uploading`（只带元数据）→ 平台建异步回传任务
        // 并回一条观看链接；客户端再异步 POST `/api/recordings/ingest`（meta.uploadId），
        // 落库时把任务标 ready，观看页自动切播放器。不再把大 mp4 塞进企业微信群。
        let phase = payload
            .state
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let upload_id = payload
            .upload_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .unwrap_or_default()
            .to_string();
        if !upload_id.is_empty() {
            if phase == "uploading" || phase == "pending" {
                let task = if payload.task_code.trim().is_empty() {
                    payload.plan_id.trim()
                } else {
                    payload.task_code.trim()
                };
                let job = crate::media::recordings::VideoJobInput {
                    upload_id: &upload_id,
                    task_code: task,
                    plan_id: Some(payload.plan_id.trim()).filter(|v| !v.is_empty()),
                    point_index: payload.point_index.unwrap_or(-1),
                    action_index: payload.action_index.unwrap_or(0).max(0),
                    scope: if payload.scope.trim().is_empty() {
                        "leg"
                    } else {
                        payload.scope.trim()
                    },
                    kind: if payload.kind.trim().is_empty() {
                        "alert"
                    } else {
                        payload.kind.trim()
                    },
                    device_code,
                    point_name: payload.point_name.as_deref().map(str::trim),
                    expected_bytes: payload.video_size.unwrap_or(0).max(0),
                    duration_sec: payload.duration_sec.unwrap_or(0.0).max(0.0),
                };
                if let Err(error) = crate::media::recordings::start_video_job(&state.db, &job).await
                {
                    warn!("AI 识别：登记标记视频回传任务失败: {error}");
                    return;
                }
                let Some(base) = state.config.public_url.as_deref() else {
                    warn!("AI 识别：未配置 public_url，无法生成标记视频观看链接");
                    return;
                };
                let token = match crate::media::recordings::sign_watch_token(
                    &state.config.jwt_secret,
                    &upload_id,
                    crate::media::recordings::WATCH_TOKEN_TTL_SECS,
                ) {
                    Ok(token) => token,
                    Err(error) => {
                        warn!("AI 识别：生成观看令牌失败: {error}");
                        return;
                    }
                };
                let url = format!(
                    "{}/api/recordings/watch?vt={}",
                    base.trim_end_matches('/'),
                    token
                );
                let info = crate::alert::notify::VideoLinkInfo {
                    url,
                    task_code: task.to_string(),
                    point_name: payload.point_name.clone().unwrap_or_default(),
                    file_size: payload.video_size.unwrap_or(0).max(0),
                    duration_sec: payload.duration_sec.unwrap_or(0.0).max(0.0),
                };
                let kind = payload.kind.trim().to_ascii_lowercase();
                if kind == "alert" {
                    let key = ai_video_dedup_key(device_code, payload);
                    let row: Option<(String,)> = sqlx::query_as(
                        "SELECT alert_code FROM alerts WHERE dedup_key = ?1 ORDER BY id DESC LIMIT 1",
                    )
                    .bind(&key)
                    .fetch_optional(&state.db)
                    .await
                    .ok()
                    .flatten();
                    match row {
                        Some((alert_code,)) => {
                            info!(
                                "AI 识别：数量告警标记视频开始回传，已发观看链接（任务 {}，任务 id {upload_id}）",
                                payload.task_code
                            );
                            crate::alert::notify::alert_video_link(
                                &state.notify(),
                                &alert_code,
                                info,
                            )
                            .await;
                        }
                        None => {
                            debug!("AI 识别：找不到对应的数量告警（去重键 {key}），跳过观看链接")
                        }
                    }
                } else if kind == "ok" {
                    crate::alert::notify::count_video_link(
                        &state.notify(),
                        device_code,
                        &payload.task_code,
                        &payload.window_id,
                        info,
                    )
                    .await;
                }
                return;
            }
            if phase == "failed" {
                let error = payload.evidence.trim();
                let error = if error.is_empty() {
                    "板端标记视频上传失败"
                } else {
                    error
                };
                if let Err(e) =
                    crate::media::recordings::fail_video_job(&state.db, &upload_id, error).await
                {
                    warn!("AI 识别：标记回传任务失败状态落库失败: {e}");
                }
                return;
            }
            if phase == "ready" {
                if let Some(recording_id) = payload.recording_id {
                    let _ = crate::media::recordings::finish_video_job(
                        &state.db,
                        &upload_id,
                        recording_id,
                        payload.video_size.unwrap_or(0).max(0),
                        payload.duration_sec.unwrap_or(0.0).max(0.0),
                    )
                    .await;
                }
                return;
            }
        }
        let file = payload.evidence_video.as_deref().and_then(|raw| {
            let name = ai_video_file_name(payload);
            match crate::alert::notify::video_file(raw, &name) {
                Ok(file) => Some(file),
                Err(error) => {
                    warn!("AI 识别：客户端上报的标记视频不可用，跳过: {error}");
                    None
                }
            }
        });
        let Some(file) = file else {
            return;
        };
        let kind = payload.kind.trim().to_ascii_lowercase();
        if kind == "alert" {
            let key = ai_video_dedup_key(device_code, payload);
            let row: Option<(String,)> = sqlx::query_as(
                "SELECT alert_code FROM alerts WHERE dedup_key = ?1 ORDER BY id DESC LIMIT 1",
            )
            .bind(&key)
            .fetch_optional(&state.db)
            .await
            .ok()
            .flatten();
            match row {
                Some((alert_code,)) => {
                    info!(
                        "航点 AI 识别：补发数量告警标记视频（{} 字节，告警 {alert_code}，任务 {}，证据：{}）",
                        file.bytes.len(),
                        payload.task_code,
                        payload.evidence.trim()
                    );
                    crate::alert::notify::alert_video(&state.notify(), &alert_code, file).await;
                }
                None => debug!("航点 AI 识别：找不到对应的数量告警（去重键 {key}），跳过标记视频"),
            }
        } else if kind == "ok" {
            info!(
                "航点 AI 识别：补发数量一致回执的标记视频（{} 字节，任务 {}）",
                file.bytes.len(),
                payload.task_code
            );
            crate::alert::notify::count_video(
                &state.notify(),
                device_code,
                &payload.task_code,
                &payload.window_id,
                file,
            )
            .await;
        } else {
            debug!(
                "航点 AI 识别：未知的 ai_video kind（{}），忽略",
                payload.kind
            );
        }
    }
}

/// `ai_video` 归到哪条数量告警：与 [`ai_dedup_key`] 同一口径（航段带 `leg:` 前缀，
/// 第 2 个及之后的动作带 `a<N>:` 前缀，`what = count`）。
fn ai_video_dedup_key(device_code: &str, payload: &AiVideoPayload) -> String {
    let task = if payload.task_code.trim().is_empty() {
        payload.plan_id.trim()
    } else {
        payload.task_code.trim()
    };
    let scope = if payload.scope.trim().eq_ignore_ascii_case(SCOPE_LEG) {
        "leg:"
    } else {
        ""
    };
    let action_index = payload.action_index.unwrap_or(0).max(0) as usize;
    let action = if action_index == 0 {
        String::new()
    } else {
        format!("a{}:", action_index + 1)
    };
    format!(
        "ai:{}:{}:{}:{}{}count",
        device_code.trim(),
        task,
        payload.point_index.unwrap_or(0),
        scope,
        action
    )
}

/// 群里展示的标记视频文件名：`AI标记_<任务号>_<航点/航段下标+1>.mp4`。
fn ai_video_file_name(payload: &AiVideoPayload) -> String {
    let task = if payload.task_code.trim().is_empty() {
        payload.plan_id.trim()
    } else {
        payload.task_code.trim()
    };
    let task: String = task
        .chars()
        .map(|ch| if ch == '/' || ch == '\\' { '_' } else { ch })
        .collect();
    format!(
        "AI标记_{}_P{}.mp4",
        if task.is_empty() { "task" } else { &task },
        payload.point_index.unwrap_or(0).max(0) + 1
    )
}
