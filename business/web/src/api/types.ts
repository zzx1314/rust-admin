export interface ApiEnvelope<T> {
  code: number;
  msg: string;
  data: T;
}

export interface UserInfo {
  id: number;
  username: string;
  displayName: string | null;
  role: string;
  /** 关联的中台账号；本地服务账号为空 */
  zentaiUserId: number | null;
  zentaiUsername: string | null;
  isAdmin: boolean;
}

export interface LoginResponse {
  token: string;
  user: UserInfo;
}

export interface Park {
  id: number;
  parkCode: string;
  parkName: string;
  parkDescription: string | null;
  parkAddress: string | null;
  area: number;
  ownerName: string | null;
  parkType: string | null;
  status: string;
  color: string;
  /** 默认地图基线（路线未指定地图时用它）；绑定多张时这是其中一张 */
  mapVersionId: string | null;
  /** 园区**绑定**的地图（可多张，第一张是默认图，见 `park_map_bindings`） */
  mapVersionIds: string[];
  mapStatus: string;
  createdAt: string;
  updatedAt: string;
  zoneCount: number;
  deviceCount: number;
  taskCount: number;
  doneCount: number;
}

export interface Zone {
  id: number;
  parkId: number;
  parkName: string | null;
  zoneName: string;
  zoneType: string | null;
  frequency: string | null;
  status: string;
  deviceCount: number;
  createdAt: string;
  updatedAt: string;
}

export interface Device {
  id: number;
  deviceId: string;
  model: string | null;
  parkId: number | null;
  parkName: string | null;
  zoneId: number | null;
  zoneName: string | null;
  status: string;
  battery: number;
  /** 联网信号强度（0-100，板端 WiFi SIGNAL / 4G CSQ 折算，客户端随心跳上报）：0 = 未上报 */
  signal: number;
  /** 信号来源：wifi / cellular（4G）/ null（老客户端或没连网） */
  signalSource: "wifi" | "cellular" | null;
  temperature: number;
  /** 今日运行时长（分钟，服务端按心跳实际间隔累计，本地自然日重置） */
  runtimeMinutes: number;
  /** 累计里程（公里，服务端按设备上报的米读数增量累计，本体重启不回退） */
  odometer: number;
  position: string | null;
  /** 本体当前朝向（度，地图系：0° = +X、逆时针为正，[0,360)，1 位小数）：
   * null = 老客户端 / 还没收到可信位姿。实时打点用它设新航点的「到点朝向」。 */
  heading: number | null;
  currentTaskName: string | null;
  lastHeartbeat: string | null;
  firmware: string | null;
  deviceIp: string | null;
  /** 当前远程接管人；为空表示无人接管 */
  teleopHolder: string | null;
  teleopAt: string | null;
  /** 本体链路是否在线；false 时电量/温度等是模拟值，不可当真实数据展示 */
  bodyOnline: boolean;
  /** 客户端工作模式：robot（接本体）/ sim（纯模拟）/ null（未上报） */
  runMode: "robot" | "sim" | null;
  /** 充电状态：本体 1315 上报（不是按电量猜的） */
  charging: boolean;
  /** 本体工作模式：1315 `mode`（协议里的 MachineStatus），如 remote / auto */
  robotMode: string | null;
  /** 定位状态：100 正常 / 121 重定位中 / 122 定位丢失 / 210 定位失败 / 255 未上报 */
  locStatus: number;
  /** 机器人当前生效地图（业务侧 mapId）；为空表示未上报或未载图 */
  activeMapId: string | null;
  /** 设备管理里人工选定的园区地图；为空 = 跟随园区默认地图基线 */
  mapVersionId: string | null;
  /** 控制源：0 未知 / 1 APP / 2 SDK / 3 其他（含硬件遥控器） */
  ctrlSource: number;
  /** RoamerX 控制权被**其他客户端**持有时的 `client_id`（1205 / 1523）：
   * null = 本端持有 / 无人持有 / 还没收到通知。与 `ctrlSource` 互补：
   * 官方 App 走 control 通道抢权时固件可能仍报 1，平台按 ctrlSource=3 看不到。 */
  ctrlOwner: number | null;
  /** 控制权**确实像**被外部抢占（服务端结论，心跳每帧重算）：
   * 我们自己的任务在跑、或任务刚结束 / 刚返回起点（本体还没把导航能力交回来，
   * 60s 宽限）时也会报 ctrlSource=3，但 ctrlPreempt=false。
   * 前端只按这个字段弹「控制权不在平台」/ 标「控制权被占用」；
   * ctrlSource 仍是原始读数（遥控 / 下发的门禁照旧按它拦）。 */
  ctrlPreempt: boolean;
  /** 强制接管中：遥控器断电但本体仍报 ctrlSource=3，二次确认后跳过了这条门禁 */
  teleopForce: boolean;
  /** 运动状态：1315 `motion_status`（卧倒时摇杆走不动） */
  motionStatus: string | null;
  /** 1315 `estop.software`：软件急停是否按下 */
  estopSoftware: boolean | null;
  /** 1207 `sdk_node`：本体算法节点是否就绪 */
  sdkNodeAvailable: boolean | null;
  createdAt: string;
  updatedAt: string;
}

/** 本体自己规划的一条路径（`1405` 局部 / `1407` 全局） */
export interface BodyPathTrack {
  /** `map` = 能叠在栅格地图上；`odom` = 不能（会整体偏掉）；null = 没有数据 */
  frame: string | null;
  /** 路径点，地图米制 `[[x, y], …]` */
  points: [number, number][];
  /** 这条路径最后一次更新（本地时间） */
  at: string | null;
}

/**
 * 本体**自己**规划的路径 + 执行期位姿（`GET /devices/{id}/path`）。
 *
 * 我们下发的航点只是「计划直连」，本体真正绕障后的路径在这里。数据是设备客户端
 * 1Hz 推上来的进程内缓存（不落库），任务终态 / 设备离线即清；拿不到时
 * `points` 是空数组（老客户端 / 不推 `1405`、`1407` 的固件）。
 */
