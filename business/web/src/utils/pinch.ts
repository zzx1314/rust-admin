/**
 * 触摸双指缩放（pinch）指针跟踪器。
 *
 * 只负责「当前按着哪几根手指、两指距离 / 中点怎么变」，不动任何视图 ——
 * 怎么缩放由调用方按自己的坐标系算（`TaskLiveMap` 用 viewBox 坐标，
 * 路线编辑器用 zoom + pan）。滚轮 / 鼠标缩放的逻辑不变。
 *
 * 用法：
 * 1. `pointerdown` 调 `down(id, {x,y})`，返回 `true` = 这一下刚凑齐两根手指，
 *    调用方据此进入双指手势（取消单指拖动 / 平移，避免两种手势互相打架）；
 * 2. `pointermove` 调 `move(id, {x,y})`，手势中返回当前两指中点与距离比例；
 * 3. `pointerup` / `pointercancel` 调 `up(id)`，返回 `true` = 双指手势结束。
 */

export interface PinchPoint {
  x: number;
  y: number;
}

export interface PinchFrame {
  /** 当前两指中点的屏幕坐标 */
  mid: PinchPoint;
  /** 两指当前距离（屏幕像素） */
  distance: number;
  /** 相对手势开始时的距离比例：> 1 放大、< 1 缩小 */
  ratio: number;
}

export class PinchTracker {
  private pointers = new Map<number, PinchPoint>();
  private startDistance = 0;
  private startMidPoint: PinchPoint = { x: 0, y: 0 };
  private active = false;

  /** 当前按下的指针数 */
  get count() {
    return this.pointers.size;
  }

  /** 是否正处于双指手势中 */
  get pinching() {
    return this.active;
  }

  /** 手势开始时的两指中点（屏幕坐标） */
  get startMid() {
    return { ...this.startMidPoint };
  }

  /** 当前按下的指针 id 列表（双指开始时用来给两根手指都挂 capture） */
  ids() {
    return [...this.pointers.keys()];
  }

  has(id: number) {
    return this.pointers.has(id);
  }

  /** 记录 pointerdown；返回 true = 刚好凑齐两根手指，双指手势开始 */
  down(id: number, point: PinchPoint): boolean {
    this.pointers.set(id, { ...point });
    if (this.pointers.size === 2) {
      this.startDistance = this.measureDistance();
      const mid = this.measureMid();
      this.startMidPoint = mid ?? { x: 0, y: 0 };
      this.active = this.startDistance >= 1;
      return this.active;
    }
    return false;
  }

  /** 记录 pointermove；非双指手势中返回 null */
  move(id: number, point: PinchPoint): PinchFrame | null {
    if (!this.pointers.has(id)) return null;
    this.pointers.set(id, { ...point });
    if (!this.active) return null;
    const distance = this.measureDistance();
    const mid = this.measureMid();
    if (!mid || !Number.isFinite(distance) || this.startDistance <= 0) return null;
    return {
      mid,
      distance,
      ratio: distance / this.startDistance
    };
  }

  /** 记录 pointerup / pointercancel；返回 true = 双指手势就此结束 */
  up(id: number): boolean {
    if (!this.pointers.delete(id)) return false;
    if (!this.active) return false;
    if (this.pointers.size < 2) {
      this.active = false;
      return true;
    }
    // 三指抬起一根后仍剩两根：以剩下的两指重新起算，避免比例突然跳变
    if (this.pointers.size >= 2) {
      this.startDistance = this.measureDistance();
      const mid = this.measureMid();
      if (mid) this.startMidPoint = mid;
    }
    return false;
  }

  /** 清空所有跟踪状态（换图 / 卸载时用） */
  reset() {
    this.pointers.clear();
    this.active = false;
    this.startDistance = 0;
  }

  private measureDistance() {
    const [a, b] = [...this.pointers.values()];
    if (!a || !b) return 0;
    return Math.hypot(a.x - b.x, a.y - b.y);
  }

  private measureMid(): PinchPoint | null {
    const [a, b] = [...this.pointers.values()];
    if (!a || !b) return null;
    return { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 };
  }
}
