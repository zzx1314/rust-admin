"""云端视觉大模型识别引擎（阿里云 DashScope OpenAI 兼容接口）。

用于 AI 识别的「推理验证」：路线动作 / 实时视频里每个「AI 识别」可以选推理引擎
（`engine = local | cloud`）。`local` 走板端 RKNN 模型进程；`cloud` 复用同一个
场景的类别目录，把抓到的帧发到云端视觉大模型（默认 `qwen3.8-omni-flash`，
可用 `DASHSCOPE_MODELS` 配多个候选、每个动作 / 实时视频面板各自选择，如
`deepseek-v4.1-flash-1214`），
把模型返回的 JSON 转成与 RKNN 完全相同的 `detect` / `plan_hit` 证据格式，
所以告警、数量核对、存证图、媒体归档都不用改。

配置（`config.py`，都可用环境变量覆盖）：
  DASHSCOPE_API_KEY       API Key（敏感，别写进仓库；也可以放 `backend/dashscope_api_key`）
  DASHSCOPE_API_KEY_FILE  key 文件路径（默认 backend/dashscope_api_key，600 权限）
  DASHSCOPE_API_URL       OpenAI 兼容 base url（默认用户现场 workspace 地址）
  DASHSCOPE_MODEL         默认模型名（默认 qwen3.8-omni-flash）
  DASHSCOPE_MODELS        可选模型清单（逗号分隔；云端引擎动作 / 页面下拉用）
  DASHSCOPE_ENABLE_THINKING 是否让云端模型思考（默认 0/关：请求体顶层带
                          enable_thinking=false；DashScope 的非标准字段，
                          OpenAI SDK 里对应 extra_body）
  DASHSCOPE_TIMEOUT_SECS  单次请求超时（秒）
  DASHSCOPE_MIN_INTERVAL_SECS 两次云端请求的最小间隔（秒，板端节流）

失败安全：网络 / 鉴权 / 解析失败只记日志并返回 0 个框，**不抛异常、不影响本地模型
和巡检任务**；状态接口 `/api/detect/status` 的 `cloud` / `models[*].cloud` 会带
最后一次错误原因（不泄露 key）。
"""
import base64
import json
import os
import re
import time
import urllib.error
import urllib.request

import config

_LAST_LOG = {"msg": "", "at": 0.0}


def api_key():
    """Key 优先级：环境变量 > config.DASHSCOPE_API_KEY > backend/dashscope_api_key 文件。"""
    env = (os.getenv("DASHSCOPE_API_KEY") or "").strip()
    if env:
        return env
    cfg = str(getattr(config, "DASHSCOPE_API_KEY", "") or "").strip()
    if cfg:
        return cfg
    path = str(getattr(config, "DASHSCOPE_API_KEY_FILE", "") or "").strip()
    if path:
        try:
            with open(path, "r", encoding="utf-8") as f:
                text = f.read().strip()
            if text:
                return text
        except OSError:
            pass
    return ""


DEFAULT_MODEL = "qwen3.8-omni-flash"


def default_model():
    """默认云端模型（`DASHSCOPE_MODEL`，空则取清单第一个 / 兜底常量）。"""
    text = str(getattr(config, "DASHSCOPE_MODEL", "") or "").strip()
    if text:
        return text
    models = configured_models()
    return models[0] if models else DEFAULT_MODEL


def configured_models():
    """可选模型清单：`DASHSCOPE_MODELS` ∪ `DASHSCOPE_MODEL`（默认排最前、去重）。"""
    out = []
    for item in [str(getattr(config, "DASHSCOPE_MODEL", "") or "").strip()] + list(
            getattr(config, "DASHSCOPE_MODELS", None) or []):
        name = str(item or "").strip()
        if name and name not in out:
            out.append(name)
    return out or [DEFAULT_MODEL]


def resolve_model(value=None):
    """把请求里的模型名归一成真正要调用的模型。

    - 空 / 非字符串 → 板端默认模型；
    - 显式指定（平台路线动作 / 实时视频面板选的 `model`）→ 原样使用（不静默换成别的
      模型；不可用就让接口回 `cloud_error` 暴露出来），只做 trim + 长度限制。
    """
    text = value.strip() if isinstance(value, str) else ""
    if not text:
        return default_model()
    return text[:120]


