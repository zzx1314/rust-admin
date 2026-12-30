use super::*;

fn route() -> Value {
    json!({
        "points": [
            {
                "name": "新航点 1",
                "dwell": 100,
                "actions": [{
                    "type": "AI 识别",
                    "scene": "firextinguisher",
                    "labels": ["extinguisher"],
                    "threshold": "置信度 ≥ 0.35",
                    "param": "灭火器 · 灭火器"
                }]
            },
            {"name": "新航点 2", "actions": [{"type": "可见光拍照", "param": "1080P"}]},
            {"name": "新航点 3", "dwell": 6, "actions": []}
        ]
    })
}

#[test]
fn ai_points_read_from_route_data() {
    let points = parse_ai_points(&route());
    assert_eq!(points.len(), 1);
    let point = &points[0];
    assert_eq!(point.index, 0);
    assert_eq!(point.name, "新航点 1");
    assert_eq!(point.dwell, 100);
    assert_eq!(point.scene.as_deref(), Some("firextinguisher"));
    assert_eq!(point.labels, vec!["extinguisher".to_string()]);
    assert_eq!(point.threshold, "置信度 ≥ 0.35");
    assert_eq!(point.hint, "灭火器 · 灭火器");
    assert_eq!(
        point.expect_count, None,
        "路线里没配就是 None（不核对数量）"
    );
    assert!(ai_point_at(&points, 1).is_none(), "拍照点不该触发识别");
    assert!(ai_point_at(&points, 0).is_some());
}

#[test]
fn expect_count_is_parsed_leniently_but_never_zero() {
    // 编辑器写数字，历史数据/手改可能是字符串
    assert_eq!(parse_expect_count(Some(&json!(3))), Some(3));
    assert_eq!(parse_expect_count(Some(&json!("4"))), Some(4));
    assert_eq!(parse_expect_count(Some(&json!(" 5 "))), Some(5));
    // 留空 / 0 / 负数 / 非法 = 不核对数量
    assert_eq!(parse_expect_count(None), None);
    assert_eq!(parse_expect_count(Some(&Value::Null)), None);
    assert_eq!(parse_expect_count(Some(&json!(0))), None);
    assert_eq!(parse_expect_count(Some(&json!(""))), None);
    assert_eq!(parse_expect_count(Some(&json!("abc"))), None);
    // 上限防止脏数据
    assert_eq!(parse_expect_count(Some(&json!(100000))), Some(999));

    let points = parse_ai_points(&json!({
        "points": [{"name": "P1", "actions": [{"type": "AI 识别", "expectCount": "2"}]}]
    }));
    assert_eq!(points[0].expect_count, Some(2));
}

#[test]
fn check_type_is_explicit_or_inferred_from_expect_count() {
    // 显式字段优先
    assert_eq!(normalize_check_type(Some("count"), None), "count");
    assert_eq!(normalize_check_type(Some("exist"), Some(5)), "exist");
    // 中文 / 别名
    assert_eq!(normalize_check_type(Some("数量"), None), "count");
    assert_eq!(
        normalize_check_type(Some("检测数量是否正确"), None),
        "count"
    );
    assert_eq!(normalize_check_type(Some("presence"), None), "exist");
    // 老数据没 checkType：给了 expectCount 就是数量任务，否则存在性任务
    assert_eq!(normalize_check_type(None, Some(3)), "count");
    assert_eq!(normalize_check_type(None, None), "exist");
}

#[test]
fn capture_switch_reaches_the_agent_and_defaults_to_legacy_when_absent() {
    // 中台 `media_capture_enabled` 关：平台下发 `captureEnabled=false`，客户端原样转给板端
    let off = AiStart::from_value(&json!({
        "windowId": "AIW-1-0-9",
        "task": "firextinguisher",
        "mediaDir": "/media/media-data/picture",
        "mediaFrames": 3,
        "captureEnabled": false,
    }))
    .expect("构造开窗指令失败");
    assert_eq!(off.media_capture, Some(false));
    let on = AiStart::from_value(&json!({
        "windowId": "AIW-1-0-10",
        "captureEnabled": true,
    }))
    .expect("构造开窗指令失败");
    assert_eq!(on.media_capture, Some(true));
    // 老平台没这个字段：不传，板端按老行为（即开），不能被升级顺手关掉
    let legacy = AiStart::from_value(&json!({"windowId": "AIW-1-0-11"})).expect("构造开窗指令失败");
    assert_eq!(legacy.media_capture, None);
}

#[test]
fn check_type_reaches_agent_and_route_parse() {
    let points = parse_ai_points(&json!({
        "points": [
            {"name": "存在性", "actions": [{"type": "AI 识别", "checkType": "exist"}]},
            {"name": "数量", "actions": [{"type": "AI 识别", "expectCount": 2}]},
            {"name": "老数据", "actions": [{"type": "AI 识别"}]}
        ]
    }));
    assert_eq!(points[0].check_type, "exist");
    assert_eq!(points[1].check_type, "count", "老数据靠 expectCount 推断");
    assert_eq!(points[2].check_type, "exist");
}

#[test]
fn count_alert_only_for_flagged_plan_hits() {
    let start = AiStart::from_value(&json!({
        "windowId": "AIW-1-0-1",
        "taskCode": "TK-1",
        "planId": "TK-1",
        "pointIndex": 0,
        "expectCount": 3,
    }))
    .expect("构造开窗指令失败");
    // 命中但数量一致：不告警
    assert!(
        count_alert(
            &json!({"type": "plan_hit", "count_ok": true, "count_alert": false,
                    "expect_count": 3, "found_count": 3}),
            &start,
        )
        .is_none()
    );
    // 普通 detect 事件不告警
    assert!(count_alert(&json!({"type": "detect", "boxes": []}), &start).is_none());
    let alert = count_alert(
        &json!({"type": "plan_hit", "count_alert": true, "expect_count": 3,
                "found_count": 1, "evidence": "/x/y.jpg"}),
        &start,
    )
    .expect("数量不一致要告警");
    assert_eq!(alert["windowId"], "AIW-1-0-1");
    assert_eq!(alert["planId"], "TK-1");
    assert_eq!(alert["expectCount"], 3);
    assert_eq!(alert["foundCount"], 1);
    assert_eq!(alert["evidence"], "/x/y.jpg");
}

