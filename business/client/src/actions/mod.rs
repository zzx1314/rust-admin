//! 航点 / 航段动作：灯光、语音播报、录像、拍照、AI 识别、红外测温。
//!
//! [`route_actions`] 是它们共用的「路线动作表」：`points` / `legs` / `returnLeg` 的遍历、
//! 下标与名字只写一处，各模块只负责「认哪条动作 + 怎么执行」。

pub mod ai_patrol;
pub mod lights;
pub mod photo;
pub mod record;
pub mod route_actions;
pub mod speak;
pub mod thermal;
