use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

/// WebSocket 消息信封
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct WsMessage {
    /// 消息类型标识
    pub msg_type: String,
    /// 时间戳（仅用于日志排查；板端推流这类简化客户端可以不带）
    #[serde(default)]
    pub ts: String,
    /// 业务载荷
    pub payload: Value,
}

/// 客户端 → 服务端：设备注册
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterPayload {
    pub device_id: String,
    /// 可选设备密钥（后续可扩展）
    #[allow(dead_code)] // 协议预留字段，当前服务端不校验
    pub secret: Option<String>,
    /// 设备型号：客户端取本体 1201 的 `type`（如 `ZSL-2-Ultra`），取不到则不报
    pub model: Option<String>,
    /// 固件版本：客户端本地配置 / 本体上报，用于中台台账展示
    pub firmware: Option<String>,
}

/// 服务端 → 客户端：注册确认
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterAckPayload {
    pub success: bool,
    pub message: String,
    pub device_id: String,
    pub device_name: Option<String>,
    /// 设备绑定的园区；未绑定时不下发，客户端据此跳过地图回传
    #[serde(skip_serializing_if = "Option::is_none")]
    pub park_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub park_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub park_name: Option<String>,
    /// 设备「应该载哪张图」：业务地图 ID（`devices.active_map_id` → 园区基线）
    ///
    /// 客户端启动时手上可能没有任何目标（第一次装 / 本地留痕被清），定位看门狗就不
    /// 知道该载哪张图，只能干等第一次派单。注册回执带上它，启动自检就能当场把图载好。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub map_id: Option<String>,
    /// 同一张图在本体上的**目录名**（客户端按它推 `4030` 的路径，业务 ID 合成的目录不存在）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub map_dir: Option<String>,
    pub server_ts: String,
}

/// 客户端 → 服务端：心跳
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeartbeatPayload {
    pub battery: Option<i64>,
    pub temperature: Option<f64>,
    pub position: Option<String>,
    /// 本体当前朝向（度，地图系：0° = +X、逆时针为正，[0,360)，1 位小数）
    ///
    /// 设备客户端从可信的 1401 位姿（定位就绪 + 过了稳定窗）换算后随心跳上报。
    /// 老客户端 / 拿不到可信位姿时不带该字段 → 平台保留库里上次的值。
    pub heading: Option<f64>,
    /// 设备上报的**累计米读数**（老客户端 = 1315 `mile_data`；新客户端 = 含
    /// `speed` 兜底的客户端估算累计距离）。平台按增量折算成累计公里落 `devices.odometer`。
    pub odometer: Option<f64>,
    /// 旧客户端上报的是 1315 帧计数（不是分钟）：平台忽略它，
    /// 今日运行时长统一按心跳间隔由服务端累计（见 `gateway::device`）。
    pub runtime_minutes: Option<i64>,
    pub current_task: Option<String>,
    pub firmware: Option<String>,
    /// 设备型号（本体 1201 `type`）：首次报到后变化才触发中台台账重同步
    pub model: Option<String>,
    /// 本体链路是否在线（false = 客户端处于模拟模式 / 本体掉线）
    pub body_online: Option<bool>,
    /// 客户端工作模式：robot / sim
    pub mode: Option<String>,
    /// 充电状态：本体 1315 上报（充电桩接入 / 电池电源状态为充电或充满）
    pub charging: Option<bool>,
    /// 本体工作模式：1315 `mode`（协议里的 MachineStatus），如 `remote`
    pub robot_mode: Option<String>,
    /// 定位状态（智航 5009 `loc_state.status`）：100 已收敛 / 122 定位丢失 / 210 定位失败
    pub loc_status: Option<i64>,
    /// 机器人当前生效地图（业务侧 mapId，如 `ROS-MAP-3@v1.0`）
    pub map_id: Option<String>,
    /// 本体上现有的地图目录名（客户端 60s 一次读 4013 `map_path_list` 上报）
    ///
    /// 平台下发任务前据此判断「计划绑定的地图在不在狗体上」（见
    /// `dispatch::map_block_reason`）：不在就当场拦下、给现场一句能照着做的提示，
    /// 而不是把任务推过去、客户端回一句「地图不在本体上」再把任务判成异常。
    /// 老客户端不带这个字段 → 平台当「不知道」，不拦。
    #[serde(default)]
    pub maps: Option<Vec<String>>,
    /// 1315 `ctrl_source`：0 未知 / 1 APP / 2 SDK / 3 其他（含硬件遥控器）
    pub ctrl_source: Option<i64>,
    /// RoamerX 控制权被**其他客户端**持有时的 `client_id`（`1205` / `1523` 广播）
    ///
    /// `0` = 本端持有 / 无人持有 / 还没收到过通知；`>0` = 官方 App、另一个平台或
    /// 遥控器通过 control 通道把控制权拿走了。老客户端不带该字段时平台保留原值。
    pub control_owner: Option<i64>,
    /// 1315 `motion_status`：stand_up / lie_down / walk …（卧倒时走不动）
    pub motion_status: Option<String>,
    /// 1315 `estop.software`：软件急停是否按下
    pub estop_software: Option<bool>,
    /// 1207 `modules[]` 的 `sdk_node`：本体算法节点是否就绪
    pub sdk_node_available: Option<bool>,
    /// 联网信号强度（0-100）：**板端**的 WiFi SIGNAL / 4G CSQ 折算，由客户端读
    /// 板端 `/api/network` 带上来。智航 1315 里没有任何 rssi/csq 指标，所以这个值不能
    /// 从本体拿；老客户端 / 没连 WiFi 也没拿到 4G IP 时不带该字段（库里保留原值）。
    pub signal: Option<i64>,
    /// 信号来源：`wifi` / `cellular`（4G），与 `signal` 成对上报
    pub signal_source: Option<String>,
    /// 板端 AI 模型目录（`GET /api/detect/tasks` 原样）：平台据此更新「平台 AI 模型库」
    /// 与这台狗的可用场景快照（见 `handlers::ai_scenes`）。老客户端不带 → 保留上次快照。
    #[serde(default)]
    pub ai_catalog: Option<Value>,
    /// 板端背包服务（`backpack-agent`）健康：客户端 30s 探一次 `GET /api/temp` 上报。
    /// `None` = 老客户端没报过（平台当「不知道」，不拦下发）。
    #[serde(default)]
    pub backpack_ok: Option<bool>,
    /// 背包服务异常时的原因（`backpack_ok = false` 时带），正常时不带。
    #[serde(default)]
    pub backpack_error: Option<String>,
}

