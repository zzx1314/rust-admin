//! 1401 位姿 + 1405/1407 本体规划路径：只转给平台，不动任何动作。

use crate::net::wire::send;
use crate::task::body_path::PathKind;

use super::Pump;
use crate::zhpro::protocol::*;

impl Pump {
    pub(super) async fn on_pose(&mut self, env: &Envelope) {
        let Pump {
            out_tx,
            state,
            active,
            body_path,
            ..
        } = self;
        state.lock().await.apply_pose(&env.data);
        // 心跳里的位置默认 10s 才更新一次，任务执行期间单独按 1Hz 补一条，
        // 监控地图上的狗才不是每 10s 瞬移一次（`body_pose`）
        let task = active.lock().await.clone();
        if let Some(payload) = body_path.on_pose(&env.data, now_ms(), task.as_ref()) {
            send(out_tx, "body_pose", payload).await;
        }
    }

    pub(super) async fn on_path(&mut self, env: &Envelope) {
        // 本体自己规划的路径：全局（1407，整段、绕障）/ 局部（1405，未来一两秒）。
        // 只转给平台，客户端的任何动作都不依赖它——拿不到就是少画一条线。
        let Pump {
            out_tx,
            active,
            body_path,
            ..
        } = self;
        let kind = if env.head.msg_type == T_GLOBAL_PATH {
            PathKind::Global
        } else {
            PathKind::Local
        };
        let task = active.lock().await.clone();
        if let Some(payload) = body_path.on_path(kind, &env.data, now_ms(), task.as_ref()) {
            send(out_tx, "path", payload).await;
        }
    }
}