export interface BodyPath {
  deviceId: string;
  /** 这条路径属于哪个业务任务；任务号对不上时后端返回空 */
  taskCode: string | null;
  /** 本体当前那条导航任务号（同一业务任务可能分几段下发） */
  navTaskId: string | null;
  global: BodyPathTrack;
  local: BodyPathTrack;
  /**
   * 执行期位姿：比心跳（默认 10s）新得多。
   *
   * ⚠️ `yaw` 是**地图系**弧度：+X 为 0、逆时针为正（栅格 y 轴向上）。画到画布上
   * （y 轴向下、SVG `rotate()` 顺时针为正）必须经
   * `utils/coords.ts::mapYawToCanvas` 翻符号，不能直接喂 `rotate()`。
   */
  pose: { x: number; y: number; yaw: number; at: string | null } | null;
}

/** 遥控摇杆三轴，取值 -1 ~ 1 */
export interface TeleopAxes {
  forward: number;
  strafe: number;
  turn: number;
  speed?: number;
}

/** 设备指令下发结果（`POST /devices/{id}/command` 与任务详情的「呼叫」共用） */
export interface DeviceCommandResult {
  deviceId: string;
  command: string;
  dispatchedAt: string;
  /** `false` = 设备客户端没连上（指令没送达，不要当成功） */
  wsDelivered: boolean;
  teleopHolder?: string | null;
  forced?: boolean;
}


/** 本体动作机器码（协议 1302 有对应 cmd 码值的动作） */
export type DeviceAction =
  | "stand_up"
  | "lie_down"
  /** 1302 cmd=13：锁定（驻车）；现场固件待实测 */
  | "lock"
  /** 1302 cmd=19：步态行走（`gait`）；锁定的解锁候选 */
  | "gait_walk"
  | "emergency_stop"
  /** 1302 cmd=1：清 estop.software（现场 X30-Pro 无物理急停按钮，只能靠它解锁） */
  | "clear_emergency_stop"
  | "light_on"
  | "light_off"
  /** 1302 cmd=60：通用模式（1304 摇杆的 lx/ly 只有在这个模式下生效） */
  | "generic_mode"
  /** 1302 cmd=61：原地模式 */
  | "in_place_mode"
  /** 1302 cmd=62：导航模式 */
  | "navigation_mode"
  /** 1302 cmd=110 / 111：避障开关（感知降级时规划器会误判终点附近有障碍） */
  | "avoid_on"
  | "avoid_off";

export interface Task {
  id: number;
  taskCode: string;
  taskName: string;
  taskType: string | null;
  executeMode: string | null;
  /**
   * 结束动作（返航开关）：null = 跟随路线；`none` = 原地待命；
   * `return_to_start` / `return_to_charge`，见 `utils/constants.ts::END_ACTIONS`。
   */
  endTask: string | null;
  /**
   * 计划级「自动开灯」的两盏灯：勾了就**以计划为准**——航点动作的到点开灯 / 离开关灯
   * 不再生效，灯从任务开始亮到终态 / 取消。两盏都不勾 = 沿用航点动作。
   */
  lightFill: boolean;
  lightLed: boolean;
  /**
   * 计划级「仅夜间自动开灯」：`true` = 上面那两盏灯只在夜间时段开。
   *
   * 夜间判定在**板端**（板子本地时间），平台/客户端只把开关和时段转下去。
   */
  lightNightOnly: boolean;
  /**
   * 计划里自定义的夜间时段（`HH:MM`，可跨零点）；两个都为 `null` = 用板端默认
   * （`LIGHT_NIGHT_START` / `LIGHT_NIGHT_END`，默认 18:00-06:00）。
   */
  lightNightStart: string | null;
  lightNightEnd: string | null;
  /**
   * 计划级定位容错：定位类失败后**自动从断点重新派单**的次数（0~10）。
   *
   * 一次重试 = 一条完整下发（客户端重新载图定位，有断点就从断点继续），覆盖两种现场：
   * ① 长直道 / 特征重复路段**起步**时定位不收敛（无断点 → 从起点重跑）；
   * ② 巡检**途中**定位失效（有断点 → 从最后一个到达的航点继续）。
   * 0 = 不自动重试。
   */
  locateRetries: number;
  /** 计划级定位容错：客户端**单次**载图重定位等收敛的上限（秒，10~600）。 */
  locateTimeoutSecs: number;
  /** 本轮已经自动重试过几次（人工下发 / 任务完成清零） */
  locateRetryCount: number;
  /**
   * 航点异常策略（`routeData.points[].onFail`）的记账：**本轮**下发的起点航点（0 基）。
   *
   * 「跳过继续」靠它往前走（目标点 = `max(resumeIndex, waypointRoundStart)`），
   * 否则同一轮的第二条异常上报会把断点算回被跳过的点，原地打转。
   */
  waypointRoundStart: number;
  /** 正在按「重试 N 次」重试的航点（0 基）；`null` = 没有在重试 */
  waypointRetryPoint: number | null;
  /** 该航点已经自动重试过几次（同一航点累加，换点归零，人工下发 / 任务完成清零） */
  waypointRetryCount: number;
  /**
   * **连续失败次数**（迁移 044）：只在「执行中 → 异常」这一跳 +1，超熔断窗口重算，
   * 任务「已完成」清零。与 `locateRetryCount` / `waypointRetryCount` 的区别：
   * 那两个是**预算**（拖回待执行会清零），这个是**计划健康度**。
   */
  failStreak: number;
  /** 这一串连续失败的第一条时间；`null` = 没有失败记录 */
  failStreakStartedAt: string | null;
  /** **本轮**平台已经自动重派过几次（人工下发 / 任务完成清零），卡片上直接展示 */
  autoRetryCount: number;
  /** 最近一次自动重派的时间 */
  autoRetryAt: string | null;
  /**
   * **本轮**按航点异常策略「跳过继续」跳过了几个航点（迁移 045）。
   *
   * 与 `autoRetryCount` 是两个问题：那个是「平台又跑了一遍」，这个是「这一轮有几个
   * 航点的作业没做」。任务「已完成」**不清零**——「跑完了但有 2 个点没做」正是最容易被
   * 读成「全都做了」的那句话；人工下发 / 拖回待执行才清零。
   */
  skippedWaypoints: number;
  /**
   * 本轮被跳过的航点下标（0 基，`routeData.points` 下标；迁移 046）。
   *
   * 数量只能提示「少了作业」，要对到地图上必须知道是哪几个点：
   * 任务实时地图把它们标成红圈 + 斜杠（图例「已跳过（作业未执行）」）。
   */
  skippedWaypointIndexes: number[];
  level: string | null;
  deviceId: number | null;
  deviceCode: string | null;
  parkId: number | null;
  parkName: string | null;
  zoneId: number | null;
  zoneName: string | null;
  routeId: number | null;
  routeCode: string | null;
  routeName: string | null;
  /** 每天的执行窗口（`HH:MM`，允许跨零点）；由时间选择器写入，不再手填 */
  planStart: string | null;
  planEnd: string | null;
  /** 周期日：`1,2,3,4,5`（1=周一 … 7=周日）；null / 空 = 每天 */
  scheduleDays: string | null;
  /** 最近一次「到点自动下发」的日期（`YYYY-MM-DD`），同一天不会重复跑 */
  lastDispatchedOn: string | null;
  /**
   * 发布状态：`草稿` / `已发布`。
   *
   * **只有「已发布」的计划才会到点自动执行**：草稿只保存，建计划不顺手下发、
   * 扫描器跳过、设备上线也不补发（人工「开始执行」仍可跑）。
   * 与执行状态 `taskStatus` 是两回事，见 `utils/constants.ts::PUBLISH_STATUSES`。
   */
  publishStatus: string;
  /** 最近一次发布的时间（撤回不清空） */
  publishedAt: string | null;
  taskStatus: string;
  progress: number;
  /**
   * 最近一次上报的「已到达航点」0 基下标（`waypointIndex` = 5009 的 `detail_index`）。
   * 只用于「中断后从哪继续」，不参与下发。
   */
  lastWaypointIndex?: number | null;
  /**
   * 断点续跑：下次下发从这个航点（0 基，`routeData.points` 下标）开始。
   *
   * `null` = 从起点跑。任务报「异常」时由服务端按「最后一次到过的航点」记下，
   * 人工确认修复后点「从 Pn 继续」（`dispatch` 带 `resume`）才会生效；
   * 跑完 / 拖回待执行 / 重新下发都会清掉。
   */
  resumeIndex?: number | null;
  dispatchPolicy: string | null;
  description: string | null;
  /** 智航 Pro 本体侧任务标识 */
  robotTaskId: string | null;
  /** 智航 Pro 执行阶段（mapping.* / navigation.* / patrol.* / recharge.* …） */
  robotStage: string | null;
  robotUpdatedAt: string | null;
  /**
   * **下发时**的路线快照（服务端在真正发 `task_dispatch` 前冻结，迁移 048）。
   *
   * 地图 / 事件文案要画的是「这条任务收到的那份坐标」，不是 `routes` 里现在那份：
   * 路线可以在发布后继续拖点 / 换朝向 / 重排，而任务的规划线、狗点位、跳过航点下标
   * 都是按下发时的坐标算的（2026-12-14 现场：路线 11:29 改过，回看 11:15 那轮就像
   * 「规划只到半路 / 狗没走到航点」——其实旧 P1 与新 P1 差了 6.3 m）。
   * `null` = 老任务 / 临时路径（没绑路线），前端退回当前路线。
   */
  routeSnapshot?: RouteSnapshot | null;
  /**
   * 路线快照的轻量版本号（迁移 050）：每次真正下发写下快照就 +1（0 = 从没冻结过）。
   *
   * `/tasks` 列表只带这个数字、不带整份 `routeSnapshot`；详情 / 监控弹窗打开期间
   * 5s 轮询拿它与自己已加载的版本比对，变了就重取 `/tasks/{id}` 换掉地图上的路线
   * （否则弹窗开着期间又下发了一轮，页面还是旧坐标、狗已经按新坐标在跑）。
   */
  routeSnapshotVersion?: number;
  /** 验收任务对应的原巡检计划（普通任务为空） */
  verifySourceTaskId?: number | null;
  /** 验收任务只执行的航点下标（0 基，routeData.points） */
  verifyPoints?: number[];
  /** 验收任务只执行的航段下标（0 基；最后一个点下标 = 返航段） */
  verifyLegs?: number[];
  createdAt: string;
  updatedAt: string;
}

