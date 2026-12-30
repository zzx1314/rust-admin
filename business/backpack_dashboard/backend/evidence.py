"""任务存证：把命中那一帧的检出框画到图片上，连同 JSON 描述落盘。

设计目标（板端零新依赖）：
  - 不装 Pillow / OpenCV；中文字用 cjk_font.py 里预烘焙的 16x16 点阵，
    与板端 OSD / 浏览器回退共用同一份 box["text"]（例「火焰 3处 0.90」）。
  - 画框流程：原始 JPEG 由 detect 抓帧线程提供；这里在**原始分辨率**上
    画一个 RGBA 覆盖层，再用 ffmpeg overlay 合成回图片，输出 JPG。
    overlay 层是纯内存里的 RGBA 字节，经管道喂给 ffmpeg，不落临时透明图。
  - 失败安全：ffmpeg 不可用 / 画框异常时，退回「原图直接复制」，保证
    任务仍能留下证据图，只是没有框；绝不因为画框失败让任务丢失。

落盘结构：
  <DETECT_JOBS_DIR>/<job_id>/
      <cam>_<job_id>.jpg    命中帧（画框）
      result.json           任务描述（发现路 / 目标 / 结论 / 时间等）

航点任务（带了计划 id）落在计划目录下，同一计划的每个航点一个子目录：
  <DETECT_JOBS_DIR>/<plan_id>/pt<航点下标>/
      <cam>_<时间戳>.jpg    命中帧（画框）
      result.json           计划 id / 航点 / 数量核对结论 / 证据图路径

媒体归档目录（中台「同步媒体」取图，与 jobs 分开）：
  <MEDIA_DATA_DIR>/<plan_id>/pt<航点下标>/
      <cam>_<序号>_<时间戳>.jpg   本次固定保存的 N 帧**原始帧**（不画框，见 save_raw）
      result.json                 同一份结论描述

两份目录的图**用途不同**：`detect_jobs` 的画框图是给人看的告警证据；媒体归档的
原始帧是**训练数据**（中台「媒体资源」以下载为主），图上带叠加层会污染标注。

为什么要两个目录：`detect_jobs` 是「临时存证」，企业微信推完图就会被客户端删掉
（`ai_cleanup`）；媒体归档是「要长期留给中台媒体资源」的那一份，删不删由
「同步媒体」上传成功后的客户端决定。
"""
import json
import os
import re
import shutil
import subprocess
import tempfile
import threading
import time

import config

try:
    import cjk_font
except ImportError:
    cjk_font = None

# 与 osd.py 一致的画框常量（这里按原图全尺寸画，不缩放）
_LABEL_H = 22        # 标签条高度（原图像素）；16px 字模 + 上下留白
_LINE_PX = 2         # 框线宽（原图像素）
_MAX_TEXT = 32
_FILE_LOCK = threading.Lock()

# 缺字占位：16x16 空心方框
_BOX_ROWS = tuple(0xFFFF if r in (0, 15) else 0x8001 for r in range(16))


def _text_pixels(text):
    """把标签文字渲染成 (总宽, ((x,y),...))；缺字画空心方框。"""
    pts = []
    x = 0
    for ch in text:
        g = cjk_font.glyph(ch) if cjk_font is not None else None
        adv, rows = (16, _BOX_ROWS) if g is None else g
        for row, bits in enumerate(rows):
            if not bits:
                continue
            for col in range(16):
                if bits & (1 << (15 - col)):
                    pts.append((x + col, row))
        x += adv + 1
    return x, tuple(pts)


def _text_pixels_scaled(text, scale=1):
    """按整数倍放大渲染（给底部数量结论条用：720p 原图缩到 640 仍能看清）。"""
    width, base = _text_pixels(text)
    scale = max(1, int(scale))
    if scale <= 1:
        return width, base
    pts = []
    for x, y in base:
        x0, y0 = x * scale, y * scale
        for dy in range(scale):
            for dx in range(scale):
                pts.append((x0 + dx, y0 + dy))
    return width * scale, tuple(pts)