/// 服务端 → 客户端：心跳确认
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeartbeatAckPayload {
    pub server_ts: String,
    /// 待执行命令队列（可选）
    pub pending_commands: Vec<PendingCommand>,
    /// 是否处于「强制接管」（跳过了 `ctrl_source = 3` 门禁）
    ///
    /// 客户端重启后本地标记会丢，靠心跳每轮同步：平台强制接管期间摇杆才能继续下发。
    pub teleop_force: bool,
}

/// 客户端 → 服务端：任务进度上报
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskProgressPayload {
    #[allow(dead_code)] // 协议预留字段，任务匹配以 task_code 为准
    pub task_id: Option<i64>,
    pub task_code: String,
    pub status: String,
    pub progress: i64,
    /// **已完成航点数**（1 基计数），前端据此显示「进度 n/N」。
    ///
    /// 它**不是**航点下标，而且客户端两处语义并不一致：5s 定时摘要里是「已完成口径」
    /// （当前点 + 1），5009 驱动的到点事件里却直接放的 `detail_index`（0 基下标）。
    /// 要定位「现在站在哪个点」请一律用 [`Self::waypoint_index`]。
    pub point_index: Option<i64>,
    /// 当前执行航点的**0 基下标**（= 5009 的 `detail_index`），查路线 `points[]` 用它。
    ///
    /// 老客户端不发这个字段，只能退回 `point_index`（语义不同，会差一位）。
    #[serde(default)]
    pub waypoint_index: Option<i64>,
    pub message: Option<String>,
    /// **失败的那个航点**（0 基路线下标），只有 `status = 异常` 时有意义。
    ///
    /// 与 [`Self::waypoint_index`]（最近**到过**的航点）分开：导航模式一段里有多个目标时，
    /// 狗到过 P3、在去 P4 的路上失败，`waypointIndex` 仍然是 P3，光靠它 + `stage` 只能
    /// 算出「重跑 P3」。客户端终态上报（`report_abnormal`）会明确带上失败点，平台据此
    /// 套用**那个点**的 `onFail`（`跳过继续` / `重试 N 次`）。
    ///
    /// 老客户端不发这个字段，平台退回「`waypointIndex` + `stage`」的老口径（行为不变）。
    #[serde(default)]
    pub failed_index: Option<i64>,
    /// 智航 Pro 本体侧任务标识（客户端从 5009 快照中取得）
    #[serde(default)]
    pub robot_task_id: Option<String>,
    /// 智航 Pro 执行阶段，如 `navigation.path_running`
    #[serde(default)]
    pub stage: Option<String>,
    /// 航点总数，便于前端展示 `已完成/总数`
    #[serde(default)]
    pub total_points: Option<i64>,
    /// 失败类型（只有 `status = 异常` 时有意义）：`localization` = 定位类失败。
    ///
    /// 服务端靠它决定要不要按 `tasks.locate_retries` 自动从断点重派。
    /// 老客户端不发这个字段，服务端会退回「消息里带定位关键词」的关键字判据。
    #[serde(default)]
    pub failure_kind: Option<String>,
}

