//! 航点 AI 识别的单元测试（纯函数为主）。

// 同一模块拆出来的几块共用一个词汇表（`Window` / `WindowConfig` / `Hit` …），
// 逐个列名只会在每次加类型时漏一个编译错误。
#[allow(clippy::wildcard_imports)]
use super::*;

#[test]
fn expect_count_parsing_is_lenient_but_never_zero() {
    // 编辑器写数字；历史数据 / 手改可能是字符串
    assert_eq!(parse_expect_count(Some(&json!(3))), Some(3));
    assert_eq!(parse_expect_count(Some(&json!("4"))), Some(4));
    assert_eq!(parse_expect_count(Some(&json!(" 5 "))), Some(5));
    // 留空 / 0 / 负数 / 非法 = 不核对数量
    assert_eq!(parse_expect_count(None), None);
    assert_eq!(parse_expect_count(Some(&Value::Null)), None);
    assert_eq!(parse_expect_count(Some(&json!(0))), None);
    assert_eq!(parse_expect_count(Some(&json!(-2))), None);
    assert_eq!(parse_expect_count(Some(&json!(""))), None);
    assert_eq!(parse_expect_count(Some(&json!("abc"))), None);
    // 上限防脏数据
    assert_eq!(parse_expect_count(Some(&json!(100000))), Some(999));

    // 动作里的字段名是 `expectCount`（与路线编辑器一致）
    let point = PointRow {
        name: "P1".to_string(),
        dwell: 5,
        actions: vec![json!({"type": "AI 识别", "expectCount": "2", "scene": "fire"})],
    };
    let action = point.find_ai_action().expect("应识别出 AI 动作");
    assert_eq!(action.expect_count, Some(2));
}

/// 识别用哪几路相机（多选）：路线动作优先，客户端上报兜底；两级都没有就
/// **不指定**（空 `Vec`）——板端用它自己当前那几路，平台不替它决定（见 `resolve_cameras`）。
#[test]
fn ai_cameras_are_only_used_when_someone_configured_them() {
    assert_eq!(
        resolve_cameras(
            &["cam2".to_string(), "cam3".to_string()],
            &["dogcam".to_string()]
        ),
        vec!["cam2".to_string(), "cam3".to_string()],
        "路线动作优先于客户端上报的板端默认（而且是多路）"
    );
    assert_eq!(
        resolve_cameras(&[], &["cam1".to_string()]),
        vec!["cam1".to_string()]
    );
    assert!(resolve_cameras(&[], &[]).is_empty());

    // 日志 / 状态里没指定相机写「板端默认」，不能写 dogcam（那会骗人）
    assert_eq!(cam_label(&[]), "板端默认");
    assert_eq!(
        cam_label(&["cam0".to_string(), "cam2".to_string()]),
        "cam0/cam2"
    );
}

/// 路线动作相机：新字段 `aiCameras` 数组优先（多选、去空白、去重、上限 5 路），
/// 老字段 `aiCamera` 字符串兜底（历史数据 / 老编辑器）。
#[test]
fn ai_cameras_are_parsed_from_the_action() {
    let point = PointRow {
        name: "P1".to_string(),
        dwell: 5,
        actions: vec![json!({
            "type": "AI 识别",
            "aiCameras": [" cam0 ", "cam0", "", "cam3"],
            "aiCamera": "cam1",
        })],
    };
    assert_eq!(
        point.find_ai_action().unwrap().ai_cameras,
        vec!["cam0".to_string(), "cam3".to_string()],
        "数组优先、去空白去重，不再看老字段"
    );

    // 老数据只有单选字段：按一路识别（历史行为不变）
    let legacy = PointRow {
        name: "P1".to_string(),
        dwell: 5,
        actions: vec![json!({"type": "AI 识别", "aiCamera": " cam3 "})],
    };
    assert_eq!(
        legacy.find_ai_action().unwrap().ai_cameras,
        vec!["cam3".to_string()]
    );

    let empty = PointRow {
        name: "P1".to_string(),
        dwell: 5,
        actions: vec![json!({"type": "AI 识别", "aiCamera": "  ", "aiCameras": []})],
    };
    assert!(empty.find_ai_action().unwrap().ai_cameras.is_empty());

    // 脏数据不能把帧率摊薄：超过 5 路按顺序截断
    let many = (0..8).map(|i| format!("c{i}")).collect::<Vec<_>>();
    assert_eq!(
        parse_cameras(Some(&json!(many)), None).len(),
        MAX_AI_CAMERAS
    );
}

#[test]
fn check_type_is_explicit_or_inferred() {
    // 显式字段优先：存在性任务即使写了数量也不判数量
    assert_eq!(normalize_check_type(Some("exist"), Some(5)), "exist");
    assert_eq!(normalize_check_type(Some("count"), None), "count");
    // 中文 / 别名（手改 route_data 时常见）
    assert_eq!(normalize_check_type(Some("数量"), None), "count");
    assert_eq!(
        normalize_check_type(Some("检测数量是否正确"), None),
        "count"
    );
    assert_eq!(normalize_check_type(Some("检测是否存在"), None), "exist");
    // 老数据只有 expectCount：给了数量就是数量任务
    assert_eq!(normalize_check_type(None, Some(3)), "count");
    assert_eq!(normalize_check_type(None, None), "exist");

    // 路线里的动作字段名是 `checkType`，与编辑器一致
    let point = PointRow {
        name: "P1".to_string(),
        dwell: 5,
        actions: vec![json!({"type": "AI 识别", "checkType": "exist", "expectCount": 9})],
    };
    let action = point.find_ai_action().expect("应识别出 AI 动作");
    assert_eq!(action.check_type, "exist");
}

