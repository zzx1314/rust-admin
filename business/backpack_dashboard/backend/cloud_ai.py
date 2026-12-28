"""云端视觉大模型识别引擎（阿里云 DashScope OpenAI 兼容接口）。

用于 AI 识别的「推理验证」：路线动作 / 实时视频里每个「AI 识别」可以选推理引擎
（`engine = local | cloud`）。`local` 走板端 RKNN 模型进程；`cloud` 复用同一个
场景的类别目录，把抓到的帧发到云端视觉大模型（默认 `qwen3.8-omni-flash`，
可用 `DASHSCOPE_MODELS` 配多个候选、每个动作 / 实时视频面板各自选择，如
`deepseek-v4.1-flash-1214`），
把模型返回的 JSON 转成与 RKNN 完全相同的 `detect` / `plan_hit` 证据格式，
所以告警、数量核对、存证图、媒体归档都不用改。
多帧批量：DashScope 一条消息可放多张图片，`detect.py` 云端 worker 按相机把连续帧
攒批（3 fps 时 ≈ 1s 一组 3~4 张），`detect_frames()` 一次请求推多张图并按 `frame`
序号拆回逐帧结果；单帧 `detect()` 保留兼容。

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
  DASHSCOPE_BATCH_MAX_FRAMES 一次请求最多带几张图（默认 4；多图输入，3 fps 攒一批复一次）
  DASHSCOPE_BATCH_WINDOW_SECS 攒帧窗口（秒，默认 1.0；从这一批第一帧进缓冲算起）
  DASHSCOPE_DEDUP_IOU / _AREA_RATIO / _CENTER_DIST 单帧内同实例重复框严格去重
                          （默认 IoU 0.7 + 面积比 0.6；并排真实目标不会被合并）
  DASHSCOPE_TRACK_ANCHORS 多帧请求带上的上一批锚帧数（默认 1，count 任务用，
                          让云端跨批保持同一目标的 track 编号）

失败安全：网络 / 鉴权 / 解析失败只记日志并返回 0 个框，**不抛异常、不影响本地模型
和巡检任务**；状态接口 `/api/detect/status` 的 `cloud` / `models[*].cloud` 会带
最后一次错误原因（不泄露 key）。
"""
import base64
import json
import os
import re
import threading
import time
import urllib.error
import urllib.request

import config
import parking_gate

_LAST_LOG = {"msg": "", "at": 0.0}
_LOG_LOCK = threading.Lock()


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


def log_event(record):
    """把一条排查记录追加到 `DASHSCOPE_LOG_FILE`（jsonl，按大小轮转一份 `.1`）。

    失败安全：写日志失败绝不影响识别（吞掉异常）。绝不记录 API Key。
    """
    path = str(getattr(config, "DASHSCOPE_LOG_FILE", "") or "").strip()
    if not path:
        return
    try:
        line = json.dumps(record, ensure_ascii=False)
        with _LOG_LOCK:
            limit = int(getattr(config, "DASHSCOPE_LOG_MAX_BYTES", 8 * 1024 * 1024) or 0)
            try:
                if limit > 0 and os.path.getsize(path) >= limit:
                    os.replace(path, path + ".1")
            except OSError:
                pass
            with open(path, "a", encoding="utf-8") as handle:
                handle.write(line + "\n")
    except Exception:
        pass


def _raw_excerpt(text):
    limit = max(0, int(getattr(config, "DASHSCOPE_LOG_RAW_CHARS", 2000) or 0))
    text = str(text or "")
    if limit and len(text) > limit:
        return text[:limit] + "…(截断 %d 字)" % (len(text) - limit)
    return text


def _box_summary(boxes):
    out = []
    for box in boxes or []:
        if not isinstance(box, dict):
            continue
        item = {"label": box.get("label"), "score": box.get("score")}
        reason = str(box.get("reason") or "").strip()
        if reason:
            item["reason"] = reason[:200]
        evidence = box.get("evidence")
        if isinstance(evidence, dict) and evidence:
            item["evidence"] = evidence
        out.append(item)
    return out


def _log_request(task, cam, model, count, started, ok, resp=None, raw="",
                 error="", finish_reason="", content_chars=0, parse_ok=True):
    """每次云端请求写一行（原始回复 + 逐帧框 + 耗时 + 错误）。

    为什么必须落盘：成功但 0 框时板端不发 `detect` 事件、不写 `detect_events.jsonl`，
    现场只看到「未检出」，分不清是模型真的没看到、返回被过滤掉，还是请求根本没成。
    """
    resp = resp if isinstance(resp, dict) else {}
    frames = resp.get("frames") if isinstance(resp.get("frames"), list) else None
    if frames:
        frames_summary = [
            {
                "index": item.get("index"),
                "boxes": _box_summary(item.get("boxes")),
                "judge_reason": str(item.get("judge_reason") or "")[:300],
            }
            for item in frames if isinstance(item, dict)
        ]
    else:
        frames_summary = [{
            "index": 0,
            "boxes": _box_summary(resp.get("boxes")),
            "judge_reason": str(resp.get("judge_reason") or "")[:300],
        }]
    log_event({
        "ts": time.time(),
        "at": time.strftime("%Y-%m-%d %H:%M:%S"),
        "kind": "cloud_request",
        "task": str(task or ""),
        "cam": str(cam or ""),
        "model": str(model or default_model()),
        "frames": int(count or 0),
        "ok": bool(ok),
        "latency_ms": int(round((time.monotonic() - started) * 1000)),
        "finish_reason": str(finish_reason or ""),
        "content_chars": int(content_chars or 0),
        "parse_ok": bool(parse_ok),
        "error": str(error or resp.get("cloud_error") or ""),
        "judge_reason": str(resp.get("judge_reason") or "")[:500],
        "frames_summary": frames_summary,
        "raw": _raw_excerpt(raw),
    })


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


