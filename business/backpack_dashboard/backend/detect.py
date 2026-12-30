"""AI 识别：模型包扫描 / 契约校验 / 常驻推理调度（阶段 0 ~ 2）

分层：
  1) scan_tasks()         —— 阶段 0：只读 rknn/models/<task>/，静态契约校验，
                              不加载模型、不占 NPU、不进 telemetry.snapshot()。
  2) DetectManager        —— 阶段 1/2：按需启动 C++ --serve 常驻进程 + ffmpeg
                              RTSP 旁路抽帧。版本 2 起识别结果交给 osd.py 在
                              背包本地烧进视频；SSE 坐标仍保留（事件落盘/排错/回退）。
                              默认关闭，不启动任何线程，不影响首屏与 5s 自动刷新。

模型交付契约（由他人提供模型时遵守）：
    rknn/models/<task>/
        model.rknn    必须，target=rk3576、FP16、输入 [1,640,640,3] NHWC
        labels.txt    必须，每行一个类别名，顺序 = 模型输出通道顺序
        meta.json     可选，板端纯展示配置（中文名/颜色/忽略类/告警）；`conf` 也可兜底
        model.json    可选，模型包自带配置：`conf` = 默认置信度（优先于 meta.json）

关键设计：
- 检测走「旁路」：不改 stream.py / ffmpeg 主链路 / RTSP / WebRTC，不重新编码视频。
  ffmpeg 从 rtsp://127.0.0.1:<RTSP_PORT>/<cam> 抽帧，避开 v4l2 设备被独占(EBUSY)。
- C++ 侧模型只 rknn_init 一次；网页上勾选类别/调阈值纯后端过滤，零模型重载。
- 一个推理队列串行访问 --serve，天然避免多进程抢 NPU 双核。
- 版本 2：AI 固定「五路单选」（默认 dogcam），NPU 独占一路；推理结果由
  osd.py 在板端画框后推 preview 流。osd 不可用时前端自动回退浏览器叠加。
- 版本 2.2：每个框的展示文字在 _emit() 里统一生成（中文名 + 同类数量，
  例「火焰 3处」），同一份 box["text"] 供板端 OSD、SSE、JSONL 和浏览器
  SVG 回退使用；事件另带 counts = {类别名: 本帧数量}。
- 版本 4：航点任务模式（plan mode）。除目标类别外再传一个**计划 id**
  （`plan_id` + `point_index` + `expect_count`）：命中就把证据图 + result.json
  落到 `detect_jobs/<plan_id>/pt<航点下标>/`，并按「检查目标数量」核对本帧
  检出的同类数量，不一致时 `plan_hit` 事件带 `count_alert=true`（调用方据此
  上报数量告警）。`expect_count` 为空 = 不核对数量。
"""
import os
import re
import json
import time
import queue
import shutil
import threading
import subprocess
from collections import deque
from concurrent.futures import ThreadPoolExecutor

import config
import cloud_ai   # 云端视觉大模型引擎（AI 识别 engine=cloud）
import leg_count   # 航段数量核对：整段跨帧去重 / track 计数
import ai_video    # 航段数量的带框标记视频
import osd
import evidence   # 任务存证：命中帧画框 JPG + result.json
import parking_gate   # 停车规范类标签的结构化证据门禁
import relay   # 只读 dogcam relay 状态，供前端一次轮询判断「狗前置是否有源」

MODELS_DIR = config.DETECT_MODELS_DIR
BACKEND_DIR = os.path.dirname(os.path.abspath(__file__))
BIN = config.DETECT_BIN
FRAME_DIR = config.DETECT_FRAME_DIR
EVENTS_FILE = config.DETECT_EVENTS_FILE
SERVE_LOG = os.path.join(FRAME_DIR, "serve.log")
# 抓帧线程正常 8~12fps；超过这个时长没有新帧 = 那一路卡死 / 断流，
# 不要再拿它最后一帧反复推理（每 tick 都过全部相机后，旧帧会被反复命中，
# 数量采样 / 存证都会停在那一帧上）。
FRAME_STALE_SECS = 2.0

_CACHE = {"sig": None, "data": None}
_LOCK = threading.Lock()
_FILE_LOCK = threading.Lock()

_WATCHED_FILES = ("model.rknn", "labels.txt", "meta.json", "model.json")


# ======================================================================
# 阶段 0：模型包扫描与静态契约校验（原样保留）
# ======================================================================
def _signature():
    """目录签名：新增/删除/改动任一文件即变化，无需重启即可自动发现新场景。"""
    try:
        entries = []
        for name in sorted(os.listdir(MODELS_DIR)):
            d = os.path.join(MODELS_DIR, name)
            if not os.path.isdir(d):
                continue
            entries.append((name, "<dir>", 0, 0))
            for fn in _WATCHED_FILES:
                p = os.path.join(d, fn)
                if os.path.isfile(p):
                    st = os.stat(p)
                    entries.append((name, fn, st.st_size, int(st.st_mtime)))
        # 云端引擎可用性也进签名：补上 DASHSCOPE_API_KEY 文件后不用重启 Agent，
        # `/api/detect/tasks` 下一次扫描就能看到云端引擎可用。
        cloud = cloud_ai.public_info()
        entries.append(("__cloud__", "|".join(cloud.get("models") or [cloud["model"]]),
                        1 if cloud["available"] else 0, 0))
        return tuple(entries)
    except Exception:
        return None


def _read_labels(path):
    """与 C++ init() 一致：只去掉行尾 CR/LF，保留类别名中的空格。"""
    with open(path, "r", encoding="utf-8") as f:
        raw = [line.rstrip("\r\n") for line in f]
    return [line for line in raw if line.strip() != ""]


def _conf_value(value):
    """置信度阈值归一：只认 (0, 1]，非法 / 缺失返回 None。"""
    try:
        val = float(value)
    except (TypeError, ValueError):
        return None
    return val if 0.0 < val <= 1.0 else None


def _model_json_conf(task_dir):
    """读模型包自带 `model.json` 的 `conf`（默认置信度）；读不到返回 None。

    `model.json` 是模型交付契约里的自有配置（与 labels.txt / model.rknn 同一个包），
    里面的 `conf` 就是该模型的默认置信度。这里只做只读解析，格式不对按缺省处理
    （不把 `ok` 判成 False：老模型包可能没有 / 写坏 model.json，不能因此起不来）。
    """
    path = os.path.join(task_dir, "model.json")
    if not os.path.isfile(path):
        return None
    try:
        with open(path, "r", encoding="utf-8") as f:
            data = json.load(f)
    except Exception:
        return None
    if not isinstance(data, dict):
        return None
    return _conf_value(data.get("conf"))


def _scan_one(task_dir, task):
    issues = []
    model_path = os.path.join(task_dir, "model.rknn")
    labels_path = os.path.join(task_dir, "labels.txt")
    meta_path = os.path.join(task_dir, "meta.json")

    has_model = os.path.isfile(model_path)
    if not has_model:
        issues.append("缺少 model.rknn")
        if os.path.isfile(os.path.join(task_dir, "model_rk3588.rknn")):
            issues.append("只有 model_rk3588.rknn，疑似放错平台（当前板子为 rk3576）")

    labels = []
    if not os.path.isfile(labels_path):
        issues.append("缺少 labels.txt")
    else:
        try:
            labels = _read_labels(labels_path)
        except Exception as e:
            issues.append("labels.txt 读取失败: %s" % e)
        if os.path.isfile(labels_path) and not labels:
            issues.append("labels.txt 为空")
        if len(set(labels)) != len(labels):
            issues.append("labels.txt 存在重复行")

    meta = {}
    if os.path.isfile(meta_path):
        try:
            with open(meta_path, "r", encoding="utf-8") as f:
                meta = json.load(f)
            if not isinstance(meta, dict):
                raise ValueError("顶层必须是对象")
        except Exception as e:
            issues.append("meta.json 不是合法 JSON: %s" % e)
            meta = {}

    label_map = meta.get("labels") or {}
    if not isinstance(label_map, dict):
        issues.append("meta.json 的 labels 必须是对象")
        label_map = {}
    for key in label_map:
        if key not in labels:
            issues.append("meta.labels 引用了不存在的标签: %s" % key)

    for field in ("ignore", "alarm"):
        seq = meta.get(field) or []
        if not isinstance(seq, list):
            issues.append("meta.%s 必须是数组" % field)
            continue
        for item in seq:
            if item not in labels:
                issues.append("meta.%s 引用了不存在的标签: %s" % (field, item))

    target = meta.get("target", "rk3576")
    if target != "rk3576":
        issues.append("模型目标平台标记为 %s，当前板子为 rk3576" % target)

    ignored = set(meta.get("ignore") or [])
    out_labels = []
    for i, name in enumerate(labels):
        cfg = label_map.get(name) if isinstance(label_map.get(name), dict) else {}
        out_labels.append({
            "id": i,
            "name": name,
            "zh": cfg.get("zh") or name,
            "color": cfg.get("color"),
            "ignored": name in ignored,
        })

    # 默认置信度：模型包 `model.json` 的 `conf` 优先（模型自带默认值），
    # 缺省再回退 `meta.json` 的 `conf`，最后 config.DETECT_CONF。
    conf = (_model_json_conf(task_dir)
            or _conf_value(meta.get("conf"))
            or config.DETECT_CONF)

    nc = len(labels)
    return {
        "task": task,
        "name": meta.get("name") or task,
        "desc": meta.get("desc") or "",
        "nc": nc,
        "labels": out_labels,
        "conf": conf,
        "alarm": meta.get("alarm") or [],
        "target": target,
        "expected_n_elems": (4 + nc) * 8400,  # 首次加载模型时做张量级校验
        "model_size": os.path.getsize(model_path) if has_model else 0,
        "ok": len(issues) == 0,
        "issues": issues,
    }


def scan_tasks(force=False):
    """返回已发现场景清单；结果按目录签名缓存，读盘开销可忽略。"""
    sig = _signature()
    with _LOCK:
        if not force and sig is not None and _CACHE["sig"] == sig and _CACHE["data"] is not None:
            return _CACHE["data"]

    tasks = []
    error = None
    if sig is None:
        error = "模型目录不存在或不可读: %s" % MODELS_DIR
    else:
        # `_signature()` 里还塞了 `__cloud__` 这类缓存哨兵（不是模型目录），
        # 不能当成场景扫 —— 否则目录里会多出一个「__cloud__ · 校验未通过」的假场景。
        names = sorted({e[0] for e in sig if not str(e[0]).startswith("__")})
        for name in names:
            try:
                tasks.append(_scan_one(os.path.join(MODELS_DIR, name), name))
            except Exception as e:
                tasks.append({
                    "task": name, "name": name, "desc": "", "nc": 0,
                    "labels": [], "conf": 0.25, "alarm": [], "target": "rk3576",
                    "expected_n_elems": 0, "model_size": 0,
                    "ok": False, "issues": ["扫描异常: %s" % e],
                })

    data = {
        "models_dir": MODELS_DIR,
        "count": len(tasks),
        "ready": sum(1 for t in tasks if t["ok"]),
        "stage": 2,
        "note": ("选择场景与类别后点「开始识别」：五路中只能选一路（默认机器狗前置），"
                 "框在背包本地烧进视频后由该路画面直接显示；板端画框未就绪时自动回退浏览器叠加；"
                 "推理引擎可选本地 RKNN 或云端视觉大模型（需配置 DASHSCOPE_API_KEY）"),
        # 云端推理引擎状态（页面据此显示「云端视觉大模型」选项并提示未配置原因）
        "cloud": cloud_ai.public_info(),
        "tasks": tasks,
    }
    if error:
        data["error"] = error

    with _LOCK:
        _CACHE["sig"] = sig
        _CACHE["data"] = data
    return data


def _spec_value(spec, snake, camel, default=None):
    """模型条目里取一个字段：板端下发的载荷是 camelCase（`checkType` / `expectCount`），
    自检 / 脚本用 snake_case；两种都认，缺了才用 `default`。"""
    if snake in spec:
        return spec.get(snake)
    if camel in spec:
        return spec.get(camel)
    return default


def _media_root(value):
    """中台下发的板端媒体目录：只接受绝对路径且不含 `..`，否则回退 config 兜底。"""
    raw = str(value or "").strip()
    if raw:
        if os.path.isabs(raw) and ".." not in raw.split(os.sep):
            return os.path.abspath(raw)
        print("[detect] 媒体目录不合法（%s），回退 %s"
              % (raw, config.MEDIA_DATA_DIR), flush=True)
    return os.path.abspath(config.MEDIA_DATA_DIR)


def _save_frames(value):
    """每航点固定保存帧数：1~10，非法值回退 config。"""
    try:
        frames = int(value)
    except (TypeError, ValueError):
        frames = 0
    if frames <= 0:
        frames = config.DETECT_PLAN_SAVE_FRAMES
    return max(1, min(10, frames))


def _capture_enabled(value):
    """中台下发的「到点自动采集」总开关（`media_capture_enabled`）。

    缺省 / 空串（老平台、老客户端、工具自测）一律当**开**，保持历史行为；
    显式 `false` / `0` / `"0"` / `"off"` 等才关——关时只写告警证据图，
    不再往媒体归档目录（`MEDIA_DATA_DIR`）攒训练图。
    """
    if value is None:
        return True
    if isinstance(value, bool):
        return value
    if isinstance(value, (int, float)):
        return bool(value)
    text = str(value).strip().lower()
    if not text:
        return True
    return text not in ("0", "false", "off", "no", "否", "关", "关闭")


def _as_int(value):
    """安全转 int：None / 空串 / 非法值都返回 None（用于 plan 参数容错）。"""
    if value is None or (isinstance(value, str) and not value.strip()):
        return None
    try:
        return int(float(value))
    except (TypeError, ValueError):
        return None


def _count_by_label(boxes):
    """{类别名: 本帧数量}：存证 JSON 给平台一份可直接消费的各类数量。"""
    out = {}
    for b in boxes or []:
        key = b.get("label") or "?"
        out[key] = out.get(key, 0) + 1
    return out


def _label_hash(raw):
    """标签的稳定短哈希（FNV-1a 32bit，大小写敏感、基于 UTF-8 字节）。

    与设备客户端 `ai_patrol::label_hash` 同一份实现（改这里要同步改那边）：
    中文 / 自定义标签 sanitize 后会变成空串或撞名，必须靠它区分。
    """
    h = 2166136261
    for byte in str(raw or "").encode("utf-8"):
        h ^= byte
        h = (h * 16777619) & 0xFFFFFFFF
    return "%08x" % h


def _safe_label(label):
    """类别名 → 文件名片段（只留字母 / 数字 / `_` / `-`，其余换成 `_`）。

    与设备客户端 `ai_patrol::label_evidence` 扫 `labels/` 目录时的口径一致：
    它按 `<类别>_<时间戳>.jpg` 的前缀认图，改这里要同步改那边。

    纯中文 / 含非 ASCII 的自定义标签（`车停在停车位中`、`车未停在停车位中`）
    sanitize 后都只剩空串或撞名（旧口径全变成 `label`，同一秒还会互相覆盖），
    因此原标签含非 ASCII 时追加稳定短哈希：`<base>_<hash8>`，两边都能算出来。
    """
    raw = str(label or "").strip()
    text = re.sub(r"[^A-Za-z0-9_\-]", "_", raw).strip("_")
    if any(ord(ch) > 127 for ch in raw):
        base = (text or "label")[:31]
        text = "%s_%s" % (base, _label_hash(raw))
    return (text or "label")[:40]


def _norm_engine(value):
    """推理引擎归一化：`local`（板端 RKNN）/ `cloud`（云端视觉大模型）/
    `hybrid`（本地先筛：没检出或高置信度不请求云端，命中但置信度低才发云端确认）。

    混合引擎必须**先于**云端判断：中文别名里「本地+云端确认」也含「云端」。
    """
    text = str(value or "").strip().lower()
    if (text in ("hybrid", "mixed", "auto", "local_first", "local+cloud",
                 "local_cloud", "local-cloud", "hybrid_confirm",
                 "混合", "本地优先", "本地+云端", "本地+云端确认", "混合引擎")
            or "混合" in text or "本地优先" in text
            or ("本地" in text and "云端" in text)):
        return "hybrid"
    if text in ("cloud", "ai", "vlm", "llm", "dashscope", "qwen",
                "云端", "云端大模型", "大模型", "云端视觉大模型"):
        return "cloud"
    return "local"


def _norm_model_cams(value):
    """单个模型自己的「用哪几路」（`models[*].cams`；老字段 `camera` 也认）。

    与窗口级 `cams` 不同：这里**不回落到默认路**。返回空 = 这个模型不限路（跑窗口
    的每一路，老平台 / 老客户端就是这种行为）；非空 = 只跑这几路（同一航点两个
    动作各配右前 / 右后时，各模型只看自己那一路，见 `_detect_all` 的过滤）。
    """
    seq = value if isinstance(value, (list, tuple)) else ([value] if value else [])
    out = []
    for item in seq:
        cam = str(item or "").strip()
        if (cam in config.DETECT_ALLOWED_CAMS and cam in config.CAMERAS
                and cam not in out):
            out.append(cam)
    return out


def _norm_label_notes(value):
    """标签说明（内置 / 自定义类别均可）：trim / 去空 / 忽略大小写键 / 限长 500。"""
    if not isinstance(value, dict):
        return {}
    out = {}
    limit = max(1, int(getattr(config, "DASHSCOPE_LABEL_NOTE_MAX_CHARS", 500)))
    for key, raw in value.items():
        name = str(key or "").strip()
        text = raw.strip() if isinstance(raw, str) else ""
        if name and text:
            out[name[:64]] = text[:limit]
    return out


_FIRE_VERSION_ALIAS_RE = re.compile(r"^fire\s*[-_]?\s*v\d", re.IGNORECASE)


def _canonical_box_label(info, raw_label):
    """版本别名通道（`fire - v1 ...`）归并到主类别 `fire`（目录里有 `fire` 时）。"""
    name = str(raw_label or "").strip()
    if not name or not _FIRE_VERSION_ALIAS_RE.match(name):
        return name
    for item in (info or {}).get("labels") or []:
        if isinstance(item, dict) and str(item.get("name") or "").strip().lower() == "fire":
            return str(item.get("name") or "fire").strip()
    return name


def _box_iou(a, b):
    try:
        ax1, ay1, ax2, ay2 = float(a["x1"]), float(a["y1"]), float(a["x2"]), float(a["y2"])
        bx1, by1, bx2, by2 = float(b["x1"]), float(b["y1"]), float(b["x2"]), float(b["y2"])
    except (KeyError, TypeError, ValueError):
        return 0.0
    iw = max(0.0, min(ax2, bx2) - max(ax1, bx1))
    ih = max(0.0, min(ay2, by2) - max(ay1, by1))
    inter = iw * ih
    if inter <= 0:
        return 0.0
    area_a = max(0.0, ax2 - ax1) * max(0.0, ay2 - ay1)
    area_b = max(0.0, bx2 - bx1) * max(0.0, by2 - by1)
    union = area_a + area_b - inter
    return inter / union if union > 0 else 0.0


def _dedup_canonical_boxes(boxes, iou_thr=0.7):
    """归一类别后抑制高度重叠的同实例重复框（如火焰主类与 v1 通道各报一框）。"""
    keep = [True] * len(boxes)
    order = sorted(range(len(boxes)),
                   key=lambda i: float(boxes[i].get("conf") or 0.0), reverse=True)
    for pos, i in enumerate(order):
        if not keep[i]:
            continue
        for j in order[pos + 1:]:
            if (keep[j] and boxes[i].get("label") == boxes[j].get("label")
                    and not boxes[i].get("synthetic") and not boxes[j].get("synthetic")
                    and _box_iou(boxes[i], boxes[j]) >= iou_thr):
                keep[j] = False
    return [box for idx, box in enumerate(boxes) if keep[idx]]


def _firelane_overlap_cfg():
    default = float(getattr(config, "DETECT_FIRELANE_OVERLAP", 0.10))
    try:
        with open(os.path.join(MODELS_DIR, "fire-lane", "model.json"),
                  "r", encoding="utf-8") as f:
            raw = json.load(f).get("overlap")
        val = float(raw)
        if 0 < val < 1:
            return val
    except Exception:
        pass
    return default


def _firelane_gate_boxes(boxes, overlap=None):
    """消防通道占用门禁：只保留与 FirelaneArea 重叠达到阈值的障碍物（车/电动车/路障等）。

    - `Person`（行人路过）与 `FirelaneArea` 自身不算障碍物；
    - 重叠率分母用**障碍物框面积**（一个车大部分压在通道外、只有一点压线也不算占用）；
    - **没检出 FirelaneArea 时原样放行**（不知道通道在哪，不能把画面里的车 / 违停全清空：
      2026-12-25 现场航段 2→3 模型只回了 4 个 Car、没回 FirelaneArea，门禁把整帧框全丢了，
      平台就成了「未检出车辆」）；
    - `synthetic` 无坐标占位框不参与几何判定。
    """
    if overlap is None:
        overlap = _firelane_overlap_cfg()
    zones = [b for b in boxes
             if b.get("label") == "FirelaneArea" and not b.get("synthetic")]
    if not zones:
        return list(boxes)
    out = []
    for b in boxes:
        label = b.get("label")
        if label in ("FirelaneArea", "Person") or b.get("synthetic"):
            continue
        try:
            bx1, by1 = float(b["x1"]), float(b["y1"])
            bx2, by2 = float(b["x2"]), float(b["y2"])
        except (KeyError, TypeError, ValueError):
            continue
        b_area = max(0.0, bx2 - bx1) * max(0.0, by2 - by1)
        if b_area <= 0:
            continue
        best = 0.0
        for z in zones:
            try:
                ix1 = max(bx1, float(z["x1"]))
                iy1 = max(by1, float(z["y1"]))
                ix2 = min(bx2, float(z["x2"]))
                iy2 = min(by2, float(z["y2"]))
            except (KeyError, TypeError, ValueError):
                continue
            inter = max(0.0, ix2 - ix1) * max(0.0, iy2 - iy1)
            best = max(best, inter / b_area)
        if best + 1e-9 >= float(overlap):
            item = dict(b)
            note = "障碍物与消防通道区域重叠 %.0f%%" % round(best * 100)
            prev_reason = str(item.get("reason") or "").strip()
            item["reason"] = (prev_reason + "；" + note) if prev_reason else note
            out.append(item)
    return out


def _join_reasons(*values):
    """把多条判断原因去重后拼成一句话（「；」分隔，**不限制字数**）。

    同一个类别可能检出多处 / 一帧可能有多个类别：以前只取第一条（`_first_reason`
    或 `label not in reasons`），告警里就只描述了一处。这里按出现顺序把每处原因
    拼进同一句话，重复的句子只留一条。
    """
    parts = []
    for value in values:
        text = str(value or "").strip()
        if not text:
            continue
        for piece in re.split(r"[；;]+", text):
            piece = piece.strip()
            if piece and piece not in parts:
                parts.append(piece)
    return "；".join(parts)


def _summary_reason(reasons=None, summary=""):
    """判断原因统一成一句话总结：优先云端顶层总结，否则把所有类别/各处原因拼起来。"""
    text = str(summary or "").strip()
    if text:
        return text
    return _join_reasons(*((reasons or {}).values()))


def _evidence_stamp(ts=None):
    """存证文件名里的时间戳：用**抓帧时刻**，不是写盘时刻。

    2026-12-14 现场排「右前 / 右后证据图差 3~4s」时发现：文件名一直是
    `time.strftime()`（写盘时间），而 `exist` 是第一次命中就写、`count` 要连采
    3 帧才写，同一个窗口里两张图的文件名能差好几秒，看着像相机差了几秒。
    改成帧的 `ts` 后文件名就是画面时刻（同一 tick 的多路差 ≤ 抓帧帧龄 ~125ms）。
    """
    when = ts or time.time()
    return time.strftime("%Y%m%d_%H%M%S", time.localtime(when))