#[test]
fn plan_hit_alerts_only_when_count_flagged() {
    // 命中且数量一致：不告警
    assert!(
        plan_hit_alert(&json!({
            "type": "plan_hit", "count_ok": true, "count_alert": false,
            "expect_count": 3, "found_count": 3
        }))
        .is_none()
    );
    // 普通检出帧不告警
    assert!(plan_hit_alert(&json!({"type": "detect", "boxes": []})).is_none());
    // 数量不一致：拿得到期望/实际/证据/**结论帧是哪一路拍的**
    let (expect, found, evidence, cam, cam_title, reason) = plan_hit_alert(&json!({
        "type": "plan_hit", "count_alert": true, "expect_count": 3,
        "found_count": 1, "evidence": "/x/y.jpg",
        "found_cam": "cam3", "found_cam_title": "左后",
        "judge_reason": "画面里只看到 1 个垃圾桶"
    }))
    .expect("数量不一致要告警");
    assert_eq!((expect, found), (3, 1));
    assert_eq!(evidence, "/x/y.jpg");
    assert_eq!((cam.as_str(), cam_title.as_str()), ("cam3", "左后"));
    assert_eq!(reason, "画面里只看到 1 个垃圾桶");
    assert_eq!(
        reason_note(&reason),
        "（判断原因：画面里只看到 1 个垃圾桶）"
    );
    assert_eq!(reason_note("  "), "");
    // 判断原因一句话总结所有检出：不限字数、换行压成一行（不截断后几处描述）
    let long_reason = format!(
        "画面左侧有一个垃圾桶，右侧有两个垃圾桶，{}",
        "很长的判断说明".repeat(40)
    );
    assert_eq!(
        reason_note(&long_reason),
        format!("（判断原因：{long_reason}）")
    );
    assert_eq!(
        reason_note("第一行描述左侧\n第二行描述右侧"),
        "（判断原因：第一行描述左侧 第二行描述右侧）"
    );
    // 相机标注拼进正文：` · 摄像头 左后(cam3)`；没有就空串（不出现空括号）
    assert_eq!(cam_note("cam3", "左后"), " · 摄像头 左后(cam3)");
    assert_eq!(cam_note("cam3", ""), " · 摄像头 cam3");
    assert_eq!(cam_note("cam3", "cam3"), " · 摄像头 cam3");
    assert_eq!(cam_note("", "左后"), "");
}

/// 数量**一致**的回执：只有「数量任务 + 动作里勾了 notifyWhenCountOk + 真的对上了」
/// 才返回；其它一律 None（一致且没勾就该安静，不一致走告警那条路）。
#[test]
fn count_ok_notice_needs_the_waypoint_switch_and_a_real_match() {
    let cfg = |check_type: &str, notify: bool| WindowConfig {
        device_code: "D1".to_string(),
        device_id: None,
        park_id: None,
        task_code: "TK-1".to_string(),
        task_name: "巡检".to_string(),
        point_index: 0,
        point_name: "P1".to_string(),
        scope: SCOPE_POINT,
        hint: String::new(),
        scene: None,
        labels: vec![],
        threshold_text: String::new(),
        expect_count: Some(3),
        check_type: check_type.to_string(),
        alert_on: ALERT_ON_PRESENT.to_string(),
        notify_when_ok: notify,
        cams: Vec::new(),
        leg_box_ratio_enabled: false,
        leg_min_box_ratio: DEFAULT_LEG_MIN_BOX_RATIO,
        leg_max_box_ratio: DEFAULT_LEG_MAX_BOX_RATIO,
        leg_near_zone: DEFAULT_LEG_NEAR_ZONE.to_string(),
        leg_near_fraction: DEFAULT_LEG_NEAR_FRACTION,
        leg_alert_interval_secs: DEFAULT_LEG_ALERT_INTERVAL_SECS,
        engine: "local".to_string(),
        cloud_model: None,
        label_notes: std::collections::BTreeMap::new(),
        secs: 20,
        dwell: 10,
        action_index: 0,
        actions: 1,
    };
    let hit = json!({
        "type": "plan_hit", "count_ok": true, "count_alert": false,
        "expect_count": 3, "found_count": 3, "evidence": "/x/y.jpg"
    });
    let (expect, found, evidence, cam, cam_title) =
        plan_hit_count_ok(&hit, &cfg("count", true)).expect("勾了开关且一致时应该发回执");
    assert_eq!((expect, found), (3, 3));
    assert_eq!(evidence, "/x/y.jpg");
    // 没有 `found_cam` 的老板端：空串，正文保持原样
    assert_eq!((cam.as_str(), cam_title.as_str()), ("", ""));
    // 没勾：默认安静（数量任务只报不一致）
    assert!(plan_hit_count_ok(&hit, &cfg("count", false)).is_none());
    // 存在性任务没有「数量一致」这种结论
    assert!(plan_hit_count_ok(&hit, &cfg("exist", true)).is_none());
    // 不一致：那是 `plan_hit_alert` 的事
    assert!(
        plan_hit_count_ok(
            &json!({"type": "plan_hit", "count_ok": false, "count_alert": true,
                     "expect_count": 3, "found_count": 2}),
            &cfg("count", true),
        )
        .is_none()
    );
}

#[test]
fn notify_when_ok_is_parsed_from_new_and_legacy_fields() {
    let point = PointRow {
        name: "P1".to_string(),
        dwell: 5,
        actions: vec![json!({
            "type": "AI 识别", "checkType": "count", "expectCount": 3,
            "notifyWhenOk": true
        })],
    };
    let action = point.find_ai_action().expect("应识别出 AI 动作");
    assert!(action.notify_when_ok, "编辑器写的 notifyWhenOk 要生效");

    // 老客户端 / 老路线只写 `notifyWhenCountOk`
    let legacy = PointRow {
        name: "P1".to_string(),
        dwell: 5,
        actions: vec![json!({
            "type": "AI 识别", "checkType": "count", "expectCount": 3,
            "notifyWhenCountOk": true
        })],
    };
    assert!(legacy.find_ai_action().unwrap().notify_when_ok);
    // 新字段显式 false 优先于旧字段
    let overridden = PointRow {
        name: "P1".to_string(),
        dwell: 5,
        actions: vec![json!({
            "type": "AI 识别", "checkType": "count", "expectCount": 3,
            "notifyWhenOk": false, "notifyWhenCountOk": true
        })],
    };
    assert!(!overridden.find_ai_action().unwrap().notify_when_ok);
    // 老数据没这个字段：默认关
    let plain = PointRow {
        name: "P1".to_string(),
        dwell: 5,
        actions: vec![json!({"type": "AI 识别", "checkType": "count", "expectCount": 3})],
    };
    assert!(!plain.find_ai_action().unwrap().notify_when_ok);
}

#[test]
fn alert_on_is_parsed_with_legacy_fallback() {
    // 新字段显式指定
    let point = PointRow {
        name: "P1".to_string(),
        dwell: 5,
        actions: vec![json!({
            "type": "AI 识别", "checkType": "exist", "alertOn": "missing"
        })],
    };
    assert_eq!(point.find_ai_action().unwrap().alert_on, ALERT_ON_MISSING);

    // 老字段 `alertWhenMissing` 映射为 missing（新语义：未检出才告警）
    let legacy = PointRow {
        name: "P1".to_string(),
        dwell: 5,
        actions: vec![json!({
            "type": "AI 识别", "checkType": "exist", "alertWhenMissing": true
        })],
    };
    assert_eq!(legacy.find_ai_action().unwrap().alert_on, ALERT_ON_MISSING);

    // 默认 / 显式 present / 中文别名
    assert_eq!(normalize_alert_on(None, false), ALERT_ON_PRESENT);
    assert_eq!(normalize_alert_on(Some("present"), false), ALERT_ON_PRESENT);
    assert_eq!(normalize_alert_on(Some("missing"), false), ALERT_ON_MISSING);
    assert_eq!(normalize_alert_on(Some("不存在"), false), ALERT_ON_MISSING);
    assert_eq!(normalize_alert_on(Some("未检出"), false), ALERT_ON_MISSING);
    // 新字段优先于旧字段
    assert_eq!(normalize_alert_on(Some("present"), true), ALERT_ON_PRESENT);
}

