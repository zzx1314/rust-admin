//! 证据图：按类别取自己的那张、迟到落盘 / 窗口收尾补发、以及老板端（无 `evidence_by_label`）回退整帧。

use super::super::*;
use super::support::*;

/// 检出告警要证据图：板端命中帧落在 `detect_jobs/<计划>/pt<航点>/`，
/// 客户端自己扫目录取出最新一张，随 `ai_detect` 上报路径 + base64。
///
/// 用**存在性任务**（`checkType=exist`）跑：现场「灭火器在不在」这类航点就是它，
/// 与数量任务共用同一条 `ai_detect`，图不能只挂在数量告警上。
#[tokio::test]
async fn hit_alert_carries_the_board_evidence_frame() {
    let root = std::env::temp_dir().join(format!(
        "robodog-jobs-hit-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    let point_dir = root.join("TK-1").join("pt0");
    std::fs::create_dir_all(&point_dir).expect("建存证目录失败");
    let frame = point_dir.join("dogcam_1.jpg");
    let bytes = [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
    std::fs::write(&frame, bytes).expect("写命中帧失败");

    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent(calls).await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    // 存在性任务（checkType=exist）也要图：现场配的灭火器巡检就是这一类
    ai.start(&tx, exist_start_payload()).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(5)).await;
    let _ = std::fs::remove_dir_all(&root);

    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(detects.len(), 1, "{messages:?}");
    let evidence = detects[0]["evidence"].as_str().unwrap_or_default();
    assert!(
        evidence.ends_with("TK-1/pt0/dogcam_1.jpg"),
        "检出要带命中帧路径: {}",
        detects[0]
    );
    let encoded = detects[0]["evidenceImage"]
        .as_str()
        .expect("检出要带证据图字节");
    use base64::Engine as _;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .expect("证据图应是合法 base64");
    assert_eq!(decoded, bytes, "发出去的必须是命中帧原图字节");
}

/// 一个航点同时检出两类目标：板端按类别各写一张（`plan_hit.evidence_by_label`），
/// 客户端让每条 `ai_detect` 带自己那一类的图，而不是两条告警共用整帧那张。
///
/// 2026-11-30 现场 AL-1673 / AL-1674：同一航点「检出 car」和「检出 trash_bin」
/// 两条企业微信消息内容不一样，图却是同一张（整帧图只有一类的框）。
#[tokio::test]
async fn each_detect_uses_its_own_label_evidence_frame() {
    let root = temp_jobs_dir("labels");
    let point_dir = root.join("TK-1").join("pt0");
    let labels_dir = point_dir.join("labels");
    std::fs::create_dir_all(&labels_dir).expect("建存证目录失败");
    let overall = point_dir.join("dogcam_20261130_093637.jpg");
    let car = labels_dir.join("car_20261130_093637.jpg");
    let trash = labels_dir.join("trash_bin_20261130_093637.jpg");
    let car_bytes = [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x11];
    let trash_bytes = [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x12];

    // 板端的真实顺序：命中帧先落盘，`plan_hit` 随后才发。先写盘会让客户端在
    // 「检出那一刻扫盘」就拿到图，测不到「挂起 → 按类别补图」这条主路径。
    let writer = (overall.clone(), car.clone(), trash.clone());
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = std::fs::write(&writer.0, [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x10]);
        let _ = std::fs::write(&writer.1, car_bytes);
        let _ = std::fs::write(&writer.2, trash_bytes);
    });

    let head = format!(
        "data: {}\n\ndata: {}\n\n",
        detect_event("car", 0.81),
        detect_event("trash_bin", 0.69),
    );
    let hit = format!(
        "data: {}\n\n",
        json!({
            "type": "plan_hit",
            "plan_id": "TK-1",
            "point_index": 0,
            "found": true,
            "found_count": 2,
            "count_alert": false,
            "evidence": overall.to_string_lossy().to_string(),
            "evidence_by_label": {
                "car": car.to_string_lossy().to_string(),
                "trash_bin": trash.to_string_lossy().to_string(),
            },
        })
    );
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent_with(calls, head, Some((Duration::from_millis(400), hit)), None).await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    ai.start(&tx, exist_start_payload()).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(5)).await;
    let _ = std::fs::remove_dir_all(&root);

    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(detects.len(), 2, "两个类别各报一条检出: {messages:?}");
    let find = |label: &str| {
        detects
            .iter()
            .find(|payload| payload["label"] == label)
            .unwrap_or_else(|| panic!("缺 {label} 的检出: {messages:?}"))
    };
    let car_payload = find("car");
    let trash_payload = find("trash_bin");
    assert_eq!(
        car_payload["evidence"].as_str().unwrap_or_default(),
        car.to_string_lossy(),
        "car 要带自己那张图: {car_payload}"
    );
    assert_eq!(
        trash_payload["evidence"].as_str().unwrap_or_default(),
        trash.to_string_lossy(),
        "trash_bin 要带自己那张图: {trash_payload}"
    );
    use base64::Engine as _;
    let decode = |payload: &Value| {
        let encoded = payload["evidenceImage"]
            .as_str()
            .unwrap_or_else(|| panic!("检出要带证据图字节: {payload}"));
        base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .expect("证据图应是合法 base64")
    };
    assert_eq!(decode(car_payload), car_bytes, "car 的图不能是别的类别那张");
    assert_eq!(decode(trash_payload), trash_bytes);
}

