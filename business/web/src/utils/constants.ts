export interface ActionMeta {
  icon: string;
  tone: string;
  param: string;
  /**
   * 语义备注：这类动作用什么时机执行。
   *
   * 表单里**不再提供「触发时机」下拉**（动作一律到点执行，客户端也只认 5009 到点；
   * 以前那四项 到达即执行 / 停留后执行 / 条件触发 / 定时执行 没有任何地方读）。
   */
  trigger?: string;
  threshold?: string;
  /**
   * 能挂在哪儿：`point` = 航点动作，`leg` = 行进任务（两点之间移动期间）。
   *
   * `both` = 两边都能配（「语音播报」既可以是到点播报，也可以是行进中播报；
   * 挂在哪一侧决定了触发时机，见 `business/docs/plan-speech.md`）。
   */
  kind: "point" | "leg" | "both";
}

export const ACTION_LIB: Record<string, ActionMeta> = {
  可见光拍照: {
    icon: "camera",
    tone: "blue",
    // 真正拍的是哪一路、拍几张，由 `photoCamera` / `photoFrames` 决定（保存时同步到 param）
    param: "背包相机 · 到点单帧",
    trigger: "到达即执行",
    threshold: "—",
    kind: "point"
  },
  红外测温: {
    icon: "thermo",
    tone: "orange",
    // 真正读哪块区域、超过多少度告警，由动作上的 `thermalRegion` / `thermalThreshold`
    // 决定（保存时按 `thermalThresholdText` 同步到 `param` / `threshold` 展示文案）
    param: "全屏最高温 · 到点测温",
    trigger: "停留后执行",
    threshold: "最高温 ≥ 65℃ 告警",
    kind: "point"
  },
  "AI 识别": {
    icon: "scan",
    tone: "purple",
    // 场景 / 类别 / 阈值由动作上的 `scene` / `labels` / `threshold` 决定（见 AiActionPicker）
    param: "烟火 / 人员 / 仪表读数",
    trigger: "到达即执行",
    threshold: "置信度 > 0.85",
    // 航点 = 到点开窗、离开航点关；航段 = **起步（离开起点航点）开、到达下一个航点关**
    // （段级识别，见 business/docs/official-app-parity.md §5.7）
    kind: "both"
  },
  二维码扫码: {
    icon: "scan",
    tone: "teal",
    param: "设备资产标签",
    trigger: "停留后执行",
    threshold: "—",
    kind: "point"
  },
  语音播报: {
    icon: "sound",
    tone: "gray",
    // `param` 只是动作库占位：真正被念出来的是动作上的 `speakText`（见 SPEAK_PRESETS）
    param: "安全提示语音",
    trigger: "到达即执行",
    threshold: "—",
    // 航点动作 = 到点播报；行进任务 = 起步（离开起点航点）才播、走完这一段停
    // （见 business/docs/plan-speech.md）
    kind: "both"
  },
  录像采集: {
    icon: "video",
    tone: "blue",
    // 挂在航点上 = 到点录 N 秒；挂在航段上 = **这一段录**（起步开、到下一个航点停）
    param: "1080P / 25fps · 点 15s / 段 300s 切片",
    trigger: "到达即执行",
    threshold: "—",
    kind: "both"
  },
  补光: {
    icon: "charge",
    tone: "orange",
    // 真正开哪几盏灯由动作上的 `lightFill` / `lightLed` 决定（param 只是动作卡片上的占位）
    param: "开补光灯 / LED 灯带",
    trigger: "到达即执行",
    threshold: "—",
    // 航点 = 到点开、离开关；航段 = 起步开（离开起点航点）、走完这一段关（见 business/docs/plan-lights.md）
    kind: "both"
  },
  连续测温: {
    icon: "thermo",
    tone: "orange",
    param: "每 2s 采样一次",
    kind: "leg"
  },
  静默通行: {
    icon: "shield",
    tone: "gray",
    param: "关闭语音提示",
    kind: "leg"
  }
};