/// 客户端 → 服务端：航点 AI 识别请求
///
/// 正式环境的业务平台在公网，连不到现场内网的背包 Agent；设备客户端与 Agent
/// 同机（`127.0.0.1:8000`），所以由它把「动作参数 + 板端模型目录」一起报上来，
/// 服务端用与直连模式**完全同一套**规则（场景解析 / 类别过滤 / 阈值 / 窗口时长）
/// 算好参数，再用 `ai_start` 下发。
#[derive(Debug, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct AiPointPayload {
    pub task_code: String,
    /// 挂在航点还是航段（`point` / `leg`）。
    ///
    /// 老客户端不发这个字段 = 航点（行为不变）。航段窗口由客户端在**起步**（离开起点
    /// 航点）那一帧上报，`point_index` 是**起点航点下标**；平台不会再用「已离开航点」
    /// 关它，而是等下一个航点到点 / 任务终态。
    #[serde(default)]
    pub scope: Option<String>,
    pub point_index: i64,
    #[serde(default)]
    pub point_name: Option<String>,
    /// 这个节点上的第几个「AI 识别」动作（0 基，按路线 `actions[]` 顺序）。
    ///
    /// 板端单模型，一个航点配几个模型就按顺序各开一窗；老客户端不发这个字段 = 0
    /// （只跑第一个，行为不变）。
    #[serde(default)]
    pub action_index: Option<i64>,
    /// 这个节点一共配了几个「AI 识别」动作（老客户端不发时平台按路线数据自己数）
    #[serde(default)]
    pub ai_actions: Option<i64>,
    #[serde(default)]
    pub dwell: Option<i64>,
    /// 动作 `param`：历史数据的关键词提示
    #[serde(default)]
    pub hint: String,
    /// 动作 `scene`：编辑器选的模型包 id
    #[serde(default)]
    pub scene: Option<String>,
    /// 动作 `labels`：勾选的识别类别
    #[serde(default)]
    pub labels: Vec<String>,
    /// 动作 `threshold` 原文（「置信度 ≥ 0.35」）
    #[serde(default)]
    pub threshold: String,
    /// 动作 `expectCount`：检查目标数量（数量任务必填；存在性任务不参与判定）
    #[serde(default)]
    pub expect_count: Option<i64>,
    /// 动作 `checkType`：任务类型，`exist` = 检测是否存在 / `count` = 检测数量是否正确
    #[serde(default)]
    pub check_type: Option<String>,
    /// 动作 `alertOn`：`exist` 任务的告警条件 `present`（检出告警）/ `missing`（未检出告警）
    ///
    /// 路线数据优先；客户端读不到路线时才用这里兜底（老客户端不发 = 按
    /// `alertWhenMissing` 映射）。
    #[serde(default)]
    pub alert_on: Option<String>,
    /// 动作 `alertWhenMissing`：老字段（`exist` 未检出时也告警），新代码只做兼容兜底
    #[serde(default)]
    pub alert_when_missing: Option<bool>,
    /// 动作 `notifyWhenOk`：未触发告警时也推企业微信回执（路线数据优先）
    #[serde(default)]
    pub notify_when_ok: Option<bool>,
    /// 动作 `notifyWhenCountOk`：老字段（`count` 任务数量**一致**时也推企业微信）
    #[serde(default)]
    pub notify_when_count_ok: Option<bool>,
    /// 板端 `GET /api/detect/tasks` 原样
    #[serde(default)]
    pub tasks: Option<Value>,
    /// 板端当前是否已在识别（操作员手动开的）：决定 `start` 还是 `config`
    #[serde(default)]
    pub agent_running: Option<bool>,
    /// 板端默认相机（`/api/detect/status` 的 `default_cam`）
    ///
    /// **仅作运维线索**：它是板端的**配置默认值**，不是正在跑的那一路，所以不能拿它
    /// 当「这台机器该用哪几路识别」。相机只认路线动作 `aiCameras`（多选）/ 老字段
    /// `ai_camera`（见 [`Self::ai_cameras`]）。
    #[serde(default)]
    pub agent_cam: Option<String>,
    /// 板端能不能**同时识别多个模型**（`/api/detect/status` 的 `multi_model`）。
    ///
    /// 航段（`scope=leg`）段级窗口只有「走完这一段」这一条时间线，老板端单模型
    /// 没法顺序切片 —— 配了多个「AI 识别」动作时只能跑第一个。新板端（`true`）
    /// 一个窗口同时跑全部模型。**未知（老客户端不发）= 只能单模型**（与客户端
    /// `is_parallel` 的「未知一律按不能」同一口径），平台据此只下发第一个模型并
    /// 把跳过的动作写进任务时间线。
    #[serde(default)]
    pub agent_multi_model: Option<bool>,
    /// 动作 `aiCamera`：这个航点 / 航段用哪一路识别（`dogcam` / `cam0`~`cam3`）。
    ///
    /// **空 = 不指定**：平台不下发 `cams`，板端就用自己当前那一路（操作员在「实时视频」
    /// 手动切的也保得住）。只有路线动作里明确配了某一路才覆盖，见
    /// [`crate::ai_patrol::resolve_cameras`] 与 `business/docs/official-app-parity.md` §5.6。
    ///
    /// 老字段（单选）：新客户端会同时带上 `aiCameras` 数组，两者都有时以数组为准。
    #[serde(default)]
    pub ai_camera: Option<String>,
    /// 动作 `aiCameras`：这个航点 / 航段**同时**用哪几路识别（多选，新字段）。
    ///
    /// 板端 NPU 单模型串行，多路是分时轮询（每路帧率 ≈ `DETECT_FPS / 路数`）；
    /// 空 = 不指定（同 [`Self::ai_camera`]），不拿板端 `agent_cam` 顶上。
    #[serde(default)]
    pub ai_cameras: Vec<String>,
    /// 动作 `aiLegBoxRatioEnabled`：航段目标占比过滤开关（默认关）
    #[serde(default)]
    pub leg_box_ratio_enabled: Option<bool>,
    /// 动作 `aiLegMinBoxRatio`：航段目标占比过滤下限（默认 2%，仅开关打开时生效）
    #[serde(default)]
    pub leg_min_box_ratio: Option<f64>,
    /// 动作 `aiLegMaxBoxRatio`：航段目标占比过滤上限（默认 100%）
    #[serde(default)]
    pub leg_max_box_ratio: Option<f64>,
    /// 动作 `aiLegNearZone`：航段近距离判定方位（bottom/top/left/right，默认 bottom）
    #[serde(default)]
    pub leg_near_zone: Option<String>,
    /// 动作 `aiLegNearFraction`：航段近距离范围（占画面该轴比例，默认 1/3，5%~95%）
    #[serde(default)]
    pub leg_near_fraction: Option<f64>,
    /// 动作 `aiLegAlertInterval`：航段同类别采集 / 上报间隔（秒，默认 10）
    #[serde(default)]
    pub leg_alert_interval: Option<u64>,
    /// 动作 `aiEngine`：推理引擎 `local` / `cloud`（老客户端不发时平台按路线数据为准）
    #[serde(default)]
    pub ai_engine: Option<String>,
    /// 动作 `aiCloudModel`：云端引擎用哪个模型（老客户端不发时平台按路线数据为准；
    /// 空 = 板端默认 `DASHSCOPE_MODEL`）
    #[serde(default, alias = "cloudModel", alias = "model")]
    pub ai_cloud_model: Option<String>,
    /// 动作 `aiLabelNotes`：自定义标签说明 `{标签: 补充说明}`（老客户端不发时平台按路线
    /// 数据为准）；云端 / 混合引擎写进提示词当判定依据
    #[serde(default, alias = "labelNotes")]
    pub ai_label_notes: Option<std::collections::BTreeMap<String, String>>,
}