def max_tokens_for(model):
    """这个模型的输出 token 预算。

    推理模型（deepseek 等）会先输出一大段 `reasoning_content`，共用 `max_tokens`；
    512 时正文还没开始就被 `length` 截断（2026-12 实测 content 为空），要抬高。
    """
    base = int(getattr(config, "DASHSCOPE_MAX_TOKENS", 1024))
    name = str(model or "").lower()
    if "deepseek" in name or "reason" in name or "thinking" in name:
        base = max(base, int(getattr(config, "DASHSCOPE_REASONING_MIN_TOKENS", 3072)))
    return max(1, base)


def public_info():
    """给 `/api/detect/tasks` / `/api/detect/status` 的云端引擎信息（**绝不含 key**）。"""
    has_key = bool(api_key())
    return {
        "provider": "dashscope",
        "engine": "cloud",
        "model": default_model(),
        # 页面「云端模型」下拉用；`model` 是默认值，老前端只认它。
        "models": configured_models(),
        "label": "云端视觉大模型（阿里云 DashScope）",
        "hybrid_high_conf": float(getattr(config, "DASHSCOPE_HYBRID_HIGH_CONF", 0.75)),
        "available": has_key,
        "error": "" if has_key else (
            "板端未配置 DASHSCOPE_API_KEY（环境变量或 backend/dashscope_api_key 文件）；"
            "云端推理引擎不可用"
        ),
    }


def _note_error(msg):
    """错误日志限流：同样的话 60s 内只打一次，避免 4G 断网时刷屏。"""
    now = time.monotonic()
    if _LAST_LOG["msg"] == msg and now - _LAST_LOG["at"] < 60:
        return
    _LAST_LOG["msg"] = msg
    _LAST_LOG["at"] = now
    print("[cloud_ai] %s" % msg, flush=True)


def jpeg_size(data):
    """从 JPEG 字节里读 (width, height)，不依赖 Pillow / ffprobe。"""
    if not isinstance(data, (bytes, bytearray)) or len(data) < 4:
        return 0, 0
    if data[0] != 0xFF or data[1] != 0xD8:
        return 0, 0
    i = 2
    n = len(data)
    while i + 3 < n:
        if data[i] != 0xFF:
            i += 1
            continue
        # 跳过填充的 0xFF
        while i < n and data[i] == 0xFF:
            i += 1
        if i >= n:
            break
        marker = data[i]
        i += 1
        if marker in (0xD8, 0xD9) or 0xD0 <= marker <= 0xD7 or marker == 0x01:
            continue
        if i + 1 >= n:
            break
        seg_len = (data[i] << 8) | data[i + 1]
        if seg_len < 2:
            break
        # SOF0..SOF3 / SOF5..SOF7 / SOF9..SOF11 / SOF13..SOF15
        if marker in (0xC0, 0xC1, 0xC2, 0xC3, 0xC5, 0xC6, 0xC7,
                      0xC9, 0xCA, 0xCB, 0xCD, 0xCE, 0xCF):
            if i + 6 < n:
                height = (data[i + 3] << 8) | data[i + 4]
                width = (data[i + 5] << 8) | data[i + 6]
                return width, height
            break
        i += seg_len
    return 0, 0


def _selected_labels(info, labels):
    """这个动作要识别的类别：过滤掉 ignored；动作没勾（空）时用场景全部类别。

    云端 / 混合模式允许操作员手动输入板端模型包之外的标签（`labels` 里带未知
    名字）：那些标签没有目录元数据，按原样合成一条（`name` = `zh` = 输入值）
    写进提示词和允许集合，云端视觉大模型可以认任意类别。
    """
    all_labels = [
        item for item in (info.get("labels") or [])
        if isinstance(item, dict) and item.get("name") and not item.get("ignored")
    ]
    wanted = [str(item).strip() for item in (labels or []) if str(item).strip()]
    if not wanted:
        return all_labels
    by_name = {}
    by_lower = {}
    for item in all_labels:
        name = str(item.get("name") or "").strip()
        if not name:
            continue
        by_name[name] = item
        by_lower[name.lower()] = item
    out = []
    seen = set()
    for raw in wanted:
        item = by_name.get(raw) or by_lower.get(raw.lower())
        if item is not None:
            name = str(item.get("name") or "").strip()
            if name and name.lower() not in seen:
                seen.add(name.lower())
                out.append(item)
            continue
        # 自定义标签：模型包目录里没有这个类，按输入原样使用
        name = raw[:64]
        if name.lower() not in seen:
            seen.add(name.lower())
            out.append({"name": name, "zh": name})
    return out