export interface RoutePointAction {
  type: string;
  param?: string;
  trigger?: string;
  threshold?: string;
  retry?: number;
  /*
   * 下面的 `scene` / `labels` / `checkType` / `expectCount` / `alertOn` /
   * `notifyWhenOk`（及兼容旧字段 `alertWhenMissing` / `notifyWhenCountOk`）
   * 都是「AI 识别」专用，**航点动作与航段动作共用**：
   * 航点 = 到点开窗、离开航点关；航段 = 起步（离开起点航点）开窗、到达下一个航点关。
   */
  /**
   * 「AI 识别」专用：背包模型场景（Agent 的 `task`，如 `fire`）。
   * 来自「实时视频 → AI 识别」的模型目录；为空时服务端按 `param` 里的中文关键词匹配。
   */
  scene?: string;
  /**
   * 「AI 识别」专用：推理引擎。`local`（默认，板端 RKNN）/ `cloud`（云端视觉大模型）/
   * `hybrid`（本地先筛：没检出或置信度高不请求云端，命中但置信度低才发云端确认）。
   * 云端 / 混合引擎复用同一 `scene` 的类别目录；不写 = `local`。
   */
  aiEngine?: "local" | "cloud" | "hybrid";
  /**
   * 「AI 识别」专用：云端模型名（`aiEngine` 为 `cloud` / `hybrid` 时生效）。
   * 空 / 不写 = 板端默认 `DASHSCOPE_MODEL`（默认 `qwen3.8-omni-flash`）。
   */
  aiCloudModel?: string;
  /**
   * 「AI 识别」专用（云端 / 混合引擎）：自定义标签说明 `{标签: 补充说明}`。
   * 写进云端提示词当判定依据；云端返回的「判断原因」会随企业微信 / 工单告警展示。
   */
  aiLabelNotes?: Record<string, string>;
  /**
   * 「AI 识别」专用：勾选的识别类别（Agent 的 label `name`，与实时视频下发一致）。
   * 为空表示该场景的全部类别。
   */
  labels?: string[];
  /**
   * 「AI 识别」专用：任务类型。
   *
   * - `exist`：检测是否存在——找到目标就存证/上报，不判数量；
   * - `count`：检测数量是否正确——还要核对数量，不一致（含「一个都没找到」）告警。
   *
   * 老数据没有这个字段时后端按「有没有 `expectCount`」推断。
   */
  checkType?: "exist" | "count";
  /**
   * 「AI 识别」专用：检查目标数量（`checkType: "count"` 时必填）。
   *
   * 由板端把 AI 检出的目标数与它比对，不一致时上报数量告警（告警中心 + 企业微信）。
   */
  expectCount?: number | null;
  /**
   * 「AI 识别」专用（仅 `checkType: "exist"`）：告警条件，**二选一**。
   *
   * - `present`（默认）：检出目标即告警（适合「不该出现」的目标：明火、消防通道占用）；
   * - `missing`：看满停留时长仍零检出才告警（适合「必须有」的目标：灭火器、气体钢瓶），
   *   命中只写任务时间线，**不落告警、不建工单、不推告警群**。
   *
   * 老数据没有这个字段时按 `alertWhenMissing === true` 映射为 `missing`。
   */
  alertOn?: AiAlertOn;
  /**
   * 「AI 识别」专用：**未触发告警**时也通知企业微信（巡视正常回执）。
   *
   * 存在性任务：`present` 模式看满停留零检出 / `missing` 模式检出了目标；
   * 数量任务：数量一致（老字段即 `notifyWhenCountOk`）。
   * 只发企业微信群消息，**不落告警、不派单、不建工单**。
   */
  notifyWhenOk?: boolean;
  /** @deprecated 老字段，等价于 `alertOn: "missing"` */
  alertWhenMissing?: boolean;
  /** @deprecated 老字段，等价于 `notifyWhenOk`（仅数量任务） */
  notifyWhenCountOk?: boolean;
  /**
   * 「AI 识别」专用：同时用哪几路相机识别（**多选**，`dogcam` / `cam0`~`cam3`）。
   *
   * - `dogcam` = 机器狗前置可见光（板端默认，走当前分辨率档位）；
   * - `cam0`~`cam3` = 背包四路 USB（左前 / 右前 / 右后 / 左后）；
   * - 红外 `dog-ipcam` 不参与 AI（板端 `DETECT_ALLOWED_CAMS` 里没有它）；
   * - 最多 5 路（`AI_CAMERA_MAX`），板端 NPU 单模型分时轮询：每路帧率 ≈ 3 fps / 路数。
   *
   * **不配（空数组）/ 老数据 = 不指定**：服务端不下发 `cams`，板端用它当前那几路
   * （`DETECT_CAMS`，或操作员在「实时视频」里手动切的）——平台不会把操作员切好的
   * 那一路每次都改回前置。前置被遮挡 / 朝墙时，靠这个字段把识别换到背包相机。
   */
  aiCameras?: string[];
  /**
   * 「AI 识别」专用：识别用的单路相机（**历史字段**，老客户端 / 老后端只认它）。
   *
   * 新编辑器写 `aiCameras`（+ 这里的首路，给老版本兜底）。读的时候以数组为准，
   * 数组为空 / 不存在时才回退到这个字段。
   */
  aiCamera?: string;
  /**
   * 「AI 识别」专用（仅**航段**）：目标占比过滤开关（默认 `false`）。
   *
   * 开启后只保留「画框面积 / 整帧面积」在 [`aiLegMinBoxRatio`, `aiLegMaxBoxRatio`] 内的目标
   * （存在性 / 数量任务都过滤）；关 = 不过滤（老路线行为不变）。
   */
  aiLegBoxRatioEnabled?: boolean;
  /**
   * 「AI 识别」专用（仅**航段**）：目标占比过滤下限（占整帧面积比例，默认 `0.02`，0~0.95）。
   * 只在 `aiLegBoxRatioEnabled` 打开时生效。
   */
  aiLegMinBoxRatio?: number;
  /**
   * 「AI 识别」专用（仅**航段**）：目标占比过滤上限（占整帧面积比例，默认 `1`，5%~100%）。
   * 只在 `aiLegBoxRatioEnabled` 打开时生效。
   */
  aiLegMaxBoxRatio?: number;
  /**
   * 「AI 识别」专用（仅**航段**）：近距离判定方位（默认 `bottom`）。
   *
   * 画框进入所选方位的近距范围（`aiLegNearFraction`，默认 1/3）才算近距离目标：
   * - `bottom`：底边进入画面下方（`y2 >= 高度 × (1 - fraction)`，历史默认）；
   * - `top`：顶边进入画面上方（`y1 <= 高度 × fraction`）；
   * - `left`：左边进入画面左方（`x1 <= 宽度 × fraction`）；
   * - `right`：右边进入画面右方（`x2 >= 宽度 × (1 - fraction)`）。
   */
  aiLegNearZone?: AiLegNearZone;
  /**
   * 「AI 识别」专用（仅**航段**）：近距离判定范围（占画面该轴比例，默认 1/3，
   * 允许 5%~95%）。缺省 / 非法回落 1/3（老路线行为不变）。
   */
  aiLegNearFraction?: number;
  /**
   * 「AI 识别」专用（仅**航段**）：采集 / 上报间隔（秒，默认 `10`）。
   * 同一类别的近距离目标按这个间隔采集上报（`0` = 不按时间抑制）。
   */
  aiLegAlertInterval?: number;
  /**
   * 开**补光灯**（背包板 GPIO，经板端 Agent `/api/lights`）。
   *
   * 与 AI 识别无关：不配 AI 动作也能只开灯。**开关灯时机看挂在哪儿**：
   * - 航点动作（`points[].actions[]`）：到点开，离开航点 / 任务结束时关；
   * - 航段动作（`legs[].actions[]` / `returnLeg.actions[]`）：**离开起点航点（起步）才开**，
   *   **走完这一段**（到达下一个航点）关，行进途中一直亮着。到点那一刻不开——
   *   这个航点还要跑 AI 识别 / 拍照 / 停留，亮灯会污染识别画面与存证图。
   *
   * 计划里勾了「自动开灯」时以计划为准（这里不生效）；勾了「仅夜间」时只有夜间时段才真的开。
   */
  lightFill?: boolean;
  /**
   * 开 **LED 灯带**（板端 Agent 拉起厂商的 `test_rgbrun`，行为是循环闪烁）。
   *
   * 同上：航点 = 到点开 / 离开关，航段 = 起步开 / 走完这一段关；计划「自动开灯」勾上时
   * 以计划为准，「仅夜间」勾上时只在夜间开。
   */
  lightLed?: boolean;
  /**
   * 「录像采集」专用：这个航点录多久（秒，3~300，默认 15）。
   *
   * 板端 Agent 到点起 ffmpeg（本机 mediamtx 的 dogcam），离开航点就停；
   * 老数据没有这个字段时服务端/客户端从 `param` 文本里读（「1080P / 25fps / 15s」）。
   */
  recordSeconds?: number;
  /**
   * 「录像采集」（航点 / 航段都算）专用：录哪几路（可多选）。
   *
   * 可选 `dogcam`（正前 / 机器狗前置）、`cam0`~`cam3`（背包四路 USB：左前 / 右前 /
   * 右后 / 左后）、`dog-ipcam`（红外）。板端**每一路一个 ffmpeg + 一个 mp4**，
   * 回传后任务详情里按相机区分。不配（空）/ 老数据 = 板端默认源（`dogcam`）。
   */
  recordCameras?: string[];
  /**
   * 航段「录像采集」专用：板端切片长度（秒，30~1800，默认 300）。
   *
   * 航段录像是**段级**的：起步（离开起点航点）开录、到达下一个航点停；
   * 一段路可能十几分钟，按这个长度切 mp4，客户端逐段回传到平台，
   * 弱网断一段只重传一段。老数据里的「全程录像」动作走同一份字段、同一套段级语义。
   *
   * （2026-11-26 之前它是「整条任务一条流」，且多段只认第一段——已废弃。）
   */
  recordSegmentSeconds?: number;
  /**
   * 「语音播报」专用：要说的话（**真正被念出来的文本**，不是动作参数）。
   *
   * 板端聆思 TTS 的固件限制：不能有空格，只认中文汉字 + 中文标点 + 数字，
   * 中文 ≤30 字、总长 ≤40（与 `backend/speak.py`、`client/src/actions/speak.rs` 同一份规则）。
   * 为空时不会播报（老数据的 `param` 只是动作库占位名，不会被念出来）。
   */
  speakText?: string;
  /**
   * 「语音播报」专用：循环播报时长（秒，0~600）。
   *
   * - `0` / 不配 = 只播一次（航点到达播一声就完；航段起步时播一次）；
   * - `>0` = 循环播报这么久，板端到点自动停；**航点离开 / 航段走完 / 任务终态 /
   *   取消**时客户端会提前 `call stop`（循环里狗走了不能还在原地喊）。
   *
   * 计时起点看动作挂在哪儿：航点动作 = 到点；航段动作 = **起步（离开起点航点）**——
   * 到点那一刻狗还在跑这个航点的任务（AI 识别 / 拍照 / 停留），那时开播会让停留
   * 先把循环时长吃掉，现场听到的也是「人还没走、话已经说完」。
   */
  speakSeconds?: number;
  /**
   * 「可见光拍照」专用：抓拍源。
   *
   * - `dogcam`（默认）= 机器狗前置可见光（走当前分辨率档位）；
   * - `cam0`~`cam3` = 背包四路 USB 相机（左前 / 右前 / 右后 / 左后）；
   * - `dog-ipcam` = 红外。
   *
   * 板端 Agent 从本机 mediamtx 抓 JPEG（不碰 v4l2）；不配就用板端
   * `PHOTO_SOURCE_CAM`（默认 dogcam）。
   */
  photoCamera?: string;
  /**
   * 「可见光拍照」专用：这个航点抓几张（1~5，默认 1）。
   *
   * 多帧按板端 `PHOTO_FPS`（默认 2fps）拉开，用来避开运动模糊；
   * 张数越多上传越慢，一般 1 张够用。
   */
  photoFrames?: number;
  /**
   * 「红外测温」专用：告警阈值（℃，`-20`~`400`，默认 65）。
   *
   * 板端到点读热成像模组的区域温度，读数 ≥ 阈值就上报（客户端 `over`）→
   * 平台落告警 + 走统一出口（自动建单 / 企业微信）。高于 150℃ 时板端自动把
   * 模组切到高量程（0~400℃）。老数据只有 `threshold` 文案（`> 65℃ 生成告警`），
   * 客户端 / 编辑器都从里面抠数字兜底。
   */
  thermalThreshold?: number;
  /**
   * 「红外测温」专用：测温区域（`0`~`9`；`null` / 不配 = 全屏最高温）。
   *
   * 区域是热成像模组自己的配置（在模组页面画），平台只按编号读；
   * 指定的区域在模组上不存在时板端回 `ok=false`，只记日志、不影响巡检。
   */
  thermalRegion?: number | null;
}