/// 客户端 → 服务端：识别窗口内的检出（客户端已按阈值过滤 + 同类别去重）
#[derive(Debug, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct AiDetectPayload {
    pub window_id: String,
    #[serde(default)]
    pub task: String,
    /// 这个检出属于窗口里第几个「AI 识别」动作（0 基，板端同时跑多个模型时用）。
    ///
    /// 一个航点配了几个模型，板端就同时识别几个（每个模型一个推理进程），
    /// 客户端把每个模型的检出带着自己的 `actionIndex` 回传；老客户端不带 = 0。
    #[serde(default)]
    pub action_index: Option<i64>,
    pub label: String,
    pub conf: f64,
    /// 命中帧路径（板端本地绝对路径，仅作运维线索）。
    ///
    /// 检出是**实时**推的：那一刻板端还没发 `plan_hit`，客户端是自己扫
    /// `detect_jobs/<planId>/pt<n>/` 取「本轮最新一张」得到的路径。
    #[serde(default)]
    pub evidence: String,
    /// 命中帧本体（JPG/PNG 字节的 base64），由客户端读盘后随检出带上。
    ///
    /// 与 [`AiAlertPayload::evidence_image`] 同一套约束（≤2MB / JPG-PNG / 不带换行），
    /// 服务端用 `notify::evidence_image` 再校一次；不合格就只发卡片。
    #[serde(default)]
    pub evidence_image: Option<String>,
    /// 是哪一路相机识别的（`dogcam` / `cam0`~`cam3`，板端 `detect.cam`）。
    ///
    /// 现场多路（机器狗前置 + 背包四路，动作里还能多选），告警只写类别的话
    /// 不知道这张图该去哪一路回看 —— 正文里带上「摄像头 左后(cam3)」
    /// （2026-12-03 现场反馈）。老客户端不带 → 空串，文案保持原样。
    #[serde(default)]
    pub cam: String,
    /// 板端给的中文名（`config.CAMERAS[*].title`，如「左后」）
    #[serde(default)]
    pub cam_title: String,
    /// 画框面积占整帧比例（航段发现用；老客户端不带）
    #[serde(default)]
    pub box_ratio: Option<f64>,
    /// 云端模型的判断原因（一句话，随告警正文的「判断原因」下发；本地模型为空）
    #[serde(default)]
    pub reason: String,
}

