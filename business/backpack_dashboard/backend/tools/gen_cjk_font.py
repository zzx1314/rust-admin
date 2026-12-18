#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""离线生成 backend/cjk_font.py —— 板端画框用的 16x16 中英文点阵字库。

何时需要重跑
============
字模是**预先烘焙**进 cjk_font.py 的，板端运行时不装 Pillow、不装字体也能画中文。
生成的字库默认已覆盖 GB2312 全部 7445 个字符（常用简体汉字 + 中文标点/全角符号）
和 ASCII 32~126，所以：

  - 模型 meta.json 里改 / 新增 zh 中文名 —— 通常**不用**重跑；
  - 云端 / 混合引擎里操作员手输的**自定义标签**（如「停车位」「未戴安全帽」）—— 通常**不用**重跑；
  - 只有标签里出现 GB2312 之外的生僻字 / 繁体 / emoji 时，才需要重跑本脚本或换文案
    （此时 `/api/detect/status` 的 `osd.missing_glyphs` 会列出缺字，画面上画空心方框）。

用法
====
    python backend/tools/gen_cjk_font.py
    # 指定字体（板端 Linux 或想换字体时）
    CJK_FONT_FILE=/usr/share/fonts/truetype/wqy/wqy-microhei.ttc \
        python backend/tools/gen_cjk_font.py

依赖：Pillow（**仅生成时**，板端不需要）。字体优先取 CJK_FONT_FILE，
否则依次找 Windows 的 SimHei / 微软雅黑，Linux 的 Noto CJK / 文泉驿。

生成的字模覆盖：
  - GB2312 全部字符（6763 汉字 + 682 中文标点/全角/符号）；
  - 所有 meta.json 的 labels.*.zh 里的汉字（兜住 GB2312 之外的生僻字）；
  - 一组常用补充字（处 / 共 / 无 / 检测 / 类别 / 数量…）；
  - ASCII 可打印字符 32~126（数字、置信度小数、百分号、英文类名都够用）。

