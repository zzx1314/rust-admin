//! 识别窗口：启停板端 Agent、消费 SSE、关窗收尾（含晚到的存证图）。

use super::*;

/// 一个模型的收尾材料：（这个模型的 `AiStart` 视图, 上报类别数, 待补的证据/检出）
pub(crate) type ModelOutcome = (AiStart, usize, Leftover);

impl AiPatrol {
    /// 窗口主流程：到点先让板端**预热** → 等本体停稳 → 登记计划 + 收 SSE → 收尾。
    ///
    /// 为什么拆两段（2026-11-25 现场）：5009 的 `patrol.point_arrived` 只是位置到了，
    /// 本体还要原地转到 `heading` 才进 `patrol.waiting`（实测 2~3s）。那几秒画面在转：
    ///
    /// - 提前开窗的好处是能把板端起模型（~1s）+ 抓帧/画框 OSD（~2s）与转身**重叠**，
    ///   停稳就能出框；
    /// - 但转身帧不能进结论（无效帧 + 转动扫过的瞬时命中会被算成数量结论）。
    ///
    /// 所以第一段不带计划（`plan_id` 不传：板端不计数量、不写存证），停稳后再用
    /// `/api/detect/config` 把计划热更新下去，才开始读 SSE。老本体不报 `waiting` 时
    /// 由 [`WAITING_GRACE`] 兜底（退回“到点就开始算”）。
    ///
    /// **航段窗口（`start.scope == Leg`）走另一条路**：起步时狗已经在走这一段，没有
    /// 转身阶段，直接带计划开识别、立刻开始读 SSE（不预热、不等停稳）。
    pub(crate) async fn run_window(
        self: Arc<Self>,
        out_tx: mpsc::Sender<WsMessage>,
        start: AiStart,
        cancel: Arc<Notify>,
        cancelled: Arc<AtomicBool>,
    ) {
        // 这个窗口在起来之前就被新窗口顶替 / 被平台关掉了：别再去板端起识别。
        // 两个窗口并发 `start` 时后到的必吃板端「识别已在运行，请先停止」，而先起的那个
        // 随后被顶替又会把它停掉（2026-12-22 `TK-1222-43`：`ai_stop` 与航段起步赛跑，
        // 客户端 120ms 内发了两条 `ai_point`）。
        if cancelled.load(Ordering::Acquire) || self.superseded(&start).await {
            debug!(
                "航点 AI 识别：窗口 {} 在启动前已被顶替 / 关闭，跳过（{} {}）",
                start.window_id,
                start.scope.label(),
                start.point_index
            );
            return;
        }
        // 这个窗口要同时识别哪几个模型（新平台下发 `models`；老平台 = 单模型自己）
        let mut views = start.model_views();
        let multi = views.len() > 1;
        // 板端能不能同时跑多个模型（`/api/detect/status` 的 `multi_model`）。
        // 老/单模型板端只能一次跑一个：同一个窗口里按切片依次跑（降级），
        // 停留时长不变，只是每个模型分到的时间少一些。
        //
        // 同一个节点上两个「AI 识别」动作选了**同一个场景（模型包）**时也不能并行：
        // 板端 `_norm_models` / `_plan_set` 按场景名去重（一个场景一份计划、一条事件流），
        // 同时下发会把第二个动作吃掉，两条 consume 又都按 `task` 匹配到同一批事件，
        // 结果同一帧被上报成两条告警（2026-12-29 广汇二期 P2：hybrid 汽车 + cloud 未规范停车
        // 都配 fire-lane → AL-3029 / AL-3030 同图同文、两张工单）。改成按切片依次跑，
        // 每片只带一个模型，板端 `config` 会按片切换场景参数（引擎 / 相机 / 类别）。
        let duplicate_scene = {
            let mut seen: HashSet<&str> = HashSet::new();
            views.iter().any(|view| !seen.insert(view.task.as_str()))
        };
        let parallel = multi && !duplicate_scene && self.ensure_parallel().await;
        if parallel {
            // 并行时几个模型的整帧存证写进同一个 `pt<n>/`（文件名带 `<模型>__` 前缀）：
            // 视图上打标， `consume` / `finish` 扫目录时只认自己那个模型的文件，
            // 否则会把别人的画面挂到这一类的告警上（见 [`whole_frame_prefix`]）。
            for view in &mut views {
                view.models_parallel = true;
            }
        }
        if multi && duplicate_scene && start.scope != AiScope::Leg {
            warn!(
                "航点 AI 识别：{} 个动作共用同一场景（{}），不能并行；改按切片依次识别（每个约 {}s）",
                views.len(),
                views
                    .iter()
                    .map(|view| view.task.as_str())
                    .collect::<Vec<_>>()
                    .join("/"),
                (start.secs / views.len() as u64).max(1)
            );
        } else if multi && !parallel && start.scope != AiScope::Leg {
            warn!(
                "航点 AI 识别：板端不支持同时识别（`/api/detect/status` 没有 multi_model），\
                 本次 {} 个模型按切片依次跑（每个约 {}s）；升级板端 backpack-agent 可同时识别",
                views.len(),
                (start.secs / views.len() as u64).max(1)
            );
        }

        // 航段窗口（`start.scope == Leg`）：起步即开始算（狗已经在走这一段，没有「转身」
        // 阶段），不需要预热 / 等停稳，直接带计划开起来。
        //
        // 一个航段可以配多个「AI 识别」动作（新平台把整段的模型放进同一个窗口）：
        // - 板端能同时识别（`multi_model`）：一次 `start` 起全部模型，每个模型一条 SSE
        //   各读各的，窗口收口（到达下一个航点 / 任务结束 / 到期）时逐模型结算；
        // - 老板端单模型：**只跑第一个**，并在 `ai_end.models` 里如实回报「跑了 1 个」
        //   （顺序切片在航段上不可行：窗口寿命 = 走完这一段的时间，`secs` 只是 30 min
        //   兜底，没有可均分的时长）。平台据此不结算没跑的动作 + 写任务时间线。
        if start.scope == AiScope::Leg {
            let ran_views: &[AiStart] = if multi && !parallel {
                &views[..1]
            } else {
                &views
            };
            if multi && duplicate_scene {
                warn!(
                    "航段 AI 识别：{} 个动作共用同一场景（{}），无法并行（板端按场景名建计划/事件流），\
                     本航段只跑第 1 个（{}）",
                    views.len(),
                    views
                        .iter()
                        .map(|view| view.task.as_str())
                        .collect::<Vec<_>>()
                        .join("/"),
                    ran_views[0].task
                );
            } else if multi && !parallel {
                warn!(
                    "航段 AI 识别：板端不支持同时识别（`/api/detect/status` 没有 multi_model），\
                     本航段 {} 个模型只跑第 1 个（{}）；升级板端 backpack-agent 可同时识别",
                    views.len(),
                    ran_views[0].task
                );
            }
            let primary = &ran_views[0];
            let plan = Self::session_body(primary, ran_views, true);
            match self.post_detect(primary, &primary.action, &plan).await {
                Ok(_) => info!(
                    "航段 AI 识别开始：{} 个模型（{}），窗口上限={}s（到达下一个航点停）",
                    ran_views.len(),
                    ran_views
                        .iter()
                        .map(|view| if view.labels.is_empty() {
                            view.task.clone()
                        } else {
                            format!("{}({})", view.task, view.labels.join("/"))
                        })
                        .collect::<Vec<_>>()
                        .join(" + "),
                    primary.secs
                ),
                Err(error) => {
                    warn!("航段 AI 识别：启动失败（场景 {}）: {error}", primary.task);
                    // 启动就失败：窗口没真正开起来，别让「未命中」被算成数量不一致
                    let _ = self
                        .finish(
                            &out_tx,
                            &start,
                            &format!("启动失败: {error}"),
                            0,
                            false,
                            Leftover::default(),
                            SystemTime::now() - EVIDENCE_MTIME_SLACK,
                        )
                        .await;
                    return;
                }
            }
            let since = SystemTime::now() - EVIDENCE_MTIME_SLACK;
            let mut outcomes: Vec<ModelOutcome> = Vec::new();
            let mut stopped_early = false;
            if ran_views.len() > 1 {
                let mut handles = Vec::new();
                for view in ran_views {
                    let this = self.clone();
                    let out = out_tx.clone();
                    let cancel = cancel.clone();
                    let cancelled = cancelled.clone();
                    let view = view.clone();
                    handles.push(tokio::spawn(async move {
                        this.consume(&out, &view, &cancel, &cancelled, since).await
                    }));
                }
                for view in ran_views.iter() {
                    let Ok((hits, stopped, leftover)) = handles.remove(0).await else {
                        continue;
                    };
                    stopped_early |= stopped;
                    outcomes.push((view.clone(), hits, leftover));
                }
            } else {
                let (hits, stopped, leftover) = self
                    .consume(&out_tx, primary, &cancel, &cancelled, since)
                    .await;
                stopped_early = stopped;
                outcomes.push((primary.clone(), hits, leftover));
            }
            let reason = if stopped_early {
                "到达下一个航点 / 任务结束".to_string()
            } else {
                format!("窗口到期（{}s）", primary.secs)
            };
            let _ = self
                .close_session(
                    &out_tx,
                    &start,
                    ran_views,
                    outcomes,
                    &reason,
                    !stopped_early,
                    since,
                )
                .await;
            return;
        }

        // 第一条：预热。**一次**把全部模型起起来（板端每个模型一个推理进程），
        // 此时不带计划（转身期的命中不进结论）。
        let action = start.action.as_str();
        // 预热：能同时识别就一次起全部模型；老板端只起第一个（后面的靠 `config` 热切换）
        let preheat_views: &[AiStart] = if parallel {
            &views
        } else {
            std::slice::from_ref(&start)
        };
        let preheat = Self::session_body(&start, preheat_views, false);
        if let Err(error) = self.post_detect(&start, action, &preheat).await {
            warn!(
                "航点 AI 识别：启动失败（{} 个模型，{}）: {error}",
                views.len(),
                views
                    .iter()
                    .map(|v| v.task.as_str())
                    .collect::<Vec<_>>()
                    .join("/")
            );
            // 启动就失败：窗口没真正开起来，别让「未命中」被算成数量不一致
            let owner = self
                .finish(
                    &out_tx,
                    &start,
                    &format!("启动失败: {error}"),
                    0,
                    false,
                    Leftover::default(),
                    SystemTime::now() - EVIDENCE_MTIME_SLACK,
                )
                .await;
            // 这个模型组起不来不能把同一航点的下一组也拖死（老平台一窗一动作）
            if owner && start.models.is_empty() {
                self.advance_after(&out_tx, &start).await;
            }
            return;
        }

        // 第二条：等本体真正停稳（转身 2~3s），这段时间的帧不计数量。
        if !self.wait_settled(&start.task_code, start.point_index).await {
            debug!(
                "航点 AI 识别：任务 {} 航点 {} 没等到停稳事件（{}s），按老行为开始计数",
                start.task_code,
                start.point_index,
                self.settle_grace.as_secs()
            );
        }
        // 第三条：带计划热更新（每个模型各自的检查数量 / 存证目录）。
        // 降级路径（老板端）这里不下：每一片的 `config` 自己带计划（一次只跑一个模型）。
        if (parallel || !multi)
            && let Err(error) = self
                .post_detect(&start, "config", &Self::session_body(&start, &views, true))
                .await
        {
            warn!("航点 AI 识别：停稳后登记航点计划失败（存证 / 数量核对可能缺失）: {error}");
        }
        let since = SystemTime::now() - EVIDENCE_MTIME_SLACK;
        info!(
            "航点 AI 识别开始：任务 {} 航点 {}「{}」同时识别 {} 个模型（{}，{}）窗口={}s",
            start.task_code,
            start.point_index,
            start.point_name,
            views.len(),
            views
                .iter()
                .map(|view| if view.labels.is_empty() {
                    view.task.clone()
                } else {
                    format!("{}({})", view.task, view.labels.join("/"))
                })
                .collect::<Vec<_>>()
                .join(" + "),
            if parallel { "并行" } else { "切片降级" },
            start.secs
        );

        // 第四条：收事件。
        // - 并行：每个模型一条 SSE（板端 broadcaster 广播给所有订阅者），各读各的；
        // - 降级（板端单模型）：同一个窗口里按切片依次跑，每片用该模型自己的参数。
        let mut outcomes: Vec<ModelOutcome> = Vec::new();
        let mut stopped_early = false;
        if !multi {
            // 单模型（老平台 / 一窗一动作）：预热 + 计划已经在上面下好，直接收事件
            let (hits, stopped, leftover) = self
                .consume(&out_tx, &start, &cancel, &cancelled, since)
                .await;
            stopped_early = stopped;
            outcomes.push((start.clone(), hits, leftover));
        } else if parallel {
            let mut handles = Vec::new();
            for view in &views {
                let this = self.clone();
                let out = out_tx.clone();
                let cancel = cancel.clone();
                let cancelled = cancelled.clone();
                let view = view.clone();
                handles.push(tokio::spawn(async move {
                    this.consume(&out, &view, &cancel, &cancelled, since).await
                }));
            }
            for view in views.iter() {
                let Ok((hits, stopped, leftover)) = handles.remove(0).await else {
                    continue;
                };
                stopped_early |= stopped;
                outcomes.push((view.clone(), hits, leftover));
            }
        } else {
            let slice = (start.secs / views.len() as u64).max(1);
            for (index, view) in views.iter().enumerate() {
                let mut view = view.clone();
                // 最后一片吃掉余数：总时长仍受窗口约束
                view.secs = if index + 1 == views.len() {
                    start.secs.saturating_sub(slice * index as u64).max(1)
                } else {
                    slice
                };
                // 预热已经起好了第一个模型（不带计划）；每片都用 `config`：
                // 第一片是「补计划」，后面几片是「换模型 + 各自的计划」。
                let action = "config";
                if let Err(error) = self
                    .post_detect(
                        &view,
                        action,
                        &Self::session_body(&view, std::slice::from_ref(&view), true),
                    )
                    .await
                {
                    warn!("航点 AI 识别：切片启动失败（场景 {}）: {error}", view.task);
                    continue;
                }
                let (hits, stopped, leftover) = self
                    .consume(
                        &out_tx,
                        &view,
                        &cancel,
                        &cancelled,
                        SystemTime::now() - EVIDENCE_MTIME_SLACK,
                    )
                    .await;
                outcomes.push((view, hits, leftover));
                if stopped {
                    stopped_early = true;
                    break;
                }
            }
        }

        let expired = !stopped_early;
        let reason = if stopped_early {
            "任务结束 / 被新航点顶替".to_string()
        } else {
            format!("窗口到期（{}s）", start.secs)
        };
        let owner = self
            .close_session(&out_tx, &start, &views, outcomes, &reason, expired, since)
            .await;
        // 老平台（一窗一个动作）才需要接着请求同一航点的下一个动作；
        // 新平台的窗口已经包含整点的全部模型，不再推进。
        if owner && !stopped_early && start.models.is_empty() {
            self.advance_after(&out_tx, &start).await;
        }
    }

