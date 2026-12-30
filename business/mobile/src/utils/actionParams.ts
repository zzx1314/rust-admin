/**
 * 航点 / 航段动作的参数结构（移动端）。
 *
 * 与桌面端 `business/web/src/views/routes/index.vue` 同一套字段口径：
 * 这里只负责「默认值 / 回填 / 摘要文案 / 校验 / 落库字段」，
 * 界面在 `views/RoutesView.vue` 的动作参数 Sheet 里。
 */
import type { AiScene, RoutePointAction } from "@/api/types";
import { ACTION_LIB } from "./constants";

export type ActionKind = "point" | "leg";
export type AiEngine = "local" | "cloud" | "hybrid";

/* ── 常量（与桌面端 / 板端 / 客户端同一份取值范围） ── */
export const PHOTO_CAMERAS = [
  { value: "dogcam", label: "机器狗前置（可见光）" },
  { value: "cam0", label: "背包相机 · 左前" },
  { value: "cam1", label: "背包相机 · 右前" },
  { value: "cam2", label: "背包相机 · 右后" },
  { value: "cam3", label: "背包相机 · 左后" },
  { value: "dog-ipcam", label: "红外相机" }
];
export const PHOTO_MAX_FRAMES = 5;

export const THERMAL_DEFAULT_THRESHOLD = 65;
export const THERMAL_MIN_THRESHOLD = -20;
export const THERMAL_MAX_THRESHOLD = 400;
export const THERMAL_LOW_RANGE_MAX = 150;
export const THERMAL_REGION_MAX = 9;

export const SPEAK_PRESETS = [
  "巡检中，请注意避让",
  "前方作业，请勿靠近",
  "设备巡检，请勿围观",
  "请注意安全，保持距离",
  "巡检结束，感谢配合"
];
export const SPEAK_MAX_CHARS = 30;
export const SPEAK_MAX_LEN = 40;
export const SPEAK_MAX_SECS = 600;
export const SPEAK_LEG_DEFAULT_SECS = 120;

export const AI_CAMERAS = [
  { value: "dogcam", label: "机器狗前置（可见光）" },
  { value: "cam0", label: "背包相机 · 左前" },
  { value: "cam1", label: "背包相机 · 右前" },
  { value: "cam2", label: "背包相机 · 右后" },
  { value: "cam3", label: "背包相机 · 左后" }
];
export const AI_CAMERA_MAX = AI_CAMERAS.length;

/** 航段 AI 识别近距离判定方位（动作字段 `aiLegNearZone`，默认 `bottom`） */
export const LEG_NEAR_ZONES = [
  { value: "bottom", label: "下方" },
  { value: "top", label: "上方" },
  { value: "left", label: "左方" },
  { value: "right", label: "右方" }
] as const;

export function normalizeLegNearZone(
  value?: string | null
): "bottom" | "top" | "left" | "right" {
  const text = String(value ?? "").trim().toLowerCase();
  return LEG_NEAR_ZONES.some(item => item.value === text)
    ? (text as "bottom" | "top" | "left" | "right")
    : "bottom";
}

/** 航段 AI 识别近距离范围默认值（所选方位占画面该轴的 1/3） */
export const DEFAULT_LEG_NEAR_FRACTION = 1 / 3;
export const LEG_NEAR_FRACTION_MIN = 0.05;
export const LEG_NEAR_FRACTION_MAX = 0.95;

/** 航段近距离范围归一化：非有限 / 缺省回落 1/3，其余钳制到 5%~95% */
export function normalizeLegNearFraction(value?: number | string | null): number {
  const number = typeof value === "string" ? Number(value.trim() || NaN) : Number(value);
  if (!Number.isFinite(number)) return DEFAULT_LEG_NEAR_FRACTION;
  return Math.min(LEG_NEAR_FRACTION_MAX, Math.max(LEG_NEAR_FRACTION_MIN, number));
}

/** 表单用百分比展示（33 表示 1/3），存储仍用小数 */
export function legNearPercentOf(value?: number | string | null): number {
  return Math.round(normalizeLegNearFraction(value) * 100);
}