def _label_note_max_chars():
    return max(1, int(getattr(config, "DASHSCOPE_LABEL_NOTE_MAX_CHARS", 500)))


def _norm_label_notes(notes):
    """标签说明（内置 / 自定义类别均可）：{标签名: 补充说明}，trim / 去空 / 限长 500。"""
    out = {}
    if not isinstance(notes, dict):
        return out
    limit = _label_note_max_chars()
    for key, value in notes.items():
        name = str(key or "").strip()
        text = value.strip() if isinstance(value, str) else ""
        if name and text:
            out[name.lower()] = text[:limit]
    return out


_FIRE_ALIAS_RE = re.compile(r"^fire\s*[-_]?\s*v\d", re.IGNORECASE)


def _canonical_label(info, name):
    """把模型包里的版本别名通道（如 `fire - v1 ...`）归并到主类别（`fire`）。

    背景：`fire` 模型包 labels.txt 里 `fire` / `fire - v1 ...` / `fire - v2 ...`
    三个通道都是火焰；大模型返回其中任意一个，都应算同一个 `fire`，否则同一处火
    会被拆成多个类别、多算数量。仅当目录里确实存在 `fire` 主类别时才归并。
    """
    name = str(name or "").strip()
    if not name or not _FIRE_ALIAS_RE.match(name):
        return name
    for item in (info or {}).get("labels") or []:
        if isinstance(item, dict) and str(item.get("name") or "").strip().lower() == "fire":
            return str(item.get("name") or "fire").strip()
    return name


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


def _has_parking_judge_context(items, notes):
    """这轮识别是否包含「停车是否规范」类判定标签（看 name / zh / labelNotes）。

    规则统一放在 `parking_gate.py`，与板端 `_emit` 的停车证据门禁共用同一份关键词。
    """
    return parking_gate.has_judge_context(items, notes)


def _one_line_reason(raw):
    """把模型给的判断原因压成一行（去换行 / 多余空白，**不限制字数**）。

    判断原因要一句话总结本帧**所有**检出（多处位置 / 数量 / 状态都要写到），
    以前 30 字提示词 + 120 字硬截断会把后面几处描述切掉，所以这里不再截断。
    """
    if not isinstance(raw, str):
        return ""
    return re.sub(r"\s+", " ", raw).strip().strip("「」\"'“”")