/// 客户端 → 服务端：云端模型调用失败（额度不足 / key 无效 / 网络 / 超时）
///
/// 板端 `cloud_ai.detect()` 失败安全地返回 `ok=true + 空框 + cloud_error`，
/// 客户端把 `detect.cloud_error` 转成这条消息上报。平台只写任务事件流（不落告警、
/// 不建工单、不打断巡检），否则额度用尽时现场只能看到「一个都没找到」。
#[derive(Debug, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct AiErrorPayload {
    pub window_id: String,
    /// 失败的是窗口里第几个动作（老客户端不带 = 0）
    #[serde(default)]
    pub action_index: Option<i64>,
    #[serde(default)]
    pub task_code: String,
    /// 板端模型名（场景 id）
    #[serde(default)]
    pub task: String,
    #[serde(default)]
    pub plan_id: String,
    #[serde(default)]
    pub point_index: Option<i64>,
    /// 实际推理引擎（`cloud` / `hybrid`；空 = 按窗口配置）
    #[serde(default)]
    pub engine: String,
    /// 实际请求的云端模型名（空 = 板端默认 `DASHSCOPE_MODEL`）
    #[serde(default)]
    pub model: Option<String>,
    /// 板端返回的错误原文（不泄露 key）
    #[serde(default)]
    pub error: String,
    /// 哪一路相机请求的（板端 `detect.cam`）
    #[serde(default)]
    pub cam: String,
    #[serde(default)]
    pub cam_title: String,
}

/// 客户端 → 服务端：识别窗口结束
#[derive(Debug, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct AiEndPayload {
    pub window_id: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub hits: i64,
    /// 窗口是否**正常到期**（`false` = 任务结束 / 被新航点顶替而提前结束）。
    /// 数量任务靠它区分「到期没找到 = 数量不一致」和「被打断，不记账」。
    #[serde(default)]
    pub expired: bool,
    /// 本窗口收到过云端模型调用失败（`detect.cloud_error`）：云端引擎的「没找到」
    /// 不能当成数量 0 ≠ N / 未检出告警（故障与真的没看到要分开）。
    #[serde(default)]
    pub cloud_error: bool,
    /// 这个窗口**实际跑了几个模型**（客户端如实回报；老客户端不发 = 1）。
    ///
    /// 平台下发的窗口可能带多个模型（`ai_start.models`），但老客户端只跑第一个、
    /// 老板端在航段上也只能跑第一个 —— 没跑的动作**不能**结算成「未检出 / 数量
    /// 不一致」（否则就是凭空告警）。
    #[serde(default)]
    pub models: Option<i64>,
}

/// 客户端 → 服务端：AI 检出数量与「检查目标数量」不一致
///
/// 判定在板端做（Agent 知道本帧到底画出了几个框，且有证据图/`result.json`）；
/// 客户端只把这个结论转发上来，服务端负责告警落库 + 企业微信推送。
#[derive(Debug, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct AiAlertPayload {
    pub window_id: String,
    /// 数量结论属于窗口里第几个动作（老客户端不带 = 0）
    #[serde(default)]
    pub action_index: Option<i64>,
    #[serde(default)]
    pub task_code: String,
    /// 计划 id（= 业务任务号），板端按它建存证目录
    #[serde(default)]
    pub plan_id: String,
    #[serde(default)]
    pub point_index: Option<i64>,
    /// 动作里的「检查目标数量」
    #[serde(default)]
    pub expect_count: Option<i64>,
    /// 板端 AI 实际检出的目标数
    #[serde(default)]
    pub found_count: Option<i64>,
    /// 证据图路径（板端本地绝对路径，仅作运维线索）
    #[serde(default)]
    pub evidence: String,
    /// 证据图本体（JPG/PNG 字节的 base64），由客户端从板端磁盘读出后随告警带上。
    ///
    /// 为什么要客户端带：图片在板端 `/root/…/detect_jobs/<plan>/pt<n>/*.jpg`，
    /// 平台拿不到那个文件系统（Agent 隧道白名单里也没有取图接口）。企业微信图片
    /// 消息要的是**字节**（base64 + md5），不是路径，所以只能让能读盘的客户端给。
    /// 超 2MB / 不是 JPG/PNG 时服务端会丢掉图片只发卡片（见 `notify::evidence_image`）。
    #[serde(default)]
    pub evidence_image: Option<String>,
    /// 板端给的描述（可选，服务端会自己拼一条更全的）
    #[serde(default)]
    pub message: String,
    /// 结论帧是哪一路拍到的（`plan_hit.found_cam`）
    #[serde(default)]
    pub found_cam: String,
    /// 那一路的中文名（`plan_hit.found_cam_title`，如「左后」）
    #[serde(default)]
    pub found_cam_title: String,
    /// 云端模型的判断原因（一句话，`plan_hit.reason`）：告警正文写「判断原因」
    #[serde(default)]
    pub reason: String,
}

