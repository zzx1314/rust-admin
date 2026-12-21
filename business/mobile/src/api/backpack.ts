/**
 * 背包（板端 Agent / 推流中继）接口的最小移动端子集。
 *
 * 只保留设备详情 / 手动遥控里播放前置摄像头需要的字段：状态与设备清单。
 * 完整契约见 `business/docs/backpack-video-integration.md`。
 */
import { get } from "./http";

export interface BackpackDevice {
  /** 设备编号；空串 = 默认设备（旧单机配置） */
  id: string;
  label: string;
  online: boolean;
  configured: boolean;
  streams: string[];
  transport?: "rtsp" | "ws" | null;
}

export interface BackpackStatus {
  configured: boolean;
  device?: string;
  deviceLabel?: string | null;
  mode?: "direct" | "proxy" | "tunnel" | "none";
  tunnel?: { available: boolean; device: string };
  direct?: { apiBase: string; webrtcBase: string | null };
  agent: { base: string; reachable: boolean; error: string };
  webrtc: { base: string | null };
  relay?: unknown;
}

export const backpackApi = {
  status: (transport?: "tunnel", device?: string | null) =>
    get<BackpackStatus>("/backpack/status", {
      transport: transport || undefined,
      device: (device ?? "").trim() || undefined
    }),
  devices: () => get<{ devices: BackpackDevice[] }>("/backpack/devices")
};

/**
 * 拉一次完整状态，保证直连探测失败时能退到设备客户端隧道（与桌面端同一口径）。
 *
 * 移动端只看视频：直连模式下不需要板端 Agent 的相机清单，状态里的 `webrtc.base`
 * 已经足够拼直连 WHEP；但如果浏览器/WebView 与背包不在同网段，直连探测会失败，
 * 此时带上 `?transport=tunnel` 重拉一次，让平台走设备客户端代调。
 */
export async function loadStatus(device?: string | null): Promise<BackpackStatus> {
  const shell = await backpackApi.status(undefined, device);
  if (shell.mode !== "direct" || !shell.direct?.apiBase) return shell;
  const apiBase = shell.direct.apiBase.replace(/\/+$/, "");
  const reachable = await probeAgent(apiBase);
  if (!reachable && shell.tunnel?.available) {
    try {
      return await backpackApi.status("tunnel", device);
    } catch {
      return shell;
    }
  }
  return reachable
    ? shell
    : {
        ...shell,
        agent: {
          base: apiBase,
          reachable: false,
          error: `连不上背包 Agent（${apiBase}）`
        }
      };
}

async function probeAgent(apiBase: string): Promise<boolean> {
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), 4000);
  try {
    const response = await fetch(`${apiBase}/api/cameras`, {
      signal: controller.signal,
      cache: "no-store"
    });
    return response.ok;
  } catch {
    return false;
  } finally {
    clearTimeout(timeout);
  }
}