    /// `/api/detect/start|config` 的载荷：模型列表（+ 计划参数）。
    ///
    /// 板端 `detect.py` 认 `models`：一个模型一个推理进程、同一帧同时识别；
    /// 只给它一条时就是老的单模型行为。计划参数里的 `models[*].check_type` /
    /// `expect_count` 让板端给每个模型各建一份计划（各自的存证与数量结论）。
    fn session_body(start: &AiStart, views: &[AiStart], with_plan: bool) -> Value {
        let primary = &views[0];
        let models: Vec<Value> = views
            .iter()
            .map(|view| {
                let mut item = json!({
                    "task": view.task,
                    "engine": view.engine,
                    "labels": if view.labels.is_empty() {
                        Value::Null
                    } else {
                        json!(view.labels)
                    },
                    "conf": view.conf,
                    "checkType": view.check_type,
                    "expectCount": view.expect_count,
                    "notifyWhenCountOk": view.notify_when_count_ok,
                    "actionIndex": view.action_index,
                });
                // 每个模型自己的识别相机（右前 / 右后各看各的）：板端按它过滤，
                // `models[*].cams` 缺省（空）时仍跑窗口级 `cams`（老行为）。
                if !view.cams.is_empty() {
                    item["cams"] = json!(view.cams);
                }
                // 云端模型名（每个动作可不同；空 = 板端默认 DASHSCOPE_MODEL）
                if let Some(model) = &view.cloud_model {
                    item["model"] = json!(model);
                }
                // 自定义标签说明（云端 / 混合引擎写进提示词当判定依据）
                if !view.label_notes.is_empty() {
                    item["labelNotes"] = json!(view.label_notes);
                }
                // 航段窗口：每个动作自己的近距方位 / 采集间隔 / 目标占比过滤（同段两个
                // 模型可以各配各的；板端 `_plan_set` 按模型取，缺了才用窗口级那份）。
                if start.scope == AiScope::Leg {
                    item["legBoxRatioEnabled"] = json!(view.leg_box_ratio_enabled);
                    item["legMinBoxRatio"] = json!(view.leg_min_box_ratio);
                    item["legMaxBoxRatio"] = json!(view.leg_max_box_ratio);
                    item["legNearZone"] = json!(view.leg_near_zone);
                    item["legNearFraction"] = json!(view.leg_near_fraction);
                    item["legAlertInterval"] = json!(view.leg_alert_interval_secs);
                }
                item
            })
            .collect();
        let mut body = json!({
            "task": primary.task,
            // 推理引擎：默认 local（不写也可以，显式带上便于板端 / 日志核对）
            "engine": primary.engine,
            "labels": if primary.labels.is_empty() {
                Value::Null
            } else {
                json!(primary.labels)
            },
            "conf": primary.conf,
            "fps": start.fps,
            "models": models,
            // 窗口挂在哪：板端只在航段窗口启用「所选方位 1/3 近距 + 采集间隔」证据策略
            "scope": start.scope.as_str(),
            "legBoxRatioEnabled": start.leg_box_ratio_enabled,
            "legMinBoxRatio": start.leg_min_box_ratio,
            "legMaxBoxRatio": start.leg_max_box_ratio,
            "legNearZone": start.leg_near_zone,
            "legNearFraction": start.leg_near_fraction,
            "legAlertInterval": start.leg_alert_interval_secs,
        });
        if let Some(model) = &primary.cloud_model {
            // 顶层模型名（老 / 单模型回退用；多模型真正生效的是 models[*].model）
            body["model"] = json!(model);
        }
        if !primary.label_notes.is_empty() {
            // 顶层标签说明（老 / 单模型回退用；多模型真正生效的是 models[*].labelNotes）
            body["labelNotes"] = json!(primary.label_notes);
        }
        if with_plan {
            body["plan_id"] = json!(start.plan_id);
            body["point_index"] = json!(start.point_index);
            body["check_type"] = json!(primary.check_type);
            body["expect_count"] = json!(primary.expect_count);
            // 中台参数配置里的板端媒体目录 / 固定帧数（缺省由板端 config.py 兜底）
            body["media_dir"] = json!(start.media_dir);
            body["save_frames"] = json!(start.media_frames);
            // 航点自动采集总开关（中台 `media_capture_enabled`，默认关；
            // 老平台没下发时不传，板端按老行为——即「开」）
            body["capture_enabled"] = json!(start.media_capture);
        }
        // 平台配了相机才覆盖（`ai_start.cams`，老平台只有 `cam` 单路），否则两边都不传 `cams`
        if !start.cams.is_empty() {
            body["cams"] = json!(start.cams);
        }
        body
    }