#[test]
fn point_ai_source_follows_config_and_deployment() {
    // 显式配置优先于部署形态
    assert_eq!(resolve_source("client", true), PointAiSource::Client);
    assert_eq!(resolve_source("server", false), PointAiSource::Server);
    // auto：服务端能直连板端（配了 ROBODOG_BACKPACK_URL）就自己调
    assert_eq!(resolve_source("auto", true), PointAiSource::Server);
    // auto + 正式环境（云上，连不到板端）→ 客户端代调
    assert_eq!(resolve_source("auto", false), PointAiSource::Client);
    // 未知值走 auto，不能悄悄变成 server（否则航点 AI 又会「配了却没告警」）
    assert_eq!(resolve_source("", false), PointAiSource::Client);
    assert_eq!(resolve_source("garbage", true), PointAiSource::Server);
}

#[test]
fn ai_action_is_recognized_and_others_are_not() {
    assert!(is_ai_action("AI 识别"));
    assert!(is_ai_action("ai detect"));
    assert!(is_ai_action("目标识别"));
    assert!(!is_ai_action("可见光拍照"));
    assert!(!is_ai_action("红外测温"));
    assert!(!is_ai_action("静默通行"));
}

#[test]
fn arrival_stages_are_the_patrol_point_events() {
    assert!(is_arrival_stage("patrol.point_arrived"));
    assert!(is_arrival_stage("patrol.waiting"));
    assert!(is_arrival_stage("navigation.goal_arrived"));
    assert!(!is_arrival_stage("patrol.navigating"));
    assert!(!is_arrival_stage("patrol.completed"));
}

#[test]
fn terminal_status_closes_window() {
    assert!(is_terminal_status("已完成"));
    assert!(is_terminal_status("异常"));
    assert!(is_terminal_status("已暂停"));
    assert!(!is_terminal_status("执行中"));
}

#[test]
fn window_follows_dwell_up_to_configured_max() {
    let max = DEFAULT_WINDOW_MAX_SECS;
    // dwell 0 → max(4)+8 = 12
    assert_eq!(window_secs(0, max), 12);
    assert_eq!(window_secs(6, max), 14);
    // 下限 4 s 的 dwell 已经给出 12 s，所以 2 s 的点也是 12 s（模型加载要 1~3 s）
    assert_eq!(window_secs(2, max), 12);
    // 长停留不再被截断：停 100 s 就识别 108 s（以前是 30 s）
    assert_eq!(window_secs(100, max), 108);
    // 停留顶格 300 s（路线单点上限）时，+8 s 的余量被配置上限吃掉，正好 300 s
    assert_eq!(window_secs(300, max), 300);
    // 上限可收紧（运维怕误报就压小），且不会低于下限
    assert_eq!(window_secs(100, 30), 30);
    assert_eq!(window_secs(100, 1), WINDOW_MIN_SECS);
}

#[test]
fn point_stages_keep_window_others_do_not() {
    for stage in [
        "patrol.point_arrived",
        "patrol.waiting",
        "patrol.photographing",
        "patrol.point_completed",
        "navigation.goal_arrived",
        // 导航模式到点后本体连发这两个（`lifecycle` 还是 running）：狗还站在点上做
        // `hold_at_point` 停留，窗口不能关（2026-12-02 `TK-1202-28`：点级 AI 只活了
        // 300ms 就被当成「已离开航点」，微信群只有航段检出）
        "navigation.settling",
        "navigation.succeeded",
    ] {
        assert!(is_point_stage(stage), "{stage} 是在航点上");
    }
    for stage in [
        "patrol.navigating",
        "patrol.returning",
        "patrol.returning_to_charge",
        "navigation.navigating",
        "mapping.running",
        "",
    ] {
        assert!(!is_point_stage(stage), "{stage} 已经离开航点");
    }
}

#[test]
fn conf_accepts_decimal_and_percent_only() {
    assert_eq!(parse_conf("置信度 > 0.85"), Some(0.85));
    assert_eq!(parse_conf("0.6"), Some(0.6));
    assert_eq!(parse_conf("> 85%"), Some(0.85));
    // 温度阈值不是置信度（没有 % 且 >1）
    assert_eq!(parse_conf("> 65℃ 生成告警"), None);
    assert_eq!(parse_conf("—"), None);
}

#[test]
fn sse_blocks_are_split_and_partial_stays() {
    let mut buffer = String::from(
        "data: {\"type\":\"detect\",\"boxes\":[{},{}]}\n\ndata: {\"type\":\"telemetry\"}\n\ndata: {\"partial\":",
    );
    let events = take_sse_events(&mut buffer);
    assert_eq!(events.len(), 2);
    assert!(events[0].contains("detect"));
    // 没收到空行的那半截留在缓冲里等下一块
    assert!(buffer.contains("partial"));
}

#[test]
fn detect_hit_needs_type_and_threshold() {
    let event = json!({
        "type": "detect",
        "cam": "cam3",
        "cam_title": "左后",
        "boxes": [
            {"zh": "烟", "conf": 0.4},
            {"zh": "火焰", "conf": 0.91}
        ]
    });
    // 第 3、4 项是「这一帧是哪一路拍的」：告警正文写「摄像头 左后(cam3)」
    assert_eq!(
        detect_hit(&event, 0.8),
        Some((
            "火焰".to_string(),
            0.91,
            "cam3".to_string(),
            "左后".to_string(),
            String::new()
        ))
    );
    assert_eq!(detect_hit(&event, 0.95), None);
    assert_eq!(detect_hit(&json!({"type": "telemetry"}), 0.1), None);
    // 顶层 judge_reason 是「一句话总结所有检出」，优先于只描述一处的逐框 reason
    let summarized = json!({
        "type": "detect", "cam": "cam3", "cam_title": "左后",
        "judge_reason": "画面左侧和右侧各有一个火焰，共 2 处",
        "boxes": [{
            "zh": "火焰", "conf": 0.91,
            "reason": "画面左侧有一处火焰"
        }]
    });
    assert_eq!(
        detect_hit(&summarized, 0.8),
        Some((
            "火焰".to_string(),
            0.91,
            "cam3".to_string(),
            "左后".to_string(),
            "画面左侧和右侧各有一个火焰，共 2 处".to_string()
        ))
    );
    // 老板端不带 cam：空串（正文不出现「摄像头」）
    assert_eq!(
        detect_hit(
            &json!({"type": "detect", "boxes": [{"zh": "火焰", "conf": 0.9}]}),
            0.8
        ),
        Some((
            "火焰".to_string(),
            0.9,
            String::new(),
            String::new(),
            String::new()
        ))
    );
}