def _norm_label_notes(notes):
    """自定义标签说明：{标签名: 补充说明}，trim / 去空 / 限长，查找时忽略大小写。"""
    out = {}
    if not isinstance(notes, dict):
        return out
    for key, value in notes.items():
        name = str(key or "").strip()
        text = value.strip() if isinstance(value, str) else ""
        if name and text:
            out[name.lower()] = text[:160]
    return out


def _label_note(notes, item):
    """给一个类别找补充说明（英文 name / 中文 zh 都认，忽略大小写）。"""
    if not notes:
        return ""
    name = str(item.get("name") or "").strip()
    zh = str(item.get("zh") or name).strip()
    for key in (name, zh):
        if key and key.lower() in notes:
            return notes[key.lower()]
    return ""


def _one_line_reason(raw):
    """把模型给的判断原因压成一行（去换行 / 多余空白，**不限制字数**）。

    判断原因要一句话总结本帧**所有**检出（多处位置 / 数量 / 状态都要写到），
    以前 30 字提示词 + 120 字硬截断会把后面几处描述切掉，所以这里不再截断。
    """
    if not isinstance(raw, str):
        return ""
    return re.sub(r"\s+", " ", raw).strip().strip("「」\"'“”")


def build_prompt(info, labels, label_notes=None):
    """把场景类别（英文 name + 中文 zh + 自定义标签说明）写进提示词，要求严格 JSON。"""
    items = _selected_labels(info, labels)
    notes = _norm_label_notes(label_notes)
    lines = []
    for item in items:
        name = str(item.get("name") or "").strip()
        zh = str(item.get("zh") or name).strip()
        note = _label_note(notes, item)
        if note:
            lines.append('- "%s"（中文：%s；类别说明：%s）' % (name, zh, note))
        else:
            lines.append('- "%s"（中文：%s）' % (name, zh))
    label_block = "\n".join(lines) if lines else "- （没有可用类别，返回空数组）"
    return (
        "你是视觉目标检测模型。请只识别下面列出的类别，不要输出列表之外的类别；"
        "类别说明是判定该标签的依据：\n"
        f"{label_block}\n\n"
        "请严格只输出一个 JSON 对象，不要 Markdown 代码块，不要解释。格式：\n"
        '{"reason":"本帧所有检出的整体判断原因",'
        '"detections":[{"label":"类别英文名","confidence":0.9,'
        '"box":[x1,y1,x2,y2],"reason":"该处检出的判断原因"}]}\n'
        "要求：\n"
        "1. label 必须使用上面给出的英文名；\n"
        "2. box 为归一化坐标，范围 0~1，左上角为原点 [x1,y1,x2,y2]；\n"
        "3. 同一类别有多个实例就输出多条，每条都要有自己的 box；\n"
        "4. 顶层 reason 字段必须是**一句话总结本帧所有检出**（中文）：哪几个类别、"
        "每一处的位置 / 数量 / 状态都要覆盖，不能只描述其中一处；不限制字数，"
        "不要截断，把判定依据说完整；\n"
        "5. 每条检出的 reason 字段说明**这一处**的判断原因（中文）：同一类别有多个"
        "实例时，每处分别写清自己的位置和状态，不要复用同一句，也不限制字数；\n"
        "6. 没有发现任何目标就输出 {\"reason\":\"\",\"detections\":[]}。"
    )