/**
 * 巡检录像（航点 / 航段「录像采集」）。
 *
 * 板端 Agent 落 mp4 → 设备客户端回传 → 任务详情「任务录像」播放 / 下载。
 * `scope = "point"` 是航点录像（`pointIndex` = 航点下标）；
 * `"leg"` 是航段录像（`pointIndex` = **起点航点下标**，`pointName` 形如「航段 3→4」）；
 * `"task"` 是 2026-11-26 之前的老「全程录像」（整条任务一条流，只在老数据里出现）；
 * `"ai_mark"` 是 AI 数量核对的**带框标记视频**（异步回传，企业微信只发观看链接）。
 */
export interface TaskRecording {
  id: number;
  taskId: number | null;
  taskCode: string;
  deviceCode: string;
  planId: string | null;
  pointIndex: number;
  pointName: string | null;
  /**
   * `point` = 航点录像；`leg` = 航段录像（段级：起步 → 下一个航点）；
   * `task` = 老「全程录像」（整条任务一条流，仅老数据）；
   * `ai_mark` = AI 数量核对带框标记视频（异步回传）
   */
  scope: "point" | "leg" | "task" | "ai_mark";
  /**
   * 录像源相机（`dogcam` / `cam0`~`cam3` / `dog-ipcam`）。
   *
   * 多选录像时同一航点会有多段，各带自己的相机名；老数据默认 `dogcam`。
   */
  camera: string;
  fileName: string;
  fileSize: number;
  /** 录像时长（秒） */
  durationSec: number;
  startedAt: string | null;
  endedAt: string | null;
  createdAt: string;
}