    /// 多模型收尾：停识别（一次）→ 每个模型补证据 / 补检出 → 一次 `ai_end` → 释放槽位。
    ///
    /// 返回 `true` = 这个窗口到最后还是「当前窗口」（没被新窗口顶替），调用方据此决定
    /// 要不要接着推进同一航点的下一个动作（老平台）。
    #[allow(clippy::too_many_arguments)]
    async fn close_session(
        &self,
        out_tx: &mpsc::Sender<WsMessage>,
        start: &AiStart,
        views: &[AiStart],
        outcomes: Vec<ModelOutcome>,
        reason: &str,
        expired: bool,
        since: SystemTime,
    ) -> bool {
        let replaced = {
            let guard = self.window.lock().await;
            guard
                .as_ref()
                .map(|window| window.id != start.window_id)
                .unwrap_or(false)
        };
        // 停识别 / 摘计划只做一次（板端是**一个会话**跑全部模型）
        self.stop_detection(start, replaced).await;
        // 每个模型各自补：挂起的检出、卡片已发但图晚到的类别
        let mut total = 0usize;
        let mut cloud_failed = false;
        for (view, hits, leftover) in outcomes {
            total += hits;
            cloud_failed |= leftover.cloud_failed;
            let count_reported = leftover.count_reported;
            self.flush_leftover(out_tx, &view, leftover, since).await;
            // 数量结论（含 `evidence_video` 路径）只在板端 `_plan_flush` 落盘：停识别 /
            // 换计划之后 SSE 往往已经断开，这里按 job 结果补发（与证据图扫盘同一思路）。
            self.flush_count_result(out_tx, &view, since, count_reported, replaced)
                .await;
        }
        info!(
            "航点 AI 识别结束：{} {} {} 个模型 {}，上报 {total} 类目标",
            start.scope.label(),
            start.point_index,
            views.len(),
            reason
        );
        self.send_ai_end(
            out_tx,
            start,
            reason,
            total,
            expired,
            cloud_failed,
            views.len(),
        )
        .await;
        // 槽位清理只认「还是自己 / 已经空了」。`stop_detection` 可能在板端
        // `/api/detect/stop` 上等 2~3s，这期间下一个节点的新窗口可能已经登记 ——
        // 无条件写 `None` 会把新窗口的槽位抹掉，随后它的 `post_detect` 误判
        // 「已被顶替」跳过「已在运行」自愈（2026-12-22 `TK-1222-43`）。
        {
            let mut guard = self.window.lock().await;
            if guard
                .as_ref()
                .is_none_or(|window| window.id == start.window_id)
            {
                *guard = None;
            }
        }
        self.release_evidence(start).await;
        !replaced
    }