#[test]
fn scene_falls_back_to_first_ready_task() {
    let tasks = json!({
        "tasks": [
            {"task": "fire", "name": "烟火检测", "conf": 0.4, "ok": true,
             "labels": [{"name": "smoke", "zh": "烟雾"}]},
            {"task": "meter", "name": "仪表读数", "conf": 0.6, "ok": true,
             "labels": [{"name": "gauge", "zh": "仪表"}]}
        ]
    });
    let scene = resolve_scene(Some(&tasks), "仪表读数", None).expect("scene");
    assert_eq!(scene.task, "meter");
    assert_eq!(scene.conf, 0.6);
    // 完全不匹配 → 退回第一个可用场景，而不是什么都不跑
    let scene = resolve_scene(Some(&tasks), "不存在的目标", None).expect("fallback");
    assert_eq!(scene.task, "fire");
    assert!(resolve_scene(None, "烟火", None).is_none());
}

#[test]
fn editor_scene_wins_over_keyword_matching() {
    let tasks = json!({
        "tasks": [
            {"task": "fire", "name": "烟火检测", "conf": 0.4, "ok": true,
             "labels": [{"name": "smoke", "zh": "烟雾"}, {"name": "flame", "zh": "火焰"}]},
            {"task": "meter", "name": "仪表读数", "conf": 0.6, "ok": true,
             "labels": [{"name": "gauge", "zh": "仪表"}]}
        ]
    });
    // 编辑器选的模型包优先，即使关键词能命中别的场景
    let scene = resolve_scene(Some(&tasks), "仪表", Some("fire")).expect("scene");
    assert_eq!(scene.task, "fire");
    // 选的模型包已被删除 / 改名：**不许**换成别的模型跑（以前退回关键词 → `meter`，
    // 现场看到的是「配的 fire、跑的 meter」）。交给 `missing_scene` 让调用方跳过 + 记账。
    assert!(resolve_scene(Some(&tasks), "仪表", Some("gone")).is_none());
    assert_eq!(
        missing_scene(Some(&tasks), Some("gone")).as_deref(),
        Some("gone")
    );
}

/// 模型包被删 / 改名后要能被认出来（路线编辑器与执行期都靠它提醒 / 跳过），
/// 而「读不到目录」必须当成「不知道」——否则没接背包的部署会把所有 AI 动作停掉。
#[test]
fn missing_scene_only_fires_when_the_catalog_says_so() {
    let tasks = json!({
        "tasks": [{"task": "fire", "name": "烟火检测", "ok": true, "labels": []}]
    });
    // 配了且在目录里（大小写 / 空白不影响）
    assert!(missing_scene(Some(&tasks), Some("fire")).is_none());
    assert!(missing_scene(Some(&tasks), Some(" FIRE ")).is_none());
    // 配了但不在目录里 → 就是它
    assert_eq!(
        missing_scene(Some(&tasks), Some("model_1207_trash_overflow")).as_deref(),
        Some("model_1207_trash_overflow")
    );
    // 没配场景（老数据靠 `param` 关键词）→ 不归它管
    assert!(missing_scene(Some(&tasks), None).is_none());
    assert!(missing_scene(Some(&tasks), Some("  ")).is_none());
    // 目录读不到 / 老客户端不带 → 不知道 ≠ 不存在
    assert!(missing_scene(None, Some("model_1207_trash_overflow")).is_none());
    assert!(missing_scene(Some(&json!({})), Some("model_1207_trash_overflow")).is_none());
}

#[test]
fn labels_are_filtered_to_the_resolved_scene() {
    let tasks = json!({
        "tasks": [{
            "task": "fire", "name": "烟火检测", "ok": true,
            "labels": [
                {"name": "smoke", "zh": "烟雾"},
                {"name": "flame", "zh": "火焰"},
                {"name": "person", "zh": "人员", "ignored": true}
            ]
        }]
    });
    // 不存在的 / 被板端标记 ignored 的类别都丢掉
    let labels = scene_labels(
        Some(&tasks),
        "fire",
        &[
            "flame".to_string(),
            "person".to_string(),
            "ghost".to_string(),
        ],
    );
    assert_eq!(labels, vec!["flame".to_string()]);
    // 一个都没勾 / 全部无效 → 空，调用方传 `labels: null`（该场景全部类别）
    assert!(scene_labels(Some(&tasks), "fire", &[]).is_empty());
    assert!(scene_labels(Some(&tasks), "fire", &["ghost".to_string()]).is_empty());
    assert!(scene_labels(Some(&tasks), "meter", &["flame".to_string()]).is_empty());
}

/// 云端 / 混合引擎允许手动输入板端模型包之外的标签（原样保留）；本地 RKNN 仍只认
/// 模型包自带的类别（`labels.txt` 固定，多出来的会被板端丢掉）。
#[test]
fn cloud_and_hybrid_keep_custom_labels_but_local_filters_them() {
    let tasks = json!({
        "tasks": [{
            "task": "fire", "name": "烟火检测", "ok": true,
            "labels": [
                {"name": "smoke", "zh": "烟雾"},
                {"name": "person", "zh": "人员", "ignored": true}
            ]
        }]
    });
    let wanted = vec![
        "smoke".to_string(),
        " 是否冒烟 ".to_string(),
        "person".to_string(),
        "Smoke".to_string(),
        " ".to_string(),
    ];
    assert_eq!(
        scene_labels_for_engine(Some(&tasks), "fire", &wanted, "local"),
        vec!["smoke".to_string()],
        "本地引擎：unknown/ignored 都丢，留目录写法"
    );
    for engine in ["cloud", "hybrid", "云端大模型"] {
        assert_eq!(
            scene_labels_for_engine(Some(&tasks), "fire", &wanted, engine),
            vec!["smoke".to_string(), "是否冒烟".to_string()],
            "{engine}：已知类别用目录写法、自定义标签保留并去重，ignored 仍跳过"
        );
    }
    // 目录读不到（老客户端不带 tasks）时云端仍保留用户输入的标签
    assert_eq!(
        scene_labels_for_engine(None, "fire", &[" 自定义类 ".to_string()], "cloud"),
        vec!["自定义类".to_string()]
    );
}