/**
 * 航点照片（路线动作「可见光拍照」）。
 *
 * 板端 Agent 抓 JPEG → 设备客户端回传 → 任务详情「任务照片」查看 / 下载 /
 * 批量导出。照片**不进中台「媒体资源」**：那边是 AI 存证的训练图，
 * 留存量级与消费方都不一样（与录像同一条理由）。
 */
export interface TaskPhoto {
  id: number;
  taskId: number | null;
  taskCode: string;
  deviceCode: string;
  planId: string | null;
  pointIndex: number;
  pointName: string | null;
  /** 抓拍源：`dogcam` / `cam0`~`cam3` / `dog-ipcam` */
  camera: string;
  fileName: string;
  fileSize: number;
  /** 板端抓拍时刻（板子本地时间） */
  capturedAt: string | null;
  createdAt: string;
}

/** AI 识别的两类任务：检测是否存在 / 检测数量是否正确 */
export type AiCheckType = "exist" | "count";

/** 存在性任务（`checkType=exist`）的告警条件：检出告警 / 未检出告警 */
export type AiAlertOn = "present" | "missing";
/** 航段「AI 识别」近距离判定方位（`aiLegNearZone`）：画面上/下/左/右的近距区域 */
export type AiLegNearZone = "bottom" | "top" | "left" | "right";

