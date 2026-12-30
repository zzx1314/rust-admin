"""航段数量核对（`scope=leg` + `check_type=count`）的跨帧计数逻辑。

为什么单独一份：航点数量核对只采 `DETECT_PLAN_COUNT_SAMPLE`（默认 3）帧取最大，
航段上那等于「前 1 秒说了算」。航段要走完整段，需要：

- **单帧严格去重**：只抑制同 label 的重复框（高 IoU + 面积比接近，或中心几乎重合），
  不把并排/堆叠的真实目标合并（宁可不合并也不漏算）；
- **`unique` 模式（默认）**：跨帧把同一目标关联成 track —— 同一相机、同一 label、
  时间间隔 ≤ `max_gap`、面积比接近，且 IoU ≥ `min_iou` 或中心距 ≤ `max_dist`
  （按 track 自身速度外推预测位置再比，抵消机器狗自运动断轨）；云端模型在同一次
  多图请求里给的同一个 `(batch, track)` 编号会强制关联，跨批编号沿用只在几何合理时
  放宽门限。`min_hits` > 1 时只算命中至少 N 帧的 track（压单帧误检）。
  `found_count` = 整段**不同目标数**（同一目标多帧只算 1 次）；
- **`max` 模式**：不跨帧合并，`found_count` = 全程「同一帧最多同时看到几个」。

时间口径统一用**帧的抓帧时刻**（云端结果的 `_ts`），不用结果到达时间；多帧批量时
帧仍按抓帧时间顺序进。纯 Python、无外部依赖，方便单测。
"""
from __future__ import annotations

import time

# 面积比门限：两个框面积相差超过 3.3 倍不当作同一个目标（被遮挡 / 远了近了）
_MIN_AREA_RATIO = 0.3


def _norm_rect(box, frame_w, frame_h):
    """box（像素坐标）→ 归一化 rect `(x1,y1,x2,y2)`；缺坐标 / 非法返回 None。"""
    try:
        fw = float(frame_w)
        fh = float(frame_h)
        x1 = float(box.get("x1")) / fw
        y1 = float(box.get("y1")) / fh
        x2 = float(box.get("x2")) / fw
        y2 = float(box.get("y2")) / fh
    except (TypeError, ValueError, ZeroDivisionError):
        return None
    if x2 <= x1 or y2 <= y1:
        return None
    return max(0.0, x1), max(0.0, y1), min(1.0, x2), min(1.0, y2)


def _area(rect):
    if not rect:
        return 0.0
    return max(0.0, rect[2] - rect[0]) * max(0.0, rect[3] - rect[1])


def _iou(a, b):
    ix1, iy1 = max(a[0], b[0]), max(a[1], b[1])
    ix2, iy2 = min(a[2], b[2]), min(a[3], b[3])
    iw, ih = max(0.0, ix2 - ix1), max(0.0, iy2 - iy1)
    inter = iw * ih
    if inter <= 0:
        return 0.0
    union = _area(a) + _area(b) - inter
    return inter / union if union > 0 else 0.0


def _center(rect):
    return ((rect[0] + rect[2]) / 2.0, (rect[1] + rect[3]) / 2.0)


def _center_dist(a, b):
    ax, ay = _center(a)
    bx, by = _center(b)
    return ((ax - bx) ** 2 + (ay - by) ** 2) ** 0.5


def _rect_at_center(rect, cx, cy):
    """把 rect 平移到新的中心 `(cx, cy)`（宽高不变，裁到 0~1）。"""
    w = max(0.0, rect[2] - rect[0])
    h = max(0.0, rect[3] - rect[1])
    x1 = max(0.0, min(1.0 - w, cx - w / 2.0))
    y1 = max(0.0, min(1.0 - h, cy - h / 2.0))
    return (x1, y1, min(1.0, x1 + w), min(1.0, y1 + h))


def _area_ratio(a, b):
    aa, ab = _area(a), _area(b)
    if aa <= 0 or ab <= 0:
        return 0.0
    return min(aa, ab) / max(aa, ab)


