/**
 * 「AI 识别」动作的共享表单状态 / 校验辅助 / 字段生成。
 *
 * 路线编辑器单点动作对话框（`saveAction`）与「批量设置 AI 识别」共用这一份口径，
 * 避免两处各写一套字段拼装；字段含义见 `api/types.ts::RoutePointAction`。
 */
import type { AiAlertOn, AiCheckType, AiLegNearZone, RoutePointAction } from "@/api/types";
import {
  AI_CAMERA_MAX,
  AI_CAMERAS,
  DEFAULT_LEG_MAX_BOX_RATIO,
  DEFAULT_LEG_MIN_BOX_RATIO,
  DEFAULT_LEG_NEAR_FRACTION,
  normalizeLegBoxRatioRange,
  normalizeLegNearFraction,
  normalizeLegNearZone
} from "@/utils/constants";

export interface AiActionFormState {
  /** 背包模型场景（Agent 的 `task`） */
  scene: string;
  aiEngine: "local" | "cloud" | "hybrid";
  aiCloudModel: string;
  aiLabelNotes: Record<string, string>;
  labels: string[];
  aiConf: number;
  checkType: AiCheckType;
  expectCount: number | null;
  alertOn: AiAlertOn;
  notifyWhenOk: boolean;
  aiCameras: string[];
  aiLegAlertInterval: number;
  /** 航段近距离判定方位（上方/下方/左方/右方），缺省 `bottom` */
  aiLegNearZone: AiLegNearZone;
  /** 航段近距离范围（占画面该轴比例，默认 1/3，5%~95%） */
  aiLegNearFraction: number;
  /** 航段目标占比过滤开关（默认关；开启后只保留占比在 [min, max] 内的目标） */
  aiLegBoxRatioEnabled: boolean;
  /** 航段目标占比过滤下限（占整帧面积比例，默认 2%） */
  aiLegMinBoxRatio: number;
  /** 航段目标占比过滤上限（占整帧面积比例，默认 100%） */
  aiLegMaxBoxRatio: number;
}

export interface AiPatchGroups {
  scene: boolean;
  labels: boolean;
  conf: boolean;
  cameras: boolean;
  task: boolean;
  notify: boolean;
  legInterval: boolean;
  legNear: boolean;
  legBoxRatio: boolean;
}

export type AiComposeParam = (
  scene: string,
  labels: string[],
  engine: "local" | "cloud" | "hybrid"
) => string;

export function createAiActionFormState(): AiActionFormState {
  return {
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
    aiLegMaxBoxRatio: DEFAULT_LEG_MAX_BOX_RATIO
  };
}

/** 与后端 `ai_patrol::is_ai_action` / 客户端同一规则（类型名含 `AI` 或 `识别`） */
export function isAiActionKind(type?: string | null) {
  const text = type ?? "";
  return text.toUpperCase().includes("AI") || text.includes("识别");
}

/** 从阈值文案里还原置信度（`置信度 ≥ 0.35` → 0.35） */
export function parseConfidence(threshold?: string | null) {
  const match = /(\d*\.?\d+)/.exec(String(threshold ?? ""));
  const value = match ? Number(match[1]) : NaN;
  return Number.isFinite(value) && value > 0 && value <= 1 ? value : 0.35;
}

/** 从动作里读多选相机：新字段 `aiCameras` 优先，老数据 `aiCamera` 单路兜底 */
export function actionAiCameras(action: {
  aiCameras?: string[] | null;
  aiCamera?: string | null;
}): string[] {
  const list = Array.isArray(action.aiCameras) ? action.aiCameras : [];
  const valid = list
    .map(value => String(value ?? "").trim())
    .filter(value => AI_CAMERAS.some(item => item.value === value))
    .slice(0, AI_CAMERA_MAX);
  if (valid.length) return valid;
  return AI_CAMERAS.some(item => item.value === action.aiCamera)
    ? [action.aiCamera as string]
    : [];
}

