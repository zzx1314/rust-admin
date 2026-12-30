"""航段数量核对的「带框标记视频」（模型判过的帧序列 → mp4）。

为什么不是实时烧框录屏：云端大模型一个请求要 1~5 s，如果拿实时 OSD 边识别边烧框，
框会晚好几秒画在已经走远的画面上（框和计数对不上，反而误导复核）。这里改用：

1. 窗口期间把**模型真正判过的帧**（命中与空帧都算）按 `DETECT_LEG_VIDEO_FPS` 抽帧
   写到临时目录（保留原始 JPEG 与这一帧自己的 boxes，含板端内部 track id）；
2. 窗口收口后由后台线程逐帧调用 `evidence.save_frame` 画框（中文标签沿用同一套
   cjk 字库，标签里带 track 编号），再用**一次** ffmpeg 拼成 mp4（`-r 5` + concat
   时长，看出行进的快慢，体积小）；
3. mp4 落到 `RECORD_DIR/<planId>/leg<n>-ai-<cam>-<时间戳>-000.mp4` + 同名 `.json`
   边车（字段与 `record.py` 的边车一致，另带 `kind: "ai_mark"` 与数量结论），沿用
   客户端「回传录像」链路自动回传平台任务录像，无需改客户端/平台。

失败安全：ffmpeg 不可用 / 画框 / 编码失败只记日志并清理临时帧，**绝不影响 AI 识别
与巡检任务**；没有可用帧时直接返回 `None`。
"""
from __future__ import annotations

import json
import os
import re
import concurrent.futures
import shutil
import subprocess
import tempfile
import threading
import time

import config
import evidence

_SAFE_NAME = re.compile(r"^[0-9A-Za-z_\-\u4e00-\u9fff]+$")
_CAM_SAFE = re.compile(r"[^0-9A-Za-z_\-]+")

# 板端 ffmpeg（Rockchip 定制版）**没有 libx264**，只有 `h264_rkmpp` /
# `h264_v4l2m2m`。写死 `-c:v libx264 -preset ...` 会直接 exit 8（
# `Unrecognized option 'preset'`），带框标记视频永远出不来（2026-12-25 现场：
# 告警里只剩证据图、没有视频）。按可用编码器依次尝试。
_ENCODERS = None
_ENC_LOCK = threading.Lock()
_ENCODER_CANDIDATES = ("libx264", "h264_rkmpp", "h264_v4l2m2m", "mpeg4")


def _available_encoders():
    global _ENCODERS
    with _ENC_LOCK:
        if _ENCODERS is not None:
            return list(_ENCODERS)
        out = ""
        try:
            proc = subprocess.run(["ffmpeg", "-hide_banner", "-encoders"],
                                  stdout=subprocess.PIPE,
                                  stderr=subprocess.DEVNULL, timeout=10)
            out = (proc.stdout or b"").decode("utf-8", "replace")
        except Exception:
            out = ""
        picked = [name for name in _ENCODER_CANDIDATES if name in out]
        if not picked:
            picked = ["libx264"]
        _ENCODERS = picked
        return list(picked)


def _encoder_args(name):
    """各编码器自己的质量 / 码率参数（`-preset` / `-crf` 只有 libx264 认）。"""
    if name == "libx264":
        return ["-c:v", "libx264", "-preset", "veryfast", "-crf", "28"]
    if name == "h264_rkmpp":
        return ["-c:v", "h264_rkmpp", "-b:v", "800k", "-g", "10", "-bf", "0"]
    if name == "h264_v4l2m2m":
        return ["-c:v", "h264_v4l2m2m", "-b:v", "800k", "-g", "10"]
    if name == "mpeg4":
        return ["-c:v", "mpeg4", "-q:v", "6"]
    return ["-c:v", name]


def _log(msg):
    print("[ai_video] %s" % msg, flush=True)


def _safe_plan(plan_id):
    return evidence._safe_job_id(plan_id)


