use super::status_frame::record_snapshot;
use super::*;
use crate::zhpro::status::StatusFrame;
use robodog_device_client::core::config::{CliArgs, EnvConfig, FileConfig};
use serde_json::json;

fn shared_state() -> Shared<RobotState> {
    let config = Config::resolve(
        &FileConfig::default(),
        &EnvConfig::default(),
        &CliArgs {
            device_id: Some("TEST-DEVICE".to_string()),
            ..CliArgs::default()
        },
        None,
    )
    .expect("测试配置应能解析");
    let mut state = RobotState::new(&config);
    state.mode = "robot";
    state.active_map_file = None; // 单元测试不碰真实留痕文件
    Arc::new(Mutex::new(state))
}

fn idle_frame() -> StatusFrame {
    StatusFrame::parse(&json!({
        "schema_version": 2,
        "boot_id": "boot-1",
        "snapshot_seq": 1,
        "revision": 1,
        "reason": "heartbeat",
        "robot": {
            "task_state": "idle",
            "loc_state": { "status": 100, "fresh": true }
        },
        "current_task": null,
        "pending_task": null,
        "recent_terminal_tasks": []
    }))
    .expect("5009 v2 帧要能解析")
}

/// 一帧空闲快照过后：`wait_body_idle` / 定位守卫都能直接用它，不必再等下一帧
#[tokio::test]
async fn idle_snapshot_marks_the_body_idle_and_fresh() {
    let state = shared_state();
    assert!(record_snapshot(&state, &idle_frame()).await.is_none());
    let guard = state.lock().await;
    assert!(guard.status_fresh());
    assert!(guard.body_idle);
    assert_eq!(guard.body_boot_id.as_deref(), Some("boot-1"));
}

/// 有任务占着（或排在 pending）就不算空闲 —— 5000 前那一步照样要等
#[tokio::test]
async fn running_snapshot_is_not_idle() {
    let state = shared_state();
    let mut frame = idle_frame();
    frame.robot_task_state = "running".to_string();
    frame.current = Some(
        crate::zhpro::status::TaskSnapshot::from_value(&json!({
            "task_id": "t-1", "type": "patrol", "lifecycle": "running", "stage": "patrol.navigating"
        }))
        .expect("任务快照要能解析"),
    );
    record_snapshot(&state, &frame).await;
    let guard = state.lock().await;
    assert!(guard.status_fresh());
    assert!(!guard.body_idle, "有 current_task 就不算空闲");
}

/// 客户端重启后：boot_id 没变 + 定位已 100 → 认回上次载的图（少一次全量重定位）
#[tokio::test]
async fn snapshot_restores_the_loaded_map_after_a_client_restart() {
    let state = shared_state();
    {
        let mut guard = state.lock().await;
        guard.active_map_record = Some(crate::task::body_map_state::ActiveMapRecord {
            boot_id: "boot-1".to_string(),
            map: "MAP-ZJ-01@v2.1".to_string(),
            target: "MAP-ZJ-01@v2.1".to_string(),
        });
    }
    let seeded = record_snapshot(&state, &idle_frame()).await;
    assert_eq!(seeded.as_deref(), Some("MAP-ZJ-01@v2.1"));
    assert_eq!(
        state.lock().await.active_map.as_deref(),
        Some("MAP-ZJ-01@v2.1")
    );
}