def _extract_content(text):
    """从 OpenAI 兼容响应（SSE 流式或普通 JSON）里取文本内容。"""
    stripped = text.lstrip()
    if stripped.startswith("data:") or "\ndata:" in text:
        chunks = []
        for line in text.splitlines():
            line = line.strip()
            if not line.startswith("data:"):
                continue
            data = line[5:].strip()
            if not data or data == "[DONE]":
                continue
            try:
                obj = json.loads(data)
            except Exception:
                continue
            for choice in obj.get("choices") or []:
                if not isinstance(choice, dict):
                    continue
                for key in ("delta", "message"):
                    part = choice.get(key)
                    if isinstance(part, dict):
                        content = part.get("content")
                        if isinstance(content, str):
                            chunks.append(content)
                        elif isinstance(content, list):
                            for piece in content:
                                if isinstance(piece, dict) and isinstance(piece.get("text"), str):
                                    chunks.append(piece["text"])
        return "".join(chunks)
    try:
        obj = json.loads(text)
    except Exception:
        return text
    out = []
    for choice in obj.get("choices") or []:
        if not isinstance(choice, dict):
            continue
        message = choice.get("message") or {}
        content = message.get("content") if isinstance(message, dict) else None
        if isinstance(content, str):
            out.append(content)
        elif isinstance(content, list):
            for piece in content:
                if isinstance(piece, dict) and isinstance(piece.get("text"), str):
                    out.append(piece["text"])
    return "".join(out)


def _label_lookup(info):
    lookup = {}
    for item in info.get("labels") or []:
        if not isinstance(item, dict):
            continue
        name = str(item.get("name") or "").strip()
        if not name:
            continue
        lookup[name] = name
        lookup[name.lower()] = name
        zh = str(item.get("zh") or "").strip()
        if zh:
            lookup[zh] = name
        # 去掉空格/下划线/连字符再认一次，模型偶尔会改写类名格式
        for variant in (name.replace("_", " "), name.replace("-", " "),
                        zh.replace(" ", "")):
            if variant:
                lookup[variant.lower()] = name
    return lookup


def _parse_json_object(text):
    clean = (text or "").strip()
    clean = re.sub(r"^```(?:json)?\s*", "", clean, flags=re.IGNORECASE)
    clean = re.sub(r"\s*```$", "", clean)
    try:
        obj = json.loads(clean)
        if isinstance(obj, dict):
            return obj
    except Exception:
        pass
    start = clean.find("{")
    end = clean.rfind("}")
    if start >= 0 and end > start:
        try:
            obj = json.loads(clean[start:end + 1])
            if isinstance(obj, dict):
                return obj
        except Exception:
            pass
    return {}


def _num(value):
    try:
        number = float(value)
    except (TypeError, ValueError):
        return None
    return number if number == number else None


def _box_coords(raw):
    """接受 [x1,y1,x2,y2] / {x1,y1,x2,y2} / {x,y,w,h} / {left,top,right,bottom}。"""
    if isinstance(raw, dict):
        if all(k in raw for k in ("x1", "y1", "x2", "y2")):
            vals = [_num(raw.get(k)) for k in ("x1", "y1", "x2", "y2")]
        elif all(k in raw for k in ("left", "top", "right", "bottom")):
            vals = [_num(raw.get(k)) for k in ("left", "top", "right", "bottom")]
        elif all(k in raw for k in ("x", "y", "w", "h")):
            x, y, w, h = (_num(raw.get(k)) for k in ("x", "y", "w", "h"))
            vals = [x, y, None if x is None or w is None else x + w,
                    None if y is None or h is None else y + h]
        else:
            return None
    elif isinstance(raw, (list, tuple)) and len(raw) >= 4:
        vals = [_num(v) for v in raw[:4]]
    else:
        return None
    if any(v is None for v in vals):
        return None
    return [float(v) for v in vals]