/** 百分比 → 存储小数（33 → 0.33；空 / 非法回落默认 1/3） */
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

export const DEFAULT_CLOUD_MODELS = ["qwen3.8-omni-flash", "deepseek-v4.1-flash-1214"];

export const RECORD_CAMERAS = [
  { value: "dogcam", label: "正前（机器狗前置）" },
  { value: "cam0", label: "左前（背包）" },
  { value: "cam1", label: "右前（背包）" },
  { value: "cam2", label: "右后（背包）" },
  { value: "cam3", label: "左后（背包）" },
  { value: "dog-ipcam", label: "红外相机" }
];
export const RECORD_MAX_CAMERAS = 4;

/* ── 语音播报白名单（同 web/utils/speak.ts、板端 speak.py、客户端 speak.rs） ── */
const SPEAK_PUNCTUATIONS = "，。！？、；：（）《》〈〉「」『』【】…—·";

export function normalizeSpeakText(raw: string): { text: string; error: string } {
  const compact = String(raw ?? "").replace(/\s+/g, "");
  if (!compact) return { text: "", error: "播报内容不能为空" };
  const bad = Array.from(compact).filter(ch => {
    const chinese = /[\u4e00-\u9fff]/.test(ch);
    return !(chinese || /[0-9]/.test(ch) || SPEAK_PUNCTUATIONS.includes(ch));
  });
  if (bad.length) {
    return {
      text: "",
      error: `只支持中文汉字、中文标点与数字（不支持：${Array.from(new Set(bad)).slice(0, 6).join("")}）`
    };
  }
  const chinese = (compact.match(/[\u4e00-\u9fff]/g) ?? []).length;
  if (chinese > SPEAK_MAX_CHARS) {
    return { text: "", error: `中文汉字不能超过 ${SPEAK_MAX_CHARS} 个（当前 ${chinese} 个）` };
  }
  if (compact.length > SPEAK_MAX_LEN) {
    return { text: "", error: `总长度不能超过 ${SPEAK_MAX_LEN} 个字符` };
  }
  return { text: compact, error: "" };
}

/* ── 小工具 ── */
export function clampThermalThreshold(value: unknown): number {
  if (value === "" || value == null) return THERMAL_DEFAULT_THRESHOLD;
  const number = Number(value);
  if (!Number.isFinite(number)) return THERMAL_DEFAULT_THRESHOLD;
  const rounded = Math.round(number * 10) / 10;
  return Math.min(THERMAL_MAX_THRESHOLD, Math.max(THERMAL_MIN_THRESHOLD, rounded));
}

export function thermalThresholdText(value: unknown): string {
  return `最高温 ≥ ${clampThermalThreshold(value)}℃ 告警`;
}

export function thermalRegionLabel(region?: number | null): string {
  return region == null ? "全屏最高温" : `测温区域 ${Number(region) + 1}`;
}

export function photoCameraLabel(value?: string | null): string {
  const camera = value || "dogcam";
  return PHOTO_CAMERAS.find(item => item.value === camera)?.label ?? camera;
}

export function photoParamLabel(camera?: string | null, frames?: number | null): string {
  const count = Math.min(PHOTO_MAX_FRAMES, Math.max(1, Number(frames) || 1));
  return `${photoCameraLabel(camera)} · ${count} 张`;
}

export function clampSeconds(value: unknown, min: number, max: number, fallback: number): number {
  const number = Math.round(Number(value));
  if (!Number.isFinite(number) || number <= 0) return fallback;
  return Math.min(max, Math.max(min, number));
}

export function recordCameraLabel(value?: string | null): string {
  const camera = String(value ?? "").trim();
  const found = RECORD_CAMERAS.find(item => item.value === camera);
  if (!found) return camera || "正前";
  return found.label.replace(/（.*?）/g, "");
}

export function recordCamerasLabel(cameras?: string[] | null): string {
  const list = Array.isArray(cameras) ? cameras.filter(Boolean) : [];
  if (!list.length) return "正前";
  return list.map(recordCameraLabel).join("+");
}