def build_prompt(info, labels, label_notes=None, frame_count=1, anchor_count=0):
    """把场景类别（英文 name + 中文 zh + 自定义标签说明）写进提示词，要求严格 JSON。

    `frame_count` > 1 时（一次请求推送多张连续帧）：要求按帧返回
    `{"frames":[{"frame":1,"reason":...,"detections":[...]}]}`，每帧各一份结果；
    每条检出带 `track` 整数编号（跨帧同一目标保持相同，用于整段去重计数）。
    `anchor_count` > 0 时前几张是上一批的锚点帧（只用于 track 编号延续），也要输出。
    """
    items = _selected_labels(info, labels)
    notes = _norm_label_notes(label_notes)
    lines = []
    canonical_seen = set()
    for item in items:
        name = str(item.get("name") or "").strip()
        zh = str(item.get("zh") or name).strip()
        canon = _canonical_label(info, name)
        if canon != name:
            # 版本别名合并到主类别说明里，避免模型把同一处火按 v1/v2 重复计数
            if canon.lower() in canonical_seen:
                continue
            canonical_seen.add(canon.lower())
            main_item = next((it for it in items if str(it.get("name")) == canon), None)
            if main_item is not None:
                zh = str(main_item.get("zh") or canon).strip()
                note = _label_note(notes, main_item) or _label_note(notes, item)
            else:
                note = _label_note(notes, item)
            entry = ('- "%s"（中文：%s；统一用 "%s" 作为 label，'% (canon, zh, canon)
                     + "其它带版本号的火焰变体也都是同一类，不要分开输出；")
            entry += ("类别说明：%s）" % note if note else "类别说明：可见明火/火苗）")
            lines.append(entry)
            continue
        canonical_seen.add(canon.lower())
        note = _label_note(notes, item)
        extra = ""
        if name.lower() == "fire" and any(
                isinstance(it, dict) and _FIRE_ALIAS_RE.match(str(it.get("name") or ""))
                for it in (info or {}).get("labels") or []):
            extra = "；其它带版本号的火焰变体也是同一类，统一用 \"fire\" 输出、不要分开计数"
        if note or extra:
            body = "；类别说明：%s" % note if note else ""
            lines.append('- "%s"（中文：%s%s%s）' % (name, zh, extra, body))
        else:
            lines.append('- "%s"（中文：%s）' % (name, zh))
    label_block = "\n".join(lines) if lines else "- （没有可用类别，返回空数组）"
    perspective_rule = (
        "画面几何约束：输入是固定低机位广角相机拍的画面（离地低、近似平视，"
        "存在广角畸变，只能看到单视角、看不到被遮挡部分）；单张二维图像里，"
        "广角/低机位/侧视角会让平行线在画面里汇聚、"
        "矩形和车身显得倾斜（越靠画面边缘越明显）；不要用图像里物体轮廓或边线的倾斜、"
        "透视、远近大小推断真实三维朝向、角度或是否摆正。只按画面中肉眼清晰可见、"
        "可直接举证的证据判断（物体实际压线/跨线/越界、遮挡或占用通道、越出划定区域"
        "等）；证据不足或需要猜测时不要报，判断原因（reason）也只写画面可见证据，"
        "不写推测。"
    )
    parking_rule = ""
    if _has_parking_judge_context(items, notes):
        parking_rule = (
            "停车/占位类判定补充：车辆完整停在车位内、四轮未压线未跨线、未占用通道/"
            "消防通道/盲道时，即使因拍摄角度看起来车身倾斜或未正对镜头，也不得判为"
            "「未规范停车/违停/占道」，不要报；只有画面能清楚看到车轮或车身压住/越过"
            "车位边线、跨占两个车位、停在非车位区域、占用或堵塞通道/消防通道等明确"
            "证据时才报。画面里看不到完整车位侧边线、只能看到车位前端 T 形标记时，"
            "禁止仅凭车身方向判「未与标线平行」或「未规范停车」。"
        )
    rule_header = (
        "判定规则：严格依据上面的类别说明（含判定依据）判断；遇到外观相近的干扰物"
        "（如蒸汽/白雾/扬尘之于烟雾、灯光/夕阳/红色物体之于火焰、影子/反光之于物体）"
        "不要凭猜测输出，拿不准或特征不充分时宁可不报；只报告画面中清晰可见的目标，"
        "不要根据场景常识臆测画面外或被完全遮挡的目标。"
        + perspective_rule + parking_rule + "\n"
    )
    parking_evidence = _has_parking_judge_context(items, notes)
    evidence_field = ""
    evidence_req_body = ""
    if parking_evidence:
        evidence_field = (
            ',"evidence":{"full_stall_visible":false,"side_lines_visible":false,'
            '"front_line_visible":true,"wheel_or_body_cross_line":false,'
            '"occupies_lane":false,"in_parking_area":true}'
        )
        evidence_req_body = (
            "每条检出还必须带 evidence 对象（只按画面真实可见事实填 true/false，"
            "无法判断填 null，不要凭透视或猜测）："
            "full_stall_visible=完整车位（左右边线+前后边界）都在画面内可见；"
            "side_lines_visible=与车辆纵向平行的车位侧边线清晰可见；"
            "front_line_visible=车位前端横线/T形标记可见；"
            "wheel_or_body_cross_line=车轮或车身实际压住/越过可见车位边线；"
            "occupies_lane=占用行车道/通道/消防通道/盲道/出入口；"
            "in_parking_area=车辆整体位于划定车位区域内（只有明确看到不在车位内才填 false，"
            "看不出来填 null）。"
        )
    try:
        count = max(1, int(frame_count))
    except (TypeError, ValueError):
        count = 1
    try:
        anchors = max(0, min(count - 1, int(anchor_count)))
    except (TypeError, ValueError):
        anchors = 0
    if count > 1:
        anchor_note = ""
        if anchors > 0:
            anchor_note = (
                "本次图片里前 %d 张是上一批的锚点帧（仅供你保持同一目标的 track 编号连续），"
                "后面 %d 张是需要识别的当前帧；frames 数组也必须覆盖全部 %d 张图片，"
                "板端会丢弃前 %d 条锚点结果。\n"
                % (anchors, count - anchors, count, anchors)
            )
        return (
            "你是视觉目标检测模型。下面会按顺序给出 %d 张连续帧图片（第 1 帧到第 %d 帧），"
            "请逐帧独立识别，不要把不同帧的检出混在一起。"
            % (count, count)
            + anchor_note
            + "请只识别下面列出的类别，不要输出列表之外的类别；"
            "类别说明是判定该标签的依据：\n"
            f"{label_block}\n{rule_header}\n"
            "请严格只输出一个 JSON 对象，不要 Markdown 代码块，不要解释。格式：\n"
            '{"frames":[{"frame":1,"reason":"第1帧所有检出的整体判断原因",'
            '"detections":[{"label":"类别英文名","confidence":0.9,"track":1,'
            '"box":[x1,y1,x2,y2],"reason":"该处检出的判断原因"'
            + evidence_field + '}]}]}\n'
            "要求：\n"
            "1. frames 数组必须按顺序覆盖第 1 帧到第 %d 帧（每帧一条，frame 从 1 开始）；"
            "这一帧没有检出也要保留记录：detections 为空数组、reason 为空字符串；\n" % count
            + "2. label 必须使用上面给出的英文名；\n"
            "3. box 为归一化坐标，范围 0~1，左上角为原点 [x1,y1,x2,y2]；\n"
            "4. 同一帧内同一类别有多个实例就输出多条，每条都要有自己的 box；"
            "同一帧内同一实例只能输出一条框（不得重复输出），但相邻的不同目标不能合并；\n"
            "5. 每条检出都带 track 字段（整数编号）：同一个目标在相邻帧中出现时保持相同的 "
            "track 编号，新出现的目标用新的编号（同一帧内不同实例必须不同编号）；\n"
            "6. 每帧的 reason 字段必须是**一句话总结该帧所有检出**（中文）：哪几个类别、"
            "每一处的位置 / 数量 / 状态都要覆盖，不能只描述其中一处；不限制字数，"
            "不要截断，把判定依据说完整；\n"
            "7. 每条检出的 reason 字段简短说明**这一处**的位置 / 状态（中文，20 字以内，"
            "不要写长段落，避免多帧多目标时输出超长被截断）；同一类别有多个实例时"
            "每处分别写、不要复用同一句；\n"
            "8. 全部帧都没有发现任何目标时，每帧仍保留一条记录且 detections 为空数组。"
            + (("\n9. " + evidence_req_body) if evidence_req_body else "")
        )
    return (
        "你是视觉目标检测模型。请只识别下面列出的类别，不要输出列表之外的类别；"
        "类别说明是判定该标签的依据：\n"
        f"{label_block}\n{rule_header}\n"
        "请严格只输出一个 JSON 对象，不要 Markdown 代码块，不要解释。格式：\n"
        '{"reason":"本帧所有检出的整体判断原因",'
        '"detections":[{"label":"类别英文名","confidence":0.9,'
        '"box":[x1,y1,x2,y2],"reason":"该处检出的判断原因"'
        + evidence_field + '}]}\n'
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
        + (("\n7. " + evidence_req_body) if evidence_req_body else "")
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


def _extract_finish_reason(text):
    """从 OpenAI 兼容响应里取 finish_reason（`length` = 输出被 max_tokens 截断）。"""
    stripped = (text or "").lstrip()
    if stripped.startswith("data:") or "\ndata:" in text:
        reason = ""
        for line in (text or "").splitlines():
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
                if isinstance(choice, dict) and choice.get("finish_reason"):
                    reason = str(choice.get("finish_reason"))
        return reason
    try:
        obj = json.loads(text)
    except Exception:
        return ""
    for choice in obj.get("choices") or []:
        if isinstance(choice, dict) and choice.get("finish_reason"):
            return str(choice.get("finish_reason"))
    return ""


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


def _rect(px_box, frame_w, frame_h):
    """box 像素坐标 → 归一化 rect `(x1,y1,x2,y2)`；无效返回 None。"""
    try:
        fw = float(frame_w)
        fh = float(frame_h)
        x1 = float(px_box.get("x1")) / fw
        y1 = float(px_box.get("y1")) / fh
        x2 = float(px_box.get("x2")) / fw
        y2 = float(px_box.get("y2")) / fh
    except (TypeError, ValueError, ZeroDivisionError):
        return None
    if x2 <= x1 or y2 <= y1:
        return None
    return max(0.0, x1), max(0.0, y1), min(1.0, x2), min(1.0, y2)


def _rect_iou(a, b):
    ix1, iy1 = max(a[0], b[0]), max(a[1], b[1])
    ix2, iy2 = min(a[2], b[2]), min(a[3], b[3])
    iw, ih = max(0.0, ix2 - ix1), max(0.0, iy2 - iy1)
    inter = iw * ih
    if inter <= 0:
        return 0.0
    area_a = max(0.0, a[2] - a[0]) * max(0.0, a[3] - a[1])
    area_b = max(0.0, b[2] - b[0]) * max(0.0, b[3] - b[1])
    union = area_a + area_b - inter
    return inter / union if union > 0 else 0.0


def _dedup_boxes(boxes, frame_w, frame_h):
    """同一帧内**同一实例的重复框**去重（严格，不合并相邻真实目标）。

    只抑制同 label + IoU ≥ DASHSCOPE_DEDUP_IOU + 面积比 ≥ DASHSCOPE_DEDUP_AREA_RATIO
    （或中心距极小）的重复框；counts 生成的占位框（`synthetic`）不参与。
    用 1:1 保留高置信框，不做链式抑制；保持原 boxes 顺序。
    """
    if len(boxes) < 2:
        return boxes
    iou_thr = float(getattr(config, "DASHSCOPE_DEDUP_IOU", 0.7))
    ratio_thr = float(getattr(config, "DASHSCOPE_DEDUP_AREA_RATIO", 0.6))
    dist_thr = float(getattr(config, "DASHSCOPE_DEDUP_CENTER_DIST", 0.12))
    rects = [_rect(b, frame_w, frame_h) for b in boxes]

    def center(rect):
        return ((rect[0] + rect[2]) / 2.0, (rect[1] + rect[3]) / 2.0)

    def area(rect):
        return max(0.0, rect[2] - rect[0]) * max(0.0, rect[3] - rect[1])

    def same_instance(i, j):
        a, b = boxes[i], boxes[j]
        if a.get("synthetic") or b.get("synthetic"):
            return False
        if a.get("label") != b.get("label"):
            return False
        ra, rb = rects[i], rects[j]
        if ra is None or rb is None:
            return False
        aa, ab = area(ra), area(rb)
        if aa <= 0 or ab <= 0:
            return False
        ratio = min(aa, ab) / max(aa, ab)
        if ratio < ratio_thr:
            return False
        if _rect_iou(ra, rb) >= iou_thr:
            return True
        ca, cb = center(ra), center(rb)
        dist = ((ca[0] - cb[0]) ** 2 + (ca[1] - cb[1]) ** 2) ** 0.5
        # 中心几乎重叠 + 大小接近：也当同一实例（模型把框画歪/偏移了一点）
        return dist <= dist_thr and _rect_iou(ra, rb) >= 0.4

    keep = [True] * len(boxes)
    order = sorted(range(len(boxes)),
                   key=lambda i: float(boxes[i].get("score") or 0.0),
                   reverse=True)
    for pos, i in enumerate(order):
        if not keep[i]:
            continue
        for j in order[pos + 1:]:
            if keep[j] and same_instance(i, j):
                keep[j] = False
    return [box for idx, box in enumerate(boxes) if keep[idx]]


def parse_result(text, info, labels, frame_w, frame_h):
    """把模型文本解析成 `(boxes, summary)`。

    `boxes` 是 `_emit` 消费的 `{label, score, x1..y2, reason?}` 列表；
    `summary` 是模型给的顶层 `reason`（一句话总结本帧**所有**检出，不截断）。
    """
    return _parse_result_data(_parse_json_object(text), info, labels, frame_w, frame_h)


def _parse_result_data(data, info, labels, frame_w, frame_h):
    """把已经解析好的模型 JSON 对象转成 `(boxes, summary)`。"""
    if not isinstance(data, dict):
        return [], ""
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
    # 火焰版本别名也指向归一后的主类别（模型偶尔不照提示词、回了 `fire - v1 ...`）
    has_fire_target = "fire" in {str(it.get("name") or "").strip().lower()
                                 for it in selected}
    if has_fire_target:
        for key in list(lookup.keys()):
            if _FIRE_ALIAS_RE.match(key):
                lookup[key] = "fire"
        for it in (info or {}).get("labels") or []:
            if isinstance(it, dict) and _FIRE_ALIAS_RE.match(str(it.get("name") or "")):
                for key in (str(it.get("name") or ""), str(it.get("zh") or "")):
                    if key:
                        lookup[key] = "fire"
                        lookup[key.lower()] = "fire"
    allowed = {_canonical_label(info, item.get("name")) for item in selected}
    wanted = {_canonical_label(info, item) for item in (labels or []) if str(item).strip()}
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
        name = _canonical_label(info, name)
        if allowed and name not in allowed:
            return None
        return name

    def add(label, conf, coords, reason="", track=None, evidence=None):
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
        synthetic = scaled is None
        if scaled is None:
            scaled = _fallback_box(len(boxes), frame_w, frame_h)
        x1, y1, x2, y2 = scaled
        box = {
            "label": name,
            "score": round(score, 3),
            "x1": round(x1, 1), "y1": round(y1, 1),
            "x2": round(x2, 1), "y2": round(y2, 1),
        }
        if synthetic:
            # counts 只有数量没坐标时的占位框：不参与重复框去重
            box["synthetic"] = True
        note = _one_line_reason(reason) or top_reason
        if note:
            box["reason"] = note
        t = _num(track)
        if t is not None:
            box["track"] = int(t)
        ev = parking_gate.normalize_evidence(evidence)
        if ev:
            box["evidence"] = ev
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
            track = None
            for key in ("track", "track_id", "trackId", "instance_id",
                        "instanceId", "id"):
                if item.get(key) is not None:
                    track = item.get(key)
                    break
            evidence = (item.get("evidence") or item.get("facts")
                        or item.get("evidence_fields"))
            count = _num(item.get("count"))
            if count is not None and count > 0 and coords is None:
                for idx in range(min(50, int(count))):
                    add(label, score, None, reason, track=track, evidence=evidence)
            else:
                add(label, score, coords, reason, track=track, evidence=evidence)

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
    boxes = _dedup_boxes(boxes, frame_w, frame_h)
    return boxes, top_reason


def parse_detections(text, info, labels, frame_w, frame_h):
    """把模型文本解析成 `_emit` 消费的 `{label, score, x1..y2, reason?}` 列表。"""
    boxes, _summary = parse_result(text, info, labels, frame_w, frame_h)
    return boxes


def _frame_index(raw, zero_based, count):
    """把模型给的帧序号（1 起 / 容错 0 起）换成 0 起的帧下标；无效返回 None。"""
    num = _num(raw)
    if num is None:
        return None
    value = int(num)
    idx = value if zero_based else value - 1
    if 0 <= idx < count:
        return idx
    # 容错：模型偶尔把 1 起的序号写成 0 起（或反过来）
    alt = value - 1 if zero_based else value
    if 0 <= alt < count:
        return alt
    return None


def parse_frames(text, info, labels, dims):
    """多帧批量响应解析：返回每一帧的 `(boxes, summary)`，长度 = `len(dims)`。

    约定模型返回（见 `build_prompt(frame_count>1)`）：
    `{"frames":[{"frame":1,"reason":"...","detections":[...]}, ...]}`（frame 从 1 开始）。
    容错：
      - `frames` 里的条目按数组顺序回填（没写 frame / index 时用位置）；
      - `detections` 每条自带 `frame` / `index` 时按帧分组（无 `frames` 包装）；
      - 模型仍按单帧格式返回时，整份结果归到**最后（最新）一帧**。
    """
    return parse_frames_data(_parse_json_object(text), info, labels, dims)


def parse_frames_data(data, info, labels, dims):
    """同 [`parse_frames`]，输入是已经解析好的 JSON dict（detect_frames 需要先看帧数）。"""
    n = len(dims or [])
    if n <= 0:
        return []
    entries = [None] * n
    raw_frames = data.get("frames") if isinstance(data, dict) else None
    if isinstance(raw_frames, list) and raw_frames:
        ids = []
        for item in raw_frames:
            if not isinstance(item, dict):
                continue
            raw_id = item.get("frame") if item.get("frame") is not None else item.get("index")
            num = _num(raw_id)
            if num is not None:
                ids.append(int(num))
        zero_based = bool(ids) and any(v == 0 for v in ids)
        for pos, item in enumerate(raw_frames):
            if not isinstance(item, dict):
                continue
            raw_id = item.get("frame") if item.get("frame") is not None else item.get("index")
            idx = _frame_index(raw_id, zero_based, n)
            if idx is None:
                idx = pos if pos < n else n - 1
            frame_w, frame_h = dims[idx]
            entries[idx] = _parse_result_data(item, info, labels, frame_w, frame_h)
    else:
        items = data.get("detections") if isinstance(data, dict) else None
        has_frame_field = isinstance(items, list) and any(
            isinstance(it, dict)
            and (it.get("frame") is not None or it.get("index") is not None)
            for it in items)
        if has_frame_field:
            ids = []
            for it in items:
                if not isinstance(it, dict):
                    continue
                raw_id = it.get("frame") if it.get("frame") is not None else it.get("index")
                num = _num(raw_id)
                if num is not None:
                    ids.append(int(num))
            zero_based = any(v == 0 for v in ids)
            top_reason = _one_line_reason(
                data.get("reason") or data.get("summary")
                or data.get("explanation") or data.get("judge_reason"))
            grouped = {}
            for it in items:
                if not isinstance(it, dict):
                    continue
                raw_id = it.get("frame") if it.get("frame") is not None else it.get("index")
                idx = _frame_index(raw_id, zero_based, n)
                if idx is None:
                    continue
                grouped.setdefault(idx, []).append(it)
            for idx, group in grouped.items():
                frame_w, frame_h = dims[idx]
                boxes, summary = _parse_result_data(
                    {"reason": top_reason, "detections": group},
                    info, labels, frame_w, frame_h)
                entries[idx] = (boxes, summary or top_reason)
        else:
            # 单帧格式 / 没带帧号：归到最新一帧（不能让旧帧结论冒充分组）
            frame_w, frame_h = dims[-1]
            entries[-1] = _parse_result_data(data, info, labels, frame_w, frame_h)
    return [entry if entry is not None else ([], "") for entry in entries]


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


def _empty_frames(dims, infer_ms):
    return [
        {"index": i, "boxes": [], "frame": {"w": w, "h": h},
         "infer_ms": infer_ms}
        for i, (w, h) in enumerate(dims)
    ]


def _fail_response(base, dims, msg, infer_ms):
    """失败安全：仍然 ok=True + 空框，只带 `cloud_error`（多帧时逐帧空白）。"""
    return dict(base, boxes=[], infer_ms=infer_ms,
                frames=_empty_frames(dims, infer_ms), cloud_error=msg)


def detect_frames(info, labels, conf, jpgs, task="", timeout=None, model=None,
                  label_notes=None, anchors=None, cam=""):
    """一次请求推送**多张连续帧**（DashScope 多图输入，**永远 ok=True**）。

    `jpgs`：按时间顺序的 JPEG 字节列表（最多 `DASHSCOPE_BATCH_MAX_FRAMES` 张）。
    `anchors`：上一批的最后几帧（context 锚点，仅用于让模型保持 track 编号连续；
    不参与计数、不返回结果帧）。
    返回：
      `{"ok": True, "task", "cloud": True, "cloud_model", "infer_ms",
        "frame": {"w","h"}, "boxes": [...], "judge_reason": ...（可选）,
        "frames": [{"index": i, "boxes": [...], "frame": {"w","h"},
                     "infer_ms": ..., "judge_reason": ...（可选）}, ...]}`。
    顶层 `boxes` / `frame` / `judge_reason` 对应**最后一帧**（最新）；单帧调用
    （`detect()`）的顶层字段语义与老版本一致。失败时顶层带 `cloud_error`，
    `frames` 每帧 boxes 为空。
    """
    started = time.monotonic()
    max_frames = max(1, int(getattr(config, "DASHSCOPE_BATCH_MAX_FRAMES", 4)))
    fallback_w = int(getattr(config, "CAPTURE_WIDTH", 1280))
    fallback_h = int(getattr(config, "CAPTURE_HEIGHT", 720))
    frames = []
    for jpg in jpgs or []:
        if isinstance(jpg, (bytes, bytearray)) and jpg:
            frames.append(bytes(jpg))
        if len(frames) >= max_frames:
            break
    max_anchors = max(0, min(2, int(getattr(config, "DASHSCOPE_TRACK_ANCHORS", 1))))
    anchor_frames = []
    for jpg in anchors or []:
        if isinstance(jpg, (bytes, bytearray)) and jpg:
            anchor_frames.append(bytes(jpg))
        if len(anchor_frames) >= max_anchors:
            break

    def _dims_of(items):
        out = []
        for jpg in items:
            w, h = jpeg_size(jpg)
            if w <= 0 or h <= 0:
                w, h = fallback_w, fallback_h
            out.append((w, h))
        return out

    if frames:
        dims = _dims_of(frames)
    else:
        dims = [(fallback_w, fallback_h)]
    anchor_dims = _dims_of(anchor_frames)
    all_dims = anchor_dims + dims
    chosen = resolve_model(model)
    base = {
        "ok": True,
        "task": task,
        "boxes": [],
        "frame": {"w": dims[0][0], "h": dims[0][1]},
        "cloud": True,
        "cloud_model": chosen,
    }
    key = api_key()
    if not key:
        msg = "未配置 DASHSCOPE_API_KEY（云端推理引擎不可用）"
        _note_error(msg)
        _log_request(task, cam, chosen, len(frames), started, False, base, error=msg)
        return _fail_response(base, dims, msg, 0)
    if not frames:
        msg = "抓帧为空，跳过云端推理"
        _note_error(msg)
        _log_request(task, cam, chosen, 0, started, False, base, error=msg)
        return _fail_response(base, dims, msg, 0)
    url = str(getattr(config, "DASHSCOPE_API_URL", "") or "").rstrip("/")
    if not url:
        msg = "未配置 DASHSCOPE_API_URL（云端推理引擎不可用）"
        _note_error(msg)
        _log_request(task, cam, chosen, len(frames), started, False, base, error=msg)
        return _fail_response(base, dims, msg, 0)
    if not url.endswith("/chat/completions"):
        url += "/chat/completions"
    count = len(frames)
    anchor_count = len(anchor_frames)
    total = anchor_count + count
    prompt = build_prompt(info or {}, labels, label_notes, frame_count=total,
                          anchor_count=anchor_count)
    content = []
    if total > 1:
        if anchor_count > 0:
            content.append({
                "type": "text",
                "text": "本次共 %d 张图片：前 %d 张是上一批的锚点帧（仅供保持 track 编号连续），"
                        "后 %d 张是当前要识别的连续帧。请按以下图片顺序逐张识别并按要求返回 JSON。"
                        % (total, anchor_count, count),
            })
        else:
            content.append({
                "type": "text",
                "text": "下面按顺序给出 %d 张连续帧图片（第 1 帧到第 %d 帧），"
                        "请逐帧识别并按要求返回 JSON。" % (count, count),
            })
    for idx, jpg in enumerate(anchor_frames, start=1):
        content.append({
            "type": "text",
            "text": "锚点帧 %d（上一批上下文，仅用于保持 track 编号）：" % idx,
        })
        content.append({
            "type": "image_url",
            "image_url": {
                "url": "data:image/jpeg;base64,"
                       + base64.b64encode(jpg).decode("ascii")
            },
        })
    for idx, jpg in enumerate(frames, start=1):
        if total > 1:
            content.append({"type": "text", "text": "第 %d 帧：" % idx})
        content.append({
            "type": "image_url",
            "image_url": {
                "url": "data:image/jpeg;base64,"
                       + base64.b64encode(jpg).decode("ascii")
            },
        })
    content.append({"type": "text", "text": prompt})
    tokens = max_tokens_for(chosen)
    if total > 1:
        # 多帧的逐帧 JSON 更长，按帧数给输出预算留余量（512 帧/帧时 3 帧多目标
        # 会被 max_tokens 截成非法 JSON，2026-12-25 现场航段 2→3 实测）
        tokens = min(16384, tokens + 768 * (total - 1))
    payload = {
        "model": chosen,
        "messages": [{"role": "user", "content": content}],
        # 与用户现场 curl 一致：Qwen3.8-Omni-Flash 仅支持文本输出，不设置 audio。
        "modalities": ["text"],
        # 结构化输出：要求模型直接返回一个 JSON 对象（提示词里也已写明只输出 JSON），
        # 不再走 SSE 流式，一次性等完整响应（`_extract_content` 仍兼容 SSE 文本）。
        "response_format": {"type": "json_object"},
        # 采样温度：默认 0（config.DASHSCOPE_TEMPERATURE），让识别 / 计数可复现，
        # 避免同一场景两次跑框数和判定理由漂移。
        "temperature": float(getattr(config, "DASHSCOPE_TEMPERATURE", 0.0)),
        # 关思考：`enable_thinking` 是 DashScope 的非标准字段，走 raw JSON 时直接
        # 放请求体顶层（OpenAI Python SDK 里是 extra_body）。关掉后模型只输出
        # 正文，更快更省 token。
        "enable_thinking": bool(getattr(config, "DASHSCOPE_ENABLE_THINKING", False)),
        "max_tokens": tokens,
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
        content_text = _extract_content(raw)
        finish_reason = _extract_finish_reason(raw)
        content_chars = len(content_text)
        parsed_obj = _parse_json_object(content_text)
        if finish_reason == "length" or (not parsed_obj and content_text.strip()):
            # 输出被 max_tokens 截断 / 不是合法 JSON：**绝不能当成 0 框「未检出」**
            # （2026-12-25 航段 2→3：模型回了 8+ 辆 Car，但 JSON 截断解析失败，
            # 以前 ok=True + 空框，平台只写「未检出」）。
            msg = ("云端返回被 max_tokens 截断（finish_reason=length，输出不完整）"
                   if finish_reason == "length"
                   else "云端返回不是合法 JSON（无法解析）")
            _note_error(msg)
            _log_request(task, cam, chosen, len(frames), started, False, base,
                         raw=content_text, error=msg, finish_reason=finish_reason,
                         content_chars=content_chars, parse_ok=False)
            return _fail_response(base, dims, msg,
                                  int(round((time.monotonic() - started) * 1000)))
        if total <= 1:
            boxes, summary = parse_result(content_text, info or {}, labels,
                                          dims[0][0], dims[0][1])
            boxes_by_frame = [boxes]
            summaries = [summary]
        else:
            data = parsed_obj
            raw_list = data.get("frames") if isinstance(data, dict) else None
            use_all = True
            if anchor_count > 0 and isinstance(raw_list, list) and raw_list:
                ids = []
                for item in raw_list:
                    if not isinstance(item, dict):
                        continue
                    raw_id = (item.get("frame") if item.get("frame") is not None
                              else item.get("index"))
                    num = _num(raw_id)
                    if num is not None:
                        ids.append(int(num))
                # 模型可能只输出了当前帧（没覆锚点）：按当前帧 dims 解析
                if len(raw_list) <= count and (not ids or max(ids) <= count):
                    use_all = False
            parsed = parse_frames_data(data, info or {}, labels,
                                       all_dims if use_all else dims)
            if use_all and anchor_count > 0:
                if len(parsed) == len(all_dims):
                    parsed = parsed[anchor_count:]
                else:
                    parsed = parsed[-count:]
            parsed = (list(parsed) + [([], "")] * count)[:count]
            boxes_by_frame = [boxes for boxes, _summary in parsed]
            summaries = [summary for _boxes, summary in parsed]
        infer_ms = int(round((time.monotonic() - started) * 1000))
        out_frames = []
        for i, boxes in enumerate(boxes_by_frame):
            w, h = dims[i] if i < len(dims) else dims[0]
            item = {"index": i, "boxes": boxes, "frame": {"w": w, "h": h},
                    "infer_ms": infer_ms}
            summary = summaries[i] if i < len(summaries) else ""
            if summary:
                # 一句话总结本帧所有检出：detect.py 优先拿它当 judge_reason
                # （比逐框 reason 更全，不能只描述一处）
                item["judge_reason"] = summary
            out_frames.append(item)
        last = out_frames[-1]
        out = dict(base, boxes=last["boxes"], frame=last["frame"],
                   infer_ms=infer_ms, frames=out_frames)
        if last.get("judge_reason"):
            out["judge_reason"] = last["judge_reason"]
        _log_request(task, cam, chosen, count, started, True, out, raw=content_text,
                     finish_reason=finish_reason, content_chars=content_chars,
                     parse_ok=True)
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
        _log_request(task, cam, chosen, len(frames), started, False, base,
                     raw=detail, error=msg)
        return _fail_response(base, dims, msg,
                              int(round((time.monotonic() - started) * 1000)))
    except Exception as e:
        msg = "云端推理失败: %s" % e
        _note_error(msg)
        _log_request(task, cam, chosen, len(frames), started, False, base, error=msg)
        return _fail_response(base, dims, msg,
                              int(round((time.monotonic() - started) * 1000)))


def detect(info, labels, conf, jpg, task="", timeout=None, model=None,
           label_notes=None, cam=""):
    """调用云端模型识别**一帧**（单帧兼容入口，内部走 `detect_frames`）。

    `model`：这次用哪个模型（路线动作 `aiCloudModel` / 实时视频面板选的 `model`）；
    空 = 板端默认 `DASHSCOPE_MODEL`。
    `label_notes`：自定义标签说明 `{标签: 补充说明}`，写进提示词当判定依据；
    模型返回的顶层 `reason` 作为 `judge_reason`（一句话总结本帧所有检出），
    逐框 `reason` 随框带回（`boxes[*].reason`），平台告警写「判断原因」。
    """
    return detect_frames(info, labels, conf, [jpg], task=task, timeout=timeout,
                         model=model, label_notes=label_notes, cam=cam)
