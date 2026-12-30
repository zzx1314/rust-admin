#!/usr/bin/env python3
"""航点计划模式自检：计划 ID 存证目录 + 两类任务（存在性 / 数量）判定。

两类任务（`check_type`）：

- `exist`（检测是否存在）：命中即存证；数量不参与判定，未命中只算「没找到」；
- `count`（检测数量是否正确）：命中后把检出数量与 `expect_count` 比对，不一致告警；
  窗口结束仍未命中 = 0 ≠ N，同样算数量不一致。

为什么单独一个工具：这条逻辑（`detect.DetectManager._plan_frame` / `_plan_flush` /
`_plan_miss`）是纯状态机，跟推理、ffmpeg 无关，但现场排「为什么没告警 / 为什么数量
判错」时必须能脱离整条链路单独验证。这里把 `evidence.save_frame` 换成「直接写文件」
的桩，其余代码路径与板端完全一致。

用法（板端或开发机都行，Python 3.8+）：

    python3 backend/tools/plan_count_selftest.py
"""
import json
import os
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
BACKEND = os.path.dirname(HERE)
sys.path.insert(0, BACKEND)

import config  # noqa: E402
import detect  # noqa: E402
import evidence  # noqa: E402


def _install_stubs(root):
    """把落盘改成「桩」：不跑 ffmpeg，也不碰 /tmp 下的真实帧文件。"""
    config.DETECT_JOBS_DIR = os.path.join(root, "detect_jobs")
    config.DETECT_FRAME_DIR = os.path.join(root, "frames")
    # 媒体归档也指到临时目录：开发机上没有 /media/media-data（板端才有），
    # 真往那儿写真会 EACCES，自检就变成「一步三行报错」。
    config.MEDIA_DATA_DIR = os.path.join(root, "media-data", "picture")
    config.DETECT_PLAN_COUNT_SAMPLE = 3
    config.DETECT_PLAN_SAVE_FRAMES = 3
    detect.FRAME_DIR = config.DETECT_FRAME_DIR
    detect.EVENTS_FILE = os.path.join(config.DETECT_FRAME_DIR, "events.jsonl")
    os.makedirs(config.DETECT_FRAME_DIR, exist_ok=True)

    def fake_save_frame(jpg_path, boxes, frame_w, frame_h, out_path, banner=None):
        os.makedirs(os.path.dirname(out_path), exist_ok=True)
        with open(out_path, "wb") as f:
            # 画框的桩：内容故意与原始帧不同，便于断言「媒体归档没画框」
            f.write(b"\xff\xd8boxed-jpeg")
        return True

    evidence.save_frame = fake_save_frame


RAW_JPEG = b"\xff\xd8stub-jpeg"      # 抓帧线程给的原始帧（未画框）


def _box(i=0):
    return {"label": "extinguisher", "zh": "灭火器", "color": "#E24B4A", "conf": 0.9,
            "x1": 10 + i * 20, "y1": 10, "x2": 60 + i * 20, "y2": 80,
            "count": 1, "text": "灭火器 1处 0.90"}


def _run(manager, cam, total, events, ts=None):
    """推一帧命中（`total` 个框），返回本次新增的 plan_hit（可能没有）。"""
    before = len(events)
    boxes = [_box(i) for i in range(total)]
    manager._plan_frame(cam, RAW_JPEG, boxes,
                        {"extinguisher": total}, {"w": 640, "h": 360}, ts=ts)
    hits = [e for e in events[before:] if e.get("type") == "plan_hit"]
    return hits[0] if hits else None


def _run_boxes(manager, cam, boxes, counts, ts=None):
    """推一帧指定框（多类别用），返回本次新增的 plan_hit（可能没有）。"""
    manager._plan_frame(cam, RAW_JPEG, boxes, counts, {"w": 640, "h": 360}, ts=ts)


def _sample(manager, cam, total, events):
    """按 DETECT_PLAN_COUNT_SAMPLE 帧推完一轮采样，返回最终 plan_hit。"""
    hit = None
    for _ in range(max(1, config.DETECT_PLAN_COUNT_SAMPLE)):
        hit = _run(manager, cam, total, events) or hit
    return hit