export function aiCamerasLabel(values?: string[] | null): string {
  const list = Array.isArray(values)
    ? values.map(value => String(value ?? "").trim()).filter(Boolean)
    : [];
  if (!list.length) return "";
  return list.map(value => AI_CAMERAS.find(item => item.value === value)?.label || value).join(" + ");
}

/* ── 动作语义判定（与桌面端 / 客户端同一规则） ── */
export function isPhotoActionType(type?: string): boolean {
  const text = String(type ?? "");
  return (text.includes("拍照") || text.includes("抓拍")) && !text.includes("录像");
}

export function isThermalActionType(type?: string): boolean {
  const text = String(type ?? "");
  return text.includes("测温") && !text.includes("连续");
}

export function isSpeakActionType(type?: string): boolean {
  const text = String(type ?? "");
  return text.includes("播报") && !text.includes("静默");
}

export function isRecordActionType(type?: string): boolean {
  return String(type ?? "").includes("录像");
}

export function isLightActionType(type?: string): boolean {
  return String(type ?? "") === "补光";
}

export function isAiActionType(type?: string): boolean {
  const text = String(type ?? "");
  return text.toUpperCase().includes("AI") || text.includes("识别");
}

/* ── 表单模型 ── */
export interface ActionForm {
  type: string;
  param: string;
  threshold: string;
  scene: string;
  aiEngine: AiEngine;
  aiCloudModel: string;
  aiLabelNotes: Record<string, string>;
  labels: string[];
  aiConf: number;
  checkType: "exist" | "count";
  expectCount: number | null;
  alertOn: "present" | "missing";
  notifyWhenOk: boolean;
  aiCameras: string[];
  aiLegAlertInterval: number;
  aiLegNearZone: "bottom" | "top" | "left" | "right";
  aiLegNearFraction: number;
  /** 航段目标占比过滤：开关 + 最小 / 最大占比（占整帧面积比例，默认 2% ~ 100%） */
  aiLegBoxRatioEnabled: boolean;
  aiLegMinBoxRatio: number;
  aiLegMaxBoxRatio: number;
  lightFill: boolean;
  lightLed: boolean;
  recordSeconds: number;
  recordSegmentSeconds: number;
  recordCameras: string[];
  speakText: string;
  speakSeconds: number;
  photoCamera: string;
  photoFrames: number;
  thermalThreshold: number;
  thermalRegion: number | null;
}

function parseConfidence(threshold?: string | null): number {
  const match = /(\d*\.?\d+)/.exec(String(threshold ?? ""));
  const value = match ? Number(match[1]) : NaN;
  return Number.isFinite(value) && value > 0 && value <= 1 ? value : 0.35;
}

function thermalThresholdOf(action: { thermalThreshold?: number; threshold?: string }): number {
  const number = Number(action?.thermalThreshold);
  if (action?.thermalThreshold != null && Number.isFinite(number)) {
    return clampThermalThreshold(number);
  }
  const match = /(\d*\.?\d+)/.exec(String(action?.threshold ?? ""));
  return match ? clampThermalThreshold(Number(match[1])) : THERMAL_DEFAULT_THRESHOLD;
}

function thermalRegionOf(action: { thermalRegion?: number | string | null }): number | null {
  const value = action?.thermalRegion;
  // 先判空再转数字：Number(null) === 0 会把「全屏最高温」误回显成「测温区域 1」
  if (value === null || value === undefined || value === "") return null;
  const region = Number(value);
  return Number.isInteger(region) && region >= 0 && region <= THERMAL_REGION_MAX ? region : null;
}

function aiCamerasOf(action: { aiCameras?: string[] | null; aiCamera?: string | null }): string[] {
  if (Array.isArray(action.aiCameras) && action.aiCameras.length) {
    return action.aiCameras.filter(camera => AI_CAMERAS.some(item => item.value === camera));
  }
  const single = String(action.aiCamera ?? "").trim();
  return single && AI_CAMERAS.some(item => item.value === single) ? [single] : [];
}