/** 把已保存动作回填成 AI 表单（老字段 `alertWhenMissing` / `notifyWhenCountOk` 也归一化） */
export function aiActionFormFromExisting(
  existing: Partial<RoutePointAction> | null | undefined
): AiActionFormState {
  const base = createAiActionFormState();
  if (!existing) return base;
  const [legMinBoxRatio, legMaxBoxRatio] = normalizeLegBoxRatioRange(
    existing.aiLegMinBoxRatio,
    existing.aiLegMaxBoxRatio
  );
  return {
    ...base,
    scene: existing.scene ?? "",
    aiEngine:
      existing.aiEngine === "cloud"
        ? "cloud"
        : existing.aiEngine === "hybrid"
          ? "hybrid"
          : "local",
    aiCloudModel: existing.aiCloudModel ?? "",
    aiLabelNotes: { ...(existing.aiLabelNotes ?? {}) },
    labels: [...(existing.labels ?? [])],
    aiConf: parseConfidence(existing.threshold),
    checkType:
      existing.checkType ??
      (existing.expectCount != null && Number(existing.expectCount) > 0 ? "count" : "exist"),
    expectCount: existing.expectCount ?? null,
    alertOn:
      existing.alertOn === "missing" ||
      (!existing.alertOn && existing.alertWhenMissing === true)
        ? "missing"
        : "present",
    notifyWhenOk: (existing.notifyWhenOk ?? existing.notifyWhenCountOk ?? false) === true,
    aiCameras: actionAiCameras(existing),
    aiLegAlertInterval: Math.max(
      0,
      Math.min(3600, Math.round(Number(existing.aiLegAlertInterval ?? 10)))
    ),
    aiLegNearZone: normalizeLegNearZone(existing.aiLegNearZone),
    aiLegNearFraction: normalizeLegNearFraction(existing.aiLegNearFraction),
    aiLegBoxRatioEnabled: existing.aiLegBoxRatioEnabled === true,
    aiLegMinBoxRatio: legMinBoxRatio,
    aiLegMaxBoxRatio: legMaxBoxRatio
  };
}

/** 只保留已勾选标签的非空说明（保存 `aiLabelNotes` 用） */
export function cleanAiLabelNotes(
  form: Pick<AiActionFormState, "labels" | "aiLabelNotes">
): Record<string, string> {
  const out: Record<string, string> = {};
  for (const name of form.labels) {
    const note = (form.aiLabelNotes[name] ?? "").trim();
    if (note) out[name] = note;
  }
  return out;
}

/**
 * 场景 + 类别 + 推理引擎 → 可读执行参数（后端按 `param` 展示 / 关键词兜底）。
 * `labelZhOf` 提供模型目录里的中文类别名；找不到时保留原 label。
 */
export function composeAiParamValues(
  scene: string,
  labels: string[],
  engine: string,
  sceneName: string,
  labelZhOf: (scene: string, name: string) => string | null
): string | null {
  if (!sceneName) return null;
  const picked = labels
    .map(name => labelZhOf(scene, name) ?? name)
    .filter(Boolean);
  const engineLabel =
    engine === "cloud"
      ? " · 云端大模型"
      : engine === "hybrid"
        ? " · 本地优先+云端确认"
        : "";
  return `${sceneName}${engineLabel} · ${picked.length ? picked.join(" / ") : "全部类别"}`;
}

/**
 * 按表单生成 AI 识别动作的结构化字段（与 `saveAction` 原口径一致）。
 * 不包含 `type` / `param` / `trigger` / `retry`。
 */
export function buildAiActionFields(
  form: AiActionFormState,
  kind: "point" | "leg"
): Partial<RoutePointAction> {
  const countTask = form.checkType === "count";
  const expectCount = Math.max(1, Math.min(999, Number(form.expectCount) || 0));
  const notes = cleanAiLabelNotes(form);
  const fields: Partial<RoutePointAction> = {
    threshold: `置信度 ≥ ${(Number(form.aiConf) || 0.35).toFixed(2)}`,
    checkType: form.checkType
  };
  const scene = form.scene.trim();
  if (scene) fields.scene = scene;
  if (form.aiEngine !== "local") {
    fields.aiEngine = form.aiEngine;
    if (form.aiCloudModel) fields.aiCloudModel = form.aiCloudModel;
    if (Object.keys(notes).length) fields.aiLabelNotes = notes;
  }
  if (form.labels.length) fields.labels = [...form.labels];
  if (kind === "leg") {
    fields.aiLegAlertInterval = Math.max(
      0,
      Math.min(3600, Math.round(Number(form.aiLegAlertInterval) || 0))
    );
    fields.aiLegNearZone = normalizeLegNearZone(form.aiLegNearZone);
    fields.aiLegNearFraction = normalizeLegNearFraction(form.aiLegNearFraction);
    const [legMinBoxRatio, legMaxBoxRatio] = normalizeLegBoxRatioRange(
      form.aiLegMinBoxRatio,
      form.aiLegMaxBoxRatio
    );
    fields.aiLegBoxRatioEnabled = form.aiLegBoxRatioEnabled === true;
    fields.aiLegMinBoxRatio = legMinBoxRatio;
    fields.aiLegMaxBoxRatio = legMaxBoxRatio;
  }
  if (countTask) {
    fields.expectCount = expectCount;
  } else {
    fields.alertOn = form.alertOn;
  }
  if (form.notifyWhenOk) fields.notifyWhenOk = true;
  if (!countTask && form.alertOn === "missing") fields.alertWhenMissing = true;
  if (countTask && form.notifyWhenOk) fields.notifyWhenCountOk = true;
  if (form.aiCameras.length) {
    const cameras = form.aiCameras
      .map(value => String(value ?? "").trim())
      .filter(value => AI_CAMERAS.some(item => item.value === value))
      .slice(0, AI_CAMERA_MAX);
    if (cameras.length) {
      fields.aiCameras = cameras;
      fields.aiCamera = cameras[0];
    }
  }
  return fields;
}