/// 航段窗口里第二类命中：板端 `_plan_write` **一个窗口只写一次**整帧图（`plan_hit`
/// 的 `counts` 只有第一类），航段窗口却能开几十分钟——后面那类（垃圾桶）是在窗口
/// 中间才落自己的 `labels/trash_bin_*.jpg`，随后每帧 `detect` 事件带着
/// `evidence_by_label` 下发（`detect.py` 的 `plan["evidence_paths"]`）。
///
/// 2026-12-03 现场 AL-1715 / AL-1716（导航模式 航段 1→2）：先检出
/// `fire_extinguisher`（0.81），3s 后检出 `trash_bin`（0.79），两条企业微信的图一样。
#[tokio::test]
async fn later_label_in_a_leg_window_uses_its_own_frame() {
    let root = temp_jobs_dir("labels-leg");
    let point_dir = root.join("TK-1").join("pt0");
    let labels_dir = point_dir.join("labels");
    std::fs::create_dir_all(&labels_dir).expect("建存证目录失败");
    let overall = point_dir.join("dogcam_20261203_110125.jpg");
    let trash = labels_dir.join("trash_bin_20261203_110131.jpg");
    let trash_bytes = [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x13];
    std::fs::write(&overall, [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x10]).expect("写整帧图失败");
    std::fs::write(&trash, trash_bytes).expect("写垃圾桶证据图失败");

    // 第一段：灭火器检出 + 板端结论（整帧图上只有灭火器的框，`counts` 也只记它）
    let head = format!(
        "data: {}\n\ndata: {}\n\n",
        detect_event("fire_extinguisher", 0.81),
        json!({
            "type": "plan_hit",
            "plan_id": "TK-1",
            "point_index": 0,
            "found": true,
            "found_count": 1,
            "counts": {"fire_extinguisher": 1},
            "count_alert": false,
            "evidence": overall.to_string_lossy().to_string(),
        }),
    );
    // 第二段：几十秒后另一类命中，这一帧的 detect 事件带上按类别存的图
    let tail = format!(
        "data: {}\n\n",
        json!({
            "type": "detect",
            "cam": "cam3",
            "cam_title": "左后",
            "task": "firextinguisher",
            "boxes": [{"label": "trash_bin", "zh": "垃圾桶", "conf": 0.79}],
            "evidence_by_label": {"trash_bin": trash.to_string_lossy().to_string()},
        })
    );
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent_with(calls, head, Some((Duration::from_millis(400), tail)), None).await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    ai.start(&tx, exist_start_payload_secs(2)).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(6)).await;
    let _ = std::fs::remove_dir_all(&root);

    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(detects.len(), 2, "两个类别各报一条检出: {messages:?}");
    let find = |label: &str| {
        detects
            .iter()
            .find(|payload| payload["label"] == label)
            .unwrap_or_else(|| panic!("缺 {label} 的检出: {messages:?}"))
    };
    assert_eq!(
        find("fire_extinguisher")["evidence"]
            .as_str()
            .unwrap_or_default(),
        overall.to_string_lossy(),
        "灭火器带整帧图（那张图上就是它的框）: {messages:?}"
    );
    let trash_payload = find("trash_bin");
    assert_eq!(
        trash_payload["evidence"].as_str().unwrap_or_default(),
        trash.to_string_lossy(),
        "垃圾桶要带自己那张图，不能是灭火器那张: {trash_payload}"
    );
    // 告警里要能看出是哪一路相机识别的（现场按它去回看那一路画面）
    assert_eq!(trash_payload["cam"], "cam3", "{trash_payload}");
    assert_eq!(trash_payload["camTitle"], "左后", "{trash_payload}");
    use base64::Engine as _;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(trash_payload["evidenceImage"].as_str().expect("要带图字节"))
        .expect("证据图应是合法 base64");
    assert_eq!(decoded, trash_bytes, "发出去的必须是垃圾桶那张原图");
}

