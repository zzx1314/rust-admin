//! 存证清理：推完图即删（`ai_cleanup`）、终态删整个计划目录（`finish_plan`）、
//! 启动兜底 `sweep_stale_plans`，以及 `keep_evidence` 总闸。

use super::super::*;
use super::support::*;

/// 平台把证据图推进企业微信群 → 删掉板端这一轮的存证（画框 JPG + `result.json`）。
///
/// 只删「这个计划的这个航点」：同一计划别的航点还在跑；整个计划目录空了才顺手删掉。
#[tokio::test]
async fn ai_cleanup_removes_the_point_dir_after_the_image_is_pushed() {
    let root = temp_jobs_dir("cleanup");
    let pt0 = root.join("TK-1").join("pt0");
    let pt1 = root.join("TK-1").join("pt1");
    for dir in [&pt0, &pt1] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("dogcam_1.jpg"), [0xFF_u8, 0xD8, 0xFF]).unwrap();
        std::fs::write(dir.join("result.json"), b"{}").unwrap();
    }
    let ai = AiPatrol::with_jobs_dir(
        "http://127.0.0.1:9",
        true,
        Some(root.to_string_lossy().to_string()),
    );

    ai.cleanup_evidence("TK-1", 0, "单测").await;
    assert!(!pt0.exists(), "命中的那个航点存证要删干净");
    assert!(pt1.exists(), "同一计划的其它航点不能动");
    assert!(root.join("TK-1").exists(), "计划目录还有 pt1，不能删");

    ai.cleanup_evidence("TK-1", 1, "单测").await;
    assert!(!pt1.exists());
    assert!(
        !root.join("TK-1").exists(),
        "计划目录空了就一起删，别在 detect_jobs 下留空壳"
    );
    assert!(root.exists(), "存证根本身不能动");

    let _ = std::fs::remove_dir_all(&root);
}

/// 窗口还开着时不能当场删：板端可能还在写图，客户端收尾还要扫目录补图（`ai_evidence`）。
/// 先记账，收尾（[`AiPatrol::finish`]）后再删。
#[tokio::test]
async fn ai_cleanup_while_the_window_is_open_is_deferred() {
    let root = temp_jobs_dir("cleanup-defer");
    let pt0 = root.join("TK-1").join("pt0");
    std::fs::create_dir_all(&pt0).unwrap();
    std::fs::write(pt0.join("dogcam_1.jpg"), [0xFF_u8, 0xD8, 0xFF]).unwrap();
    let ai = AiPatrol::with_jobs_dir(
        "http://127.0.0.1:9",
        true,
        Some(root.to_string_lossy().to_string()),
    );
    *ai.window.lock().await = Some(Window {
        id: "AIW-1".to_string(),
        task_code: "TK-1".to_string(),
        plan_id: "TK-1".to_string(),
        point_index: 0,
        scope: AiScope::Point,
        cancel: Arc::new(Notify::new()),
        cancelled: Arc::new(AtomicBool::new(false)),
    });

    ai.cleanup_evidence("TK-1", 0, "单测").await;
    assert!(pt0.exists(), "窗口还开着就不能删（板端可能还在写图）");
    assert_eq!(
        ai.pending_cleanup.lock().await.clone(),
        vec![("TK-1".to_string(), 0)],
        "要记账，等收尾再删"
    );

    // 不是当前窗口的航点就可以当场删
    let pt2 = root.join("TK-1").join("pt2");
    std::fs::create_dir_all(&pt2).unwrap();
    ai.cleanup_evidence("TK-1", 2, "单测").await;
    assert!(!pt2.exists());

    let _ = std::fs::remove_dir_all(&root);
}

/// 删目录不可逆：平台下发的 `planId` 只认安全字符，路径穿越一律拒绝
#[test]
fn evidence_paths_refuse_unsafe_plan_ids() {
    let root = "/root/detect_jobs";
    assert_eq!(
        point_dir(root, "TK-1112-11", 3),
        Some(std::path::PathBuf::from("/root/detect_jobs/TK-1112-11/pt3"))
    );
    assert!(
        point_dir(root, "巡检计划-1", 0).is_some(),
        "汉字任务号要能用"
    );
    for bad in ["", "  ", "../etc", "a/b", "a\\b", "TK-1/../..", "TK:1"] {
        assert!(point_dir(root, bad, 0).is_none(), "{bad:?} 不能被拼进路径");
    }
    assert!(point_dir(root, "TK-1", -1).is_none(), "航点下标不能是负数");
}