每个字模 = 16 行 × 16 bit（每行 2 字节 big-endian），另存一个「步进宽度」：
中文固定 16px，ASCII 按实际墨迹宽度（约 6~9px），混排才不会散开。
为控制仓库体积，生成文件里字模用 zlib 压缩 + base64 存成一整块，运行时按需解压。
"""
import base64
import glob
import json
import os
import string
import sys
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
BACKEND = os.path.dirname(HERE)
DASHBOARD = os.path.dirname(BACKEND)
OUT = os.path.join(BACKEND, "cjk_font.py")

GLYPH_W = 16          # 字模网格宽
GLYPH_H = 16          # 字模网格高（画布 640x360 上 16px，放大到 1280x720 后 32px）
FONT_SIZE = 14         # 基准字号；字面超出 16x16 网格时自动降一档
THRESHOLD = 100        # 抗锯齿灰度二值化阈值

# 常见补充字：以后把标签文案改成「共 3 处」「未检测到」之类也能直接显示
EXTRA_CJK = "处共无未检测类别数量总个只块片中文字识别结果目标区域方框置信度百分之未知"

FONT_CANDIDATES = [
    os.getenv("CJK_FONT_FILE", ""),
    "C:/Windows/Fonts/simhei.ttf",
    "C:/Windows/Fonts/msyh.ttc",
    "C:/Windows/Fonts/simsun.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
    "/usr/share/fonts/truetype/arphic/uming.ttc",
]


def find_font():
    for p in FONT_CANDIDATES:
        if p and os.path.isfile(p):
            return p
    raise SystemExit(
        "找不到中文字体。请设置环境变量 CJK_FONT_FILE 指向一个 TTF/TTC 文件，"
        "例如 Windows: C:/Windows/Fonts/simhei.ttf")


def gb2312_chars():
    """GB2312 全字符集（7445 个）：6763 常用简体汉字 + 682 标点/全角/符号。

    直接按双字节码表解出来，不依赖系统代码页；自定义标签里正常中文都能命中。
    """
    out = set()
    for hi in range(0xA1, 0xF8):
        for lo in range(0xA1, 0xFF):
            try:
                ch = bytes((hi, lo)).decode("gb2312")
            except UnicodeDecodeError:
                continue
            out.add(ch)
    return out


def collect_chars():
    """收集要烘焙的全部字符：GB2312 + ASCII + 场景 meta.json 中文别名。"""
    chars = set(string.printable[:95])       # ASCII 32~126
    chars.update(EXTRA_CJK)
    chars.update(gb2312_chars())
    metas = sorted(glob.glob(os.path.join(DASHBOARD, "rknn", "models", "*", "meta.json")))
    if not metas:
        print("[warn] 没找到任何 meta.json，只生成 GB2312 / ASCII / 补充字", file=sys.stderr)
    for p in metas:
        try:
            with open(p, "r", encoding="utf-8") as f:
                meta = json.load(f)
        except Exception as e:
            print("[warn] 跳过 %s: %s" % (p, e), file=sys.stderr)
            continue
        for cfg in (meta.get("labels") or {}).values():
            zh = cfg.get("zh") if isinstance(cfg, dict) else None
            if zh:
                chars.update(str(zh))
    # 换行/制表符等控制字符没有可见字形，交给运行时按空白跳过
    return sorted(c for c in chars if c.isprintable())


def _font_metrics(font, chars):
    """用 getbbox 求全部字符的联合包围盒（相对绘制原点 (0,0)）。"""
    x0 = y0 = 10 ** 9
    x1 = y1 = -10 ** 9
    for ch in chars:
        if ch.isspace():
            continue
        try:
            box = font.getbbox(ch)
        except Exception:
            box = None
        if not box:
            continue
        x0 = min(x0, box[0])
        y0 = min(y0, box[1])
        x1 = max(x1, box[2])
        y1 = max(y1, box[3])
    if x0 > x1:
        return 0, 0, GLYPH_W, GLYPH_H
    return x0, y0, x1, y1


def render_all(chars, font_path):
    from PIL import Image, ImageDraw, ImageFont

    # 不同字体的 ascent / 字面高度不同（例如 Noto CJK 14px 会顶出 16px 网格被切边）：
    # 按常用汉字（CJK 统一表意区）的 getbbox 选一个能完整放进 16x16 的字号，再把整体
    # 垂直居中。只拿汉字定字号：GB2312 里的拼音声调 / 制表符等符号比汉字高，不能因为
    # 它们把整个字库缩到 11px 糊掉；那些极少出现在标签里的符号允许轻微裁切。
    metrics_src = [c for c in chars if "\u4e00" <= c <= "\u9fff"] or chars
    size = FONT_SIZE
    while True:
        font = ImageFont.truetype(font_path, size)
        bx0, by0, bx1, by1 = _font_metrics(font, metrics_src)
        if (bx1 - bx0) <= GLYPH_W and (by1 - by0) <= GLYPH_H or size <= 9:
            break
        size -= 1
    dy = (GLYPH_H - (by1 - by0)) // 2 - by0      # 垂直居中
    dx = -bx0 if bx0 < 0 else 0                  # 有负左边距时挪回网格内

    out = {}
    for ch in chars:
        img = Image.new("L", (GLYPH_W, GLYPH_H), 0)
        ImageDraw.Draw(img).text((dx, dy), ch, font=font, fill=255)
        px = img.load()
        rows = []
        for y in range(GLYPH_H):
            bits = 0
            for x in range(GLYPH_W):
                if px[x, y] > THRESHOLD:
                    bits |= 1 << (GLYPH_W - 1 - x)
            rows.append(bits)
        if ord(ch) < 128:
            # ASCII：按墨迹右边界定步进，避免 "1" 和 "W" 一样宽
            ink = img.point(lambda v: 255 if v > THRESHOLD else 0).getbbox()
            adv = max(6, min(GLYPH_W, (ink[2] if ink else 6)))
        else:
            adv = GLYPH_W
        raw = bytearray()
        for bits in rows:
            raw += bytes((bits >> 8, bits & 0xFF))
        out[ch] = (adv, bytes(raw))
    return out, size, dx, dy


def _esc(ch):
    """把字符写成 ASCII 安全的 \\uXXXX 转义，文件本身保持纯 ASCII。"""
    o = ord(ch)
    if o > 0xFFFF:
        return "\\U%08x" % o
    return "\\u%04x" % o


def _wrap(text, width):
    return [text[i:i + width] for i in range(0, len(text), width)]


def main():
    font_path = find_font()
    chars = collect_chars()
    glyphs, size, dx, dy = render_all(chars, font_path)
    cjk = [c for c in chars if ord(c) >= 128]

    # 每字 1 byte 步进 + 32 bytes 点阵（16 行 big-endian）
    blob = bytearray()
    for ch in chars:
        adv, raw = glyphs[ch]
        blob.append(adv)
        blob += raw
    packed = zlib.compress(bytes(blob), 9)
    b64 = base64.b64encode(packed).decode("ascii")

    empty = [ch for ch in chars
             if not ch.isspace() and not any(glyphs[ch][1])]
    if empty:
        print("[warn] %d 个字符渲染为空（字体缺字）：%s"
              % (len(empty), "".join(empty[:40])), file=sys.stderr)

    chars_lit = "\n".join('    "%s"' % line
                          for line in _wrap("".join(_esc(c) for c in chars), 72))
    b64_lit = "\n".join('    "%s"' % line for line in _wrap(b64, 96))

    lines = [
        '# -*- coding: utf-8 -*-',
        '"""板端画框用的 16x16 中英文点阵字库 —— 由 tools/gen_cjk_font.py 自动生成，请勿手改。',
        '',
        '板端运行时只需要本文件（纯标准库），不需要 Pillow、不需要字体文件、不需要 FreeType。',
        '覆盖 GB2312 全部字符 + ASCII + 各场景 meta.json 的中文别名，正常中文标签',
        '（包括云端 / 混合引擎手输的自定义类别）都能直接画。改了 meta.json 或出现',
        'GB2312 之外的生僻字时，在开发机重跑生成脚本并同步本文件即可。',
        '数据来源字体：%s（%dpx，dy=%d）' % (os.path.basename(font_path), size, dy),
        '"""',
        'import base64',
        'import functools',
        'import zlib',
        '',
        'GLYPH_W = %d' % GLYPH_W,
        'GLYPH_H = %d' % GLYPH_H,
        'GLYPH_COUNT = %d' % len(glyphs),
        '',
        '# 字符表（顺序与字模数据一一对应；已转义为 ASCII）',
        '_CHARS = (',
        chars_lit,
        ')',
        '',
        '# 每字 %d bytes：1 byte 步进宽度 + 32 bytes 点阵；整体 zlib 压缩 + base64' % 33,
        '_GLYPHS_B64 = (',
        b64_lit,
        ')',
        '',
        '_ZERO_ROWS = (0,) * GLYPH_H',
        '_INDEX = None',
        '_RAW = None',
        '',
        '',
        'def _load():',
        '    """首次使用时解压字模数据（纯标准库，线程安全由 GIL 保证）。"""',
        '    global _INDEX, _RAW',
        '    if _INDEX is None:',
        '        index = {c: i for i, c in enumerate(_CHARS)}',
        '        raw = zlib.decompress(base64.b64decode(_GLYPHS_B64))',
        '        _INDEX, _RAW = index, raw',
        '    return _INDEX, _RAW',
        '',
        '',
        '@functools.lru_cache(maxsize=512)',
        'def glyph(ch):',
        '    """返回 (步进宽度, rows)；rows 为 16 个 int，bit15..bit0 对应左->右 16 像素。',
        '    字库里没有的字符返回 None（调用方画方框并上报缺字）。',
        '    """',
        '    index, raw = _load()',
        '    i = index.get(ch)',
        '    if i is None:',
        '        return None',
        '    off = i * %d' % (1 + GLYPH_H * 2),
        '    adv = raw[off]',
        '    body = raw[off + 1:off + 1 + GLYPH_H * 2]',
        '    if not any(body):',
        '        return adv, _ZERO_ROWS',
        '    return adv, tuple((body[k * 2] << 8) | body[k * 2 + 1]',
        '                     for k in range(GLYPH_H))',
        '',
        '',
        'def measure(text):',
        '    """标签文字的像素宽度（含每字 1px 间距）。"""',
        '    index, raw = _load()',
        '    w = 0',
        '    for c in (text or ""):',
        '        i = index.get(c)',
        '        w += (raw[i * %d] if i is not None else GLYPH_W) + 1' % (1 + GLYPH_H * 2),
        '    return w',
        '',
        '',
        'def missing(text):',
        '    """返回 text 中字库没有的字符（空白不算），供 /api/detect/status 提示。"""',
        '    index, _ = _load()',
        '    return sorted({c for c in (text or "")',
        '                  if not c.isspace() and c not in index})',
        '',
    ]
    with open(OUT, "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(lines))

    print("字体      :", font_path)
    print("字号/偏移 :", size, "dx=%d dy=%d" % (dx, dy))
    print("输出      :", OUT)
    print("字符数    : %d（非 ASCII %d，ASCII %d）"
          % (len(glyphs), len(cjk), len(chars) - len(cjk)))
    print("文件大小  : %d bytes" % os.path.getsize(OUT))


if __name__ == "__main__":
    main()