    /// 读 SSE，把超过阈值的类别按「本窗口首次出现」上报。
    ///
    /// 返回（上报类别数, 是否被提前打断, 收尾要补的活）。
    ///
    /// `leftover` 交给 [`Self::finish`] 停掉板端后再补：板端 flush 计划时才把采样中的
    /// 命中落盘，那时才拿得到图——挂起的补上卡片，已经发过卡片的单独补一张图（`ai_evidence`）。
    pub(crate) async fn consume(
        &self,
        out_tx: &mpsc::Sender<WsMessage>,
        start: &AiStart,
        cancel: &Arc<Notify>,
        cancelled: &Arc<AtomicBool>,
        since: SystemTime,
    ) -> (usize, bool, Leftover) {
        let response = self
            .stream
            .get(format!("{}/api/events", self.agent))
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .send()
            .await;
        let mut response = match response {
            Ok(response) if response.status().is_success() => response,
            Ok(response) => {
                warn!("航点 AI 识别：Agent 拒绝事件流 HTTP {}", response.status());
                return (0, false, Leftover::default());
            }
            Err(error) => {
                warn!("航点 AI 识别：连不上 Agent 事件流: {error}");
                return (0, false, Leftover::default());
            }
        };

        let notified = cancel.notified();
        tokio::pin!(notified);
        let deadline = Instant::now() + Duration::from_secs(start.secs.max(1));
        let mut buffer = String::new();
        // 航点窗口沿用「整窗同类别只报一次」；航段窗口按画面下方 1/3 近距 + 采集间隔
        let mut tracker = HitTracker::new(start);
        let mut hits = 0usize;
        // 数量核对告警每个窗口只上报一条（板端 `plan_hit` 也只发一次，双保险）
        let alerted = AtomicBool::new(false);
        // 等着带上证据图的检出（带是哪一路相机拍的），见 [`EVIDENCE_PENDING_WAIT`] 的注释
        let mut pending: Vec<Detected> = Vec::new();
        // 本窗口已拿到的命中帧（板端路径, base64）：同一窗口后来再命中别的类别直接复用
        let mut evidence: Option<(String, String)> = None;
        // 整帧图上画着哪几类（`plan_hit.counts`）：`None` = 不知道（老板端没这个字段）。
        // 只有图上真有它的类别才能拿整帧图当证据，见 [`evidence_for_label`]。
        let mut frame_labels: Option<HashSet<String>> = None;
        // 按类别存的命中帧（`evidence_by_label`）：不同类别各用自己的图。
        // 整帧图只有一张，图上往往只有其中一类的框（见 [`event_label_paths`]）。
        let mut label_evidence: HashMap<String, (String, String)> = HashMap::new();
        // 挂起检出的兜底上报时刻：一直等不到证据图也要把告警发出去
        let mut pending_deadline: Option<Instant> = None;
        // 卡片已经发出去、但没带上图的类别（板端到窗口收尾才落盘）：收尾按类别补图
        let mut missing: Vec<String> = Vec::new();
        // 本窗口已经随告警发过的证据图路径（航段同类再次告警不能复用旧图）
        let mut used_paths: HashSet<String> = HashSet::new();
        // 本窗口已经上报过的云端调用错误（同一错误只报一次，避免每帧刷任务事件流）
        let mut reported_errors: HashSet<String> = HashSet::new();

        let stopped_early = loop {
            // 停窗信号（多模型时 `notify_one` 只唤醒一个消费者，见 `Window::cancelled`）
            if cancelled.load(Ordering::Acquire) {
                break true;
            }
            let flush_at = pending_deadline.unwrap_or(deadline);
            tokio::select! {
                _ = &mut notified => break true,
                _ = tokio::time::sleep_until(deadline) => break false,
                // 兜底：板端迟迟不给证据图（老板端 / 画框失败）就先发卡片保告警
                _ = tokio::time::sleep_until(flush_at) => {
                    if pending.is_empty() {
                        // `flush_at` 就是窗口到期时刻，与上面那个分支同义
                        break false;
                    }
                    debug!(
                        "航点 AI 识别：{}s 内没等到证据图，先上报 {} 类检出",
                        EVIDENCE_PENDING_WAIT.as_secs(),
                        pending.len()
                    );
                    if let Some(found) = self.window_evidence(start, since, 1).await {
                        evidence = Some(found);
                    }
                    for detected in std::mem::take(&mut pending) {
                        // 这一类自己那张图优先；没有就不拿别人的画面顶替。
                        // 旧路径已经发过（航段同类再次告警）时先重扫磁盘，板端新图可能
                        // 就在盘上、只是这一帧的 `evidence_by_label` 还是上一张。
                        self.refresh_stale_label_evidence(
                            start,
                            &detected.label,
                            since,
                            &mut label_evidence,
                            &used_paths,
                        )
                        .await;
                        let found = evidence_for_label(
                            &detected.label,
                            &label_evidence,
                            evidence.as_ref(),
                            &frame_labels,
                        );
                        let found = take_fresh_evidence(&detected.label, found, &mut used_paths);
                        if found.is_none() {
                            missing.push(detected.label.clone());
                        }
                        send_detect(out_tx, start, &detected, found).await;
                    }
                    pending_deadline = None;
                }
                chunk = response.chunk() => {
                    match chunk {
                        Ok(Some(bytes)) => {
                            buffer.push_str(&String::from_utf8_lossy(&bytes));
                            if buffer.len() > SSE_BUF_LIMIT {
                                warn!("航点 AI 识别：SSE 缓冲超过上限，丢弃重来");
                                buffer.clear();
                                continue;
                            }
                            for payload in take_sse_events(&mut buffer) {
                                let Ok(event) = serde_json::from_str::<Value>(&payload) else {
                                    continue;
                                };
                                // 多模型同时识别时，板端每条 `detect` / `plan_hit` 都带 `task`；
                                // 这个窗口的每个模型各读一条流，只看自己那个模型的事件。
                                // 老板端不带 `task`（只有单模型），原样放行。
                                let event_task = event
                                    .get("task")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default();
                                if !event_task.is_empty() && event_task != start.task {
                                    continue;
                                }
                                // 云端模型调用失败（额度 / key / 网络 / 超时）：板端把原因放在
                                // `detect.cloud_error` 里，这里转成 `ai_error` 报给平台写任务事件流。
                                // 同一窗口里同一模型同一错误只报一次（云端下一帧还会复现）。
                                if let Some(error) = event
                                    .get("cloud_error")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|text| !text.is_empty())
                                {
                                    let engine = event
                                        .get("engine")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|text| !text.is_empty())
                                        .unwrap_or(start.engine.as_str())
                                        .to_string();
                                    let model = event
                                        .get("cloud_model")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|text| !text.is_empty())
                                        .map(str::to_string)
                                        .or_else(|| start.cloud_model.clone());
                                    let error = error.to_string();
                                    let key = format!(
                                        "{engine}|{}|{error}",
                                        model.as_deref().unwrap_or("")
                                    );
                                    if reported_errors.insert(key) {
                                        warn!(
                                            "航点 AI 识别：云端模型调用失败（{}）: {error}",
                                            model.as_deref().unwrap_or("板端默认模型")
                                        );
                                        let cam = event
                                            .get("cam")
                                            .and_then(Value::as_str)
                                            .unwrap_or_default();
                                        let cam_title = event
                                            .get("cam_title")
                                            .and_then(Value::as_str)
                                            .unwrap_or_default();
                                        send_ai_error(
                                            out_tx,
                                            start,
                                            &engine,
                                            model.as_deref(),
                                            &error,
                                            cam,
                                            cam_title,
                                        )
                                        .await;
                                    }
                                }
                                // 板端已判定数量结论（不一致 → ai_alert / 一致 → ai_count，
                                // 都带证据图；带框标记视频另行轮询补报 `ai_video`）：
                                report_count_event(
                                    out_tx,
                                    start,
                                    &event,
                                    &alerted,
                                    self.platform.clone(),
                                )
                                .await;
                                // 板端 `plan_hit` 里的证据图路径能反推出存证根目录：记下来，
                                // 下一轮（甚至本轮后续航点）扫目录时就不用猜 `detect_jobs` 在哪
                                if let Some(root) = jobs_root_from_evidence(&event) {
                                    self.learn_jobs_root(root).await;
                                }
                                // 板端按类别落的那份命中帧（车 / 垃圾桶各一张）：先学下来，
                                // 这一类的检出（含已挂起的）都用它自己的图。
                                // 每帧 `detect` 事件也可能带（航段窗口里第二类命中是在窗口
                                // 中间才落盘的），别只看 `plan_hit`。
                                // 路径没变就不读盘（这个字段每帧 `detect` 都带，≈3 帧/秒）。
                                let mut fresh: Vec<String> = Vec::new();
                                for (label, path) in event_label_paths(&event) {
                                    // 多模型时板端的键是 `<模型>|<类别>`（同名类别要分开）；
                                    // 这个窗口的每一条流只属于一个模型，剥掉前缀就是裸类别
                                    let label = label_for_this_model(&start.task, &label);
                                    // 路径变了也算「新图」：航段窗口后面走近再写一张时，
                                    // 挂起的告警要立刻拿到新图，不能一直用第一张。
                                    if label_evidence
                                        .get(&label)
                                        .is_some_and(|(known, _)| known == &path)
                                    {
                                        continue;
                                    }
                                    let Some(image) = evidence_image_from_path(&path).await else {
                                        continue;
                                    };
                                    label_evidence.insert(label.clone(), (path, image));
                                    fresh.push(label);
                                }
                                // 卡片已经发出去、当时没图（8s 兜底发的那条）：图一到就
                                // **当场**补一条 `ai_evidence`，别等窗口收尾——航段窗口能开
                                // 几十分钟，等到收尾群里就是「信息…（很久）…图片」。
                                for label in &fresh {
                                    if !missing.iter().any(|queued| queued == label) {
                                        continue;
                                    }
                                    if let Some(found) = take_fresh_evidence(
                                        label,
                                        label_evidence.get(label),
                                        &mut used_paths,
                                    ) {
                                        let (path, image) = found;
                                        debug!(
                                            "航点 AI 识别：卡片已发、{label} 的图到了，单独补一张证据图（{path}）"
                                        );
                                        send_evidence(out_tx, start, Some(label), path, image).await;
                                    }
                                    missing.retain(|queued| queued.as_str() != label.as_str());
                                }
                                if !fresh.is_empty() {
                                    // 挂起的检出等到自己那张图了：立刻补发（不用等到 8s 兜底）
                                    let ready: Vec<usize> = pending
                                        .iter()
                                        .enumerate()
                                        .filter(|(_, detected)| {
                                            label_evidence.contains_key(&detected.label)
                                        })
                                        .map(|(index, _)| index)
                                        .collect();
                                    for index in ready.into_iter().rev() {
                                        let detected = pending.remove(index);
                                        let found = take_fresh_evidence(
                                            &detected.label,
                                            label_evidence.get(&detected.label),
                                            &mut used_paths,
                                        );
                                        send_detect(out_tx, start, &detected, found).await;
                                    }
                                    if pending.is_empty() {
                                        // `flush_at` 取的就是它：留着会让循环以为已经到期
                                        pending_deadline = None;
                                    }
                                }
                                // 板端 `plan_hit` 才是「命中帧已画框落盘」的信号（检出那一刻
                                // 还在采样）：拿它把挂起的检出补上图再上报。路径优先用事件里
                                // 的 `evidence`，读不到（bind-mount / 换了盘符）就退回扫存证目录。
                                if event.get("type").and_then(Value::as_str) == Some("plan_hit") {
                                    // 整帧图上画着哪几类（`best_counts`）：只有它们能拿它当证据
                                    if let Some(counts) =
                                        event.get("counts").and_then(Value::as_object)
                                    {
                                        frame_labels = Some(counts.keys().cloned().collect());
                                    }
                                }
                                if event.get("type").and_then(Value::as_str) == Some("plan_hit")
                                    && !pending.is_empty()
                                {
                                    evidence = match plan_hit_evidence(&event).await {
                                        Some(found) => Some(found),
                                        None => self.window_evidence(start, since, 4).await,
                                    };
                                    if evidence.is_none()
                                        && pending.iter().all(|detected| {
                                            !label_evidence.contains_key(&detected.label)
                                        })
                                    {
                                        debug!(
                                            "航点 AI 识别：plan_hit 没有可读的证据图，{} 类检出只发卡片",
                                            pending.len()
                                        );
                                    }
                                    for detected in std::mem::take(&mut pending) {
                                        // 每类用自己的图；没有自己的图就不拿别人的画面顶替
                                        self.refresh_stale_label_evidence(
                                            start,
                                            &detected.label,
                                            since,
                                            &mut label_evidence,
                                            &used_paths,
                                        )
                                        .await;
                                        let found = evidence_for_label(
                                            &detected.label,
                                            &label_evidence,
                                            evidence.as_ref(),
                                            &frame_labels,
                                        );
                                        let found = take_fresh_evidence(&detected.label, found, &mut used_paths);
                                        if found.is_none() {
                                            missing.push(detected.label.clone());
                                        }
                                        send_detect(out_tx, start, &detected, found).await;
                                    }
                                    pending_deadline = None;
                                }
                                for detected in tracker.take(&event, start.conf) {
                                    hits += 1;
                                    debug!(
                                        "航点 AI 识别：检出 {}（{:.2}，相机 {}）",
                                        detected.label,
                                        detected.conf,
                                        detected.cam_label()
                                    );
                                    // 证据图这时通常还没落盘（见 [`EVIDENCE_PENDING_WAIT`]）。
                                    // 先探一次盘（`plan_hit` 后来的那些命中，图已经在盘上），
                                    // 探不到就先挂起等 `plan_hit`——群里那条卡片晚几秒，
                                    // 但后面跟得上证据图。这一类已经拿到自己的图就不用再探。
                                    if evidence.is_none()
                                        && !label_evidence.contains_key(&detected.label)
                                    {
                                        evidence = self.window_evidence(start, since, 1).await;
                                    }
                                    // 旧路径本窗口已经发过：板端航段同类再次命中时会落一张新图，
                                    // 而这一帧事件里的 `evidence_by_label` 还是上一张（先发事件后写盘）。
                                    // 盘上已有新图就先换掉，别把这次告警一直挂到 8s 兜底 / 收尾。
                                    let stale = evidence_for_label(
                                        &detected.label,
                                        &label_evidence,
                                        evidence.as_ref(),
                                        &frame_labels,
                                    )
                                    .is_some_and(|(path, _)| {
                                        evidence_used(&detected.label, path, &used_paths)
                                    });
                                    if stale {
                                        self.refresh_stale_label_evidence(
                                            start,
                                            &detected.label,
                                            since,
                                            &mut label_evidence,
                                            &used_paths,
                                        )
                                        .await;
                                    }
                                    let found = evidence_for_label(
                                        &detected.label,
                                        &label_evidence,
                                        evidence.as_ref(),
                                        &frame_labels,
                                    );
                                    let found = take_fresh_evidence(&detected.label, found, &mut used_paths);
                                    if let Some(found) = found {
                                        send_detect(out_tx, start, &detected, Some(found)).await;
                                        continue;
                                    }
                                    pending.push(detected);
                                    pending_deadline.get_or_insert_with(|| {
                                        Instant::now() + EVIDENCE_PENDING_WAIT
                                    });
                                }
                            }
                        }
                        Ok(None) => break false,
                        Err(error) => {
                            warn!("航点 AI 识别：事件流中断: {error}");
                            break false;
                        }
                    }
                }
            }
        };
        (
            hits,
            stopped_early,
            Leftover {
                pending,
                missing,
                label_evidence,
                frame_labels,
                used_paths,
                cloud_failed: !reported_errors.is_empty(),
                count_reported: alerted.load(Ordering::Relaxed),
            },
        )
    }

    /// 收尾：按需停 Agent →（补发挂起的检出 / 补一张证据图）→ 上报 `ai_end` → 释放窗口槽位。
    ///
    /// 返回 `true` = 这个窗口到最后还是「当前窗口」（没被新窗口顶替）。调用方据此决定
    /// 要不要接着开同一个航点上的下一个 AI 动作（见 [`AiPatrol::advance`]）。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn finish(
        &self,
        out_tx: &mpsc::Sender<WsMessage>,
        start: &AiStart,
        reason: &str,
        hits: usize,
        expired: bool,
        leftover: Leftover,
        since: SystemTime,
    ) -> bool {
        // 与平台侧 `replaced_by_other` 同一语义：窗口已被**新窗口**顶替时不停 Agent
        // （新窗口可能继承着操作员手动开的识别）；被 stop()/任务终态摘掉时窗口为空，
        // 这时 `replaced = false`，必须把 Agent 停掉，否则 NPU 一直占着。
        let replaced = {
            let guard = self.window.lock().await;
            guard
                .as_ref()
                .map(|window| window.id != start.window_id)
                .unwrap_or(false)
        };
        let cloud_failed = leftover.cloud_failed;
        // 先停识别再补图：停识别会让板端 `_plan_flush` 把采样中的命中画框存证，
        // 停之前扫是白扫（那时图根本还没写）。
        self.stop_detection(start, replaced).await;
        self.flush_leftover(out_tx, start, leftover, since).await;
        info!(
            "航点 AI 识别结束：{} {} 场景={} {reason}，上报 {hits} 类目标",
            start.scope.label(),
            start.point_index,
            start.task
        );
        self.send_ai_end(out_tx, start, reason, hits, expired, cloud_failed, 1)
            .await;
        // 同 `close_session`：收尾期间可能已有新窗口登记，只清「还是自己 / 已经空了」的槽位。
        {
            let mut guard = self.window.lock().await;
            if guard
                .as_ref()
                .is_none_or(|window| window.id == start.window_id)
            {
                *guard = None;
            }
        }
        self.release_evidence(start).await;
        !replaced
    }

    /// 停板端识别 / 摘计划（一次会话只做一次；多模型时也只做一次）。
    ///
    /// - 操作员本来开着识别（`was_running`）：**不**停，只摘计划（否则之后画面再命中
    ///   会继续写这个航点的存证目录、并可能重复上报数量告警）；
    /// - 被新窗口顶替：不停（新窗口已经接管）；
    /// - 之外一律 `/api/detect/stop`（NPU 不能一直占着）。
    pub(crate) async fn stop_detection(&self, start: &AiStart, replaced: bool) {
        if start.was_running {
            info!("航点 AI 识别窗口结束（保留操作员已开启的识别）");
            if !replaced
                && let Err(error) = self.post_json("/api/detect/plan/clear", &json!({})).await
            {
                debug!("航点 AI 识别：清除板端计划失败（不影响后续巡检）: {error}");
            }
            return;
        }
        if !replaced && let Err(error) = self.post_json("/api/detect/stop", &json!({})).await {
            warn!("航点 AI 识别：停识别失败: {error}");
        }
    }

    /// 窗口收口后补取板端落盘的数量结论（`plan_hit` / `plan_miss`）。
    ///
    /// 航段数量核对**不早结算**：`plan_hit` 要等窗口收口 `_plan_flush`（停识别 / 换计划）
    /// 才发；设备客户端这时已经退出 SSE 读取循环，停识别触发的 `plan_hit` 永远收不到
    /// （航段 / 航点窗口都一样）。结果同时写在 `detect_jobs/<plan>/pt<n>/result.json`
    /// （多模型 `result.<模型>.json`），这里按 `plan_id + point_index + task + mtime`
    /// 找到本窗口那份，补发数量告警 / 一致回执 + 证据图 + 标记视频（`ai_video`）。
    ///
    /// 失败安全：Agent 不支持 / 读不到 / 格式不对一律静默返回，不影响收尾与巡检。
    async fn flush_count_result(
        &self,
        out_tx: &mpsc::Sender<WsMessage>,
        start: &AiStart,
        since: SystemTime,
        already_reported: bool,
        replaced: bool,
    ) {
        if already_reported
            || start.check_type != "count"
            || start.plan_id.trim().is_empty()
            || start.point_index < 0
        {
            return;
        }
        let since_secs = since
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        // 被新窗口顶替时旧窗口没有停识别：板端 `_plan_flush` 要等新窗口 `config`
        // （航点先等本体停稳 ~3s）或 preheat 的 stop 兜底才会跑，所以多等一会儿。
        let (attempts, delay_ms) = if replaced {
            (24u32, 300u64)
        } else {
            (3u32, 200u64)
        };
        for attempt in 0..attempts {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }
            let Ok(jobs) = self.fetch_json("/api/detect/jobs").await else {
                return;
            };
            let Some(items) = jobs.get("jobs").and_then(Value::as_array) else {
                continue;
            };
            let plan = start.plan_id.trim();
            let task = start.task.trim();
            let picked = items
                .iter()
                .filter(|job| {
                    let kind = job.get("type").and_then(Value::as_str).unwrap_or_default();
                    if kind != "plan_hit" && kind != "plan_miss" {
                        return false;
                    }
                    if job.get("plan_id").and_then(Value::as_str).map(str::trim) != Some(plan) {
                        return false;
                    }
                    if job.get("point_index").and_then(Value::as_i64) != Some(start.point_index) {
                        return false;
                    }
                    if job.get("task").and_then(Value::as_str).map(str::trim) != Some(task) {
                        return false;
                    }
                    job.get("_mtime")
                        .and_then(Value::as_f64)
                        .is_some_and(|mtime| mtime + 1.0 >= since_secs)
                })
                .max_by(|a, b| {
                    let am = a.get("_mtime").and_then(Value::as_f64).unwrap_or(0.0);
                    let bm = b.get("_mtime").and_then(Value::as_f64).unwrap_or(0.0);
                    am.total_cmp(&bm)
                });
            let Some(job) = picked else {
                continue;
            };
            let mut event = job.clone();
            if event.get("type").and_then(Value::as_str) == Some("plan_miss") {
                // `count_alert` 只认 `plan_hit`（`plan_miss` 是同一份「0 ≠ N」结论）
                event["type"] = json!("plan_hit");
            }
            let reported = AtomicBool::new(false);
            report_count_event(out_tx, start, &event, &reported, self.platform.clone()).await;
            if !reported.load(Ordering::Relaxed) {
                // 云端失败 / 没勾「一致也通知」等：结论不该上报，视频也不单独冒出来
                return;
            }
            let file = job
                .get("_file")
                .and_then(|v| v.as_str())
                .unwrap_or("result.json");
            debug!(
                "航点 AI 识别：从板端结果补取数量结论（{} {} {}，plan={}，file={}）",
                start.scope.label(),
                start.point_index,
                start.task,
                plan,
                file
            );
            return;
        }
    }

    /// 补发这个模型收尾要补的活：挂起的检出（带它自己那张图）+ 卡片已发但图晚到的类别。
    async fn flush_leftover(
        &self,
        out_tx: &mpsc::Sender<WsMessage>,
        start: &AiStart,
        leftover: Leftover,
        since: SystemTime,
    ) {
        if leftover.pending.is_empty() && leftover.missing.is_empty() {
            return;
        }
        let evidence = self.window_evidence(start, since, 4).await;
        let Leftover {
            pending,
            missing,
            mut label_evidence,
            frame_labels,
            mut used_paths,
            ..
        } = leftover;
        // 已经发过卡片的（`missing`）由后面按类别单独补图，所以这里补发的卡片
        // 就不再带整帧图了——否则同一窗口会在群里冒出两张一样的命中帧。
        let attach = if missing.is_empty() {
            evidence.as_ref()
        } else {
            None
        };
        // 板端到收尾才落盘时 `plan_hit` 已经赶不上读事件流了：按类别各扫一张
        // （`pt<n>/labels/<类别>_<时间戳>.jpg`），别让两条告警共用整帧那张图。
        for label in pending
            .iter()
            .map(|detected| &detected.label)
            .chain(missing.iter())
        {
            // 缺图就扫；旧路径已经发过也要重扫（航段同类再次告警会写新图），
            // 只在「已经有图且还没发过」时才跳过。
            self.refresh_label_evidence(start, label, since, &mut label_evidence, &used_paths)
                .await;
        }
        for detected in pending {
            // 每类用自己的图（扫到 / 事件里给过）；拿不准图上有没有它就只发卡片
            let found = evidence_for_label(&detected.label, &label_evidence, attach, &frame_labels);
            let found = take_fresh_evidence(&detected.label, found, &mut used_paths);
            if found.is_none() {
                debug!(
                    "航点 AI 识别：窗口收尾时 {} 还没有自己的证据图，只发卡片",
                    detected.label
                );
            }
            send_detect(out_tx, start, &detected, found).await;
        }
        for label in missing {
            let found =
                evidence_for_label(&label, &label_evidence, evidence.as_ref(), &frame_labels);
            match take_fresh_evidence(&label, found, &mut used_paths) {
                Some((path, image)) => {
                    debug!(
                        "航点 AI 识别：卡片已发、{label} 的图才落盘，单独补一张证据图（{path}）"
                    );
                    send_evidence(out_tx, start, Some(&label), path, image).await;
                }
                None => {
                    debug!("航点 AI 识别：窗口收尾时仍没有 {label} 的证据图，不再补图")
                }
            }
        }
    }

    /// 上报 `ai_end`（一个窗口一条；`hits` 是全部模型加起来的上报类别数）。
    ///
    /// `models_ran` = 这个窗口**实际跑了几个模型**（并行 / 切片跑完全部 = 全部数量；
    /// 老板端在航段上只跑第 1 个 = 1）。平台据此逐个动作结算，**没跑的动作不能**
    /// 被结算成「未检出 / 数量不一致」。
    #[allow(clippy::too_many_arguments)]
    async fn send_ai_end(
        &self,
        out_tx: &mpsc::Sender<WsMessage>,
        start: &AiStart,
        reason: &str,
        hits: usize,
        expired: bool,
        cloud_failed: bool,
        models_ran: usize,
    ) {
        send(
            out_tx,
            "ai_end",
            json!({
                "windowId": start.window_id,
                "task": start.task,
                "taskCode": start.task_code,
                "reason": reason,
                "hits": hits,
                // 窗口是否正常到期：数量任务未命中时服务端据此判「数量不一致」
                "expired": expired,
                // 本窗口有云端模型调用失败：服务端不得把「云端全失败」当成 0≠N
                "cloudError": cloud_failed,
                // 这个窗口实际跑了几个模型（平台据此逐个动作结算）
                "models": models_ran.max(1),
            }),
        )
        .await;
    }

    /// 平台已经把这些航点的证据图推进群了：窗口收尾（含停识别后的补图扫描）之后
    /// 才真删板端存证。还属于「当前活动窗口」的条目留着，不能提前删。
    async fn release_evidence(&self, start: &AiStart) {
        let _ = start;
        let active = self
            .window
            .lock()
            .await
            .as_ref()
            .map(|window| (window.plan_id.clone(), window.point_index));
        self.release_pending_evidence(active).await;
    }

    /// 把 `pending_cleanup` 里「不属于当前活动窗口」的存证目录真删掉。
    async fn release_pending_evidence(&self, active: Option<(String, i64)>) {
        let (ready, keep): (Vec<CleanupTarget>, Vec<CleanupTarget>) = {
            let mut pending = self.pending_cleanup.lock().await;
            std::mem::take(&mut *pending)
                .into_iter()
                .partition(|item| active.as_ref() != Some(item))
        };
        if !keep.is_empty() {
            *self.pending_cleanup.lock().await = keep;
        }
        for (plan_id, point_index) in ready {
            self.remove_point_dir(&plan_id, point_index, "窗口收尾")
                .await;
        }
    }

    /// 本轮窗口的一张命中帧：（板端路径, base64）。
    ///
    /// 这是「拿不到 `plan_hit` 的 path 时」的退路：扫板端存证目录
    /// `<存证根>/<计划 id>/pt<航点下标>/`，取「窗口开始之后写下的」最新一张。
    /// `attempts` 是重试次数（每次间隔 300ms）：窗口收尾时给几次就够，兜底上报可以只给 1。
    /// 失败一律 `None`：**不带图不能影响告警**。
    pub(crate) async fn window_evidence(
        &self,
        start: &AiStart,
        since: SystemTime,
        attempts: usize,
    ) -> Option<(String, String)> {
        let plan = start.plan_id.trim();
        if plan.is_empty() || attempts == 0 {
            return None;
        }
        for attempt in 0..attempts {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            let root = self.jobs_root().await?;
            let dir = Path::new(&root)
                .join(plan)
                .join(format!("pt{}", start.point_index));
            let prefix = whole_frame_prefix(start);
            let Some(path) = newest_evidence_file(&dir, since, prefix.as_deref()).await else {
                continue;
            };
            if let Some(image) = evidence_image_from_path(&path).await {
                return Some((path, image));
            }
        }
        None
    }
}