/**
 * 语音播报话术预设（航点动作 / 行进任务共用）。
 *
 * 板端聆思 TTS 的固件限制：不能有空格，只认**中文汉字 + 中文标点 + 数字**，
 * 中文 ≤30 字、总长 ≤40。预设都按这份规则写好，现场改文案时也别越界
 * （越界部分会被板端丢掉，播出来就不完整了）。
 */
export const SPEAK_PRESETS = [
  "巡检中，请注意避让",
  "前方作业，请勿靠近",
  "设备巡检，请勿围观",
  "请注意安全，保持距离",
  "巡检结束，感谢配合"
];

/** 播报文本上限（与板端 `SPEAK_MAX_CHARS` / `SPEAK_MAX_LEN`、客户端 `speak.rs` 一致） */
export const SPEAK_MAX_CHARS = 30;
export const SPEAK_MAX_LEN = 40;
/** 循环播报时长上限（秒，与板端 `SPEAK_MAX_SECS` 一致） */
export const SPEAK_MAX_SECS = 600;
/** 航段播报默认循环时长（秒）：离开航段 / 终态会提前停 */
export const SPEAK_LEG_DEFAULT_SECS = 120;

/**
 * 航点拍照的抓拍源（航点动作「可见光拍照」→ 板端 `/api/photo` 的 `camera`）。
 *
 * 板端从本机 mediamtx 抓 JPEG，可选范围由 `backend/photo.py::allowed_cameras()` 决定；
 * `dogcam` 会按当前分辨率档位自动选流（与实时视频同一路）。
 */
export const PHOTO_CAMERAS = [
  { value: "dogcam", label: "机器狗前置（可见光）" },
  { value: "cam0", label: "背包相机 · 左前" },
  { value: "cam1", label: "背包相机 · 右前" },
  { value: "cam2", label: "背包相机 · 右后" },
  { value: "cam3", label: "背包相机 · 左后" },
  { value: "dog-ipcam", label: "红外相机" }
];

/**
 * 红外测温的告警阈值（航点动作「红外测温」→ 动作字段 `thermalThreshold`，单位 ℃）。
 *
 * 板端调热成像模组的 `GET /setting/zoneTempInfo` 读区域温度，读数 ≥ 阈值就上报
 * （客户端 `thermal.rs` 判 `over`，平台落告警 + 推企业微信）。默认 65℃ 是按配电柜
 * / 电机这类设备「明显异常」取的，现场按被测物正常工作温度往上留 15~20℃ 更稳。
 *
 * 取值范围由模组的量程决定：低量程 -20~150℃、高量程 0~400℃；阈值超过 150℃ 时
 * 板端会自动把模组切到高量程（`PUT /setting/thermal {"range":1}`）。
 */
export const THERMAL_DEFAULT_THRESHOLD = 65;
export const THERMAL_MIN_THRESHOLD = -20;
export const THERMAL_MAX_THRESHOLD = 400;
/** 阈值超过这个温度就必须用高量程（-20~150℃ 量不了更高） */
export const THERMAL_LOW_RANGE_MAX = 150;

/** 测温区域：空 = 全屏最高温；0~9 = 热成像模组上已配好的第 N 个区域 */
export const THERMAL_REGION_MAX = 9;

/** 阈值夹回允许范围（编辑器保存 / 展示都用这一份，别各写一份） */
export function clampThermalThreshold(value: unknown) {
  // 输入框清空时 `v-model.number` 给的是空串：按「没填」回到默认值，
  // 不能 `Number("") = 0` 把阈值悄悄存成 0℃（那就等于永远告警）
  if (value === "" || value == null) return THERMAL_DEFAULT_THRESHOLD;
  const number = Number(value);
  if (!Number.isFinite(number)) return THERMAL_DEFAULT_THRESHOLD;
  const rounded = Math.round(number * 10) / 10;
  return Math.min(THERMAL_MAX_THRESHOLD, Math.max(THERMAL_MIN_THRESHOLD, rounded));
}

/** 告警阈值的展示文案（动作卡片 / 动作字段 `threshold` 用） */
export function thermalThresholdText(value: unknown) {
  return `最高温 ≥ ${clampThermalThreshold(value)}℃ 告警`;
}