export interface RoutePoint {
  name: string;
  x: number;
  y: number;
  dwell: number;
  /**
   * 到点后机身转过头对准的偏航角（度），0° = 地图 +X 方向。
   *
   * 下发链路：`heading` →(`Pose::new(x, y, heading.to_radians())`) → 本体路径点的
   * `orientation` 四元数（只有 yaw，roll/pitch 恒 0）。**不是云台角度**——
   * 本体协议没有云台/PTZ 指令，这里转的是整只狗。
   */
  heading: number;
  /**
   * 朝向口径：`auto` = 自动朝向下一个航点（保存 / 下发时按几何重算 `heading`），
   * 缺省 / `manual` = 手动（用 `heading` 的绝对角度，历史路线就是这个行为）。
   */
  headingMode?: "auto" | "manual";
  /**
   * 异常策略：本体没能完成这个航点时怎么办。
   *
   * - `跳过继续`：从下一个航点接着跑；
   * - `重试 N 次`：从这个航点（断点）重跑最多 N 次；
   * - `终止任务`：任务报「异常」等人工处理，**缺省 / 历史数据就是这个行为**。
   *
   * 中文短句是历史口径（老数据里已经存着 `"跳过继续"` / `"重试 2 次"`），
   * 解析见 `utils/failPolicy.ts`；消费方是**业务平台**（按断点重新下发），
   * 客户端 / 板端不读它。
   */
  onFail?: string;
  /**
   * 是否跳过这个航点（`true` = 下发时剔除，不下发给设备 / 客户端）。
   *
   * 与 `onFail = 跳过继续` 不同：那是运行期失败后的兜底，这是**编排期**就排除；
   * 平台 `dispatch::build_dispatch_payload` 会把这个点连同它的动作与出发航段删掉，
   * 剩余航点下标重新从 0 开始。缺省 / `false` = 正常下发。
   */
  skip?: boolean;
  actions: RoutePointAction[];
}

export interface RouteLeg {
  speed: number;
  actions: RoutePointAction[];
}

/**
 * 任务下发时冻结的路线快照（`tasks.route_snapshot`，迁移 048）——服务端在真正发
 * `task_dispatch` 前写入，和客户端收到的 `routeData` 是同一份坐标。
 *
 * 任务地图 / 事件文案用它，**不用** `routes` 里现在那份：路线发布后还能继续编辑。
 */
export interface RouteSnapshot {
  routeId?: number | null;
  routeCode?: string | null;
  routeName?: string | null;
  /** 下发时绑定的业务地图 ID（`ROS-MAP-…@v1.1`）：地图米制坐标就是按它换算的 */
  mapVersionId?: string | null;
  /** 下发并重算过 `auto` 朝向的路线数据 */
  routeData?: unknown;
  frozenAt?: string;
}

export interface RouteData {
  schemaVersion: number;
  /**
   * 坐标语义：`map` = 航点 x/y 是地图坐标系下的米（schema v3）。
   * 缺失说明是历史数据（800×460 画布像素），服务端拒绝下发。
   */
  coordFrame?: "map";
  loop: string;
  points: RoutePoint[];
  legs: RouteLeg[];
  returnLeg: RouteLeg | null;
}

export interface Route {
  id: number;
  routeCode: string;
  routeName: string;
  parkId: number | null;
  parkName: string | null;
  zoneId: number | null;
  zoneName: string | null;
  status: string;
  version: string;
  loopMode: string;
  defaultSpeed: number;
  routeDescription: string | null;
  routeData: string | null;
  pointCount: number;
  distanceM: number;
  durationS: number;
  batteryPct: number;
  publishedAt: string | null;
  mapVersionId: string | null;
  mapStatus: string | null;
  createdAt: string;
  updatedAt: string;
  usedTaskCount: number;
}

export interface MapVersion {
  id: string;
  /** 归属园区；`null` 表示还没绑定园区的设备地图 */
  parkId: number | null;
  parkName: string | null;
  /** 采集这张地图的设备编号 */
  deviceCode: string | null;
  mapName: string;
  version: string;
  frameId: string | null;
  crs: string | null;
  origin: string | null;
  resolution: string | null;
  floors: string | null;
  roadCount: number;
  noGoCount: number;
  status: string;
  mapHash: string | null;
  mapWidth: number | null;
  mapHeight: number | null;
  note: string | null;
  publishedAt: string | null;
  createdAt: string;
  source: string;
  sourceId: string | null;
  fileName: string | null;
  filePath: string | null;
  fileSize: number | null;
  ownerUserId: number | null;
  ownerUsername: string | null;
  sourceRef: string | null;
  routeCount: number;
  taskCount: number;
}

export interface BackendMap {
  id: number;
  mapName: string;
  /** 归属园区编码（业务库 parks.park_code，中台只存不校验） */
  parkCode: string | null;
  /** 归属园区名称 */
  parkName: string | null;
  fileName: string | null;
  filePath: string | null;
  fileFormat: string | null;
  fileSize: number | null;
  remarks: string | null;
  mapVersion: string | null;
  frameId: string | null;
  crs: string | null;
  mapOrigin: string | null;
  resolution: string | null;
  floors: string | null;
  roadCount: number | null;
  nogoCount: number | null;
  mapStatus: string | null;
  mapHash: string | null;
  publishTime: string | null;
  mapWidth: number | null;
  mapHeight: number | null;
  createTime: string | null;
  /** 中台 dog_map.user_id（地图归属用户） */
  userId: number | null;
  ownerUsername: string | null;
}