def _count_banner(extra, cumulative=None):
    """把数量核对结论拼成视频底部条（(text, color)）。

    2026-12-30 现场：标记视频只画了逐帧框（`#track 灭火器 3处 0.20`，
    「3处」是这一帧的同类框数、`#track` 是临时跟踪 id），数字一直在变，
    最终「检出 6 / 应检 10」只在告警文案和边车里，视频里完全看不到；
    也没有「累计」概念。现在固定显示最终结论 + 当前帧的实时累计唯一目标数
    （`cumulative` 由 `LegCounter.add_frame` 的 `unique_total` 逐帧给）。
    """
    if not isinstance(extra, dict):
        return None
    found = extra.get("foundCount")
    expect = extra.get("expectCount")
    ok = extra.get("countOk")
    if found is None and expect is None:
        return None
    try:
        found = int(found if found is not None else 0)
    except (TypeError, ValueError):
        found = 0
    if expect is None or str(expect).strip() == "":
        text = "数量核对：检出 %d" % found
    else:
        verdict = "一致" if ok is True else ("不一致" if ok is False else "待确认")
        text = "数量核对：检出 %d/应检 %s · %s" % (found, expect, verdict)
    mode = str(extra.get("countMode") or "").strip().lower()
    if mode == "unique":
        text += "（唯一目标）"
    elif mode == "max":
        text += "（单帧最大）"
    if mode == "unique" and cumulative is not None:
        try:
            text += " · 累计 %d" % int(cumulative)
        except (TypeError, ValueError):
            pass
    try:
        frames = int(extra.get("framesJudged") or 0)
    except (TypeError, ValueError):
        frames = 0
    if frames > 0:
        text += " · 判 %d 帧" % frames
    color = "#1E8E3E" if ok is True else ("#C62828" if ok is False else "#455A64")
    return (text, color)


def _fmt(ts):
    try:
        return time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(float(ts)))
    except (TypeError, ValueError, OSError):
        return ""