/// 数量**一致**：只有动作勾了 `notifyWhenCountOk` 才转 `ai_count`；
/// 不一致 / 普通检出 / 存在性任务都不走这条路（告警另有一条 `count_alert`）。
#[test]
fn count_matched_only_when_the_waypoint_asks_for_it() {
    let mut start = AiStart::from_value(&json!({
        "windowId": "AIW-1-0-1",
        "taskCode": "TK-1",
        "planId": "TK-1",
        "pointIndex": 0,
        "checkType": "count",
        "expectCount": 3,
        "notifyWhenCountOk": true,
    }))
    .expect("构造开窗指令失败");
    let hit = json!({"type": "plan_hit", "count_ok": true, "count_alert": false,
                      "expect_count": 3, "found_count": 3, "evidence": "/x/y.jpg"});
    let counted = count_matched(&hit, &start).expect("勾了「一致也通知」时应该上报");
    assert_eq!(counted["windowId"], "AIW-1-0-1");
    assert_eq!(counted["planId"], "TK-1");
    assert_eq!(counted["expectCount"], 3);
    assert_eq!(counted["foundCount"], 3);
    assert_eq!(counted["evidence"], "/x/y.jpg");
    // 与告警互斥：不一致的那条不能被当成「一致」
    assert!(
        count_matched(
            &json!({"type": "plan_hit", "count_ok": false, "count_alert": true,
                    "expect_count": 3, "found_count": 2}),
            &start,
        )
        .is_none()
    );
    assert!(count_matched(&json!({"type": "detect", "boxes": []}), &start).is_none());

    // 没勾开关：默认安静（数量任务只报「不一致」）
    start.notify_when_count_ok = false;
    assert!(count_matched(&hit, &start).is_none());
    // 存在性任务没有「数量一致」这种结论
    start.notify_when_count_ok = true;
    start.check_type = "exist".to_string();
    assert!(count_matched(&hit, &start).is_none());
}

/// 类别 → 证据图文件名前缀：中文 / 自定义标签要带稳定短哈希。
///
/// 旧口径把非 ASCII 一律换成 `_` 再 strip，`车停在停车位中` / `车未停在停车位中`
/// 都变成 `label`（既扫不到盘、同一秒还会互相覆盖）。哈希口径与板端
/// `detect.py::_safe_label` 必须完全一致（回归由 `plan_count_selftest.py` 一起守）。
#[test]
fn safe_label_hashes_cjk_labels_so_they_do_not_collide() {
    assert_eq!(
        safe_label("车停在停车位中").as_deref(),
        Some("label_7a4946c5")
    );
    assert_eq!(
        safe_label("车未停在停车位中").as_deref(),
        Some("label_c018f035")
    );
    // ASCII 标签保持原口径（只做 lowercase + 40 字符截断），老文件照旧能扫到
    assert_eq!(safe_label("Car").as_deref(), Some("car"));
    assert_eq!(safe_label("trash_bin").as_deref(), Some("trash_bin"));
}