/** 测温区域短名：`null` → 「全屏最高温」 */
export function thermalRegionLabel(region?: number | null) {
  return region == null ? "全屏最高温" : `测温区域 ${Number(region) + 1}`;
}

/** 航点一次最多抓几张（与板端 `PHOTO_MAX_FRAMES` / 客户端 `photo.rs` 一致） */
export const PHOTO_MAX_FRAMES = 5;

/**
 * AI 识别用哪几路相机（航点 / 航段动作的 `aiCameras`，**可多选**）。
 *
 * 范围与板端 `backend/config.py::DETECT_ALLOWED_CAMS` 一致：机器狗前置 + 背包四路 USB，
 * **红外不参与 AI**（`dog-ipcam` 不在板端允许清单里）。空 = 不指定：板端用自己当前那几路
 * （`DETECT_CAMS`，或操作员在「实时视频」里手动切的），平台不下发也不覆盖。
 *
 * 现场意义：机器狗前置被遮挡 / 朝墙时，把识别换到背包相机是唯一能看到目标的办法
 * （2026-12-01 现场：挡住前置后 AI 全是黑画面）。选几路板端就在 NPU 上分时轮询几路
 * （每路帧率 ≈ `DETECT_FPS / 路数`），不是真并发。
 */
export const AI_CAMERAS = [
  { value: "dogcam", label: "机器狗前置（可见光）" },
  { value: "cam0", label: "背包相机 · 左前" },
  { value: "cam1", label: "背包相机 · 右前" },
  { value: "cam2", label: "背包相机 · 右后" },
  { value: "cam3", label: "背包相机 · 左后" }
];

/** 一次最多同时用几路识别（与业务平台 `MAX_AI_CAMERAS` / 板端允许列表一致） */
export const AI_CAMERA_MAX = AI_CAMERAS.length;

/**
 * 航段「AI 识别」近距离判定方位（动作字段 `aiLegNearZone`，默认 `bottom`）。
 *
 * 画框进入对应方位的近距范围才算近距离目标：下方 / 上方看底边 / 顶边跨过
 * `1 - fraction` / `fraction` 线，左方 / 右方看左边 / 右边跨过 `fraction` /
 * `1 - fraction` 线。`fraction` 由 `aiLegNearFraction` 配置（默认 1/3）。
 * 与客户端、服务端、板端同一口径。
 */
export const LEG_NEAR_ZONES = [
  { value: "bottom", label: "下方" },
  { value: "top", label: "上方" },
  { value: "left", label: "左方" },
  { value: "right", label: "右方" }
] as const;

/** 航段近距离判定方位归一化：未知 / 缺省一律回落 `bottom`（历史行为） */
export function normalizeLegNearZone(value?: string | null): "bottom" | "top" | "left" | "right" {
  const text = String(value ?? "").trim().toLowerCase();
  return LEG_NEAR_ZONES.some(item => item.value === text)
    ? (text as "bottom" | "top" | "left" | "right")
    : "bottom";
}

/** 航段「AI 识别」近距离范围默认值：所选方位占画面该轴的 1/3（历史行为） */
export const DEFAULT_LEG_NEAR_FRACTION = 1 / 3;
/** 航段近距离范围允许区间（5% ~ 95%），越界按边界钳制 */
export const LEG_NEAR_FRACTION_MIN = 0.05;
export const LEG_NEAR_FRACTION_MAX = 0.95;

/** 航段近距离范围归一化：非有限 / 缺省回落 1/3，其余钳制到 5%~95% */
export function normalizeLegNearFraction(value?: number | string | null): number {
  const number = typeof value === "string" ? Number(value.trim() || NaN) : Number(value);
  if (!Number.isFinite(number)) return DEFAULT_LEG_NEAR_FRACTION;
  return Math.min(LEG_NEAR_FRACTION_MAX, Math.max(LEG_NEAR_FRACTION_MIN, number));
}