def main():
    root = tempfile.mkdtemp(prefix="plan_selftest_")
    _install_stubs(root)

    manager = detect.manager
    events = []
    manager.set_publisher(events.append)
    manager.cfg.update({"task": "firextinguisher", "labels": None, "conf": 0.25,
                        "cams": ["dogcam"], "fps": 3})

    failures = []

    def check(name, ok, detail=""):
        print(("  OK   " if ok else "  FAIL ") + name + (("  <- " + detail) if detail and not ok else ""))
        if not ok:
            failures.append(name)

    def miss_of(point_index):
        """最近一条该航点的 plan_miss（同一个下标可能先后用于不同用例）。"""
        found = [e for e in events if e.get("type") == "plan_miss"
                 and e.get("point_index") == point_index]
        return found[-1] if found else None

    # ---- 任务类型 1：只判是否存在（数量即使误传也不参与判定）----
    manager.set_plan("SELFTEST-PLAN", 0, 3, "exist")
    hit = _sample(manager, "dogcam", 2, events)      # 检出 2 个（与 3 不同，但存在性任务不判）
    check("存在性：生成 plan_hit", hit is not None)
    if hit:
        check("存在性：check_type=exist", hit.get("check_type") == "exist", str(hit.get("check_type")))
        check("存在性：count_ok=None（不判数量）", hit.get("count_ok") is None, str(hit.get("count_ok")))
        check("存在性：count_alert=false", hit.get("count_alert") is False)
        # 告警要写清是哪一路相机识别的（客户端转成 `ai_detect.cam/camTitle`）
        check("存在性：plan_hit 带相机 id + 中文名",
              hit.get("found_cam") == "dogcam"
              and hit.get("found_cam_title") == config.CAMERAS["dogcam"]["title"],
              "%s / %s" % (hit.get("found_cam"), hit.get("found_cam_title")))
        check("存在性：存证目录 = 计划/航点",
              os.path.basename(os.path.dirname(hit["dir"])) == "SELFTEST-PLAN"
              and os.path.basename(hit["dir"]) == "pt0", hit["dir"])
        check("存在性：图片 + result.json 都在",
              all(os.path.isfile(os.path.join(hit["dir"], n))
                  for n in (os.path.basename(hit["evidence"]), "result.json")),
              hit["dir"])
        # 单个类别也各写一张：**第一次出现就落盘**，客户端不等 `plan_hit` 就能带图发卡片
        # （等 3 帧采样的话，航段上只露一两帧的目标要等窗口收尾，群里就成了
        #  「信息、信息、图片、图片」，2026-12-03 AL-1717 / AL-1718）
        by_label = hit.get("evidence_by_label") or {}
        check("单个类别：也写 labels/（第一次出现就落盘）",
              set(by_label) == {"extinguisher"},
              str(sorted(by_label)))
        check("单个类别：图落盘且只画自己那一类",
              all(os.path.isfile(p) for p in by_label.values())
              and all(os.path.basename(os.path.dirname(p)) == "labels"
                      for p in by_label.values()),
              str(by_label))

    # ---- 任务类型 2：数量一致 ----
    manager.set_plan("SELFTEST-PLAN", 1, 3, "count")
    hit = _sample(manager, "cam0", 3, events)
    check("数量一致：生成 plan_hit", hit is not None)
    if hit:
        check("数量一致：found_count=3", hit.get("found_count") == 3, str(hit.get("found_count")))
        check("数量一致：count_ok=true", hit.get("count_ok") is True, str(hit.get("count_ok")))
        check("数量一致：count_alert=false", hit.get("count_alert") is False)

    # ---- 媒体归档（中台「同步媒体」从这里取图）----
    manager.set_plan("SELFTEST-MEDIA", 0, 2, "count")
    hit = _sample(manager, "dogcam", 2, events)
    check("媒体归档：plan_hit 带 media_dir", hit is not None and bool(hit.get("media_dir")))
    if hit:
        frames = hit.get("media_frames") or []
        check("媒体归档：固定保存 3 帧", len(frames) == 3, str(len(frames)))
        check("媒体归档：帧都落盘",
              all(os.path.isfile(os.path.join(hit["media_dir"], n)) for n in frames),
              hit["media_dir"])
        check("媒体归档：目录布局 = 计划/航点",
              os.path.basename(os.path.dirname(hit["media_dir"])) == "SELFTEST-MEDIA"
              and os.path.basename(hit["media_dir"]) == "pt0", hit["media_dir"])
        check("媒体归档：result.json 与图同目录",
              os.path.isfile(os.path.join(hit["media_dir"], "result.json")))
        # 媒体归档是中台「媒体资源」里的训练数据：必须是相机原始帧，不能带框
        check("媒体归档：存原始帧（未画框）",
              all(open(os.path.join(hit["media_dir"], n), "rb").read() == RAW_JPEG
                  for n in frames), hit["media_dir"])
        # 临时存证（detect_jobs）与媒体归档是两份目录：前者会被 ai_cleanup 删，
        # 后者要留给中台媒体资源，两者不能是同一个路径。
        check("媒体归档与临时存证目录分离",
              os.path.abspath(hit["media_dir"]) != os.path.abspath(hit["dir"]),
              "%s vs %s" % (hit["media_dir"], hit["dir"]))

    # ---- 采集总开关（中台 `media_capture_enabled`，默认关）----
    # 关着的时候只写告警证据图（detect_jobs），不往媒体归档目录攒训练图。
    manager.set_plan("SELFTEST-NOCAP", 0, 1, "exist", media_dir=None,
                     save_frames=None, capture_enabled=False)
    hit = _sample(manager, "dogcam", 1, events)
    check("采集关闭：仍然生成 plan_hit 与证据图",
          hit is not None and bool(hit.get("evidence")),
          str(hit and hit.get("evidence")))
    if hit:
        check("采集关闭：plan_hit 不带媒体归档",
              not hit.get("media_dir") and not (hit.get("media_frames") or []),
              str(hit.get("media_dir")))
        check("采集关闭：媒体目录没被创建",
              not os.path.isdir(evidence.media_plan_dir("SELFTEST-NOCAP", 0)),
              evidence.media_plan_dir("SELFTEST-NOCAP", 0))
        check("采集关闭：result.json 照常落盘",
              os.path.isfile(os.path.join(hit["dir"], "result.json")), hit["dir"])

    # 老平台 / 工具自测不传开关：默认仍然是开（历史行为），不能被默默关掉。
    manager.set_plan("SELFTEST-LEGACY-CAP", 0, 1, "exist")
    hit = _sample(manager, "dogcam", 1, events)
    check("采集默认开：不传开关时仍然写媒体归档",
          hit is not None and bool(hit.get("media_dir")),
          str(hit and hit.get("media_dir")))

    # ---- 证据图按类别各一份（同一航点检出两类目标）----
    # 整帧图（`evidence`）取「总框数最多」那一帧：两类目标分别在不同帧命中时，
    # 图上往往只有其中一类的框，群里另一条告警看到的就是别人的画面。
    # 所以按类别另存一份 `pt<n>/labels/<类别>_<时间戳>.jpg`。
    def boxes_of(label, i=0):
        box = _box(i)
        box["label"] = label
        box["zh"] = label
        return box

    manager.set_plan("SELFTEST-LABELS", 0, None, "exist")
    before = len(events)
    _run_boxes(manager, "dogcam", [boxes_of("car")], {"car": 1})
    _run_boxes(manager, "dogcam", [boxes_of("trash_bin")], {"trash_bin": 1})
    _run_boxes(manager, "dogcam", [boxes_of("car"), boxes_of("trash_bin", 1)],
               {"car": 1, "trash_bin": 1})
    hit = next((e for e in events[before:] if e.get("type") == "plan_hit"), None)
    check("按类别证据图：生成 plan_hit", hit is not None)
    if hit:
        by_label = hit.get("evidence_by_label") or {}
        check("按类别证据图：每类一份",
              set(by_label) == {"car", "trash_bin"}, str(sorted(by_label)))
        paths = list(by_label.values())
        check("按类别证据图：各是各自的文件",
              len(set(paths)) == len(paths), str(paths))
        check("按类别证据图：都在 labels/ 子目录",
              all(os.path.basename(os.path.dirname(p)) == "labels" for p in paths),
              str(paths))
        check("按类别证据图：都落盘", all(os.path.isfile(p) for p in paths), str(paths))
        check("按类别证据图：整帧图仍然是点目录那层",
              os.path.dirname(hit.get("evidence") or "") == hit["dir"],
              str(hit.get("evidence")))
        result_json = os.path.join(hit["dir"], "result.json")
        with open(result_json, encoding="utf-8") as f:
            saved = json.load(f)
        check("按类别证据图：result.json 也记了每类的路径",
              set(saved.get("evidence_by_label") or {}) == {"car", "trash_bin"},
              str(saved.get("evidence_by_label")))
        check("按类别证据图：plan_hit 带 evidence_drawn=true",
              saved.get("evidence_drawn") is True, str(saved.get("evidence_drawn")))
        meta = saved.get("label_evidence_meta") or {}
        check("按类别证据图：每类图记了来源（ts/cam/count/drawn）",
              set(meta) == {"car", "trash_bin"}
              and all({"ts", "cam", "count", "drawn"} <= set(v)
                      and v.get("drawn") is True
                      for v in meta.values()),
              str(meta))

    # ---- 中文 / 自定义标签：文件名带稳定哈希 + 写完立刻补推 evidence_update ----
    # 旧 `_safe_label` 把非 ASCII 全换成 `_` 再 strip：`车停在停车位中` 与
    # `车未停在停车位中` 都退化成 `label`，同一秒互相覆盖、客户端也扫不到。
    check("中文标签文件名带稳定哈希（与客户端同一口径）",
          detect._safe_label("车停在停车位中") == "label_7a4946c5"
          and detect._safe_label("车未停在停车位中") == "label_c018f035"
          and detect._safe_label("Car") == "Car",
          "%s / %s" % (detect._safe_label("车停在停车位中"),
                       detect._safe_label("车未停在停车位中")))
    manager.set_plan("SELFTEST-CJK", 0, None, "exist")
    before = len(events)
    _run_boxes(manager, "dogcam",
               [boxes_of("车停在停车位中"), boxes_of("车未停在停车位中", 1)],
               {"车停在停车位中": 1, "车未停在停车位中": 1},
               ts=1700000100.0)
    updates = [e for e in events[before:] if e.get("type") == "evidence_update"]
    cjk_paths = dict((manager.plan or {}).get("evidence_paths") or {})
    check("evidence_update：写完按类别证据图立刻补推路径（不等下一帧 detect）",
          bool(updates)
          and set(updates[-1].get("evidence_by_label") or {})
          == {"车停在停车位中", "车未停在停车位中"},
          str(updates))
    check("evidence_update：两个中文标签各写各的文件、不互相覆盖",
          len(cjk_paths) == 2
          and len(set(cjk_paths.values())) == 2
          and all(os.path.isfile(p) for p in cjk_paths.values()),
          str(cjk_paths))

    # ---- 航段窗口：结论写完以后新命中的类别也要有自己的图 ----
    # 2026-12-03 现场 AL-1715 / AL-1716（导航模式 航段 1→2）：先检出 fire_extinguisher，
    # 板端 3 帧就打完结论（`done=True`）并发 `plan_hit`，几十秒后航段中途又检出
    # trash_bin——那时 `_plan_frame` 直接返回，整个窗口只剩第一类那张整帧图，
    # 群里两条告警内容不同、图一模一样。
    manager.set_plan("SELFTEST-LEG-LABELS", 0, None, "exist")
    # 第一帧就落一张：客户端不必等 `plan_hit`（3 帧采样）才拿到图
    _run_boxes(manager, "dogcam", [_box(0)], {"extinguisher": 1})
    first = dict((manager.plan or {}).get("evidence_paths") or {})
    check("航段窗口：第一次命中就落一张图（不等 3 帧采样）",
          set(first) == {"extinguisher"}, str(sorted(first)))
    for _ in range(max(1, config.DETECT_PLAN_COUNT_SAMPLE) - 1):
        _run_boxes(manager, "dogcam", [_box(0)], {"extinguisher": 1})
    leg = manager.plan or {}
    check("航段窗口：结论写完 done=True", bool(leg.get("done")))
    check("航段窗口：整帧图那类不再重复写 labels/", len(leg.get("evidence_paths") or {}) == 1,
          str(leg.get("evidence_paths")))
    _run_boxes(manager, "dogcam", [boxes_of("trash_bin")], {"trash_bin": 1})
    paths = dict((manager.plan or {}).get("evidence_paths") or {})
    check("航段窗口：后出现的类别也有自己的证据图",
          set(paths) == {"extinguisher", "trash_bin"}, str(sorted(paths)))
    check("航段窗口：落在 labels/ 子目录",
          all(os.path.basename(os.path.dirname(p)) == "labels" for p in paths.values()),
          str(paths))
    check("航段窗口：都落盘", all(os.path.isfile(p) for p in paths.values()), str(paths))
    for _ in range(max(1, config.DETECT_PLAN_COUNT_SAMPLE)):
        _run_boxes(manager, "dogcam", [boxes_of("trash_bin")], {"trash_bin": 1})
    check("航段窗口：同一类别只写一次",
          len(dict((manager.plan or {}).get("evidence_paths") or {})) == 2,
          str((manager.plan or {}).get("evidence_paths")))

    # ---- 航段近距策略（scope=leg）：画面下方 1/3 才算近距；10s 采集间隔 ----
    manager.set_plan("SELFTEST-LEG-NEAR", 0, None, "exist", scope="leg",
                     leg_alert_interval=10, leg_min_box_ratio=0.02)

    def big_box(x1, y1, x2, y2, label="extinguisher"):
        return {"label": label, "zh": "灭火器", "color": "#E24B4A", "conf": 0.9,
                "x1": x1, "y1": y1, "x2": x2, "y2": y2, "count": 1,
                "text": "灭火器 1处 0.90"}

    _run_boxes(manager, "dogcam", [big_box(100, 10, 400, 220)], {"extinguisher": 1},
               ts=1700000000.0)  # 画面上方 2/3（y2=220/360≈0.61 < 2/3）：不落图
    check("航段近距：画面上方 2/3 不落证据图",
          not ((manager.plan or {}).get("evidence_paths") or {}),
          str((manager.plan or {}).get("evidence_paths")))
    _run_boxes(manager, "dogcam", [big_box(100, 250, 300, 350)], {"extinguisher": 1},
               ts=1700000010.0)  # 下方 1/3（y2=350/360≈0.97）：落一张
    near_first = dict((manager.plan or {}).get("evidence_paths") or {})
    check("航段近距：进入画面下方 1/3 落第一张图",
          set(near_first) == {"extinguisher"}
          and os.path.isfile(near_first.get("extinguisher", "")),
          str(near_first))
    # 10s 采集间隔内连续帧不重复写
    for step in range(1, 10):
        _run_boxes(manager, "dogcam", [big_box(100, 250, 300, 350)], {"extinguisher": 1},
                   ts=1700000010.0 + step)
    near_same = dict((manager.plan or {}).get("evidence_paths") or {})
    check("航段近距：10s 采集间隔内不重复落新图",
          near_same.get("extinguisher") == near_first.get("extinguisher"),
          str(near_same))
    _run_boxes(manager, "dogcam", [big_box(100, 250, 300, 350)], {"extinguisher": 1},
               ts=1700000021.0)  # 满 10s：再落一张新图
    near_next = dict((manager.plan or {}).get("evidence_paths") or {})
    check("航段近距：满 10s 按采集频率再落一张新图",
          near_next.get("extinguisher") != near_first.get("extinguisher")
          and os.path.isfile(near_next.get("extinguisher", "")),
          str(near_next))

    # ---- 航段近距方位可选：上 / 下 / 左 / 右各看对应 1/3 区域 ----
    # 帧尺寸 640x360（`_run_boxes`）：1/3 ≈ 213px / 120px，2/3 ≈ 427px / 240px。
    for zone, far_box, near_box in (
        ("top", big_box(100, 250, 300, 350), big_box(100, 10, 300, 110)),
        ("bottom", big_box(100, 10, 300, 90), big_box(100, 250, 300, 350)),
        ("left", big_box(300, 100, 500, 250), big_box(10, 100, 180, 250)),
        ("right", big_box(100, 100, 300, 250), big_box(450, 100, 620, 250)),
    ):
        manager.set_plan("SELFTEST-LEG-ZONE-" + zone.upper(), 0, None, "exist",
                         scope="leg", leg_alert_interval=0, leg_near_zone=zone)
        _run_boxes(manager, "dogcam", [far_box], {"extinguisher": 1},
                   ts=1700000110.0)
        paths = dict((manager.plan or {}).get("evidence_paths") or {})
        check("航段近距方位 %s：区域外不落图" % zone, not paths, str(paths))
        _run_boxes(manager, "dogcam", [near_box], {"extinguisher": 1},
                   ts=1700000111.0)
        paths = dict((manager.plan or {}).get("evidence_paths") or {})
        check("航段近距方位 %s：区域内落图" % zone,
              set(paths) == {"extinguisher"}
              and os.path.isfile(paths.get("extinguisher", "")), str(paths))

    # ---- 航段近距范围可自定义（默认 1/3，5%~95%）----
    # 帧尺寸 640x360：默认 1/3 下方边界 = 240；fraction=0.6 边界 = 360*(1-0.6) = 144。
    manager.set_plan("SELFTEST-LEG-FRAC-DEFAULT", 0, None, "exist",
                     scope="leg", leg_alert_interval=0)
    check("航段近距范围：缺省回落 1/3",
          abs((manager.plan or {}).get("leg_near_fraction", 0) - 1.0 / 3.0) < 1e-9,
          str((manager.plan or {}).get("leg_near_fraction")))
    _run_boxes(manager, "dogcam", [big_box(100, 150, 300, 220)], {"extinguisher": 1},
               ts=1700000120.0)
    check("航段近距范围 1/3：底边 220 < 240 不落图",
          not (manager.plan or {}).get("evidence_paths"),
          str((manager.plan or {}).get("evidence_paths")))

    manager.set_plan("SELFTEST-LEG-FRAC-CUSTOM", 0, None, "exist",
                     scope="leg", leg_alert_interval=0, leg_near_zone="bottom",
                     leg_near_fraction=0.6)
    check("航段近距范围：自定义 0.6 生效",
          abs((manager.plan or {}).get("leg_near_fraction", 0) - 0.6) < 1e-9,
          str((manager.plan or {}).get("leg_near_fraction")))
    _run_boxes(manager, "dogcam", [big_box(100, 20, 300, 100)], {"extinguisher": 1},
               ts=1700000121.0)
    check("航段近距范围 0.6：底边 100 < 144 不落图",
          not (manager.plan or {}).get("evidence_paths"),
          str((manager.plan or {}).get("evidence_paths")))
    _run_boxes(manager, "dogcam", [big_box(100, 150, 300, 220)], {"extinguisher": 1},
               ts=1700000122.0)
    paths = dict((manager.plan or {}).get("evidence_paths") or {})
    check("航段近距范围 0.6：底边 220 >= 144 落图",
          set(paths) == {"extinguisher"} and os.path.isfile(paths.get("extinguisher", "")),
          str(paths))
    check("航段近距范围：越界钳制到 5%~95%",
          abs(detect._leg_near_fraction(-1) - 0.05) < 1e-9
          and abs(detect._leg_near_fraction(9) - 0.95) < 1e-9)

    # ---- 航段目标占比过滤（开关 + 最小 / 最大占比，面积 = 画框 / 整帧）----
    manager.set_plan("SELFTEST-LEG-RATIO", 0, None, "exist", scope="leg",
                     leg_alert_interval=0, leg_box_ratio_enabled=True,
                     leg_min_box_ratio=0.02, leg_max_box_ratio=0.10)
    ratio_plan = manager.plan or {}
    check("航段占比过滤：计划记录开关 / 最小 / 最大",
          ratio_plan.get("leg_box_ratio_enabled") is True
          and abs(ratio_plan.get("leg_min_box_ratio", 0) - 0.02) < 1e-9
          and abs(ratio_plan.get("leg_max_box_ratio", 0) - 0.10) < 1e-9,
          str({k: ratio_plan.get(k) for k in (
              "leg_box_ratio_enabled", "leg_min_box_ratio", "leg_max_box_ratio")}))
    # 帧 640x360：约 1% 框、4% 框、24% 框
    ratio_frame = {"w": 640, "h": 360}
    small_box = big_box(10, 200, 70, 236)
    medium_box = big_box(100, 200, 260, 254)
    large_box = big_box(100, 150, 484, 294)
    kept = detect._filter_boxes_by_ratio(
        [small_box, medium_box, large_box], ratio_frame, 0.02, 0.10)
    check("航段占比过滤：只留 [2%, 10%] 内的框",
          kept == [medium_box], "kept=%d" % len(kept))
    check("航段占比过滤：min > max 自动互换",
          detect._filter_boxes_by_ratio(
              [small_box, medium_box, large_box], ratio_frame, 0.10, 0.02)
          == [medium_box])
    check("航段占比过滤：无坐标不拦（未知≠没有）",
          detect._filter_boxes_by_ratio([{"label": "x"}], ratio_frame, 0.02, 0.10)
          == [{"label": "x"}])
    # `_emit` 出口过滤：存在性 / 数量 / 证据图 / OSD 用的都是过滤后的框
    ratio_slot = {
        "task": "firextinguisher",
        "info": {"labels": [
            {"name": "extinguisher", "zh": "灭火器", "color": "#E24B4A"}]},
        "labels": None, "conf": 0.25, "engine": "local",
    }
    ratio_resp = {"ok": True, "boxes": [
        {"label": "extinguisher", "score": 0.9,
         "x1": 10, "y1": 200, "x2": 70, "y2": 236},
        {"label": "extinguisher", "score": 0.9,
         "x1": 100, "y1": 200, "x2": 260, "y2": 254},
    ], "frame": ratio_frame}
    emitted, emitted_counts = manager._emit(
        "dogcam", ratio_slot, ratio_resp, 1700000200.0)
    check("航段占比过滤：_emit 丢掉过小框，counts 同步减少",
          len(emitted) == 1 and emitted_counts.get("extinguisher") == 1,
          "boxes=%d counts=%s" % (len(emitted), emitted_counts))

    # ---- 多模型航段：每个动作自己的航段策略（models[*].legNearZone / legAlertInterval）----
    # 同一段两个模型可以各配各的近距方位 / 采集间隔；`models[*]` 没带才用窗口级那份。
    manager.set_plan(
        "SELFTEST-LEG-MULTI", 0, None, "exist", scope="leg",
        leg_alert_interval=10, leg_near_zone="bottom",
        models=[
            {"task": "model_a", "labels": ["extinguisher"], "conf": 0.3,
             "checkType": "exist", "actionIndex": 0,
             "legNearZone": "left", "legNearFraction": 0.5, "legAlertInterval": 0},
            {"task": "model_b", "labels": ["trash_bin"], "conf": 0.3,
             "checkType": "exist", "actionIndex": 1},
        ])
    plans = dict(manager.plans or {})
    check("多模型航段：两个模型各一份计划", set(plans) == {"model_a", "model_b"},
          str(sorted(plans)))
    check("多模型航段：第 1 个模型用自己的近距方位 / 范围 / 采集间隔",
          plans.get("model_a", {}).get("leg_near_zone") == "left"
          and abs(plans.get("model_a", {}).get("leg_near_fraction", 0) - 0.5) < 1e-9
          and plans.get("model_a", {}).get("leg_alert_interval") == 0,
          str(plans.get("model_a")))
    check("多模型航段：没带策略的模型回落到窗口级那份",
          plans.get("model_b", {}).get("leg_near_zone") == "bottom"
          and abs(plans.get("model_b", {}).get("leg_near_fraction", 0) - 1.0 / 3.0) < 1e-9
          and plans.get("model_b", {}).get("leg_alert_interval") == 10,
          str(plans.get("model_b")))

    # ---- 任务类型 2：数量不一致 ----
    manager.set_plan("SELFTEST-PLAN", 2, 5, "count")
    hit = _sample(manager, "cam0", 3, events)
    check("数量不一致：生成 plan_hit", hit is not None)
    if hit:
        check("数量不一致：count_ok=false", hit.get("count_ok") is False)
        check("数量不一致：count_alert=true", hit.get("count_alert") is True)

    # ---- 旧调用口径：只传 expect_count 就当数量任务 ----
    manager.set_plan("SELFTEST-LEGACY", 0, 2)
    hit = _sample(manager, "cam0", 1, events)
    check("旧口径：给了数量即数量任务",
          hit is not None and hit.get("check_type") == "count"
          and hit.get("count_alert") is True, str(hit and hit.get("check_type")))

    # ---- 未命中：存在性 = 没找到；数量 = 数量不一致（0 ≠ N）----
    manager.set_plan("SELFTEST-MISS", 0, None, "exist")
    manager._plan_flush("窗口结束")
    miss = miss_of(0)
    check("未命中(存在性)：发 plan_miss", miss is not None)
    if miss:
        check("未命中(存在性)：count_alert=false", miss.get("count_alert") is False)
        check("未命中(存在性)：found=false", miss.get("found") is False)

    manager.set_plan("SELFTEST-MISS2", 0, 3, "count")
    manager._plan_flush("窗口结束")
    miss = miss_of(0)
    check("未命中(数量)：发 plan_miss", miss is not None and miss.get("expect_count") == 3)
    if miss:
        check("未命中(数量)：count_alert=true", miss.get("count_alert") is True)
        check("未命中(数量)：result.json 已落盘",
              bool(miss.get("result_json")) and os.path.isfile(miss["result_json"]))

    # ---- 采样中途收尾（窗口结束 / 换计划）不丢证据 ----
    manager.set_plan("SELFTEST-PLAN", 3, 1, "count")
    first = _run(manager, "dogcam", 1, events)   # 只有第 1 帧，采样还没完
    check("采样中：暂不发 plan_hit", first is None)
    manager._plan_flush("窗口结束")
    hit = next((e for e in events if e.get("type") == "plan_hit"
                and e.get("point_index") == 3), None)
    check("采样中收尾：仍然落盘", hit is not None and bool(hit.get("result_json")))
    if hit:
        check("采样中收尾：reason 为窗口结束", hit.get("reason") == "窗口结束", str(hit.get("reason")))

    # ---- 换计划时上一个采样自动收尾 ----
    manager.set_plan("SELFTEST-PLAN", 4, 1, "count")
    _run(manager, "dogcam", 1, events)
    manager.set_plan("SELFTEST-OTHER", 0, 1, "exist")
    check("换计划：旧计划被收尾",
          any(e.get("type") == "plan_hit" and e.get("point_index") == 4 for e in events))

    # ---- 多模型（一个航点配两个「AI 识别」）：各一份计划、各一条结论 ----
    #
    # 现场（2026-12-10 RT-036）：一个航点先配「垃圾桶数量核对」，后来又加了
    # 「垃圾溢出」—— 板端每个模型一个进程同时识别，结论必须**分开**：
    # 各自的 check_type / expect_count、各自的证据图（同名类别不能互相覆盖）。
    manager.set_plan("SELFTEST-MULTI", 0, None, None, models=[
        {"task": "model_a", "labels": ["extinguisher"], "conf": 0.3,
         "check_type": "count", "expect_count": 3},
        {"task": "model_b", "labels": ["overflow"], "conf": 0.3,
         "check_type": "exist", "alert_when_missing": True},
    ])
    check("多模型：每个模型一份计划", set(manager.plans) == {"model_a", "model_b"},
          str(sorted(manager.plans)))
    check("多模型：各自的检查类型 / 数量",
          manager.plans["model_a"]["check_type"] == "count"
          and manager.plans["model_a"]["expect_count"] == 3
          and manager.plans["model_b"]["check_type"] == "exist"
          and manager.plans["model_b"]["expect_count"] is None,
          str([(k, v["check_type"], v["expect_count"]) for k, v in manager.plans.items()]))

    def run_task(task, boxes, counts):
        for _ in range(max(1, config.DETECT_PLAN_COUNT_SAMPLE)):
            manager._plan_frame("dogcam", RAW_JPEG, boxes, counts,
                                {"w": 640, "h": 360}, task=task)

    # model_a：2 个框（expect 3 → 数量不一致）；model_b：1 个框（存在性）
    before = len(events)
    run_task("model_a", [_box(0), _box(1)], {"extinguisher": 2})
    run_task("model_b", [dict(_box(0), label="overflow", zh="溢出")], {"overflow": 1})
    hits = [e for e in events[before:] if e.get("type") == "plan_hit"]
    check("多模型：两个模型各一条 plan_hit（互不顶替）", len(hits) == 2,
          str([(h.get("task"), h.get("found_count")) for h in hits]))
    by_task = {h.get("task"): h for h in hits}
    hit_a = by_task.get("model_a")
    hit_b = by_task.get("model_b")
    check("多模型：结论按模型分开",
          hit_a is not None and hit_a.get("expect_count") == 3
          and hit_a.get("found_count") == 2 and hit_a.get("count_alert") is True
          and hit_b is not None and hit_b.get("check_type") == "exist"
          and hit_b.get("count_ok") is None,
          str([(k, v.get("expect_count"), v.get("found_count"), v.get("count_ok"))
               for k, v in by_task.items()]))
    if hit_a:
        labels = hit_a.get("evidence_by_label") or {}
        check("多模型：证据键带模型前缀（同名类别不串）",
              set(labels) == {"model_a|extinguisher"}, str(sorted(labels)))
        check("多模型：证据文件名带模型前缀",
              all(os.path.basename(p).startswith("model_a__") for p in labels.values()),
              str(list(labels.values())))
        check("多模型：结果文件按模型分开",
              bool(hit_a.get("result_json"))
              and os.path.basename(hit_a["result_json"]) == "result.model_a.json",
              str(hit_a.get("result_json")))
    if hit_a and hit_b:
        # 整帧存证也是写在**同一个** `pt<n>/` 里：文件名必须带模型前缀，否则
        # ① 同一秒两个模型互相覆盖；② 客户端「拿不到 plan_hit.evidence 时扫点目录
        # 取最新一张」会把另一个模型的画面挂到这一类的告警上
        # （2026-12-14 AL-2426 / AL-2427：garbage_bin 的告警配的是灭火器那张）。
        frame_a = os.path.basename(hit_a.get("evidence") or "")
        frame_b = os.path.basename(hit_b.get("evidence") or "")
        check("多模型：整帧存证文件名为按模型前缀分开",
              frame_a.startswith("model_a__") and frame_b.startswith("model_b__")
              and hit_a.get("evidence") != hit_b.get("evidence"),
              str([hit_a.get("evidence"), hit_b.get("evidence")]))
        check("多模型：两份整帧存证都落盘（没互相覆盖）",
              os.path.isfile(hit_a.get("evidence") or "")
              and os.path.isfile(hit_b.get("evidence") or ""),
              str([hit_a.get("evidence"), hit_b.get("evidence")]))

    # 收尾：model_b 已经有结论；再建一个新计划，只让 model_a 命中 → model_b 未命中
    manager.set_plan("SELFTEST-MULTI2", 1, None, None, models=[
        {"task": "model_a", "labels": ["extinguisher"], "conf": 0.3,
         "check_type": "count", "expect_count": 1},
        {"task": "model_b", "labels": ["overflow"], "conf": 0.3,
         "check_type": "count", "expect_count": 2},
    ])
    run_task("model_a", [_box(0)], {"extinguisher": 1})
    before = len(events)
    manager._plan_flush("窗口结束")
    miss = [e for e in events[before:] if e.get("type") == "plan_miss"]
    check("多模型：没命中的那个模型单独发 plan_miss",
          len(miss) == 1 and miss[0].get("task") == "model_b", str(miss))
    if miss:
        check("多模型：plan_miss 用该模型自己的检查数量",
              miss[0].get("expect_count") == 2 and miss[0].get("count_alert") is True,
              str(miss[0]))
    # 客户端实际发的是 camelCase（`checkType` / `expectCount`）：两种写法都要认，
    # 否则每个模型都会退到整点的参数（第二个模型拿第一个的数量核对）
    manager.set_plan("SELFTEST-MULTI3", 2, None, None, models=[
        {"task": "model_a", "labels": ["extinguisher"], "conf": 0.3,
         "checkType": "count", "expectCount": 2},
        {"task": "model_b", "labels": ["overflow"], "conf": 0.3,
         "checkType": "exist"},
    ])
    check("多模型：camelCase 字段也认（客户端发 checkType/expectCount）",
          manager.plans["model_a"]["expect_count"] == 2
          and manager.plans["model_a"]["check_type"] == "count"
          and manager.plans["model_b"]["check_type"] == "exist"
          and manager.plans["model_b"]["expect_count"] is None,
          str([(k, v["check_type"], v["expect_count"]) for k, v in manager.plans.items()]))
    # ---- 多路同 tick：右前 / 右后都进同一个采样，不再锁「先命中的那一路」----
    #
    # 2026-12-14 现场 TK-1209-36 P9：右前和右后同一 tick 都命中，旧逻辑只认
    # 先命中的一路（`st["cam"] != cam` 就丢），数量结论 / 结论图可能来自另一路，
    # 文件名又是写盘时间 —— 群里看着两路差 3~4s。现在：任何一路的命中都能推进
    # 同一个采样，结论帧跟着 `best_cam`，文件名用帧的抓帧时刻。
    cap1, cap2, cap3 = 1700000000.0, 1700000000.4, 1700000000.8
    manager.set_plan("SELFTEST-MULTICAM", 5, 3, "count")
    _run(manager, "cam1", 1, events, ts=cap1)      # 右前先命中 1 个
    _run(manager, "cam2", 3, events, ts=cap2)      # 同 tick 右后 3 个（最多）
    hit = _run(manager, "cam1", 2, events, ts=cap3)  # 第 3 帧 → 出结论
    check("多路混采：任何一路都能推进采样（出 plan_hit）", hit is not None, str(hit))
    if hit:
        check("多路混采：结论用检出最多的那一帧（右后 3 个）",
              hit.get("found_cam") == "cam2" and hit.get("found_count") == 3
              and hit.get("count_ok") is True,
              str((hit.get("found_cam"), hit.get("found_count"), hit.get("count_ok"))))
        check("多路混采：结论帧的抓帧时刻随帧走",
              abs(float(hit.get("captured_ts") or 0) - cap2) < 0.01,
              str(hit.get("captured_ts")))
        stamp = time.strftime("%Y%m%d_%H%M%S", time.localtime(cap2))
        check("多路混采：整帧存证文件名用抓帧时刻（不是写盘时刻）",
              os.path.basename(hit.get("evidence") or "") == "cam2_%s.jpg" % stamp,
              str(hit.get("evidence")))
        labels = hit.get("evidence_by_label") or {}
        check("多路混采：类别证据图也用抓帧时刻",
              all(os.path.basename(p).endswith("_%s.jpg" % stamp)
                  for p in labels.values()), str(labels))
    manager.set_plan(None)

    # ---- 画框失败退回原图：JSON 必须显式标出来，类别图不能当「已画好」登记 ----
    # 以前 `evidence.save_frame` 失败静默 `shutil.copyfile` 原图、返回 False 但调用方
    # 不看：result.json 照样写 boxes/counts，图上没框，现场对不上。
    ok_save_frame = evidence.save_frame

    def fail_save_frame(jpg_path, boxes, frame_w, frame_h, out_path, banner=None):
        os.makedirs(os.path.dirname(out_path), exist_ok=True)
        with open(out_path, "wb") as f:
            f.write(b"\xff\xd8raw-fallback")
        return False

    try:
        evidence.save_frame = fail_save_frame
        manager.set_plan("SELFTEST-DRAW-FAIL", 0, None, "exist")
        hit = _sample(manager, "dogcam", 1, events)
    finally:
        evidence.save_frame = ok_save_frame
    check("画框失败：仍然出 plan_hit", hit is not None)
    if hit:
        check("画框失败：evidence_drawn=false + evidence_error 有说明",
              hit.get("evidence_drawn") is False
              and "画框" in str(hit.get("evidence_error") or ""),
              str((hit.get("evidence_drawn"), hit.get("evidence_error"))))
        check("画框失败：类别图不登记（客户端退回整帧图）",
              not (hit.get("evidence_by_label") or {}),
              str(hit.get("evidence_by_label")))
        label_dir = os.path.join(hit["dir"], "labels")
        leftover = os.listdir(label_dir) if os.path.isdir(label_dir) else []
        check("画框失败：没框的回退图被删掉", not leftover, str(leftover))
        with open(os.path.join(hit["dir"], "result.json"), encoding="utf-8") as f:
            saved = json.load(f)
        check("画框失败：result.json 里也标了 evidence_drawn=false",
              saved.get("evidence_drawn") is False, str(saved.get("evidence_drawn")))
        check("画框失败：整帧图仍是原图回退（证据不丢）",
              hit.get("evidence") and os.path.isfile(hit.get("evidence")),
              str(hit.get("evidence")))

    # ---- 云端调用失败：存在性窗口也不能只报「未检出」（cloud_error 要带出来）----
    manager.set_plan("SELFTEST-CLOUD-ERR", 0, None, "exist")
    plan_err = manager.plans.get("firextinguisher")
    manager._plan_note_cloud_error(plan_err, "云端推理失败: The read operation timed out")
    manager._plan_flush("窗口结束")
    miss_err = miss_of(0)
    check("存在性：云端失败时 plan_miss 带 cloud_error（不是单纯的未检出）",
          miss_err is not None
          and "timed out" in str(miss_err.get("cloud_error") or ""),
          str(miss_err)[:200])

    listed = manager.list_jobs()["count"]
    check("list_jobs 递归列出计划结果", listed >= 4, str(listed))

    print()
    print("存证目录：", config.DETECT_JOBS_DIR)
    if failures:
        print("FAILED: %d 项（%s）" % (len(failures), "; ".join(failures)))
        return 1
    print("ALL OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