/// 老板端（没有按类别存证）：航段窗口里第二类命中**不能**拿第一类的整帧图顶替。
///
/// 那张图上画的是另一个类别、甚至可能是几十秒前另一个地方的画面——比「没图」更
/// 误导人（看告警的人会以为垃圾桶就在那儿）。宁可只发卡片，等升级板端。
#[tokio::test]
async fn later_label_without_its_own_frame_is_not_given_the_first_one() {
    let root = temp_jobs_dir("labels-leg-old-board");
    let point_dir = root.join("TK-1").join("pt0");
    std::fs::create_dir_all(&point_dir).expect("建存证目录失败");
    let overall = point_dir.join("dogcam_20261203_110125.jpg");
    std::fs::write(&overall, [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x10]).expect("写整帧图失败");

    let head = format!(
        "data: {}\n\ndata: {}\n\n",
        detect_event("fire_extinguisher", 0.81),
        json!({
            "type": "plan_hit",
            "plan_id": "TK-1",
            "point_index": 0,
            "found": true,
            "found_count": 1,
            "counts": {"fire_extinguisher": 1},
            "count_alert": false,
            "evidence": overall.to_string_lossy().to_string(),
        }),
    );
    let tail = format!("data: {}\n\n", detect_event("trash_bin", 0.79));
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent_with(calls, head, Some((Duration::from_millis(400), tail)), None).await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    ai.start(&tx, exist_start_payload_secs(2)).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(6)).await;
    let _ = std::fs::remove_dir_all(&root);

    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(detects.len(), 2, "两个类别各报一条检出: {messages:?}");
    let fire = detects
        .iter()
        .find(|payload| payload["label"] == "fire_extinguisher")
        .expect("缺灭火器检出");
    assert!(
        fire["evidenceImage"].as_str().is_some(),
        "灭火器该带整帧图: {fire}"
    );
    let trash = detects
        .iter()
        .find(|payload| payload["label"] == "trash_bin")
        .unwrap_or_else(|| panic!("缺垃圾桶检出: {messages:?}"));
    assert!(
        trash["evidenceImage"].as_str().is_none(),
        "垃圾桶没有自己的图就只发卡片，不能拿灭火器那张: {trash}"
    );
}