/// 任务跑完：整个计划目录都删，包括**从没推过图**的航点（数量任务的检出不建单、
/// 一个都没命中的航点只留 `result.json`）—— 它们永远等不到 `ai_cleanup`。
#[tokio::test]
async fn finish_plan_removes_the_whole_plan_dir() {
    let root = temp_jobs_dir("plan-end");
    let pt0 = root.join("TK-1").join("pt0");
    let pt1 = root.join("TK-1").join("pt1");
    let other = root.join("TK-2").join("pt0");
    for dir in [&pt0, &pt1, &other] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("result.json"), b"{}").unwrap();
    }
    std::fs::write(pt0.join("dogcam_1.jpg"), [0xFF_u8, 0xD8, 0xFF]).unwrap();
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        "http://127.0.0.1:9",
        true,
        Some(root.to_string_lossy().to_string()),
    ));

    ai.finish_plan("TK-1", "单测").await;
    assert!(!root.join("TK-1").exists(), "整个计划目录要删干净");
    assert!(other.exists(), "别的计划不能动");
    assert!(root.exists(), "存证根本身不能动");
    assert!(
        ai.ending_plans.lock().await.is_empty(),
        "删完要把待清理标记摘掉"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// 窗口还在收尾（停识别 → 板端 flush 落盘 → 扫盘补图）时不能当场删：
/// 那几张图还要读出来推群。先记账，等窗口跑完再删。
#[tokio::test]
async fn finish_plan_while_the_window_is_open_defers_to_the_reaper() {
    let root = temp_jobs_dir("plan-defer");
    let pt0 = root.join("TK-1").join("pt0");
    std::fs::create_dir_all(&pt0).unwrap();
    std::fs::write(pt0.join("dogcam_1.jpg"), [0xFF_u8, 0xD8, 0xFF]).unwrap();
    let ai = Arc::new(AiPatrol::with_jobs_dir(
        "http://127.0.0.1:9",
        true,
        Some(root.to_string_lossy().to_string()),
    ));
    *ai.window.lock().await = Some(Window {
        id: "AIW-1".to_string(),
        task_code: "TK-1".to_string(),
        plan_id: "TK-1".to_string(),
        point_index: 0,
        scope: AiScope::Point,
        cancel: Arc::new(Notify::new()),
        cancelled: Arc::new(AtomicBool::new(false)),
    });

    ai.finish_plan("TK-1", "单测").await;
    assert!(pt0.exists(), "窗口还开着就不能删（图还没推出去）");
    assert_eq!(
        ai.ending_plans.lock().await.clone(),
        vec!["TK-1".to_string()],
        "要记账，等收尾再删"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// 启动兜底：只清「早就该删」的残留，正在跑的 / 刚建的不能动
#[tokio::test]
async fn sweep_removes_only_stale_plan_dirs() {
    let root = temp_jobs_dir("sweep");
    let stale = root.join("TK-OLD").join("pt0");
    let fresh = root.join("TK-NEW").join("pt0");
    for dir in [&stale, &fresh] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("result.json"), b"{}").unwrap();
    }
    let ai = AiPatrol::with_jobs_dir(
        "http://127.0.0.1:9",
        true,
        Some(root.to_string_lossy().to_string()),
    );

    assert_eq!(
        ai.sweep_plans_older_than(Duration::from_secs(3600)).await,
        0
    );
    assert!(stale.exists() && fresh.exists(), "刚写下的存证不能被当残留");

    assert_eq!(ai.sweep_plans_older_than(Duration::ZERO).await, 2);
    assert!(!stale.exists() && !fresh.exists());
    assert!(root.exists(), "存证根本身不能动");

    let _ = std::fs::remove_dir_all(&root);
}

/// 排查用开关：`[ai] keep_evidence` 打开后，三条清理路径（推完图 `ai_cleanup`、
/// 任务终态删计划、启动兜底）**一条都不许**动板端存证——现场就是靠这些图判断
/// 「AI 当时到底拍到了什么 / 判断错在哪」。
#[tokio::test]
async fn keep_evidence_skips_every_cleanup_path() {
    let root = temp_jobs_dir("keep-evidence");
    let pt0 = root.join("TK-1").join("pt0");
    let pt1 = root.join("TK-1").join("pt1");
    for dir in [&pt0, &pt1] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("dogcam_1.jpg"), [0xFF_u8, 0xD8, 0xFF]).unwrap();
        std::fs::write(dir.join("result.json"), b"{}").unwrap();
    }
    let ai = Arc::new(
        AiPatrol::with_jobs_dir(
            "http://127.0.0.1:9",
            true,
            Some(root.to_string_lossy().to_string()),
        )
        .with_keep_evidence(true),
    );

    // ① 平台推完证据图（`ai_cleanup`）
    ai.cleanup_evidence("TK-1", 0, "单测").await;
    assert!(pt0.exists(), "开了保留，推完图也不能删");

    // ② 任务终态 / 取消
    ai.finish_plan("TK-1", "单测").await;
    assert!(pt1.exists(), "开了保留，任务结束也不能删整个计划目录");

    // ③ 启动兜底（`age` 给 0 平时会把 detect_jobs 清空）
    assert_eq!(ai.sweep_plans_older_than(Duration::ZERO).await, 0);
    assert!(pt0.exists() && pt1.exists(), "开了保留，启动兜底也不能删");

    let _ = std::fs::remove_dir_all(&root);
}