class LegCounter:
    """整段航段的逐帧计数 + 跨帧唯一目标跟踪。"""

    def __init__(self, mode="unique", min_iou=0.25, max_dist=0.18,
                 max_gap=8.0, dedup_iou=0.7, dedup_ratio=0.6,
                 same_cam=True, velocity=True, min_hits=1,
                 max_speed=1.5, predict_max_gap=3.0):
        self.mode = "max" if str(mode or "").strip().lower() == "max" else "unique"
        self.min_iou = float(min_iou)
        self.max_dist = float(max_dist)
        self.max_gap = max(0.1, float(max_gap))
        self.dedup_iou = float(dedup_iou)
        self.dedup_ratio = float(dedup_ratio)
        # 跨相机不做几何关联：不同相机的归一化坐标没有几何意义，混着匹配会
        # 把「左后画面里的一个目标」和「前置画面里另一个目标」误并成一个。
        self.same_cam = bool(same_cam)
        # 机器狗在走，目标框每帧会整体平移：用 track 自身速度预测下一帧位置再关联，
        # 避免 IoU/上一帧中心距因为自运动断轨（同一目标被重复计数）。
        self.velocity = bool(velocity)
        self.max_speed = max(0.05, float(max_speed))
        self.predict_max_gap = max(0.1, float(predict_max_gap))
        # 至少命中 N 帧才计入结论（1 = 不确认，保留老行为；本地 3fps 建议设 2 压单帧误检）
        self.min_hits = max(1, int(min_hits))
        self.tracks = []
        self._next_id = 1
        self.frames = []
        self.frame_count = 0
        self.max_total = 0
        self.max_counts = {}
        self.max_ts = None
        self.max_cam = ""
        self.max_track_ids = []
        self.first_ts = None
        self.last_ts = None
        self.started_wall = time.time()

    # ---------- 单帧严格去重 ----------
    def _dedup(self, entries):
        """`entries = [(box, rect)]`：只去掉同实例重复框，保持原顺序。"""
        if len(entries) < 2:
            return entries
        keep = [True] * len(entries)
        order = sorted(range(len(entries)),
                       key=lambda i: float(entries[i][0].get("score") or 0.0),
                       reverse=True)
        for pos, i in enumerate(order):
            if not keep[i]:
                continue
            box_i, rect_i = entries[i]
            if rect_i is None or box_i.get("synthetic"):
                continue
            for j in order[pos + 1:]:
                if not keep[j]:
                    continue
                box_j, rect_j = entries[j]
                if rect_j is None or box_j.get("synthetic"):
                    continue
                if box_i.get("label") != box_j.get("label"):
                    continue
                ratio = _area_ratio(rect_i, rect_j)
                if ratio < self.dedup_ratio:
                    continue
                if _iou(rect_i, rect_j) >= self.dedup_iou:
                    keep[j] = False
                elif (_center_dist(rect_i, rect_j) <= 0.05
                      and _iou(rect_i, rect_j) >= 0.4):
                    keep[j] = False
        return [entry for idx, entry in enumerate(entries) if keep[idx]]

    # ---------- 跨帧匹配 ----------
    def _predicted_rect(self, track, gap):
        """按 track 的速度外推 gap 秒后的框；不确定 / 间隔太大就用上一帧的框。"""
        last = track.get("rect")
        if not self.velocity or last is None:
            return last
        if gap <= 0 or gap > self.predict_max_gap:
            return last
        vx = float(track.get("vx") or 0.0)
        vy = float(track.get("vy") or 0.0)
        if abs(vx) + abs(vy) < 1e-6:
            return last
        cx, cy = _center(last)
        pcx = max(0.0, min(1.0, cx + vx * gap))
        pcy = max(0.0, min(1.0, cy + vy * gap))
        return _rect_at_center(last, pcx, pcy)

    def _can_match(self, rect, box, track, ts, batch, cam=""):
        if rect is None or track.get("rect") is None:
            return None
        if box.get("label") != track.get("label"):
            return None
        if self.same_cam and str(cam or "") != str(track.get("cam") or ""):
            return None
        raw_ts = track.get("last_ts")
        gap = ts - (float(raw_ts) if raw_ts is not None else ts)
        if gap > self.max_gap + 1e-6:
            return None
        if gap < -self.max_gap - 1e-6:
            return None
        if _area_ratio(rect, track["rect"]) < _MIN_AREA_RATIO:
            return None
        model_track = box.get("track")
        same_model_id = (model_track is not None
                         and track.get("last_track") is not None
                         and int(track["last_track"]) == int(model_track))
        if same_model_id and batch is not None and track.get("last_batch") == batch:
            return (3, 1.0)      # 同一次多图请求里的同一 track：强制关联
        last = track["rect"]
        pred = self._predicted_rect(track, gap)
        iou = max(_iou(rect, last), _iou(rect, pred))
        dist = min(_center_dist(rect, last), _center_dist(rect, pred))
        # 跨批沿用同一个模型 track 编号：放宽门限（只作为加分项，不无条件合并——
        # 云端模型换批后编号可能被重置，远距离撞号不能算同一目标）。
        if same_model_id and batch is not None:
            if iou >= self.min_iou * 0.5 or dist <= self.max_dist * 2.0:
                return (2, max(iou, max(0.0, 1.0 - dist / max(1e-6, self.max_dist * 2.0))))
        if iou >= self.min_iou:
            return (1, iou)
        if dist <= self.max_dist:
            return (1, max(0.0, 1.0 - dist))
        return None

    def add_frame(self, ts, cam, boxes, frame=None, batch=None):
        """喂一帧（`boxes` 是 `_emit` 过后的像素框，可带 `track` / `synthetic`）。

        返回 `{"boxes": annotated_boxes, "counts": {...}, "total": n,
                "new_tracks": [...], "frame_index": i}`：
        `annotated_boxes` 是去重后的框副本，每个多一个 `track`（板端内部目标 id）。
        """
        frame = frame or {}
        fw = float(frame.get("w") or 1280)
        fh = float(frame.get("h") or 720)
        try:
            ts = float(ts)
        except (TypeError, ValueError):
            ts = time.time()
        entries = []
        for box in boxes or []:
            if not isinstance(box, dict):
                continue
            rect = _norm_rect(box, fw, fh)
            entries.append((box, rect))
        entries = self._dedup(entries)

        # 候选匹配：贪心一对一（同帧里一个 track 只能对应一个框，不能把两个真实目标合并）
        pairs = []
        for i, (box, rect) in enumerate(entries):
            for t_idx, track in enumerate(self.tracks):
                hit = self._can_match(rect, box, track, ts, batch, cam)
                if hit is None:
                    continue
                priority, score = hit
                pairs.append((priority, score, i, t_idx))
        pairs.sort(key=lambda item: (item[0], item[1]), reverse=True)
        assigned_box = {}
        used_tracks = set()
        for _priority, _score, i, t_idx in pairs:
            if i in assigned_box or t_idx in used_tracks:
                continue
            assigned_box[i] = t_idx
            used_tracks.add(t_idx)

        counts = {}
        for box, _rect in entries:
            label = box.get("label")
            counts[label] = counts.get(label, 0) + 1

        annotated = []
        new_tracks = []

        # 1) 已匹配上的框：更新老 track（编号不变；速度外推抵消机器狗自运动）
        for i, (box, rect) in enumerate(entries):
            t_idx = assigned_box.get(i)
            if t_idx is None:
                continue
            track = self.tracks[t_idx]
            prev_rect = track.get("rect")
            raw_ts = track.get("last_ts")
            prev_ts = float(raw_ts) if raw_ts is not None else ts
            new_rect = rect if rect is not None else prev_rect
            dt = ts - prev_ts
            if (new_rect is not None and prev_rect is not None
                    and dt > 1e-3 and dt <= self.max_gap):
                old_cx, old_cy = _center(prev_rect)
                new_cx, new_cy = _center(new_rect)
                ivx = (new_cx - old_cx) / dt
                ivy = (new_cy - old_cy) / dt
                speed = (ivx * ivx + ivy * ivy) ** 0.5
                if speed > self.max_speed:
                    scale = self.max_speed / speed
                    ivx *= scale
                    ivy *= scale
                if (dt > self.predict_max_gap
                        or int(track.get("hits") or 0) <= 1):
                    # 第一次出现位移 / 间隔太久：速度直接取当前位移（不要从 0 混一半）
                    track["vx"], track["vy"] = ivx, ivy
                else:
                    vx = float(track.get("vx") or 0.0)
                    vy = float(track.get("vy") or 0.0)
                    track["vx"] = vx * 0.5 + ivx * 0.5
                    track["vy"] = vy * 0.5 + ivy * 0.5
            track["rect"] = new_rect
            track["last_ts"] = ts
            track["last_batch"] = batch
            track["last_track"] = box.get("track")
            if cam:
                track["cam"] = cam
            track["score"] = max(float(track.get("score") or 0.0),
                                 float(box.get("score") or 0.0))
            track["hits"] = int(track.get("hits") or 0) + 1
            item = dict(box)
            item["track"] = track["id"]
            annotated.append(item)

        # 2) 未匹配的新目标：按画面从左到右 / 从上到下分配新编号（同帧顺序稳定，
        #    不再按模型返回顺序；编号只增不复用、老目标出画也不重排 —— 2026-12-30）。
        unmatched = [i for i in range(len(entries)) if i not in assigned_box]

        def _spatial_key(idx):
            box = entries[idx][0]
            try:
                return (float(box.get("x1")), float(box.get("y1")), idx)
            except (TypeError, ValueError):
                return (float("inf"), float("inf"), idx)

        for i in sorted(unmatched, key=_spatial_key):
            box, rect = entries[i]
            label = box.get("label")
            track = {
                "id": self._next_id,
                "label": label,
                "rect": rect,
                "first_ts": ts,
                "last_ts": ts,
                "hits": 1,
                "cam": cam,
                "score": float(box.get("score") or 0.0),
                "last_batch": batch,
                "last_track": box.get("track"),
                "vx": 0.0,
                "vy": 0.0,
            }
            self._next_id += 1
            self.tracks.append(track)
            new_tracks.append(track["id"])
            item = dict(box)
            item["track"] = track["id"]
            annotated.append(item)

        # 3) 输出统一按 track 编号升序：画面/视频/时间线里 `#1 #2 #3…` 顺序稳定，
        #    绘制 z-order 也固定（老编号不因目标移动或出画而改变/重排）。
        annotated.sort(key=lambda item: (
            int(item.get("track") or 0),
            float(item.get("x1") or 0.0),
            float(item.get("y1") or 0.0),
        ))
        frame_track_ids = [int(item.get("track") or 0) for item in annotated]

        total = len(annotated)
        self.frame_count += 1
        if self.first_ts is None:
            self.first_ts = ts
        self.last_ts = ts
        self.frames.append({
            "ts": ts, "cam": cam, "counts": dict(counts),
            "total": total, "tracks": frame_track_ids,
        })
        if total >= self.max_total:
            self.max_total = total
            self.max_counts = dict(counts)
            self.max_ts = ts
            self.max_cam = cam
            self.max_track_ids = list(frame_track_ids)
        # 到目前为止已确认的唯一目标数（`min_hits` 门槛同 `snapshot` 口径）：
        # 给标记视频的「累计 N」结论条用，逐帧实时累加（2026-12-30 现场反馈：
        # 框旁只有本帧数量 / track 编号，看不出累计，也看不到最终 6）。
        unique_so_far = sum(
            1 for track in self.tracks
            if int(track.get("hits") or 0) >= self.min_hits)
        return {
            "boxes": annotated,
            "counts": counts,
            "total": total,
            "new_tracks": new_tracks,
            "unique_total": unique_so_far,
            "frame_index": self.frame_count - 1,
        }

    # ---------- 结论 ----------
    def snapshot(self):
        min_hits = self.min_hits
        confirmed_ids = set()
        unique = {}
        per_track = []
        for track in self.tracks:
            label = track.get("label")
            hits = int(track.get("hits") or 0)
            confirmed = hits >= min_hits
            if confirmed:
                confirmed_ids.add(track.get("id"))
                unique[label] = unique.get(label, 0) + 1
            per_track.append({
                "id": track.get("id"),
                "label": label,
                "first_ts": track.get("first_ts"),
                "last_ts": track.get("last_ts"),
                "hits": hits,
                "confirmed": confirmed,
                "cam": track.get("cam"),
                "score": round(float(track.get("score") or 0.0), 3),
            })
        unique_total = sum(unique.values())
        # 逐帧曲线太大时均匀抽样（给 result.json / 排查看）
        frames = self.frames
        if len(frames) > 200:
            step = (len(frames) - 1) / 199.0
            frames = [frames[int(round(i * step))] for i in range(200)]
        max_counts = dict(self.max_counts)
        max_total = int(self.max_total)
        max_ts = self.max_ts
        max_cam = self.max_cam
        if min_hits > 1:
            # 只统计已确认的 track：按每帧的 track 集合重算 max
            labels = {t.get("id"): t.get("label") for t in self.tracks}
            best_total = 0
            best_counts = {}
            best_ts = None
            best_cam = ""
            for item in self.frames:
                ids = [tid for tid in (item.get("tracks") or [])
                       if tid in confirmed_ids]
                if len(ids) < best_total:
                    continue
                counts = {}
                for tid in ids:
                    label = labels.get(tid)
                    counts[label] = counts.get(label, 0) + 1
                best_total = len(ids)
                best_counts = counts
                best_ts = item.get("ts")
                best_cam = item.get("cam") or ""
            max_counts = best_counts
            max_total = best_total
            max_ts = best_ts
            max_cam = best_cam
        if self.mode == "max":
            counts = max_counts
            found = max_total
        else:
            counts = dict(unique)
            found = int(unique_total)
        return {
            "mode": self.mode,
            "frames_judged": self.frame_count,
            "found": found,
            "counts": counts,
            "unique": dict(unique),
            "unique_total": unique_total,
            "max": max_counts,
            "max_total": max_total,
            "max_ts": max_ts,
            "max_cam": max_cam,
            "min_hits": min_hits,
            "same_cam": self.same_cam,
            "velocity": self.velocity,
            "unconfirmed_tracks": sum(
                1 for t in per_track if not t.get("confirmed")),
            "started_ts": self.first_ts,
            "ended_ts": self.last_ts,
            "tracks": per_track[:200],
            "per_frame": frames,
        }