/** 表单里用百分比展示（33 表示 1/3），存储仍用小数 */
export function legNearPercentOf(value?: number | string | null): number {
  return Math.round(normalizeLegNearFraction(value) * 100);
}

/** 表单百分比 → 存储小数（33 → 0.33；空 / 非法回落默认 1/3） */
export function legNearFractionFromPercent(value?: number | string | null): number {
  const number = typeof value === "string" ? Number(value.trim() || NaN) : Number(value);
  if (!Number.isFinite(number)) return DEFAULT_LEG_NEAR_FRACTION;
  return normalizeLegNearFraction(number / 100);
}

/**
 * 航段「AI 识别」目标占比过滤（动作字段 `aiLegBoxRatioEnabled` / `aiLegMinBoxRatio` /
 * `aiLegMaxBoxRatio`）：占比 = 画框面积 / 整帧面积，默认 2% ~ 100%。
 * 开关默认关（关 = 不过滤，老路线行为不变）；与服务端 / 客户端 / 板端同一口径。
 */
export const DEFAULT_LEG_MIN_BOX_RATIO = 0.02;
export const DEFAULT_LEG_MAX_BOX_RATIO = 1;

/** 目标占比上限归一化：非有限 / 缺省回落 100%，其余钳制到 0%~100% */
export function normalizeLegMaxBoxRatio(value?: number | string | null): number {
  const number = typeof value === "string" ? Number(value.trim() || NaN) : Number(value);
  if (!Number.isFinite(number)) return DEFAULT_LEG_MAX_BOX_RATIO;
  return Math.min(DEFAULT_LEG_MAX_BOX_RATIO, Math.max(0, number));
}

/** 目标占比范围归一化：钳制后 min > max 自动互换（与服务端 / 客户端 / 板端同口径） */
export function normalizeLegBoxRatioRange(
  min?: number | string | null,
  max?: number | string | null
): [number, number] {
  const minNumber = typeof min === "string" ? Number(min.trim() || NaN) : Number(min);
  const lo = Number.isFinite(minNumber)
    ? Math.min(0.95, Math.max(0, minNumber))
    : DEFAULT_LEG_MIN_BOX_RATIO;
  const hi = normalizeLegMaxBoxRatio(max);
  return lo > hi ? [hi, lo] : [lo, hi];
}

/** 目标占比（小数）→ 表单百分比（0.02 → 2） */
export function legBoxRatioPercentOf(
  value?: number | string | null,
  fallback = DEFAULT_LEG_MIN_BOX_RATIO
): number {
  const number = typeof value === "string" ? Number(value.trim() || NaN) : Number(value);
  if (!Number.isFinite(number)) return Math.round(fallback * 100);
  return Math.round(number * 100);
}

/** 表单百分比 → 目标占比小数（25 → 0.25；空 / 非法回落 fallback） */
export function legBoxRatioFromPercent(
  value?: number | string | null,
  fallback = DEFAULT_LEG_MIN_BOX_RATIO
): number {
  const number = typeof value === "string" ? Number(value.trim() || NaN) : Number(value);
  if (!Number.isFinite(number)) return fallback;
  return number / 100;
}

/** 动作卡片上显示相机名（旧字段 `aiCamera`；空时返回空串，不占一行） */
export function aiCameraLabel(value?: string | null) {
  const camera = String(value ?? "").trim();
  if (!camera) return "";
  return AI_CAMERAS.find(item => item.value === camera)?.label || camera;
}

/** 多路相机的展示名：`cam0,cam2` → 「背包相机 · 左前 + 背包相机 · 右后」；空返回空串 */
export function aiCamerasLabel(values?: string[] | null) {
  const list = Array.isArray(values)
    ? values.map(value => String(value ?? "").trim()).filter(Boolean)
    : [];
  if (!list.length) return "";
  return list
    .map(value => AI_CAMERAS.find(item => item.value === value)?.label || value)
    .join(" + ");
}

/**
 * 录像源相机（航点 / 航段「录像采集」→ 路线动作 `recordCameras`）。
 *
 * **可多选**：选几路板端就起几个 ffmpeg（各自一个 mp4），回传到任务详情后按相机
 * 区分。可选范围与 `backend/record.py::allowed_cameras()`、
 * `client/src/actions/record.rs::RECORD_CAMERAS` 是同一份（改这里记得同步两边）。
 */