/// 客户端 → 服务端：AI 检出数量与「检查目标数量」**一致**
///
/// 数量任务默认只有「不一致」才出声（[`AiAlertPayload`]）；有的现场想把「这轮核对上了」
/// 也当成回执留在企业微信群里（动作字段 `notifyWhenOk`，老字段 `notifyWhenCountOk`）。这类消息**不是告警**：
/// 平台只推一条群消息，不落 `alerts`、不派单、不建工单。
#[derive(Debug, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct AiCountPayload {
    pub window_id: String,
    /// 数量一致回执属于窗口里第几个动作（老客户端不带 = 0）
    #[serde(default)]
    pub action_index: Option<i64>,
    #[serde(default)]
    pub task_code: String,
    /// 计划 id（= 业务任务号），板端按它建存证目录
    #[serde(default)]
    pub plan_id: String,
    #[serde(default)]
    pub point_index: Option<i64>,
    /// 动作里的「检查目标数量」
    #[serde(default)]
    pub expect_count: Option<i64>,
    /// 板端 AI 实际检出的目标数（一致时与 `expect_count` 相等）
    #[serde(default)]
    pub found_count: Option<i64>,
    /// 证据图路径（板端本地绝对路径，仅作运维线索）
    #[serde(default)]
    pub evidence: String,
    /// 证据图本体（JPG/PNG 字节的 base64）：约束同 [`AiAlertPayload::evidence_image`]
    #[serde(default)]
    pub evidence_image: Option<String>,
    /// 结论帧是哪一路拍到的（`plan_hit.found_cam` / `found_cam_title`）
    #[serde(default)]
    pub found_cam: String,
    #[serde(default)]
    pub found_cam_title: String,
}

/// 客户端 → 服务端：数量核对的**带框标记视频**（mp4，窗口收口后板端后台渲染）。
///
/// 企业微信群机器人没有 `video` 消息类型，服务端把它当**普通文件**
/// （`upload_media?type=file` → `msgtype=file`）补发到群里；文件 ≤ 20MB。
/// 卡片/图片早已发过，这条只补文件、不重发卡片。
#[derive(Debug, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct AiVideoPayload {
    pub window_id: String,
    /// 属于窗口里第几个动作（老客户端不带 = 0）
    #[serde(default)]
    pub action_index: Option<i64>,
    #[serde(default)]
    pub task_code: String,
    /// 计划 id（= 业务任务号）：板端视频落在 `RECORD_DIR/<plan>/leg<n>-ai-*.mp4`
    #[serde(default)]
    pub plan_id: String,
    #[serde(default)]
    pub point_index: Option<i64>,
    /// 挂在航点还是航段（`point` / `leg`）：与 `ai_dedup_key` 同一口径
    #[serde(default)]
    pub scope: String,
    /// `alert` = 数量核对不一致告警；`ok` = 数量一致回执
    #[serde(default)]
    pub kind: String,
    /// 板端 mp4 路径（仅作运维线索）
    #[serde(default)]
    pub evidence: String,
    /// mp4 字节的 base64（老客户端 / 小视频直接发文件用）
    #[serde(default)]
    pub evidence_video: Option<String>,
    /// 新流程：先报 `uploading`（只带元数据）让平台回一条观看链接，再异步上传到
    /// `/api/recordings/ingest`（meta.uploadId 一致）→ 链接页从「回传中」自动切播放器。
    /// `state`: `uploading` / `ready` / `failed`（老客户端不带 = 走 `evidenceVideo` 老路）
    #[serde(default)]
    pub state: Option<String>,
    /// 异步回传任务 id（`ai_video_jobs.upload_id`）
    #[serde(default)]
    pub upload_id: Option<String>,
    /// 板端 mp4 字节数（观看页显示大小 / 估 ETA）
    #[serde(default)]
    pub video_size: Option<i64>,
    /// 视频时长（秒，边车 `durationSec`）
    #[serde(default)]
    pub duration_sec: Option<f64>,
    /// 视频挂的位置名（「航段 1→2」），观看链接消息里展示
    #[serde(default)]
    pub point_name: Option<String>,
    /// 回传完成后服务端记录 id（一般由 ingest 直接写库，这里冗余兜底）
    #[serde(default)]
    pub recording_id: Option<i64>,
}

/// 客户端 → 服务端：补发本窗口的命中帧（卡片已经发过，只补一张图）
///
/// 正常路径下检出与图是**一起**上报的（客户端等板端 `plan_hit` 里的 `evidence`）。
/// 但板端的「连采 3 帧命中」采样要是一直没跑完，图要到窗口收尾
/// （`/api/detect/stop` → `_plan_flush`）才写出来 —— 那时告警早就发了，
/// 所以客户端停识别、扫到图之后再单独报一次，服务端只发 `msgtype=image`。
#[derive(Debug, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct AiEvidencePayload {
    pub window_id: String,
    #[serde(default)]
    pub task_code: String,
    /// 计划 id（= 业务任务号），板端按它建存证目录
    #[serde(default)]
    pub plan_id: String,
    #[serde(default)]
    pub point_index: Option<i64>,
    /// 证据图路径（板端本地绝对路径，仅作运维线索）
    #[serde(default)]
    pub evidence: String,
    /// 这张图属于哪一类（`ai_detect` 的 `label`）：一个窗口里两类告警各自补图时
    /// 按它认领（`claim_alert_for_evidence`），不带就退回「本窗口刚上报、还没带图的那条」。
    ///
    /// 为什么需要：航段窗口里「检出灭火器」「检出垃圾桶」两条告警可能都是先发卡片、
    /// 后补图（板端到窗口收尾才落盘），不带类别就会把后一张图挂到前一条告警上。
    #[serde(default)]
    pub label: Option<String>,
    /// 证据图本体（JPG/PNG 字节的 base64）：校验与约束同
    /// [`AiAlertPayload::evidence_image`]
    #[serde(default)]
    pub evidence_image: Option<String>,
}