/// 卡片已经发出去（当时没有图），后来才拿到这一类自己的图：**当场**补一条 `ai_evidence`，
/// 不等窗口收尾。
///
/// 为什么：航段窗口能开几十分钟，等到收尾才补图，群里就是「信息 …（几十秒）… 图片」；
/// 连发两条检出时还会变成「信息、信息、图片、图片」（2026-12-03 现场 AL-1717 / AL-1718，
/// 航段 2→3：卡片 11:03:25、图 11:03:43）。
#[tokio::test]
async fn late_label_frame_is_pushed_as_soon_as_it_lands() {
    let root = temp_jobs_dir("labels-late-push");
    let point_dir = root.join("TK-1").join("pt0");
    let labels_dir = point_dir.join("labels");
    std::fs::create_dir_all(&labels_dir).expect("建存证目录失败");
    let own = labels_dir.join("extinguisher_20261203_110325.jpg");
    let bytes = [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x21];
    std::fs::write(&own, bytes).expect("写按类别证据图失败");

    // 第一段：检出 + `plan_hit`，但整帧图读不到 → 卡片先发（没图），记事为「缺图」
    let head = format!(
        "data: {}\n\ndata: {}\n\n",
        detect_event("extinguisher", 0.92),
        json!({
            "type": "plan_hit",
            "plan_id": "TK-1",
            "point_index": 0,
            "found": true,
            "found_count": 1,
            "counts": {"extinguisher": 1},
            "count_alert": false,
            "evidence": "/nonexistent/board/detect_jobs/TK-1/pt0/dogcam_1.jpg",
        }),
    );
    // 第二段：窗口中间板端才把这一类自己的图写下来（挂在 detect 事件上）
    let tail = format!(
        "data: {}\n\n",
        json!({
            "type": "detect",
            "cam": "dogcam",
            "task": "firextinguisher",
            "boxes": [{"label": "extinguisher", "zh": "灭火器", "conf": 0.92}],
            "evidence_by_label": {"extinguisher": own.to_string_lossy().to_string()},
        })
    );
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent_with(calls, head, Some((Duration::from_millis(300), tail)), None).await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    ai.start(&tx, exist_start_payload_secs(5)).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(15)).await;
    let _ = std::fs::remove_dir_all(&root);

    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(detects.len(), 1, "只报一条检出: {messages:?}");
    assert!(
        detects[0]["evidenceImage"].as_str().is_none(),
        "这张卡片发的时候确实没有图: {}",
        detects[0]
    );
    let evidence: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_evidence")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(evidence.len(), 1, "图到了要单独补一条: {messages:?}");
    assert_eq!(
        evidence[0]["label"], "extinguisher",
        "补图要带类别（平台据此挂到对应那条告警）: {}",
        evidence[0]
    );
    let end = messages
        .iter()
        .position(|(kind, _)| kind == "ai_end")
        .expect("缺 ai_end");
    let pushed = messages
        .iter()
        .position(|(kind, _)| kind == "ai_evidence")
        .expect("缺 ai_evidence");
    assert!(
        pushed < end,
        "补图要在窗口内发出去（不能等收尾）: {messages:?}"
    );
    use base64::Engine as _;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(evidence[0]["evidenceImage"].as_str().expect("要带图字节"))
        .expect("证据图应是合法 base64");
    assert_eq!(decoded, bytes, "补出去的必须是这一类自己的图");
}

/// 老板端（没有 `plan_hit.evidence_by_label`）：退回整帧图，不能因为升级客户端就丢图。
#[tokio::test]
async fn old_board_without_label_evidence_falls_back_to_the_frame() {
    let root = temp_jobs_dir("labels-old");
    let point_dir = root.join("TK-1").join("pt0");
    std::fs::create_dir_all(&point_dir).expect("建存证目录失败");
    let overall = point_dir.join("dogcam_1.jpg");
    let bytes = [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
    std::fs::write(&overall, bytes).expect("写整帧图失败");

    let events = format!(
        "data: {}\n\ndata: {}\n\ndata: {}\n\n",
        detect_event("car", 0.81),
        detect_event("trash_bin", 0.69),
        json!({
            "type": "plan_hit",
            "plan_id": "TK-1",
            "point_index": 0,
            "found": true,
            "found_count": 2,
            "count_alert": false,
            "evidence": overall.to_string_lossy().to_string(),
        }),
    );
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent_with(calls, events, None, None).await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    ai.start(&tx, exist_start_payload()).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(5)).await;
    let _ = std::fs::remove_dir_all(&root);

    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(detects.len(), 2, "{messages:?}");
    for payload in &detects {
        assert!(
            payload["evidence"]
                .as_str()
                .unwrap_or_default()
                .ends_with("TK-1/pt0/dogcam_1.jpg"),
            "老板端也要带整帧图: {payload}"
        );
    }
}

