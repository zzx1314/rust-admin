"""停车规范类标签的结构化证据门禁（云端 / 混合引擎）。

背景（2026-12-25 广汇二期 AL-2922）：白色 SUV 完整停在车位内，因为广角侧视角
让车身在 2D 画面里显得倾斜，云端模型直接判「未规范停车」。自由文本判定不可控，
所以停车类标签要求模型除了框之外返回可核对的结构化 `evidence` 事实字段，
由板端代码做保守裁决：

- 只有明确可见的违规证据才保留（占用通道 / 不在车位内 / 压到可见侧边线）；
- 只有前端 T 形标记、看不到侧边线/完整车位，或仅因透视显得车身倾斜 → 丢弃；
- 模型没给 evidence（老响应 / 本地退回）也按「无法举证」处理 → 丢弃。

门禁模式 `DETECT_PARKING_GATE`（config.py）：
- `shadow`（默认）：只写 `parking_gate` 日志，不丢框，先在现场观察误判率；
- `1` / `enforce`：按裁决结果过滤框（告警 / 计数 / 存证都用过滤后的框）；
- `0` / `off`：关闭门禁（提示词里的证据要求仍保留，只是板端不裁决）。
"""
import re

import config

# 违停 / 停车规范类标签（看类别英文名 / 中文名 / 自定义标签说明）
JUDGE_LABEL_RE = re.compile(
    r"(未规范停车|不规范停车|违规停车|违规停放|违章停车|乱停车|乱停放|违停|"
    r"停车规范|规范停车|规范停放|占道停车|未按规定停车|不按规定停车|"
    r"illegal[\s_-]*park|improper[\s_-]*park|parking[\s_-]*violation|"
    r"no[\s_-]*parking)",
    re.IGNORECASE,
)

EVIDENCE_KEYS = (
    "full_stall_visible",
    "side_lines_visible",
    "front_line_visible",
    "wheel_or_body_cross_line",
    "occupies_lane",
    "in_parking_area",
)

_EVIDENCE_ALIASES = {
    "full_stall_visible": "full_stall_visible",
    "full_parking_space_visible": "full_stall_visible",
    "whole_stall_visible": "full_stall_visible",
    "complete_stall_visible": "full_stall_visible",
    "完整车位可见": "full_stall_visible",
    "side_lines_visible": "side_lines_visible",
    "side_line_visible": "side_lines_visible",
    "side_lines": "side_lines_visible",
    "侧边线可见": "side_lines_visible",
    "车位侧边线可见": "side_lines_visible",
    "front_line_visible": "front_line_visible",
    "front_line_or_t_mark_visible": "front_line_visible",
    "t_mark_visible": "front_line_visible",
    "前端线可见": "front_line_visible",
    "前端标记可见": "front_line_visible",
    "wheel_or_body_cross_line": "wheel_or_body_cross_line",
    "cross_line": "wheel_or_body_cross_line",
    "crosses_line": "wheel_or_body_cross_line",
    "tire_on_line": "wheel_or_body_cross_line",
    "压线": "wheel_or_body_cross_line",
    "压线或越线": "wheel_or_body_cross_line",
    "越过车位线": "wheel_or_body_cross_line",
    "occupies_lane": "occupies_lane",
    "occupy_lane": "occupies_lane",
    "block_lane": "occupies_lane",
    "blocks_passage": "occupies_lane",
    "占用通道": "occupies_lane",
    "占用消防通道": "occupies_lane",
    "in_parking_area": "in_parking_area",
    "inside_parking_area": "in_parking_area",
    "in_stall": "in_parking_area",
    "inside_stall": "in_parking_area",
    "在车位内": "in_parking_area",
    "位于车位内": "in_parking_area",
}

_TRUE_WORDS = {"true", "1", "yes", "y", "是", "有", "可见", "能", "满足"}
_FALSE_WORDS = {"false", "0", "no", "n", "否", "无", "不可见", "不能", "不满足"}


def is_judge_text(text):
    """文本（标签名 / 中文名 / 标签说明）是否属于停车规范类判定。"""
    return bool(JUDGE_LABEL_RE.search(str(text or "")))


def is_judge_label(label, zh=""):
    """这一条检出是否属于停车规范类标签。"""
    return is_judge_text(label) or is_judge_text(zh)