export const RECORD_CAMERAS = [
  { value: "dogcam", label: "正前（机器狗前置）" },
  { value: "cam0", label: "左前（背包）" },
  { value: "cam1", label: "右前（背包）" },
  { value: "cam2", label: "右后（背包）" },
  { value: "cam3", label: "左后（背包）" },
  { value: "dog-ipcam", label: "红外相机" }
];

/** 一次最多录几路（与客户端 `record.rs::MAX_CAMERAS` / 板端 `RECORD_MAX_CAMERAS` 一致） */
export const RECORD_MAX_CAMERAS = 4;

/**
 * 已下线的动作类型（新建动作时**不再提供**）。
 *
 * 老路线里可能还存着这些动作（它们是纯描述、没有执行逻辑，删掉不影响任务），
 * 所以只是从「可选清单」里拿掉：
 * - 新建动作看不到它们；
 * - **修改已有动作时**由 `actionOptions()` 把当前这一条补回下拉，避免 v-model
 *   找不到选项、类型显示成空白导致动作改不动。
 * - 有**替代动作**的（见 `RETIRED_ACTION_REPLACEMENTS`）不补回：编辑器直接按
 *   替代动作打开，下拉里彻底看不到老名字。
 */
export const RETIRED_ACTIONS: Record<string, ActionMeta> = {
  // 2026-11-26 起航段录像改成「录像采集」（段级：起步开、到下一个航点停）。
  // 老路线里存的还是「全程录像」这个名字（客户端按**同一套段级语义**解析），
  // 这里只保留它在动作卡片上的展示信息：编辑器里它已换成「录像采集」
  // （见 `RETIRED_ACTION_REPLACEMENTS`），下拉里不再出现。
  全程录像: {
    icon: "video",
    tone: "blue",
    param: "1080P / 25fps / 连续",
    kind: "leg"
  },
  气体检测: {
    icon: "activity",
    tone: "teal",
    param: "CO / H2S / O2",
    trigger: "停留后执行",
    threshold: "CO > 30ppm 告警",
    kind: "point"
  },
  设备自检: {
    icon: "cpu",
    tone: "gray",
    param: "全传感器自检",
    trigger: "到达即执行",
    threshold: "—",
    kind: "point"
  },
  等待: {
    icon: "clock",
    tone: "gray",
    param: "等待 10s",
    trigger: "停留后执行",
    threshold: "—",
    kind: "point"
  },
  周界扫描: {
    icon: "scan",
    tone: "purple",
    param: "侧向 120° 扫描",
    kind: "leg"
  },
  气体巡检: {
    icon: "activity",
    tone: "teal",
    param: "持续采样浓度",
    kind: "leg"
  }
};

/**
 * 已下线动作的**替代动作**（老名字 → 现在的动作名）。
 *
 * 老路线里存的老动作在编辑器里直接按替代动作打开、按替代动作保存：
 * - 下拉里彻底没有老名字（不再靠 `actionOptions()` 补回当前这一条）；
 * - 参数不丢（两侧字段本就同一份），客户端 / 平台对两个名字的解析也一致。
 *
 * ⚠️ 只放**语义完全相同**的替代：`气体检测` / `等待` 这类没有替代动作的，
 * 仍然要留在下拉里（否则老动作一点开就类型空白、改不动）。
 */
export const RETIRED_ACTION_REPLACEMENTS: Record<string, string> = {
  // 段级「录像采集」：起步开、到下一个航点停（老「全程录像」也是这套字段 / 语义）
  全程录像: "录像采集"
};