/// 板端到窗口收尾才落盘（`plan_hit` 赶不上读事件流）：`finish` 按类别扫
/// `pt<n>/labels/` 补图，两条告警各带各的，而不是共用整帧那张。
#[tokio::test]
async fn late_evidence_is_filled_per_label_when_the_window_closes() {
    let root = temp_jobs_dir("labels-late");
    let point_dir = root.join("TK-1").join("pt0");
    let labels_dir = point_dir.join("labels");
    std::fs::create_dir_all(&labels_dir).expect("建存证目录失败");
    let car_bytes = [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x11];
    let trash_bytes = [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x12];
    // 板端到窗口收尾才 `_plan_flush` 落盘：窗口开起来时一张图都还没有，
    // 等一下再写（写早了会在「检出那一刻扫盘」就被拿到，测不到收尾补图那条路）。
    let writer = (
        point_dir.join("dogcam_1.jpg"),
        labels_dir.join("car_20261130_093637.jpg"),
        labels_dir.join("trash_bin_20261130_093637.jpg"),
    );
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let _ = std::fs::write(&writer.0, [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x10]);
        let _ = std::fs::write(&writer.1, car_bytes);
        let _ = std::fs::write(&writer.2, trash_bytes);
    });

    // 只有检出、没有 plan_hit：挂起的命中只能等窗口收尾时扫盘补图
    let events = format!(
        "data: {}\n\ndata: {}\n\n",
        detect_event("car", 0.81),
        detect_event("trash_bin", 0.69),
    );
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent_with(calls, events, None, None).await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    ai.start(&tx, exist_start_payload()).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(15)).await;
    let _ = std::fs::remove_dir_all(&root);

    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(detects.len(), 2, "{messages:?}");
    use base64::Engine as _;
    let decode = |label: &str| {
        let payload = detects
            .iter()
            .find(|payload| payload["label"] == label)
            .unwrap_or_else(|| panic!("缺 {label} 的检出: {messages:?}"));
        let encoded = payload["evidenceImage"]
            .as_str()
            .unwrap_or_else(|| panic!("收尾补图要带字节: {payload}"));
        base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .expect("证据图应是合法 base64")
    };
    assert_eq!(decode("car"), car_bytes, "car 要用自己那张图: {messages:?}");
    assert_eq!(decode("trash_bin"), trash_bytes);
}

/// 一帧检出的 SSE 事件（假 Agent 的事件流片段）
fn detect_event(label: &str, conf: f64) -> Value {
    json!({
        "type": "detect",
        "cam": "cam3",
        "cam_title": "左后",
        "task": "firextinguisher",
        "boxes": [{"label": label, "zh": label, "conf": conf}],
    })
}

/// 板端命中帧比 SSE `detect` 晚落盘（现场实测作业收尾时才写）：客户端要等它一会儿，
/// 而不是「那一刻没文件就不带图」。
#[tokio::test]
async fn evidence_frame_that_lands_late_is_still_picked_up() {
    let root = std::env::temp_dir().join(format!(
        "robodog-jobs-late-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    let point_dir = root.join("TK-1").join("pt0");
    std::fs::create_dir_all(&point_dir).expect("建存证目录失败");
    // 后台 600ms 后才写命中帧：早于/晚于第一个重试都要能等到
    let late = point_dir.join("dogcam_20261118_174010.jpg");
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(600)).await;
        std::fs::write(&late, [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x10]).expect("写命中帧失败");
    });

    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent(calls).await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    ai.start(&tx, exist_start_payload()).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(5)).await;
    let _ = std::fs::remove_dir_all(&root);

    let detect = messages
        .iter()
        .find(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .expect("应上报检出");
    assert!(
        detect["evidenceImage"].as_str().is_some(),
        "晚落盘的命中帧也要带上: {detect}"
    );
}