/// 数量结论上报：`plan_hit`（或收尾从 `result.json` 补回来的同一份结论）→
/// `ai_alert`（不一致）/ `ai_count`（一致且动作勾了「一致也通知」）+ 证据图；
/// 板端带框标记视频（mp4）晚几秒才渲染完，单独轮询读出补报 `ai_video`。
async fn report_count_event(
    out_tx: &mpsc::Sender<WsMessage>,
    start: &AiStart,
    event: &Value,
    alerted: &AtomicBool,
    platform: Option<Arc<Config>>,
) {
    // 板端已判定「数量与检查目标数量不一致」：转发成 ai_alert
    if let Some(mut alert) = count_alert(event, start)
        && !alerted.swap(true, Ordering::Relaxed)
    {
        let expect = alert
            .get("expectCount")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let found = alert
            .get("foundCount")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        // 证据图只存在于板端磁盘，平台拿不到（Agent 没有取文件接口），
        // 只有本客户端能读。企业微信图片消息要的是字节不是路径，
        // 所以读出来随告警一起上报，由平台校验后发 msgtype=image。
        if let Some(image) = evidence_image_base64(&alert).await {
            alert["evidenceImage"] = json!(image);
        }
        warn!("航点 AI 识别：数量核对不一致（检查 {expect} / 检出 {found}），上报告警");
        send(out_tx, "ai_alert", alert).await;
        spawn_ai_video_report(out_tx, event, start, "alert", platform.clone());
    }
    // 板端已判定「数量与检查目标数量一致」：动作勾了
    // `notifyWhenCountOk` 时转发成 `ai_count`。平台只发一条
    // 企业微信回执，**不落告警、不建工单**（正常结论不该派单），
    // 所以不能走 `ai_alert` 那条路。
    if let Some(mut counted) = count_matched(event, start)
        && !alerted.swap(true, Ordering::Relaxed)
    {
        let expect = counted
            .get("expectCount")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let found = counted
            .get("foundCount")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        // 证据图同告警：「一致」的回执带一张图才看得清是哪几个
        if let Some(image) = evidence_image_base64(&counted).await {
            counted["evidenceImage"] = json!(image);
        }
        info!("航点 AI 识别：数量核对一致（检查 {expect} / 检出 {found}），上报通知");
        send(out_tx, "ai_count", counted).await;
        // 数量一致的回执同样带带框标记视频（普通文件补发）
        spawn_ai_video_report(out_tx, event, start, "ok", platform.clone());
    }
}