/// 客户端 → 服务端：本地接管态变化
///
/// 设备客户端做**进程内重连**时，与业务平台的 WebSocket 不会断开，服务端也就
/// 收不到「断连即清 `teleop_holder`」那条清理路径。而客户端在重建 control 通道后
/// 必然丢掉 RoamerX 控制权（`1204` 是会话级的），所以必须由它显式上报「holder 已
/// 不在本端」，否则平台会一直以为还握着控制权，摇杆被网关静默丢弃。
///
/// 只用于**释放**方向：holder 的建立仍由平台指令（「远程接管」）写入，客户端上报
/// `holder: true` 会被忽略，避免两个来源互相覆盖。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeleopStatePayload {
    /// 本地是否仍持有控制权（当前只有 `false` 生效）
    pub holder: bool,
    /// 上报原因，落到事件流便于运维追溯（如 `body-link-lost`）
    pub reason: Option<String>,
}

/// 客户端 → 服务端：远程指令执行结果
///
/// 业务平台下发「下发地图」等指令后，只有 `wsDelivered` 不能说明设备真的执行成功。
/// 客户端执行完（成功或失败）用这条消息按 `requestId` 回报，业务平台据此把
/// 「已送达」和「执行成功」区分开。
#[derive(Debug, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct CommandResultPayload {
    /// 与平台下发指令时的 `requestId` 对应
    pub request_id: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub data: Option<Value>,
    /// 结构化细节（目前只有「同步媒体」用：`drained` / `scanned` / `uploaded` …）
    #[serde(flatten, default)]
    pub extra: HashMap<String, Value>,
}

/// 客户端 → 服务端：长任务中间进度（「同步媒体」/「回传录像」/「同步地图」）。
///
/// 同步一场在 4G 上可能跑几分钟，中台设备页需要看到「已上传 8/24」而不是干等
/// 最终的 `command_result`。
#[derive(Debug, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct CommandProgressPayload {
    pub request_id: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub uploaded: u64,
    #[serde(default)]
    pub failed: u64,
    #[serde(default)]
    pub total: u64,
    /// 「同步地图」用：已经处理完几张（含跳过/失败的），
    /// 地图不是「上传」而是逐张处理，`uploaded` 单独统计新增/覆盖
    #[serde(default)]
    pub done: u64,
    #[serde(default)]
    pub batches_done: u64,
    #[serde(default)]
    pub batches_total: u64,
}

/// 客户端 → 服务端：设备事件
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceEventPayload {
    pub event_type: String,
    pub message: String,
    #[allow(dead_code)] // 协议预留字段，用于后续事件详情展示
    pub data: Option<Value>,
}