export interface MapRefRoute {
  id: number;
  routeCode: string;
  routeName: string;
  status: string;
  version: string;
  pointCount: number;
}

export interface MapRefTask {
  id: number;
  taskCode: string;
  taskName: string;
  taskStatus: string;
  routeId: number | null;
}

export interface MapRefs {
  map: MapVersion;
  routes: MapRefRoute[];
  tasks: MapRefTask[];
  deviceCount: number;
}

export interface MapRaster {
  mapId: string;
  image: string;
  resolution: string | null;
  origin: string | null;
  width: number;
  height: number;
}

/**
 * 中台地图上的「标注」点位（垃圾桶 / 消防栓 / 灭火器 / 其他）。
 *
 * 只存在中台（`dog_map_marker`），不在地图包里、也不下发本体；业务平台按
 * `map-versions/{id}/markers` 只读取来画在路线上。`x` / `y` 是**栅格像素坐标**
 * （左上角原点、y 向下），与中台编辑器一致。
 */
export interface MapMarker {
  id: number;
  markerType: string;
  markerName: string | null;
  x: number;
  y: number;
  remarks: string | null;
}

export interface Alert {
  id: number;
  alertCode: string;
  level: string;
  content: string;
  deviceId: number | null;
  deviceCode: string | null;
  parkId: number | null;
  parkName: string | null;
  status: string;
  occurredAt: string;
  handledAt: string | null;
  createdAt: string;
  /** 派单到的责任人（按当班排班匹配，见 server/src/alert/alert_flow.rs） */
  staffId: number | null;
  assignee: string | null;
  /** 自动生成的工单；非空表示这条告警已经派过单 */
  workOrderId: number | null;
  /** 工单编号（`WO-1115-01`） */
  workOrderCode: string | null;
  /** 派单依据：当班排班 SH-001（早班 08:00 - 16:00）/ 园区负责人 / 当天没有排班… */
  assigneeNote: string | null;
}

/** 分页列表的返回值（`GET /api/alerts` 这类服务端分页接口） */
export interface Paged<T> {
  items: T[];
  /** 过滤后的总条数（不受分页影响） */
  total: number;
  page: number;
  pageSize: number;
}

/** 企业微信推送记录（`notifications` 表） */
export interface NotificationRecord {
  id: number;
  channel: string;
  refType: string;
  refId: number | null;
  level: string;
  dedupeKey: string | null;
  payload: string;
  status: string;
  attempts: number;
  lastError: string | null;
  createdAt: string;
  sentAt: string | null;
}

/** 测试消息的同步结果：成功/失败都带企业微信原文 */
export interface NotifyTestResult {
  sent: boolean;
  message: string;
  webhook: string | null;
}

/**
 * 企业微信 webhook 的当前状态。
 * 接口永不返回完整地址（地址即凭据），只有掩码后的 `masked`。
 */
export interface NotifyWebhookStatus {
  /** 有没有可用地址：false 时告警不会真的进群 */
  configured: boolean;
  /** `db` = 平台里填的，`env` = 部署方的环境变量，`null` = 没配 */
  source: "db" | "env" | null;
  masked: string | null;
  /** 部署级总开关（`wecom.enabled`），关掉时填了也不发 */
  enabled: boolean;
  /**
   * 完整地址：只有管理员点「显示」（`?reveal=true`）才有值，
   * 普通读取连这个字段都不会出现。
   */
  url?: string | null;
}

export interface Setting {
  id: number;
  groupName: string;
  settingKey: string;
  settingValue: string | null;
  valueType: string;
  description: string | null;
  updatedAt: string;
}

export interface TaskEvent {
  id: number;
  eventType: string;
  title: string;
  description: string | null;
  /**
   * 这条事件是谁造成的：登录账号 / `系统`（自动重试、看门狗、到点下发）/ `中台`；
   * 设备上报的进度事件为 `null`。时间线上据此区分「平台自己干的」与「人点的」。
   */
  actor: string | null;
  deviceCode: string | null;
  taskCode: string | null;
  createdAt: string;
}

/** 计划页的关联告警汇总（`GET /tasks/alert-summary`） */
export interface TaskAlertSummary {
  taskId: number;
  alertCount: number;
  pendingAlertCount: number;
  /** 关联工单正停在「待验收」的告警数 */
  pendingVerifyCount: number;
}

/** 计划详情里的关联告警（带来源工单） */
export interface TaskAlert {
  id: number;
  alertCode: string;
  level: string;
  content: string;
  status: string;
  occurredAt: string;
  handledAt: string | null;
  workOrderId: number | null;
  workOrderCode: string | null;
  workOrderStatus: string | null;
  assignee: string | null;
}

/** 计划「验收」结果 */
export interface TaskVerifyResult {
  taskId: number;
  totalAlerts: number;
  handledAlerts: number;
  pendingAlerts: number;
  totalOrders: number;
  completedOrders: number;
  pendingOrders: number;
  /** 本次验收自动标记为「已完成」的工单数 */
  verifiedOrders: number;
  /** 本次验收触发的新任务（只执行告警航点/航段）；没有待验收告警时为空 */
  verifyTaskId: number | null;
  verifyTaskCode: string | null;
  /** 验收任务是否已经成功下发 */
  verifyDispatched: boolean;
  /** 验收任务已创建但暂未下发的原因 */
  verifyDispatchError: string | null;
  verifyPoints: number[];
  verifyLegs: number[];
}

export interface DashboardSummary {
  kpis: {
    onlineDevices: { value: number; total: number; foot: string };
    todayTasks: { value: number; completed: number; rate: number; foot: string };
    parks: { value: number; zones: number; area: number; foot: string };
    pendingAlerts: { value: number; total: number; foot: string };
  };
  deviceStatus: Array<{ name: string; value: number; color: string }>;
  alerts: Alert[];
  trend: { days: string[]; plan: number[]; done: number[] };
  timeline: TaskEvent[];
  parks: Park[];
  mapDevices: Device[];
  totals: { devices: number; zones: number; tasks: number; alerts: number };
}

export interface RouteValidationItem {
  ok: boolean;
  title: string;
  description: string;
}