/**
 * 批量「修改已有 AI 动作」：按勾选的分组把表单字段合并进已有动作，
 * 未勾选的分组保留原值（例如只改相机，保留原来的模型 / 类别 / 数量策略）。
 */
export function mergeAiAction(
  existing: RoutePointAction,
  form: AiActionFormState,
  kind: "point" | "leg",
  groups: AiPatchGroups,
  composeParam: AiComposeParam
): RoutePointAction {
  const out = JSON.parse(JSON.stringify(existing)) as RoutePointAction;
  const fresh = buildAiActionFields(form, kind);

  if (groups.scene) {
    const scene = form.scene.trim();
    if (scene) out.scene = scene;
    else delete out.scene;
    if (form.aiEngine !== "local") {
      out.aiEngine = form.aiEngine;
      if (form.aiCloudModel) out.aiCloudModel = form.aiCloudModel;
      else delete out.aiCloudModel;
    } else {
      delete out.aiEngine;
      delete out.aiCloudModel;
      delete out.aiLabelNotes;
    }
  }
  if (groups.labels) {
    if (form.labels.length) out.labels = [...form.labels];
    else delete out.labels;
    const engine = out.aiEngine === "cloud" || out.aiEngine === "hybrid" ? out.aiEngine : "local";
    const notes = cleanAiLabelNotes(form);
    if (engine !== "local" && Object.keys(notes).length) out.aiLabelNotes = notes;
    else delete out.aiLabelNotes;
  }
  if (groups.conf) out.threshold = fresh.threshold;
  if (groups.cameras) {
    if (fresh.aiCameras?.length) {
      out.aiCameras = [...fresh.aiCameras];
      out.aiCamera = fresh.aiCamera;
    } else {
      delete out.aiCameras;
      delete out.aiCamera;
    }
  }
  if (groups.task) {
    out.checkType = form.checkType;
    const countTask = form.checkType === "count";
    if (countTask) {
      out.expectCount = Math.max(1, Math.min(999, Number(form.expectCount) || 0));
    } else {
      delete out.expectCount;
      out.alertOn = form.alertOn;
    }
  }
  if (groups.notify) {
    if (form.notifyWhenOk) out.notifyWhenOk = true;
    else delete out.notifyWhenOk;
  }
  if (kind === "leg" && groups.legInterval) {
    out.aiLegAlertInterval = Math.max(
      0,
      Math.min(3600, Math.round(Number(form.aiLegAlertInterval) || 0))
    );
  }
  if (kind === "leg" && groups.legNear) {
    out.aiLegNearZone = normalizeLegNearZone(form.aiLegNearZone);
    out.aiLegNearFraction = normalizeLegNearFraction(form.aiLegNearFraction);
  }
  if (kind === "leg" && groups.legBoxRatio) {
    const [minRatio, maxRatio] = normalizeLegBoxRatioRange(
      form.aiLegMinBoxRatio,
      form.aiLegMaxBoxRatio
    );
    out.aiLegBoxRatioEnabled = form.aiLegBoxRatioEnabled === true;
    out.aiLegMinBoxRatio = minRatio;
    out.aiLegMaxBoxRatio = maxRatio;
  }

  // 归一化「数量任务 / 存在性任务」互斥字段与老别名，保证最终动作自洽。
  if (groups.task || groups.notify) {
    const inferredCount =
      out.checkType !== undefined
        ? out.checkType === "count"
        : out.expectCount != null && Number(out.expectCount) > 0;
    const expectCount = Math.max(1, Math.min(999, Number(out.expectCount) || 0));
    const alertOn: AiAlertOn =
      out.alertOn === "missing" || (!out.alertOn && out.alertWhenMissing === true)
        ? "missing"
        : "present";
    const notify = out.notifyWhenOk === true || out.notifyWhenCountOk === true;
    out.checkType = inferredCount ? "count" : "exist";
    delete out.expectCount;
    delete out.alertOn;
    delete out.alertWhenMissing;
    delete out.notifyWhenOk;
    delete out.notifyWhenCountOk;
    if (inferredCount) {
      out.expectCount = expectCount;
      if (notify) out.notifyWhenCountOk = true;
    } else {
      out.alertOn = alertOn;
      if (alertOn === "missing") out.alertWhenMissing = true;
      if (notify) out.notifyWhenOk = true;
    }
  }

  if (groups.scene || groups.labels || groups.conf || groups.task) {
    const engine = out.aiEngine === "cloud" || out.aiEngine === "hybrid" ? out.aiEngine : "local";
    const nextParam = composeParam(out.scene ?? "", out.labels ?? [], engine);
    if (nextParam) out.param = nextParam;
  }
  return out;
}