/** 新建动作的默认参数（按类型 + 挂点 / 航段带初值） */
export function defaultActionForm(type: string, kind: ActionKind): ActionForm {
  const meta = ACTION_LIB[type];
  return {
    type,
    param: meta?.param ?? "",
    threshold: meta?.threshold ?? "—",
    scene: "",
    aiEngine: "local",
    aiCloudModel: "",
    aiLabelNotes: {},
    labels: [],
    aiConf: 0.35,
    checkType: "exist",
    expectCount: null,
    alertOn: "present",
    notifyWhenOk: false,
    aiCameras: [],
    aiLegAlertInterval: 10,
    aiLegNearZone: "bottom",
    aiLegNearFraction: DEFAULT_LEG_NEAR_FRACTION,
    aiLegBoxRatioEnabled: false,
    aiLegMinBoxRatio: DEFAULT_LEG_MIN_BOX_RATIO,
    aiLegMaxBoxRatio: DEFAULT_LEG_MAX_BOX_RATIO,
    lightFill: false,
    lightLed: false,
    recordSeconds: 15,
    recordSegmentSeconds: 300,
    recordCameras: ["dogcam"],
    speakText: "",
    speakSeconds: kind === "leg" ? SPEAK_LEG_DEFAULT_SECS : 0,
    photoCamera: "dogcam",
    photoFrames: 1,
    thermalThreshold: THERMAL_DEFAULT_THRESHOLD,
    thermalRegion: null
  };
}

/** 把已保存的动作整套回填到表单 */
export function actionToForm(action: RoutePointAction, kind: ActionKind): ActionForm {
  const base = defaultActionForm(action.type, kind);
  const legBoxRange = normalizeLegBoxRatioRange(
    action.aiLegMinBoxRatio,
    action.aiLegMaxBoxRatio
  );
  return {
    ...base,
    type: action.type,
    param: action.param ?? base.param,
    threshold: action.threshold ?? base.threshold,
    scene: action.scene ?? "",
    aiEngine:
      action.aiEngine === "cloud" ? "cloud" : action.aiEngine === "hybrid" ? "hybrid" : "local",
    aiCloudModel: action.aiCloudModel ?? "",
    aiLabelNotes: { ...(action.aiLabelNotes ?? {}) },
    labels: [...(action.labels ?? [])],
    aiConf: parseConfidence(action.threshold),
    checkType:
      action.checkType ??
      (action.expectCount != null && Number(action.expectCount) > 0 ? "count" : "exist"),
    expectCount: action.expectCount ?? null,
    alertOn:
      action.alertOn === "missing" || (!action.alertOn && action.alertWhenMissing === true)
        ? "missing"
        : "present",
    notifyWhenOk: (action.notifyWhenOk ?? action.notifyWhenCountOk ?? false) === true,
    aiCameras: aiCamerasOf(action),
    aiLegAlertInterval: Math.max(
      0,
      Math.min(3600, Math.round(Number(action.aiLegAlertInterval ?? 10)))
    ),
    aiLegNearZone: normalizeLegNearZone(action.aiLegNearZone),
    aiLegNearFraction: normalizeLegNearFraction(action.aiLegNearFraction),
    aiLegBoxRatioEnabled: action.aiLegBoxRatioEnabled === true,
    aiLegMinBoxRatio: legBoxRange[0],
    aiLegMaxBoxRatio: legBoxRange[1],
    lightFill: action.lightFill === true,
    lightLed: action.lightLed === true,
    recordSeconds: Number(action.recordSeconds) || 15,
    recordSegmentSeconds: Number(action.recordSegmentSeconds) || 300,
    recordCameras: Array.isArray(action.recordCameras)
      ? action.recordCameras.filter(camera => RECORD_CAMERAS.some(item => item.value === camera))
      : [],
    speakText: action.speakText ?? "",
    speakSeconds: Math.max(0, Math.min(SPEAK_MAX_SECS, Number(action.speakSeconds) || 0)),
    photoCamera: action.photoCamera ?? "dogcam",
    photoFrames: Math.min(
      PHOTO_MAX_FRAMES,
      Math.max(1, Math.round(Number(action.photoFrames) || 1))
    ),
    thermalThreshold: thermalThresholdOf(action),
    thermalRegion: thermalRegionOf(action)
  };
}