def _scale_box(coords, frame_w, frame_h):
    """归一化 / 千分位 / 像素坐标统一换算成像素坐标，并夹回画面内。"""
    if not coords:
        return None
    x1, y1, x2, y2 = coords
    mx = max(abs(x1), abs(y1), abs(x2), abs(y2))
    if mx <= 1.5:
        x1, y1, x2, y2 = (x1 * frame_w, y1 * frame_h,
                          x2 * frame_w, y2 * frame_h)
    elif mx <= 100:
        x1, y1, x2, y2 = [v * frame_w / 100.0 if i % 2 == 0
                           else v * frame_h / 100.0
                           for i, v in enumerate((x1, y1, x2, y2))]
    elif mx <= 1000:
        x1, y1, x2, y2 = [v * frame_w / 1000.0 if i % 2 == 0
                           else v * frame_h / 1000.0
                           for i, v in enumerate((x1, y1, x2, y2))]
    # else：已经是像素坐标
    if x2 < x1:
        x1, x2 = x2, x1
    if y2 < y1:
        y1, y2 = y2, y1
    x1 = max(0.0, min(float(frame_w), x1))
    x2 = max(0.0, min(float(frame_w), x2))
    y1 = max(0.0, min(float(frame_h), y1))
    y2 = max(0.0, min(float(frame_h), y2))
    if x2 - x1 < 1 or y2 - y1 < 1:
        # 模型偶尔只给点 / 退化框：给一个居中的小框，至少保证数量计数正确
        cx, cy = (x1 + x2) / 2.0, (y1 + y2) / 2.0
        x1, x2 = max(0.0, cx - frame_w * 0.05), min(float(frame_w), cx + frame_w * 0.05)
        y1, y2 = max(0.0, cy - frame_h * 0.05), min(float(frame_h), cy + frame_h * 0.05)
    return x1, y1, x2, y2


def _fallback_box(index, frame_w, frame_h):
    """只有 count 没坐标时的占位框：居中、按序号错开一点，避免完全叠在一起。"""
    cx = frame_w * 0.5
    cy = frame_h * 0.5
    off = (index % 5) * frame_w * 0.02
    half_w = frame_w * 0.12
    half_h = frame_h * 0.12
    return (max(0.0, cx - half_w + off), max(0.0, cy - half_h),
            min(float(frame_w), cx + half_w + off), min(float(frame_h), cy + half_h))