export const DEVICE_MODELS = ["X30-Pro", "Lite-S", "X30-Standard"];
export const PARK_TYPES = ["生产制造", "仓储物流", "研发办公", "综合园区"];
export const ZONE_TYPES = ["生产区", "仓储区", "周界", "办公区", "公共区", "地下", "作业区"];
export const TASK_TYPES = ["定时巡检", "定点拍照", "夜巡任务", "应急处置", "设备维护", "地图采集"];
export const EXECUTE_MODES = ["周期任务", "临时下发", "立即执行"];
/**
 * 任务结束动作（跑完要不要返航）。
 *
 * 值对应后端 `tasks.end_task` / 载荷 `endTaskMode`；空串 = 跟随路线，
 * 此时闭环路线仍按老行为「返航回起点」。巡检本体侧对应 `5000 kind=4` 的 `params.end_task`。
 *
 * ⚠️「原地待命」的**停车位就是路线的最后一个航点**（本体 `end_task=0` 停在最后一点），
 * 所以最后一个点必须留出 ≥0.5 m 净空：本体规划器把贴障碍的目标判成被占据
 * （`13377 无有效绕障轨迹`），任务会卡在「前往 P{n}」永远不终态。
 * 校验/发布时由服务端算净空（`business/server/src/handlers/maps/clearance.rs`）。
 */
export const END_ACTIONS = [
  { value: "", label: "跟随路线（由路线闭环方式决定）" },
  { value: "none", label: "原地待命（不返航）" },
  { value: "return_to_start", label: "返回起点" },
  { value: "return_to_charge", label: "返回充电点" }
] as const;

/**
 * 结束动作的中文文案。`loopMode` 只在「跟随路线」时有意义：
 * 闭环 → 返回起点，往返 / 单向 → 原地待命（客户端 `patrol_end_task` 的兜底）。
 */
export function endActionLabel(value?: string | null, loopMode?: string | null) {
  const found = END_ACTIONS.find(item => item.value === (value ?? ""));
  if (found && found.value) return found.label;
  return loopMode === "闭环" ? "跟随路线（闭环 → 返回起点）" : "跟随路线（原地待命）";
}
/**
 * 计划灯的可读摘要（计划详情 / 列表用）。
 *
 * **以计划为准**：计划里勾了任意一盏（`lightFill` / `lightLed`）就忽略路线航点动作里的
 * 「到点开灯 / 离开关灯」，灯从任务开始亮到终态 / 取消；`lightNightOnly` 只是把它限制在
 * 板端夜间时间窗内（默认 18:00-06:00，板子本地时间）。两盏都不勾 = 沿用航点动作。
 */
export function planLightSummary(task: {
  lightFill?: boolean | null;
  lightLed?: boolean | null;
  lightNightOnly?: boolean | null;
  lightNightStart?: string | null;
  lightNightEnd?: string | null;
}) {
  const lights = [
    task.lightFill ? "补光灯" : "",
    task.lightLed ? "LED 灯带" : ""
  ].filter(Boolean);
  // 计划里没配时段 = 板端默认（18:00-06:00）
  const window =
    task.lightNightOnly && task.lightNightStart && task.lightNightEnd
      ? `，仅夜间 ${task.lightNightStart}-${task.lightNightEnd}`
      : task.lightNightOnly
        ? "，仅夜间"
        : "";
  if (!lights.length) {
    return `按航点动作${window}`;
  }
  return `${lights.join(" + ")}（全程${window}）`;
}

export const TASK_LEVELS = ["常规", "重要", "紧急"];
export const DISPATCH_POLICIES = ["按路线顺序执行", "跳过非必经点", "仅执行采集动作"];
export const TASK_STATUSES = ["待执行", "执行中", "已暂停", "已完成", "异常"];
/**
 * 计划发布状态（`tasks.publish_status`）：**只有已发布的计划才会自动执行定时任务**。
 *
 * 草稿 = 只保存：建计划不顺手下发、后台扫描跳过、设备上线也不补发；
 * 人工「开始执行 / 重新下发」不受限制（现场要能直接跑一次）。
 */
export const PUBLISH_STATUSES = ["草稿", "已发布"] as const;
export const DEVICE_STATUSES = ["在线待命", "执行任务", "充电中", "待绑定", "离线", "故障"];
export const COORDINATE_SYSTEMS = ["WGS-84", "GCJ-02"];