/* ── AI 模型库辅助 ── */
export function taskOfScene(tasks: AiScene[], scene: string): AiScene | null {
  if (!scene) return null;
  return tasks.find(item => item.task === scene) ?? null;
}

export function labelsOfScene(tasks: AiScene[], scene: string) {
  return (taskOfScene(tasks, scene)?.labels ?? []).filter(label => !label.ignored);
}

export function composeAiParam(form: ActionForm, tasks: AiScene[]): string {
  const task = taskOfScene(tasks, form.scene);
  if (!task) return form.param;
  const known = labelsOfScene(tasks, form.scene);
  const picked = form.labels
    .map(name => known.find(label => label.name === name)?.zh || name)
    .filter(Boolean);
  const engineLabel =
    form.aiEngine === "cloud"
      ? " · 云端大模型"
      : form.aiEngine === "hybrid"
        ? " · 本地优先+云端确认"
        : "";
  return `${task.name || task.task}${engineLabel} · ${picked.length ? picked.join(" / ") : "全部类别"}`;
}

/* ── 摘要文案（动作卡片 + 参数 Sheet 预览共用） ── */
export function recordLabel(action: RoutePointAction, kind: ActionKind): string {
  const cameras = recordCamerasLabel(action.recordCameras);
  if (kind === "leg" || String(action.type).includes("全程")) {
    return `航段录像 · 每段 ${clampSeconds(action.recordSegmentSeconds, 30, 1800, 300)} 秒 · ${cameras}`;
  }
  return `航点录像 · ${clampSeconds(action.recordSeconds ?? 15, 3, 300, 15)} 秒 · ${cameras}`;
}

export function linearLabel(lightFill?: boolean, lightLed?: boolean, kind: ActionKind = "point") {
  const lights = [lightFill ? "补光灯" : "", lightLed ? "LED 灯带" : ""].filter(Boolean);
  return `${kind === "leg" ? "整段开" : "到点开"}${
    lights.length ? lights.join(" + ") : "（未选灯光）"
  }`;
}

export function actionParamSummary(
  form: ActionForm,
  kind: ActionKind,
  tasks: AiScene[] = []
): string {
  if (isSpeakActionType(form.type)) return normalizeSpeakText(form.speakText).text;
  if (isPhotoActionType(form.type)) return photoParamLabel(form.photoCamera, form.photoFrames);
  if (isAiActionType(form.type)) {
    return taskOfScene(tasks, form.scene) ? composeAiParam(form, tasks) : form.param;
  }
  if (isRecordActionType(form.type)) {
    return recordLabel(
      {
        type: form.type,
        recordSeconds: form.recordSeconds,
        recordSegmentSeconds: form.recordSegmentSeconds,
        recordCameras: form.recordCameras
      },
      kind
    );
  }
  if (isLightActionType(form.type)) return linearLabel(form.lightFill, form.lightLed, kind);
  if (isThermalActionType(form.type)) {
    return `${thermalRegionLabel(form.thermalRegion)} · ${thermalThresholdText(form.thermalThreshold)}`;
  }
  return form.param;
}

export function actionCheckTypeLabel(action: {
  checkType?: string;
  expectCount?: number | null;
  alertOn?: string;
  notifyWhenOk?: boolean;
  alertWhenMissing?: boolean;
  notifyWhenCountOk?: boolean;
}): string {
  const countMode = action.checkType
    ? action.checkType === "count"
    : action.expectCount != null && Number(action.expectCount) > 0;
  const notify = action.notifyWhenOk ?? action.notifyWhenCountOk === true;
  if (countMode) {
    return `检查 ${action.expectCount ?? "—"} 个${notify ? "，一致也通知" : ""}`;
  }
  const missingMode = action.alertOn
    ? action.alertOn === "missing"
    : action.alertWhenMissing === true;
  return `${missingMode ? "未检出告警" : "检出告警"}${notify ? "，正常也通知" : ""}`;
}