def _track_label_best(st, cam, record):
    """按类别记一份「该类框最多的那一帧」。

    为什么不能只留一张整帧图（`st["best_*"]`）：整帧图取的是「总框数最多」的那一帧，
    一个航点同时检出车和垃圾桶时，图上往往只有其中一类的框 —— 群里两条告警
    （「检出 car」「检出 trash_bin」）却共用同一张图，另一条看到的是别人的画面
    （2026-11-30 现场 AL-1673 / AL-1674）。这里给每个类别各挑一帧、只画它的框，
    由 `_plan_write` 另存一份，随 `plan_hit.evidence_by_label` 下发。
    """
    boxes = record.get("boxes") or []
    for label, count in (record.get("counts") or {}).items():
        try:
            count = int(count)
        except (TypeError, ValueError):
            continue
        if count <= 0:
            continue
        own = [b for b in boxes if b.get("label") == label]
        if not own:
            continue
        prev = st["best_by_label"].get(label)
        # 同类框数最多的一帧；并列时留先出现的那帧（更接近「刚看到它」的画面）
        if prev is not None and prev["count"] >= count:
            continue
        st["best_by_label"][label] = {
            "count": count,
            "boxes": own,
            "jpg": record.get("jpg") or b"",
            "frame": dict(record.get("frame") or {}),
            "cam": cam,
            "ts": record.get("ts"),
        }


def _compact_timeline_boxes(boxes):
    """航段时间线 JSONL 里的框：只留定位 / 类别 / 置信度 / track。"""
    out = []
    for box in boxes or []:
        if not isinstance(box, dict):
            continue
        item = {}
        for key in ("label", "conf", "x1", "y1", "x2", "y2", "track"):
            value = box.get(key)
            if value is None and key == "conf":
                value = box.get("score")
            if value is not None:
                item[key] = value
        if box.get("synthetic"):
            item["synthetic"] = True
        out.append(item)
    return out


def _norm_scope(value):
    return "leg" if str(value or "").strip().lower() == "leg" else "point"


def _leg_min_ratio(value):
    try:
        ratio = float(value) if value is not None else config.DETECT_LEG_MIN_BOX_RATIO
    except (TypeError, ValueError):
        ratio = config.DETECT_LEG_MIN_BOX_RATIO
    return max(0.0, min(0.95, ratio))


def _leg_interval(value):
    try:
        secs = int(value) if value is not None else config.DETECT_LEG_ALERT_INTERVAL
    except (TypeError, ValueError):
        secs = config.DETECT_LEG_ALERT_INTERVAL
    return max(0, min(3600, secs))


def _leg_near_zone(value):
    """航段近距离判定方位：bottom（默认）/ top / left / right，未知值回落 bottom。"""
    raw = value if value is not None else getattr(config, "DETECT_LEG_NEAR_ZONE", "bottom")
    text = str(raw or "").strip().lower()
    if text in ("top", "up", "上方", "上"):
        return "top"
    if text in ("left", "左方", "左", "左侧"):
        return "left"
    if text in ("right", "右方", "右", "右侧"):
        return "right"
    if text in ("bottom", "down", "下方", "下", "底部"):
        return "bottom"
    return "bottom"


def _leg_near_fraction(value):
    """航段近距离范围：所选方位占画面该轴的比例（默认 1/3，钳制 5%~95%）。"""
    default = float(getattr(config, "DETECT_LEG_NEAR_FRACTION", 1.0 / 3.0))
    raw = default if value is None else value
    try:
        fraction = float(raw)
    except (TypeError, ValueError):
        return max(0.05, min(0.95, default))
    if fraction != fraction or fraction in (float("inf"), float("-inf")):
        fraction = default
    return max(0.05, min(0.95, fraction))


def _leg_box_ratio_enabled(value):
    """航段目标占比过滤开关：None / 缺省回落板端配置（默认关）。"""
    if value is None:
        return bool(getattr(config, "DETECT_LEG_BOX_RATIO_ENABLED", False))
    if isinstance(value, str):
        return value.strip().lower() in ("1", "true", "yes", "on")
    return bool(value)


def _leg_max_box_ratio(value):
    """航段目标占比上限（占整帧面积比例，默认 1.0，钳制 0%~100%）。"""
    default = float(getattr(config, "DETECT_LEG_MAX_BOX_RATIO", 1.0))
    raw = default if value is None else value
    try:
        ratio = float(raw)
    except (TypeError, ValueError):
        ratio = default
    if ratio != ratio or ratio in (float("inf"), float("-inf")):
        ratio = default
    return max(0.0, min(1.0, ratio))


def _leg_box_ratio_range(leg_min, leg_max):
    """航段目标占比范围归一化：钳制后 min > max 自动互换（与客户端 / 服务端同口径）。"""
    lo = _leg_min_ratio(leg_min)
    hi = _leg_max_box_ratio(leg_max)
    if lo > hi:
        lo, hi = hi, lo
    return lo, hi


def _filter_boxes_by_ratio(boxes, frame, leg_min, leg_max):
    """航段目标占比过滤：丢掉面积占比不在 [min, max] 的框。

    与客户端 `HitTracker` / 服务端 `DirectHitTracker` 同一口径：占比 = 画框面积 /
    整帧面积；坐标缺失（老事件 / synthetic）不拦（未知 ≠ 没有）。
    """
    lo, hi = _leg_box_ratio_range(leg_min, leg_max)
    record = {"frame": frame or {}}
    kept = []
    for box in boxes:
        rect = _norm_box(record, box)
        if rect is None:
            kept.append(box)
            continue
        ratio = _rect_area(rect)
        if ratio + 1e-9 < lo or ratio > hi + 1e-9:
            continue
        kept.append(box)
    return kept


def _norm_box(record, box):
    frame = record.get("frame") or {}
    try:
        fw = float(frame.get("w") or config.CAPTURE_WIDTH)
        fh = float(frame.get("h") or config.CAPTURE_HEIGHT)
        x1 = float(box.get("x1"))
        y1 = float(box.get("y1"))
        x2 = float(box.get("x2"))
        y2 = float(box.get("y2"))
    except (TypeError, ValueError):
        return None
    if fw <= 0 or fh <= 0 or x2 <= x1 or y2 <= y1:
        return None
    return (max(0.0, min(1.0, x1 / fw)), max(0.0, min(1.0, y1 / fh)),
            max(0.0, min(1.0, x2 / fw)), max(0.0, min(1.0, y2 / fh)))


def _rect_area(rect):
    if not rect:
        return 0.0
    return max(0.0, rect[2] - rect[0]) * max(0.0, rect[3] - rect[1])


# 航段「近距离」判定：画框近侧边进入所选方位、占画面该轴 fraction 才算近
# （默认下方 1/3，fraction 可自定义 5%~95%）。
DEFAULT_LEG_NEAR_FRACTION = 1.0 / 3.0


def _rect_in_near_zone(rect, zone="bottom", fraction=DEFAULT_LEG_NEAR_FRACTION):
    if not rect:
        return False
    fraction = _leg_near_fraction(fraction)
    if zone == "top":
        return rect[1] <= fraction + 1e-9
    if zone == "left":
        return rect[0] <= fraction + 1e-9
    if zone == "right":
        return rect[2] + 1e-9 >= 1.0 - fraction
    return rect[3] + 1e-9 >= 1.0 - fraction


def _leg_evidence_allowed(plan, label, record, own):
    """航段窗口：只给所选方位（默认画面下方）1/3 内的命中按采集间隔写新证据图。

    与客户端 `ai_patrol::HitTracker` / 服务端 `DirectHitTracker` 同一口径：
    画框不在所选方位的 1/3 近距区域跳过；坐标缺失（老事件）不误杀；
    同一类别默认每 `leg_alert_interval`（10s）写一张新图。
    状态用帧 ts 计时（不用墙钟），多帧一起到时也稳定。
    """
    interval = _leg_interval(plan.get("leg_alert_interval"))
    zone = _leg_near_zone(plan.get("leg_near_zone"))
    fraction = _leg_near_fraction(plan.get("leg_near_fraction"))
    # 同类多个框取近距框里最大的那个（最近的）
    best_rect = None
    best_ratio = -1.0
    for box in own:
        rect = _norm_box(record, box)
        if rect is not None and not _rect_in_near_zone(rect, zone, fraction):
            continue
        rank = _rect_area(rect) if rect else -1.0
        if rank > best_ratio:
            best_ratio = rank
            best_rect = rect
    if best_ratio < 0.0 and own and all(_norm_box(record, b) is None for b in own):
        # 老事件没有坐标：不知道远近，不拦（仍按间隔更新）
        best_rect = None
    elif best_ratio < 0.0:
        return False
    now = record.get("ts") or time.time()
    state = plan.setdefault("leg_evidence_state", {})
    prev = state.get(label)
    if prev is None:
        state[label] = {"at": now}
        return True
    if interval <= 0 or now - prev.get("at", now) >= interval - 1e-9:
        prev["at"] = now
        return True
    return False


def _track_label_evidence(plan, record):
    """按类别各收一份证据图（每个类别一张、只画它自己的框），返回待落盘的 `[(类别, 该帧)]`。

    两条现场教训，缺一个群里就变成「信息、信息、图片、图片」：

    1. **不受数量结论的「只写一次」限制**：`_plan_write` 是「命中后连采几帧就把本窗口
       的结论写完」（`plan["done"]`），此后 `_plan_frame` 直接返回；而**航段窗口能开几
       十分钟**（起步开、到下一个航点才收），第一类命中（灭火器）就把整个窗口的证据图
       定死，后面命中的另一类（垃圾桶）只能共用那一张（2026-12-03 AL-1715 / AL-1716）。
    2. **第一次出现就落一张，不等「连采 3 帧」**：3 帧采样是给数量结论用的（单帧少画一
       个框会误报「数量不一致」），证据图不需要 —— 它只要「当时到底拍到了什么」。航段上
       目标常常只露一两帧，等 3 帧就等不到：`plan_hit` 要到窗口收尾 `_plan_flush` 才有，
       客户端 8s 兜底只能先发卡片，图几十秒后才补（2026-12-03 AL-1717 / AL-1718，航段
       2→3：卡片 11:03:25、图 11:03:43）。

    与整帧图的关系：`plan_hit` 那一帧里出现的类别已经由整帧图覆盖（`evidence_labels`，
    客户端按 `plan_hit.counts` 判断「这张图上有没有它」），所以这里写过的类别不再重复写。
    数量任务（`check_type=count`）的检出**不推群**（只有「数量不一致」那条结论要证据图，
    用的是整帧图），所以不为它逐类跑 ffmpeg。

    写盘失败 / 画框失败只丢这一类（`_plan_write_label` 会撤销登记），客户端退回整帧图，
    告警本身照发。
    """
    out = []
    if plan.get("check_type") == CHECK_COUNT:
        return out
    boxes = record.get("boxes") or []
    if plan.get("scope") == "leg":
        # 航段窗口：允许同类后面再写新图（走近了 / 别的目标），但不能每帧都写
        for label, count in (record.get("counts") or {}).items():
            try:
                count = int(count)
            except (TypeError, ValueError):
                continue
            if count <= 0:
                continue
            own = [b for b in boxes if b.get("label") == label]
            if not own or not _leg_evidence_allowed(plan, label, record, own):
                continue
            out.append((label, {
                "count": count,
                "boxes": own,
                "jpg": record.get("jpg") or b"",
                "frame": dict(record.get("frame") or {}),
                "cam": record.get("cam"),
                "ts": record.get("ts"),
                "leg_repeat": True,
            }))
        return out
    covered = plan.setdefault("evidence_labels", set())
    # 本窗口已经写过的类别（成功与否都算）：一个类别只写一张，写失败交给下一个窗口
    # （否则每帧都会重试一次画框）
    tracked = plan.setdefault("labels_tracked", set())
    boxes = record.get("boxes") or []
    for label, count in (record.get("counts") or {}).items():
        try:
            count = int(count)
        except (TypeError, ValueError):
            continue
        if count <= 0 or label in covered or label in tracked:
            continue
        own = [b for b in boxes if b.get("label") == label]
        if not own:
            continue
        tracked.add(label)
        out.append((label, {
            "count": count,
            "boxes": own,
            "jpg": record.get("jpg") or b"",
            "frame": dict(record.get("frame") or {}),
            # 文件名 / 元数据要用**抓帧时刻**与相机（以前缺 ts，第一次出现就落盘的
            # 类别图文件名叫写盘时间，和整帧图 / 其它类别对不上号）
            "cam": record.get("cam"),
            "ts": record.get("ts"),
        }))
    return out


# 任务类型：只判「有没有」，或判「数量对不对」
CHECK_EXIST = "exist"
CHECK_COUNT = "count"
_CHECK_TYPE_ALIASES = {
    "exist": CHECK_EXIST, "exists": CHECK_EXIST, "presence": CHECK_EXIST,
    "存在": CHECK_EXIST, "存在性": CHECK_EXIST, "检测是否存在": CHECK_EXIST,
    "count": CHECK_COUNT, "quantity": CHECK_COUNT,
    "数量": CHECK_COUNT, "数量校验": CHECK_COUNT, "检测数量是否正确": CHECK_COUNT,
}


def _norm_check_type(check_type, expect_count=None):
    """归一化任务类型：兼容旧调用（只传 expect_count 就按数量任务算）。

    - 显式 `check_type`（`exist` / `count`，也收中文与常见英文别名）优先；
    - 没传时按「有没有 expect_count」推断：给了数量就是数量任务，否则存在性任务。
    """
    raw = str(check_type or "").strip().lower()
    if raw:
        mode = _CHECK_TYPE_ALIASES.get(raw) or _CHECK_TYPE_ALIASES.get(str(check_type).strip())
        if mode:
            return mode
    return CHECK_COUNT if expect_count is not None else CHECK_EXIST


def _find_task(task):
    for t in scan_tasks()["tasks"]:
        if t["task"] == task:
            return t
    return None