/// 板端渲染好的带框标记视频（`evidence_video`）晚几秒到几十秒才出现：
/// - 有平台配置（现场客户端）：先报 `state=uploading` 让平台发一条「观看链接」
///   （页面里显示回传中/预计剩余，传完自动播放），再异步上传到平台任务录像
///   （`scope=ai_mark`）。长视频不再受企业微信 20MB 限制；
/// - 上传失败且 ≤20MB 时回退老通路发文件；测试 / 无平台配置也走老 base64 通路。
fn spawn_ai_video_report(
    out_tx: &mpsc::Sender<WsMessage>,
    event: &Value,
    start: &AiStart,
    kind: &'static str,
    platform: Option<Arc<Config>>,
) {
    let Some(path) = event
        .get("evidence_video")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(str::to_string)
    else {
        return;
    };
    let out = out_tx.clone();
    let video_start = start.clone();
    tokio::spawn(async move {
        let Some(size) = wait_video_file(&path, EVIDENCE_VIDEO_WAIT).await else {
            return;
        };
        if let Some(config) = platform {
            let duration = sidecar_duration(&path);
            let upload_id = format!(
                "ai-video-{}-{}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0),
                video_start.point_index.max(0),
                video_start.action_index.max(0)
            );
            send_ai_video_pending(&out, &video_start, kind, &path, &upload_id, size, duration)
                .await;
            match upload_ai_video(&config, &path, &video_start, &upload_id).await {
                Ok((recording_id, file_size)) => {
                    info!(
                        "航点 AI 识别：标记视频已异步回传平台任务录像（recordingId={recording_id}，{} 字节，{path}）",
                        file_size
                    );
                    send_ai_video_state(
                        &out,
                        &video_start,
                        kind,
                        "ready",
                        &path,
                        &upload_id,
                        Some(recording_id),
                    )
                    .await;
                    return;
                }
                Err(error) => {
                    warn!("航点 AI 识别：标记视频异步回传失败（{error}），尝试回退文件消息");
                    send_ai_video_state(
                        &out,
                        &video_start,
                        kind,
                        "failed",
                        &error,
                        &upload_id,
                        None,
                    )
                    .await;
                }
            }
        }
        if let Some(video) = evidence_video_base64(&path, Duration::from_millis(1)).await {
            send_ai_video(&out, &video_start, kind, &path, video).await;
        }
    });
}