/// 现场事故回归（2026-11-18 18:54，任务 TK-1112-11 航点 1「新航点 2」）：
/// 板端 `_plan_frame` 要连采 3 帧命中才 `_plan_write` 落盘，现场那次命中帧比第一帧
/// 检出晚 **4.6s**；客户端以前命中后只等 2.4s 就上报，群里那条「检出 Broken trash can」
/// 只有卡片、没有图。现在命中先挂起、等 `plan_hit` 带 `evidence` 来（图在它之前已写好）
/// 再上报，晚几秒也能带上图。
#[tokio::test]
async fn evidence_landing_seconds_late_still_rides_with_the_alert() {
    let root = std::env::temp_dir().join(format!(
        "robodog-jobs-plan-hit-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    let point_dir = root.join("TK-1").join("pt0");
    std::fs::create_dir_all(&point_dir).expect("建存证目录失败");
    let frame = point_dir.join("dogcam_20261118_185453.jpg");
    // 板端先写图（18:54:53.7）再发 `plan_hit`（带 evidence）；这里 4s 落盘、4.2s 才来事件
    let writer = frame.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(4)).await;
        std::fs::write(&writer, [0xFF_u8, 0xD8, 0xFF, 0xE0, 0x00, 0x10]).expect("写命中帧失败");
    });
    let delayed = format!(
        concat!(
            "data: {{\"type\":\"plan_hit\",\"plan_id\":\"TK-1\",\"point_index\":0,",
            "\"found\":true,\"found_count\":1,\"count_alert\":false,",
            "\"evidence\":\"{}\"}}\n\n"
        ),
        frame.display()
    );

    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent_with(
        calls,
        DETECT_ONLY.to_string(),
        Some((Duration::from_secs(4), delayed)),
        None,
    )
    .await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    let started = tokio::time::Instant::now();
    ai.start(&tx, exist_start_payload_secs(30)).await;

    let mut detects = Vec::new();
    while detects.is_empty() {
        let msg = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("等检出超时")
            .expect("通道关闭");
        if msg.msg_type == "ai_detect" {
            detects.push(msg.payload);
        }
    }
    let waited = started.elapsed();
    ai.stop("测试结束").await;
    let _ = std::fs::remove_dir_all(&root);

    assert!(
        waited >= Duration::from_secs(3),
        "要等到板端落盘才上报（旧实现 2.4s 就放弃带图了）: {waited:?}"
    );
    assert!(
        detects[0]["evidenceImage"].as_str().is_some(),
        "晚几秒落盘的命中帧也要跟着告警发出去: {}",
        detects[0]
    );
    assert!(
        detects[0]["evidence"]
            .as_str()
            .unwrap_or_default()
            .ends_with("pt0/dogcam_20261118_185453.jpg"),
        "证据路径要用板端 `plan_hit.evidence`: {}",
        detects[0]
    );
}

