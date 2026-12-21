/**
 * 机器狗前置摄像头（背包 `dogcam`）——「设备详情」与「手动遥控」共用同一路。
 *
 * 口径与桌面端 `business/web/src/composables/useFrontCamera.ts` 保持一致：
 * 板端 relay 把本体前置 RTSP 归一化成 `dogcam`，默认走平台中继
 * （`/api/backpack/whep/dogcam/whep` → 平台 mediamtx）；只有中继不在且页面
 * 本身在内网时才退回浏览器直连板端 mediamtx。状态按设备编号缓存 15s，
 * 多开抽屉 / 弹层时不反复请求。
 */
import { computed, onBeforeUnmount, onMounted, ref } from "vue";
import { backpackApi, loadStatus, type BackpackDevice, type BackpackStatus } from "@/api/backpack";
import { isPrivateOrigin } from "@/utils/runtime";

/** 前置通道在 mediamtx / 平台中继里的固定名字（与板端 `mediamtx.yml` 一致） */
export const FRONT_STREAM = "dogcam";

const SHARE_TTL_MS = 15_000;
const POLL_MS = 20_000;

const statusCache = new Map<string, { at: number; data: BackpackStatus }>();
const statusPending = new Map<string, Promise<BackpackStatus>>();
let devicesCache: { at: number; list: BackpackDevice[] } | null = null;
let devicesPending: Promise<BackpackDevice[]> | null = null;

function cacheKey(device?: string | null): string {
  return (device ?? "").trim();
}

async function sharedStatus(device: string, force = false): Promise<BackpackStatus> {
  const cached = statusCache.get(device);
  if (!force && cached && Date.now() - cached.at < SHARE_TTL_MS) return cached.data;
  let pending = statusPending.get(device);
  if (!pending) {
    pending = loadStatus(device)
      .then(data => {
        statusCache.set(device, { at: Date.now(), data });
        return data;
      })
      .finally(() => {
        statusPending.delete(device);
      });
    statusPending.set(device, pending);
  }
  return pending;
}

async function sharedDevices(force = false): Promise<BackpackDevice[]> {
  if (!force && devicesCache && Date.now() - devicesCache.at < SHARE_TTL_MS) {
    return devicesCache.list;
  }
  if (!devicesPending) {
    devicesPending = backpackApi
      .devices()
      .then(data => {
        const list = data.devices ?? [];
        devicesCache = { at: Date.now(), list };
        return list;
      })
      .finally(() => {
        devicesPending = null;
      });
  }
  return devicesPending;
}

function resolveDevice(wanted: string, list: BackpackDevice[]): string {
  if (!wanted) return "";
  return list.some(item => item.id === wanted) ? wanted : "";
}

export type FrontCameraPath = "direct" | "relay" | "none";

export function frontCameraPath(
  status: BackpackStatus | null,
  relayOnline: boolean,
  relayKnown = true
): FrontCameraPath {
  if (!status?.configured) return "none";
  if (relayOnline || !relayKnown) return "relay";
  return isPrivateOrigin() && status.webrtc.base ? "direct" : "relay";
}

export function useFrontCamera(device?: () => string | null | undefined) {
  const status = ref<BackpackStatus | null>(null);
  const devices = ref<BackpackDevice[]>([]);
  const devicesKnown = ref(false);
  const activeDevice = ref("");
  const error = ref("");
  let timer: ReturnType<typeof setInterval> | null = null;

  async function refresh(force = false) {
    try {
      devices.value = await sharedDevices(force);
      devicesKnown.value = true;
    } catch {
      // 清单失败保留上一次结果，别误判成中继离线
    }
    activeDevice.value = resolveDevice(cacheKey(device?.()), devices.value);
    try {
      status.value = await sharedStatus(activeDevice.value, force);
      error.value = "";
    } catch (cause) {
      error.value = cause instanceof Error ? cause.message : "读取背包状态失败";
    }
  }

  onMounted(() => {
    void refresh();
    timer = setInterval(() => {
      if (document.visibilityState === "hidden") return;
      void refresh();
    }, POLL_MS);
  });

  onBeforeUnmount(() => {
    if (timer) {
      clearInterval(timer);
      timer = null;
    }
  });

  const relayOnline = computed(() =>
    devices.value.find(item => item.id === activeDevice.value)?.streams.includes(FRONT_STREAM) ?? false
  );

  const path = computed<FrontCameraPath>(() => {
    if (activeDevice.value && devices.value.length > 1) return "relay";
    return frontCameraPath(status.value, relayOnline.value, devicesKnown.value);
  });

  const whepBase = computed(() => status.value?.webrtc.base ?? null);

  const hint = computed(() => {
    const current = status.value;
    if (error.value) return error.value;
    if (!current) return "正在读取背包状态…";
    if (!current.configured) return "";
    if (path.value === "direct" && !current.webrtc.base) {
      return "后端未给出浏览器可访问的背包地址（ROBODOG_BACKPACK_WEBRTC_URL）";
    }
    if (current.mode === "direct" && !current.agent.reachable) {
      return current.agent.error || "连不上背包 Agent：确认板端 Agent 已启动、手机与背包同网段";
    }
    return "";
  });

  const detail = computed(() => {
    if (path.value === "direct") return "现场直连（中继不可用）· 机器狗前置 WHEP";
    if (path.value === "relay") return "平台中继 · 机器狗前置 · 延时 ~300ms";
    return "";
  });

  return { path, whepBase, hint, detail, device: activeDevice };
}
