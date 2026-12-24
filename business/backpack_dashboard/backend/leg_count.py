"""航段数量核对（`scope=leg` + `check_type=count`）的跨帧计数逻辑。

为什么单独一份：航点数量核对只采 `DETECT_PLAN_COUNT_SAMPLE`（默认 3）帧取最大，
航段上那等于「前 1 秒说了算」。航段要走完整段，需要：

- **单帧严格去重**：只抑制同 label 的重复框（高 IoU + 面积比接近，或中心几乎重合），
  不把并排/堆叠的真实目标合并（宁可不合并也不漏算）；
- **`unique` 模式（默认）**：跨帧把同一目标关联成 track —— 同一 label、时间间隔
  ≤ `max_gap`、面积比接近，且 IoU ≥ `min_iou` 或中心距 ≤ `max_dist`；云端模型在同一次
  多图请求里给的同一个 `(batch, track)` 编号会强制关联。`found_count` = 整段**不同
  目标数**（同一目标多帧只算 1 次）；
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


def _center_dist(a, b):
    ax, ay = (a[0] + a[2]) / 2.0, (a[1] + a[3]) / 2.0
    bx, by = (b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0
    return ((ax - bx) ** 2 + (ay - by) ** 2) ** 0.5


def _area_ratio(a, b):
    aa, ab = _area(a), _area(b)
    if aa <= 0 or ab <= 0:
        return 0.0
    return min(aa, ab) / max(aa, ab)


class LegCounter:
    """整段航段的逐帧计数 + 跨帧唯一目标跟踪。"""

    def __init__(self, mode="unique", min_iou=0.25, max_dist=0.18,
                 max_gap=8.0, dedup_iou=0.7, dedup_ratio=0.6):
        self.mode = "max" if str(mode or "").strip().lower() == "max" else "unique"
        self.min_iou = float(min_iou)
        self.max_dist = float(max_dist)
        self.max_gap = max(0.1, float(max_gap))
        self.dedup_iou = float(dedup_iou)
        self.dedup_ratio = float(dedup_ratio)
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
    def _can_match(self, rect, box, track, ts, batch):
        if rect is None or track.get("rect") is None:
            return None
        if box.get("label") != track.get("label"):
            return None
        gap = ts - float(track.get("last_ts") or ts)
        if gap > self.max_gap + 1e-6:
            return None
        if gap < -self.max_gap - 1e-6:
            return None
        if _area_ratio(rect, track["rect"]) < _MIN_AREA_RATIO:
            return None
        model_track = box.get("track")
        if (batch is not None and model_track is not None
                and track.get("last_batch") == batch
                and track.get("last_track") is not None
                and int(track["last_track"]) == int(model_track)):
            return (2, 1.0)      # 同一次多图请求里的同一 track：强制关联
        iou = _iou(rect, track["rect"])
        dist = _center_dist(rect, track["rect"])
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
                hit = self._can_match(rect, box, track, ts, batch)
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
        annotated = []
        new_tracks = []
        frame_track_ids = []
        for i, (box, rect) in enumerate(entries):
            label = box.get("label")
            counts[label] = counts.get(label, 0) + 1
            t_idx = assigned_box.get(i)
            if t_idx is None:
                track = {
                    "id": self._next_id,
                    "label": label,
                    "rect": rect,
                    "first_ts": ts,
                    "last_ts": ts,
                    "hits": 0,
                    "cam": cam,
                    "score": float(box.get("score") or 0.0),
                    "last_batch": batch,
                    "last_track": box.get("track"),
                }
                self._next_id += 1
                self.tracks.append(track)
                t_idx = len(self.tracks) - 1
                new_tracks.append(track["id"])
            else:
                track = self.tracks[t_idx]
                track["rect"] = rect if rect is not None else track.get("rect")
                track["last_ts"] = ts
                track["last_batch"] = batch
                track["last_track"] = box.get("track")
                track["cam"] = cam
                track["score"] = max(float(track.get("score") or 0.0),
                                     float(box.get("score") or 0.0))
            track["hits"] = int(track.get("hits") or 0) + 1
            frame_track_ids.append(track["id"])
            item = dict(box)
            item["track"] = track["id"]
            annotated.append(item)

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
        return {
            "boxes": annotated,
            "counts": counts,
            "total": total,
            "new_tracks": new_tracks,
            "frame_index": self.frame_count - 1,
        }

    # ---------- 结论 ----------
    def snapshot(self):
        unique = {}
        per_track = []
        for track in self.tracks:
            label = track.get("label")
            unique[label] = unique.get(label, 0) + 1
            per_track.append({
                "id": track.get("id"),
                "label": label,
                "first_ts": track.get("first_ts"),
                "last_ts": track.get("last_ts"),
                "hits": track.get("hits"),
                "cam": track.get("cam"),
                "score": round(float(track.get("score") or 0.0), 3),
            })
        unique_total = sum(unique.values())
        # 逐帧曲线太大时均匀抽样（给 result.json / 排查看）
        frames = self.frames
        if len(frames) > 200:
            step = (len(frames) - 1) / 199.0
            frames = [frames[int(round(i * step))] for i in range(200)]
        if self.mode == "max":
            counts = dict(self.max_counts)
            found = int(self.max_total)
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
            "max": dict(self.max_counts),
            "max_total": int(self.max_total),
            "max_ts": self.max_ts,
            "max_cam": self.max_cam,
            "started_ts": self.first_ts,
            "ended_ts": self.last_ts,
            "tracks": per_track[:200],
            "per_frame": frames,
        }