def parse_result(text, info, labels, frame_w, frame_h):
    """把模型文本解析成 `(boxes, summary)`。

    `boxes` 是 `_emit` 消费的 `{label, score, x1..y2, reason?}` 列表；
    `summary` 是模型给的顶层 `reason`（一句话总结本帧**所有**检出，不截断）。
    """
    data = _parse_json_object(text)
    lookup = _label_lookup(info)
    selected = _selected_labels(info, labels)
    # 自定义标签（模型包目录里没有的）也要能解析：把它们的 name / zh 补进 lookup
    for item in selected:
        name = str(item.get("name") or "").strip()
        if not name:
            continue
        lookup.setdefault(name, name)
        lookup.setdefault(name.lower(), name)
        zh = str(item.get("zh") or "").strip()
        if zh:
            lookup.setdefault(zh, name)
    allowed = {str(item.get("name")) for item in selected}
    wanted = {str(item).strip() for item in (labels or []) if str(item).strip()}
    if wanted:
        allowed &= wanted
    boxes = []
    top_reason = _one_line_reason(
        data.get("reason") or data.get("summary") or data.get("explanation")
        or data.get("judge_reason"))

    def resolve_label(raw):
        key = str(raw or "").strip()
        if not key:
            return None
        name = lookup.get(key) or lookup.get(key.lower())
        if not name:
            # 再试去空格/下划线
            compact = re.sub(r"[\s_\-]+", "", key).lower()
            for candidate, value in lookup.items():
                if re.sub(r"[\s_\-]+", "", candidate).lower() == compact:
                    name = value
                    break
        if not name:
            return None
        if allowed and name not in allowed:
            return None
        return name

    def add(label, conf, coords, reason=""):
        name = resolve_label(label)
        if not name:
            return
        score = _num(conf)
        if score is None:
            score = 0.9
        if score > 1.0:
            score = score / 100.0
        score = max(0.0, min(1.0, score))
        scaled = _scale_box(coords, frame_w, frame_h) if coords else None
        if scaled is None:
            scaled = _fallback_box(len(boxes), frame_w, frame_h)
        x1, y1, x2, y2 = scaled
        box = {
            "label": name,
            "score": round(score, 3),
            "x1": round(x1, 1), "y1": round(y1, 1),
            "x2": round(x2, 1), "y2": round(y2, 1),
        }
        note = _one_line_reason(reason) or top_reason
        if note:
            box["reason"] = note
        boxes.append(box)

    items = data.get("detections")
    if not isinstance(items, list):
        for key in ("results", "objects", "targets", "items"):
            if isinstance(data.get(key), list):
                items = data[key]
                break
    if isinstance(items, list):
        for item in items:
            if not isinstance(item, dict):
                continue
            label = (item.get("label") or item.get("name") or item.get("class")
                     or item.get("category") or item.get("type"))
            score = (item.get("confidence") if item.get("confidence") is not None
                     else item.get("score") if item.get("score") is not None
                     else item.get("conf"))
            coords = _box_coords(item.get("box") or item.get("bbox")
                                 or item.get("bbox_2d") or item.get("coords")
                                 or item.get("bboxes"))
            reason = (item.get("reason") or item.get("explanation")
                      or item.get("why") or item.get("comment") or "")
            count = _num(item.get("count"))
            if count is not None and count > 0 and coords is None:
                for idx in range(min(50, int(count))):
                    add(label, score, None, reason)
            else:
                add(label, score, coords, reason)

    # 兼容 {"counts": {"trash_bin": 2}} / {"trash_bin": 2} 这类只给数量的返回
    counts = data.get("counts")
    if counts is None:
        # 顶层就是 {label: count} 时也认（模型没按约定包一层）
        if not items and any(k not in ("summary", "text", "reason") for k in data):
            counts = {k: v for k, v in data.items()
                      if isinstance(v, (int, float)) or (isinstance(v, str) and v.isdigit())}
    if isinstance(counts, dict):
        for label, value in counts.items():
            count = _num(value)
            if count is None or count <= 0:
                continue
            for _ in range(min(50, int(count))):
                add(label, 0.9, None)
    return boxes, top_reason


def parse_detections(text, info, labels, frame_w, frame_h):
    """把模型文本解析成 `_emit` 消费的 `{label, score, x1..y2, reason?}` 列表。"""
    boxes, _summary = parse_result(text, info, labels, frame_w, frame_h)
    return boxes


def _http_error_detail(raw):
    """把 DashScope 返回的 JSON 错误压缩成一句可读的原因（额度 / key / 限流都看得出来）。"""
    text = (raw or "").strip()
    if not text:
        return ""
    try:
        obj = json.loads(text)
    except Exception:
        return text[:200]
    err = obj.get("error") if isinstance(obj, dict) else None
    if isinstance(err, dict):
        msg = str(err.get("message") or "").strip()
        code = str(err.get("code") or err.get("type") or "").strip()
        parts = [part for part in (msg, ("(%s)" % code) if code else "") if part]
        if parts:
            return " ".join(parts)[:200]
    return text[:200]