#[test]
fn point_reads_ai_action_from_route_data() {
    let point = PointRow {
        name: "配电柜".to_string(),
        dwell: 6,
        actions: vec![
            json!({"type": "可见光拍照", "param": "1080P"}),
            json!({"type": "AI 识别", "param": "烟火 / 人员", "threshold": "> 0.8"}),
        ],
    };
    let action = point.find_ai_action().expect("ai action");
    assert_eq!(action.hint, "烟火 / 人员");
    assert_eq!(parse_conf(&action.threshold), Some(0.8));
    assert!(action.scene.is_none());
    assert!(action.labels.is_empty());

    // 路线编辑器新写法：模型目录里选的场景 + 类别
    let structured = PointRow {
        name: "配电柜".to_string(),
        dwell: 6,
        actions: vec![json!({
            "type": "AI 识别",
            "param": "烟火检测 · 火焰 / 烟雾",
            "threshold": "置信度 ≥ 0.40",
            "scene": " fire ",
            "labels": ["flame", "smoke"]
        })],
    };
    let action = structured.find_ai_action().expect("ai action");
    assert_eq!(action.scene.as_deref(), Some("fire"));
    assert_eq!(
        action.labels,
        vec!["flame".to_string(), "smoke".to_string()]
    );
    assert_eq!(parse_conf(&action.threshold), Some(0.4));

    let plain = PointRow {
        name: "过道".to_string(),
        dwell: 0,
        actions: vec![json!({"type": "静默通行"})],
    };
    assert!(plain.find_ai_action().is_none());
}

/// 一个节点配多个「AI 识别」动作时，`PointRow` 按 `actions[]` 顺序取第 N 个。
///
/// 板端单模型，客户端是按顺序各开一窗的（`ai_point.actionIndex`）；平台必须能取到
/// **那一个**动作的 scene / checkType / expectCount，不能永远拿第一个。
#[test]
fn point_row_picks_the_nth_ai_action() {
    let point = PointRow {
        name: "新航点 1".to_string(),
        dwell: 10,
        actions: vec![
            json!({"type": "语音播报", "param": "巡检中"}),
            json!({"type": "AI 识别", "scene": "model_1204_trash_bin",
                   "labels": ["trash_bin"], "checkType": "count", "expectCount": 1}),
            json!({"type": "AI 识别", "scene": "model_1209_trash_overflow",
                   "labels": ["overflow"], "checkType": "exist", "alertWhenMissing": true}),
        ],
    };
    assert_eq!(point.ai_action_count(), 2, "播报不算 AI 动作");
    let first = point.ai_action_at(0).expect("第一个 AI 动作");
    assert_eq!(first.scene.as_deref(), Some("model_1204_trash_bin"));
    assert_eq!(first.check_type, "count");
    assert_eq!(first.expect_count, Some(1));
    let second = point.ai_action_at(1).expect("第二个 AI 动作");
    assert_eq!(second.scene.as_deref(), Some("model_1209_trash_overflow"));
    assert_eq!(second.check_type, "exist");
    assert_eq!(second.alert_on, ALERT_ON_MISSING);
    assert!(point.ai_action_at(2).is_none(), "只有两个 AI 动作");
    // 老调用方（客户端直连 / 单动作节点）拿到的还是第一个
    assert_eq!(
        point.find_ai_action().and_then(|action| action.scene),
        Some("model_1204_trash_bin".to_string())
    );
}

/// 告警去重键要带动作序号：同一个航点上两个模型的「未检出 / 数量不一致」不能互相顶掉。
///
/// 第一个动作**不加**前缀（历史键完全不变，老工单复用不受影响），
/// 而且 `evidence_cleanup` 只反解前三段，加了 `a2:` 也照样能认出存证目录。
#[test]
fn dedup_keys_keep_the_actions_apart() {
    let base = WindowConfig {
        device_code: "D1".to_string(),
        device_id: None,
        park_id: None,
        task_code: "TK-1".to_string(),
        task_name: "巡检".to_string(),
        point_index: 2,
        point_name: "P3".to_string(),
        scope: SCOPE_POINT,
        hint: String::new(),
        scene: None,
        labels: vec![],
        threshold_text: String::new(),
        expect_count: Some(1),
        check_type: "count".to_string(),
        alert_on: ALERT_ON_PRESENT.to_string(),
        notify_when_ok: false,
        cams: Vec::new(),
        leg_box_ratio_enabled: false,
        leg_min_box_ratio: DEFAULT_LEG_MIN_BOX_RATIO,
        leg_max_box_ratio: DEFAULT_LEG_MAX_BOX_RATIO,
        leg_near_zone: DEFAULT_LEG_NEAR_ZONE.to_string(),
        leg_near_fraction: DEFAULT_LEG_NEAR_FRACTION,
        leg_alert_interval_secs: DEFAULT_LEG_ALERT_INTERVAL_SECS,
        engine: "local".to_string(),
        cloud_model: None,
        label_notes: std::collections::BTreeMap::new(),
        secs: 13,
        dwell: 5,
        action_index: 0,
        actions: 2,
    };
    assert_eq!(ai_dedup_key(&base, "count"), "ai:D1:TK-1:2:count");

    let mut second = base.clone();
    second.action_index = 1;
    assert_eq!(ai_dedup_key(&second, "count"), "ai:D1:TK-1:2:a2:count");
    assert_eq!(
        ai_dedup_key(&second, "overflow"),
        "ai:D1:TK-1:2:a2:overflow"
    );
    assert_ne!(
        ai_dedup_key(&base, "count"),
        ai_dedup_key(&second, "count"),
        "两个动作的数量结论必须是两条告警"
    );

    // 航段的 scope 前缀 + 动作序号都在 `what` 之前：存证清理只取前三段，仍能反解
    let mut leg = second.clone();
    leg.scope = SCOPE_LEG;
    let key = ai_dedup_key(&leg, "missing");
    assert_eq!(key, "ai:D1:TK-1:2:leg:a2:missing");
    let target = crate::alert::notify::evidence_cleanup(Some(&key), None).expect("AI 键应能反解");
    assert_eq!(target.device_code, "D1");
    assert_eq!(target.plan_id, "TK-1");
    assert_eq!(target.point_index, 2);
}

