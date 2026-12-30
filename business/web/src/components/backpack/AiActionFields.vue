<script setup lang="ts">
/**
 * 「AI 识别」动作的公共参数区（航点 / 航段共用）：
 * 识别相机多选、检测类型 / 数量 / 告警条件 / 正常回执，以及航段采集间隔。
 *
 * 场景 / 类别 / 置信度 / 引擎 / 云端模型仍由 `AiActionPicker.vue` 负责（与「实时视频」共用）。
 * 单点动作对话框与「批量设置 AI 识别」都用这里，字段口径只维护一份。
 *
 * 告警阈值（置信度 ≥ 0.xx）不再单独摆一个只读输入框：正上方的「置信度阈值」滑杆
 * 与执行参数摘要已经是同一个数，字段多一行就要多滚一次（2026-12 优化）。
 */
import { ElMessage } from "element-plus";
import AppIcon from "@/components/AppIcon.vue";
import {
  AI_CAMERA_MAX,
  AI_CAMERAS,
  DEFAULT_LEG_MAX_BOX_RATIO,
  DEFAULT_LEG_MIN_BOX_RATIO,
  LEG_NEAR_ZONES,
  legBoxRatioFromPercent,
  legBoxRatioPercentOf,
  legNearFractionFromPercent,
  legNearPercentOf,
  normalizeLegBoxRatioRange
} from "@/utils/constants";
import type { AiActionFormState } from "@/utils/aiAction";

const props = defineProps<{
  form: AiActionFormState;
  kind: "point" | "leg";
}>();

/** 多选识别相机：勾上 / 取消勾选，超过上限就挡回去（与业务平台 / 板端同一上限） */
function toggleAiCamera(value: string, checked: boolean) {
  const picked = props.form.aiCameras;
  if (checked) {
    if (picked.includes(value)) return;
    if (picked.length >= AI_CAMERA_MAX) {
      ElMessage.warning(`最多同时识别 ${AI_CAMERA_MAX} 路，先取消一路再选`);
      return;
    }
    picked.push(value);
  } else {
    const index = picked.indexOf(value);
    if (index >= 0) picked.splice(index, 1);
  }
}

function onAiCameraChange(value: string, event: Event) {
  const target = event.target as HTMLInputElement | null;
  toggleAiCamera(value, !!target?.checked);
}

/** 近距范围输入用百分比（5~95），保存时换算成小数比例 */
function onLegNearPercentChange(event: Event) {
  const target = event.target as HTMLInputElement | null;
  props.form.aiLegNearFraction = legNearFractionFromPercent(target?.value);
  if (target) target.value = String(legNearPercentOf(props.form.aiLegNearFraction));
}

/** 目标占比过滤：最小 / 最大百分比输入，保存时换算成小数比例（min > max 自动互换） */
function applyLegBoxRatio(min: number, max: number) {
  const [lo, hi] = normalizeLegBoxRatioRange(min, max);
  props.form.aiLegMinBoxRatio = lo;
  props.form.aiLegMaxBoxRatio = hi;
}

function onLegMinBoxPercentChange(event: Event) {
  const target = event.target as HTMLInputElement | null;
  applyLegBoxRatio(
    legBoxRatioFromPercent(target?.value, DEFAULT_LEG_MIN_BOX_RATIO),
    props.form.aiLegMaxBoxRatio
  );
  if (target) target.value = String(legBoxRatioPercentOf(props.form.aiLegMinBoxRatio));
}

function onLegMaxBoxPercentChange(event: Event) {
  const target = event.target as HTMLInputElement | null;
  applyLegBoxRatio(
    props.form.aiLegMinBoxRatio,
    legBoxRatioFromPercent(target?.value, DEFAULT_LEG_MAX_BOX_RATIO)
  );
  if (target) {
    target.value = String(
      legBoxRatioPercentOf(props.form.aiLegMaxBoxRatio, DEFAULT_LEG_MAX_BOX_RATIO)
    );
  }
}
</script>

