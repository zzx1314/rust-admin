/**
 * 路线坐标：画布像素 ↔ 地图坐标系（米）。
 * 与 `business/web/src/utils/coords.ts`、服务端 `domain/coords.rs` 同一份公式。
 * 画布 viewBox 仍取 800×460（等比铺进手机画布容器）。
 */
import type { MapVersion } from "@/api/types";

export const CANVAS_WIDTH = 800;
export const CANVAS_HEIGHT = 460;
export const SCHEMATIC_RESOLUTION = 0.1;
export const COORD_FRAME_MAP = "map";

export interface MapFrame {
  resolution: number;
  originX: number;
  originY: number;
  width: number;
  height: number;
  schematic: boolean;
}

export const SCHEMATIC_FRAME: MapFrame = {
  resolution: SCHEMATIC_RESOLUTION,
  originX: 0,
  originY: 0,
  width: CANVAS_WIDTH,
  height: CANVAS_HEIGHT,
  schematic: true
};

export function parseResolution(text?: string | null): number | null {
  if (!text) return null;
  const value = Number.parseFloat(text.trim().split(/\s+/)[0] ?? "");
  return Number.isFinite(value) && value > 0 ? value : null;
}

export function parseOrigin(text?: string | null): [number, number] | null {
  if (!text) return null;
  const parts = text.split(",").map(part => Number.parseFloat(part.trim()));
  if (parts.length < 2) return null;
  const [x, y] = parts;
  return Number.isFinite(x) && Number.isFinite(y) ? [x, y] : null;
}

export function frameOf(map?: MapVersion | null): MapFrame {
  if (!map) return SCHEMATIC_FRAME;
  const resolution = parseResolution(map.resolution);
  const origin = parseOrigin(map.origin);
  const width = map.mapWidth ?? 0;
  const height = map.mapHeight ?? 0;
  const hasPackage = Boolean(map.filePath && map.filePath.trim());
  if (!hasPackage || !resolution || !origin || width <= 0 || height <= 0) {
    return SCHEMATIC_FRAME;
  }
  return {
    resolution,
    originX: origin[0],
    originY: origin[1],
    width,
    height,
    schematic: false
  };
}

function layoutOf(frame: MapFrame) {
  const scale = Math.min(CANVAS_WIDTH / frame.width, CANVAS_HEIGHT / frame.height);
  const drawW = frame.width * scale;
  const drawH = frame.height * scale;
  return {
    scale,
    drawW,
    drawH,
    rectX: (CANVAS_WIDTH - drawW) / 2,
    rectY: (CANVAS_HEIGHT - drawH) / 2
  };
}

/** 地图（真实栅格）在 800×460 画布里的绘制矩形；示意坐标系没有底图返回 null */
export function rasterRectOf(
  frame: MapFrame,
  raster: { width: number; height: number; image: string } | null
): { href: string; x: number; y: number; width: number; height: number } | null {
  if (!raster || !raster.width || !raster.height || frame.schematic) return null;
  const { drawW, drawH, rectX, rectY } = layoutOf(frame);
  return { href: raster.image, x: rectX, y: rectY, width: drawW, height: drawH };
}

export function canvasToMap(frame: MapFrame, canvasX: number, canvasY: number) {
  const { drawW, drawH, rectX, rectY } = layoutOf(frame);
  const fx = (canvasX - rectX) / drawW;
  const fy = (canvasY - rectY) / drawH;
  return {
    x: Math.round((frame.originX + fx * frame.width * frame.resolution) * 100) / 100,
    y: Math.round((frame.originY + (1 - fy) * frame.height * frame.resolution) * 100) / 100
  };
}

export function mapToCanvas(frame: MapFrame, x: number, y: number) {
  const { drawW, drawH, rectX, rectY } = layoutOf(frame);
  const fx = (x - frame.originX) / (frame.width * frame.resolution);
  const fy = 1 - (y - frame.originY) / (frame.height * frame.resolution);
  return { x: rectX + fx * drawW, y: rectY + fy * drawH };
}

/** 地图覆盖范围（米） */
export function frameExtents(frame: MapFrame) {
  return {
    minX: frame.originX,
    minY: frame.originY,
    maxX: frame.originX + frame.width * frame.resolution,
    maxY: frame.originY + frame.height * frame.resolution
  };
}

/** 解析 `devices.position`（`"x, y"`，地图米） */
export function parseMapPosition(raw?: string | null): { x: number; y: number } | null {
  if (!raw) return null;
  const numbers = raw.match(/-?\d+(?:\.\d+)?/g);
  if (!numbers || numbers.length < 2) return null;
  const x = Number.parseFloat(numbers[0]);
  const y = Number.parseFloat(numbers[1]);
  return Number.isFinite(x) && Number.isFinite(y) ? { x, y } : null;
}