/// 窗口结束前板端还在采样（没等到 `plan_hit`）：停识别会让板端 `_plan_flush`
/// 把采样中的命中画框存证，客户端要**先停再扫**，把图带上再发告警。
#[tokio::test]
async fn evidence_written_on_plan_flush_is_picked_up_at_window_end() {
    let root = std::env::temp_dir().join(format!(
        "robodog-jobs-flush-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    let frame = root
        .join("TK-1")
        .join("pt0")
        .join("dogcam_20261118_185500.jpg");

    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    // 停识别时才写图（=板端 `_plan_flush`），此前目录里什么都没有
    let agent = spawn_agent_with(calls, DETECT_ONLY.to_string(), None, Some(frame.clone())).await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    ai.start(&tx, exist_start_payload()).await;
    let messages = drain_until_end(&mut rx, Duration::from_secs(8)).await;
    let _ = std::fs::remove_dir_all(&root);

    let detects: Vec<&Value> = messages
        .iter()
        .filter(|(kind, _)| kind == "ai_detect")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(
        detects.len(),
        1,
        "挂起的检出不能丢（也不能重复发）: {messages:?}"
    );
    assert!(
        detects[0]["evidenceImage"].as_str().is_some(),
        "停识别后补扫到的命中帧要跟着告警发: {}",
        detects[0]
    );
    // 顺序：先停 Agent（板端才会 flush），再发检出，最后 ai_end
    let kinds: Vec<&str> = messages.iter().map(|(kind, _)| kind.as_str()).collect();
    let detect_at = kinds.iter().position(|kind| *kind == "ai_detect").unwrap();
    let end_at = kinds.iter().position(|kind| *kind == "ai_end").unwrap();
    assert!(detect_at < end_at, "检出要赶在 ai_end 之前上报: {kinds:?}");
}

/// 现场事故回归（2026-11-18 19:35，任务 TK-1112-11 航点 1「新航点 2」检出
/// `Trash over flow` 0.29）：板端整个窗口只命中 **1 帧**，采样（连采 3 帧命中）
/// 一直没跑完，`plan_hit` 要到窗口收尾 `_plan_flush` 才发。客户端 8s 兜底先把
/// 卡片发了（没图），停识别扫到图后**单独补一条 `ai_evidence`**——平台只补一张
/// 图，不重发卡片（群里不会出现两条告警）。
#[tokio::test]
async fn card_sent_without_image_is_followed_by_ai_evidence() {
    let root = std::env::temp_dir().join(format!(
        "robodog-jobs-follow-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    // 目录先建好，图要等停识别（板端 `_plan_flush`）时才写
    let point_dir = root.join("TK-1").join("pt0");
    std::fs::create_dir_all(&point_dir).expect("建存证目录失败");
    let frame = point_dir.join("dogcam_20261118_193557.jpg");

    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let agent = spawn_agent_with(calls, DETECT_ONLY.to_string(), None, Some(frame.clone())).await;
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        agent,
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    ai.start(&tx, exist_start_payload_secs(60)).await;

    // ① 等 8s 兜底：卡片先发出去，这时还没有图
    let detect = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            match rx.recv().await {
                Some(msg) if msg.msg_type == "ai_detect" => return msg.payload,
                Some(_) => continue,
                None => panic!("通道关闭"),
            }
        }
    })
    .await
    .expect("等兜底上报告警超时");
    assert!(
        detect["evidenceImage"].as_str().is_none(),
        "兜底那条本来就没有图: {detect}"
    );

    // ② 窗口收尾：停识别 → 板端 flush 写出图 → 补 ai_evidence
    ai.stop("测试结束").await;
    let rest = drain_until_end(&mut rx, Duration::from_secs(8)).await;
    let _ = std::fs::remove_dir_all(&root);

    let evidence: Vec<&Value> = rest
        .iter()
        .filter(|(kind, _)| kind == "ai_evidence")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(evidence.len(), 1, "补发一条图就够: {rest:?}");
    assert!(
        evidence[0]["evidenceImage"].as_str().is_some(),
        "补发必须带图字节: {}",
        evidence[0]
    );
    assert_eq!(evidence[0]["windowId"], "AIW-1-0-2");
    assert_eq!(evidence[0]["planId"], "TK-1");
    // 带上是哪一类的：一个窗口里两类告警都先发卡片时，平台靠它把图挂到对应那条
    assert_eq!(
        evidence[0]["label"], "extinguisher",
        "补图要带类别: {}",
        evidence[0]
    );
    assert!(
        !rest.iter().any(|(kind, _)| kind == "ai_detect"),
        "补图不能重复发卡片: {rest:?}"
    );
}