<template>
  <div class="field" style="grid-column: 1 / -1">
    <label>
      识别相机
      <span class="muted">（可多选，最多 {{ AI_CAMERA_MAX }} 路）</span>
      <span
        class="rt-info"
        title="选几路板端就同时识别几路（NPU 单模型分时轮询，每路帧率 ≈ 3 fps / 路数）。机器狗前置被遮挡 / 朝墙时把背包相机也勾上；不勾 = 用板端当前那几路（不会覆盖操作员在实时视频里手动切的）。"
        aria-label="识别相机说明"
      >
        <AppIcon name="info" :size="13" />
      </span>
    </label>
    <div style="display: flex; gap: 16px; flex-wrap: wrap">
      <label v-for="camera in AI_CAMERAS" :key="camera.value" class="chk">
        <input
          type="checkbox"
          :checked="form.aiCameras.includes(camera.value)"
          @change="onAiCameraChange(camera.value, $event)"
        />
        {{ camera.label }}
      </label>
    </div>
  </div>
  <template v-if="kind === 'leg'">
    <div class="field">
      <label>采集间隔 <span class="muted">（秒，默认 10）</span></label>
      <input
        v-model.number="form.aiLegAlertInterval"
        class="input mono"
        type="number"
        min="0"
        max="3600"
        step="1"
        title="同一类别的近距离目标按这个间隔采集 / 上报（0 = 不按时间抑制）"
      />
    </div>
    <div class="field">
      <label>
        近距离判定
        <span
          class="rt-info"
          title="画框进入所选方位的近距范围才算近距离目标：下方 / 上方看底边 / 顶边，左方 / 右方看左边 / 右边；默认下方、范围 1/3（历史行为）"
        >
          <AppIcon name="info" :size="13" />
        </span>
      </label>
      <select
        v-model="form.aiLegNearZone"
        class="select"
        title="近距离判定方位：画框进入该方位的近距范围才会采集 / 上报"
      >
        <option v-for="zone in LEG_NEAR_ZONES" :key="zone.value" :value="zone.value">
          {{ zone.label }}
        </option>
      </select>
    </div>
    <div class="field">
      <label>
        近距范围
        <span class="muted">（%，默认 33 ≈ 1/3）</span>
        <span
          class="rt-info"
          title="画框进入所选方位、占画面该轴的比例即算近距离；默认 1/3（33%），可自定义 5%~95%"
        >
          <AppIcon name="info" :size="13" />
        </span>
      </label>
      <input
        class="input mono"
        type="number"
        min="5"
        max="95"
        step="1"
        :value="legNearPercentOf(form.aiLegNearFraction)"
        title="近距离范围：所选方位占画面高度的百分比（上/下方）或宽度的百分比（左/右方），默认 33%"
        @change="onLegNearPercentChange"
      />
    </div>
    <div class="field" style="grid-column: 1 / -1">
      <label class="chk">
        <input v-model="form.aiLegBoxRatioEnabled" type="checkbox" />
        目标占比过滤
        <span
          class="rt-info"
          title="开启后只保留「画框面积 / 整帧面积」在最小~最大占比之间的目标（存在性 / 数量任务都过滤）；关 = 不过滤（默认，老路线行为不变）。坐标缺失的框不拦。"
          aria-label="目标占比过滤说明"
        >
          <AppIcon name="info" :size="13" />
        </span>
      </label>
      <div
        v-if="form.aiLegBoxRatioEnabled"
        style="display: flex; gap: 12px; align-items: center; flex-wrap: wrap"
      >
        <label class="muted">最小占比 %</label>
        <input
          class="input mono"
          type="number"
          min="0"
          max="95"
          step="1"
          :value="legBoxRatioPercentOf(form.aiLegMinBoxRatio)"
          title="目标最小占比：画框面积占整帧面积的百分比（默认 2%），小于它的目标不告警 / 不计数"
          @change="onLegMinBoxPercentChange"
        />
        <label class="muted">最大占比 %</label>
        <input
          class="input mono"
          type="number"
          min="0"
          max="100"
          step="1"
          :value="legBoxRatioPercentOf(form.aiLegMaxBoxRatio, DEFAULT_LEG_MAX_BOX_RATIO)"
          title="目标最大占比：画框面积占整帧面积的百分比（默认 100%），大于它的目标不告警 / 不计数"
          @change="onLegMaxBoxPercentChange"
        />
      </div>
    </div>
  </template>
  <div class="field">
    <label>检测类型</label>
    <select
      v-model="form.checkType"
      class="select"
      :title="`决定${kind === 'leg' ? '整段识别期间' : '到点停留期间'}是只判「能否找到目标」，还是要核对数量`"
    >
      <option value="exist">检测是否存在</option>
      <option value="count">检测数量是否正确</option>
    </select>
  </div>
  <!-- 检查目标数量：只有数量任务需要，且必填 -->
  <div v-if="form.checkType === 'count'" class="field">
    <label>检查目标数量 <em>*</em></label>
    <input
      v-model.number="form.expectCount"
      class="input mono"
      type="number"
      min="1"
      max="999"
      placeholder="如 3"
      title="板端把 AI 检出的目标数与它比对，不一致（含一个都没找到）上报数量告警"
    />
  </div>
  <!-- 存在性任务：告警条件二选一 -->
  <div v-else class="field">
    <label>
      告警条件
      <span
        class="rt-info"
        title="检出目标时告警：适合不该出现的目标（明火、消防通道占用）；未检出目标时告警：适合必须存在的目标（灭火器、气体钢瓶），命中只落任务时间线、不告警"
      >
        <AppIcon name="info" :size="13" />
      </span>
    </label>
    <label
      class="chk"
      title="检出目标即告警（告警中心 + 企业微信 + 自动建单）；适合「不该出现」的目标"
    >
      <input v-model="form.alertOn" type="radio" value="present" />
      检出目标时告警
    </label>
    <label
      class="chk"
      title="看满停留时长仍零检出才告警；适合「必须有」的目标，命中只记任务时间线、不告警"
    >
      <input v-model="form.alertOn" type="radio" value="missing" />
      未检出目标时告警
    </label>
  </div>
  <!-- 未触发告警也通知：两种任务通用，只推企微回执，不落告警、不建工单 -->
  <div class="field">
    <label
      class="chk"
      title="本轮未达到告警条件时，也发一条企业微信群回执（不落告警、不建工单）；数量任务即「数量一致也通知」"
    >
      <input v-model="form.notifyWhenOk" type="checkbox" />
      {{ form.checkType === "count" ? "数量一致也通知" : "未触发告警也通知" }}
    </label>
  </div>
</template>