export interface RouteValidation {
  routeId: number;
  routeCode: string;
  routeName: string;
  passed: number;
  total: number;
  metrics: {
    pointCount: number;
    distanceM: number;
    durationS: number;
    actionCount: number;
    batteryPct: number;
    dwellS: number;
  };
  items: RouteValidationItem[];
}

/** 责任人库：排班与工单共用的运维人员 */
export interface Staff {
  id: number;
  staffCode: string;
  name: string;
  role: string | null;
  team: string | null;
  phone: string | null;
  color: string;
  status: string;
  skills: string | null;
  /**
   * 关联的平台账号（`users.id`）：决定「我的工单」与处置权限。
   * 空 = 没有平台账号的现场人员（外包/临时工），派给他的单按公共待办处理。
   */
  userId?: number | null;
  /** 绑定账号的用户名（列表展示用） */
  userName?: string | null;
  createdAt: string;
  updatedAt: string;
  /** 周视图范围内班次数（列表按 from/to 统计） */
  shiftCount: number;
  /** 在办工单数（状态不是「已完成」） */
  openOrderCount: number;
}

/** 责任人「关联平台账号」下拉选项（`GET /api/accounts`，不含任何敏感列） */
export interface AccountOption {
  id: number;
  username: string;
  displayName: string | null;
  role: string;
  /** 该账号已绑定的责任人（一个账号最多绑一个） */
  staffId: number | null;
  staffName: string | null;
}

/** 责任人库 Excel 导入：逐行结果（只回报跳过 / 失败的行） */
export interface StaffImportRow {
  /** Excel 行号（1 开始） */
  row: number;
  name: string;
  /** 跳过（重名 / 工号重复）/ 失败（内容不合法或写库失败） */
  status: "skipped" | "failed";
  message: string;
}

/** 责任人库 Excel 导入结果 */
export interface StaffImportResult {
  /** 文件里的数据行数（不含表头与空行） */
  total: number;
  created: number;
  skipped: number;
  failed: number;
  createdNames: string[];
  issues: StaffImportRow[];
}

/** 排班：某天某班次由某个责任人负责某条巡检计划 */
export interface Shift {
  id: number;
  shiftCode: string;
  /** YYYY-MM-DD */
  shiftDate: string;
  slot: string;
  timeRange: string;
  staffId: number | null;
  ownerName: string;
  staffRole: string | null;
  staffTeam: string | null;
  staffColor: string | null;
  parkId: number | null;
  parkName: string | null;
  zoneId: number | null;
  zoneName: string | null;
  taskId: number | null;
  taskName: string | null;
  /** 关联的全部巡检计划（多选）；`taskId/taskName` 保留第一个兼容旧调用方 */
  tasks: ShiftTask[];
  deviceCount: number;
  status: string;
  note: string | null;
  createdAt: string;
  updatedAt: string;
  createdBy: number | null;
}

/** 排班关联的一条巡检计划（快照） */
export interface ShiftTask {
  taskId: number;
  taskName: string | null;
}

/** 班次定义：早 / 中 / 夜是默认班次，「班次设置」里可以自定义更多班次 */
export interface ShiftSlot {
  id: number;
  name: string;
  /** HH:MM */
  startTime: string;
  /** HH:MM；结束时间不晚于开始时间表示跨零点 */
  endTime: string;
  /** `08:00 - 16:00`（服务端按起止时间拼好） */
  timeRange: string;
  color: string;
  /** 周视图行顺序，小的在上 */
  sortOrder: number;
  /** 停用的班次不出现在新建排班下拉里，历史排班照旧显示 */
  active: boolean;
  note: string | null;
  /** 引用该班次的排班条数：有引用时只能停用，不能删除 */
  shiftCount: number;
  createdAt: string;
  updatedAt: string;
}

/** 整段复制排班的跳过明细（目标时段已占用 / 目标区间天数不足） */
export interface ShiftCopySkip {
  shiftDate: string;
  slot: string;
  ownerName: string;
  reason: string;
}

export interface ShiftCopyResult {
  /** 源区间命中的排班条数 */
  source: number;
  created: number;
  /** 覆盖模式清掉的目标排班条数 */
  replaced: number;
  skipped: ShiftCopySkip[];
}

export interface ShiftStats {
  total: number;
  counts: Record<string, number>;
  published: number;
  pending: number;
  owners: number;
}

/** 工单：异常与人工任务的派发、处理与闭环 */
export interface WorkOrder {
  id: number;
  orderCode: string;
  title: string;
  orderType: string;
  source: string;
  sourceRef: string | null;
  priority: string;
  staffId: number | null;
  assignee: string;
  staffTeam: string | null;
  staffColor: string | null;
  parkId: number | null;
  parkName: string | null;
  deviceId: number | null;
  deviceCode: string | null;
  deadline: string | null;
  status: string;
  progress: number;
  description: string | null;
  alertId: number | null;
  closedAt: string | null;
  createdAt: string;
  updatedAt: string;
  createdBy: number | null;
}

export interface WorkOrderLog {
  id: number;
  workOrderId: number;
  actor: string;
  action: string;
  content: string;
  createdAt: string;
}

/** 告警证据图（平台侧留档）：板端 AI 命中 / 数量不一致的画框 JPG */
export interface AlertEvidence {
  id: number;
  alertId: number;
  /** 命中类别（英文标签名），数量核对告警为空 */
  label: string | null;
  /** 板端原始路径（只用于展示 / 排查，服务端不按它取文件） */
  sourcePath: string | null;
  fileName: string;
  mime: string;
  fileSize: number;
  createdAt: string;
}

/** 工单关联的告警：自动派单时由告警建单，同类告警会持续挂到同一张单上 */
export interface WorkOrderAlert {
  id: number;
  alertCode: string;
  level: string;
  /** 告警正文，AI 数量核对/检出会在这里带上板端证据图路径 */
  content: string;
  status: string;
  occurredAt: string;
  /** 平台留档的证据图列表（图片字节走 `/alerts/evidence/{id}/file` 取 Blob） */
  evidence: AlertEvidence[];
}

export type WorkOrderDetail = WorkOrder & {
  logs: WorkOrderLog[];
  /** 这张单挂着的全部告警（按时间正序），现场据此翻历次识别结论与证据路径 */
  alerts: WorkOrderAlert[];
};

export interface WorkOrderStats {
  total: number;
  counts: Record<string, number>;
  open: number;
}
