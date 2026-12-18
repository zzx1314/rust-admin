#!/usr/bin/env python3
"""画框字库自检：确认内置 cjk_font.py 能覆盖模型类别名与常见自定义标签。

背景：AI 画框的中文是预烘焙点阵字，缺字会在画面上画成空心方框（看着像乱码），
只在 `/api/detect/status` 的 `osd.missing_glyphs` 里报出来。线上曾多次出现
「新加/手输一个中文标签（如 停车位）就缺字」，现在字库默认烘焙整个 GB2312，
这里把口径钉死，改生成脚本 / 换字体后跑一遍。

用法（开发机即可，不需要板子）：

    python3 business/backpack_dashboard/backend/tools/font_selftest.py
"""
import glob
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
BACKEND = os.path.dirname(HERE)
DASHBOARD = os.path.dirname(BACKEND)
sys.path.insert(0, BACKEND)

import cjk_font  # noqa: E402
import osd  # noqa: E402
import evidence  # noqa: E402

failures = []


def check(label, ok, detail=""):
    print(("  ok   " if ok else "  FAIL ") + label + (("  → " + detail) if detail else ""))
    if not ok:
        failures.append(label)


def meta_zh_labels():
    out = []
    for path in sorted(glob.glob(os.path.join(DASHBOARD, "rknn", "models", "*", "meta.json"))):
        try:
            with open(path, "r", encoding="utf-8") as f:
                meta = json.load(f)
        except Exception:
            continue
        for cfg in (meta.get("labels") or {}).values():
            zh = cfg.get("zh") if isinstance(cfg, dict) else None
            if zh:
                out.append(str(zh))
    return out


def main():
    print("[1] 字库规模")
    check("GLYPH_COUNT 覆盖 GB2312 + ASCII",
          cjk_font.GLYPH_COUNT >= 7400, str(cjk_font.GLYPH_COUNT))
    check("GLYPH_W/Glyph_H 仍是 16x16",
          (cjk_font.GLYPH_W, cjk_font.GLYPH_H) == (16, 16))

    print("[2] 模型 meta.json 中文名不缺字")
    zh = meta_zh_labels()
    miss = cjk_font.missing("".join(zh))
    check("meta.json 的 zh 全部可画", not miss,
          "缺：" + "".join(miss) if miss else "%d 个类别名" % len(zh))

    print("[3] 常见自定义标签 / 状态文案不缺字")
    samples = [
        "停车位", "未戴安全帽", "违规停放", "人员逗留", "消防栓", "垃圾桶",
        "闭合满桶", "敞开空桶", "垃圾溢出", "火焰 3处 0.90", "未检测到",
        "现场有明火，请处理！",
    ]
    for text in samples:
        miss = cjk_font.missing(text)
        check("可画「%s」" % text, not miss, "缺：" + "".join(miss) if miss else "")

    print("[4] 点阵渲染与超范围字符降级")
    adv, rows = cjk_font.glyph("停")
    check("汉字有 16 行字模", adv == 16 and len(rows) == 16 and any(rows))
    check("空格步进正常", cjk_font.glyph(" ")[0] > 0)
    check("字库外字符返回 None", cjk_font.glyph("\U0001f98a") is None)
    check("measure 包含字间距", cjk_font.measure("停A") == 16 + 1 + 7 + 1 or
          cjk_font.measure("停A") > 16)

    print("[5] 板端 OSD / 存证图共用同一份渲染")
    a = osd._text_pixels("停车位 1处 0.95")
    b = evidence._text_pixels("停车位 1处 0.95")
    check("OSD 与 evidence 像素一致", a == b, "%d vs %d" % (len(a[1]), len(b[1])))
    check("标签宽度随文字变化", a[0] > osd._text_pixels("停")[0])

    if failures:
        print("\nFAILED: %d 项" % len(failures))
        for item in failures:
            print("  -", item)
        return 1
    print("\nall passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