/// 证据图随告警上报：客户端与板端 Agent 同机，**只有它**能读到板端磁盘上的图，
/// 企业微信图片消息要的是字节不是路径。读不到 / 不是 JPG-PNG / 超 2MB 一律不传，
/// 告警本身不受影响（卡片里仍有路径）。
#[tokio::test]
async fn evidence_image_reads_board_file_and_skips_unusable_ones() {
    let dir = std::env::temp_dir().join(format!("robodog-evidence-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    // ① 正常 JPEG（只看文件头）
    let jpeg = dir.join("dogcam_1.jpg");
    std::fs::write(&jpeg, [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x10]).unwrap();
    let alert = json!({ "evidence": jpeg.to_string_lossy() });
    let encoded = evidence_image_base64(&alert)
        .await
        .expect("JPEG 应能读出来");
    assert_eq!(encoded, "/9j/4AAQ", "base64 不能带换行");

    // ② 文件不在（客户端不在板端 / 路径不在本机）→ 不传图
    let missing = json!({ "evidence": dir.join("nope.jpg").to_string_lossy() });
    assert!(evidence_image_base64(&missing).await.is_none());

    // ③ 不是图片（只看文件头，不信扩展名）
    let fake = dir.join("fake.jpg");
    std::fs::write(&fake, b"hello world").unwrap();
    let fake_alert = json!({ "evidence": fake.to_string_lossy() });
    assert!(evidence_image_base64(&fake_alert).await.is_none());

    // ④ 超过企业微信 2MB 上限
    let huge = dir.join("huge.jpg");
    let mut bytes = vec![0xFF_u8, 0xD8, 0xFF];
    bytes.resize(EVIDENCE_IMAGE_MAX_BYTES as usize + 1, 0);
    std::fs::write(&huge, &bytes).unwrap();
    let huge_alert = json!({ "evidence": huge.to_string_lossy() });
    assert!(evidence_image_base64(&huge_alert).await.is_none());

    // ⑤ 没给路径（老客户端 / 事件没带 evidence）
    assert!(evidence_image_base64(&json!({})).await.is_none());
    assert!(
        evidence_image_base64(&json!({ "evidence": "  " }))
            .await
            .is_none()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 数量核对的带框标记视频（mp4）：板端收口后后台渲染、晚几秒才出现 →
/// 要轮询等到；只认 MP4 且 ≤ 20MB（企业微信普通文件上限）。
#[tokio::test]
async fn evidence_video_polls_for_rendered_mp4_and_validates() {
    let dir = std::env::temp_dir().join(format!("robodog-evidence-video-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    // ① 后台渲染晚到：350ms 后才写盘，轮询应能等到
    let late = dir.join("leg0-ai-dogcam-000.mp4");
    let late_clone = late.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(350)).await;
        let mut bytes = vec![0_u8, 0, 0, 0x18];
        bytes.extend_from_slice(b"ftypmp42");
        bytes.extend_from_slice(&[0_u8; 2048]);
        std::fs::write(&late_clone, bytes).unwrap();
    });
    let encoded = evidence_video_base64(&late.to_string_lossy(), Duration::from_secs(3))
        .await
        .expect("晚到的 mp4 应能等到并读出");
    assert!(
        encoded.starts_with("AAAAGGZ0eXBtcDQy"),
        "mp4 字节要原样 base64"
    );

    // ② 不是 MP4（文件头不对）→ 不上报
    let fake = dir.join("fake.mp4");
    std::fs::write(&fake, vec![b'x'; 2048]).unwrap();
    assert!(
        evidence_video_base64(&fake.to_string_lossy(), Duration::from_millis(100))
            .await
            .is_none()
    );

    // ③ 超过企业微信 20MB 上限 → 不上报
    let huge = dir.join("huge.mp4");
    let mut bytes = vec![0_u8, 0, 0, 0x18];
    bytes.extend_from_slice(b"ftypmp42");
    bytes.resize(EVIDENCE_VIDEO_MAX_BYTES as usize + 1, 0);
    std::fs::write(&huge, &bytes).unwrap();
    assert!(
        evidence_video_base64(&huge.to_string_lossy(), Duration::from_millis(100))
            .await
            .is_none()
    );

    // ④ 等不到（超时）→ 不上报（告警已经发出，不能因视频卡住）
    assert!(
        evidence_video_base64(
            &dir.join("nope.mp4").to_string_lossy(),
            Duration::from_millis(100)
        )
        .await
        .is_none()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 板端 `plan_hit.evidence` 能反推出存证根目录（板子路径前缀不统一，不硬编码）
#[test]
fn jobs_root_is_learned_from_plan_hit_evidence() {
    assert_eq!(
        jobs_root_from_evidence(&json!({
            "type": "plan_hit",
            "evidence": "/root/261113/backpack_dashboard/backend/detect_jobs/TK-1/pt0/dogcam_1.jpg"
        })),
        Some("/root/261113/backpack_dashboard/backend/detect_jobs".to_string())
    );
    // 不是 plan_hit / 没给路径 / 布局不是 `<根>/<计划>/pt<n>/<图>`：一律不猜
    assert!(
        jobs_root_from_evidence(&json!({"type": "detect", "evidence": "/a/b/pt0/x.jpg"})).is_none()
    );
    assert!(jobs_root_from_evidence(&json!({"type": "plan_hit"})).is_none());
    assert!(jobs_root_from_evidence(&json!({"type": "plan_hit", "evidence": "  "})).is_none());
    assert!(
        jobs_root_from_evidence(&json!({"type": "plan_hit", "evidence": "/x/y.jpg"})).is_none(),
        "目录不叫 pt<n> 就说明板端换了存证布局，反推出来的根不可信"
    );
}

/// 显式配的 `jobs_dir` 不能被板端事件覆盖（现场可能 bind-mount 到别处）
#[tokio::test]
async fn pinned_jobs_dir_wins_over_what_the_board_reports() {
    let ai = AiPatrol::with_jobs_dir("http://127.0.0.1:9", true, Some("/pinned/".to_string()));
    ai.learn_jobs_root("/from/board".to_string()).await;
    assert_eq!(ai.jobs_root().await.as_deref(), Some("/pinned"));

    // 没配时才学板端给的路径
    let ai = AiPatrol::with_jobs_dir("http://127.0.0.1:9", true, None);
    ai.learn_jobs_root("/from/board/detect_jobs".to_string())
        .await;
    assert_eq!(
        ai.jobs_root().await.as_deref(),
        Some("/from/board/detect_jobs")
    );
}

/// 存证目录里只认「本轮写下的」最新一张：上一轮巡检的图不能当这一帧的证据
#[tokio::test]
async fn newest_evidence_file_skips_stale_and_picks_freshest() {
    let dir = std::env::temp_dir().join(format!(
        "robodog-jobs-scan-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("dogcam_1.jpg"), [0xFF_u8, 0xD8, 0xFF, 0x00]).unwrap();
    std::fs::write(
        dir.join("model_b__dogcam_2.jpg"),
        [0xFF_u8, 0xD8, 0xFF, 0x01],
    )
    .unwrap();
    std::fs::write(dir.join("notes.txt"), b"not an image").unwrap();

    // 窗口开始时间在未来（= 这些文件都是「上一轮的」）→ 不带图
    let future = SystemTime::now() + Duration::from_secs(60);
    assert!(newest_evidence_file(&dir, future, None).await.is_none());

    // 正常窗口：取到那张 jpg（非图片后缀直接忽略）
    let past = SystemTime::now() - Duration::from_secs(60);
    let picked = newest_evidence_file(&dir, past, None)
        .await
        .expect("应扫到命中帧");
    assert!(picked.ends_with(".jpg"), "{picked}");

    // 多模型并行：只认自己那个模型的文件（`<模型>__`）；别的模型的整帧图不能顶上来
    let own = newest_evidence_file(&dir, past, Some("model_b__"))
        .await
        .expect("自己的整帧图在");
    assert!(own.ends_with("model_b__dogcam_2.jpg"), "{own}");
    let other = newest_evidence_file(&dir, past, Some("model_c__")).await;
    assert!(other.is_none(), "别的模型的文件不能当证据: {other:?}");

    // 目录不存在（客户端不在板端 / 板端换了目录）：安静返回 None
    assert!(
        newest_evidence_file(&dir.join("nope"), past, None)
            .await
            .is_none()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ai_action_matches_ai_and_chinese_word_only() {
    assert!(is_ai_action(&json!({"type": "AI 识别"})));
    assert!(is_ai_action(&json!({"type": "ai detect"})));
    assert!(is_ai_action(&json!({"type": "智能识别"})));
    assert!(!is_ai_action(&json!({"type": "可见光拍照"})));
    assert!(!is_ai_action(&json!({"type": "红外测温"})));
}

#[test]
fn empty_route_has_no_ai_points() {
    assert!(parse_ai_points(&json!({})).is_empty());
    assert!(parse_ai_points(&json!({"points": []})).is_empty());
}

#[test]
fn start_parses_platform_payload() {
    let start = AiStart::from_value(&json!({
        "windowId": "w-1",
        "action": "config",
        "task": "firextinguisher",
        "taskCode": "TK-1112-11",
        "pointIndex": 0,
        "labels": ["extinguisher"],
        "conf": 0.35,
        "cam": "dogcam",
        "fps": 3,
        "secs": 30,
        "wasRunning": true
    }))
    .expect("payload parses");
    assert_eq!(start.window_id, "w-1");
    assert_eq!(start.action, "config");
    assert_eq!(start.task, "firextinguisher");
    assert_eq!(start.task_code, "TK-1112-11");
    assert_eq!(start.point_index, 0);
    assert_eq!(start.plan_id, "TK-1112-11", "没带 planId 时退回 taskCode");
    assert_eq!(start.expect_count, None);
    assert_eq!(start.labels, vec!["extinguisher".to_string()]);
    assert!((start.conf - 0.35).abs() < 1e-9);
    assert_eq!(start.secs, 30);
    assert!(start.was_running);
    assert!(AiStart::from_value(&json!({"action": "start"})).is_none());
}

#[test]
fn hits_filter_by_conf_and_dedupe() {
    let mut seen = HashSet::new();
    let frame = json!({
        "type": "detect",
        "cam": "cam3",
        "cam_title": "左后",
        "boxes": [
            {"label": "extinguisher", "conf": 0.92},
            {"label": "extinguisher", "conf": 0.91},
            {"label": "smoke", "conf": 0.20}
        ]
    });
    let first = take_hits(&frame, 0.35, &mut seen);
    // 检出要带「是哪一路相机拍的」：告警正文写「摄像头 左后(cam3)」
    assert_eq!(
        first,
        vec![Detected {
            label: "extinguisher".to_string(),
            conf: 0.92,
            cam: "cam3".to_string(),
            cam_title: "左后".to_string(),
            box_ratio: None,
            reason: String::new(),
        }]
    );
    assert_eq!(first[0].cam_label(), "左后(cam3)");
    // 老板端没有 `cam_title`：只写 id，不能出现空括号
    let legacy = take_hits(
        &json!({"type": "detect", "cam": "dogcam", "boxes": [{"label": "smoke", "conf": 0.9}]}),
        0.35,
        &mut HashSet::new(),
    );
    assert_eq!(legacy[0].cam_label(), "dogcam");
    // 同一类别只报一次（窗口内 3~6fps 会重复出现）
    assert!(take_hits(&frame, 0.35, &mut seen).is_empty());
    // 低于阈值的不算
    assert!(
        take_hits(
            &json!({"type": "detect", "boxes": [{"label": "smoke", "conf": 0.30}]}),
            0.35,
            &mut seen
        )
        .is_empty()
    );
    // 非 detect 事件忽略
    assert!(take_hits(&json!({"type": "telemetry"}), 0.0, &mut seen).is_empty());
}

#[test]
fn point_stages_keep_window_others_do_not() {
    // 到点阶段（触发开窗）必须包含在「还在航点上」（保持窗口）里
    for stage in ["patrol.point_arrived", "patrol.waiting"] {
        assert!(is_arrival_stage(stage));
        assert!(is_point_stage(stage), "{stage} 是在航点上");
    }
    // 点上的作业阶段：窗口继续开着（狗还站在那儿）
    for stage in [
        "patrol.photographing",
        "patrol.point_completed",
        // 导航模式到点后本体连发这两个（`lifecycle` 还是 running）：狗还在点上做
        // `hold_at_point` 停留（2026-12-02 `TK-1202-28`：不在白名单里 → 窗口 300ms 就被关掉）
        "navigation.settling",
        "navigation.succeeded",
    ] {
        assert!(!is_arrival_stage(stage));
        assert!(is_point_stage(stage), "{stage} 也是在本航点上");
    }
    for stage in [
        "patrol.navigating",
        "patrol.returning",
        "navigation.navigating",
        "",
    ] {
        assert!(!is_point_stage(stage), "{stage} 已经离开航点");
    }
}

#[test]
fn sse_blocks_are_split_and_partial_stays() {
    let mut buffer = String::from("data: {\"a\":1}\n\ndata: {\"b\":2}\n\ndata: {\"part");
    assert_eq!(take_sse_events(&mut buffer), vec!["{\"a\":1}", "{\"b\":2}"]);
    assert_eq!(buffer, "data: {\"part");
    buffer.push_str("ial\":3}\n\n");
    assert_eq!(take_sse_events(&mut buffer), vec!["{\"partial\":3}"]);
}

/// 航段 AI 动作：下标 = **起点航点下标**，`dwell` 恒为 0（段级没有停留时长），
/// 返航段算在最后一个航点上（`legs` 里已有同下标时出发段优先）。
#[test]
fn ai_legs_read_from_route_data() {
    let legs_route = json!({
        "points": [
            {"name": "P1"}, {"name": "P2"}, {"name": "P3"}
        ],
        "legs": [
            {"actions": [{"type": "AI 识别", "param": "通道占用", "scene": "fire",
                          "labels": ["flame"], "threshold": "置信度 ≥ 0.40",
                          "checkType": "count", "expectCount": 2}]},
            {"actions": [{"type": "录像采集", "recordSegmentSeconds": 300}]}
        ],
        "returnLeg": {"actions": [{"type": "AI 识别", "param": "返航识别"}]}
    });
    let legs = parse_ai_legs(&legs_route);
    assert_eq!(legs.len(), 2, "{legs:?}");
    assert_eq!(legs[0].index, 0, "legs[0] 从 P1 出发");
    assert_eq!(legs[0].scope, AiScope::Leg);
    assert_eq!(legs[0].name, "航段 1→2");
    assert_eq!(legs[0].dwell, 0);
    assert_eq!(legs[0].scene.as_deref(), Some("fire"));
    assert_eq!(legs[0].check_type, "count");
    assert_eq!(legs[0].expect_count, Some(2));
    assert_eq!(legs[0].threshold, "置信度 ≥ 0.40");
    // 返航段 = 最后一个航点（下标 2）出发
    assert_eq!(legs[1].index, 2);
    assert_eq!(legs[1].name, "返航段");

    // 出发段和返航段撞了同一个起点（脏数据）：出发段优先
    let dirty = json!({
        "points": [{"name": "P1"}, {"name": "P2"}],
        "legs": [{"actions": [{"type": "AI 识别", "param": "出发段"}]},
                 {"actions": [{"type": "AI 识别", "param": "返航段"}]}],
        "returnLeg": {"actions": [{"type": "AI 识别", "param": "返航段"}]}
    });
    let legs = parse_ai_legs(&dirty);
    assert_eq!(legs.len(), 2);
    assert_eq!(legs[1].index, 1);
    assert_eq!(legs[1].hint, "返航段", "最后一点没有出发段，返航段才生效");

    // 只有航点动作时，航段列表是空的（两侧互不串）
    assert!(parse_ai_legs(&route()).is_empty());
}

/// 开窗指令的 `scope`：老平台不发 = 航点（行为不变），`leg` 才会跳过「等本体停稳」。
#[test]
fn ai_start_reads_scope() {
    let legacy = AiStart::from_value(&json!({"windowId": "AIW-1-point-0-1"})).unwrap();
    assert_eq!(legacy.scope, AiScope::Point);
    let leg = AiStart::from_value(&json!({
        "windowId": "AIW-1-leg-0-2", "scope": "leg", "secs": 1800
    }))
    .unwrap();
    assert_eq!(leg.scope, AiScope::Leg);
    assert_eq!(leg.secs, 1800);
}

/// 一个航点配几个「AI 识别」就解析出几条（同 `index`、`ordinal` 递增）：
/// 板端单模型，客户端靠这份顺序逐个开窗（见 `AiPatrol::advance`）。
#[test]
fn several_ai_actions_on_one_point_are_all_parsed_in_order() {
    let route = json!({
        "points": [{
            "name": "新航点 1",
            "dwell": 10,
            "actions": [
                {"type": "AI 识别", "param": "垃圾桶", "scene": "model_1204_trash_bin",
                 "labels": ["trash_bin"], "checkType": "count", "expectCount": 1},
                {"type": "语音播报", "param": "巡检中，请注意避让"},
                {"type": "AI 识别", "param": "垃圾桶溢出", "scene": "model_1209_trash_overflow",
                 "labels": ["overflow"], "checkType": "exist", "alertWhenMissing": true},
                {"type": "AI 识别", "param": "灭火器", "scene": "model_1204_extinguisher"}
            ]
        }]
    });
    let points = parse_ai_points(&route);
    assert_eq!(
        points.len(),
        3,
        "三条 AI 动作都要解析出来（播报不算）: {points:?}"
    );
    assert_eq!(
        points.iter().map(|point| point.index).collect::<Vec<_>>(),
        vec![0, 0, 0]
    );
    assert_eq!(
        points.iter().map(|point| point.ordinal).collect::<Vec<_>>(),
        vec![0, 1, 2],
        "ordinal 必须跟着路线 actions[] 的顺序（平台按它挑动作）"
    );
    assert_eq!(
        points[1].scene.as_deref(),
        Some("model_1209_trash_overflow")
    );
    assert_eq!(points[1].check_type, "exist");
    assert!(points[1].alert_when_missing);
    assert_eq!(points[2].scene.as_deref(), Some("model_1204_extinguisher"));

    // 按点位取：全部按 ordinal 排好序
    let at = ai_points_at(&points, 0);
    assert_eq!(at.len(), 3);
    assert_eq!(at[0].ordinal, 0);
    assert_eq!(at[2].ordinal, 2);
    assert!(ai_points_at(&points, 1).is_empty());
    // 老调用方（单动作）拿到的还是第一个
    assert_eq!(ai_point_at(&points, 0).map(|p| p.ordinal), Some(0));
}

/// 航段也解析出全部动作（按 `ordinal` 排序）：新平台一个窗口同时跑整段的模型，
/// 老板端只跑第一个（见 `agent_flow::leg` 的用例）。
#[test]
fn several_ai_actions_on_one_leg_are_parsed_in_order() {
    let route = json!({
        "points": [{"name": "P1"}, {"name": "P2"}],
        "legs": [{"actions": [
            {"type": "AI 识别", "scene": "model_1208_road_trash"},
            {"type": "AI 识别", "scene": "model_1209_trash_overflow"}
        ]}]
    });
    let legs = parse_ai_legs(&route);
    assert_eq!(legs.len(), 2);
    assert_eq!(legs[0].ordinal, 0);
    assert_eq!(legs[1].ordinal, 1);
    assert_eq!(
        legs[0].index, legs[1].index,
        "同一条航段，只有 ordinal 不同"
    );
}

/// 停留时长按动作数平分：每个模型至少留 4s（窗口再 +8s 余量），
/// 只有一条动作时与老行为完全一致（`max(dwell, record)`）。
///
/// ⚠️ 这三个值必须与业务平台 `ai_patrol::parse::action_dwell_share` 一致，
/// 否则「狗停得比窗口短」——后面那个动作永远等不到「看满」的数量结论。
#[test]
fn ai_hold_secs_split_the_dwell_between_actions() {
    // 只有一条（历史路线）：保持原行为
    assert_eq!(action_dwell_share(10, 1), 10);
    assert_eq!(node_hold_secs(10, 0, 1), 10);
    assert_eq!(node_hold_secs(10, 15, 1), 15, "录像比停留长就等录像");
    assert_eq!(node_hold_secs(0, 0, 1), 0);

    // 两条：10/2 = 5s 分摊，单窗 13s，总停留 26s
    assert_eq!(action_dwell_share(10, 2), 5);
    assert_eq!(action_window_secs(10, 2), 13);
    assert_eq!(node_hold_secs(10, 0, 2), 26);

    // 三条：10/3 = 3 → 下限 4s，单窗 12s，总停留 36s
    assert_eq!(action_dwell_share(10, 3), 4);
    assert_eq!(action_window_secs(10, 3), 12);
    assert_eq!(node_hold_secs(10, 0, 3), 36);

    // 停留很长时平分，且总停留不会小于 dwell
    assert_eq!(action_dwell_share(60, 2), 30);
    assert_eq!(node_hold_secs(60, 0, 2), 76);
    // 录像更长时以录像为准
    assert_eq!(node_hold_secs(10, 100, 2), 100);
}

/// 多模型的证据键：板端给的是 `<模型>|<类别>`，本窗口只认自己那个模型的前缀。
///
/// 同名类别（`trash_bin` 在好几个模型里都有）必须能分开，否则两条告警会共用一张图。
#[test]
fn evidence_keys_drop_only_this_models_prefix() {
    assert_eq!(
        label_for_this_model("model_1204_trash_bin", "trash_bin"),
        "trash_bin",
        "单模型的键就是类别名"
    );
    assert_eq!(
        label_for_this_model("model_1204_trash_bin", "model_1204_trash_bin|trash_bin"),
        "trash_bin",
        "自己的前缀要剥掉"
    );
    assert_eq!(
        label_for_this_model("model_1204_trash_bin", "model_1209_trash_overflow|overflow"),
        "model_1209_trash_overflow|overflow",
        "别的模型的键不能顶替（宁可查不到）"
    );
}

/// 航段 AI 识别策略：画面下方 1/3 才算近距离目标；按 10s 采集间隔上报。
///
/// 现场需求（道路垃圾等存在性巡检）：远处（画面上方 2/3）先不报，走近进入画面
/// 下方 1/3 再报；采集频率默认 10 秒一次。
#[test]
fn leg_hits_only_report_close_new_targets_after_the_interval() {
    let start = AiStart::from_value(&json!({
        "windowId": "AIW-1-0-3",
        "scope": "leg",
        "task": "trash",
        "taskCode": "TK-1",
        "pointIndex": 1,
        "planId": "TK-1",
        "checkType": "exist",
        "legMinBoxRatio": 0.02,
        "legAlertInterval": 10,
        "secs": 1800,
    }))
    .expect("构造航段开窗指令失败");
    let mut tracker = HitTracker::new(&start);
    let frame = |ts: f64, x1: f64, y1: f64, x2: f64, y2: f64| {
        json!({
            "type": "detect",
            "cam": "dogcam",
            "ts": ts,
            "frame_w": 1000.0,
            "frame_h": 1000.0,
            "boxes": [{
                "label": "trash_bin", "conf": 0.9,
                "x1": x1, "y1": y1, "x2": x2, "y2": y2
            }]
        })
    };

    // 画面上方 2/3（即使框很大）：远处目标，不报
    assert!(
        tracker
            .take(&frame(100.0, 100.0, 100.0, 500.0, 400.0), 0.35)
            .is_empty()
    );
    // 画框底边进入画面下方 1/3：报一条，带框占比
    let first = tracker.take(&frame(101.0, 100.0, 700.0, 350.0, 950.0), 0.35);
    assert_eq!(first.len(), 1, "近距离命中要上报: {first:?}");
    assert_eq!(first[0].label, "trash_bin");
    let ratio = first[0].box_ratio.expect("要带画框占比");
    assert!((ratio - 0.0625).abs() < 1e-9, "占比不对: {ratio}");
    // 10s 采集间隔内连续帧：不重复报
    for step in 1..=8 {
        let ts = 101.0 + step as f64;
        assert!(
            tracker
                .take(&frame(ts, 100.0, 700.0, 350.0, 950.0), 0.35)
                .is_empty(),
            "采集间隔内不该重复上报（第 {step}s）"
        );
    }
    // 满 10s：按采集频率再报一条
    let second = tracker.take(&frame(111.0, 100.0, 700.0, 350.0, 950.0), 0.35);
    assert_eq!(second.len(), 1, "满 10s 要再采集上报: {second:?}");
    // 紧接着又一处近距目标（间隔还没到）：被采集间隔压住
    assert!(
        tracker
            .take(&frame(115.0, 600.0, 700.0, 900.0, 950.0), 0.35)
            .is_empty()
    );
    // 间隔到了再报
    let third = tracker.take(&frame(121.0, 600.0, 700.0, 900.0, 950.0), 0.35);
    assert_eq!(third.len(), 1, "间隔过后要能再报: {third:?}");
}

/// 航段近距离方位可选：上 / 下 / 左 / 右各自只看对应 1/3 区域；默认下方 1/3。
#[test]
fn leg_hits_respect_near_zone_directions() {
    let frame = |ts: f64, x1: f64, y1: f64, x2: f64, y2: f64| {
        json!({
            "type": "detect",
            "cam": "dogcam",
            "ts": ts,
            "frame_w": 1000.0,
            "frame_h": 1000.0,
            "boxes": [{
                "label": "trash_bin", "conf": 0.9,
                "x1": x1, "y1": y1, "x2": x2, "y2": y2
            }]
        })
    };
    let start = |zone: Option<&str>| {
        let mut value = json!({
            "windowId": "AIW-NEAR",
            "scope": "leg",
            "task": "trash",
            "taskCode": "TK-1",
            "pointIndex": 1,
            "planId": "TK-1",
            "checkType": "exist",
            "legAlertInterval": 0,
            "secs": 1800,
        });
        if let Some(zone) = zone {
            value["legNearZone"] = json!(zone);
        }
        AiStart::from_value(&value).expect("构造航段开窗指令失败")
    };

    // 上方 1/3：顶边 y1 <= 1/3 报，其余不报
    let mut top = HitTracker::new(&start(Some("top")));
    assert_eq!(
        top.take(&frame(1.0, 100.0, 50.0, 300.0, 250.0), 0.35).len(),
        1
    );
    assert!(
        top.take(&frame(2.0, 100.0, 500.0, 300.0, 900.0), 0.35)
            .is_empty()
    );

    // 左方 1/3：左边 x1 <= 1/3 报，其余不报
    let mut left = HitTracker::new(&start(Some("left")));
    assert_eq!(
        left.take(&frame(1.0, 50.0, 100.0, 250.0, 300.0), 0.35)
            .len(),
        1
    );
    assert!(
        left.take(&frame(2.0, 600.0, 100.0, 900.0, 300.0), 0.35)
            .is_empty()
    );

    // 右方 1/3：右边 x2 >= 2/3 报，其余不报
    let mut right = HitTracker::new(&start(Some("right")));
    assert_eq!(
        right
            .take(&frame(1.0, 700.0, 100.0, 950.0, 300.0), 0.35)
            .len(),
        1
    );
    assert!(
        right
            .take(&frame(2.0, 100.0, 100.0, 500.0, 300.0), 0.35)
            .is_empty()
    );

    // 缺省 = 下方 1/3：底边 y2 >= 2/3 报，上方 2/3 不报
    let mut bottom = HitTracker::new(&start(None));
    assert_eq!(
        bottom
            .take(&frame(1.0, 100.0, 700.0, 350.0, 950.0), 0.35)
            .len(),
        1
    );
    assert!(
        bottom
            .take(&frame(2.0, 100.0, 100.0, 350.0, 400.0), 0.35)
            .is_empty()
    );
}

/// 航段近距离范围可自定义（5%~95%），缺省仍是 1/3；每个模型可各配各的。
#[test]
fn leg_hits_respect_custom_near_fraction_and_model_override() {
    let frame = |ts: f64, x1: f64, y1: f64, x2: f64, y2: f64| {
        json!({
            "type": "detect",
            "cam": "dogcam",
            "ts": ts,
            "frame_w": 1000.0,
            "frame_h": 1000.0,
            "boxes": [{
                "label": "trash_bin", "conf": 0.9,
                "x1": x1, "y1": y1, "x2": x2, "y2": y2
            }]
        })
    };
    let value = |fraction: Option<f64>| {
        let mut value = json!({
            "windowId": "AIW-NEAR-FRAC",
            "scope": "leg",
            "task": "trash",
            "taskCode": "TK-1",
            "pointIndex": 1,
            "planId": "TK-1",
            "checkType": "exist",
            "legAlertInterval": 0,
            "secs": 1800,
        });
        if let Some(fraction) = fraction {
            value["legNearFraction"] = json!(fraction);
        }
        AiStart::from_value(&value).expect("构造航段开窗指令失败")
    };

    // 缺省 1/3：底边 600 不够近（需 >= 2/3）
    let mut default = HitTracker::new(&value(None));
    assert!(
        default
            .take(&frame(1.0, 100.0, 450.0, 300.0, 600.0), 0.35)
            .is_empty()
    );
    assert_eq!(
        default
            .take(&frame(2.0, 100.0, 500.0, 300.0, 700.0), 0.35)
            .len(),
        1
    );

    // 自定义 50%：底边 >= 1/2 即算近距离
    let mut half = HitTracker::new(&value(Some(0.5)));
    assert_eq!(
        half.take(&frame(1.0, 100.0, 450.0, 300.0, 550.0), 0.35)
            .len(),
        1
    );
    assert!(
        half.take(&frame(2.0, 100.0, 100.0, 300.0, 450.0), 0.35)
            .is_empty()
    );

    // 范围钳制：0 / 1 落到 5% / 95%
    assert!((normalize_leg_near_fraction(Some(-1.0)) - LEG_NEAR_FRACTION_MIN).abs() < 1e-9);
    assert!((normalize_leg_near_fraction(Some(9.0)) - LEG_NEAR_FRACTION_MAX).abs() < 1e-9);

    // 多模型：各自的 legNearFraction 生效，没带的继承窗口级
    let start = AiStart::from_value(&json!({
        "windowId": "AIW-NEAR-MODELS",
        "scope": "leg",
        "task": "trash",
        "taskCode": "TK-1",
        "legNearFraction": 0.4,
        "models": [
            {"task": "a", "labels": ["trash_bin"], "conf": 0.35, "actionIndex": 0,
             "legNearFraction": 0.5},
            {"task": "b", "labels": ["trash_bin"], "conf": 0.35, "actionIndex": 1}
        ],
    }))
    .expect("构造航段多模型开窗指令失败");
    let views = start.model_views();
    assert!((views[0].leg_near_fraction - 0.5).abs() < 1e-9);
    assert!((views[1].leg_near_fraction - 0.4).abs() < 1e-9);
}

#[test]
fn leg_hits_keep_old_behaviour_when_the_board_has_no_box_geometry() {
    // 老板端事件只有 label/conf（无坐标 / 帧尺寸）：不知道远近，不能误杀；
    // 仍按同类别 10s 采集间隔去重，不会整窗只报一次也不至于每帧刷屏。
    let start = AiStart::from_value(&json!({
        "windowId": "AIW-1-0-4",
        "scope": "leg",
        "task": "trash",
        "taskCode": "TK-1",
        "pointIndex": 1,
        "planId": "TK-1",
        "legMinBoxRatio": 0.02,
        "legAlertInterval": 10,
    }))
    .expect("构造航段开窗指令失败");
    let mut tracker = HitTracker::new(&start);
    let event = |ts: f64| {
        json!({
            "type": "detect", "cam": "dogcam", "ts": ts,
            "boxes": [{"label": "trash_bin", "conf": 0.9}]
        })
    };
    assert_eq!(tracker.take(&event(10.0), 0.35).len(), 1);
    assert!(tracker.take(&event(15.0), 0.35).is_empty());
    assert_eq!(tracker.take(&event(20.0), 0.35).len(), 1);
}

#[test]
fn leg_hits_apply_box_ratio_filter_only_when_enabled() {
    let start = |enabled: bool, min: f64, max: f64| {
        AiStart::from_value(&json!({
            "windowId": "AIW-RATIO",
            "scope": "leg",
            "task": "trash",
            "taskCode": "TK-1",
            "legBoxRatioEnabled": enabled,
            "legMinBoxRatio": min,
            "legMaxBoxRatio": max,
            "legAlertInterval": 0,
        }))
        .expect("构造航段开窗指令失败")
    };
    let frame = |x1: f64, y1: f64, x2: f64, y2: f64| {
        json!({
            "type": "detect", "cam": "dogcam", "ts": 1.0,
            "frame_w": 1000.0, "frame_h": 1000.0,
            "boxes": [{"label": "trash_bin", "conf": 0.9,
                        "x1": x1, "y1": y1, "x2": x2, "y2": y2}]
        })
    };
    // 开关关：小框 / 大框都报（老行为不变）
    let mut off = HitTracker::new(&start(false, 0.02, 0.1));
    assert_eq!(off.take(&frame(100.0, 700.0, 150.0, 750.0), 0.35).len(), 1);
    assert_eq!(off.take(&frame(100.0, 600.0, 700.0, 1000.0), 0.35).len(), 1);

    let mut on = HitTracker::new(&start(true, 0.02, 0.1));
    // 太小（1% < 2%）
    assert!(on.take(&frame(100.0, 700.0, 200.0, 800.0), 0.35).is_empty());
    // 范围内（4%）
    assert_eq!(on.take(&frame(100.0, 700.0, 300.0, 900.0), 0.35).len(), 1);
    // 太大（24% > 10%）
    assert!(on.take(&frame(100.0, 600.0, 700.0, 1000.0), 0.35).is_empty());
    // 无坐标事件放行（未知 ≠ 没有）
    let legacy_event = json!({
        "type": "detect", "cam": "dogcam", "ts": 1.0,
        "boxes": [{"label": "trash_bin", "conf": 0.9}]
    });
    assert_eq!(on.take(&legacy_event, 0.35).len(), 1);

    // 多模型：各自的开关 / 范围生效，min > max 自动互换
    let multi = AiStart::from_value(&json!({
        "windowId": "AIW-RATIO-MODELS",
        "scope": "leg",
        "task": "trash",
        "taskCode": "TK-1",
        "legBoxRatioEnabled": false,
        "models": [
            {"task": "a", "labels": ["trash_bin"], "conf": 0.35, "actionIndex": 0,
             "legBoxRatioEnabled": true, "legMinBoxRatio": 0.3, "legMaxBoxRatio": 0.1},
            {"task": "b", "labels": ["trash_bin"], "conf": 0.35, "actionIndex": 1}
        ],
    }))
    .expect("构造航段多模型开窗指令失败");
    let views = multi.model_views();
    assert!(views[0].leg_box_ratio_enabled);
    assert!((views[0].leg_min_box_ratio - 0.1).abs() < 1e-9);
    assert!((views[0].leg_max_box_ratio - 0.3).abs() < 1e-9);
    assert!(!views[1].leg_box_ratio_enabled);
    assert!((views[1].leg_max_box_ratio - DEFAULT_LEG_MAX_BOX_RATIO).abs() < 1e-9);
}

#[test]
fn leg_policy_fields_reach_ai_start_from_the_platform() {
    let start = AiStart::from_value(&json!({
        "windowId": "AIW-1-0-5",
        "task": "trash",
        "legMinBoxRatio": 0.05,
        "legNearZone": "right",
        "legNearFraction": 0.5,
        "legAlertInterval": 30,
    }))
    .expect("构造开窗指令失败");
    assert!((start.leg_min_box_ratio - 0.05).abs() < 1e-9);
    assert_eq!(start.leg_near_zone, "right");
    assert!((start.leg_near_fraction - 0.5).abs() < 1e-9);
    assert_eq!(start.leg_alert_interval_secs, 30);
    // 目标占比过滤：开关 / 上限（缺省关、上限 100%）
    let ratio = AiStart::from_value(&json!({
        "windowId": "AIW-1-0-7",
        "task": "trash",
        "legBoxRatioEnabled": true,
        "legMinBoxRatio": 0.05,
        "legMaxBoxRatio": 0.4,
    }))
    .expect("构造开窗指令失败");
    assert!(ratio.leg_box_ratio_enabled);
    assert!((ratio.leg_min_box_ratio - 0.05).abs() < 1e-9);
    assert!((ratio.leg_max_box_ratio - 0.4).abs() < 1e-9);
    assert!(!start.leg_box_ratio_enabled);
    assert!((start.leg_max_box_ratio - DEFAULT_LEG_MAX_BOX_RATIO).abs() < 1e-9);
    // 老平台不带这些字段：间隔用默认 10s，近距离默认看画面下方 1/3
    let legacy =
        AiStart::from_value(&json!({"windowId": "AIW-1-0-6"})).expect("构造老平台开窗指令失败");
    assert!((legacy.leg_min_box_ratio - DEFAULT_LEG_MIN_BOX_RATIO).abs() < 1e-9);
    assert_eq!(legacy.leg_near_zone, "bottom");
    assert!((legacy.leg_near_fraction - DEFAULT_LEG_NEAR_FRACTION).abs() < 1e-9);
    assert_eq!(legacy.leg_alert_interval_secs, 10);
    assert_eq!(
        legacy.leg_alert_interval_secs,
        DEFAULT_LEG_ALERT_INTERVAL_SECS
    );
}

#[test]
fn ai_engine_reaches_points_and_start_models() {
    let points = parse_ai_points(&json!({
        "points": [{
            "name": "P1",
            "actions": [{"type": "AI 识别", "scene": "fire", "aiEngine": "cloud"}]
        }]
    }));
    assert_eq!(points[0].engine, "cloud");

    let hybrid_points = parse_ai_points(&json!({
        "points": [{
            "name": "P1",
            "actions": [{"type": "AI 识别", "scene": "fire", "aiEngine": "hybrid"}]
        }]
    }));
    assert_eq!(hybrid_points[0].engine, "hybrid");

    let legacy = parse_ai_points(&json!({
        "points": [{
            "name": "P1",
            "actions": [{"type": "AI 识别", "scene": "fire"}]
        }]
    }));
    assert_eq!(legacy[0].engine, "local");

    let start = AiStart::from_value(&json!({
        "windowId": "AIW-1",
        "task": "fire",
        "engine": "cloud",
        "models": [{
            "task": "fire",
            "engine": "cloud",
            "labels": ["flame"],
            "conf": 0.4,
            "actionIndex": 0
        }]
    }))
    .expect("构造 ai_start");
    assert_eq!(start.engine, "cloud");
    assert_eq!(start.model_views()[0].engine, "cloud");

    // 老平台不带 engine：回落到 local
    let legacy_start = AiStart::from_value(&json!({
        "windowId": "AIW-2",
        "task": "fire",
        "models": [{"task": "fire", "labels": ["flame"], "conf": 0.4}]
    }))
    .expect("构造 old ai_start");
    assert_eq!(legacy_start.engine, "local");
    assert_eq!(legacy_start.model_views()[0].engine, "local");

    // 云端模型选择：路线动作 `aiCloudModel` → ai_point / ai_start.models[*].model
    let cloud_points = parse_ai_points(&json!({
        "points": [{
            "name": "P1",
            "actions": [{
                "type": "AI 识别", "scene": "fire", "aiEngine": "cloud",
                "aiCloudModel": " deepseek-v4.1-flash-1214 "
            }]
        }]
    }));
    assert_eq!(
        cloud_points[0].cloud_model.as_deref(),
        Some("deepseek-v4.1-flash-1214")
    );
    let plain = parse_ai_points(&json!({
        "points": [{
            "name": "P1",
            "actions": [{"type": "AI 识别", "scene": "fire", "aiEngine": "cloud"}]
        }]
    }));
    assert_eq!(
        plain[0].cloud_model, None,
        "没选模型时留空，由板端用默认模型"
    );
    let cloud_start = AiStart::from_value(&json!({
        "windowId": "AIW-3",
        "task": "fire",
        "engine": "cloud",
        "model": "deepseek-v4.1-flash-1214",
        "models": [{
            "task": "fire",
            "engine": "cloud",
            "model": "deepseek-v4.1-flash-1214",
            "labels": ["flame"],
            "conf": 0.4,
            "actionIndex": 0
        }]
    }))
    .expect("构造云端模型 ai_start");
    assert_eq!(
        cloud_start.cloud_model.as_deref(),
        Some("deepseek-v4.1-flash-1214")
    );
    assert_eq!(
        cloud_start.model_views()[0].cloud_model.as_deref(),
        Some("deepseek-v4.1-flash-1214")
    );
}

/// 云端模型的自定义标签说明 + 判断原因：
/// 路线动作 `aiLabelNotes` 解析进 AiPoint / AiModel / ai_start.models[*].labelNotes；
/// 板端 `detect` 框上的 `reason` / `plan_hit.judge_reason` 随 `ai_detect` / `ai_alert` 回传。
#[test]
fn cloud_label_notes_and_judge_reason_flow_through_payloads() {
    let points = parse_ai_points(&json!({
        "points": [{
            "name": "P1",
            "actions": [{
                "type": "AI 识别", "scene": "fire", "aiEngine": "cloud",
                "labels": ["车停在停车位中"],
                "aiLabelNotes": {"车停在停车位中": " 车辆停在划线车位内，未压线 "}
            }]
        }]
    }));
    assert_eq!(
        points[0]
            .label_notes
            .get("车停在停车位中")
            .map(String::as_str),
        Some("车辆停在划线车位内，未压线")
    );

    let start = AiStart::from_value(&json!({
        "windowId": "AIW-1",
        "task": "fire",
        "engine": "cloud",
        "labelNotes": {"车停在停车位中": "车辆停在划线车位内，未压线"},
        "models": [{
            "task": "fire", "engine": "cloud", "labels": ["车停在停车位中"],
            "labelNotes": {"车停在停车位中": "车辆停在划线车位内，未压线"},
            "conf": 0.35, "actionIndex": 0
        }]
    }))
    .expect("构造 ai_start");
    assert_eq!(
        start.model_views()[0]
            .label_notes
            .get("车停在停车位中")
            .map(String::as_str),
        Some("车辆停在划线车位内，未压线")
    );

    // 板端 detect 框带 reason：Detected 原样带回（告警正文的「判断原因」）
    let event = json!({
        "type": "detect", "cam": "dogcam", "cam_title": "机器狗前置",
        "boxes": [{
            "label": "车停在停车位中", "conf": 0.9,
            "reason": "画面左侧车辆停在划线车位内，未压线"
        }]
    });
    let hits = take_hits(&event, 0.35, &mut HashSet::new());
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].reason, "画面左侧车辆停在划线车位内，未压线");

    // 顶层 judge_reason 是「一句话总结所有检出」，优先于只描述一处的逐框 reason
    let summarized = json!({
        "type": "detect", "cam": "dogcam", "cam_title": "机器狗前置",
        "judge_reason": "画面左侧和右侧各有一辆车，都停在划线车位内",
        "boxes": [{
            "label": "车停在停车位中", "conf": 0.9,
            "reason": "画面左侧车辆停在划线车位内"
        }]
    });
    let hits = take_hits(&summarized, 0.35, &mut HashSet::new());
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].reason, "画面左侧和右侧各有一辆车，都停在划线车位内");

    // 板端 plan_hit 的 judge_reason → ai_alert.reason（注意不能拿窗口结束原因 reason）
    let start = AiStart::from_value(&json!({
        "windowId": "AIW-2", "task": "fire", "taskCode": "TK-1", "pointIndex": 0,
        "planId": "TK-1", "checkType": "count", "expectCount": 2,
        "models": [{
            "task": "fire", "labels": ["trash_bin"], "conf": 0.35,
            "checkType": "count", "expectCount": 2, "actionIndex": 0
        }]
    }))
    .expect("构造 ai_start");
    let alert = count_alert(
        &json!({
            "type": "plan_hit", "count_alert": true,
            "expect_count": 2, "found_count": 1,
            "judge_reason": "画面中只看到 1 个垃圾桶，另一个被遮挡",
            "reason": "命中目标",
            "evidence": "/tmp/x.jpg"
        }),
        &start,
    )
    .expect("数量不一致应转 ai_alert");
    assert_eq!(alert["reason"], "画面中只看到 1 个垃圾桶，另一个被遮挡");
}

#[test]
fn label_notes_keep_500_chars_and_take_hits_skips_synthetic() {
    let long = "规则".repeat(220);
    let notes = parse_label_notes(Some(&json!({"Close_full": long})));
    assert_eq!(
        notes.get("Close_full").map(|s| s.chars().count()),
        Some(440)
    );

    let mut seen = HashSet::new();
    let ev = json!({
        "type": "detect", "cam": "cam0",
        "boxes": [{"label": "fire", "conf": 0.9, "synthetic": true}]
    });
    assert!(take_hits(&ev, 0.35, &mut seen).is_empty());
    let ev2 = json!({
        "type": "detect", "cam": "cam0",
        "boxes": [{"label": "fire", "conf": 0.9, "synthetic": true},
                  {"label": "smoke", "conf": 0.88}]
    });
    let hits = take_hits(&ev2, 0.35, &mut seen);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].label, "smoke");
}