/// 航段直连模式策略：画面上方 2/3 不报；进入下方 1/3 才报；按 10s 采集间隔上报。
#[test]
fn direct_leg_tracker_applies_near_box_and_interval_dedupe() {
    let mut cfg = WindowConfig {
        device_code: "D1".to_string(),
        device_id: None,
        park_id: None,
        task_code: "TK-1".to_string(),
        task_name: "巡检".to_string(),
        point_index: 1,
        point_name: "航段 2→3".to_string(),
        scope: SCOPE_LEG,
        hint: String::new(),
        scene: None,
        labels: vec![],
        threshold_text: String::new(),
        expect_count: None,
        check_type: "exist".to_string(),
        alert_on: ALERT_ON_PRESENT.to_string(),
        notify_when_ok: false,
        cams: Vec::new(),
        leg_box_ratio_enabled: false,
        leg_min_box_ratio: DEFAULT_LEG_MIN_BOX_RATIO,
        leg_max_box_ratio: DEFAULT_LEG_MAX_BOX_RATIO,
        leg_near_zone: DEFAULT_LEG_NEAR_ZONE.to_string(),
        leg_near_fraction: DEFAULT_LEG_NEAR_FRACTION,
        leg_alert_interval_secs: DEFAULT_LEG_ALERT_INTERVAL_SECS,
        engine: "local".to_string(),
        cloud_model: None,
        label_notes: std::collections::BTreeMap::new(),
        secs: 1800,
        dwell: 0,
        action_index: 0,
        actions: 1,
    };
    let frame = |ts: f64, x1: f64, y1: f64, x2: f64, y2: f64| {
        json!({
            "type": "detect", "cam": "cam3", "cam_title": "左后", "ts": ts,
            "frame_w": 1000.0, "frame_h": 1000.0,
            "boxes": [{"zh": "垃圾桶", "conf": 0.9,
                        "x1": x1, "y1": y1, "x2": x2, "y2": y2}]
        })
    };
    let mut tracker = DirectHitTracker::new(&cfg);
    // 画面上方 2/3（即使很大）跳过
    assert!(
        tracker
            .take(&frame(100.0, 100.0, 100.0, 500.0, 400.0), 0.35)
            .is_empty()
    );
    // 进入画面下方 1/3 先报
    let first = tracker.take(&frame(101.0, 100.0, 700.0, 350.0, 950.0), 0.35);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].label, "垃圾桶");
    // 10s 采集间隔内连续帧不重复
    for step in 1..=8 {
        let ts = 101.0 + step as f64;
        assert!(
            tracker
                .take(&frame(ts, 100.0, 700.0, 350.0, 950.0), 0.35)
                .is_empty()
        );
    }
    // 满 10s 再报
    let second = tracker.take(&frame(111.0, 100.0, 700.0, 350.0, 950.0), 0.35);
    assert_eq!(second.len(), 1, "满 10s 要再采集上报");
    // 紧跟着另一个近距目标被采集间隔压住
    assert!(
        tracker
            .take(&frame(115.0, 600.0, 700.0, 900.0, 950.0), 0.35)
            .is_empty()
    );
    // 间隔到了再报
    assert_eq!(
        tracker
            .take(&frame(121.0, 600.0, 700.0, 900.0, 950.0), 0.35)
            .len(),
        1
    );
    // 旧事件没坐标：不知道远近，不误杀；仍按间隔去重
    let mut legacy = DirectHitTracker::new(&cfg);
    let legacy_event = json!({
        "type": "detect", "cam": "dogcam", "ts": 1.0,
        "boxes": [{"zh": "垃圾桶", "conf": 0.9}]
    });
    assert_eq!(legacy.take(&legacy_event, 0.35).len(), 1);
    assert!(legacy.take(&legacy_event, 0.35).is_empty());
    // 间隔 0 = 不按时间抑制
    cfg.leg_alert_interval_secs = 0;
    let mut every = DirectHitTracker::new(&cfg);
    assert_eq!(
        every
            .take(&frame(1.0, 100.0, 700.0, 350.0, 950.0), 0.35)
            .len(),
        1
    );
    assert_eq!(
        every
            .take(&frame(1.5, 100.0, 700.0, 350.0, 950.0), 0.35)
            .len(),
        1
    );
}

/// 航段近距离方位可选：上 / 下 / 左 / 右各自只看对应 1/3 区域，其余方向不报。
#[test]
fn direct_leg_tracker_applies_near_zone_directions() {
    let base = WindowConfig {
        device_code: "D1".to_string(),
        device_id: None,
        park_id: None,
        task_code: "TK-1".to_string(),
        task_name: "巡检".to_string(),
        point_index: 1,
        point_name: "航段 2→3".to_string(),
        scope: SCOPE_LEG,
        hint: String::new(),
        scene: None,
        labels: vec![],
        threshold_text: String::new(),
        expect_count: None,
        check_type: "exist".to_string(),
        alert_on: ALERT_ON_PRESENT.to_string(),
        notify_when_ok: false,
        cams: Vec::new(),
        leg_box_ratio_enabled: false,
        leg_min_box_ratio: DEFAULT_LEG_MIN_BOX_RATIO,
        leg_max_box_ratio: DEFAULT_LEG_MAX_BOX_RATIO,
        leg_near_zone: DEFAULT_LEG_NEAR_ZONE.to_string(),
        leg_near_fraction: DEFAULT_LEG_NEAR_FRACTION,
        leg_alert_interval_secs: 0,
        engine: "local".to_string(),
        cloud_model: None,
        label_notes: std::collections::BTreeMap::new(),
        secs: 1800,
        dwell: 0,
        action_index: 0,
        actions: 1,
    };
    let frame = |x1: f64, y1: f64, x2: f64, y2: f64| {
        json!({
            "type": "detect", "cam": "cam3", "cam_title": "左后", "ts": 1.0,
            "frame_w": 1000.0, "frame_h": 1000.0,
            "boxes": [{"zh": "垃圾桶", "conf": 0.9,
                        "x1": x1, "y1": y1, "x2": x2, "y2": y2}]
        })
    };

    // 上方 1/3：顶边 y1 <= 1/3 报，其余不报
    let mut cfg = base.clone();
    cfg.leg_near_zone = "top".to_string();
    let mut top = DirectHitTracker::new(&cfg);
    assert_eq!(top.take(&frame(100.0, 50.0, 300.0, 250.0), 0.35).len(), 1);
    assert!(
        top.take(&frame(100.0, 500.0, 300.0, 900.0), 0.35)
            .is_empty()
    );

    // 左方 1/3：左边 x1 <= 1/3 报，其余不报
    let mut cfg = base.clone();
    cfg.leg_near_zone = "left".to_string();
    let mut left = DirectHitTracker::new(&cfg);
    assert_eq!(left.take(&frame(50.0, 100.0, 250.0, 300.0), 0.35).len(), 1);
    assert!(
        left.take(&frame(600.0, 100.0, 900.0, 300.0), 0.35)
            .is_empty()
    );

    // 右方 1/3：右边 x2 >= 2/3 报，其余不报
    let mut cfg = base.clone();
    cfg.leg_near_zone = "right".to_string();
    let mut right = DirectHitTracker::new(&cfg);
    assert_eq!(
        right.take(&frame(700.0, 100.0, 950.0, 300.0), 0.35).len(),
        1
    );
    assert!(
        right
            .take(&frame(100.0, 100.0, 500.0, 300.0), 0.35)
            .is_empty()
    );

    // 下方（默认）：底边 y2 >= 2/3 报，上方 2/3 不报
    let mut bottom = DirectHitTracker::new(&base);
    assert_eq!(
        bottom.take(&frame(100.0, 700.0, 350.0, 950.0), 0.35).len(),
        1
    );
    assert!(
        bottom
            .take(&frame(100.0, 100.0, 350.0, 400.0), 0.35)
            .is_empty()
    );

    // 自定义范围 50%：下方边界从 2/3 抬到 1/2（y2 >= 500 即报）
    let mut cfg = base.clone();
    cfg.leg_near_fraction = 0.5;
    let mut half = DirectHitTracker::new(&cfg);
    assert_eq!(half.take(&frame(100.0, 450.0, 350.0, 550.0), 0.35).len(), 1);
    assert!(
        half.take(&frame(100.0, 100.0, 350.0, 450.0), 0.35)
            .is_empty()
    );
}