# ======================================================================
# 阶段 1/2：常驻检测管理器
# ======================================================================
class DetectManager:
    """默认关闭。start() 后才创建进程/线程；stop() 全部回收。

    C++ --serve 行协议（stdin 一行命令 -> stdout 恰好一行 JSON）：
        READY                    进程启动后主动输出，含模型契约信息
        PING                     心跳
        SWITCH <task>            热切换模型
        DETECT <id> <jpg_path>   推理一帧
        QUIT                     退出
    """

    def __init__(self):
        self._lock = threading.RLock()
        # 启停互斥：`stop()` 的收尾要跨好几步（flush 计划 / join 抓帧线程 / 等推理
        # 进程退出）。`start()` 一旦插到中间，旧 stop 的 `_cleanup_proc()` 就会把
        # **新起的** 推理进程当上一轮杀掉，留下 `state=running`、`_proc=None` 的死结：
        # `/api/detect/status` 报 running=false，`/api/detect/start` 却回
        # 「识别已在运行，请先停止」（2026-12-03 09:49 现场，航点 AI 整窗起不来）。
        # 所以 start / stop 必须互斥，谁也别插到对方的清理中间。
        self._lifecycle = threading.RLock()
        self._io_lock = threading.Lock()
        # 一个模型 = 一个 `--serve` 进程（板端单模型），多个模型 = 多个进程并行：
        # 同一帧同时喂给每个进程，各自返回自己的框（板端 .236 实测：单次 113ms，
        # 两进程并行 183ms vs 串行 226ms）。**不要**再退回到「SWITCH 热切换 +
        # 排队各跑一窗」：那样一个航点配两个模型就要占两倍停留时长。
        self._procs = []
        self._pool = None
        self._seq_lock = threading.Lock()
        self._log_fh = None
        self._grabbers = {}
        self._sched = None
        self._stop_evt = threading.Event()
        self._publish = None
        self._seq = 0
        self.state = "stopped"           # stopped / starting / running / error
        self.error = ""
        self.warnings = []
        self.model = {}
        self._task_info = None
        self._task_infos = {}           # task -> scan 结果（多模型各一份）
        self._task_stats = {}           # task -> {frames,hits,fps,last_ms,last}
        self.cfg = {
            "task": "",
            "labels": None,             # None = 全部未忽略类别；否则为英文标签名列表
            "conf": config.DETECT_CONF,
            "cams": self._norm_cams(config.DETECT_CAMS),
            "fps": config.DETECT_FPS,
            # 单模型（实时视频）的推理引擎：local = 板端 RKNN，cloud = 云端视觉大模型
            "engine": "local",
            # 云端模型名（`engine=cloud/hybrid` 时生效；None = 板端默认 DASHSCOPE_MODEL）
            "model": None,
            # 自定义标签说明 {标签: 补充说明}（云端 / 混合引擎写进提示词当判定依据）
            "label_notes": {},
            # 同时识别的模型包（一个航点 / 航段配了几个「AI 识别」）：
            # [{task, labels, conf, engine, cams}]；空 = 用上面的单模型字段。
            "models": [],
        }
        self.stats = {}
        # ---- 版本 3：任务化识别状态 ----
        # job = None 表示普通常驻识别（网页"开始识别"）；有值时是一次带 ID 的任务。
        self.job = None
        self._job_hits = {}             # {cam: 连续命中次数}，任一路达标即结束
        self._job_seq_lock = threading.Lock()
        # ---- 版本 4：航点计划模式 ----
        # plans = {task: plan}：一个航点配了几个模型就各有一份计划（各自的检查数量 /
        # 存证采样 / 未检出结论）。plan 指向**主计划**（第一个模型），给
        # `/api/detect/status` 与单模型调用方保留原语义。
        self.plans = {}
        self.plan = None

    # ---------- 对外：注入 SSE 发布函数 ----------
    def set_publisher(self, fn):
        self._publish = fn

    def _emit_sse(self, msg):
        fn = self._publish
        if fn:
            try:
                fn(msg)
            except Exception:
                pass

    # ---------- C++ --serve 通信（一个模型一个进程，各自一个读取线程）----------
    @staticmethod
    def _slot_proc(slot):
        proc = slot.get("proc") if slot else None
        return proc

    @staticmethod
    def _slot_alive(slot):
        proc = DetectManager._slot_proc(slot)
        return proc is not None and proc.poll() is None

    def _reader_loop(self, slot):
        """一个推理进程一个读取线程：把 stdout 的行丢进**它自己**的队列。

        多模型并行时每个进程队列独立：`DETECT` 分别写给各进程、各自读自己那行，
        不会出现「A 的响应被 B 读走」。
        """
        proc = slot["proc"]
        q = slot["q"]
        while True:
            try:
                line = proc.stdout.readline()
            except Exception:
                q.put({"ok": False, "error": "推理服务已退出"})
                self._mark_serve_gone(slot)
                return
            if not line:
                q.put({"ok": False, "error": "推理服务已退出"})
                self._mark_serve_gone(slot)
                return
            line = line.strip()
            if not line:
                continue
            try:
                q.put(json.loads(line))
            except Exception:
                q.put({"ok": False, "error": "非法响应: %s" % line[:120]})

    def _mark_serve_gone(self, slot):
        """某个推理进程自己退了（不是 `stop()` 主动 QUIT）：整轮识别判失败。

        多模型时任何一个模型掉了，这一轮识别都不完整（那个场景后面一帧都不会再
        出结果），所以按「推理服务已退出」整体收尾 —— 下一次 `start()` 会重建全部
        进程。同单模型口径：只记账 + 让调度线程退出，真正的清理交给后台线程，
        并且要**认准还是这一批进程**才收，不能误伤下一次 start() 起的新会话。
        """
        proc = slot.get("proc")
        with self._lock:
            current = [s.get("proc") for s in self._procs]
            if proc not in current or self.state not in ("starting", "running"):
                return
            self.state = "error"
            self.error = self.error or "推理服务已退出（%s）" % slot.get("task")
            msg = self.error
        self._stop_evt.set()
        self._emit_sse({"type": "detect_error", "msg": msg})
        threading.Thread(target=self._cleanup_serve_gone, args=(proc,),
                         name="detect-cleanup-gone", daemon=True).start()

    def _cleanup_serve_gone(self, proc):
        """把「推理进程自己退出」的残留（抓帧线程 / 画框 / 死进程）收干净。"""
        with self._lifecycle:
            with self._lock:
                if proc not in [s.get("proc") for s in self._procs]:
                    return      # 已经被下一次 start()/stop() 收拾过了
            self.stop()

    def _request_on(self, slot, line, timeout=15):
        """向**指定**推理进程写一行命令 -> 从它自己的队列取一行 JSON（带超时）。"""
        with self._io_lock:
            proc = slot.get("proc")
            q = slot.get("q")
            if proc is None or proc.poll() is not None:
                return {"ok": False, "error": "推理服务未运行"}
            while True:
                try:
                    q.get_nowait()
                except queue.Empty:
                    break
            try:
                proc.stdin.write(line + "\n")
                proc.stdin.flush()
            except Exception as e:
                return {"ok": False, "error": "写命令失败: %s" % e}
            try:
                return q.get(timeout=timeout)
            except queue.Empty:
                return {"ok": False, "error": "推理服务 %ss 无响应" % timeout}

    def _request(self, line, timeout=15):
        """单模型快捷方式：对第一个（主）推理进程发命令。

        `once()` / `configure()` 的 `SWITCH` / 单测都走它；多模型的正常推理
        走 `_detect_all()`。
        """
        with self._lock:
            slot = self._procs[0] if self._procs else None
        if slot is None:
            return {"ok": False, "error": "推理服务未运行"}
        return self._request_on(slot, line, timeout=timeout)

    def _cloud_submit(self, slot, jpg, cam, ts):
        """把最新一帧放进云端 worker 的缓冲（按相机攒批，最多保留最新 max 帧）。

        攒够 `DASHSCOPE_BATCH_MAX_FRAMES` 或等满 `DASHSCOPE_BATCH_WINDOW_SECS`
        后一个请求把这几帧一起推给云端（多图输入），不再每帧一次请求。
        `arrived` 用 monotonic 记入队时间，批量窗口从它算。
        """
        cloud = slot.get("cloud") if slot else None
        if not cloud or not jpg:
            return
        key = cam or "cam"
        max_frames = max(1, int(getattr(config, "DASHSCOPE_BATCH_MAX_FRAMES", 4)))
        with cloud["lock"]:
            buf = cloud["pending"].setdefault(key, [])
            buf.append((bytes(jpg), ts, time.monotonic()))
            if len(buf) > max_frames:
                # 只留最新的 N 帧，堆旧帧只会让结果过期
                del buf[:len(buf) - max_frames]
        cloud["wake"].set()

    def _cloud_take(self, slot):
        """取走云端 worker 刚完成的一帧结果（只消费一次，避免重复发 SSE）。"""
        cloud = slot.get("cloud") if slot else None
        if not cloud:
            return None
        with cloud["lock"]:
            results = cloud.get("results")
            if not results:
                cloud["result_ready"] = False
                return None
            item = results.popleft()
            cloud["result_ready"] = bool(results)
            return item

    def _cloud_worker_loop(self, slot):
        """云端模型 worker：独立线程请求 DashScope，不阻塞本地 RKNN 调度。

        每个相机把连续帧攒成一批（最多 `DASHSCOPE_BATCH_MAX_FRAMES` 张，从这一批
        第一帧起等满 `DASHSCOPE_BATCH_WINDOW_SECS` 或攒满即发），一次请求推多张
        图片（3 fps 巡检时 ≈ 1s 一请求带 3~4 帧，请求数不增但处理的帧数翻倍）；
        两次请求间隔至少 `DASHSCOPE_MIN_INTERVAL_SECS`。
        失败只记 `slot["cloud"]["error"]` 并返回空框（`cloud_ai.detect_frames`
        永远 ok=True），本地模型 / 巡检任务不受影响。
        """
        cloud = slot["cloud"]
        stop = cloud["stop"]
        while not stop.is_set():
            with cloud["lock"]:
                pending = {cam: list(buf) for cam, buf in cloud["pending"].items()
                           if buf}
            if not pending:
                cloud["wake"].wait(0.2)
                cloud["wake"].clear()
                continue
            now = time.monotonic()
            delay = max(0.0, float(getattr(config, "DASHSCOPE_MIN_INTERVAL_SECS", 2.0)))
            remain = cloud["last_started"] + delay - now
            if remain > 0:
                if stop.wait(min(remain, 0.2)):
                    break
                continue
            max_frames = max(1, int(getattr(config, "DASHSCOPE_BATCH_MAX_FRAMES", 4)))
            window = max(0.0, float(getattr(config, "DASHSCOPE_BATCH_WINDOW_SECS", 1.0)))
            # 多路都攒着时先发最早的那一路（不让后面的路饿死）
            cam = min(pending, key=lambda k: pending[k][0][2])
            buf = pending[cam]
            oldest = buf[0][2]
            if (len(buf) < max_frames and window > 0
                    and now - oldest < window):
                if stop.wait(min(window - (now - oldest), 0.05)):
                    break
                continue
            with cloud["lock"]:
                live = cloud["pending"].get(cam) or []
                if not live:
                    continue
                take = live[:max_frames]
                del live[:len(take)]
                if not live:
                    cloud["pending"].pop(cam, None)
            cloud["last_started"] = time.monotonic()
            cloud["calls"] = int(cloud.get("calls") or 0) + 1
            batch_seq = int(cloud.get("batch_seq") or 0) + 1
            cloud["batch_seq"] = batch_seq
            anchors = []
            if (slot.get("check_type") == "count"
                    and int(getattr(config, "DASHSCOPE_TRACK_ANCHORS", 1)) > 0
                    and cloud.get("last_frame")):
                anchors = [cloud["last_frame"]]
            jpgs = [jpg for jpg, _ts, _arrived in take]
            try:
                resp = cloud_ai.detect_frames(
                    slot.get("info") or {}, slot.get("labels"), slot.get("conf"),
                    jpgs, task=slot.get("task") or "", model=cloud.get("model"),
                    label_notes=slot.get("label_notes"), anchors=anchors, cam=cam)
            except Exception as e:
                resp = {"ok": True, "boxes": [], "cloud": True,
                        "cloud_error": "云端推理返回异常: %s" % e}
            cloud["last_frame"] = take[-1][0]
            if not isinstance(resp, dict):
                resp = {"ok": True, "boxes": [], "cloud": True,
                        "cloud_error": "云端推理返回异常"}
            resp = dict(resp)
            resp["task"] = slot.get("task") or resp.get("task") or ""
            resp["cloud"] = True
            error = str(resp.get("cloud_error") or "")
            sub = resp.get("frames")
            if not isinstance(sub, list) or len(sub) != len(take):
                # 兼容：没返回逐帧结果（旧单帧形状 / 异常）→ 每帧都用顶层结果
                base = {k: v for k, v in resp.items() if k != "frames"}
                sub = [dict(base) for _ in take]
            items = []
            for idx, ((jpg, ts, _arrived), item) in enumerate(zip(take, sub)):
                fr = dict(item) if isinstance(item, dict) else {}
                if fr.get("index") is None:
                    fr["index"] = idx
                fr["task"] = resp["task"]
                fr["cloud"] = True
                fr["_batch"] = batch_seq
                if resp.get("cloud_model") and not fr.get("cloud_model"):
                    fr["cloud_model"] = resp.get("cloud_model")
                if error:
                    fr["cloud_error"] = error
                if fr.get("infer_ms") is None:
                    fr["infer_ms"] = resp.get("infer_ms")
                items.append((fr, cam, ts, jpg))
            with cloud["lock"]:
                cloud["error"] = error
                cloud["last_called_at"] = time.time()
                cloud["last_infer_ms"] = resp.get("infer_ms")
                results = cloud["results"]
                results.extend(items)
                # 最多留 max_frames 帧结果（调度端按 tick 逐帧取走）
                while len(results) > max_frames:
                    results.popleft()
                cloud["result_ready"] = bool(results)
            if error:
                cloud_ai._note_error(error)

    def _attach_cloud(self, slot):
        """给一个槽挂上云端 worker（`cloud` = 纯云端；`hybrid` = 本地 + 云端确认）。

        独立线程请求 DashScope，不阻塞本地 RKNN 调度；同一个槽一个 worker，
        每个相机把连续帧攒批（`_cloud_submit`），两次请求间隔受
        `DASHSCOPE_MIN_INTERVAL_SECS` 限流。
        """
        cloud = {
            "model": cloud_ai.resolve_model(slot.get("cloud_model")),
            "pending": {},
            # 已完成待取走的帧结果队列（一次批量请求会产生多帧结果）
            "results": deque(),
            "result": None,
            "result_ready": False,
            "last_started": 0.0,
            "last_called_at": 0.0,
            "last_infer_ms": None,
            "calls": 0,
            # 多帧批量的锚帧与批次序号（count 任务用：锚帧让云端保持 track 编号连续）
            "last_frame": None,
            "batch_seq": 0,
            "error": "",
            "stop": threading.Event(),
            "wake": threading.Event(),
            "lock": threading.Lock(),
            "thread": None,
        }
        slot["cloud"] = cloud
        thread = threading.Thread(target=self._cloud_worker_loop, args=(slot,),
                                   name="detect-cloud-%s" % slot.get("task", ""),
                                   daemon=True)
        cloud["thread"] = thread
        thread.start()
        return slot

    def _spawn_cloud(self, spec):
        """登记一个云端模型槽（不起进程；worker 线程异步请求）。"""
        cloud_model = cloud_ai.resolve_model(spec.get("model"))
        slot = {
            "task": spec["task"],
            "engine": "cloud",
            "proc": None,
            "q": None,
            "cloud_model": spec.get("model"),
            "model": {"cloud": True, "model": cloud_model},
            "warnings": [],
            "info": spec["info"],
            "labels": spec["labels"],
            "conf": spec["conf"],
            "label_notes": dict(spec.get("label_notes") or {}),
            "check_type": spec.get("check_type"),
            "expect_count": spec.get("expect_count"),
            "cams": list(spec.get("cams") or []),
            "cloud": None,
        }
        return self._attach_cloud(slot)

    def _detect_all(self, path, cam=None, frame_bytes=None, ts=None):
        """同一帧喂给**这个相机可用的所有模型**，返回 [(slot, resp)]。

        本地模型：各进程有自己的 NPU 上下文，互不影响；用线程池让墙钟 ≈ max
        （.236 实测 226ms → 183ms）。云端模型：把帧交给 worker 攒批（多图一次请求，
        独立线程），这里只取它已完成的结果，不阻塞本地识别。

        `cam`：路线动作可以给每个模型单独配相机（`models[*].cams`）。不包含
        这一路的模型不跑。`slot["cams"]` 空 = 不限路。
        `frame_bytes` / `ts`：抓帧线程给的原始 JPEG 与抓帧时刻（云端直接拿字节，
        不重新读盘；本地模型仍走 `DETECT <path>` 行协议）。
        """
        with self._lock:
            all_slots = list(self._procs)
            pool = self._pool
        selected = [s for s in all_slots
                    if cam is None or not s.get("cams") or cam in s["cams"]]
        if not selected:
            return []
        local = [s for s in selected if (s.get("engine") or "local") != "cloud"]
        cloud = [s for s in selected if (s.get("engine") or "local") == "cloud"]
        frame_jpg = frame_bytes
        if (cloud or any((s.get("engine") or "local") == "hybrid"
                         for s in selected)) and frame_jpg is None:
            try:
                with open(path, "rb") as f:
                    frame_jpg = f.read()
            except Exception:
                frame_jpg = b""
        if cloud:
            for slot in cloud:
                self._cloud_submit(slot, frame_jpg or b"", cam,
                                   ts if ts is not None else time.time())

        local_res = {}
        if local:
            with self._seq_lock:
                self._seq += 1
                seq = self._seq
            line = "DETECT %d %s" % (seq, path)
            if len(local) == 1 or pool is None:
                for slot in local:
                    local_res[id(slot)] = self._request_on(slot, line)
            else:
                futures = [pool.submit(self._request_on, slot, line) for slot in local]
                for slot, future in zip(local, futures):
                    local_res[id(slot)] = future.result()

        results = []
        for slot in selected:
            engine = slot.get("engine") or "local"
            if engine == "cloud":
                item = self._cloud_take(slot)
                if not item:
                    continue
                resp, res_cam, res_ts, res_jpg = item
                resp = dict(resp)
                resp["_cam"] = res_cam
                resp["_ts"] = res_ts
                resp["_jpg"] = res_jpg
                results.append((slot, resp))
                continue
            if id(slot) not in local_res:
                continue
            local_resp = local_res[id(slot)]
            if engine == "hybrid":
                # 混合引擎：本地先筛。
                # 1) 云端确认结果已就绪（之前某帧低置信度命中发出去的）→ 以云端为准；
                #    云端请求失败（cloud_error）时退回本地结果，不能让断网把识别清零。
                cloud_failed = False
                item = self._cloud_take(slot)
                if item:
                    resp, res_cam, res_ts, res_jpg = item
                    if not resp.get("cloud_error"):
                        resp = dict(resp)
                        resp["_cam"] = res_cam
                        resp["_ts"] = res_ts
                        resp["_jpg"] = res_jpg
                        results.append((slot, resp))
                        continue
                    cloud_failed = True
                    # 云端确认失败也要让 SSE 事件带出原因（退回本地结果但别把异常吞掉）：
                    # 客户端会转成 `ai_error` 进任务事件流（额度 / key / 断网）。
                    local_resp = dict(local_resp)
                    local_resp["cloud_error"] = str(resp.get("cloud_error") or "")
                    if resp.get("cloud_model"):
                        local_resp["cloud_model"] = resp.get("cloud_model")
                # 2) 本地没检出 / 最高置信度 >= 阈值 → 不请求云端，直接用本地结果
                signal = self._hybrid_local_signal(slot, local_resp)
                high_conf = float(getattr(config, "DASHSCOPE_HYBRID_HIGH_CONF", 0.75))
                if (not cloud_failed and signal
                        and max(score for score, _box in signal) < high_conf):
                    # 3) 本地有检出但置信度低 → 发云端确认；本 tick 先不上报本地低分框，
                    #    等云端结论（避免低置信度误报）。
                    if frame_jpg:
                        self._cloud_submit(slot, frame_jpg, cam,
                                           ts if ts is not None else time.time())
                    continue
                # 3b) 漏报兜底（可选，DASHSCOPE_HYBRID_RECALL_INTERVAL_SECS > 0 时开启）：
                #     本地一直没检出时，每隔 N 秒送 1 帧给云端复核；云端检出时下一轮
                #     步骤 1 会优先用云端结果上报，失败仍走本地（不误吞）。
                recall_secs = float(
                    getattr(config, "DASHSCOPE_HYBRID_RECALL_INTERVAL_SECS", 0) or 0)
                if (not cloud_failed and not signal and recall_secs > 0 and frame_jpg):
                    now_mono = time.monotonic()
                    cloud_state = slot.get("cloud") or {}
                    last_recall = float(cloud_state.get("last_recall_at") or 0.0)
                    if now_mono - last_recall >= recall_secs:
                        cloud_state["last_recall_at"] = now_mono
                        self._cloud_submit(slot, frame_jpg, cam,
                                           ts if ts is not None else time.time())
                # 4) 配了云端自定义标签（模型包目录里没有的类）：本地永远检不出，
                #    必须让云端跑（worker 自己限流）；云端结论就绪后上一分支会优先用云端。
                info_labels = {
                    l.get("name") for l in (slot.get("info") or {}).get("labels") or []
                    if isinstance(l, dict)
                }
                enabled_labels = slot.get("labels") or []
                if (not cloud_failed
                        and any(label not in info_labels for label in enabled_labels)):
                    if frame_jpg:
                        self._cloud_submit(slot, frame_jpg, cam,
                                           ts if ts is not None else time.time())
                results.append((slot, local_resp))
                continue
            results.append((slot, local_resp))
        return results

    @staticmethod
    def _hybrid_local_signal(slot, resp):
        """混合引擎判断本地结果：返回通过类别/阈值过滤的 `[(score, box)]`。

        过滤口径与 `_emit` 一致（忽略类、未勾选类别、低于 `conf` 的框都不算「检出」），
        否则一个被过滤掉的低分框也会触发云端请求。
        """
        if not isinstance(resp, dict) or not resp.get("ok"):
            return []
        info = slot.get("info") or {}
        lmap = {l.get("name"): l for l in (info.get("labels") or [])
                if isinstance(l, dict)}
        enabled = slot.get("labels")
        conf = float(slot.get("conf") if slot.get("conf") is not None
                     else config.DETECT_CONF)
        kept = []
        for box in resp.get("boxes") or []:
            label = box.get("label")
            meta = lmap.get(label) or {}
            if meta.get("ignored"):
                continue
            if enabled is not None and label not in enabled:
                continue
            try:
                score = float(box.get("score") or 0)
            except (TypeError, ValueError):
                continue
            if score < conf:
                continue
            kept.append((score, box))
        return kept

    @staticmethod
    def _check_contract(model, task_info):
        """张量级校验：只在首次加载/切换模型时执行一次（不拖慢启动）。"""
        warnings = []
        exp = int(task_info["expected_n_elems"] or 0)
        got = int(model.get("n_elems") or 0)
        if exp and got != exp:
            nc = int(task_info["nc"] or 0)
            anchors = got // (4 + nc) if (4 + nc) else 0
            return False, (
                "模型输出 n_elems=%d，但 labels.txt 有 %d 类，期望 %d（(4+%d)×8400）；"
                "按实际输出反推 anchors=%d，标准 YOLOv8@640 应为 8400。"
                "若 anchors≠8400，多半是模型输入尺寸不是 640（需同步 --imgsz）；"
                "若 anchors=8400 但 n_elems 不符，多半是类别数与 labels.txt 不一致"
                % (got, nc, exp, nc, anchors)), warnings
        fmt = str(model.get("in_fmt") or "").upper()
        typ = str(model.get("in_type") or "").upper()
        if fmt and fmt != "NHWC":
            warnings.append("模型输入布局为 %s（期望 NHWC）" % fmt)
        if typ and "FP16" not in typ and "FLOAT16" not in typ:
            warnings.append("模型输入类型为 %s（期望 FP16）" % typ)
        return True, "", warnings

    def _fail(self, msg):
        with self._lock:
            self.state = "error"
            self.error = msg
        self._emit_sse({"type": "detect_error", "msg": msg})

    # ---------- 摄像头归一化（版本 3：恢复多路分时）----------
    @staticmethod
    def _norm_cams(cams):
        """保留所有合法路（去重、按 allowed_cams 顺序），红外不参与。

        NPU 单模型串行，多路在 _sched_loop 里分时轮询：每路实际帧率约等于
        DETECT_FPS / 路数。红外 dog-ipcam 不在允许列表里。空/全非法时回落默认路。
        """
        seq = cams if isinstance(cams, (list, tuple)) else [cams]
        # 保序去重，只留合法路
        seen = []
        for c in seq:
            if (c in config.DETECT_ALLOWED_CAMS and c in config.CAMERAS
                    and c not in seen):
                seen.append(c)
        if seen:
            return seen
        return [config.DETECT_DEFAULT_CAM
                if config.DETECT_DEFAULT_CAM in config.DETECT_ALLOWED_CAMS
                else config.DETECT_ALLOWED_CAMS[0]]

    # ---------- 抓帧：RTSP 旁路，常驻 ffmpeg 输出 MJPEG 管道 ----------
    def _rtsp_url(self, cam):
        info = config.CAMERAS.get(cam)
        stream = info["stream"] if info else cam
        # 前置分辨率档位：dogcam 实际拉 dogcam（直拉 1080p60）或
        # dogcam720（relay 重编码），逻辑路名 dogcam 不变。
        if cam == "dogcam":
            stream = relay.dogcam_stream()
        return "rtsp://%s:%d/%s" % (config.DETECT_RTSP_HOST, config.RTSP_PORT, stream)

    def _grab_loop(self, cam):
        """每路一个线程：ffmpeg 抽帧 -> 按 JPEG SOI/EOI 切出完整帧 -> 存最新帧。

        不走磁盘轮询，避免读写半张图；mediamtx 未就绪时自动重连。
        """
        slot = self._grabbers.get(cam)
        if not slot:
            return
        # 每路自带停止标志：configure() 改帧率/摄像头时只停本路，
        # 不影响调度线程与 C++ --serve 进程。
        my_stop = slot["stop"]
        while not my_stop.is_set():
            # 抓帧与推理节拍解耦：ffmpeg 持续输出「最新帧」，调度线程按自己的
            # 节拍取 slot["frame"]。抓帧只需略快于实际推理速率即可；
            # 原先取 2×目标帧率（最高 24fps × 4 路 = 96 次/秒 MJPEG 编码）
            # 会和 C++ 的 letterbox / 后处理抢 CPU，把 infer_ms 一起拖高。
            # 实测四路分时推理上限约 2~4fps/路，12fps 抓帧已把滞后压到 ~80ms。
            grab_fps = max(8, min(12, int(slot.get("fps") or self.cfg["fps"])))
            cmd = [
                "ffmpeg", "-hide_banner", "-loglevel", "error", "-nostdin",
                # RTSP 低延迟：不做输入缓冲，不等待长时间流探测
                "-fflags", "nobuffer", "-flags", "low_delay",
                "-analyzeduration", "0", "-probesize", "32768",
                "-rtsp_transport", "tcp", "-i", self._rtsp_url(cam),
                "-an", "-vf", "fps=%d" % grab_fps,
                "-c:v", "mjpeg", "-q:v", "6",
                "-f", "image2pipe", "-vcodec", "mjpeg", "pipe:1",
            ]
            try:
                p = subprocess.Popen(cmd, stdout=subprocess.PIPE,
                                    stderr=subprocess.DEVNULL, bufsize=0)
            except Exception as e:
                with self._lock:
                    s = self._grabbers.get(cam)
                    if s:
                        s["error"] = "ffmpeg 启动失败: %s" % e
                if my_stop.wait(2.0):
                    break
                continue
            with self._lock:
                if slot:
                    slot["proc"] = p
            buf = b""
            fd = p.stdout.fileno()
            while not my_stop.is_set():
                try:
                    chunk = os.read(fd, 65536)
                except Exception:
                    break
                if not chunk:
                    break
                buf += chunk
                while True:
                    s = buf.find(b"\xff\xd8")
                    if s < 0:
                        buf = b""
                        break
                    e = buf.find(b"\xff\xd9", s + 2)
                    if e < 0:
                        buf = buf[s:]
                        break
                    jpg = buf[s:e + 2]
                    buf = buf[e + 2:]
                    with self._lock:
                        if slot:
                            slot["frame"] = jpg
                            slot["ts"] = time.time()
            try:
                p.terminate()
                p.wait(timeout=2)
            except Exception:
                try:
                    p.kill()
                except Exception:
                    pass
            try:
                p.stdout.close()
            except Exception:
                pass
            if my_stop.wait(1.0):
                break

    def _start_grabbers(self, cams=None, fps=None):
        os.makedirs(FRAME_DIR, exist_ok=True)
        cams = list(cams or self.cfg["cams"])
        fps = max(1, min(config.DETECT_FPS_MAX, int(fps or self.cfg["fps"])))
        with self._lock:
            self._grabbers = {
                cam: {"proc": None, "thread": None, "frame": None, "ts": 0,
                      "error": "", "stop": threading.Event(), "fps": fps}
                for cam in cams
            }
            for cam, slot in self._grabbers.items():
                t = threading.Thread(target=self._grab_loop, args=(cam,),
                                     name="detect-grab-" + cam, daemon=True)
                slot["thread"] = t
                t.start()

    def _stop_grabbers(self):
        with self._lock:
            slots = list(self._grabbers.values())
            procs = [s["proc"] for s in slots if s.get("proc")]
            threads = [s["thread"] for s in slots if s.get("thread")]
        # 先置各自的停止标志，避免线程在 terminate 后又重连一个新 ffmpeg
        for s in slots:
            s["stop"].set()
        for p in procs:
            try:
                p.terminate()
            except Exception:
                pass
        for t in threads:
            if t is not threading.current_thread():
                t.join(timeout=2)
        with self._lock:
            self._grabbers = {}

    @staticmethod
    def _write_frame(path, jpg):
        tmp = path + ".tmp"
        with open(tmp, "wb") as f:
            f.write(jpg)
        os.replace(tmp, path)

    def _grab_once(self, cam):
        """「立即识别」用：抓一帧到文件（不依赖常驻抓帧线程）。"""
        os.makedirs(FRAME_DIR, exist_ok=True)
        path = os.path.join(FRAME_DIR, cam + "_once.jpg")
        cmd = [
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-nostdin", "-y",
            "-rtsp_transport", "tcp", "-i", self._rtsp_url(cam),
            "-frames:v", "1", "-q:v", "3", "-f", "image2", path,
        ]
        try:
            r = subprocess.run(cmd, stdout=subprocess.DEVNULL,
                               stderr=subprocess.DEVNULL, timeout=15)
        except Exception as e:
            return None, "抓帧失败: %s" % e
        if r.returncode != 0 or not os.path.isfile(path):
            return None, "抓帧失败（mediamtx 是否已启动？RTSP: %s）" % self._rtsp_url(cam)
        return path, ""

    # ---------- 调度：单线程串行推理，多路「同一 tick 一起取帧」----------
    def _sched_loop(self):
        # 上一轮「每路写帧 + 对所有模型 DETECT + 拿到全部响应」的墙钟耗时。
        # 推理本身已经占用了这一轮的时间，节拍里必须把它减掉；
        # 若再按「推理耗时」额外 sleep 一次，等于把耗时算了两遍。
        last_cost = 0.0
        first_tick = True
        while not self._stop_evt.is_set():
            # 任务模式：先检查是否超过识别时长（超时即结束并通知未命中）
            with self._lock:
                job = self.job
            if job and time.monotonic() - job["t_start"] >= job["duration"]:
                self._finish_job(found=False)
                return

            with self._lock:
                cams = list(self.cfg["cams"])
                fps = max(1, int(self.cfg["fps"]))
            if not cams:
                self._stop_evt.wait(0.3)
                continue
            # 补偿式节拍：目标间隔减去上一轮已花掉的时间，只 sleep 剩余部分。
            # 推理慢于目标节拍时 interval=0，直接连跑，不会积压请求。
            # 现在一轮要过**全部**相机（每 tick 一遍），所以目标间隔是 1/fps，
            # 而不是以前的 1/(fps*路数)（以前每 tick 只轮询一路）。
            # 第一轮不睡：抓帧线程先起、能拿到第一帧就立刻判，避免开头白等一个节拍
            interval = 0.0 if first_tick else max(0.0, 1.0 / fps - last_cost)
            first_tick = False
            if interval and self._stop_evt.wait(interval):
                break
            if self._stop_evt.is_set():
                break

            # 同一 tick 先把**所有**相机的最新帧取下来：每路抓帧线程独立跑
            # （8~12fps），帧龄最多 ~125ms。右前 / 右后这一轮拿到的是同一时刻
            # 的画面，不再像以前那样「这一 tick 只看右前、下一 tick 才看右后」
            # （2026-12-14 现场：两路证据帧差 0.7~3s，根因就是这个轮询）。
            snapshots = []
            now = time.time()
            with self._lock:
                for cam in cams:
                    slot = self._grabbers.get(cam)
                    jpg = slot["frame"] if slot else None
                    ts = slot["ts"] if slot else 0
                    if not jpg:
                        continue
                    # 断流 / 抓帧线程卡死：最后一帧不能反复当作当前画面推理
                    if ts and now - ts > FRAME_STALE_SECS:
                        continue
                    snapshots.append((cam, jpg, ts))
            if not snapshots:
                self._stop_evt.wait(0.1)   # 没帧时别空转烧 CPU
                continue

            # 标记视频 pre-roll：首包模型结果还没回来（本地首帧 / 云端 1~5s）之前，
            # 先把抓到的原始帧收进视频，否则视频开头会缺一截（2026-12-30 现场）。
            try:
                self._video_pre_roll(snapshots)
            except Exception as e:
                print("[detect] 标记视频预录失败（不影响识别）: %s" % e, flush=True)

            t0 = time.monotonic()
            for cam, jpg, ts in snapshots:
                if self._stop_evt.is_set():
                    break
                path = os.path.join(FRAME_DIR, cam + ".jpg")
                try:
                    self._write_frame(path, jpg)
                except Exception:
                    continue
                # 同一帧喂给**这个相机可用的**模型（并行）：一个航点配了几个
                # 「AI 识别」就同时识别几个；每个模型自己的 `cams`（路线动作
                # `aiCameras`）不包含这一路时就不跑它（右前一个模型 / 右后一个模型）。
                results = self._detect_all(path, cam=cam, frame_bytes=jpg, ts=ts)
                if not results:
                    continue
                for det, resp in results:
                    if not resp.get("ok"):
                        err = resp.get("error")
                        # 任务模式：推理中断也作为任务失败结束，通知前端
                        if job:
                            self._finish_job(found=False, error="推理中断: %s" % err)
                            return
                        self._fail("推理中断: %s" % err)
                        self.stop()
                        return
                osd_by_cam = {}
                first_boxes = None
                for det, resp in results:
                    # 云端结果带的是「请求那一帧」的相机 / 抓帧时刻 / 原始 JPEG；
                    # 本地模型沿用当前 tick 的（老板端没有 `_cam` 等字段）。
                    res_cam = resp.get("_cam") or cam
                    res_ts = resp.get("_ts") or ts or time.time()
                    res_jpg = resp.get("_jpg") or jpg
                    boxes, counts = self._emit(res_cam, det, resp, res_ts)
                    frame = resp.get("frame") or {}
                    bucket = osd_by_cam.setdefault(res_cam, {"boxes": [], "frame": {}})
                    bucket["boxes"].extend(boxes)
                    bucket["frame"] = bucket["frame"] or frame
                    if first_boxes is None:
                        first_boxes = (boxes, counts, resp)
                    # 航段数量核对（scope=leg + count）：每帧（含空帧 / 云端失败）都进
                    # 整段计数器 + 时间线 + 标记视频；云端失败只记错误，不当作「0 个」。
                    with self._lock:
                        plan_obj = self.plans.get(det["task"])
                    if plan_obj is not None:
                        if resp.get("cloud_error"):
                            self._plan_note_cloud_error(plan_obj, resp.get("cloud_error"))
                        elif plan_obj.get("leg_count") is not None:
                            self._leg_count_record(
                                plan_obj, res_cam, res_jpg, boxes, counts,
                                frame, res_ts, resp)
                    # 航点计划模式：命中即采样存证 + 按「检查目标数量」核对（每个模型
                    # 各有一份计划，见 `_plan_frame` 的 `task`）。`res_ts` = 抓帧时刻，
                    # 证据文件名用它（写盘时间不再冒充画面时刻）。
                    if boxes and det["task"] in self.plans:
                        self._plan_frame(res_cam, res_jpg, boxes, counts, frame,
                                         task=det["task"], ts=res_ts,
                                         judge_reason=resp.get("judge_reason") or "")
                # 板端 OSD 一次画完所有模型的框（`osd.update` 是整表替换，多模型必须合并）
                for osd_cam, bucket in osd_by_cam.items():
                    frame = bucket.get("frame") or {}
                    if bucket.get("boxes") or frame:
                        osd.update(osd_cam, bucket.get("boxes") or [],
                                   frame.get("w") or config.CAPTURE_WIDTH,
                                   frame.get("h") or config.CAPTURE_HEIGHT)

                # 任务模式：按路维护"连续命中"计数（同一路连续 N 帧命中才算找到，
                # 任一路未命中就清零该路计数），达标即结束并画框存证。
                # 任务模式（`/api/detect/job`）只跑一个模型（第一个），保持原行为。
                if job:
                    boxes, _counts, resp = first_boxes or ([], {}, {})
                    hit = bool(boxes)
                    with self._lock:
                        cur = 0 if not hit else self._job_hits.get(cam, 0) + 1
                        self._job_hits[cam] = cur
                        streak = int(job["streak"])
                    if hit:
                        self._emit_sse({"type": "job_progress", "job_id": job["id"],
                                        "cam": cam, "streak": cur, "need": streak,
                                        "boxes": len(boxes)})
                        if cur >= streak:
                            self._finish_job(found=True, cam=cam, boxes=boxes,
                                             jpg=jpg, frame=resp.get("frame") or {})
                            return
            # 用墙钟耗时（含 C++ 的 imread / letterbox / 后处理 / 行协议），
            # 而不是只覆盖 detect() 的 infer_ms，否则节拍会被低估。
            last_cost = max(0.0, time.monotonic() - t0)

    def _finish_job(self, found, cam=None, boxes=None, jpg=None, frame=None, error=None):
        """任务收尾：命中则画框存证，未命中/失败只写 result.json + SSE 通知，然后停推理。"""
        with self._lock:
            job = dict(self.job) if self.job else None
        if not job:
            return
        jid = job["id"]
        elapsed = round(time.monotonic() - job["t_start"], 3)
        ts = time.strftime("%Y-%m-%dT%H:%M:%S%z")
        found_count = len(boxes or []) if found else 0
        count_mode = job.get("check_type") == CHECK_COUNT
        expect = job.get("expect_count") if count_mode else None
        # 数量任务里「没找到」= 数量不一致（0 ≠ N），所以未命中也要判
        count_ok = None if expect is None else (found_count == expect)
        # 存证目录：带计划 id 时落到 detect_jobs/<plan_id>/pt<下标>/（与航点窗口一致），
        # 否则仍用 detect_jobs/<job_id>/。
        out_dir = evidence.target_dir(job.get("plan_id"), job.get("point_index"), jid)
        result = {
            "job_id": jid,
            "plan_id": job.get("plan_id"),
            "point_index": job.get("point_index"),
            "check_type": job.get("check_type"),
            "found": bool(found),
            "task": job.get("task"),
            "labels": job.get("labels"),
            "cams": job.get("cams"),
            "conf": job.get("conf"),
            "duration": job["duration"],
            "streak": job["streak"],
            "elapsed_s": elapsed,
            "finished_at": ts,
            "found_cam": cam if found else None,
            "found_cam_title": config.CAMERAS.get(cam, {}).get("title") if found else None,
            "boxes": boxes if found else [],
            "counts": dict(_count_by_label(boxes or [])) if found else {},
            "found_count": found_count,
            "expect_count": expect,
            "count_ok": count_ok,
            "count_alert": count_ok is False,
        }
        result["dir"] = out_dir
        evidence_path = None
        evidence_drawn = False
        if found and cam and jpg:
            fname = "%s_%s.jpg" % (cam, evidence._safe_job_id(jid))
            out = os.path.join(out_dir, fname)
            try:
                evidence_drawn = bool(evidence.save_frame(
                    jpg, boxes,
                    (frame.get("w") or config.CAPTURE_WIDTH) if frame else config.CAPTURE_WIDTH,
                    (frame.get("h") or config.CAPTURE_HEIGHT) if frame else config.CAPTURE_HEIGHT,
                    out))
                evidence_path = out
                if not evidence_drawn:
                    result["evidence_error"] = "画框失败，已退回原图"
            except Exception as e:
                result["evidence_error"] = "画框存证失败: %s" % e
        result["evidence"] = evidence_path
        result["evidence_drawn"] = bool(evidence_drawn)
        if error:
            result["error"] = error
        try:
            evidence.write_json(out_dir, result)
            # 按次留档：`result.json` 只保留「最新一份」，同一个航点每跑一轮都会被覆盖，
            # 现场想回看历史结论就只能靠这些按完成时间命名的副本（图片本来就是一图一次）。
            evidence.write_json(
                out_dir, result, "result_%s.json" % time.strftime("%Y%m%d_%H%M%S"))
        except Exception as e:
            self._emit_sse({"type": "job_error", "job_id": jid,
                            "msg": "写 result.json 失败: %s" % e})
        # 先清任务再 stop，避免 stop() 的 detect_clear 混淆任务状态
        with self._lock:
            self.job = None
            self._job_hits = {}
        self._emit_sse({
            "type": "job_done", "job_id": jid, "found": bool(found),
            "cam": cam, "cam_title": result["found_cam_title"],
            "plan_id": result["plan_id"], "point_index": result["point_index"],
            "check_type": result["check_type"],
            "found_count": found_count, "expect_count": expect,
            "count_ok": count_ok, "count_alert": result["count_alert"],
            "evidence": evidence_path, "elapsed_s": elapsed,
            "result_json": os.path.join(out_dir, "result.json"),
            "error": error,
        })
        # 任务结束后停止本轮推理（复用 stop，会关抓帧/OSD/推理进程并清空画面）
        self.stop()

    # ---------- 版本 4：航点计划模式（plan_id + 检查目标数量）----------
    def set_plan(self, plan_id=None, point_index=None, expect_count=None,
                 check_type=None, media_dir=None, save_frames=None,
                 capture_enabled=None, models=None, scope=None,
                 leg_alert_interval=None, leg_min_box_ratio=None,
                 leg_near_zone=None, leg_near_fraction=None,
                 leg_box_ratio_enabled=None, leg_max_box_ratio=None):
        """登记航点计划（运行中也能调，不必重启识别）。

        `check_type` 两类任务：

        - `exist`（检测是否存在）：命中即存证；`expect_count` 不参与判定；
        - `count`（检测数量是否正确）：命中存证后把同类目标数与 `expect_count` 比对，
          不一致就发 `plan_hit.count_alert`；窗口结束仍未命中也算不一致（0 ≠ N），
          发 `plan_miss`。

        `models`（新）：一个航点配了几个「AI 识别」模型就传几个，每个模型各有一份
        计划（自己的 `check_type` / `expect_count` / 采样 / 未检出结论）；不传就按
        当前在跑的模型列表（`cfg["models"]`）各建一份。

        换计划/清计划时会把上一个还在采样的命中先收尾（不丢证据）。
        """
        plan = self._plan_set(plan_id, point_index, expect_count, check_type,
                              media_dir=media_dir, save_frames=save_frames,
                              capture_enabled=capture_enabled, models=models,
                              scope=scope, leg_alert_interval=leg_alert_interval,
                              leg_min_box_ratio=leg_min_box_ratio,
                              leg_near_zone=leg_near_zone,
                              leg_near_fraction=leg_near_fraction,
                              leg_box_ratio_enabled=leg_box_ratio_enabled,
                              leg_max_box_ratio=leg_max_box_ratio)
        if not plan:
            return {"ok": True, "plan": None}
        plans = list(self.plans.values())
        return {"ok": True, "plan": {
            "plan_id": plan["id"],
            "point_index": plan["point_index"],
            "check_type": plan["check_type"],
            "expect_count": plan["expect_count"],
            "dir": evidence.plan_dir(plan["id"], plan["point_index"]),
            # 媒体归档目录（中台「同步媒体」按它扫描回传）
            "media_dir": evidence.media_plan_dir(
                plan["id"], plan["point_index"], root=plan["media_dir"]),
            "save_frames": plan["save_frames"],
            "capture_enabled": plan["capture_enabled"],
            # 多模型：每个模型一份计划（各自的检查数量 / 结论）
            "models": [{
                "task": p["task"],
                "check_type": p["check_type"],
                "expect_count": p["expect_count"],
            } for p in plans],
        }}

    def clear_plan(self):
        """清掉航点计划（窗口结束但识别继续跑时用，避免后续命中写错目录）。"""
        with self._lock:
            prev = self.plan
        self._plan_set(None)
        return {"ok": True, "cleared": prev["id"] if prev else None}

    def _plan_set(self, plan_id=None, point_index=None, expect_count=None,
                  check_type=None, media_dir=None, save_frames=None,
                  capture_enabled=None, models=None, scope=None,
                  leg_alert_interval=None, leg_min_box_ratio=None,
                  leg_near_zone=None, leg_near_fraction=None,
                  leg_box_ratio_enabled=None, leg_max_box_ratio=None):
        pid = "" if plan_id is None else str(plan_id).strip()
        if not pid:
            self._plan_flush("计划结束")
            with self._lock:
                self.plans = {}
                self.plan = None
            return None
        # 换计划前先把上一个还在采样的命中收尾（证据不丢）
        self._plan_flush("计划切换")
        media_root = _media_root(media_dir)
        frames = _save_frames(save_frames)
        capture = _capture_enabled(capture_enabled)
        plan_scope = _norm_scope(scope)
        leg_interval = _leg_interval(leg_alert_interval)
        leg_ratio = _leg_min_ratio(leg_min_box_ratio)
        leg_zone = _leg_near_zone(leg_near_zone)
        leg_fraction = _leg_near_fraction(leg_near_fraction)
        leg_ratio_on = _leg_box_ratio_enabled(leg_box_ratio_enabled)
        leg_max_ratio = _leg_max_box_ratio(leg_max_box_ratio)
        # 一个模型一份计划；不传 `models` 就按当前在跑的模型列表（单模型时就是它自己）。
        # 每个模型自己的 `check_type` / `expect_count` 优先，缺了才用整点的参数兜底。
        specs = [m for m in (models or []) if isinstance(m, dict)] or self._model_specs()
        plans = {}
        for spec in specs:
            task = str(spec.get("task") or "").strip()
            if not task or task in plans:
                continue
            expect = _as_int(_spec_value(spec, "expect_count", "expectCount", expect_count))
            if expect is not None:
                expect = max(1, min(999, expect))
            # 没传 check_type 时用旧调用口径推断：给了数量就是数量任务
            mode = _norm_check_type(
                _spec_value(spec, "check_type", "checkType", check_type), expect)
            if mode != CHECK_COUNT:
                # 存在性任务：即使误传了数量也不报数量告警
                expect = None
            count_missing = mode == CHECK_COUNT and expect is None
            if count_missing:
                print("[detect] 计划 %s 的模型 %s 是数量任务但没填检查目标数量，按存在性判定"
                      % (pid[:80], task), flush=True)
            # 航段策略（近距方位 / 采集间隔）：同一段可以同时跑多个模型，每个动作
            # 可以配自己的；`models[*]` 没带才用窗口级那份（老平台 / 单模型）。
            spec_interval = _spec_value(spec, "leg_alert_interval", "legAlertInterval", None)
            spec_ratio = _spec_value(spec, "leg_min_box_ratio", "legMinBoxRatio", None)
            spec_zone = _spec_value(spec, "leg_near_zone", "legNearZone", None)
            spec_fraction = _spec_value(
                spec, "leg_near_fraction", "legNearFraction", None)
            spec_ratio_on = _spec_value(
                spec, "leg_box_ratio_enabled", "legBoxRatioEnabled", None)
            spec_max_ratio = _spec_value(
                spec, "leg_max_box_ratio", "legMaxBoxRatio", None)
            item_interval = leg_interval if spec_interval is None else _leg_interval(spec_interval)
            item_ratio = leg_ratio if spec_ratio is None else _leg_min_ratio(spec_ratio)
            item_max_ratio = (leg_max_ratio if spec_max_ratio is None
                              else _leg_max_box_ratio(spec_max_ratio))
            if item_ratio > item_max_ratio:
                item_ratio, item_max_ratio = item_max_ratio, item_ratio
            item_ratio_on = (leg_ratio_on if spec_ratio_on is None
                             else _leg_box_ratio_enabled(spec_ratio_on))
            item_zone = leg_zone if spec_zone is None else _leg_near_zone(spec_zone)
            item_fraction = (leg_fraction if spec_fraction is None
                             else _leg_near_fraction(spec_fraction))
            plans[task] = {
                "id": pid[:80],
                "task": task,
                "engine": str(spec.get("engine") or "local"),
                "labels": spec.get("labels"),
                "conf": spec.get("conf"),
                "label_notes": dict(spec.get("label_notes") or {}),
                # 这个模型自己的识别相机（空 = 不限路）；只供状态 / 排查看，
                # 真正的过滤在 `_detect_all`（按 `slot["cams"]`）。
                "cams": list(spec.get("cams") or []),
                "point_index": _as_int(point_index),
                "check_type": mode,
                "expect_count": expect,
                "count_missing": count_missing,
                # 媒体归档目录与固定帧数：中台参数配置随 ai_start 下发
                # （客户端转成 media_dir / save_frames），缺省用板端 config 兜底。
                "media_dir": media_root,
                "save_frames": frames,
                # 到点自动采集总开关（中台 `media_capture_enabled`，默认关）：关时
                # 只写 detect_jobs 告警证据图，不攒媒体归档（训练数据）。
                "capture_enabled": capture,
                # 航段窗口的证据更新策略（同客户端 HitTracker：所选方位 1/3 近距 + 采集间隔）
                "scope": plan_scope,
                "leg_alert_interval": item_interval,
                "leg_box_ratio_enabled": item_ratio_on,
                "leg_min_box_ratio": item_ratio,
                "leg_max_box_ratio": item_max_ratio,
                "leg_near_zone": item_zone,
                "leg_near_fraction": item_fraction,
                "leg_evidence_state": {},
                "sampling": None,
                "done": False,
                # 已经有「自己那份证据图」的类别：`plan_hit` 整帧图上画着的（`best_counts`）
                # 与 `labels/` 里已经写过的。其余类别由 `_track_label_evidence` 各自补一张。
                "evidence_labels": set(),
                # 本窗口已经按类别采样过的（成功与否都算）：一个类别只写一次，见
                # `_track_label_evidence`
                "labels_tracked": set(),
                # 类别 → `labels/<类别>_<时间戳>.jpg`：随每帧 `detect` 事件的
                # `evidence_by_label` 下发，客户端按类别取图（多模型时 key 带 task 前缀）
                "evidence_paths": {},
                # 云端调用失败（所有计划都记，不只数量任务）：收口不能把「没调成功」
                # 当成「没找到 / 未检出」。
                "cloud_failed": False,
                "cloud_error": "",
                "t_start": time.monotonic(),
            }
            if mode == CHECK_COUNT and plan_scope == "leg":
                # 航段数量核对：整段持续累计（不早结算）+ 带框标记视频
                lc_state = {
                    "counter": leg_count.LegCounter(
                        mode=getattr(config, "DETECT_LEG_COUNT_MODE", "unique"),
                        min_iou=getattr(config, "DETECT_LEG_TRACK_MIN_IOU", 0.25),
                        max_dist=getattr(config, "DETECT_LEG_TRACK_MAX_DIST", 0.18),
                        max_gap=getattr(config, "DETECT_LEG_TRACK_MAX_GAP_SECS", 8.0),
                        dedup_iou=getattr(config, "DASHSCOPE_DEDUP_IOU", 0.7),
                        dedup_ratio=getattr(config, "DASHSCOPE_DEDUP_AREA_RATIO", 0.6),
                        same_cam=getattr(config, "DETECT_LEG_TRACK_SAME_CAM", True),
                        velocity=getattr(config, "DETECT_LEG_TRACK_VELOCITY", True),
                        min_hits=getattr(config, "DETECT_LEG_TRACK_MIN_HITS", 1),
                        max_speed=getattr(config, "DETECT_LEG_TRACK_MAX_SPEED", 1.5),
                        predict_max_gap=getattr(
                            config, "DETECT_LEG_TRACK_PREDICT_MAX_GAP_SECS", 3.0),
                    ),
                    "video": None,
                    "timeline_path": None,
                    "timeline_lock": threading.Lock(),
                    "seen": set(),
                    "cloud_failed": False,
                    "cloud_error": "",
                    "started_at": time.time(),
                    "video_spawned": False,
                }
                if bool(getattr(config, "DETECT_LEG_VIDEO_ENABLED", True)):
                    try:
                        lc_state["video"] = ai_video.LegVideoJob(
                            plan_id=plans[task]["id"],
                            point_index=plans[task].get("point_index"),
                            task=task)
                    except Exception as e:
                        print("[detect] 航段标记视频初始化失败（不影响识别）: %s" % e,
                              flush=True)
                plans[task]["leg_count"] = lc_state
        with self._lock:
            self.plans = plans
            self.plan = next(iter(plans.values()), None)
        return self.plan

    # ---------- 航段数量核对（scope=leg + check_type=count）----------
    def _plan_note_cloud_error(self, plan, error):
        """云端调用失败记到计划（存在性 / 数量都记）：收口不能把“没调成功”当成“没找到”。"""
        if not plan:
            return
        msg = str(error or "").strip()
        with self._lock:
            plan["cloud_failed"] = True
            if msg and not plan.get("cloud_error"):
                plan["cloud_error"] = msg
            lc = plan.get("leg_count")
            if lc is not None:
                lc["cloud_failed"] = True
                if msg and not lc.get("cloud_error"):
                    lc["cloud_error"] = msg

    def _leg_count_log_error(self, plan, error):
        """兼容旧调用名：云端失败现在所有计划都记（见 `_plan_note_cloud_error`）。"""
        self._plan_note_cloud_error(plan, error)

    def _video_pre_roll(self, snapshots):
        """识别刚开窗、第一次模型判定还没返回时先把原始帧录进标记视频。

        每个模型一份计划（各自 `cams`）；`LegVideoJob.add_frame(..., pre_roll=True)`
        在模型结果回来后会按同一时间戳原地合并框 / 计数，不重复占帧。第一次判定
        一到（`job.judged=True`）就停，之后仍按模型判过的帧抽帧（空帧照旧降密）。
        """
        with self._lock:
            plans = list(self.plans.values())
        if not plans:
            return
        for plan in plans:
            lc = plan.get("leg_count")
            if not lc:
                continue
            job = lc.get("video")
            if job is None or getattr(job, "judged", False):
                continue
            plan_cams = plan.get("cams") or []
            for cam, jpg, ts in snapshots:
                if plan_cams and cam not in plan_cams:
                    continue
                try:
                    job.add_frame(ts, cam, jpg, [], pre_roll=True)
                except Exception as e:
                    print("[detect] 标记视频预录收帧失败（不影响识别）: %s" % e,
                          flush=True)

    def _leg_count_record(self, plan, cam, jpg, boxes, counts, frame, ts, resp=None):
        """把一帧模型判定结果喂给航段计数器 + 时间线 JSONL + 标记视频（失败不影响识别）。"""
        lc = plan.get("leg_count")
        if lc is None:
            return
        try:
            key = (str(cam or ""), round(float(ts or 0.0), 3))
        except (TypeError, ValueError):
            key = None
        with self._lock:
            seen = lc.setdefault("seen", set())
            if key is not None:
                if key in seen:
                    return
                seen.add(key)
            counter = lc.get("counter")
        if counter is None:
            return
        try:
            result = counter.add_frame(
                ts, cam, boxes, frame=frame,
                batch=(resp or {}).get("_batch"))
        except Exception as e:
            print("[detect] 航段计数失败（不影响识别）: %s" % e, flush=True)
            return
        try:
            tlock = lc.get("timeline_lock")
            if tlock is None:
                tlock = threading.Lock()
                lc["timeline_lock"] = tlock
            with tlock:
                path = lc.get("timeline_path")
                if not path:
                    stamp = int(float(lc.get("started_at") or time.time()))
                    path = os.path.join(
                        evidence.plan_dir(plan.get("id"), plan.get("point_index")),
                        "ai_timeline_%d.jsonl" % stamp)
                    lc["timeline_path"] = path
                os.makedirs(os.path.dirname(path) or ".", exist_ok=True)
                line = {
                    "ts": ts, "cam": cam, "task": plan.get("task"),
                    "total": result.get("total"),
                    "counts": result.get("counts"),
                    "boxes": _compact_timeline_boxes(result.get("boxes")),
                    "batch": (resp or {}).get("_batch"),
                }
                with open(path, "a", encoding="utf-8") as handle:
                    handle.write(json.dumps(line, ensure_ascii=False) + "\n")
        except Exception as e:
            print("[detect] 航段时间线写入失败（不影响识别）: %s" % e, flush=True)
        job = lc.get("video")
        if job is not None and jpg:
            try:
                job.add_frame(ts, cam, jpg, result.get("boxes") or [],
                              frame=frame, counts=result.get("counts"),
                              cumulative=result.get("unique_total"),
                              judged=True)
            except Exception as e:
                print("[detect] 航段标记视频收帧失败（不影响识别）: %s" % e, flush=True)

    def _spawn_leg_video(self, plan, extra):
        """后台线程拼「带框标记视频」；先 prepare 出路径让 plan_hit / result.json 能引用。"""
        lc = plan.get("leg_count")
        if lc is None:
            return None
        with self._lock:
            if lc.get("video_spawned"):
                return lc.get("video_path")
            job = lc.get("video")
        if job is None:
            return None
        try:
            if job.frame_count() <= 0:
                return None
            path = job.prepare()
        except Exception as e:
            print("[detect] 航段标记视频路径准备失败（不影响结论）: %s" % e, flush=True)
            return None
        with self._lock:
            lc["video_spawned"] = True
            lc["video_path"] = path
        try:
            threading.Thread(target=job.finish, args=(dict(extra or {}),),
                             name="ai-video-%s" % (plan.get("task") or ""),
                             daemon=True).start()
        except Exception as e:
            print("[detect] 航段标记视频线程启动失败（不影响结论）: %s" % e, flush=True)
            with self._lock:
                lc["video_spawned"] = False
                lc["video_path"] = None
            return None
        return path

    def _drain_cloud_plans(self):
        """窗口收口前把云端 worker 已完成但未被调度 tick 取走的结果也算进来。"""
        if getattr(self, "_in_drain_cloud", False):
            return
        self._in_drain_cloud = True
        try:
            with self._lock:
                slots = [s for s in self._procs
                         if (s.get("engine") or "local") == "cloud" and s.get("cloud")]
            for slot in slots:
                while True:
                    item = self._cloud_take(slot)
                    if not item:
                        break
                    resp, res_cam, res_ts, res_jpg = item
                    resp = dict(resp)
                    resp["_cam"] = res_cam
                    resp["_ts"] = res_ts
                    resp["_jpg"] = res_jpg
                    task = slot.get("task") or ""
                    with self._lock:
                        plan = self.plans.get(task)
                    if resp.get("cloud_error"):
                        if plan is not None:
                            self._plan_note_cloud_error(plan, resp.get("cloud_error"))
                        # 云端失败也要发一条 detect 事件（带 cloud_error）：以前这里直接
                        # continue，存在性窗口只看到「未检出」，分不清是没目标还是没调通。
                        try:
                            self._emit(res_cam, slot, resp, res_ts)
                        except Exception as e:
                            print("[detect] 收口上报云端失败事件失败: %s" % e, flush=True)
                        continue
                    try:
                        boxes, counts = self._emit(res_cam, slot, resp, res_ts)
                    except Exception as e:
                        print("[detect] 收口清云端结果失败: %s" % e, flush=True)
                        continue
                    if plan is not None and plan.get("leg_count") is not None:
                        self._leg_count_record(
                            plan, res_cam, res_jpg, boxes, counts,
                            resp.get("frame") or {}, res_ts, resp)
                    if boxes and plan is not None:
                        try:
                            self._plan_frame(
                                res_cam, res_jpg, boxes, counts,
                                resp.get("frame") or {}, task=task, ts=res_ts,
                                judge_reason=resp.get("judge_reason") or "")
                        except Exception as e:
                            print("[detect] 收口处理计划命中失败: %s" % e, flush=True)
        finally:
            self._in_drain_cloud = False

    def _evidence_key(self, plan, label):
        """证据图在 `evidence_by_label` / 文件名里的键。

        多模型时同名类别（`trash_bin` 在好几个模型里都有）必须分开，键与文件名都带
        `<task>|` / `<task>__` 前缀；单模型保持原样（老板端按裸类别名取图）。
        """
        with self._lock:
            multi = len(self.plans) > 1
        if not multi:
            return label
        return "%s|%s" % (plan.get("task") or "", label)

    @staticmethod
    def _evidence_file_prefix(task):
        return _safe_label(task) + "__"

    def _plan_frame(self, cam, jpg, boxes, counts, frame, task=None, ts=None,
                    judge_reason=""):
        """计划模式的一帧命中：按类别收证据图 + 采样 `DETECT_PLAN_COUNT_SAMPLE` 帧出结论。

        为什么采样：数量核对只看一帧时，遮挡 / 运动模糊少画一个框就会误报
        「数量不一致」。这里连采几帧，取检出数量最大的那一帧作为结论（存证图也用
        那一帧），单帧少框不会影响结论。

        **多路是同一 tick 一起喂进来的**（`_sched_loop` 每轮取所有相机的当前帧）：
        采样不再锁「第一个命中的那一路」（2026-12-14 现场：右前先命中就把同 tick
        右后的框全丢掉，数量只看了一路）；任何一路的命中都能推进同一个采样，
        结论帧 / `found_cam` 跟着 `best_cam` 走，文件名用帧的 `ts`（不是写盘时间）。

        按类别收证据图**不受「结论已经写完」限制**（见 `_track_label_evidence`）：
        航段窗口里第二类命中往往比第一类晚几十秒甚至几分钟，那时 `plan["done"]`
        早就为真了，不能因此让它去用前一类那张图。
        """
        total = len(boxes)
        final = None
        label_items = []
        with self._lock:
            # 多模型：一帧只归给产出它的那个模型（`task`）；单模型 / 老调用方不传就用主计划
            plan = (self.plans.get(task) if task else None) or self.plan
            if plan is None:
                return
            save_frames = max(1, min(10, int(plan.get("save_frames") or
                                              config.DETECT_PLAN_SAVE_FRAMES)))
            # 采样帧数取「数量核对需要的帧数」与「媒体归档要留的帧数」的较大者：
            # 存 3 帧就不能只采 1 帧，否则媒体资源里永远只有一张图。
            need = max(1, int(config.DETECT_PLAN_COUNT_SAMPLE), save_frames)
            record = {
                "jpg": jpg,
                "boxes": boxes,
                "counts": dict(counts or {}),
                "total": total,
                "frame": dict(frame or {}),
                # 帧的相机 + 抓帧时刻：多路混在一个采样里后，结论图 / 媒体归档
                # 都要按「这一帧是哪一路、什么时候」落盘（不再统一用 st["cam"]）。
                "cam": cam,
                "ts": ts,
                # 云端顶层总结（一句话覆盖本帧所有检出；本地引擎为空）
                "judge_reason": str(judge_reason or "").strip(),
            }
            label_items = _track_label_evidence(plan, record)
            if plan.get("leg_count") is not None:
                # 航段数量：**整段持续采样**，不在这里 done / 不发 plan_hit；
                # 结论统一等到窗口收口 `_plan_flush` 用 LegCounter.snapshot() 算。
                st = plan["sampling"]
                if st is None:
                    st = {
                        "cam": cam,
                        "left": 0,
                        "frames": [record],
                        "best_total": total,
                        "best_counts": dict(counts or {}),
                        "best_boxes": boxes,
                        "best_jpg": jpg,
                        "best_frame": dict(frame or {}),
                        "best_cam": cam,
                        "best_ts": ts,
                        "best_judge_reason": record.get("judge_reason") or "",
                        "best_by_label": {},
                    }
                    plan["sampling"] = st
                    _track_label_best(st, cam, record)
                else:
                    st["frames"].append(record)
                    del st["frames"][:-save_frames]
                    _track_label_best(st, cam, record)
                    if total >= st["best_total"]:
                        st.update(best_total=total, best_counts=dict(counts or {}),
                                  best_boxes=boxes, best_jpg=jpg,
                                  best_frame=dict(frame or {}),
                                  best_cam=cam, best_ts=ts,
                                  best_judge_reason=record.get("judge_reason") or "")
            elif not plan["done"]:
                st = plan["sampling"]
                if st is None:
                    st = {
                        "cam": cam,
                        "left": need - 1,
                        # 云端数量任务的中位数样本池（不受媒体归档 save_frames 截断影响）
                        "sample_totals": [(total, record)] if self._use_median_count(plan) else [],
                        # 本次窗口内看到的命中帧（最多 save_frames 张），媒体归档用
                        "frames": [record],
                        "best_total": total,
                        "best_counts": dict(counts or {}),
                        "best_boxes": boxes,
                        "best_jpg": jpg,
                        "best_frame": dict(frame or {}),
                        # 结论帧自己的相机 / 抓帧时刻（可能是后一路的命中帧）
                        "best_cam": cam,
                        "best_ts": ts,
                        "best_judge_reason": record.get("judge_reason") or "",
                        # 每个类别自己那帧（框数最多的一帧）：证据图按类别各出一份，见
                        # `_track_label_best` / `_plan_write_labels`
                        "best_by_label": {},
                    }
                    plan["sampling"] = st
                    _track_label_best(st, cam, record)
                else:
                    # 多路（右前 / 右后）在同一 tick 一起命中：都算进同一个采样，
                    # 不因为相机换了就丢掉（以前数量结论只看先命中的那一路）。
                    st["frames"].append(record)
                    del st["frames"][:-save_frames]
                    _track_label_best(st, cam, record)
                    if self._use_median_count(plan):
                        st.setdefault("sample_totals", []).append((total, record))
                        self._pick_median_sample(st)
                    elif total >= st["best_total"]:
                        st.update(best_total=total, best_counts=dict(counts or {}),
                                  best_boxes=boxes, best_jpg=jpg,
                                  best_frame=dict(frame or {}),
                                  best_cam=cam, best_ts=ts,
                                  best_judge_reason=record.get("judge_reason") or "")
                    st["left"] -= 1
                if st is not None and st["left"] <= 0:
                    plan["sampling"] = None
                    plan["done"] = True
                    final = (plan, st)
        if final:
            self._plan_write(final[0], final[1], "命中目标")
        wrote_label = False
        for label, item in label_items:
            # 整帧图（`plan_hit.counts`）/ `labels/` 里已经写过的那一类不再重复写：
            # 单类别窗口的整帧图就是它自己那张，不必多跑一次 ffmpeg。
            # 航段窗口的后续近距离命中（`leg_repeat`）要写新图，不能跳过。
            if (label in (plan.get("evidence_labels") or ())
                    and not item.get("leg_repeat")):
                continue
            if self._plan_write_label(plan, label, item):
                wrote_label = True
        if wrote_label:
            self._emit_evidence_update(plan)

    def _emit_evidence_update(self, plan):
        """刚写完按类别证据图，补一条轻量 SSE 事件把路径推给客户端。

        主 `detect` 事件先由 `_emit` 发出（那时 `labels/` 还没写完、`evidence_by_label`
        是空的），紧接着 `_plan_frame` 才落盘。不补这一条的话客户端拿不到路径：
        本地引擎还能等 `plan_hit`（3 帧），云端引擎一帧 8~15s，客户端 8s 兜底只能
        先发裸卡片，下一帧再把图逐张 `ai_evidence` 补进群 —— 群里就成了
        「卡片一堆、图片一堆」（2026-12-21 AL-2704~2707 现场）。

        带 `task`，多模型并行时各条 SSE 流按它只认自己的事件（同 `detect`）。
        """
        with self._lock:
            paths = dict(plan.get("evidence_paths") or {})
        if not paths:
            return
        self._emit_sse({
            "type": "evidence_update",
            "task": plan.get("task"),
            "plan_id": plan.get("id"),
            "point_index": plan.get("point_index"),
            "evidence_by_label": paths,
        })

    def _plan_flush(self, reason="窗口结束"):
        """把采样中的命中收尾；没命中也要收尾（未命中同样写 result.json）。

        多模型时会**逐个模型**收尾：每个模型各写自己的 `result.json` 结论 / `plan_hit`
        / `plan_miss`（各自的检查数量），客户端按 `task` 归到对应航点动作上。
        """
        finals = []
        misses = []
        # 先把云端 worker 已完成但未被调度 tick 取走的结果算进计划（不过期丢帧）
        try:
            self._drain_cloud_plans()
        except Exception as e:
            print("[detect] 收口清云端结果失败（不影响结论）: %s" % e, flush=True)
        with self._lock:
            plans = list(self.plans.values()) or ([self.plan] if self.plan else [])
            for plan in plans:
                if not plan or plan.get("done"):
                    continue
                st = plan.get("sampling")
                plan["sampling"] = None
                plan["done"] = True
                if st:
                    finals.append((plan, st))
                else:
                    misses.append(plan)
        for plan, st in finals:
            self._plan_write(plan, st, reason)
        for plan in misses:
            self._plan_miss(plan, reason)

    def _plan_write_media(self, plan, st, result):
        """把本轮命中帧写进媒体归档目录（中台「同步媒体」取图）。

        固定保存 `save_frames` 帧（取采样窗口里看到的命中帧，按检出数量降序，
        第一张就是结论帧），**一律存原始帧、不画框**：媒体归档是中台「媒体资源」
        里的训练数据，叠加层（框 + 文字）会污染标注；画框的那份留在
        `detect_jobs/<plan>/pt<n>/` 当告警证据（`evidence.save_frame`）。

        采集总开关（中台 `media_capture_enabled`）关着时直接跳过：告警证据图与
        数量核对不受影响，只是不攒训练数据。

        返回 `(媒体航点目录, 文件名列表)`；一张都没写成时目录视为不存在。
        """
        if not plan.get("capture_enabled", True):
            return None, []
        frames = list(st.get("frames") or [])
        if not frames:
            return None, []
        root = plan.get("media_dir") or config.MEDIA_DATA_DIR
        out_dir = evidence.media_plan_dir(plan["id"], plan.get("point_index"), root=root)
        limit = max(1, min(10, int(plan.get("save_frames") or
                                  config.DETECT_PLAN_SAVE_FRAMES)))
        # 结论帧（检出数最大）排最前：观看端第一张就是检出最全的那帧
        frames.sort(key=lambda item: int(item.get("total") or 0), reverse=True)
        frames = frames[:limit]
        # 多模型同时写同一个 `pt<n>/`：文件名必须带模型前缀，否则同一秒互相覆盖
        prefix = ""
        with self._lock:
            if len(self.plans) > 1:
                prefix = self._evidence_file_prefix(plan.get("task") or "")
        written = []
        for seq, item in enumerate(frames, start=1):
            jpg = item.get("jpg") or b""
            if not jpg:
                continue
            # 每一帧记自己的相机 / 抓帧时刻（多路混采后 `st["cam"]` 不再代表所有帧）
            cam = item.get("cam") or st.get("cam") or "cam"
            name = "%s%s_%02d_%s.jpg" % (prefix, cam, seq, _evidence_stamp(item.get("ts")))
            out = os.path.join(out_dir, name)
            try:
                evidence.save_raw(jpg, out)
                written.append(name)
            except Exception as e:
                print("[detect] 媒体归档写图失败 %s: %s" % (out, e), flush=True)
        if not written:
            return None, []
        try:
            evidence.write_json(
                out_dir,
                dict(result, media_dir=out_dir, media_frames=written,
                     type="plan_media"))
        except Exception as e:
            print("[detect] 媒体归档 result.json 写入失败: %s" % e, flush=True)
        return out_dir, written

    @staticmethod
    def _use_median_count(plan):
        """云端纯大模型（engine=cloud）的数量任务用多帧中位数计数，防单帧幻觉多框。

        本地 / hybrid（本地先筛）仍用原有「取最多的一帧」，避免漏框导致数量偏少。
        可用 `DETECT_CLOUD_COUNT_AGG=max` 退回老口径。
        """
        mode = str(getattr(config, "DETECT_CLOUD_COUNT_AGG", "median") or "median").lower()
        if mode != "median" or plan.get("check_type") != CHECK_COUNT:
            return False
        return (plan.get("engine") or "local") == "cloud"

    @staticmethod
    def _pick_median_sample(st):
        """从 sample_totals 里挑「总框数最接近中位数」的那一帧作为结论（并列取较早帧）。"""
        pool = st.get("sample_totals") or []
        if not pool:
            return
        ordered = sorted(t for t, _rec in pool)
        median = ordered[len(ordered) // 2]
        _total, rec = min(pool, key=lambda pair: (abs(pair[0] - median), pair[0]))
        st.update(best_total=int(rec["total"]), best_counts=dict(rec["counts"]),
                  best_boxes=rec["boxes"], best_jpg=rec["jpg"],
                  best_frame=dict(rec["frame"]), best_cam=rec["cam"],
                  best_ts=rec["ts"],
                  best_judge_reason=rec.get("judge_reason") or "")

    def _plan_miss(self, plan, reason):
        """窗口结束仍未命中：写 found:false 的结果；数量任务另发 `plan_miss`。

        数量任务（检测数量是否正确）里「一个都没找到」等于数量不一致（0 ≠ N），
        所以 `plan_miss` 带 `count_alert=true`，由调用方决定要不要转成告警
        （窗口被任务结束/新航点提前打断时不该算账，那是调用方判断的事）。
        """
        expect = plan.get("expect_count")
        count_mode = plan.get("check_type") == CHECK_COUNT
        lc = plan.get("leg_count")
        leg_snapshot = None
        if lc is not None and count_mode:
            counter = lc.get("counter")
            if counter is not None:
                try:
                    leg_snapshot = counter.snapshot()
                except Exception:
                    leg_snapshot = None
        cloud_failed = bool(plan.get("cloud_failed") or (lc or {}).get("cloud_failed"))
        # 云端调用失败导致无命中：不能当「数量 0」报数量不一致，也不能只报「未检出」
        # （直接模式靠这个字段拦截；客户端代调还看 ai_end.cloudError，两边都堵）。
        warned = bool(count_mode and expect is not None and not cloud_failed)
        out_dir = evidence.plan_dir(plan["id"], plan.get("point_index"))
        result = {
            "type": "plan_miss",
            "plan_id": plan["id"],
            "point_index": plan.get("point_index"),
            "check_type": plan.get("check_type"),
            "found": False,
            "found_count": 0,
            "counts": {},
            "expect_count": expect,
            "count_ok": (False if warned else None),
            "count_alert": warned,
            # 哪个模型下的结论（多模型时客户端按它归到对应航点动作）
            "task": plan.get("task") or self.cfg["task"],
            "labels": plan.get("labels"),
            "conf": plan.get("conf"),
            "cams": list(self.cfg["cams"]),
            "elapsed_s": round(time.monotonic() - plan["t_start"], 3),
            "finished_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
            "reason": reason,
            "dir": out_dir,
            "evidence": None,
        }
        if cloud_failed:
            result["cloud_error"] = (plan.get("cloud_error")
                                     or (lc or {}).get("cloud_error")
                                     or "云端调用失败")
        if lc is not None:
            if lc.get("timeline_path"):
                result["evidence_timeline"] = lc.get("timeline_path")
            if leg_snapshot is not None:
                result["leg_count"] = {
                    "mode": leg_snapshot.get("mode"),
                    "frames_judged": leg_snapshot.get("frames_judged"),
                    "unique": leg_snapshot.get("unique"),
                    "unique_total": leg_snapshot.get("unique_total"),
                    "max": leg_snapshot.get("max"),
                    "max_total": leg_snapshot.get("max_total"),
                    "tracks": leg_snapshot.get("tracks"),
                    "per_frame": leg_snapshot.get("per_frame"),
                }
            video_path = self._spawn_leg_video(plan, {
                "framesJudged": (leg_snapshot or {}).get("frames_judged") or 0,
                "foundCount": 0,
                "expectCount": expect,
                "countOk": (False if warned else None),
                "countMode": (leg_snapshot or {}).get("mode"),
                "uniqueTracks": 0,
            })
            if video_path:
                result["evidence_video"] = video_path
                result["evidence_video_status"] = "rendering"
        try:
            result["result_json"] = self._write_plan_result(plan, result)
        except Exception as e:
            result["write_error"] = "写 result.json 失败: %s" % e
        self._emit_sse(dict(result))
        return result

    def _plan_result_name(self, plan):
        """结论文件名：单模型仍是 `result.json`（老工具 / list_jobs 不变），
        多模型时各写一份 `result.<模型>.json`（同一秒两个模型不能互相覆盖）。"""
        with self._lock:
            multi = len(self.plans) > 1
        if not multi:
            return "result.json"
        return "result.%s.json" % _safe_label(plan.get("task") or "model")

    def _write_plan_result(self, plan, result):
        """把某个模型的结论写进计划目录；多模型时主模型额外再写一份 `result.json`
        （`/api/detect/jobs` 只认这个文件名）。"""
        out_dir = evidence.plan_dir(plan["id"], plan.get("point_index"))
        name = self._plan_result_name(plan)
        path = evidence.write_json(out_dir, result, name=name)
        with self._lock:
            primary = self.plan
        if name != "result.json" and primary is plan:
            try:
                evidence.write_json(out_dir, result)
            except Exception:
                pass
        return path

    def _plan_write(self, plan, st, reason):
        """命中帧画框存证到 `<jobs>/<plan_id>/pt<下标>/`，按数量核对出结论并发 SSE。"""
        # 结论帧自己的相机 / 抓帧时刻：多路混采后 `st["cam"]` 只是第一个命中的
        # 那一路，`best_*` 可能是后一路（数量更多）的帧，文件名 / found_cam 要跟它走。
        cam = st.get("best_cam") or st["cam"]
        captured_ts = st.get("best_ts")
        boxes = st.get("best_boxes") or []
        counts = st.get("best_counts") or {}
        found_count = int(st.get("best_total") or 0)
        count_mode = plan.get("check_type") == CHECK_COUNT
        expect = plan.get("expect_count") if count_mode else None
        # 航段数量核对：结论用整段累计（unique track 数或全程单帧最大值），不是前 3 帧
        lc = plan.get("leg_count")
        leg_snapshot = None
        if lc is not None and plan.get("check_type") == CHECK_COUNT:
            counter = lc.get("counter")
            if counter is not None:
                try:
                    leg_snapshot = counter.snapshot()
                except Exception as e:
                    print("[detect] 航段计数快照失败（回落采样结论）: %s" % e, flush=True)
        if leg_snapshot is not None:
            counts = dict(leg_snapshot.get("counts") or counts)
            found_count = int(leg_snapshot.get("found") or 0)
        count_ok = None if expect is None else (found_count == expect)
        frame = st.get("best_frame") or {}
        out_dir = evidence.plan_dir(plan["id"], plan.get("point_index"))
        # 多模型同时识别时各模型的整帧存证也落在**同一个** `pt<n>/` 里：文件名必须带
        # 模型前缀，否则①同一秒两个模型互相覆盖，②客户端「拿不到 `plan_hit.evidence`
        # 时扫点目录取最新一张」会把另一个模型的画面挂到这一类的告警上
        # （2026-12-14 AL-2426 / AL-2427：garbage_bin 的告警配的是灭火器那张）。
        prefix = ""
        with self._lock:
            if len(self.plans) > 1:
                prefix = self._evidence_file_prefix(plan.get("task") or "")
        fname = "%s%s_%s.jpg" % (prefix, cam, _evidence_stamp(captured_ts))
        out = os.path.join(out_dir, fname)
        evidence_path = None
        evidence_error = ""
        evidence_drawn = False
        try:
            evidence_drawn = bool(evidence.save_frame(
                st.get("best_jpg") or b"", boxes,
                frame.get("w") or config.CAPTURE_WIDTH,
                frame.get("h") or config.CAPTURE_HEIGHT,
                out))
            evidence_path = out
            if not evidence_drawn:
                # 退回原图 = 图上没框；JSON 里照样有 boxes，必须显式标出来
                evidence_error = "画框失败，已退回原图"
        except Exception as e:
            evidence_error = "画框存证失败: %s" % e
        # 按类别各写一份（只画这一类的框）：群里「检出 X」「检出 Y」两条告警各带各的图。
        # 失败只丢那一类（客户端退回上面那张整帧图），不影响告警。
        # 按类别第一次出现时就写过的那几类（`labels/` 里已有文件）不再重复画，
        # 但路径要随 `plan_hit` 一起带上：客户端按 `evidence_by_label` 取图。
        label_evidence = {
            **dict(plan.get("evidence_paths") or {}),
            **self._plan_write_labels(plan, st, out_dir,
                                      skip=plan.get("evidence_labels") or set()),
        }
        # 这一帧上画着的类别（`best_counts`）由整帧图覆盖，`labels/` 里已经有文件的
        # 类别也算「有自己的图」：之后新出现的类别才由按类别采样补（`_plan_frame`）。
        with self._lock:
            covered = plan.setdefault("evidence_labels", set())
            covered.update((st.get("best_counts") or {}).keys())
            # 证据键在多模型时是 `<task>|<类别>`，`evidence_labels` 里存的是裸类别
            covered.update(key.split("|", 1)[-1] for key in label_evidence)
            meta_all = dict(plan.get("label_evidence_meta") or {})
        # 每张类别图自己的来源（帧 ts / 相机 / 框数）：`boxes/counts` 是结论帧的，
        # 类别图可能是另一帧（exist 第一次出现就落盘 / `best_by_label` 取该类最多），
        # 只对还在 `evidence_by_label` 里的键下发（写失败被撤掉的不会留幽灵）
        label_meta = {k: v for k, v in meta_all.items() if k in label_evidence}
        reasons = {}
        for box in boxes:
            label = box.get("label")
            box_reason = str(box.get("reason") or "").strip()
            if label and box_reason:
                # 同类别多处实例的原因合并，不能只留第一处
                reasons[label] = _join_reasons(reasons.get(label), box_reason)
        # 判断原因：优先云端顶层一句话总结（覆盖本帧所有检出），否则合并各条原因
        judge_reason = _summary_reason(reasons, st.get("best_judge_reason"))
        result = {
            "type": "plan_hit",
            "plan_id": plan["id"],
            "point_index": plan.get("point_index"),
            "check_type": plan.get("check_type"),
            "found": True,
            # 哪个模型下的结论（多模型时客户端按它归到对应航点动作）
            "task": plan.get("task") or self.cfg["task"],
            "labels": plan.get("labels"),
            "conf": plan.get("conf"),
            "cams": list(self.cfg["cams"]),
            "found_cam": cam,
            "found_cam_title": config.CAMERAS.get(cam, {}).get("title") or cam,
            # 结论帧的抓帧时刻（epoch 秒）：客户端 / 平台要用它判断「是哪一刻的图」，
            # 不能用收到事件的时间（`created_at` 晚 1~4s 是采样 / 画框 / WS 的总和）。
            "captured_ts": round(float(captured_ts), 3) if captured_ts else None,
            "found_count": found_count,
            "counts": dict(counts),
            "expect_count": expect,
            "count_ok": count_ok,
            "count_alert": count_ok is False,
            # 判断原因（云端模型给的一句话；本地引擎为空）：告警正文写「判断原因」
            # 注意别叫 `reason`：上面那个 `reason` 是窗口结束原因（「窗口结束」/「计划切换」）
            "reasons": reasons,
            "judge_reason": judge_reason,
            "boxes": boxes,
            "elapsed_s": round(time.monotonic() - plan["t_start"], 3),
            "finished_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
            "reason": reason,
            "dir": out_dir,
            "evidence": evidence_path,
            "evidence_drawn": bool(evidence_drawn),
            "evidence_by_label": label_evidence,
            "label_evidence_meta": label_meta,
        }
        if leg_snapshot is not None:
            result["leg_count"] = {
                "mode": leg_snapshot.get("mode"),
                "frames_judged": leg_snapshot.get("frames_judged"),
                "unique": leg_snapshot.get("unique"),
                "unique_total": leg_snapshot.get("unique_total"),
                "max": leg_snapshot.get("max"),
                "max_total": leg_snapshot.get("max_total"),
                "tracks": leg_snapshot.get("tracks"),
                "per_frame": leg_snapshot.get("per_frame"),
            }
            lc_live = plan.get("leg_count") or {}
            if lc_live.get("cloud_failed"):
                result["cloud_error"] = (lc_live.get("cloud_error")
                                         or "云端调用失败")
            if lc_live.get("timeline_path"):
                result["evidence_timeline"] = lc_live.get("timeline_path")
            video_path = self._spawn_leg_video(plan, {
                "framesJudged": leg_snapshot.get("frames_judged"),
                "foundCount": found_count,
                "expectCount": expect,
                "countOk": count_ok,
                "countMode": leg_snapshot.get("mode"),
                "uniqueTracks": leg_snapshot.get("unique_total"),
                "framesTotal": leg_snapshot.get("frames_judged"),
            })
            if video_path:
                result["evidence_video"] = video_path
                result["evidence_video_status"] = "rendering"
        # 媒体归档：本次固定保存的 N 帧写进 MEDIA_DATA_DIR/<plan>/pt<n>/，
        # 中台下发「同步媒体」后由设备客户端逐张回传并删除。这一步失败不影响
        # 企业微信证据图那条主链路（只是媒体资源里少几张）。
        try:
            media_dir, media_frames = self._plan_write_media(plan, st, result)
        except Exception as e:
            media_dir, media_frames = None, []
            result["media_error"] = "媒体归档失败: %s" % e
        result["media_dir"] = media_dir
        result["media_frames"] = media_frames
        if evidence_error:
            result["evidence_error"] = evidence_error
        try:
            result["result_json"] = self._write_plan_result(plan, result)
        except Exception as e:
            result["write_error"] = "写 result.json 失败: %s" % e
        # SSE：`plan_hit` 只发一次（每个计划/航点一份存证），调用方据此上报
        # 「找到目标」与「数量不一致告警」。框数据也带上，页面可以直接回放。
        self._emit_sse({k: v for k, v in result.items() if k != "boxes"})
        return result

    def _plan_write_label(self, plan, label, item):
        """把某一类的命中帧（只画这一类的框）落到 `pt<n>/labels/`，并登记给客户端。

        文件名口径与设备客户端 `ai_patrol::label_evidence` 扫 `labels/` 时一致
        （`<类别>_<时间戳>.jpg`；多模型时 `<模型>__<类别>_<时间戳>.jpg`），
        改这里要同步改那边（`_safe_label`）。

        `evidence_paths` 的键在多模型时是 `<模型>|<类别>`：同名类别（`trash_bin`
        在好几个模型里都有）必须能区分，否则两条告警会共用一张图。

        写盘 / 画框失败只丢这一类：撤销 `evidence_labels` 里的登记（后续该类别
        还能再试），客户端退回整帧图，告警本身照发。
        """
        out_dir = evidence.plan_dir(plan["id"], plan.get("point_index"))
        label_dir = os.path.join(out_dir, "labels")
        stamp = _evidence_stamp(item.get("ts"))
        prefix = ""
        with self._lock:
            if len(self.plans) > 1:
                prefix = self._evidence_file_prefix(plan.get("task") or "")
        path = os.path.join(label_dir, "%s%s_%s.jpg"
                            % (prefix, _safe_label(label), stamp))
        try:
            os.makedirs(label_dir, exist_ok=True)
            frame = item.get("frame") or {}
            drawn = bool(evidence.save_frame(
                item.get("jpg") or b"", item.get("boxes") or [],
                frame.get("w") or config.CAPTURE_WIDTH,
                frame.get("h") or config.CAPTURE_HEIGHT,
                path))
        except Exception as e:
            print("[detect] 按类别证据图写失败 %s: %s" % (path, e), flush=True)
            drawn = False
        if not drawn:
            # 画框失败退回的是**没框的原图**：不能当「已画好的类别图」发出去
            # （JSON 说有框、图上没框）。删掉这张、不登记路径，客户端退回整帧图
            # （整帧图那边也有 `evidence_drawn=false` 标记）。
            try:
                os.remove(path)
            except OSError:
                pass
            print("[detect] 按类别证据图画框失败，退回整帧图: %s" % path, flush=True)
            with self._lock:
                plan.get("evidence_labels", set()).discard(label)
            return None
        key = self._evidence_key(plan, label)
        with self._lock:
            plan.setdefault("evidence_paths", {})[key] = path
            # 这一类别已经有自己那张图了，后续命中不再重复写（`_plan_frame`）
            plan.setdefault("evidence_labels", set()).add(label)
            # 这张图是哪一帧、哪路相机、几个框：`plan_hit.boxes/counts` 是结论帧的，
            # 类别图可能是更早/另一帧（exist 第一次出现就落盘），有据可查
            plan.setdefault("label_evidence_meta", {})[key] = {
                "ts": item.get("ts"),
                "cam": item.get("cam"),
                "count": item.get("count"),
                "drawn": True,
            }
        return path

    def _plan_write_labels(self, plan, st, out_dir, skip=()):
        """按类别写 `pt<n>/labels/<类别>_<时间戳>.jpg`，返回 `{证据键: 路径}`。

        为什么要放 `labels/` 子目录：设备客户端「拿不到 `plan_hit` 的路径时扫点目录
        取最新一张」只看 `pt<n>/` 这一层（`newest_evidence_file`），子目录里的图不会
        把那张整帧图顶掉。客户端 `ai_patrol::label_evidence` 按同一前缀认图，
        改文件名格式要同步改它。

        写盘 / 画框失败只丢这一类（返回里没有它）：告警本身照发，客户端退回整帧图。
        `skip` = `_track_label_evidence` 已经写过的那几类（第一次出现就落盘了），不重复画。
        """
        out = {}
        by_label = {
            label: item for label, item in (st.get("best_by_label") or {}).items()
            if label not in skip
        }
        if not by_label:
            return out
        label_dir = os.path.join(out_dir, "labels")
        try:
            os.makedirs(label_dir, exist_ok=True)
        except Exception as e:
            print("[detect] 按类别证据图目录创建失败 %s: %s" % (label_dir, e), flush=True)
            return out
        prefix = ""
        with self._lock:
            if len(self.plans) > 1:
                prefix = self._evidence_file_prefix(plan.get("task") or "")
        for label, item in by_label.items():
            stamp = _evidence_stamp(item.get("ts"))
            path = os.path.join(label_dir, "%s%s_%s.jpg"
                                % (prefix, _safe_label(label), stamp))
            try:
                frame = item.get("frame") or {}
                drawn = bool(evidence.save_frame(
                    item.get("jpg") or b"", item.get("boxes") or [],
                    frame.get("w") or config.CAPTURE_WIDTH,
                    frame.get("h") or config.CAPTURE_HEIGHT,
                    path))
            except Exception as e:
                print("[detect] 按类别证据图写失败 %s: %s" % (path, e), flush=True)
                drawn = False
            if not drawn:
                # 同 `_plan_write_label`：画框失败不登记没框的回退图，客户端退回整帧图
                try:
                    os.remove(path)
                except OSError:
                    pass
                print("[detect] 按类别证据图画框失败，退回整帧图: %s" % path, flush=True)
                continue
            key = self._evidence_key(plan, label)
            out[key] = path
            with self._lock:
                plan.setdefault("label_evidence_meta", {})[key] = {
                    "ts": item.get("ts"),
                    "cam": item.get("cam"),
                    "count": item.get("count"),
                    "drawn": True,
                }
        return out

    def _emit(self, cam, slot, resp, ts):
        """过滤 + 中文映射 -> SSE detect 事件（一个模型一条）；有检出才落盘。

        多模型时**每个模型各发一条** `detect` 事件（各自带自己的 `task` / `labels` /
        `counts`），客户端按 `task` 把检出归到对应的航点动作上。
        """
        task = slot.get("task") or self.cfg["task"]
        with self._lock:
            info = slot.get("info") or {}
            conf = float(slot.get("conf") if slot.get("conf") is not None
                         else self.cfg["conf"])
            enabled = slot.get("labels")
            plan = self.plans.get(task) or {}
            # 按类别存的命中帧（`plan["evidence_paths"]`）：跟每帧一起下发，客户端按
            # 类别取图。命中那一刻往往还没落盘，下一帧的 detect 事件就能带上。
            # 多模型时 key 是 `<task>|<类别>`（同名类别在不同模型里含义不同）。
            label_paths = dict(plan.get("evidence_paths") or {})
            # 航段目标占比过滤（只对 scope=leg + 开关打开生效）：参数在锁内读出来，
            # 后面按框面积占比丢框（数量 / 证据 / OSD / SSE 都用过滤后的框）。
            ratio_filter = (
                plan.get("scope") == "leg" and bool(plan.get("leg_box_ratio_enabled")),
                plan.get("leg_min_box_ratio"),
                plan.get("leg_max_box_ratio"),
            )
        lmap = {l["name"]: l for l in (info.get("labels") or [])}
        canonical_enabled = ({_canonical_box_label(info, x) for x in enabled}
                             if enabled is not None else None)
        is_firelane = str(slot.get("task") or self.cfg.get("task") or "") == "fire-lane"
        boxes = []
        for b in resp.get("boxes") or []:
            raw_label = b.get("label")
            meta = lmap.get(raw_label) or {}
            if meta.get("ignored"):
                continue
            canon = _canonical_box_label(info, raw_label)
            # 归一后的主类元数据优先（火焰版本别名 → fire 的中文名/颜色）
            if canon != raw_label:
                meta = lmap.get(canon) or meta
            if meta.get("ignored"):
                continue
            if canonical_enabled is not None and canon not in canonical_enabled:
                continue
            # 无坐标的 counts 占位框：不能触发存在性 / 计划命中（没画面证据却会报警）
            if b.get("synthetic") and (plan.get("check_type") or slot.get("check_type")) != CHECK_COUNT:
                continue
            try:
                score = float(b.get("score") or 0)
            except Exception:
                continue
            if score < conf:
                continue
            color = meta.get("color") or "#E24B4A"
            if not (isinstance(color, str) and len(color) == 7 and color[0] == "#"):
                color = "#E24B4A"
            box = {
                "label": canon,
                "zh": meta.get("zh") or canon,
                "color": color,
                "conf": round(score, 3),
                "x1": b.get("x1"), "y1": b.get("y1"),
                "x2": b.get("x2"), "y2": b.get("y2"),
            }
            if b.get("track") is not None:
                # 云端多帧给的 track 编号（同一目标连续帧编号一致）；航段计数用
                box["track"] = b.get("track")
            if b.get("synthetic"):
                box["synthetic"] = True
            reason = str(b.get("reason") or "").strip()
            if reason:
                # 判断原因不限制字数（多处实例都要写全），这里不再截断
                box["reason"] = reason
            evidence = b.get("evidence")
            if isinstance(evidence, dict) and evidence:
                box["evidence"] = dict(evidence)
            boxes.append(box)
        if ratio_filter[0]:
            boxes = _filter_boxes_by_ratio(
                boxes, resp.get("frame") or {}, ratio_filter[1], ratio_filter[2])
        boxes = _dedup_canonical_boxes(
            boxes, float(getattr(config, "DASHSCOPE_DEDUP_IOU", 0.7)))
        raw_boxes = list(boxes)
        gate_dropped = 0
        # 消防通道占用：只有障碍物压进通道区域才算占用（旁边停车不误报）；
        # 用户只勾 FirelaneArea 区域本身时不套占用门禁。
        if (is_firelane and bool(getattr(config, "DETECT_FIRELANE_GATE", True))
                and (canonical_enabled is None
                     or (canonical_enabled - {"FirelaneArea"}))):
            gated = _firelane_gate_boxes(boxes)
            gate_dropped = max(0, len(boxes) - len(gated))
            boxes = gated
        # 停车规范类标签（未规范停车 / 违停 / 占道等）：要求云端模型回结构化
        # evidence，板端按保守规则裁决。shadow（默认）只记日志，enforce 才丢框；
        # 无 evidence / 仅透视倾斜 / 只有前端 T 形标记 → 不可举证，不告警。
        parking_mode = parking_gate.gate_mode()
        if parking_mode != "off":
            p_kept, p_dropped = parking_gate.split_boxes(boxes)
            if p_dropped:
                try:
                    cloud_ai.log_event({
                        "ts": time.time(),
                        "at": time.strftime("%Y-%m-%d %H:%M:%S"),
                        "kind": "parking_gate",
                        "mode": parking_mode,
                        "enforced": parking_mode == "enforce",
                        "task": task,
                        "cam": cam,
                        "engine": slot.get("engine") or "local",
                        "raw_boxes": len(boxes),
                        "kept_boxes": len(p_kept),
                        "dropped": len(p_dropped),
                        "details": [
                            {
                                "label": b.get("label"),
                                "zh": b.get("zh"),
                                "conf": b.get("conf"),
                                "gate_reason": parking_gate.evaluate_box(b)[1],
                                "evidence": b.get("evidence") or {},
                                "reason": str(b.get("reason") or "")[:200],
                            }
                            for b in p_dropped
                        ][:20],
                    })
                except Exception:
                    pass
                if parking_mode == "enforce":
                    gate_dropped += len(p_dropped)
                    boxes = p_kept
        boxes = boxes[:int(config.DETECT_MAX_BOXES)]
        if raw_boxes and (not boxes or gate_dropped):
            # 模型有框但被过滤光 / 被门禁丢了：留一条日志，事后能分清是「模型没检出」
            # 还是「检出了被过滤掉」（原始回复在同一次请求的 cloud_request 日志里）。
            cloud_ai.log_event({
                "ts": time.time(),
                "at": time.strftime("%Y-%m-%d %H:%M:%S"),
                "kind": "detect_filter",
                "task": task,
                "cam": cam,
                "engine": slot.get("engine") or "local",
                "raw_boxes": len(raw_boxes),
                "kept_boxes": len(boxes),
                "gate_dropped": gate_dropped,
                "raw_labels": [b.get("label") for b in raw_boxes][:20],
                "kept_labels": [b.get("label") for b in boxes][:20],
                "cloud_error": str(resp.get("cloud_error") or ""),
            })

        # ---- 同类计数 + 统一标签文字（版本 2.2）----
        # 数量 = 当前这一帧「通过类别/阈值过滤且实际画出」的同类框数。
        # 只在这里算一次并写进每个 box，板端 OSD、SSE、JSONL 落盘、浏览器
        # SVG 回退都直接取 box["text"]，四处显示必然一致。
        # 注意：受 DETECT_MAX_BOXES 截断影响，是「可见框数」而非模型原始检出数。
        counts = {}
        reasons = {}
        for b in boxes:
            key = b["label"]
            counts[key] = counts.get(key, 0) + 1
            if b.get("reason"):
                # 同类别多处实例：原因合并成一句（不能只描述第一处）
                reasons[key] = _join_reasons(reasons.get(key), b["reason"])
        for b in boxes:
            n = counts[b["label"]]
            b["count"] = n
            parts = [str(b["zh"] or b["label"])]
            if config.DETECT_SHOW_COUNT:
                parts.append("%d%s" % (n, config.DETECT_LABEL_UNIT))
            if config.DETECT_SHOW_CONF:
                parts.append("%.2f" % float(b["conf"]))
            b["text"] = " ".join(parts)

        frame = resp.get("frame") or {}
        event = {
            # `cam` = 这一帧是哪一路相机推理出来的（多路分时轮询，每帧只有一路）；
            # `cam_title` 是 `config.CAMERAS` 里的中文名，客户端在告警正文里标出来
            # （「摄像头 左后(cam3)」）——只写类别，现场不知道图该去哪一路回看。
            "type": "detect", "cam": cam,
            "cam_title": config.CAMERAS.get(cam, {}).get("title") or cam, "ts": ts,
            "frame_w": frame.get("w") or config.CAPTURE_WIDTH,
            "frame_h": frame.get("h") or config.CAPTURE_HEIGHT,
            # 哪个模型出的这一帧（多模型并行时客户端按它归到对应航点动作）
            "task": resp.get("task") or task,
            "infer_ms": resp.get("infer_ms"),
            "boxes": boxes,
            # {模型原始类别名: 本帧数量}，平台可直接消费，无需自己再数框
            "counts": counts,
            # 云端模型的判断原因（一句话；本地模型没有）：{类别: 原因}
            "reasons": reasons,
            "multi_model": len(self.cfg.get("models") or []) > 1,
        }
        judge_reason = _summary_reason(reasons, resp.get("judge_reason"))
        if judge_reason and (boxes or reasons):
            # 与 plan_hit 的「窗口结束原因」区分开，判断原因统一叫 judge_reason；
            # 优先云端顶层「一句话总结本帧所有检出」，避免只描述其中一处
            event["judge_reason"] = judge_reason
        if label_paths:
            event["evidence_by_label"] = label_paths
        # 云端引擎信息 + 调用失败原因：`cloud_error` 绝不能只在日志 / status 里
        # （现场额度耗尽时所有帧都返回 0 框，不看这里就成了「没找到目标」）。
        # 客户端把 `cloud_error` 转成 `ai_error`，平台写进任务事件流。
        engine = slot.get("engine") or "local"
        if engine != "local":
            event["engine"] = engine
            cloud_model = resp.get("cloud_model") or slot.get("cloud_model")
            if cloud_model:
                event["cloud_model"] = cloud_model
        cloud_error = str(resp.get("cloud_error") or "").strip()
        if cloud_error:
            event["cloud_error"] = cloud_error
        self._emit_sse(event)

        now = time.time()
        with self._lock:
            st = self.stats.setdefault(cam, {"frames": 0, "hits": 0, "fps": 0.0,
                                             "last_ms": 0, "last": 0.0, "ts": 0})
            if st["last"]:
                inst = 1.0 / max(0.001, now - st["last"])
                st["fps"] = round(st["fps"] * 0.7 + inst * 0.3, 1) if st["fps"] else round(inst, 1)
            st["last"] = now
            st["frames"] += 1
            st["hits"] += len(boxes)
            st["last_ms"] = event["infer_ms"] or 0
            st["ts"] = now
            # 每个模型各自一份统计（`status.models[*]` 用）
            tst = self._task_stats.setdefault(event["task"], {
                "frames": 0, "hits": 0, "fps": 0.0, "last_ms": 0, "last": 0.0})
            if tst["last"]:
                inst = 1.0 / max(0.001, now - tst["last"])
                tst["fps"] = (round(tst["fps"] * 0.7 + inst * 0.3, 1)
                              if tst["fps"] else round(inst, 1))
            tst["last"] = now
            tst["frames"] += 1
            tst["hits"] += len(boxes)
            tst["last_ms"] = event["infer_ms"] or 0

        if boxes:
            rec = {"ts": ts, "cam": cam, "task": event["task"],
                   "infer_ms": event["infer_ms"], "boxes": boxes}
            try:
                with _FILE_LOCK:
                    with open(EVENTS_FILE, "a", encoding="utf-8") as f:
                        f.write(json.dumps(rec, ensure_ascii=False) + "\n")
            except Exception:
                pass
        # 返回（过滤后的框, 本帧各类数量）：任务/计划状态机据此判断命中与数量
        return boxes, counts

    # ---------- 对外：启停 / 配置 / 立即识别 ----------
    def start(self, task=None, labels=None, conf=None, cams=None, fps=None,
              plan_id=None, point_index=None, expect_count=None, check_type=None,
              media_dir=None, save_frames=None, capture_enabled=None, models=None,
              scope=None, leg_alert_interval=None, leg_min_box_ratio=None,
              engine=None, model=None, label_notes=None, leg_near_zone=None,
              leg_near_fraction=None, leg_box_ratio_enabled=None,
              leg_max_box_ratio=None):
        """开识别（对外入口）：与 [`stop`] 互斥，见 `_lifecycle`。

        `models`（新）：`[{task, labels, conf, check_type, expect_count, engine}]`，一个
        航点 / 航段配了几个「AI 识别」动作就传几个 —— 每个模型一个推理进程，**同一帧
        同时识别**（见模块注释）。不传就按老的 `task` / `labels` / `conf` / `engine` 单
        模型跑。`engine=cloud` 走云端视觉大模型（`cloud_ai.py`），不占用 NPU。
        """
        with self._lifecycle:
            return self._start(task, labels, conf, cams, fps, plan_id, point_index,
                               expect_count, check_type, media_dir, save_frames,
                               capture_enabled, models, scope=scope,
                               leg_alert_interval=leg_alert_interval,
                               leg_min_box_ratio=leg_min_box_ratio, engine=engine,
                               model=model, label_notes=label_notes,
                               leg_near_zone=leg_near_zone,
                               leg_near_fraction=leg_near_fraction,
                               leg_box_ratio_enabled=leg_box_ratio_enabled,
                               leg_max_box_ratio=leg_max_box_ratio)

    def _needs_cleanup(self):
        """开识别前先收一遍上一轮的残留（死进程）？

        `stop()` 收尾被插队 / 推理进程自己崩了，都会留下「状态说在跑、进程已经没了」
        的会话：这时 `status.running` 是 false，但 `/api/detect/start` 还按
        `state == "running"/"error"` 拒绝或只换不掉旧会话。开之前先 `stop()` 一次
        就能把它们收干净（`stop()` 本身幂等）。
        """
        with self._lock:
            if self._procs:
                return True     # 活着的会话已在外面拦下，这里都是死人/坏会话
            return self.state in ("starting", "running", "error")

    def _model_specs(self):
        """当前要同时识别的模型列表（老字段 → 单元素，保持原语义）。"""
        with self._lock:
            models = list(self.cfg.get("models") or [])
            if models:
                return [dict(m) for m in models]
            return [{
                "task": self.cfg["task"],
                "labels": self.cfg["labels"],
                "conf": self.cfg["conf"],
                "label_notes": dict(self.cfg.get("label_notes") or {}),
                "engine": self.cfg.get("engine", "local"),
                "model": self.cfg.get("model"),
            }]

    def _norm_models(self, models, task, labels, conf, expect_count=None,
                     check_type=None, engine=None, model=None, label_notes=None):
        """把请求里的 `models` 归一化并校验（每个模型必须能加载）。

        规则：
        - 不传 / 空 → 用 `task` + `labels` + `conf` 组成单模型（历史行为）；
        - 每项必须有 `task`，可带自己的 `labels` / `conf` / `check_type` /
          `expect_count` / `cams` / `engine`（航点动作是**按模型**配的，不能互相串；
          `cams` 空 = 不限路，非空 = 只跑这几路，见 `_detect_all`；`engine` =
          `local` = 本机 RKNN 进程，`cloud` = 云端视觉大模型）；
        - 去重（同一个模型只起一个进程）、上限 `DETECT_MAX_MODELS`；
        - 任一模型找不到 / 契约不通过就整体失败（半套模型比没有更坑：用户以为两个
          都在识别）。
        """
        raw = [m for m in (models or []) if isinstance(m, dict)]
        if not raw:
            raw = [{"task": task, "labels": labels, "conf": conf,
                    "label_notes": label_notes,
                    "engine": engine, "model": model}]
        out = []
        seen = set()
        for item in raw:
            name = str(item.get("task") or "").strip()
            if not name or name in seen:
                continue
            seen.add(name)
            info = _find_task(name)
            if not info:
                return None, "未找到场景 %s（检查 rknn/models/ 目录）" % name
            if not info["ok"]:
                return None, "场景 %s 未通过校验: %s" % (name, "；".join(info["issues"]))
            item_labels = item.get("labels", labels)
            item_conf = item.get("conf", conf)
            expect = _as_int(_spec_value(item, "expect_count", "expectCount", expect_count))
            if expect is not None:
                expect = max(1, min(999, expect))
            mode = _norm_check_type(
                _spec_value(item, "check_type", "checkType", check_type), expect)
            if mode != CHECK_COUNT:
                expect = None      # 存在性任务不判数量
            # 每个模型自己的识别相机（路线动作 `aiCameras` → `models[*].cams`）：
            # 空 = 不限路（老平台 / 没配）；非空 = 只跑这几路（见 `_detect_all`）。
            item_cams = _norm_model_cams(item.get("cams") or item.get("camera"))
            # 推理引擎：每个模型自己选（路线动作 `aiEngine`），缺省跟窗口级 engine
            raw_engine = (_spec_value(item, "engine", "engine", None)
                          or _spec_value(item, "ai_engine", "aiEngine", None)
                          or engine)
            item_engine = _norm_engine(raw_engine)
            # 云端模型名（路线动作 `aiCloudModel` → `models[*].model`；实时视频面板
            # 顶层 `model`）：只对 cloud / hybrid 有意义，空 = 板端默认
            # `DASHSCOPE_MODEL`；显式指定就原样带下去（不静默换别的模型）。
            raw_model = (_spec_value(item, "model", "model", None)
                         or _spec_value(item, "cloud_model", "cloudModel", None)
                         or _spec_value(item, "ai_cloud_model", "aiCloudModel", None)
                         or model)
            item_model = (cloud_ai.resolve_model(raw_model)
                          if item_engine != "local" else None)
            # 自定义标签说明（路线动作 `aiLabelNotes` / 顶层 `labelNotes`）：
            # 只对 cloud / hybrid 有意义（本地模型包类别固定），空 = 没有说明
            raw_notes = (item.get("labelNotes") if isinstance(item.get("labelNotes"), dict)
                         else None)
            if raw_notes is None:
                raw_notes = (item.get("label_notes") if isinstance(item.get("label_notes"), dict)
                             else None)
            if raw_notes is None:
                raw_notes = (item.get("aiLabelNotes")
                             if isinstance(item.get("aiLabelNotes"), dict) else None)
            if raw_notes is None:
                raw_notes = label_notes
            item_notes = (_norm_label_notes(raw_notes)
                          if item_engine != "local" else {})
            out.append({
                "task": name,
                "labels": list(item_labels) if item_labels else None,
                "conf": float(item_conf if item_conf is not None
                              else (info.get("conf") or config.DETECT_CONF)),
                "label_notes": item_notes,
                "check_type": mode,
                "expect_count": expect,
                "cams": item_cams,
                "engine": item_engine,
                "model": item_model,
                # 航段策略（每模型可不同）：保留给后续 `_plan_set` 用，缺省回落窗口级
                "leg_min_box_ratio": _spec_value(
                    item, "leg_min_box_ratio", "legMinBoxRatio", None),
                "leg_max_box_ratio": _spec_value(
                    item, "leg_max_box_ratio", "legMaxBoxRatio", None),
                "leg_box_ratio_enabled": _spec_value(
                    item, "leg_box_ratio_enabled", "legBoxRatioEnabled", None),
                "leg_near_zone": _spec_value(item, "leg_near_zone", "legNearZone", None),
                "leg_near_fraction": _spec_value(
                    item, "leg_near_fraction", "legNearFraction", None),
                "leg_alert_interval": _spec_value(
                    item, "leg_alert_interval", "legAlertInterval", None),
                "info": info,
            })
            if len(out) >= max(1, int(config.DETECT_MAX_MODELS)):
                print("[detect] 同时识别最多 %d 个模型（DETECT_MAX_MODELS），多出来的动作被忽略：%s"
                      % (config.DETECT_MAX_MODELS, name), flush=True)
                break
        if not out:
            return None, "没有可用的识别模型"
        return out, ""

    def _spawn_detector(self, spec):
        """起一个 `--serve` 推理进程并等 READY（一个模型一个进程）。"""
        cmd = [BIN, "--serve", "--task", spec["task"], "--models-root", MODELS_DIR]
        proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=self._log_fh, text=True, bufsize=1,
                                cwd=os.path.dirname(BIN) or None)
        slot = {"task": spec["task"], "proc": proc, "q": queue.Queue(),
                "reader": None, "model": {}, "warnings": [], "info": spec["info"],
                "labels": spec["labels"], "conf": spec["conf"],
                "label_notes": dict(spec.get("label_notes") or {}),
                "check_type": spec.get("check_type"),
                "expect_count": spec.get("expect_count"),
                # 这个模型自己的识别相机（`models[*].cams`）：空 = 不限路
                "cams": list(spec.get("cams") or []),
                # 云端模型名（hybrid 槽用；None = 板端默认）
                "cloud_model": spec.get("model")}
        slot["reader"] = threading.Thread(target=self._reader_loop, args=(slot,),
                                          name="detect-serve-%s" % spec["task"],
                                          daemon=True)
        slot["reader"].start()
        try:
            ready = slot["q"].get(timeout=30)
        except queue.Empty:
            ready = {"ok": False, "error": "模型加载超时（30s）"}
        return slot, ready

    def _start(self, task=None, labels=None, conf=None, cams=None, fps=None,
               plan_id=None, point_index=None, expect_count=None, check_type=None,
               media_dir=None, save_frames=None, capture_enabled=None, models=None,
               scope=None, leg_alert_interval=None, leg_min_box_ratio=None,
               engine=None, model=None, label_notes=None, leg_near_zone=None,
               leg_near_fraction=None, leg_box_ratio_enabled=None,
               leg_max_box_ratio=None):
        with self._lock:
            # 真的在跑（状态 + 进程都活着）才是「已在运行」；进程已经没了的会话不能
            # 拿它当理由拒绝，否则现场只能重启 Agent（见 `_needs_cleanup`）。
            if self.state in ("starting", "running") and self._proc_alive():
                return {"ok": False, "error": "识别已在运行，请先停止"}
        if self._needs_cleanup():
            print("[detect] 上一轮识别有残留（state=%s，进程%s），先收干净再启动"
                  % (self.state, "在" if self._proc_alive() else "已退出"), flush=True)
            self.stop()
        with self._lock:
            if self.state in ("starting", "running"):
                return {"ok": False, "error": "识别已在运行，请先停止"}
            self.state = "starting"
            self.error = ""
            self.warnings = []

        if shutil.which("ffmpeg") is None:
            self._fail("ffmpeg 不可用，无法从 RTSP 旁路抽帧")
            self.state = "stopped"
            return {"ok": False, "error": self.error}

        specs, err = self._norm_models(models, task, labels, conf,
                                       expect_count=expect_count,
                                       check_type=check_type, engine=engine,
                                       model=model, label_notes=label_notes)
        if specs is None:
            self._fail(err)
            self.state = "stopped"
            return {"ok": False, "error": self.error}

        need_local = any(spec.get("engine") != "cloud" for spec in specs)
        if need_local and (not os.path.isfile(BIN) or not os.access(BIN, os.X_OK)):
            self._fail("找不到可执行程序 %s（需在板端 cmake --build build 编译）" % BIN)
            self.state = "stopped"
            return {"ok": False, "error": self.error}

        os.makedirs(FRAME_DIR, exist_ok=True)
        # 抓帧线程先起（在模型 spawn / 等 READY 之前）：标记视频要从「开始识别」
        # 的第一帧就能录到，不能等模型加载完才连 RTSP（2026-12-30 现场反馈开头缺一截）。
        early_model_cams = []
        for spec in specs:
            for cam in spec.get("cams") or []:
                if cam not in early_model_cams:
                    early_model_cams.append(cam)
        if cams:
            early_window_cams = self._norm_cams(cams)
        elif early_model_cams:
            early_window_cams = list(early_model_cams)
        else:
            early_window_cams = self._norm_cams(self.cfg["cams"])
        for cam in early_model_cams:
            if cam not in early_window_cams:
                early_window_cams.append(cam)
        try:
            self._start_grabbers(early_window_cams,
                                 max(1, min(config.DETECT_FPS_MAX,
                                            int(fps or self.cfg["fps"]))))
        except Exception as e:
            self._fail("抓帧启动失败: %s" % e)
            self.state = "stopped"
            return {"ok": False, "error": self.error}
        if need_local:
            try:
                self._log_fh = open(SERVE_LOG, "ab", buffering=0)
            except Exception as e:
                self._stop_grabbers()
                self._fail("打开推理日志失败: %s" % e)
                self.state = "stopped"
                return {"ok": False, "error": self.error}

        spawned = []
        try:
            for spec in specs:
                spec_engine = spec.get("engine") or "local"
                if spec_engine == "cloud":
                    spawned.append(self._spawn_cloud(spec))
                    continue
                slot, ready = self._spawn_detector(spec)
                if not ready.get("ok"):
                    raise RuntimeError("场景 %s 模型加载失败: %s"
                                       % (spec["task"], ready.get("error")))
                model = ready.get("model") or {}
                ok, err, warns = self._check_contract(model, spec["info"])
                if not ok:
                    raise RuntimeError(err)
                slot["engine"] = spec_engine
                slot["model"] = model
                slot["cloud_model"] = spec.get("model")
                slot["warnings"] = warns
                if spec_engine == "hybrid":
                    # 混合引擎 = 本地 RKNN 进程 + 云端 worker（按本地置信度决定要不要发）
                    self._attach_cloud(slot)
                spawned.append(slot)
        except Exception as e:
            for slot in spawned:
                self._close_slot(slot)
            if spawned:
                # 起了一半：把刚起的也收掉（`_close_slot` 只 QUIT，不碰抓帧/画框）
                pass
            self._cleanup_procs()
            try:
                self._stop_grabbers()
            except Exception:
                pass
            self._fail(str(e))
            self.state = "stopped"
            return {"ok": False, "error": self.error}

        primary = spawned[0]
        # 窗口级相机 = 请求的 `cams`（主动作那几路，老平台只认它）∪ 各模型自己的
        # `cams`：抓帧线程按 union 起（右前 / 右后都要有），每个模型只跑自己的那几路。
        model_cams = []
        for spec in specs:
            for cam in spec.get("cams") or []:
                if cam not in model_cams:
                    model_cams.append(cam)
        if cams:
            window_cams = self._norm_cams(cams)
        elif model_cams:
            # 请求里没带窗口级 cams 时，不能回落到上一轮 / 默认路：否则模型配的
            # 右前 / 右后以外还会多起几路抓帧（白耗 CPU，还会把旧路线带过来）。
            window_cams = list(model_cams)
        else:
            window_cams = self._norm_cams(self.cfg["cams"])
        for cam in model_cams:
            if cam not in window_cams:
                window_cams.append(cam)
        with self._lock:
            self._procs = spawned
            self._pool = (ThreadPoolExecutor(max_workers=len(spawned))
                          if len(spawned) > 1 else None)
            self.cfg.update({
                "task": primary["task"],
                "labels": primary["labels"],
                "conf": primary["conf"],
                # 窗口级相机（抓帧 / 预览 / 老客户端都看它）；单个模型自己的路在
                # `models[*].cams`，见 `_detect_all` 的过滤。
                "cams": window_cams,
                "fps": max(1, min(config.DETECT_FPS_MAX, int(fps or self.cfg["fps"]))),
                "engine": primary.get("engine") or "local",
                "model": (primary.get("cloud_model")
                          if (primary.get("engine") or "local") != "local" else None),
                "label_notes": dict(primary.get("label_notes") or {}),
                "models": [{"task": s["task"], "labels": s["labels"],
                            "conf": s["conf"],
                            "label_notes": dict(s.get("label_notes") or {}),
                            "engine": s.get("engine") or "local",
                            "model": (s.get("cloud_model")
                                      if (s.get("engine") or "local") != "local" else None),
                            "cams": list(s.get("cams") or []),
                            "leg_min_box_ratio": s.get("leg_min_box_ratio"),
                            "leg_near_zone": s.get("leg_near_zone"),
                            "leg_near_fraction": s.get("leg_near_fraction"),
                            "leg_alert_interval": s.get("leg_alert_interval")}
                           for s in spawned],
            })
            self._task_infos = {s["task"]: s["info"] for s in spawned}
            self.model = dict(primary["model"])
            self.warnings = list(primary["warnings"])
            self._task_info = primary["info"]
            self.stats = {}
            self._task_stats = {}
            self._stop_evt = threading.Event()
            self.state = "running"

        # 航点任务：登记计划（计划 id / 航点下标 / 任务类型 / 检查目标数量）。
        # 一个航点配了几个模型就各有一份计划（各自的检查数量与未检出结论）。
        self._plan_set(plan_id, point_index, expect_count, check_type,
                       media_dir=media_dir, save_frames=save_frames,
                       capture_enabled=capture_enabled,
                       models=[{"task": s["task"], "labels": s["labels"],
                                "conf": s["conf"],
                                "label_notes": dict(s.get("label_notes") or {}),
                                "engine": s.get("engine") or "local",
                                "model": (s.get("cloud_model")
                                          if (s.get("engine") or "local") != "local" else None),
                                "check_type": s.get("check_type"),
                                "expect_count": s.get("expect_count"),
                                "cams": list(s.get("cams") or []),
                                "leg_min_box_ratio": s.get("leg_min_box_ratio"),
                                "leg_max_box_ratio": s.get("leg_max_box_ratio"),
                                "leg_box_ratio_enabled": s.get("leg_box_ratio_enabled"),
                                "leg_near_zone": s.get("leg_near_zone"),
                                "leg_near_fraction": s.get("leg_near_fraction"),
                                "leg_alert_interval": s.get("leg_alert_interval")}
                               for s in spawned],
                       scope=scope, leg_alert_interval=leg_alert_interval,
                       leg_min_box_ratio=leg_min_box_ratio,
                       leg_near_zone=leg_near_zone,
                       leg_near_fraction=leg_near_fraction,
                       leg_box_ratio_enabled=leg_box_ratio_enabled,
                       leg_max_box_ratio=leg_max_box_ratio)

        # 抓帧线程已在 spawn 之前起好（见上）
        # 版本 2：板端本地画框。失败只记日志，不中断识别 —— 前端看到
        # status.osd.running=false 会自动回退到浏览器 SVG 叠加。
        try:
            if not osd.start(self.cfg["cams"][0]):
                print("[detect] 板端画框未就绪，回退浏览器叠加: %s"
                      % osd.status().get("error", ""), flush=True)
        except Exception as e:
            print("[detect] 板端画框启动异常（不影响识别）: %s" % e, flush=True)
        self._sched = threading.Thread(target=self._sched_loop,
                                       name="detect-sched", daemon=True)
        self._sched.start()
        self._emit_sse({"type": "detect_state", "running": True,
                        "task": primary["task"],
                        "tasks": [s["task"] for s in spawned],
                        "cam": self.cfg["cams"][0], "osd": osd.status()})
        return {"ok": True, "status": self.status()}

    def submit_job(self, job_id=None, task=None, labels=None, conf=None,
                   cams=None, fps=None, duration=None, streak=None,
                   plan_id=None, point_index=None, expect_count=None,
                   check_type=None):
        """版本 3：下发一次带 ID 的识别任务。

        复用 start() 的推理链路，但记录任务参数与开始时间；调度线程按"同一路
        连续 N 帧命中即结束"或"超时未命中"自动收尾并通知前端。

        入参校验：job_id 为空时自动生成；duration/streak 限幅防呆。
        """
        with self._lock:
            if self.state in ("starting", "running"):
                return {"ok": False, "error": "识别已在运行，请先停止或等待当前任务结束"}

        jid = str(job_id or "").strip() or ("job_%s" % time.strftime("%Y%m%d_%H%M%S"))
        try:
            dur = int(duration if duration is not None else config.DETECT_JOB_DURATION_DEFAULT)
        except (TypeError, ValueError):
            dur = config.DETECT_JOB_DURATION_DEFAULT
        dur = max(1, min(config.DETECT_JOB_DURATION_MAX, dur))
        try:
            sk = int(streak if streak is not None else config.DETECT_JOB_HIT_STREAK)
        except (TypeError, ValueError):
            sk = config.DETECT_JOB_HIT_STREAK
        sk = max(1, min(config.DETECT_JOB_HIT_STREAK_MAX, sk))
        expect = _as_int(expect_count)
        if expect is not None:
            expect = max(1, min(999, expect))
        mode = _norm_check_type(check_type, expect)
        if mode != CHECK_COUNT:
            expect = None      # 存在性任务不判数量
        pid = "" if plan_id is None else str(plan_id).strip()

        norm = self._norm_cams(cams if cams else config.DETECT_CAMS)
        task = task or (scan_tasks()["tasks"][0]["task"] if scan_tasks()["tasks"] else "")
        # 先登记任务，再启动推理（调度线程起来后就能看到 job）
        with self._lock:
            self.job = {
                "id": jid, "task": task,
                "labels": list(labels) if labels else None,
                "cams": list(norm), "conf": conf,
                "duration": dur, "streak": sk,
                "plan_id": pid[:80] or None,
                "point_index": _as_int(point_index),
                "expect_count": expect,
                "check_type": mode,
                "t_start": time.monotonic(),
            }
            self._job_hits = {}
        r = self.start(task=task, labels=labels, conf=conf, cams=norm, fps=fps)
        if not r.get("ok"):
            with self._lock:
                self.job = None
                self._job_hits = {}
            return r
        self._emit_sse({"type": "job_started", "job_id": jid,
                        "task": task, "cams": list(norm),
                        "plan_id": pid or None, "point_index": _as_int(point_index),
                        "expect_count": expect, "check_type": mode,
                        "duration": dur, "streak": sk})
        return {"ok": True, "job": {
            "job_id": jid, "task": task, "cams": list(norm),
            "duration": dur, "streak": sk,
            "plan_id": pid or None, "point_index": _as_int(point_index),
            "expect_count": expect, "check_type": mode,
            "result_dir": evidence.target_dir(pid, point_index, jid),
        }, "status": self.status()}

    def cancel_job(self):
        """手动取消当前任务（等同 stop，但发一条 job 取消事件）。"""
        with self._lock:
            jid = self.job.get("id") if self.job else None
        r = self.stop()
        if jid:
            self._emit_sse({"type": "job_cancelled", "job_id": jid})
        return r

    @staticmethod
    def list_jobs():
        """列出已落盘的任务/计划结果，按修改时间倒序。

        目录可能有一层（`<job_id>/`）或两层（`<plan_id>/pt<下标>/`），
        所以递归走一遍而不是只列一级目录。

        多模型同时识别时每个模型各写一份 `result.<模型>.json`（主模型另写一份
        `result.json`）：这里都要列出来，客户端在窗口收口（板端 `_plan_flush`）后
        按 `task` 找**自己那个模型**的数量结论（否则只有主模型的结论看得到，其他
        模型的告警 / 标记视频永远补不上）。历史副本 `result_<时间戳>.json` 不列。
        """
        root = config.DETECT_JOBS_DIR
        out = []
        if not os.path.isdir(root):
            return {"count": 0, "jobs": out}
        for dirpath, _dirnames, filenames in os.walk(root):
            for name in sorted(filenames):
                if not (name == "result.json"
                        or (name.startswith("result.") and name.endswith(".json"))):
                    continue
                rp = os.path.join(dirpath, name)
                try:
                    with open(rp, "r", encoding="utf-8") as f:
                        data = json.load(f)
                    data["_mtime"] = os.path.getmtime(rp)
                    data["_dir"] = dirpath
                    data["_file"] = name
                    out.append(data)
                except Exception:
                    continue
        out.sort(key=lambda x: x.get("_mtime", 0), reverse=True)
        return {"count": len(out), "jobs": out}

    def _proc_alive(self):
        """推理进程都活着吗（`status.running` 与 `start()` 的判据必须一致）。

        云端槽没有本地进程（worker 线程常驻），只检查本地槽的进程；全是云端模型时
        只要还有槽在就算活着（worker 由 stop 收口）。
        """
        with self._lock:
            slots = list(self._procs)
        if not slots:
            return False
        local = [s for s in slots if (s.get("engine") or "local") != "cloud"]
        return all(self._slot_alive(s) for s in local)

    @staticmethod
    def _close_slot(slot):
        """让一个推理进程退出（QUIT → 3s 不走走 kill）；云端 worker 线程也停掉。

        混合槽（`hybrid`）两者都有：先停云端 worker，再 QUIT 本地推理进程。
        只碰进程 / worker，不碰抓帧/画框。
        """
        cloud = slot.get("cloud") or {}
        stop = cloud.get("stop")
        wake = cloud.get("wake")
        if stop is not None:
            stop.set()
        if wake is not None:
            wake.set()
        thread = cloud.get("thread")
        if thread is not None and thread is not threading.current_thread():
            thread.join(timeout=2)
        proc = slot.get("proc")
        if not proc:
            slot["proc"] = None
            return
        try:
            proc.stdin.write("QUIT\n")
            proc.stdin.flush()
        except Exception:
            pass
        try:
            proc.wait(timeout=3)
        except Exception:
            try:
                proc.kill()
            except Exception:
                pass
        slot["proc"] = None

    def _cleanup_procs(self):
        with self._lock:
            slots = list(self._procs)
            self._procs = []
            pool = self._pool
            self._pool = None
        for slot in slots:
            self._close_slot(slot)
        if pool is not None:
            try:
                pool.shutdown(wait=False)
            except Exception:
                pass
        if self._log_fh:
            try:
                self._log_fh.close()
            except Exception:
                pass
            self._log_fh = None

    def stop(self):
        """停识别（对外入口）：与 [`start`] 互斥，见 `_lifecycle`。"""
        with self._lifecycle:
            return self._stop()

    def _stop(self):
        # 航点计划：先把还在采样的命中收尾（存证 + 数量核对 + plan_hit），再关流。
        # 必须放在 stop_grabbers 之前：此时推理配置（场景/类别/相机）还没被清。
        self._plan_flush("识别结束")
        was = self.state
        with self._lock:
            self.state = "stopped"
            self.error = ""
            self.plan = None
            self.plans = {}
        self._stop_evt.set()
        self._stop_grabbers()
        # 关掉板端画框编码器，preview 流随之消失，前端把卡片切回干净流
        try:
            osd.stop()
        except Exception:
            pass
        # 调度线程内部出错时也会调用 stop()，不能 join 自己
        if (self._sched and self._sched.is_alive()
                and self._sched is not threading.current_thread()):
            self._sched.join(timeout=2)
        self._cleanup_procs()
        with self._lock:
            self.model = {}
            self._task_info = None
            self._task_infos = {}
            self._task_stats = {}
            self.cfg["models"] = []
            self.cfg["engine"] = "local"
            self.cfg["model"] = None
        # 发一条全局清空事件，前端立即擦掉所有残留框并切回干净流
        self._emit_sse({"type": "detect_clear", "osd": osd.status()})
        if was != "stopped":
            self._emit_sse({"type": "detect_state", "running": False})
        return {"ok": True, "status": self.status()}

    def configure(self, task=None, labels=None, conf=None, cams=None, fps=None,
                  plan_id=None, point_index=None, expect_count=None, check_type=None,
                  media_dir=None, save_frames=None, capture_enabled=None, models=None,
                  scope=None, leg_alert_interval=None, leg_min_box_ratio=None,
                  engine=None, model=None, label_notes=None, leg_near_zone=None,
                  leg_near_fraction=None, leg_box_ratio_enabled=None,
                  leg_max_box_ratio=None):
        """运行中热更新（对外入口）：与 [`start`] / [`stop`] 互斥。"""
        with self._lifecycle:
            return self._configure(task, labels, conf, cams, fps, plan_id, point_index,
                                   expect_count, check_type, media_dir, save_frames,
                                   capture_enabled, models, scope=scope,
                                   leg_alert_interval=leg_alert_interval,
                                   leg_min_box_ratio=leg_min_box_ratio, engine=engine,
                                   model=model, label_notes=label_notes,
                                   leg_near_zone=leg_near_zone,
                                   leg_near_fraction=leg_near_fraction,
                                   leg_box_ratio_enabled=leg_box_ratio_enabled,
                                   leg_max_box_ratio=leg_max_box_ratio)

    def _configure(self, task=None, labels=None, conf=None, cams=None, fps=None,
                   plan_id=None, point_index=None, expect_count=None, check_type=None,
                   media_dir=None, save_frames=None, capture_enabled=None, models=None,
                   scope=None, leg_alert_interval=None, leg_min_box_ratio=None,
                   engine=None, model=None, label_notes=None, leg_near_zone=None,
                   leg_near_fraction=None, leg_box_ratio_enabled=None,
                   leg_max_box_ratio=None):
        """运行中热更新：类别/阈值零成本；换场景走 SWITCH；改摄像头/帧率重启抓帧。

        `models`（新）：一个航点配了几个「AI 识别」模型。集合变了就**重启识别**
        （多进程没法靠 `SWITCH` 增量加），集合没变就只更新各模型的类别 / 阈值 / 计划
        —— 客户端每个航点开窗都会带一份完整模型列表，这是常态路径。

        `plan_id` 不为 None 时顺便登记/清掉航点计划（空串 = 清），这样「操作员
        已经开着识别」时也能用 `/api/detect/config` 带上计划，不必重启识别。
        """
        # 「运行中」要跟 `/api/detect/status`、`/api/detect/start` 同一个判据：
        # 进程没了就不是运行中（否则热更新回 ok、实际上什么都不会跑，
        # 客户端也就不会改走 `/api/detect/start` 重起）。
        if self.state != "running" or not self._proc_alive():
            return {"ok": False, "error": "识别未运行，请先点「开始识别」"}
        want = None
        effective_models = models
        with self._lock:
            current_specs = self._model_specs()
            current_primary_engine = (current_specs[0].get("engine") or "local")
        # 实时视频面板只发顶层 engine/model（不带 models）：引擎或云端模型变了就按
        # 单模型重建（云端 worker ↔ 本地 RKNN 进程不能原地热切；模型换了 worker 也
        # 要重建，否则还在用旧模型发请求）。
        if effective_models is None and len(current_specs) == 1:
            cur = current_specs[0]
            next_engine = (_norm_engine(engine) if engine is not None
                           else _norm_engine(current_primary_engine))
            cur_model = cloud_ai.resolve_model(cur.get("model"))
            next_model = (cloud_ai.resolve_model(model) if model is not None
                          else cur_model)
            engine_changed = (engine is not None
                              and next_engine != _norm_engine(current_primary_engine))
            model_changed = (next_engine in ("cloud", "hybrid")
                             and next_model != cur_model)
            if engine_changed or model_changed:
                effective_models = [{
                    "task": task or cur.get("task") or self.cfg["task"],
                    "labels": labels if labels is not None else cur.get("labels"),
                    "conf": conf if conf is not None else cur.get("conf"),
                    "check_type": check_type if check_type is not None else cur.get("check_type"),
                    "expect_count": expect_count if expect_count is not None else cur.get("expect_count"),
                    "cams": list(cur.get("cams") or []),
                    "label_notes": (label_notes if label_notes is not None
                                    else cur.get("label_notes")),
                    "engine": next_engine,
                    "model": (next_model if next_engine in ("cloud", "hybrid")
                              else None),
                }]
        # 云端模型换场景：不能用本地进程的 `SWITCH`，按新场景重建 worker。
        if (effective_models is None and task and task != self.cfg["task"]
                and (current_primary_engine in ("cloud", "hybrid")
                     or _norm_engine(engine or "") in ("cloud", "hybrid"))):
            effective_models = [{
                "task": task,
                "labels": None,          # 换场景后类别重置为全部（同本地 SWITCH 口径）
                "conf": conf,
                "check_type": check_type,
                "expect_count": expect_count,
                "cams": [],
                "label_notes": (label_notes if label_notes is not None
                                else current_specs[0].get("label_notes")),
                "engine": engine or current_primary_engine,
                "model": (model if model is not None
                          else current_specs[0].get("model")),
            }]
        if effective_models is not None:
            want, err = self._norm_models(effective_models, task, labels, conf,
                                          expect_count=expect_count,
                                          check_type=check_type, engine=engine,
                                          model=model, label_notes=label_notes)
            if want is None:
                return {"ok": False, "error": err}
            with self._lock:
                current = [(s["task"], list(s.get("cams") or []),
                            s.get("engine") or "local",
                            cloud_ai.resolve_model(s.get("cloud_model"))
                            if (s.get("engine") or "local") != "local" else None)
                           for s in self._procs]
            if ([(w["task"], list(w.get("cams") or []),
                  w.get("engine") or "local",
                  w.get("model") if (w.get("engine") or "local") != "local" else None)
                 for w in want] != current):
                # 模型集合 / 相机 / 推理引擎变了（换航点 / 换动作）→ 重建器。
                # `_lifecycle` 是 RLock，这里可以直接调 stop/start。
                self.stop()
                return self._start(task, labels, conf, cams, fps, plan_id,
                                   point_index, expect_count, check_type,
                                   media_dir, save_frames, capture_enabled,
                                   effective_models, scope=scope,
                                   leg_alert_interval=leg_alert_interval,
                                   leg_min_box_ratio=leg_min_box_ratio,
                                   engine=engine, model=model,
                                   label_notes=label_notes,
                                   leg_near_zone=leg_near_zone,
                                   leg_near_fraction=leg_near_fraction,
                                   leg_box_ratio_enabled=leg_box_ratio_enabled,
                                   leg_max_box_ratio=leg_max_box_ratio)
            # 同一批模型：类别 / 阈值是 Python 侧过滤 + C++ 粗筛，零成本热更新
            by_task = {w["task"]: w for w in want}
            with self._lock:
                for slot in self._procs:
                    spec = by_task.get(slot["task"])
                    if not spec:
                        continue
                    slot["labels"] = spec["labels"]
                    slot["conf"] = spec["conf"]
                    slot["label_notes"] = dict(spec.get("label_notes") or {})
            for spec in want:
                with self._lock:
                    slot = next((s for s in self._procs
                                 if s["task"] == spec["task"]), None)
                if slot is not None and slot.get("engine") != "cloud":
                    self._request_on(slot, "CONF %s" % spec["conf"])
            with self._lock:
                self.cfg["labels"] = want[0]["labels"]
                self.cfg["conf"] = want[0]["conf"]
                self.cfg["engine"] = want[0].get("engine") or "local"
                self.cfg["model"] = want[0].get("model")
                self.cfg["label_notes"] = dict(want[0].get("label_notes") or {})
                self.cfg["models"] = [{"task": w["task"], "labels": w["labels"],
                                       "conf": w["conf"],
                                       "label_notes": dict(w.get("label_notes") or {}),
                                       "engine": w.get("engine") or "local",
                                       "model": w.get("model"),
                                       "cams": list(w.get("cams") or [])}
                                      for w in want]
        if plan_id is not None:
            self._plan_set(plan_id, point_index, expect_count, check_type,
                           media_dir=media_dir, save_frames=save_frames,
                           capture_enabled=capture_enabled,
                           models=([{"task": w["task"], "labels": w["labels"],
                                     "conf": w["conf"],
                                     "label_notes": dict(w.get("label_notes") or {}),
                                     "engine": w.get("engine") or "local",
                                     "model": w.get("model"),
                                     "check_type": w.get("check_type"),
                                     "expect_count": w.get("expect_count"),
                                     "cams": list(w.get("cams") or []),
                                     "leg_min_box_ratio": w.get("leg_min_box_ratio"),
                                     "leg_max_box_ratio": w.get("leg_max_box_ratio"),
                                     "leg_box_ratio_enabled": w.get("leg_box_ratio_enabled"),
                                     "leg_near_zone": w.get("leg_near_zone"),
                                     "leg_near_fraction": w.get("leg_near_fraction"),
                                     "leg_alert_interval": w.get("leg_alert_interval")}
                                    for w in want] if want is not None else None),
                           scope=scope, leg_alert_interval=leg_alert_interval,
                           leg_min_box_ratio=leg_min_box_ratio,
                           leg_near_zone=leg_near_zone,
                           leg_near_fraction=leg_near_fraction,
                           leg_box_ratio_enabled=leg_box_ratio_enabled,
                           leg_max_box_ratio=leg_max_box_ratio)
        with self._lock:
            old = dict(self.cfg)
        switched = False

        if task and task != old["task"]:
            info = _find_task(task)
            if not info or not info["ok"]:
                return {"ok": False, "error": "场景 %s 不可用" % task}
            with self._lock:
                primary_slot = next((s for s in self._procs
                                     if (s.get("engine") or "local") != "cloud"), None)
            if primary_slot is None:
                # 云端模型不走本地 SWITCH：task 变化已在上面按新场景重建。
                switched = False
            else:
                resp = self._request_on(primary_slot, "SWITCH %s" % task, timeout=30)
                if not resp.get("ok"):
                    self._fail("切换场景失败: %s" % resp.get("error"))
                    self.stop()
                    return {"ok": False, "error": self.error}
                ok, err, warns = self._check_contract(resp.get("model") or {}, info)
                if not ok:
                    self._fail(err)
                    self.stop()
                    return {"ok": False, "error": err}
                with self._lock:
                    self.cfg["task"] = task
                    self.cfg["labels"] = None      # 换场景后类别勾选重置为全选
                    self._task_info = info
                    self.model = resp.get("model") or {}
                    self.warnings = warns
                    self.stats = {}
                switched = True

        with self._lock:
            # 换场景当次忽略前端传来的 labels：它可能属于旧场景，套到新场景会全部过滤掉
            if labels is not None and not switched:
                self.cfg["labels"] = list(labels) if labels else None
            if conf is not None:
                self.cfg["conf"] = float(conf)
            new_cams = self._norm_cams(cams if cams is not None else old["cams"])
            # 模型自己的识别相机（`models[*].cams`）必须在抓帧列表里：热更新只带了
            # 窗口级 cams（老客户端）时，不能把右前 / 右后那几路停掉。
            for slot in self._procs:
                for cam in slot.get("cams") or []:
                    if cam not in new_cams:
                        new_cams.append(cam)
            new_fps = max(1, min(config.DETECT_FPS_MAX,
                                 int(fps if fps is not None else old["fps"])))
            self.cfg["cams"] = new_cams
            self.cfg["fps"] = new_fps
            changed = (new_cams != old["cams"] or new_fps != old["fps"])
            cam_changed = (new_cams != old["cams"])

        if changed:
            self._stop_grabbers()
            self._start_grabbers()
        # 运行中换 AI 目标路：preview 编码器要换输入源，重启一次即可，
        # 前端仍盯着同一个 preview path，不需要重新协商 WHEP。
        if cam_changed:
            try:
                osd.stop()
                osd.start(new_cams[0])
            except Exception as e:
                print("[detect] 切换 AI 路时板端画框重启失败: %s" % e, flush=True)
        # 自定义标签说明 / 类别热更新（同一批模型）：云端 worker 下一帧就用新说明
        if label_notes is not None or labels is not None:
            notes = (_norm_label_notes(label_notes) if label_notes is not None
                     else None)
            with self._lock:
                for slot in self._procs:
                    if notes is not None:
                        slot["label_notes"] = dict(notes)
                    elif labels is not None:
                        # 没传新说明时按已有标签保留，避免换类别把说明清空
                        slot["label_notes"] = dict(slot.get("label_notes") or {})
                if notes is not None:
                    self.cfg["label_notes"] = dict(notes)
                    for item in self.cfg.get("models") or []:
                        item["label_notes"] = dict(notes)
        return {"ok": True, "status": self.status()}

    def once(self, cam=None, task=None, conf=None, labels=None):
        """[调试接口，网页已不暴露] 抓当前帧识别一次。
        检测未开启时走一次性 CLI，不启动常驻服务；场景/类别/阈值临时套用，
        不改运行配置。仅供排错（例如不启常驻验证模型是否能加载）。
        """
        cam = self._norm_cams(cam or config.DETECT_DEFAULT_CAM)[0]
        if cam not in config.CAMERAS:
            return {"ok": False, "error": "不支持的摄像头 %s" % cam}
        path, err = self._grab_once(cam)
        if err:
            return {"ok": False, "error": err}
        if not os.path.isfile(BIN) or not os.access(BIN, os.X_OK):
            return {"ok": False, "error": "找不到可执行程序 %s" % BIN}

        with self._lock:
            cur_task = self.cfg["task"] or (scan_tasks()["tasks"][0]["task"]
                                            if scan_tasks()["tasks"] else "")
        task = task or cur_task
        info = _find_task(task)
        if not info:
            return {"ok": False, "error": "未找到场景 %s" % task}
        if not info["ok"]:
            return {"ok": False, "error": "场景 %s 未通过校验" % task}

        with self._lock:
            slot = self._procs[0] if self._procs else None
        if self.state == "running" and slot is not None:
            with self._seq_lock:
                self._seq += 1
                seq = self._seq
            resp = self._request_on(slot, "DETECT %d %s" % (seq, path), timeout=20)
            if not resp.get("ok"):
                return {"ok": False, "error": resp.get("error") or "推理失败"}
            self._emit(cam, slot, resp, time.time())
            return {"ok": True, "boxes": len(resp.get("boxes") or []),
                    "infer_ms": resp.get("infer_ms")}

        # 常驻服务未运行：一次性 CLI。--conf 给很低的值做粗筛，
        # 精确阈值由 _emit 按前端选择过滤，避免 C++ 提前把低分框丢掉。
        cmd = [BIN, "--task", task, "--models-root", MODELS_DIR,
               "--conf", "0.05", "--input", path, "--json"]
        try:
            r = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                               text=True, timeout=40, cwd=os.path.dirname(BIN) or None)
        except Exception as e:
            return {"ok": False, "error": "一次性推理失败: %s" % e}
        lines = (r.stdout or "").strip().splitlines()
        try:
            resp = json.loads(lines[-1]) if lines else {}
        except Exception:
            return {"ok": False, "error": "推理输出不是合法 JSON: %s" % (r.stdout or "")[:120]}
        if not resp.get("frame"):
            return {"ok": False, "error": "推理未返回有效结果（检查 serve.log）"}

        # 一次性 CLI 只跑一个模型：用一个临时 slot 让 `_emit` 的过滤/映射走同一条路
        with self._lock:
            saved = dict(self.cfg)
            saved_info = self._task_info
            self.cfg["task"] = task
            if conf is not None:
                self.cfg["conf"] = float(conf)
            self.cfg["labels"] = list(labels) if labels else None
            self._task_info = info
            temp_slot = {"task": task, "info": info,
                         "labels": list(labels) if labels else None,
                         "conf": float(conf if conf is not None else self.cfg["conf"])}
        try:
            self._emit(cam, temp_slot, resp, time.time())
        finally:
            with self._lock:
                self.cfg = saved
                self._task_info = saved_info
        return {"ok": True, "boxes": len(resp.get("boxes") or []),
                "infer_ms": resp.get("infer_ms")}

    def status(self):
        with self._lock:
            slots = list(self._procs)
            local_slots = [s for s in slots if (s.get("engine") or "local") != "cloud"]
            proc_alive = (bool(slots) and all(
                s.get("proc") is not None and s["proc"].poll() is None
                for s in local_slots))
            models = [{
                "task": s["task"],
                "engine": s.get("engine") or "local",
                "labels": s.get("labels"),
                "conf": s.get("conf"),
                "label_notes": dict(s.get("label_notes") or {}),
                # 每个模型自己的识别相机（路线动作 `aiCameras`）；空 = 不限路
                "cams": list(s.get("cams") or []),
                "model": dict(s.get("model") or {}),
                "warnings": list(s.get("warnings") or []),
                "alive": ((s.get("engine") or "local") == "cloud"
                          or (s.get("proc") is not None and s["proc"].poll() is None)),
                # 云端模型最后一次错误 / 调用统计（排障用；hybrid 也挂云端 worker）
                "cloud": ({
                    "error": (s.get("cloud") or {}).get("error") or "",
                    "calls": int((s.get("cloud") or {}).get("calls") or 0),
                    "last_called_at": (s.get("cloud") or {}).get("last_called_at") or 0,
                    "last_infer_ms": (s.get("cloud") or {}).get("last_infer_ms"),
                    "model": ((s.get("cloud") or {}).get("model")
                              or cloud_ai.resolve_model(s.get("cloud_model"))),
                } if (s.get("cloud") or (s.get("engine") or "local") == "cloud") else None),
                "stats": dict(self._task_stats.get(s["task"]) or {}),
                "plan": self._plan_summary(self.plans.get(s["task"])),
            } for s in slots]
            grab = {c: {"has_frame": bool(s.get("frame")),
                        "error": s.get("error") or ""}
                    for c, s in self._grabbers.items()}
            return {
                "running": self.state == "running" and proc_alive,
                "state": self.state,
                # 进程真实存活：排查「running=false 但 /start 说已在运行」时看它
                "proc_alive": proc_alive,
                # 当前推理引擎（实时视频面板回填）：local / cloud / hybrid
                "engine": (self.cfg.get("engine") or "local"),
                # 当前云端模型名（实时视频面板回填；空串 = 板端默认）
                # ⚠️ 别叫 `model`：下面那个 `model` 是本地 RKNN 模型元数据（dict）
                "cloud_model": (self.cfg.get("model") or ""),
                # 云端推理引擎配置快照（不含 key）
                "cloud": cloud_ai.public_info(),
                # 同时识别的模型（一个模型一个推理进程）；空 = 没在跑
                "models": models,
                "multi_model": True,
                "multi_model_max": max(1, int(config.DETECT_MAX_MODELS)),
                "task": self.cfg["task"],
                "labels": self.cfg["labels"],
                "conf": self.cfg["conf"],
                "label_notes": dict(self.cfg.get("label_notes") or {}),
                "cams": list(self.cfg["cams"]),
                # `cams` = **真正在跑**的那几路（可能是操作员在网页上手动选的）；
                # 下面这个 `default_cam` 只是环境变量里的默认值，**不要拿它当当前路**
                # （平台/客户端曾经按它下发 cams，每次开窗把操作员切到的背包相机改回
                # dogcam —— 挡住机器狗前置时 AI 就是一直黑画面）。
                "fps": self.cfg["fps"],
                "model": dict(self.model),
                "warnings": list(self.warnings),
                "stats": {k: dict(v) for k, v in self.stats.items()},
                "grabbers": grab,
                "bin": BIN,
                "bin_exists": os.path.isfile(BIN) and os.access(BIN, os.X_OK),
                "models_dir": MODELS_DIR,
                "events_file": EVENTS_FILE,
                "serve_log": SERVE_LOG,
                "error": self.error,
                # 多路分时（版本 3）：single_cam=false 表示前端允许多选
                "single_cam": bool(config.DETECT_SINGLE_CAM),
                "multi_cam": not config.DETECT_SINGLE_CAM,
                "allowed_cams": list(config.DETECT_ALLOWED_CAMS),
                # 默认路（`DETECT_DEFAULT_CAM`）：只在请求里根本不带 `cams` 时兜底。
                # 航点 / 航段的「用哪几路」由路线动作 `aiCameras`（多选）决定，见 config.py。
                "default_cam": config.DETECT_DEFAULT_CAM,
                "preview_stream": config.OSD_STREAM,
                "osd": osd.status(),
                # 框上文字的格式，平台 / 前端可据此解释 box["text"]
                # 示例与 _emit() 的拼接规则保持一致，开关/单位变了状态栏也跟着变
                "label_format": {
                    "lang": "zh",
                    "show_count": bool(config.DETECT_SHOW_COUNT),
                    "show_conf": bool(config.DETECT_SHOW_CONF),
                    "unit": config.DETECT_LABEL_UNIT,
                    "example": " ".join(x for x in (
                        "火焰",
                        ("3" + config.DETECT_LABEL_UNIT) if config.DETECT_SHOW_COUNT else "",
                        "0.90" if config.DETECT_SHOW_CONF else "",
                    ) if x),
                },
                # 狗前置链路：前端据此解释「机器狗前置卡片为什么没画面 / AI 目标为何被改」
                "relay": relay.status(),
                # 版本 3：当前任务快照（job=None 表示普通常驻识别）
                "job": ({
                    "id": self.job["id"],
                    "task": self.job.get("task"),
                    "cams": list(self.job.get("cams") or []),
                    "duration": self.job["duration"],
                    "streak": self.job["streak"],
                    "elapsed_s": round(time.monotonic() - self.job["t_start"], 2),
                    "hits": dict(self._job_hits),
                    "plan_id": self.job.get("plan_id"),
                    "point_index": self.job.get("point_index"),
                    "expect_count": self.job.get("expect_count"),
                    "result_dir": evidence.target_dir(
                        self.job.get("plan_id"), self.job.get("point_index"),
                        self.job["id"]),
                } if self.job else None),
                # 版本 4：航点计划快照（plan=None 表示当前不是计划模式）
                "plan": self._plan_summary(self.plan),
                # 多模型：每个模型一份计划（各自的检查数量 / 未检出结论）
                "plans": [self._plan_summary(p) for p in self.plans.values()],
            }

    @staticmethod
    def _plan_summary(plan):
        if not plan:
            return None
        return {
            "plan_id": plan["id"],
            "task": plan.get("task"),
            "point_index": plan.get("point_index"),
            "check_type": plan.get("check_type"),
            "expect_count": plan.get("expect_count"),
            "cams": list(plan.get("cams") or []),
            "done": bool(plan.get("done")),
            "sampling": bool(plan.get("sampling")),
            "elapsed_s": round(time.monotonic() - plan["t_start"], 2),
            "dir": evidence.plan_dir(plan["id"], plan.get("point_index")),
        }


manager = DetectManager()