def _fit_text(text, max_w, scale=1):
    """按像素宽度截断文字（末尾补 ...），避免结论条超出画面。"""
    if max_w <= 0 or not text:
        return ""
    unit = max(1, int(scale))
    kept = []
    width = 0
    for ch in text:
        g = cjk_font.glyph(ch) if cjk_font is not None else None
        adv, _rows = (16, _BOX_ROWS) if g is None else g
        next_width = width + (adv + 1) * unit
        if next_width > max_w:
            break
        kept.append(ch)
        width = next_width
    if len(kept) < len(text):
        suffix = "..."
        suffix_w = len(suffix) * 17 * unit
        while kept and width + suffix_w > max_w:
            ch = kept.pop()
            g = cjk_font.glyph(ch) if cjk_font is not None else None
            adv, _rows = (16, _BOX_ROWS) if g is None else g
            width -= (adv + 1) * unit
        kept.append(suffix)
    return "".join(kept)


def _rgba(color):
    if not (isinstance(color, str) and len(color) == 7 and color[0] == "#"):
        color = "#E24B4A"
    try:
        return (int(color[1:3], 16), int(color[3:5], 16), int(color[5:7], 16))
    except ValueError:
        return (0xE2, 0x4B, 0x4A)


def _banner_spec(banner):
    """把 banner（(text, color) / {text,color} / str）归一成 (text, color)。"""
    if not banner:
        return "", "#455A64"
    if isinstance(banner, dict):
        return str(banner.get("text") or "").strip(), banner.get("color") or "#455A64"
    if isinstance(banner, (tuple, list)):
        text = str(banner[0] or "").strip() if banner else ""
        color = banner[1] if len(banner) > 1 and banner[1] else "#455A64"
        return text, color
    return str(banner).strip(), "#455A64"