/// 航段目标占比过滤：开关打开后按「画框面积 / 整帧面积」范围丢框；关 / 无坐标放行。
#[test]
fn direct_leg_tracker_applies_box_ratio_filter() {
    let base = WindowConfig {
        device_code: "D1".to_string(),
        device_id: None,
        park_id: None,
        task_code: "TK-1".to_string(),
        task_name: "巡检".to_string(),
        point_index: 1,
        point_name: "航段 2→3".to_string(),
        scope: SCOPE_LEG,
        hint: String::new(),
        scene: None,
        labels: vec![],
        threshold_text: String::new(),
        expect_count: None,
        check_type: "exist".to_string(),
        alert_on: ALERT_ON_PRESENT.to_string(),
        notify_when_ok: false,
        cams: Vec::new(),
        leg_box_ratio_enabled: false,
        leg_min_box_ratio: DEFAULT_LEG_MIN_BOX_RATIO,
        leg_max_box_ratio: DEFAULT_LEG_MAX_BOX_RATIO,
        leg_near_zone: DEFAULT_LEG_NEAR_ZONE.to_string(),
        leg_near_fraction: DEFAULT_LEG_NEAR_FRACTION,
        leg_alert_interval_secs: 0,
        engine: "local".to_string(),
        cloud_model: None,
        label_notes: std::collections::BTreeMap::new(),
        secs: 1800,
        dwell: 0,
        action_index: 0,
        actions: 1,
    };
    let frame = |x1: f64, y1: f64, x2: f64, y2: f64| {
        json!({
            "type": "detect", "cam": "cam3", "ts": 1.0,
            "frame_w": 1000.0, "frame_h": 1000.0,
            "boxes": [{"zh": "垃圾桶", "conf": 0.9,
                        "x1": x1, "y1": y1, "x2": x2, "y2": y2}]
        })
    };
    // 开关关：小框 / 大框都放行（老行为不变）
    let mut off = DirectHitTracker::new(&base);
    assert_eq!(off.take(&frame(100.0, 700.0, 150.0, 750.0), 0.35).len(), 1);
    assert_eq!(off.take(&frame(100.0, 600.0, 700.0, 1000.0), 0.35).len(), 1);

    let mut cfg = base.clone();
    cfg.leg_box_ratio_enabled = true;
    cfg.leg_min_box_ratio = 0.02;
    cfg.leg_max_box_ratio = 0.10;
    let mut on = DirectHitTracker::new(&cfg);
    // 太小（1% < 2%）不报
    assert!(on.take(&frame(100.0, 700.0, 200.0, 800.0), 0.35).is_empty());
    // 范围内（4%）报
    assert_eq!(on.take(&frame(100.0, 700.0, 300.0, 900.0), 0.35).len(), 1);
    // 太大（24% > 10%）不报
    assert!(on.take(&frame(100.0, 600.0, 700.0, 1000.0), 0.35).is_empty());
    // 无坐标事件放行（未知 ≠ 没有）
    let legacy_event = json!({
        "type": "detect", "cam": "dogcam", "ts": 1.0,
        "boxes": [{"zh": "垃圾桶", "conf": 0.9}]
    });
    assert_eq!(on.take(&legacy_event, 0.35).len(), 1);
}

#[test]
fn ai_engine_parses_and_defaults_to_local() {    assert_eq!(normalize_engine(Some("cloud")), "cloud");
    assert_eq!(normalize_engine(Some(" 云端大模型 ")), "cloud");
    assert_eq!(normalize_engine(Some("local")), "local");
    assert_eq!(normalize_engine(Some("hybrid")), "hybrid");
    assert_eq!(normalize_engine(Some("本地+云端确认")), "hybrid");
    assert_eq!(normalize_engine(Some("混合引擎")), "hybrid");
    assert_eq!(normalize_engine(None), "local");
    assert_eq!(normalize_engine(Some("unknown")), "local");
    let point = PointRow {
        name: "P1".to_string(),
        dwell: 5,
        actions: vec![json!({"type": "AI 识别", "scene": "fire", "aiEngine": "cloud"})],
    };
    assert_eq!(point.find_ai_action().unwrap().ai_engine, "cloud");
    let hybrid = PointRow {
        name: "P1".to_string(),
        dwell: 5,
        actions: vec![json!({"type": "AI 识别", "scene": "fire", "aiEngine": "hybrid"})],
    };
    assert_eq!(hybrid.find_ai_action().unwrap().ai_engine, "hybrid");
    let legacy = PointRow {
        name: "P1".to_string(),
        dwell: 5,
        actions: vec![json!({"type": "AI 识别", "scene": "fire"})],
    };
    assert_eq!(legacy.find_ai_action().unwrap().ai_engine, "local");
    // 云端模型名：新字段 `aiCloudModel` 优先，老别名 `cloudModel` / `model` 也认
    assert_eq!(
        normalize_cloud_model(Some(" deepseek-v4.1-flash-1214 ")),
        Some("deepseek-v4.1-flash-1214".to_string())
    );
    assert_eq!(normalize_cloud_model(Some("  ")), None);
    let cloud_model = PointRow {
        name: "P1".to_string(),
        dwell: 5,
        actions: vec![json!({"type": "AI 识别", "scene": "fire",
                             "aiEngine": "cloud",
                             "aiCloudModel": "deepseek-v4.1-flash-1214"})],
    };
    assert_eq!(
        cloud_model
            .find_ai_action()
            .unwrap()
            .ai_cloud_model
            .as_deref(),
        Some("deepseek-v4.1-flash-1214")
    );
    let aliased = PointRow {
        name: "P1".to_string(),
        dwell: 5,
        actions: vec![json!({"type": "AI 识别", "scene": "fire", "model": "qwen3.8-omni-flash"})],
    };
    assert_eq!(
        aliased.find_ai_action().unwrap().ai_cloud_model.as_deref(),
        Some("qwen3.8-omni-flash")
    );
}