/// 服务端 → 客户端：任务下发
///
/// `route_data` 是前端三栏编辑器产出的 `RouteData`（`points/legs/returnLeg`）。
/// `map` 携带客户端驱动智航本体时需要的载图信息；缺省时客户端会按任务所属园区
/// 的当前基线回退。
#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct TaskDispatchPayload {
    pub task_id: i64,
    pub task_code: String,
    pub task_name: String,
    pub task_type: Option<String>,
    pub execute_mode: Option<String>,
    pub route: Option<Value>,
    pub route_data: Option<Value>,
    pub plan_start: Option<String>,
    pub plan_end: Option<String>,
    pub dispatch_policy: Option<String>,
    pub description: Option<String>,
    /// 智航本体载图信息
    #[serde(skip_serializing_if = "Option::is_none")]
    pub map: Option<DispatchMap>,
    /// 巡航速度上限（m/s），取自路线 `default_speed`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed_limit: Option<f64>,
    /// 避障等级：10 关闭 / 20 仅急停 / 30 感知 / 40 全避障
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avoid_level: Option<i64>,
    /// 结束动作：`return_to_start` | `return_to_charge` | `none`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_task: Option<String>,
    /// 任务级显式结束动作（**只有**在任务里配过 `/api/tasks` 的 `endTask` 时才带）：
    /// `none` | `return_to_start` | `return_to_charge`。
    ///
    /// 为什么不直接复用 `end_task`：历史服务端对**所有**任务都发 `end_task: "none"`，
    /// 客户端把 `none` 当成「没指定」再按闭环路线兜底“返回起点”。如果让 `end_task`
    /// 承担「显式原地」语义，新旧版本混合部署时会让所有闭环路线静默停止返航。
    /// 老客端忽略本字段，行为不变。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_task_mode: Option<String>,
    /// 计划级「仅夜间自动开灯」（`tasks.light_night_only`）：勾上时航点动作上的
    /// `lightFill` / `lightLed` 只在夜间时段开（板端 `LIGHT_NIGHT_START`/
    /// `LIGHT_NIGHT_END`，默认 18:00-06:00 本地时间）。
    ///
    /// 客户端只把 `nightOnly` 转给板端 Agent，不自己判夜间（平台/板子可能不同时区）。
    /// 总是下发（`false` 也发）：老客户端忽略未知字段，语义比「缺省 = true」安全。
    pub light_night_only: bool,
    /// 计划级「自动开灯」的两盏灯（`tasks.light_fill` / `light_led`）。
    ///
    /// 任一个为 `true` 就**以计划为准**：航点动作里的到点开灯 / 离开关灯全部不生效，
    /// 任务开始就开、终态 / 取消才关（`nightOnly` 仍然生效）。两个都 `false` = 老行为
    /// （按航点动作走）。
    ///
    /// 总是下发：老客户端忽略这两个未知字段，退回「按航点动作」，所以升级服务端不会
    /// 让现场突然不开灯（航点动作仍然留在 `routeData` 里）。
    pub light_fill: bool,
    pub light_led: bool,
    /// 计划里自定义的「仅夜间」时段（`HH:MM`，允许跨零点，板端本地时间）。
    ///
    /// 两个都有才下发；缺省 = 用板端默认（`LIGHT_NIGHT_START`/`LIGHT_NIGHT_END`，
    /// 18:00-06:00）。客户端原样转给板端 `POST /api/lights` 的 `nightStart`/`nightEnd`，
    /// **判夜仍然只在板端**——平台/客户端只搬运「几点到几点算夜间」。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub light_night_start: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub light_night_end: Option<String>,
    /// 断点续跑：从第几个航点开始（0 基，对应 `routeData.points` 的下标）。
    ///
    /// 只有人工「从断点继续」（`tasks.resume_index`）才带；缺省 = 从起点跑。
    /// 客户端把 `routeData.points` 按这个下标切一刀——**本体路径里只写剩下的航点**，
    /// 之前走过的点不再重复执行。本轮 5009 的 `detail_index` 是切片后的下标，
    /// 客户端上报 `waypointIndex` / 本地动作表查询时必须加回这个偏移量。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_index: Option<i64>,
    /// 计划级定位容错：客户端**单次**载图重定位等收敛的上限（秒）。
    ///
    /// 以前硬编码 60s；走廊 / 长直道完整重定位经常要 60~120s，太短会把「慢」
    /// 当成「失败」。老客户端忽略本字段（仍用 60s），升级服务端不会让它变差。
    pub locate_timeout_secs: i64,
    /// 计划级定位容错：定位类失败后服务端**自动从断点重新派单**的次数。
    ///
    /// 客户端不需要这个值（重派由平台发起），下发给它是为了日志 / 排查时能看出
    /// 「这条任务允许几轮自愈」。
    pub locate_retries: i64,
}

/// 下发载荷中的地图绑定
#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct DispatchMap {
    /// 业务侧地图版本 ID，如 `ROS-MAP-3@v1.0`
    pub map_id: String,
    /// 本体地图目录名/路径（相对本体 map_root，客户端会用 4013 列表核对）
    pub map_path: String,
    /// 本体地图目录名（4013 `path` 的最后一段）
    pub map_dir: String,
    /// 1 = 2D 栅格, 3 = Route 路网
    pub map_type: u32,
    pub park_id: i64,
    pub map_name: String,
    pub version: String,
}

/// 服务端 → 客户端：任务取消/暂停
#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct TaskControlPayload {
    pub task_id: i64,
    pub task_code: String,
    pub action: String, // "pause" | "resume" | "cancel"
    pub reason: Option<String>,
    /// 这条计划最近一次执行时的**本体任务号**（`tasks.robot_task_id`，= 5009 `current.id`）。
    ///
    /// `cancel` 时它是客户端唯一的兜底手段：本地没有执行上下文（下发被门禁拒过 /
    /// 客户端重启过 / 上一轮已收尾）时，客户端手上一个任务号都没有，那发取消就只能
    /// 落到空处 —— 本体上的残留任务谁都收不掉，之后每次下发都被拒成
    /// 「本体正在执行上一轮任务」（2026-12-08 `TK-1208-34`：暂停态任务挂着，狗一厘米没动）。
    ///
    /// 本体任务号是 UUID、不会复用，拿它发 `5002` 最多拿到 `13896 task not found`，
    /// 误伤不了新一轮的任务。
    pub robot_task_id: Option<String>,
}

/// 服务端 → 客户端：远程指令
#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct CommandPayload {
    pub command: String,
    pub params: Option<Value>,
    pub issued_at: String,
}

/// 待执行命令（心跳响应中捎带）
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PendingCommand {
    pub cmd_type: String, // "task_dispatch" | "task_control" | "remote_command"
    pub payload: Value,
}

/// 连接中的设备会话信息
///
/// 目前连接池只保存广播发送端，本结构用于后续展示会话详情。
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct DeviceSession {
    pub device_id: String,
    pub device_name: Option<String>,
    pub connected_at: String,
    pub last_heartbeat: String,
}