def _label_note(notes, item):
    if not isinstance(notes, dict):
        return ""
    name = str((item or {}).get("name") or "").strip()
    zh = str((item or {}).get("zh") or name).strip()
    lowered = {str(k or "").strip().lower(): str(v or "")
               for k, v in notes.items()}
    for key in (name, zh):
        if key and key.lower() in lowered:
            return lowered[key.lower()]
    return ""


def has_judge_context(items, notes=None):
    """本轮识别是否包含停车规范类标签（看 name / zh / labelNotes）。"""
    for item in items or []:
        if not isinstance(item, dict):
            continue
        texts = [str(item.get("name") or ""), str(item.get("zh") or "")]
        note = _label_note(notes, item)
        if note:
            texts.append(note)
        if any(is_judge_text(text) for text in texts if text):
            return True
    return False


def _key_name(raw):
    """camelCase / kebab / 中文键名归一成 evidence 键名。"""
    text = str(raw or "").strip()
    if not text:
        return ""
    if text in _EVIDENCE_ALIASES:
        return _EVIDENCE_ALIASES[text]
    snake = re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", text)
    snake = re.sub(r"[\s\-]+", "_", snake).strip("_").lower()
    return _EVIDENCE_ALIASES.get(snake, snake if snake in EVIDENCE_KEYS else "")


def _as_bool(value):
    if isinstance(value, bool):
        return value
    if isinstance(value, (int, float)):
        if value == 1:
            return True
        if value == 0:
            return False
        return None
    if isinstance(value, str):
        text = value.strip().lower()
        if text in _TRUE_WORDS:
            return True
        if text in _FALSE_WORDS:
            return False
    return None


def normalize_evidence(raw):
    """把模型返回的 evidence 归一成已知布尔字段；无法判断的字段不写入（视为未知）。"""
    if not isinstance(raw, dict):
        return {}
    out = {}
    for key, value in raw.items():
        name = _key_name(key)
        if not name:
            continue
        parsed = _as_bool(value)
        if parsed is not None:
            out[name] = parsed
    return out


def clear_violation(evidence):
    """是否具备可直接举证的违规事实；返回 `(bool, 命中的证据说明)`。

    保守口径：
    - 明确占用通道 / 不在车位内 → 违规；
    - 「压线/越线」必须同时有可见侧边线或完整车位，只有前端 T 形标记不算
      （前端横线外沿是否算违规不明确，宁可不报）。
    """
    ev = evidence if isinstance(evidence, dict) else {}
    if ev.get("occupies_lane") is True:
        return True, "occupies_lane"
    if ev.get("in_parking_area") is False:
        return True, "not_in_parking_area"
    if ev.get("wheel_or_body_cross_line") is True and (
            ev.get("side_lines_visible") is True
            or ev.get("full_stall_visible") is True):
        return True, "cross_line_with_visible_stall_lines"
    return False, "no_clear_evidence"


def evaluate_box(box):
    """单条检出裁决：返回 `(keep, reason)`；非停车类标签 / 占位框直接保留。"""
    if not isinstance(box, dict):
        return True, "not_a_box"
    if box.get("synthetic"):
        return True, "synthetic"
    if not is_judge_label(box.get("label"), box.get("zh")):
        return True, "not_parking_label"
    ok, why = clear_violation(box.get("evidence"))
    return ok, why


def split_boxes(boxes):
    """把停车类检出按 evidence 裁决分成 `(kept, dropped)`（不改原 box）。"""
    kept, dropped = [], []
    for box in boxes or []:
        keep, _why = evaluate_box(box)
        if keep:
            kept.append(box)
        else:
            dropped.append(box)
    return kept, dropped


def gate_mode():
    """`off` / `shadow` / `enforce`（DETECT_PARKING_GATE，默认 shadow）。"""
    raw = str(getattr(config, "DETECT_PARKING_GATE", "shadow") or "shadow")
    raw = raw.strip().lower()
    if raw in ("0", "off", "false", "no", "disabled", "disable"):
        return "off"
    if raw in ("1", "on", "true", "yes", "enforce", "strict"):
        return "enforce"
    if raw in ("shadow", "log", "observe"):
        return "shadow"
    return "shadow"