def _make_overlay(w, h, boxes, banner=None):
    """在 w*h 的 RGBA 画布上画框 + 中文标签 + 底部结论条，返回 bytes(RGBA)。"""
    buf = bytearray(w * h * 4)   # 全透明

    def hline(x1, x2, y, color):
        a, b = max(0, int(min(x1, x2))), min(w, int(max(x1, x2)) + 1)
        yy = int(y)
        if yy < 0 or yy >= h:
            return
        rgb = bytes(color) + b"\xff"
        for xx in range(a, b):
            off = (yy * w + xx) * 4
            buf[off:off + 4] = rgb

    def vline(x, y1, y2, color):
        xx = int(x)
        if xx < 0 or xx >= w:
            return
        a, b = max(0, int(min(y1, y2))), min(h, int(max(y1, y2)) + 1)
        rgb = bytes(color) + b"\xff"
        for yy in range(a, b):
            off = (yy * w + xx) * 4
            buf[off:off + 4] = rgb

    def rect(x1, y1, x2, y2, color):
        for i in range(_LINE_PX):
            hline(x1, x2, y1 + i, color)
            hline(x1, x2, y2 - i, color)
            vline(x1 + i, y1, y2, color)
            vline(x2 - i, y1, y2, color)

    white = b"\xff\xff\xff\xff"
    for b in boxes or []:
        try:
            x1, y1, x2, y2 = (float(b["x1"]), float(b["y1"]),
                              float(b["x2"]), float(b["y2"]))
        except (KeyError, TypeError, ValueError):
            continue
        color = _rgba(b.get("color"))
        rect(x1, y1, x2, y2, color)
        text = str(b.get("text") or b.get("zh") or b.get("label") or "?")[:_MAX_TEXT]
        tw, pts = _text_pixels(text)
        # 标签底色条（在框上方；越界则压到框内）
        x0 = max(0, int(x1))
        y0 = int(y1) - _LABEL_H
        if y0 < 0:
            y0 = int(y1)
        bar_w = min(w - x0, tw + 6)
        rgb = bytes(color) + b"\xff"
        for yy in range(y0, min(h, y0 + _LABEL_H)):
            for xx in range(x0, x0 + bar_w):
                off = (yy * w + xx) * 4
                buf[off:off + 4] = rgb
        px, py = x0 + 3, y0 + 3
        for dx, dy in pts:
            xx, yy = px + dx, py + dy
            if 0 <= xx < w and 0 <= yy < h:
                off = (yy * w + xx) * 4
                buf[off:off + 4] = white
    # 底部固定结论条（数量核对结果）：每一帧都画同一句，避免观众把逐帧
    # 「3处 / #track」当成最终计数（2026-12-30 现场：视频里看不到「检出 6」）。
    btext, bcolor = _banner_spec(banner)
    if btext:
        scale = max(1, min(4, int(w) // 640 or 1))
        pad_y = 3 * scale
        bar_h = min(h, 16 * scale + 2 * pad_y)
        y0 = max(0, h - bar_h)
        rgb = bytes(_rgba(bcolor)) + b"\xff"
        for yy in range(y0, h):
            for xx in range(w):
                off = (yy * w + xx) * 4
                buf[off:off + 4] = rgb
        text = _fit_text(btext, w - 8 * scale, scale)
        tw, pts = _text_pixels_scaled(text, scale)
        px = max(4 * scale, (w - tw) // 2)
        py = y0 + pad_y
        for dx, dy in pts:
            xx, yy = px + dx, py + dy
            if 0 <= xx < w and 0 <= yy < h:
                off = (yy * w + xx) * 4
                buf[off:off + 4] = white
    return bytes(buf)


def _safe_job_id(job_id):
    """job_id 只允许安全字符，避免路径穿越 / 文件名注入。"""
    s = re.sub(r"[^A-Za-z0-9_\-\u4e00-\u9fff]", "_", str(job_id or "")).strip("_")
    return (s or "job")[:80]


def job_dir(job_id):
    return os.path.join(config.DETECT_JOBS_DIR, _safe_job_id(job_id))


def _point_dir(base, point_index=None):
    """`<base>/pt<航点下标>`：下标是 0-based（与业务平台 `pointIndex` 一致，不 +1）。"""
    idx = point_index
    try:
        idx = None if idx in (None, "") else int(idx)
    except (TypeError, ValueError):
        idx = None
    return os.path.join(base, "pt%d" % idx) if idx is not None else base


def plan_dir(plan_id, point_index=None):
    """航点任务的**临时**存证目录：<jobs>/<plan_id>/pt<航点下标>/。

    同一个计划的多个航点各占一个子目录，否则同一计划的 `result.json`
    会互相覆盖。这一份会在企业微信推完图后被 `ai_cleanup` 删掉。
    """
    return _point_dir(os.path.join(config.DETECT_JOBS_DIR, _safe_job_id(plan_id)),
                      point_index)


def media_root(root=None):
    """媒体归档根目录：中台下发的值优先（已校验），否则 config 兜底。"""
    return os.path.abspath(root or config.MEDIA_DATA_DIR)


def media_plan_dir(plan_id, point_index=None, root=None):
    """媒体归档目录：<MEDIA_DATA_DIR>/<plan_id>/pt<航点下标>/。

    客户端「同步媒体」按同一布局扫描（见 `business/client/src/media/media_sync.rs`），
    改这里要同步改它和 `deploy/backpack-sim/mock_agent.py`。
    """
    return _point_dir(os.path.join(media_root(root), _safe_job_id(plan_id)),
                      point_index)


def target_dir(plan_id=None, point_index=None, job_id=None):
    """按有无计划 id 选存证目录：有计划走计划目录，否则退回任务目录。"""
    if plan_id not in (None, "") and str(plan_id).strip():
        return plan_dir(plan_id, point_index)
    return job_dir(job_id)


def save_raw(frame, out_path):
    """把**原始帧原样**落盘（不画框）：媒体归档/训练数据专用。

    `frame` 可以是帧字节（detect 抓帧线程给的原始 JPEG）或已落盘的帧路径。
    这里故意不碰 ffmpeg、也不做任何转码：媒体资源要的是相机出来的那一帧，
    带框的图只能当告警证据（走 `save_frame`），不能当训练数据。
    """
    os.makedirs(os.path.dirname(out_path) or ".", exist_ok=True)
    if isinstance(frame, (bytes, bytearray, memoryview)):
        data = bytes(frame)
        if not data:
            raise ValueError("原始帧为空")
        with open(out_path, "wb") as f:
            f.write(data)
        return True
    shutil.copyfile(frame, out_path)
    return True


def _unlink_quiet(path):
    if not path:
        return
    try:
        os.remove(path)
    except OSError:
        pass


def save_frame(jpg_path, boxes, frame_w, frame_h, out_path, banner=None):
    """把画框后的帧写到 out_path。返回是否**真的画上了框**。

    `jpg_path` 可以是路径，也可以是原始 JPEG 字节（抓帧线程给的 `jpg`）。
    传字节时这里落一个唯一临时文件再交给 ffmpeg —— 以前调用方共用
    `FRAME_DIR/_plan_label.jpg` 这类固定名，`_plan_flush`（HTTP 线程）与
    `_sched_loop` 并发时会把 A 帧的画面和 B 帧的框凑到一张图上。

    失败（ffmpeg 缺失 / overlay 失败 / 超时 / 没框 / 空字节）退回「原图直接
    复制」并返回 False —— 调用方必须把 `evidence_drawn=false` 记进 result.json，
    否则 JSON 说有框、图上没框，现场对不上。输出一律原子写（唯一临时文件 +
    os.replace），不会留下半截 jpg。
    """
    out_dir = os.path.dirname(out_path) or "."
    os.makedirs(out_dir, exist_ok=True)
    try:
        w = max(1, int(frame_w))
        h = max(1, int(frame_h))
    except (TypeError, ValueError):
        w, h = config.CAPTURE_WIDTH, config.CAPTURE_HEIGHT

    src_path = jpg_path
    tmp_src = None
    if isinstance(jpg_path, (bytes, bytearray, memoryview)):
        raw = bytes(jpg_path)
        if not raw:
            return False
        try:
            os.makedirs(config.DETECT_FRAME_DIR, exist_ok=True)
            fd, tmp_src = tempfile.mkstemp(prefix=".frame_", suffix=".jpg",
                                           dir=config.DETECT_FRAME_DIR)
            with os.fdopen(fd, "wb") as f:
                f.write(raw)
        except Exception:
            _unlink_quiet(tmp_src)
            return False
        src_path = tmp_src

    tmp_out = None
    try:
        fd, tmp_out = tempfile.mkstemp(prefix=".draw_", suffix=".jpg", dir=out_dir)
        os.close(fd)
    except Exception:
        tmp_out = None

    drawn = False
    try:
        overlay = _make_overlay(w, h, boxes, banner=banner)
        if tmp_out and shutil.which("ffmpeg") and (boxes or _banner_spec(banner)[0]):
            cmd = [
                "ffmpeg", "-hide_banner", "-loglevel", "error", "-nostdin", "-y",
                "-i", src_path,
                "-f", "rawvideo", "-pix_fmt", "rgba",
                "-video_size", "%dx%d" % (w, h), "-framerate", "1",
                "-i", "pipe:0",
                "-filter_complex", "[0:v][1:v]overlay=0:0:shortest=1[out]",
                "-map", "[out]", "-frames:v", "1", "-q:v", "3", tmp_out,
            ]
            try:
                p = subprocess.run(cmd, input=overlay, stdout=subprocess.DEVNULL,
                                   stderr=subprocess.DEVNULL, timeout=30)
                if p.returncode == 0 and os.path.isfile(tmp_out):
                    os.replace(tmp_out, out_path)
                    tmp_out = None
                    drawn = True
            except Exception:
                pass
        if not drawn:
            # 回退：原图直接复制（没有框，但证据不丢）；返回值告诉调用方没画上框
            if tmp_out:
                try:
                    shutil.copyfile(src_path, tmp_out)
                    os.replace(tmp_out, out_path)
                    tmp_out = None
                except Exception:
                    pass
    finally:
        _unlink_quiet(tmp_out)
        _unlink_quiet(tmp_src)
    return drawn


def write_json(dir_path, payload, name="result.json"):
    """把 JSON 描述写到 dir_path/name（原子写：先写 .tmp 再 rename）。"""
    os.makedirs(dir_path, exist_ok=True)
    path = os.path.join(dir_path, name)
    tmp = path + ".tmp"
    with _FILE_LOCK:
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump(payload, f, ensure_ascii=False, indent=2)
            f.write("\n")
        os.replace(tmp, path)
    return path


def write_result(job_id, payload):
    """把任务结果描述写到 <job>/result.json（原子写）。"""
    return write_json(job_dir(job_id), payload)


def save_not_found(job_id, payload):
    """未命中任务也留一份 result.json（无证据图）。"""
    return write_result(job_id, payload)


def cleanup_old(days=7):
    """可选：清理超过 N 天的任务目录（默认不自动调用）。"""
    root = config.DETECT_JOBS_DIR
    if not os.path.isdir(root):
        return 0
    now = time.time()
    removed = 0
    for name in os.listdir(root):
        p = os.path.join(root, name)
        if not os.path.isdir(p):
            continue
        try:
            if now - os.path.getmtime(p) > days * 86400:
                shutil.rmtree(p, ignore_errors=True)
                removed += 1
        except OSError:
            pass
    return removed
