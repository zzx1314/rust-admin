#!/usr/bin/env python3
"""航段数量核对（scope=leg + check_type=count）自检。

覆盖：
- `leg_count.LegCounter`：单帧严格去重（同实例重复框只算 1、并排真实目标不合并）、
  跨帧 track 去重（同一目标多帧只算 1 次、不同位置算新目标、模型 track 编号沿用）、
  `unique` / `max` 两种口径；
- `DetectManager`：航段 count **不**在第 3 帧早结算（`done` 不提前置位），窗口收口
  `_plan_flush` 才出 `plan_hit`，`found_count` / `count_ok` 用整段结论；
- 云端失败（`cloud_error`）整段没命中 → `plan_miss` 的 `count_alert=false`（不能报 0≠N）；
- `ai_video.LegVideoJob`：判过的帧 + 每帧自己的框拼出带框 mp4 + 边车（`record.list_files`
  能扫到；无 ffmpeg 时只验证计数结论不报错）。

用法：
    python3 backend/tools/leg_count_selftest.py
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
BACKEND = os.path.dirname(HERE)
sys.path.insert(0, BACKEND)

import ai_video  # noqa: E402
import config  # noqa: E402
import detect  # noqa: E402
import evidence  # noqa: E402
import leg_count  # noqa: E402
import record  # noqa: E402

HAS_FFMPEG = bool(shutil.which("ffmpeg"))


def _box(label="trash_bin", x1=100, y1=60, x2=220, y2=200, conf=0.9, **extra):
    box = {
        "label": label, "zh": label, "color": "#E24B4A",
        "conf": conf, "x1": x1, "y1": y1, "x2": x2, "y2": y2,
        "text": "%s 1处 %.2f" % (label, conf),
    }
    box.update(extra)
    return box


def _real_jpeg(path, color="black", size="320x240"):
    subprocess.run(
        ["ffmpeg", "-hide_banner", "-loglevel", "error", "-y",
         "-f", "lavfi", "-i", "color=c=%s:s=%s" % (color, size),
         "-frames:v", "1", "-q:v", "5", path],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    with open(path, "rb") as handle:
        return handle.read()


def main():
    failures = []

    def check(name, ok, detail=""):
        print(("  OK   " if ok else "  FAIL ") + name
              + (("  <- " + detail) if detail and not ok else ""))
        if not ok:
            failures.append(name)

    print("== 1. LegCounter：单帧严格去重 / 跨帧 track ==")
    frame = {"w": 1000, "h": 500}
    counter = leg_count.LegCounter(mode="unique", min_iou=0.25, max_dist=0.18,
                                   max_gap=8.0)
    # 同一目标连续 3 帧（框略动）→ unique=1, max=1, frames=3
    for i in range(3):
        counter.add_frame(100.0 + i * 0.33, "cam0",
                          [_box(x1=100 + i * 2, x2=220 + i * 2),
                           _box(x1=102 + i * 2, x2=222 + i * 2, conf=0.7)],
                          frame=frame)
    snap = counter.snapshot()
    check("同帧重复框去重（同目标 2 框只算 1）",
          snap["frames_judged"] == 3 and snap["max_total"] == 1,
          str(snap["per_frame"]))
    check("同一目标跨 3 帧只算 1 个（unique=1）",
          snap["unique_total"] == 1 and snap["unique"] == {"trash_bin": 1},
          str(snap["unique"]))

    # 相邻两个真实目标（不重叠）不会被去重合并
    counter2 = leg_count.LegCounter(mode="unique")
    counter2.add_frame(200.0, "cam0",
                       [_box(x1=100, x2=220), _box(x1=260, x2=380, conf=0.85)],
                       frame=frame)
    snap2 = counter2.snapshot()
    check("并排两个真实目标保留 2 个（不误合并）",
          snap2["max_total"] == 2 and snap2["unique_total"] == 2,
          str(snap2["per_frame"]))

    # 不同位置/相隔很远的第二个目标 → 新 track（unique=2）
    counter3 = leg_count.LegCounter(mode="unique", min_iou=0.25, max_dist=0.18,
                                    max_gap=8.0)
    counter3.add_frame(300.0, "cam0", [_box(x1=100, x2=220)], frame=frame)
    counter3.add_frame(300.5, "cam0", [_box(x1=100, x2=220)], frame=frame)
    counter3.add_frame(301.0, "cam0", [_box(x1=650, x2=770)], frame=frame)
    snap3 = counter3.snapshot()
    check("远处新目标算第 2 个（同一目标跨帧不重复计）",
          snap3["unique_total"] == 2 and snap3["max_total"] == 1,
          "unique=%s max=%s" % (snap3["unique_total"], snap3["max_total"]))

    # max 口径：同一帧最多同时看到 2 个，跨帧不合并
    counter_m = leg_count.LegCounter(mode="max")
    counter_m.add_frame(400.0, "cam0", [_box(x1=100, x2=220)], frame=frame)
    counter_m.add_frame(400.5, "cam0",
                        [_box(x1=100, x2=220), _box(x1=300, x2=420)], frame=frame)
    counter_m.add_frame(401.0, "cam0", [_box(x1=500, x2=620)], frame=frame)
    snap_m = counter_m.snapshot()
    check("max 口径 = 全程单帧最大同时数",
          snap_m["mode"] == "max" and snap_m["found"] == 2
          and snap_m["max_total"] == 2, str(snap_m["found"]))

    # 画框/编号排序（2026-12-30）：新目标按画面左→右分配编号；输出按 track 升序；
    # 老目标出画后剩余编号不重排（编号只增不复用）。
    order_counter = leg_count.LegCounter(mode="unique")
    res_a = order_counter.add_frame(
        450.0, "cam0",
        [_box(x1=600, y1=100, x2=700, y2=200),
         _box(x1=100, y1=120, x2=200, y2=220)], frame=frame)
    ids_a = [(b["track"], b["x1"]) for b in res_a["boxes"]]
    check("新目标按画面从左到右分配编号且输出按编号升序",
          ids_a == [(1, 100), (2, 600)], str(ids_a))
    res_b = order_counter.add_frame(
        450.5, "cam0",
        [_box(x1=604, y1=100, x2=704, y2=200),
         _box(x1=104, y1=120, x2=204, y2=220)], frame=frame)
    ids_b = [(b["track"], b["x1"]) for b in res_b["boxes"]]
    check("跨帧编号不变（模型返回顺序颠倒也不重排）",
          ids_b == [(1, 104), (2, 604)], str(ids_b))
    res_c = order_counter.add_frame(
        451.0, "cam0", [_box(x1=610, y1=100, x2=710, y2=200)],
        frame=frame)
    ids_c = [(b["track"], b["x1"]) for b in res_c["boxes"]]
    check("目标出画后剩余目标编号保持（#2 不重排成 #1）",
          ids_c == [(2, 610)], str(ids_c))

    # 模型自己的 (batch, track) 编号：位移较大也强制归同一 track
    counter_t = leg_count.LegCounter(mode="unique", min_iou=0.9, max_dist=0.01)
    counter_t.add_frame(500.0, "cam0", [_box(x1=100, x2=220, track=7)],
                        frame=frame, batch=3)
    counter_t.add_frame(500.5, "cam0", [_box(x1=420, x2=540, track=7)],
                        frame=frame, batch=3)
    snap_t = counter_t.snapshot()
    check("同一 batch 的相同 track 编号强制同一目标",
          snap_t["unique_total"] == 1, str(snap_t["unique"]))

    print("== 1b. 跟踪稳健性：同相机 / 速度预测 / 命中确认 / 跨批模型编号 ==")
    # 同相机隔离：不同相机里的同位置框不是同一个几何坐标，不能互相并轨
    counter_cam = leg_count.LegCounter(mode="unique", same_cam=True)
    counter_cam.add_frame(100.0, "cam0", [_box(x1=100, x2=220)], frame=frame)
    counter_cam.add_frame(100.5, "cam1", [_box(x1=100, x2=220)], frame=frame)
    check("不同相机的同位置框分开成 2 个 track（不跨相机误并）",
          counter_cam.snapshot()["unique_total"] == 2,
          str(counter_cam.snapshot()["unique"]))
    counter_cam_legacy = leg_count.LegCounter(mode="unique", same_cam=False)
    counter_cam_legacy.add_frame(100.0, "cam0", [_box(x1=100, x2=220)], frame=frame)
    counter_cam_legacy.add_frame(100.5, "cam1", [_box(x1=100, x2=220)], frame=frame)
    check("关闭 same_cam 时保持老口径可关联（向后兼容）",
          counter_cam_legacy.snapshot()["unique_total"] == 1,
          str(counter_cam_legacy.snapshot()["unique"]))

    # 速度预测：狗在走时目标每帧平移超过普通门限，按速度外推仍归同一 track
    def moving_counts(velocity):
        c = leg_count.LegCounter(mode="unique", min_iou=0.5, max_dist=0.05,
                                 max_gap=8.0, velocity=velocity)
        c.add_frame(0.0, "cam0", [_box(x1=100, y1=60, x2=300, y2=200)], frame=frame)
        c.add_frame(0.5, "cam0", [_box(x1=150, y1=60, x2=350, y2=200)], frame=frame)
        c.add_frame(1.0, "cam0", [_box(x1=250, y1=60, x2=450, y2=200)], frame=frame)
        return c.snapshot()["unique_total"]

    check("速度预测：行进自运动目标不重复计数（unique=1）",
          moving_counts(True) == 1, str(moving_counts(True)))
    check("关掉速度预测同样的序列会断成 2 个 track",
          moving_counts(False) == 2, str(moving_counts(False)))

    # 命中确认门槛：单帧误检不计入结论
    counter_hits = leg_count.LegCounter(mode="unique", min_hits=2)
    counter_hits.add_frame(200.0, "cam0", [_box(x1=100, x2=220)], frame=frame)
    counter_hits.add_frame(201.0, "cam0", [_box(x1=600, x2=720)], frame=frame)
    counter_hits.add_frame(202.0, "cam0", [_box(x1=600, x2=720)], frame=frame)
    snap_hits = counter_hits.snapshot()
    check("min_hits=2：只算命中 >=2 帧的 track（单帧误检不计）",
          snap_hits["unique_total"] == 1
          and snap_hits["unconfirmed_tracks"] == 1
          and snap_hits["min_hits"] == 2,
          str(snap_hits)[:220])

    # 跨批沿用同一个模型 track 编号：几何合理时放宽门限（不无条件合并）
    counter_batch = leg_count.LegCounter(mode="unique", min_iou=0.9,
                                         max_dist=0.05, velocity=False)
    counter_batch.add_frame(300.0, "cam0", [_box(x1=100, x2=220, track=7)],
                            frame=frame, batch=1)
    counter_batch.add_frame(300.5, "cam0", [_box(x1=180, x2=300, track=7)],
                            frame=frame, batch=2)
    check("跨批同 track 编号在 2x 门限内仍归同一目标",
          counter_batch.snapshot()["unique_total"] == 1,
          str(counter_batch.snapshot()["unique"]))
    counter_batch2 = leg_count.LegCounter(mode="unique", min_iou=0.9,
                                          max_dist=0.05, velocity=False)
    counter_batch2.add_frame(300.0, "cam0", [_box(x1=100, x2=220, track=7)],
                             frame=frame, batch=1)
    counter_batch2.add_frame(300.5, "cam0", [_box(x1=700, x2=820, track=7)],
                             frame=frame, batch=2)
    check("跨批同编号但位移过大不强行合并（防编号重置撞号）",
          counter_batch2.snapshot()["unique_total"] == 2,
          str(counter_batch2.snapshot()["unique"]))

    print("== 2. DetectManager 航段 count：全程累计、不早结算 ==")
    root = tempfile.mkdtemp(prefix="leg_count_selftest_")
    old = {
        "jobs": config.DETECT_JOBS_DIR,
        "frames": config.DETECT_FRAME_DIR,
        "media": config.MEDIA_DATA_DIR,
        "record": config.RECORD_DIR,
        "video": config.DETECT_LEG_VIDEO_ENABLED,
        "mode": config.DETECT_LEG_COUNT_MODE,
        "fps": config.DETECT_LEG_VIDEO_FPS,
        "max_frames": config.DETECT_LEG_VIDEO_MAX_FRAMES,
    }
    config.DETECT_JOBS_DIR = os.path.join(root, "detect_jobs")
    config.DETECT_FRAME_DIR = os.path.join(root, "frames")
    config.MEDIA_DATA_DIR = os.path.join(root, "media-data", "picture")
    config.RECORD_DIR = os.path.join(root, "record")
    config.DETECT_LEG_VIDEO_ENABLED = HAS_FFMPEG
    config.DETECT_LEG_COUNT_MODE = "unique"
    config.DETECT_LEG_VIDEO_FPS = 1.0
    config.DETECT_LEG_VIDEO_MAX_FRAMES = 20
    detect.FRAME_DIR = config.DETECT_FRAME_DIR
    os.makedirs(config.DETECT_FRAME_DIR, exist_ok=True)
    os.makedirs(config.MEDIA_DATA_DIR, exist_ok=True)
    os.makedirs(config.RECORD_DIR, exist_ok=True)
    jpg_path = os.path.join(root, "frame.jpg")
    jpg = _real_jpeg(jpg_path) if HAS_FFMPEG else b"\xff\xd8stub\xff\xd9"

    manager = detect.DetectManager()
    events = []
    manager.set_publisher(events.append)
    old_save_frame = evidence.save_frame
    seen_banners = []

    def spy_save_frame(jpg_path, boxes, frame_w, frame_h, out_path, banner=None):
        if banner:
            seen_banners.append(banner)
        return old_save_frame(jpg_path, boxes, frame_w, frame_h, out_path,
                              banner=banner)

    # 视频底部数量结论条：逐帧框里的 `#track` / `3处` 是临时值，最终「检出 N / 应检 M」
    # 必须固定画在画面上（2026-12-30 现场：视频里数字一直变、看不到检出 6）。
    direct_banner = ai_video._count_banner({
        "foundCount": 6, "expectCount": 10, "countOk": False,
        "countMode": "unique", "framesJudged": 52,
    }, cumulative=3)
    check("数量结论条文案：检出/应检/不一致/唯一目标/累计/帧数",
          bool(direct_banner)
          and "检出 6" in direct_banner[0] and "应检 10" in direct_banner[0]
          and "不一致" in direct_banner[0] and "唯一目标" in direct_banner[0]
          and "累计 3" in direct_banner[0] and "判 52 帧" in direct_banner[0],
          str(direct_banner))
    direct_ok = ai_video._count_banner({
        "foundCount": 2, "expectCount": 2, "countOk": True, "countMode": "max",
    })
    check("数量结论条文案：一致 + 单帧最大 + 绿色（max 口径不显示累计）",
          bool(direct_ok) and "一致" in direct_ok[0] and "单帧最大" in direct_ok[0]
          and "累计" not in direct_ok[0] and direct_ok[1] == "#1E8E3E",
          str(direct_ok))
    overlay = evidence._make_overlay(320, 240, [], banner=direct_banner)
    bar_alpha = overlay[(239 * 320 + 0) * 4 + 3]
    top_alpha = overlay[(0 * 320 + 0) * 4 + 3]
    check("数量结论条画到底部（底边不透明、上部仍透明）",
          bar_alpha == 255 and top_alpha == 0,
          "bar=%s top=%s" % (bar_alpha, top_alpha))
    # pre-roll：识别开始（首包模型结果回来前）就先录原始帧，模型结果按同一时间戳
    # 原地合并；否则视频开头会缺一截（2026-12-30 现场反馈）
    pre_job = ai_video.LegVideoJob(plan_id="PREROLL", point_index=0,
                                   root=config.RECORD_DIR)
    pre_ok1 = pre_job.add_frame(900.0, "cam0", b"pre1", [], pre_roll=True)
    pre_ok2 = pre_job.add_frame(900.2, "cam0", b"pre2", [], pre_roll=True)
    pre_ok3 = pre_job.add_frame(900.4, "cam0", b"pre3", [], pre_roll=True)
    merged = pre_job.add_frame(900.4, "cam0", b"pre3",
                               [_box(x1=40, y1=60, x2=140, y2=180)],
                               frame={"w": 320, "h": 240},
                               counts={"trash_bin": 1}, cumulative=1,
                               judged=True)
    check("pre-roll：首包结果前连续录原始帧（不受空帧降密影响）",
          pre_ok1 and pre_ok2 and pre_ok3 and len(pre_job.frames) == 3,
          str(len(pre_job.frames)))
    check("pre-roll：模型结果按同一时间戳原地合并（不重复占帧）",
          merged and len(pre_job.frames) == 3
          and len(pre_job.frames[-1]["boxes"]) == 1
          and pre_job.frames[-1]["cumulative"] == 1
          and pre_job.frames[-1]["w"] == 320 and pre_job.judged,
          str(pre_job.frames[-1])[:220])
    late_pre = pre_job.add_frame(900.6, "cam0", b"pre4", [], pre_roll=True)
    check("pre-roll：第一次判定到达后停止预录",
          late_pre is False and len(pre_job.frames) == 3,
          str(len(pre_job.frames)))
    evidence.save_frame = spy_save_frame
    manager.cfg.update({"task": "trash", "labels": ["trash_bin"], "conf": 0.3,
                        "cams": ["cam0"], "fps": 3})
    try:
        fp = {"w": 320, "h": 240}
        manager.set_plan("LEG-COUNT-1", 0, 2, "count", models=[{
            "task": "trash", "labels": ["trash_bin"], "conf": 0.3,
            "checkType": "count", "expectCount": 2,
        }], scope="leg")
        plan = next(iter(manager.plans.values()))
        check("航段数量计划初始化了整段计数器",
              plan.get("leg_count") is not None
              and plan["leg_count"].get("counter") is not None)
        # 开窗先预录一帧（模型还没判定）：视频开头不再缺一截
        manager._video_pre_roll([("cam0", jpg, 999.0)])
        pre_video = plan["leg_count"].get("video")
        check("开窗即预录原始帧（模型判定前）",
              pre_video is not None and pre_video.frame_count() == 1
              and not pre_video.judged,
              str(pre_video.frame_count() if pre_video else None))

        def feed(ts, boxes, resp=None, cam="cam0"):
            counts = {}
            for b in boxes:
                counts[b["label"]] = counts.get(b["label"], 0) + 1
            manager._leg_count_record(plan, cam, jpg, boxes, counts, fp, ts, resp)
            if boxes:
                manager._plan_frame(cam, jpg, boxes, counts, fp, task="trash",
                                    ts=ts)

        # 前 3 帧同一个目标（旧逻辑会在第 3 帧出 plan_hit 并 done）
        for i in range(3):
            feed(1000.0 + i * 0.33, [_box(x1=40, y1=60, x2=140, y2=180)])
        check("连采 3 帧同一目标：航段不提前 done / 不出 plan_hit",
              not plan.get("done")
              and not any(e.get("type") == "plan_hit" for e in events),
              str(plan.get("done")))
        # 第 4 帧出现第二个目标（位置远）；中间夹一个空帧
        feed(1001.5, [], resp={"cloud_error": ""})
        feed(1002.0, [_box(x1=40, y1=60, x2=140, y2=180),
                      _box(x1=190, y1=60, x2=290, y2=180, conf=0.85)])
        manager._plan_flush("到达下一个航点")
        hit = next((e for e in events if e.get("type") == "plan_hit"), None)
        check("窗口收口才出 plan_hit", hit is not None, str(events[-3:]))
        if hit:
            check("航段数量结论用整段唯一目标数（2 个 == expect 2）",
                  hit.get("found_count") == 2 and hit.get("count_ok") is True
                  and hit.get("count_alert") is False,
                  "found=%s ok=%s" % (hit.get("found_count"), hit.get("count_ok")))
            lc_res = hit.get("leg_count") or {}
            check("result 带整段计数明细（mode/unique/max/frames_judged）",
                  lc_res.get("mode") == "unique"
                  and lc_res.get("unique_total") == 2
                  and lc_res.get("max_total") == 2
                  and lc_res.get("frames_judged") == 5,
                  str(lc_res)[:180])
            timeline = hit.get("evidence_timeline")
            check("时间线 JSONL 落盘（每帧一行）",
                  bool(timeline) and os.path.isfile(timeline)
                  and len(open(timeline, encoding="utf-8").read().strip().splitlines()) == 5,
                  str(timeline))
            video = hit.get("evidence_video")
            if HAS_FFMPEG:
                deadline = time.time() + 20
                while time.time() < deadline and not (video and os.path.isfile(video)):
                    time.sleep(0.1)
                check("带框标记视频生成（mp4 + 边车）",
                      bool(video) and os.path.isfile(video)
                      and os.path.isfile(video + ".json")
                      and os.path.getsize(video) > 1024,
                      str(video))
                check("标记视频每帧都带数量结论条（检出 2 / 应检 2 · 一致）",
                      len(seen_banners) >= 5
                      and all("检出 2" in str(b[0]) and "应检 2" in str(b[0])
                              and "一致" in str(b[0]) and "唯一目标" in str(b[0])
                              for b in seen_banners),
                      str(seen_banners[:1]))
                check("预录帧结论条从累计 0 起（首帧含 累计 0）",
                      bool(seen_banners)
                      and "累计 0" in str(seen_banners[0][0]),
                      str(seen_banners[:2]))
                check("标记视频逐帧累计唯一目标数（1 → 2，末帧与最终结论一致）",
                      any("累计 1" in str(b[0]) for b in seen_banners)
                      and any("累计 2" in str(b[0]) for b in seen_banners),
                      str(seen_banners[:4]))
                if video and os.path.isfile(video + ".json"):
                    meta = json.load(open(video + ".json", encoding="utf-8"))
                    check("标记视频边车：scope=leg + kind=ai_mark + 数量结论",
                          meta.get("scope") == "leg" and meta.get("kind") == "ai_mark"
                          and meta.get("foundCount") == 2
                          and meta.get("countOk") is True
                          and "AI标记" in str(meta.get("pointName") or ""),
                          str(meta)[:260])
                    listed = record.list_files("LEG-COUNT-1")
                    check("标记视频进入回传录像清单（走现有回传链路）",
                          any(item.get("name", "").endswith(os.path.basename(video))
                              for item in listed),
                          str([item.get("name") for item in listed]))
                # 板端 ffmpeg 没有 libx264（只有 h264_rkmpp / h264_v4l2m2m）：
                # 编码器要按探测结果选，不能写死 libx264 + -preset
                encs = ai_video._available_encoders()
                check("编码器探测：非 libx264 不带 -preset/-crf",
                      bool(encs) and all(
                          ("-preset" not in ai_video._encoder_args(enc)
                           and "-crf" not in ai_video._encoder_args(enc))
                          for enc in encs if enc != "libx264"),
                      str(encs))
            else:
                check("无 ffmpeg 时视频跳过、不影响数量结论", hit is not None)

        # 云端失败：整段无命中 → plan_miss 不能报 count_alert（不能算 0 ≠ N）
        manager.set_plan("LEG-COUNT-ERR", 1, 2, "count", models=[{
            "task": "trash", "labels": ["trash_bin"], "conf": 0.3,
            "checkType": "count", "expectCount": 2,
        }], scope="leg")
        err_plan = next(iter(manager.plans.values()))
        manager._leg_count_log_error(err_plan, "云端推理 HTTP 403: quota")
        before = len(events)
        manager._plan_flush("到达下一个航点")
        miss = next((e for e in events[before:] if e.get("type") == "plan_miss"), None)
        check("云端失败零命中：plan_miss 标 cloud_error 且 count_alert=false",
              miss is not None and miss.get("count_alert") is False
              and bool(miss.get("cloud_error")),
              str(miss)[:260])
    finally:
        config.DETECT_JOBS_DIR = old["jobs"]
        config.DETECT_FRAME_DIR = old["frames"]
        config.MEDIA_DATA_DIR = old["media"]
        config.RECORD_DIR = old["record"]
        config.DETECT_LEG_VIDEO_ENABLED = old["video"]
        config.DETECT_LEG_COUNT_MODE = old["mode"]
        config.DETECT_LEG_VIDEO_FPS = old["fps"]
        config.DETECT_LEG_VIDEO_MAX_FRAMES = old["max_frames"]
        detect.FRAME_DIR = config.DETECT_FRAME_DIR
        evidence.save_frame = old_save_frame

    print()
    if failures:
        print("FAILED: %d 项（%s）" % (len(failures), "; ".join(failures)))
        return 1
    print("ALL OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