def detect(info, labels, conf, jpg, task="", timeout=None, model=None,
           label_notes=None):
    """调用云端模型识别一帧，返回与 C++ `--serve` 兼容的响应（**永远 ok=True**）。

    `model`：这次用哪个模型（路线动作 `aiCloudModel` / 实时视频面板选的 `model`）；
    空 = 板端默认 `DASHSCOPE_MODEL`。
    `label_notes`：自定义标签说明 `{标签: 补充说明}`，写进提示词当判定依据；
    模型返回的顶层 `reason` 作为 `judge_reason`（一句话总结本帧所有检出），
    逐框 `reason` 随框带回（`boxes[*].reason`），平台告警写「判断原因」。
    """
    started = time.monotonic()
    jpg = jpg if isinstance(jpg, (bytes, bytearray)) else b""
    w, h = jpeg_size(jpg)
    if w <= 0 or h <= 0:
        w, h = int(getattr(config, "CAPTURE_WIDTH", 1280)), int(getattr(config, "CAPTURE_HEIGHT", 720))
    chosen = resolve_model(model)
    base = {
        "ok": True,
        "task": task,
        "boxes": [],
        "frame": {"w": w, "h": h},
        "cloud": True,
        "cloud_model": chosen,
    }
    key = api_key()
    if not key:
        msg = "未配置 DASHSCOPE_API_KEY（云端推理引擎不可用）"
        _note_error(msg)
        return dict(base, infer_ms=0, cloud_error=msg)
    if not jpg:
        msg = "抓帧为空，跳过云端推理"
        _note_error(msg)
        return dict(base, infer_ms=0, cloud_error=msg)
    url = str(getattr(config, "DASHSCOPE_API_URL", "") or "").rstrip("/")
    if not url:
        msg = "未配置 DASHSCOPE_API_URL（云端推理引擎不可用）"
        _note_error(msg)
        return dict(base, infer_ms=0, cloud_error=msg)
    if not url.endswith("/chat/completions"):
        url += "/chat/completions"
    prompt = build_prompt(info or {}, labels, label_notes)
    payload = {
        "model": chosen,
        "messages": [{
            "role": "user",
            "content": [
                {
                    "type": "image_url",
                    "image_url": {
                        "url": "data:image/jpeg;base64," + base64.b64encode(bytes(jpg)).decode("ascii")
                    },
                },
                {"type": "text", "text": prompt},
            ],
        }],
        # 与用户现场 curl 一致：Qwen3.8-Omni-Flash 仅支持文本输出，不设置 audio。
        "modalities": ["text"],
        # 结构化输出：要求模型直接返回一个 JSON 对象（提示词里也已写明只输出 JSON），
        # 不再走 SSE 流式，一次性等完整响应（`_extract_content` 仍兼容 SSE 文本）。
        "response_format": {"type": "json_object"},
        # 关思考：`enable_thinking` 是 DashScope 的非标准字段，走 raw JSON 时直接
        # 放请求体顶层（OpenAI Python SDK 里是 extra_body）。关掉后模型只输出
        # 正文，更快更省 token。
        "enable_thinking": bool(getattr(config, "DASHSCOPE_ENABLE_THINKING", False)),
        "max_tokens": max_tokens_for(chosen),
    }
    req = urllib.request.Request(
        url,
        data=json.dumps(payload, ensure_ascii=False).encode("utf-8"),
        headers={
            "Authorization": "Bearer " + key,
            "Content-Type": "application/json",
            "Accept": "application/json",
        },
        method="POST",
    )
    req_timeout = float(timeout if timeout is not None
                         else getattr(config, "DASHSCOPE_TIMEOUT_SECS", 20.0))
    try:
        with urllib.request.urlopen(req, timeout=req_timeout) as resp:
            raw = resp.read().decode("utf-8", "replace")
        content = _extract_content(raw)
        boxes, summary = parse_result(content, info or {}, labels, w, h)
        infer_ms = int(round((time.monotonic() - started) * 1000))
        out = dict(base, boxes=boxes, infer_ms=infer_ms)
        if summary:
            # 一句话总结本帧所有检出：detect.py 优先拿它当 judge_reason
            # （比逐框 reason 更全，不能只描述一处）
            out["judge_reason"] = summary
        return out
    except urllib.error.HTTPError as e:
        detail = ""
        try:
            detail = _http_error_detail(e.read().decode("utf-8", "replace")[:400])
        except Exception:
            pass
        hint = ""
        low = detail.lower()
        if "quota" in low or "insufficient" in low or "余额" in detail or "额度" in detail:
            hint = "（云端模型额度不足或未开通：请检查阿里云配额，或在动作里换用其它云端模型）"
        msg = "云端推理 HTTP %s%s%s" % (
            e.code, (": " + detail) if detail else "", hint)
        _note_error(msg)
        return dict(base, infer_ms=int(round((time.monotonic() - started) * 1000)),
                    cloud_error=msg)
    except Exception as e:
        msg = "云端推理失败: %s" % e
        _note_error(msg)
        return dict(base, infer_ms=int(round((time.monotonic() - started) * 1000)),
                    cloud_error=msg)