class LegVideoJob:
    """一段航段 count 窗口的标记视频收集器（一个计划一份）。"""

    def __init__(self, plan_id, point_index, point_name="", task="",
                 root=None, fps=None, max_frames=None):
        self.plan_id = _safe_plan(plan_id)
        self.point_index = int(point_index) if point_index is not None else -1
        self.point_name = str(point_name or "")
        self.task = str(task or "")
        self.root = root or config.RECORD_DIR
        self.fps = float(fps if fps is not None else config.DETECT_LEG_VIDEO_FPS)
        self.max_frames = max(2, int(max_frames if max_frames is not None
                                     else config.DETECT_LEG_VIDEO_MAX_FRAMES))
        self.interval = (1.0 / self.fps) if self.fps > 0 else 0.0
        self.frames = []
        self.camera = ""
        self.closed = False
        self._dir = None
        self._seq = 0
        self._lock = threading.Lock()
        self.started_wall = time.time()
        self.output_path = None
        self.sidecar_path = None
        # 是否已经收到过模型判定（含空帧结论）；之前由调度线程先录原始帧（pre-roll），
        # 让视频从「开始识别」的第一帧起就有画面，而不是等第一次推理返回（2026-12-30）。
        self.judged = False

    # ---------- 收集 ----------
    def _workdir(self):
        if self._dir is None:
            base = evidence.plan_dir(self.plan_id, self.point_index)
            os.makedirs(base, exist_ok=True)
            self._dir = tempfile.mkdtemp(prefix=".ai_frames_", dir=base)
        return self._dir

    def _drop_frames(self, drop_indexes):
        drop = set(drop_indexes)
        for idx in drop:
            path = self.frames[idx].get("path")
            if path:
                try:
                    os.remove(path)
                except OSError:
                    pass
        self.frames = [f for i, f in enumerate(self.frames) if i not in drop]

    def _rebalance(self):
        """超过 max_frames：隔一帧丢一帧并把抽帧间隔翻倍（均匀降采样，保留全程覆盖）。"""
        if len(self.frames) < self.max_frames:
            return
        self._drop_frames({i for i in range(len(self.frames)) if i % 2 == 1})
        self.interval = max(self.interval * 2.0, 0.2)

    @staticmethod
    def _clean_boxes(boxes):
        clean_boxes = []
        for box in (boxes or [])[:50]:
            if not isinstance(box, dict):
                continue
            item = {
                "label": box.get("label"),
                "zh": box.get("zh"),
                "color": box.get("color"),
                "conf": box.get("conf", box.get("score")),
                "x1": box.get("x1"), "y1": box.get("y1"),
                "x2": box.get("x2"), "y2": box.get("y2"),
            }
            text = str(box.get("text") or box.get("zh") or box.get("label") or "?")
            track = box.get("track")
            if track is not None:
                text = "#%s %s" % (track, text)
            item["text"] = text[:32]
            clean_boxes.append(item)
        return clean_boxes

    def add_frame(self, ts, cam, jpg, boxes, frame=None, counts=None,
                  cumulative=None, judged=False, pre_roll=False):
        """收到一帧模型结果（或 pre-roll 原始帧）：按 fps 门限与帧数上限抽帧落盘。

        - `judged=True`：这是模型判过的结果（含空帧），之后不再 pre-roll；
        - `pre_roll=True`：识别刚开窗、第一次模型结果还没回来时先录原始帧（单独
          进程/云端首包要 1~5s，否则视频开头会缺一截）；结果回来时按同一时间戳
          原地合并框 / 计数（不重复占帧）。
        """
        if self.closed or not jpg or not isinstance(jpg, (bytes, bytearray)):
            return False
        try:
            ts = float(ts)
        except (TypeError, ValueError):
            ts = time.time()
        cam = str(cam or "")
        clean_boxes = self._clean_boxes(boxes) if boxes else []
        with self._lock:
            if self.closed:
                return False
            if pre_roll and self.judged:
                return False
            if judged:
                self.judged = True
            # 同帧合并：pre-roll 先落的帧（或云端迟到的帧）与模型结果按时间戳对齐，
            # 原地补上框 / counts / cumulative / 尺寸。
            for item in reversed(self.frames):
                if item["ts"] < ts - 0.05:
                    break
                if abs(item["ts"] - ts) <= 0.05 and item.get("cam", "") == cam:
                    if boxes:
                        item["boxes"] = clean_boxes
                    if counts is not None:
                        item["counts"] = dict(counts or {})
                    if cumulative is not None:
                        item["cumulative"] = cumulative
                    if frame:
                        try:
                            item["w"] = int(frame.get("w") or item["w"])
                            item["h"] = int(frame.get("h") or item["h"])
                        except (TypeError, ValueError):
                            pass
                    return True
            if self.frames and ts <= self.frames[-1]["ts"] + 0.001:
                # 时间倒退 / 重复帧：不重复收
                return False
            if (not pre_roll) and self.frames and self.interval > 0 and not boxes:
                # 空帧按抽帧间隔降密；**有检出的帧都保留**（数量结论的证据不能丢）
                if ts - self.frames[-1]["ts"] < self.interval * 0.9:
                    return False
            self._rebalance()
            frame = frame or {}
            try:
                w = int(frame.get("w") or config.CAPTURE_WIDTH)
                h = int(frame.get("h") or config.CAPTURE_HEIGHT)
            except (TypeError, ValueError):
                w, h = config.CAPTURE_WIDTH, config.CAPTURE_HEIGHT
            self._seq += 1
            path = os.path.join(self._workdir(), "f%06d.jpg" % self._seq)
            with open(path, "wb") as handle:
                handle.write(bytes(jpg))
            self.frames.append({
                "ts": ts, "cam": cam, "path": path, "boxes": clean_boxes,
                "w": w, "h": h, "counts": dict(counts or {}),
                "cumulative": cumulative,
                "pre_roll": bool(pre_roll),
            })
            if not self.camera and cam:
                self.camera = str(cam)
            return True

    def frame_count(self):
        with self._lock:
            return len(self.frames)

    def prepare(self):
        """先分配（占好）输出路径，让 plan_hit / result.json 能提前引用；线程里再出片。"""
        with self._lock:
            if self.closed:
                return self.output_path
            if self.output_path:
                return self.output_path
            out_mp4, _cam = self._output_names()
            self.output_path = out_mp4
            self.sidecar_path = out_mp4 + ".json"
            return out_mp4

    # ---------- 收尾出片 ----------
    def _output_names(self):
        plan_dir = os.path.join(self.root, self.plan_id)
        os.makedirs(plan_dir, exist_ok=True)
        cam = _CAM_SAFE.sub("_", self.camera or "ai")[:24] or "ai"
        stamp = time.strftime("%Y%m%d-%H%M%S", time.localtime(self.started_wall))
        kind = "leg%d" % max(0, self.point_index) if self.point_index is not None else "leg"
        base = "%s-ai-%s-%s-000" % (kind, cam, stamp)
        suffix = 0
        while os.path.exists(os.path.join(plan_dir, base + ".mp4")) or \
                os.path.exists(os.path.join(plan_dir, base + ".mp4.json")):
            suffix += 1
            base = "%s-ai-%s-%s-%d-000" % (kind, cam, stamp, suffix)
            if suffix > 50:
                break
        return os.path.join(plan_dir, base + ".mp4"), cam

    def _point_label(self):
        if self.point_name:
            return self.point_name
        idx = max(0, self.point_index)
        return "航段 %d→%d" % (idx + 1, idx + 2)

    def finish(self, extra=None):
        """画框 + 拼 mp4 + 写边车。可放后台线程调用；任何失败只记日志返回 None。"""
        with self._lock:
            if self.closed:
                return None
            self.closed = True
            frames = list(self.frames)
            workdir = self._dir
            out_mp4 = self.output_path
            if not out_mp4:
                out_mp4, _cam = self._output_names()
                self.output_path = out_mp4
                self.sidecar_path = out_mp4 + ".json"
        if not frames:
            self._cleanup_dir(workdir)
            return None
        if not shutil.which("ffmpeg"):
            _log("ffmpeg 不可用，跳过标记视频（plan=%s）" % self.plan_id)
            self._cleanup_dir(workdir)
            return None
        cam = _CAM_SAFE.sub("_", self.camera or "ai")[:24] or "ai"
        try:
            # 1) 逐帧画框（已在本线程，后台线程调用时不影响识别调度）。
            # 板端一帧一次 ffmpeg（解码 + RGBA overlay + 编码）：本地模型 3fps 判过的
            # 帧能到 120 张，串行要几十秒（客户端等 30~45s，视频常常还没写完就超时）。
            # 帧之间互不依赖，按小线程池并行画（RK3576 多核），保持原顺序交给 concat。
            # 每帧的数量结论条：pre-roll 帧还没有计数（云端/首包未回）→ 累计按 0 起算，
            # 之后有判定的帧用各自的实时累计值。
            mode = ""
            if isinstance(extra, dict):
                mode = str(extra.get("countMode") or "").strip().lower()
            frame_banners = []
            running_cum = 0 if mode == "unique" else None
            for meta in frames:
                if meta.get("cumulative") is not None:
                    running_cum = meta.get("cumulative")
                frame_banners.append(
                    _count_banner(extra, running_cum if mode == "unique" else None))

            def _draw(item):
                idx, meta = item
                out_path = os.path.join(workdir, "a%06d.jpg" % idx)
                banner = frame_banners[idx] if idx < len(frame_banners) else None
                try:
                    evidence.save_frame(meta["path"], meta["boxes"],
                                        meta["w"], meta["h"], out_path,
                                        banner=banner)
                except Exception as e:
                    _log("画框失败（第 %d 帧）: %s" % (idx + 1, e))
                if not os.path.exists(out_path):
                    try:
                        shutil.copyfile(meta["path"], out_path)
                    except OSError:
                        return None
                return (out_path, meta)

            workers = max(1, min(4, len(frames)))
            if workers == 1:
                drawn = [_draw((0, frames[0]))]
            else:
                with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
                    drawn = list(pool.map(_draw, enumerate(frames)))
            annotated = [item for item in drawn if item is not None]
            if not annotated:
                _log("没有可用帧，跳过标记视频（plan=%s）" % self.plan_id)
                return None
            # 2) concat 清单（每帧按真实抓帧间隔给时长，封顶 10s）
            list_path = os.path.join(workdir, "list.txt")
            total_dur = 0.0
            with open(list_path, "w", encoding="utf-8") as handle:
                for idx, (path, meta) in enumerate(annotated):
                    if idx + 1 < len(annotated):
                        gap = annotated[idx + 1][1]["ts"] - meta["ts"]
                        dur = min(10.0, max(0.1, float(gap)))
                    else:
                        dur = 1.0
                    total_dur += dur
                    safe = path.replace("'", "'\\''")
                    handle.write("file '%s'\n" % safe)
                    handle.write("duration %.3f\n" % dur)
                safe = annotated[-1][0].replace("'", "'\\''")
                handle.write("file '%s'\n" % safe)
            tmp_mp4 = out_mp4 + ".part.mp4"
            base_cmd = [
                "ffmpeg", "-hide_banner", "-loglevel", "error", "-nostdin", "-y",
                "-f", "concat", "-safe", "0", "-i", list_path,
                "-vf", ("scale=640:360:force_original_aspect_ratio=decrease,"
                        "pad=640:360:(ow-iw)/2:(oh-ih)/2,format=yuv420p"),
                "-r", "5",
            ]
            tail_cmd = ["-movflags", "+faststart", "-use_editlist", "0", tmp_mp4]
            encoders = _available_encoders()
            proc = None
            for enc in encoders:
                cmd = base_cmd + _encoder_args(enc) + tail_cmd
                proc = subprocess.run(cmd, stdout=subprocess.DEVNULL,
                                      stderr=subprocess.PIPE, timeout=180)
                if proc.returncode == 0 and os.path.isfile(tmp_mp4) and \
                        os.path.getsize(tmp_mp4) > 1024:
                    break
                tail = (proc.stderr or b"").decode("utf-8", "replace")[-200:]
                _log("拼 mp4 失败（plan=%s 编码器=%s rc=%s）: %s"
                     % (self.plan_id, enc, proc.returncode, tail))
                try:
                    os.remove(tmp_mp4)
                except OSError:
                    pass
            if proc is None or proc.returncode != 0 or not os.path.isfile(tmp_mp4) or \
                    os.path.getsize(tmp_mp4) <= 1024:
                return None
            os.replace(tmp_mp4, out_mp4)
            # 3) 边车（字段与 record.py 一致 + AI 数量结论摘要）
            first_ts = frames[0]["ts"]
            last_ts = frames[-1]["ts"]
            meta = {
                "planId": self.plan_id,
                "scope": "leg",
                "pointIndex": self.point_index,
                "pointName": (self._point_label() + " · AI标记")[:60],
                "camera": cam,
                "startedAt": _fmt(first_ts),
                "endedAt": _fmt(last_ts),
                "durationSec": round(max(total_dur, last_ts - first_ts), 1),
                "size": os.path.getsize(out_mp4),
                "recordedOn": "backpack",
                "reason": "AI 识别数量核对标记视频（模型判过的帧 + 每帧自己的框）",
                "kind": "ai_mark",
                "task": self.task,
                "framesKept": len(annotated),
                "framesJudged": int((extra or {}).get("framesJudged") or len(annotated)),
            }
            for key, value in (extra or {}).items():
                if key not in meta:
                    meta[key] = value
            tmp_json = self.sidecar_path + ".tmp"
            with open(tmp_json, "w", encoding="utf-8") as handle:
                json.dump(meta, handle, ensure_ascii=False)
            os.replace(tmp_json, self.sidecar_path)
            _log("标记视频已生成 plan=%s 文件=%s 帧=%d 时长=%.1fs"
                 % (self.plan_id, os.path.basename(out_mp4), len(annotated), total_dur))
            return {
                "path": out_mp4,
                "sidecar": self.sidecar_path,
                "frames": len(annotated),
                "durationSec": round(total_dur, 1),
            }
        except Exception as e:
            _log("生成标记视频失败（plan=%s）: %s" % (self.plan_id, e))
            try:
                if os.path.exists(out_mp4 + ".part.mp4"):
                    os.remove(out_mp4 + ".part.mp4")
            except OSError:
                pass
            return None
        finally:
            self._cleanup_dir(workdir)

    @staticmethod
    def _cleanup_dir(path):
        if path:
            shutil.rmtree(path, ignore_errors=True)