/** 动作卡片上的一行摘要（已保存动作，不依赖表单） */
export function actionSummary(
  action: RoutePointAction,
  kind: ActionKind,
  tasks: AiScene[] = []
): string {
  const type = action.type;
  if (isSpeakActionType(type)) {
    const { text } = normalizeSpeakText(action.speakText ?? "");
    if (!text) return "未配置播报内容";
    const seconds = Math.max(0, Math.min(SPEAK_MAX_SECS, Number(action.speakSeconds) || 0));
    return seconds > 0 ? `「${text}」· 循环 ${seconds} 秒` : `「${text}」· 单次`;
  }
  if (isPhotoActionType(type)) return photoParamLabel(action.photoCamera, action.photoFrames);
  if (isThermalActionType(type)) {
    return `${thermalRegionLabel(thermalRegionOf(action))} · ${thermalThresholdText(
      thermalThresholdOf(action)
    )}`;
  }
  if (isRecordActionType(type)) return recordLabel(action, kind);
  if (isLightActionType(type)) {
    return linearLabel(action.lightFill === true, action.lightLed === true, kind);
  }
  if (isAiActionType(type)) {
    const parts = [action.param || "AI 识别"];
    const check = actionCheckTypeLabel(action);
    if (check) parts.push(check);
    return parts.join(" · ");
  }
  return action.param || "—";
}

/* ── 校验 ── */
export interface ActionValidateContext {
  kind: ActionKind;
  dwell: number;
  existingActions: RoutePointAction[];
  editIndex: number | null;
  tasks: AiScene[];
  catalogLoaded: boolean;
}

export function validateActionForm(form: ActionForm, ctx: ActionValidateContext): string | null {
  const ai = isAiActionType(form.type);
  const countTask = ai && form.checkType === "count";
  const expectCount = Math.max(1, Math.min(999, Number(form.expectCount) || 0));
  if (countTask && !expectCount) {
    return "「检测数量是否正确」必须填写检查目标数量";
  }
  // 同一航段共用同一个场景（模型包）时板端按场景名去重、航段又没有切片时长，只会跑第 1 个
  if (ai && ctx.kind === "leg") {
    const scene = form.scene.trim();
    const duplicate =
      scene &&
      ctx.existingActions.some(
        (item, index) =>
          index !== ctx.editIndex &&
          isAiActionType(item.type) &&
          String(item.scene ?? "").trim() === scene
      );
    if (duplicate) {
      return "同一航段已有使用该模型包的「AI 识别」动作：航段没有可切片的停留时长，共用场景只会跑第 1 个；请合并识别类别或改选其它模型包";
    }
  }
  if (ai && ctx.catalogLoaded) {
    const scene = form.scene.trim();
    if (scene && !taskOfScene(ctx.tasks, scene)) {
      return `模型包「${scene}」不在平台 AI 模型库里（可能已删除或改名），请重新选择识别场景`;
    }
  }
  if (isRecordActionType(form.type) && ctx.kind === "point") {
    const pointRecord = clampSeconds(form.recordSeconds, 3, 300, 15);
    const dwell = Math.max(0, Number(ctx.dwell) || 0);
    if (pointRecord > dwell) {
      return `航点停留时长 ${dwell}s 小于录像时长 ${pointRecord}s：请先把停留时长调到 ≥${pointRecord}s，或把录像时长改小`;
    }
  }
  if (isLightActionType(form.type) && !form.lightFill && !form.lightLed) {
    return "「补光」动作至少要勾一盏灯（补光灯 / LED 灯带）";
  }
  if (isSpeakActionType(form.type)) {
    const result = normalizeSpeakText(form.speakText);
    if (result.error) return result.error;
  }
  return null;
}