/// 读边车里的 `durationSec`（没有就 0）。
fn sidecar_duration(path: &str) -> f64 {
    std::fs::read_to_string(format!("{path}.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.get("durationSec").and_then(Value::as_f64))
        .unwrap_or(0.0)
        .max(0.0)
}

/// 板端 `plan_hit` 事件 → `ai_alert` 载荷。
///
/// 只有 `countAlert` 为真时才转发（板端已经把「没配检查数量」的情况过滤掉了，
/// 这里再判一次，免得将来事件字段改动就把普通命中当成告警刷上去）。
pub(crate) fn count_alert(event: &Value, start: &AiStart) -> Option<Value> {
    if event.get("type").and_then(Value::as_str) != Some("plan_hit") {
        return None;
    }
    if event.get("count_alert").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    Some(json!({
        "windowId": start.window_id,
        "taskCode": start.task_code,
        "task": start.task,
        // 哪个动作的「数量不一致」（多模型同时识别时平台按它归位）
        "actionIndex": start.action_index,
        "planId": start.plan_id,
        "pointIndex": start.point_index,
        "expectCount": event
            .get("expect_count")
            .and_then(Value::as_i64)
            .or(start.expect_count),
        "foundCount": event.get("found_count").and_then(Value::as_i64).unwrap_or(0),
        // 数量结论用的是「命中帧最多的那一帧」，它来自哪一路（`plan_hit.found_cam`）
        "foundCam": event.get("found_cam").and_then(Value::as_str).unwrap_or_default(),
        "foundCamTitle": event.get("found_cam_title").and_then(Value::as_str).unwrap_or_default(),
        "evidence": event.get("evidence").and_then(Value::as_str).unwrap_or_default(),
        // 云端模型给的判断原因（一句话；平台写进告警正文）
        "reason": event.get("judge_reason").and_then(Value::as_str).unwrap_or_default(),
    }))
}

/// 板端 `plan_hit` 事件 → `ai_count` 载荷（数量**一致**）。
///
/// 只在「数量核对任务 + 动作勾了 `notifyWhenCountOk` + 板端 `count_ok=true`」时转发：
/// 一致是正常结论，默认不打扰群；不一致走 [`count_alert`] → `ai_alert`（会建单）。
/// 平台收到 `ai_count` 后**只推企业微信，不落告警、不建工单**。
pub(crate) fn count_matched(event: &Value, start: &AiStart) -> Option<Value> {
    if start.check_type != "count" || !start.notify_when_count_ok {
        return None;
    }
    if event.get("type").and_then(Value::as_str) != Some("plan_hit") {
        return None;
    }
    if event.get("count_ok").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let expect = event
        .get("expect_count")
        .and_then(Value::as_i64)
        .or(start.expect_count)?;
    let found = event.get("found_count").and_then(Value::as_i64)?;
    // 双保险：只有真的对上了才当「一致」报，别把不一致的通知成正常
    if found != expect {
        return None;
    }
    Some(json!({
        "windowId": start.window_id,
        "taskCode": start.task_code,
        "task": start.task,
        "actionIndex": start.action_index,
        "planId": start.plan_id,
        "pointIndex": start.point_index,
        "expectCount": expect,
        "foundCount": found,
        "foundCam": event.get("found_cam").and_then(Value::as_str).unwrap_or_default(),
        "foundCamTitle": event.get("found_cam_title").and_then(Value::as_str).unwrap_or_default(),
        "evidence": event.get("evidence").and_then(Value::as_str).unwrap_or_default(),
    }))
}

/* ------------------------------- 证据图 ------------------------------- */

/// `evidence_by_label` 里的键 → 本窗口的裸类别名。
///
/// 单模型时板端的键就是类别名；多模型时是 `<模型>|<类别>`（同名类别必须分开）。
/// 这个窗口的每条事件流只属于一个模型（`consume` 已按 `task` 过滤），所以前缀是
/// 自己的就剥掉；别人的（脏数据）原样留着——宁可查不到，也不拿别人的图顶上。
pub(crate) fn label_for_this_model(task: &str, key: &str) -> String {
    match key.split_once('|') {
        Some((prefix, rest)) if prefix == task => rest.to_string(),
        _ => key.to_string(),
    }
}

/// 某一类命中该用哪张证据图：优先它自己那张（`labels/<类别>_*.jpg`），退整帧图。
///
/// 整帧图**只给图上真有它的类别**：`plan_hit.counts` 记着那张图上画着哪几类（
/// `frame_labels`）。航段窗口能开几十分钟，第二类命中时板端那张整帧图还是**第一类**
/// 的（`_plan_write` 一个窗口只写一次），拿它顶替 → 群里两条告警内容不同、图一模一样
/// （2026-12-03 现场 AL-1715 / AL-1716，导航模式航段 1→2）。
///
/// `frame_labels` 是 `None`（老板端没有 `counts`）时退回老行为：整帧图谁都能用。
fn evidence_for_label<'a>(
    label: &str,
    label_evidence: &'a HashMap<String, (String, String)>,
    evidence: Option<&'a (String, String)>,
    frame_labels: &Option<HashSet<String>>,
) -> Option<&'a (String, String)> {
    if let Some(found) = label_evidence.get(label) {
        return Some(found);
    }
    let image = evidence?;
    if let Some(labels) = frame_labels
        && !labels.contains(label)
    {
        return None;
    }
    Some(image)
}