#[test]
fn leg_policy_fields_parse_with_defaults_and_clamps() {
    assert!((parse_leg_min_box_ratio(None) - DEFAULT_LEG_MIN_BOX_RATIO).abs() < 1e-9);
    assert!((parse_leg_min_box_ratio(Some(&json!("0.05"))) - 0.05).abs() < 1e-9);
    assert_eq!(parse_leg_min_box_ratio(Some(&json!(5.0))), 0.95);
    assert_eq!(parse_leg_min_box_ratio(Some(&json!(-1))), 0.0);
    assert_eq!(
        parse_leg_alert_interval(None),
        DEFAULT_LEG_ALERT_INTERVAL_SECS
    );
    assert_eq!(DEFAULT_LEG_ALERT_INTERVAL_SECS, 10);
    assert_eq!(parse_leg_alert_interval(Some(&json!("30"))), 30);
    assert_eq!(parse_leg_alert_interval(Some(&json!(99999))), 3600);
    assert_eq!(parse_leg_alert_interval(Some(&json!(0))), 0);
    // 航段近距离判定方位：缺省 / 未知回落下方 1/3，四种方位 + 中文别名
    assert_eq!(parse_leg_near_zone(None), "bottom");
    assert_eq!(parse_leg_near_zone(Some(&json!("unknown"))), "bottom");
    assert_eq!(parse_leg_near_zone(Some(&json!("top"))), "top");
    assert_eq!(parse_leg_near_zone(Some(&json!("left"))), "left");
    assert_eq!(parse_leg_near_zone(Some(&json!("right"))), "right");
    assert_eq!(parse_leg_near_zone(Some(&json!("下方"))), "bottom");
    assert_eq!(parse_leg_near_zone(Some(&json!("上方"))), "top");
    assert_eq!(parse_leg_near_zone(Some(&json!("左方"))), "left");
    assert_eq!(parse_leg_near_zone(Some(&json!("右方"))), "right");
    // 航段近距离范围：缺省 1/3，5%~95% 钳制，字符串数字也认
    assert!((parse_leg_near_fraction(None) - DEFAULT_LEG_NEAR_FRACTION).abs() < 1e-9);
    assert!((parse_leg_near_fraction(Some(&json!("0.5"))) - 0.5).abs() < 1e-9);
    assert!((parse_leg_near_fraction(Some(&json!(0.0))) - LEG_NEAR_FRACTION_MIN).abs() < 1e-9);
    assert!((parse_leg_near_fraction(Some(&json!(5.0))) - LEG_NEAR_FRACTION_MAX).abs() < 1e-9);
    assert!(
        (parse_leg_near_fraction(Some(&json!("bad"))) - DEFAULT_LEG_NEAR_FRACTION).abs() < 1e-9
    );
    // 航段目标占比过滤：开关默认关；上限缺省 100%，5%~100% 钳制；min > max 自动互换
    assert!(!parse_leg_box_ratio_enabled(None));
    assert!(parse_leg_box_ratio_enabled(Some(&json!(true))));
    assert!(parse_leg_box_ratio_enabled(Some(&json!("1"))));
    assert!(!parse_leg_box_ratio_enabled(Some(&json!("off"))));
    assert!((parse_leg_max_box_ratio(None) - DEFAULT_LEG_MAX_BOX_RATIO).abs() < 1e-9);
    assert!((parse_leg_max_box_ratio(Some(&json!("0.4"))) - 0.4).abs() < 1e-9);
    assert_eq!(parse_leg_max_box_ratio(Some(&json!(0.0))), 0.0);
    assert_eq!(parse_leg_max_box_ratio(Some(&json!(5.0))), 1.0);
    let (lo, hi) = normalize_leg_box_ratio_range(0.5, 0.1);
    assert!((lo - 0.1).abs() < 1e-9 && (hi - 0.5).abs() < 1e-9);
    // 动作字段解析：开关 + 上限，min > max 自动互换
    let ratio_row = PointRow {
        name: "P1".to_string(),
        dwell: 5,
        actions: vec![json!({"type": "AI 识别", "aiLegBoxRatioEnabled": true,
                             "aiLegMinBoxRatio": 0.5, "aiLegMaxBoxRatio": 0.2})],
    };
    let ratio_action = ratio_row.find_ai_action().unwrap();
    assert!(ratio_action.leg_box_ratio_enabled);
    assert!((ratio_action.leg_min_box_ratio - 0.2).abs() < 1e-9);
    assert!((ratio_action.leg_max_box_ratio - 0.5).abs() < 1e-9);
}

#[test]
fn label_notes_allow_500_chars_and_synthetic_boxes_never_alert() {
    let long_note = "规则".repeat(220); // 440 字 > 160，< 500
    let parsed = super::parse::parse_label_notes(Some(&json!({"Close_full": long_note})));
    assert_eq!(
        parsed.get("Close_full").map(|s| s.chars().count()),
        Some(440)
    );
    let too_long = "规".repeat(600);
    let capped = super::parse::parse_label_notes(Some(&json!({"a": too_long})));
    assert_eq!(capped.get("a").map(|s| s.chars().count()), Some(500));

    // 无坐标占位框（云端只回 counts 时生成）在直连解析与航段 HitTracker 中都不触发告警
    let synthetic_ev = json!({
        "type": "detect", "cam": "cam0",
        "boxes": [{"label": "fire", "zh": "火焰", "conf": 0.9, "synthetic": true}]
    });
    assert!(super::parse::detect_hit(&synthetic_ev, 0.35).is_none());
    let real_ev = json!({
        "type": "detect", "cam": "cam0",
        "boxes": [{"label": "fire", "zh": "火焰", "conf": 0.9, "synthetic": true},
                  {"label": "smoke", "zh": "烟雾", "conf": 0.88, "x1": 1, "y1": 1, "x2": 20, "y2": 20}]
    });
    assert_eq!(
        super::parse::detect_hit(&real_ev, 0.35).map(|(_, conf, _, _, _)| conf),
        Some(0.88)
    );
}