/* ── 落库：表单 → 动作对象（字段口径同桌面端 saveAction） ── */
export function buildActionFromForm(
  form: ActionForm,
  kind: ActionKind,
  tasks: AiScene[] = []
): RoutePointAction {
  const ai = isAiActionType(form.type);
  const countTask = ai && form.checkType === "count";
  const speak = isSpeakActionType(form.type);
  const photo = isPhotoActionType(form.type) && kind === "point";
  const thermal = isThermalActionType(form.type) && kind === "point";
  const expectCount = Math.max(1, Math.min(999, Number(form.expectCount) || 0));
  const speakResult = speak ? normalizeSpeakText(form.speakText) : null;
  const param = actionParamSummary(form, kind, tasks);
  const threshold = thermal
    ? thermalThresholdText(form.thermalThreshold)
    : ai
      ? `置信度 ≥ ${(Number(form.aiConf) || 0.35).toFixed(2)}`
      : form.threshold;
  const action: RoutePointAction = {
    type: form.type,
    param: param || form.param,
    threshold,
    ...(kind === "point" ? { trigger: "到达即执行", retry: 1 } : {})
  };
  if (ai && form.scene.trim()) action.scene = form.scene.trim();
  if (ai && form.aiEngine !== "local") {
    action.aiEngine = form.aiEngine;
    if (form.aiCloudModel) action.aiCloudModel = form.aiCloudModel;
    const notes: Record<string, string> = {};
    for (const name of form.labels) {
      const note = (form.aiLabelNotes?.[name] ?? "").trim();
      if (note) notes[name] = note;
    }
    if (Object.keys(notes).length) action.aiLabelNotes = notes;
  }
  if (ai && form.labels.length) action.labels = [...form.labels];
  if (ai) action.checkType = form.checkType;
  if (ai && kind === "leg") {
    action.aiLegAlertInterval = Math.max(
      0,
      Math.min(3600, Math.round(Number(form.aiLegAlertInterval) || 0))
    );
    action.aiLegNearZone = normalizeLegNearZone(form.aiLegNearZone);
    action.aiLegNearFraction = normalizeLegNearFraction(form.aiLegNearFraction);
    const [legMinBoxRatio, legMaxBoxRatio] = normalizeLegBoxRatioRange(
      form.aiLegMinBoxRatio,
      form.aiLegMaxBoxRatio
    );
    action.aiLegBoxRatioEnabled = form.aiLegBoxRatioEnabled === true;
    action.aiLegMinBoxRatio = legMinBoxRatio;
    action.aiLegMaxBoxRatio = legMaxBoxRatio;
  }
  if (countTask) action.expectCount = expectCount;
  if (ai && !countTask) action.alertOn = form.alertOn;
  if (ai && form.notifyWhenOk) action.notifyWhenOk = true;
  // 兼容老平台 / 老客户端：旧字段别名（新服务端优先读 alertOn / notifyWhenOk）
  if (ai && !countTask && form.alertOn === "missing") action.alertWhenMissing = true;
  if (countTask && form.notifyWhenOk) action.notifyWhenCountOk = true;
  if (ai && form.aiCameras.length) {
    action.aiCameras = [...form.aiCameras].slice(0, AI_CAMERA_MAX);
    action.aiCamera = form.aiCameras[0];
  }
  if (form.lightFill) action.lightFill = true;
  if (form.lightLed) action.lightLed = true;
  if (kind === "point" && isRecordActionType(form.type)) {
    action.recordSeconds = clampSeconds(form.recordSeconds, 3, 300, 15);
  }
  if (kind === "leg" && isRecordActionType(form.type)) {
    action.recordSegmentSeconds = clampSeconds(form.recordSegmentSeconds, 30, 1800, 300);
  }
  if (isRecordActionType(form.type) && form.recordCameras.length) {
    action.recordCameras = [...form.recordCameras].slice(0, RECORD_MAX_CAMERAS);
  }
  if (photo) {
    action.photoCamera = form.photoCamera || "dogcam";
    action.photoFrames = Math.min(
      PHOTO_MAX_FRAMES,
      Math.max(1, Math.round(Number(form.photoFrames) || 1))
    );
  }
  if (thermal) {
    action.thermalThreshold = clampThermalThreshold(form.thermalThreshold);
    action.thermalRegion = form.thermalRegion;
  }
  if (speak) {
    action.speakText = speakResult?.text ?? "";
    action.speakSeconds =
      form.speakSeconds > 0
        ? Math.min(SPEAK_MAX_SECS, Math.round(Number(form.speakSeconds) || 0))
        : 0;
  }
  return action;
}
