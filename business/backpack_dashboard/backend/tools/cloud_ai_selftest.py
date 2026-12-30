#!/usr/bin/env python3
"""云端视觉大模型引擎自检（不需要真实 API Key / 网络，起本地假 HTTP 服务）。

覆盖：
- `cloud_ai.api_key()` 环境变量 / key 文件优先级，`public_info()` 不泄露 key；
- `jpeg_size` 解析 SOF（不用 Pillow）；
- 提示词只带动作勾选的类别，返回 JSON 解析（含 ```json 代码块 / SSE 流式 / 1..1000 坐标）；
- 网络错误 / 未配置 key 返回 ok=True + 空框（绝不让云端故障打断巡检）；
- DetectManager `engine=cloud`：`_norm_models` / 云端槽 / worker / `_emit` / `plan_hit`
  全链路（不启动 NPU 本地进程，不依赖相机）。

用法（开发机或板端）：
    python3 backend/tools/cloud_ai_selftest.py
"""
import http.server
import json
import os
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
BACKEND = os.path.dirname(HERE)
sys.path.insert(0, BACKEND)

import config  # noqa: E402
import cloud_ai  # noqa: E402
import detect  # noqa: E402
import evidence  # noqa: E402
import parking_gate  # noqa: E402

RAW_JPEG = b"\xff\xd8" + b"stub-jpeg" + b"\xff\xd9"


def _jpeg_header(w=1280, h=720):
    """最小 JPEG：SOI + SOF0（length=17, precision 8, h, w, 3 分量）+ EOI。"""
    return (
        b"\xff\xd8"
        b"\xff\xc0\x00\x11\x08"
        + h.to_bytes(2, "big")
        + w.to_bytes(2, "big")
        + b"\x03\x01\x22\x00\x02\x11\x01\x03\x11\x01"
        + b"\xff\xd9"
    )


def _serve(handler_cls):
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler_cls)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, port


def main():
    failures = []
    # 自检也走云端请求日志：指到临时文件，别往仓库 / 板端正式日志里写 mock 行
    log_root_main = tempfile.mkdtemp(prefix="cloud_ai_selftest_log_")
    old_log_file_main = getattr(config, "DASHSCOPE_LOG_FILE", "")
    config.DASHSCOPE_LOG_FILE = os.path.join(log_root_main, "cloud_ai_log.jsonl")
    old_events_file_main = detect.EVENTS_FILE
    detect.EVENTS_FILE = os.path.join(log_root_main, "detect_events.jsonl")

    def check(name, ok, detail=""):
        print(("  OK   " if ok else "  FAIL ") + name
              + (("  <- " + detail) if detail and not ok else ""))
        if not ok:
            failures.append(name)

    print("== 1. key 来源 / 公共信息（不泄露 key）==")
    old_env = os.environ.get("DASHSCOPE_API_KEY")
    old_file = config.DASHSCOPE_API_KEY_FILE
    root = tempfile.mkdtemp(prefix="cloud_ai_selftest_")
    key_path = os.path.join(root, "dashscope_api_key")
    config.DASHSCOPE_API_KEY_FILE = key_path
    os.environ.pop("DASHSCOPE_API_KEY", None)
    config.DASHSCOPE_API_KEY = ""
    check("无 key：不可用 + 有原因", not cloud_ai.public_info()["available"]
          and "DASHSCOPE_API_KEY" in cloud_ai.public_info()["error"])
    with open(key_path, "w", encoding="utf-8") as f:
        f.write("sk-file-test\n")
    info = cloud_ai.public_info()
    check("key 文件生效", cloud_ai.api_key() == "sk-file-test" and info["available"])
    check("public_info 不含 key 明文", "sk-file-test" not in json.dumps(info, ensure_ascii=False))
    check("云端模型清单含 deepseek 与 qwen",
          "deepseek-v4.1-flash-1214" in (info.get("models") or [])
          and "qwen3.8-omni-flash" in (info.get("models") or []),
          str(info.get("models")))
    os.environ["DASHSCOPE_API_KEY"] = "sk-env-test"
    check("环境变量优先于文件", cloud_ai.api_key() == "sk-env-test")
    os.environ.pop("DASHSCOPE_API_KEY", None)

    print("== 2. JPEG 尺寸 / 提示词 / 解析 ==")
    w, h = cloud_ai.jpeg_size(_jpeg_header(1280, 720))
    check("jpeg_size 读 SOF", (w, h) == (1280, 720), str((w, h)))
    scene_info = {
        "task": "trash",
        "labels": [
            {"name": "trash_bin", "zh": "垃圾桶", "ignored": False},
            {"name": "garbage", "zh": "垃圾", "ignored": False},
            {"name": "ignored_cls", "zh": "忽略", "ignored": True},
        ],
    }
    prompt = cloud_ai.build_prompt(scene_info, ["trash_bin"])
    check("提示词只带勾选类别", "trash_bin" in prompt and "garbage" not in prompt
          and "ignored_cls" not in prompt, prompt)
    text = '```json\n{"detections":[{"label":"垃圾桶","confidence":0.92,' \
           '"box":[0.1,0.2,0.5,0.8]},{"label":"trash_bin","score":0.8,' \
           '"box":[100,200,900,600]}]}\n```'
    boxes = cloud_ai.parse_detections(text, scene_info, ["trash_bin"], 1000, 500)
    check("解析两条（中文类别 / 置信度）", len(boxes) == 2, str(boxes))
    if len(boxes) == 2:
        check("label 归一成英文 name", boxes[0]["label"] == "trash_bin"
              and boxes[1]["label"] == "trash_bin", str(boxes))
        check("0~1 坐标换算成像素",
              abs(boxes[0]["x1"] - 100) < 0.1 and abs(boxes[0]["y2"] - 400) < 0.1,
              str(boxes[0]))
        check("1..1000 坐标也认",
              abs(boxes[1]["x1"] - 100) < 0.1 and abs(boxes[1]["x2"] - 900) < 0.1,
              str(boxes[1]))
    counts = cloud_ai.parse_detections('{"counts":{"trash_bin":2}}',
                                       scene_info, ["trash_bin"], 640, 360)
    check("只有 counts 也生成占位框（数量判定不丢）", len(counts) == 2, str(counts))
    unknown = cloud_ai.parse_detections('{"detections":[{"label":"cat","box":[0,0,1,1]}]}',
                                        scene_info, ["trash_bin"], 640, 360)
    check("列表外类别被忽略", unknown == [], str(unknown))
    many_boxes, summary = cloud_ai.parse_result(
        '{"reason":"左上角和右下角各有一个垃圾桶",'
        '"detections":[{"label":"trash_bin","box":[0,0,0.2,0.2],'
        '"reason":"左上角一个垃圾桶"},'
        '{"label":"trash_bin","box":[0.5,0.5,0.9,0.9],'
        '"reason":"右下角还有一个垃圾桶"}]}',
        scene_info, ["trash_bin"], 1000, 500)
    check("顶层 reason 作为一句话整体判断原因", summary == "左上角和右下角各有一个垃圾桶",
          str(summary))
    check("多处同类检出各自保留自己的 reason",
          len(many_boxes) == 2
          and many_boxes[0].get("reason") == "左上角一个垃圾桶"
          and many_boxes[1].get("reason") == "右下角还有一个垃圾桶",
          str(many_boxes))
    long_text = "画面中多处检出：" + "很长的判断说明" * 40
    check("判断原因不限制字数（不再 120 字截断）",
          cloud_ai._one_line_reason(long_text) == long_text,
          str(len(cloud_ai._one_line_reason(long_text))))
    dims3 = [(640, 360)] * 3
    seq = cloud_ai.parse_frames(
        '{"frames":[{"reason":"1帧","detections":[{"label":"trash_bin",'
        '"box":[0,0,0.5,0.5]}]},{"frame":3,"reason":"3帧","detections":[]}]}',
        scene_info, ["trash_bin"], dims3)
    check("parse_frames 按 frame 序号落位 / 缺序号按位置回填",
          len(seq) == 3 and len(seq[0][0]) == 1 and seq[0][1] == "1帧"
          and seq[1][0] == [] and seq[2][0] == [] and seq[2][1] == "3帧",
          str(seq))
    grouped = cloud_ai.parse_frames(
        '{"reason":"整体","detections":[{"frame":2,"label":"trash_bin",'
        '"box":[0,0,1,1]}]}', scene_info, ["trash_bin"], dims3)
    check("parse_frames 兼容 detections 自带 frame 分组",
          len(grouped[0][0]) == 0 and len(grouped[1][0]) == 1
          and grouped[1][1] == "整体", str(grouped))
    last_only = cloud_ai.parse_frames(
        '{"reason":"单帧","detections":[{"label":"trash_bin",'
        '"box":[0,0,1,1]}]}', scene_info, ["trash_bin"], dims3)
    check("parse_frames 单帧格式结果归到最新一帧",
          last_only[0][0] == [] and last_only[1][0] == []
          and len(last_only[2][0]) == 1, str(last_only))
    prompt3 = cloud_ai.build_prompt(scene_info, ["trash_bin"], frame_count=3)
    check("多帧提示词要求 frames 逐帧返回",
          '"frames"' in prompt3 and "第 1 帧到第 3 帧" in prompt3
          and "trash_bin" in prompt3, prompt3[:200])
    check("多帧提示词不重复输出单帧格式",
          '"reason":"本帧所有检出的整体判断原因"' not in prompt3, prompt3[:200])
    dup = cloud_ai.parse_detections(
        '{"detections":[{"label":"trash_bin","confidence":0.9,"box":[0.2,0.2,0.5,0.5]},'
        '{"label":"trash_bin","confidence":0.8,"box":[0.21,0.21,0.51,0.51]}]}',
        scene_info, ["trash_bin"], 1000, 500)
    check("同一实例重复框严格去重（只算 1 个）", len(dup) == 1, str(dup))
    adjacent = cloud_ai.parse_detections(
        '{"detections":[{"label":"trash_bin","confidence":0.9,"box":[0.1,0.2,0.4,0.8]},'
        '{"label":"trash_bin","confidence":0.88,"box":[0.45,0.2,0.75,0.8]}]}',
        scene_info, ["trash_bin"], 1000, 500)
    check("相邻两个真实目标不被去重合并", len(adjacent) == 2, str(adjacent))
    tracked = cloud_ai.parse_detections(
        '{"detections":[{"label":"trash_bin","confidence":0.9,"track":7,'
        '"box":[0.2,0.2,0.5,0.5]}]}',
        scene_info, ["trash_bin"], 1000, 500)
    check("detections 带 track 编号被保留",
          bool(tracked) and tracked[0].get("track") == 7, str(tracked))
    placeholders = cloud_ai.parse_detections(
        '{"counts":{"trash_bin":3}}', scene_info, ["trash_bin"], 1000, 500)
    check("counts 占位框不被去重误合并", len(placeholders) == 3,
          str(placeholders))

    print("== 3. 假 DashScope 服务（非流式 JSON / 结构化输出 → boxes / 失败安全）==")
    seen_requests = []

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            length = int(self.headers.get("Content-Length") or 0)
            body = json.loads(self.rfile.read(length).decode("utf-8"))
            seen_requests.append({
                "path": self.path,
                "auth": self.headers.get("Authorization"),
                "body": body,
            })
            if body.get("model") in ("qwen3.8-omni-flash", "deepseek-v4.1-flash-1214"):
                parts = ((body.get("messages") or [{}])[0].get("content") or [])
                image_count = sum(1 for p in parts
                                  if isinstance(p, dict) and p.get("type") == "image_url")
                if image_count > 1:
                    content = json.dumps({
                        "frames": [{
                            "frame": i + 1,
                            "reason": "第%d帧有一个垃圾桶" % (i + 1),
                            "detections": ([] if i == image_count - 1 else [{
                                "label": "trash_bin", "confidence": 0.9,
                                "box": [0.25, 0.25, 0.75, 0.75],
                            }]),
                        } for i in range(image_count)]
                    }, ensure_ascii=False)
                else:
                    content = json.dumps({
                        "reason": "画面中央可见一个垃圾桶",
                        "detections": [{
                            "label": "trash_bin", "confidence": 0.9,
                            "box": [0.25, 0.25, 0.75, 0.75],
                        }]
                    }, ensure_ascii=False)
                chunk = {
                    "choices": [{
                        "message": {"role": "assistant", "content": content},
                        "finish_reason": "stop",
                    }],
                    "object": "chat.completion",
                }
                raw = json.dumps(chunk, ensure_ascii=False).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)
                return
            payload = json.dumps({"error": {"message": "mock failure"}}).encode("utf-8")
            self.send_response(401)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

    server, port = _serve(Handler)
    old_url = config.DASHSCOPE_API_URL
    old_model = config.DASHSCOPE_MODEL
    old_key = config.DASHSCOPE_API_KEY
    old_timeout = config.DASHSCOPE_TIMEOUT_SECS
    config.DASHSCOPE_API_URL = "http://127.0.0.1:%d/compatible-mode/v1" % port
    config.DASHSCOPE_MODEL = "qwen3.8-omni-flash"
    config.DASHSCOPE_API_KEY = "sk-local-test"
    config.DASHSCOPE_TIMEOUT_SECS = 5
    try:
        resp = cloud_ai.detect(scene_info, ["trash_bin"], 0.3, _jpeg_header(1000, 500),
                               task="trash")
        check("云端调用成功返回 1 框", resp.get("ok") is True
              and len(resp.get("boxes") or []) == 1, str(resp))
        check("云端顶层 reason 随响应带出（judge_reason 整体判断原因）",
              resp.get("judge_reason") == "画面中央可见一个垃圾桶", str(resp))
        req = seen_requests[-1] if seen_requests else {}
        check("请求路径 / 鉴权 / modalities / 结构化输出 / 关思考 正确",
              req.get("path", "").endswith("/chat/completions")
              and req.get("auth") == "Bearer sk-local-test"
              and req.get("body", {}).get("modalities") == ["text"]
              and req.get("body", {}).get("response_format") == {"type": "json_object"}
              and "stream" not in req.get("body", {})
              and req.get("body", {}).get("enable_thinking") is False
              and req.get("body", {}).get("model") == "qwen3.8-omni-flash",
              str(req))
        img_part = ((req.get("body", {}).get("messages") or [{}])[0]
                    .get("content") or [{}])[0]
        check("图片以 data URL 传入",
              str(img_part.get("image_url", {}).get("url", "")).startswith(
                  "data:image/jpeg;base64,"), str(img_part)[:120])
        before_multi = len(seen_requests)
        multi = cloud_ai.detect_frames(
            scene_info, ["trash_bin"], 0.3,
            [_jpeg_header(1000, 500), _jpeg_header(1000, 500), _jpeg_header(1000, 500)],
            task="trash")
        check("多帧只发一次请求",
              len(seen_requests) == before_multi + 1, str(len(seen_requests)))
        req_m = seen_requests[-1] if seen_requests else {}
        parts_m = ((req_m.get("body", {}).get("messages") or [{}])[0]
                   .get("content") or [])
        imgs_m = [p for p in parts_m
                  if isinstance(p, dict) and p.get("type") == "image_url"]
        texts_m = [p.get("text", "") for p in parts_m
                   if isinstance(p, dict) and p.get("type") == "text"]
        check("一次请求带 3 张图片 + 多帧提示词",
              len(imgs_m) == 3 and any("frames" in t for t in texts_m)
              and any("第 1 帧" in t for t in texts_m),
              "%s / %s" % (len(imgs_m), texts_m[:2]))
        frames_out = multi.get("frames") or []
        check("多帧响应逐帧映射（前 2 帧各 1 框，最后 1 帧空）",
              len(frames_out) == 3
              and len(frames_out[0].get("boxes") or []) == 1
              and len(frames_out[1].get("boxes") or []) == 1
              and frames_out[2].get("boxes") == []
              and frames_out[0].get("judge_reason") == "第1帧有一个垃圾桶"
              and [f.get("index") for f in frames_out] == [0, 1, 2],
              str(frames_out)[:300])
        check("多帧响应顶层字段指向最新一帧",
              multi.get("boxes") == []
              and multi.get("judge_reason") == "第3帧有一个垃圾桶",
              str(multi.get("boxes")) + " / " + str(multi.get("judge_reason")))
        check("token 预算：单帧默认 1536、多帧每帧 +768（3 帧 ≥ 3072）",
              int(req.get("body", {}).get("max_tokens") or 0) >= 1536
              and int(req_m.get("body", {}).get("max_tokens") or 0) >= 3072,
              "%s / %s" % (req.get("body", {}).get("max_tokens"),
                           req_m.get("body", {}).get("max_tokens")))
        # 锚点帧：前 1 张是上一批最后一帧，只用于让云端保持 track 连续；
        # 返回的 frames 只包含当前要识别的 2 帧（丢弃锚点结果）
        anchored = cloud_ai.detect_frames(
            scene_info, ["trash_bin"], 0.3,
            [_jpeg_header(1000, 500), _jpeg_header(1000, 500)],
            task="trash", anchors=[_jpeg_header(1000, 500)])
        req_a = seen_requests[-1] if seen_requests else {}
        parts_a = ((req_a.get("body", {}).get("messages") or [{}])[0]
                   .get("content") or [])
        imgs_a = [p for p in parts_a
                  if isinstance(p, dict) and p.get("type") == "image_url"]
        texts_a = [p.get("text", "") for p in parts_a
                   if isinstance(p, dict) and p.get("type") == "text"]
        frames_a = anchored.get("frames") or []
        check("锚帧随请求发送（3 图：1 锚点 + 2 当前帧）",
              len(imgs_a) == 3 and any("锚点帧" in t for t in texts_a),
              "%s / %s" % (len(imgs_a), texts_a[:2]))
        check("锚点结果被丢弃，只返回当前 2 帧",
              len(frames_a) == 2
              and len(frames_a[0].get("boxes") or []) == 1
              and frames_a[1].get("boxes") == [],
              str(frames_a)[:260])

        # 指定模型（deepseek 推理模型）：请求体用选的模型，max_tokens 抬高（512 会被
        # reasoning_content 吃掉、正文为空）。
        picked = cloud_ai.detect(scene_info, ["trash_bin"], 0.3, _jpeg_header(1000, 500),
                                 task="trash", model="deepseek-v4.1-flash-1214")
        req2 = seen_requests[-1] if seen_requests else {}
        check("显式指定模型生效 + 推理模型 max_tokens 抬高",
              picked.get("cloud_model") == "deepseek-v4.1-flash-1214"
              and req2.get("body", {}).get("model") == "deepseek-v4.1-flash-1214"
              and int(req2.get("body", {}).get("max_tokens") or 0) >= 2048
              and len(picked.get("boxes") or []) == 1, str(req2.get("body", {}))[:300])
        check("空模型回落板端默认（DASHSCOPE_MODEL）",
              cloud_ai.resolve_model("") == config.DASHSCOPE_MODEL
              and cloud_ai.resolve_model(None) == config.DASHSCOPE_MODEL,
              cloud_ai.resolve_model(""))

        config.DASHSCOPE_MODEL = "fail-model"
        bad = cloud_ai.detect(scene_info, ["trash_bin"], 0.3, _jpeg_header(), task="trash")
        check("401 不抛异常：ok=True + 空框 + cloud_error",
              bad.get("ok") is True and bad.get("boxes") == []
              and "HTTP 401" in str(bad.get("cloud_error")), str(bad))
        config.DASHSCOPE_MODEL = "qwen3.8-omni-flash"

        # 未配置 key：同样返回 ok=True（不能把巡检打断）
        config.DASHSCOPE_API_KEY = ""
        config.DASHSCOPE_API_KEY_FILE = os.path.join(root, "missing-key-file")
        no_key = cloud_ai.detect(scene_info, ["trash_bin"], 0.3, _jpeg_header(), task="trash")
        check("缺 key 也 ok=True 且带原因",
              no_key.get("ok") is True and no_key.get("boxes") == []
              and "DASHSCOPE_API_KEY" in str(no_key.get("cloud_error")), str(no_key))
        config.DASHSCOPE_API_KEY = "sk-local-test"
    finally:
        server.shutdown()
        server.server_close()
        config.DASHSCOPE_API_URL = old_url
        config.DASHSCOPE_MODEL = old_model
        config.DASHSCOPE_API_KEY = old_key
        config.DASHSCOPE_TIMEOUT_SECS = old_timeout
        config.DASHSCOPE_API_KEY_FILE = old_file
        if old_env is None:
            os.environ.pop("DASHSCOPE_API_KEY", None)
        else:
            os.environ["DASHSCOPE_API_KEY"] = old_env

    print("== 4. DetectManager `engine=cloud`：无本地进程也能诊断/出结论 ==")
    # 复用 plan_count_selftest 的桩思路：不跑 ffmpeg / 不写真实媒体目录
    config.DETECT_JOBS_DIR = os.path.join(root, "detect_jobs")
    config.MEDIA_DATA_DIR = os.path.join(root, "media")
    old_sample = config.DETECT_PLAN_COUNT_SAMPLE
    old_frames = config.DETECT_PLAN_SAVE_FRAMES
    config.DETECT_PLAN_COUNT_SAMPLE = 1
    config.DETECT_PLAN_SAVE_FRAMES = 1
    old_batch_window = config.DASHSCOPE_BATCH_WINDOW_SECS
    old_batch_max = config.DASHSCOPE_BATCH_MAX_FRAMES
    config.DASHSCOPE_BATCH_WINDOW_SECS = 0.0
    config.DASHSCOPE_BATCH_MAX_FRAMES = 4
    fake_info = {
        "task": "trash", "name": "垃圾桶", "desc": "", "nc": 1,
        "labels": [{"id": 0, "name": "trash_bin", "zh": "垃圾桶",
                    "color": "#E24B4A", "ignored": False}],
        "conf": 0.25, "alarm": [], "target": "rk3576",
        "expected_n_elems": 0, "model_size": 0, "ok": True, "issues": [],
    }
    old_find = detect._find_task
    old_frame_dir = detect.FRAME_DIR
    old_serve_log = detect.SERVE_LOG
    old_events_file = detect.EVENTS_FILE
    old_bin = detect.BIN
    detect.FRAME_DIR = os.path.join(root, "frames")
    os.makedirs(detect.FRAME_DIR, exist_ok=True)
    detect.SERVE_LOG = os.path.join(detect.FRAME_DIR, "serve.log")
    detect.EVENTS_FILE = os.path.join(detect.FRAME_DIR, "detect_events.jsonl")
    old_grab_start = detect.DetectManager._start_grabbers
    old_grab_stop = detect.DetectManager._stop_grabbers
    old_osd_start = detect.osd.start
    old_osd_stop = detect.osd.stop
    old_which = detect.shutil.which
    old_cloud_detect = cloud_ai.detect_frames
    old_save_frame = evidence.save_frame

    detect._find_task = lambda task: dict(fake_info, task=task)
    detect.DetectManager._start_grabbers = lambda self, *a, **kw: None
    detect.DetectManager._stop_grabbers = lambda self: None
    detect.osd.start = lambda cam: True
    detect.osd.stop = lambda: None
    detect.shutil.which = lambda name: "/usr/bin/" + name
    evidence.save_frame = lambda frame, boxes, w, h, out, banner=None: (
        open(out, "wb").write(b"\xff\xd8boxed\xff\xd9") or True)

    notes_seen = []

    def fake_cloud_detect(info, labels, conf, jpgs, task="", timeout=None, model=None,
                          label_notes=None, anchors=None, cam=""):
        notes_seen.append(dict(label_notes or {}))
        return {"ok": True, "task": task, "cloud": True,
                "judge_reason": "画面左侧和右侧各有一个垃圾桶，共 2 个",
                "boxes": [{"label": "trash_bin", "score": 0.93,
                           "x1": 100, "y1": 100, "x2": 400, "y2": 300,
                           "reason": "画面左侧可见一个垃圾桶"},
                          {"label": "trash_bin", "score": 0.91,
                           "x1": 600, "y1": 260, "x2": 900, "y2": 460,
                           "reason": "画面右侧还有一个垃圾桶"}],
                "frame": {"w": 1000, "h": 500}, "infer_ms": 12}

    cloud_ai.detect_frames = fake_cloud_detect
    events = []
    m = detect.DetectManager()
    m.set_publisher(lambda msg: events.append(msg))
    m._grabbers = {"cam0": {"frame": _jpeg_header(1000, 500), "ts": time.time()}}
    m.cfg["cams"] = ["cam0"]
    m.cfg["fps"] = 20
    try:
        r = m.start(task="trash", labels=["trash_bin"], conf=0.3,
                    cams=["cam0"], fps=20, plan_id="CLOUD-SELFTEST",
                    point_index=0, check_type="count", expect_count=2,
                    models=[{"task": "trash", "labels": ["trash_bin"], "conf": 0.3,
                             "checkType": "count", "expectCount": 2,
                             "engine": "cloud",
                             "labelNotes": {"trash_bin": "装满垃圾的桶"},
                             "model": "deepseek-v4.1-flash-1214"}])
        check("云端模型 start 成功（不要求本地 detector 二进制）", r.get("ok") is True, str(r))
        st = m.status()
        check("status.models[0].engine=cloud & cloud 可见",
              st["models"][0]["engine"] == "cloud" and st.get("engine") == "cloud", str(st))
        check("模型名带到云端槽状态（models[*].cloud.model）",
              (st["models"][0].get("cloud") or {}).get("model") == "deepseek-v4.1-flash-1214",
              str(st["models"][0].get("cloud")))
        check("启动后顶栏回填模型名（status.cloud_model，不覆盖本地 model 元数据）",
              st.get("cloud_model") == "deepseek-v4.1-flash-1214"
              and isinstance(st.get("model"), dict), str(st.get("cloud_model")))
        check("云端模式不创建本地进程", not m._procs[0].get("proc"))
        deadline = time.time() + 3
        hit = None
        while time.time() < deadline:
            hit = next((e for e in events if e.get("type") == "plan_hit"), None)
            if hit:
                break
            time.sleep(0.05)
        check("云端结果走通 _emit → plan_hit", hit is not None, str(events[-5:]))
        if hit:
            check("数量核对正确（2 == expectCount）",
                  hit.get("found_count") == 2 and hit.get("count_ok") is True, str(hit))
            check("plan_hit 带云端相机 / 模型 task",
                  hit.get("task") == "trash" and hit.get("found_cam") == "cam0", str(hit))
            check("自定义标签说明随模型下发到云端调用",
                  notes_seen and notes_seen[0].get("trash_bin") == "装满垃圾的桶",
                  str(notes_seen))
            check("云端判断原因随 plan_hit 下发（judge_reason，不与窗口 reason 冲突）",
                  hit.get("judge_reason") == "画面左侧和右侧各有一个垃圾桶，共 2 个",
                  str(hit.get("judge_reason")))
            check("多次检出：同类别多处原因合并（不只描述一处）",
                  hit.get("reasons", {}).get("trash_bin")
                  == "画面左侧可见一个垃圾桶；画面右侧还有一个垃圾桶",
                  str(hit.get("reasons")))
            check("plan_hit 的 reason 仍是窗口结束原因",
                  hit.get("reason") == "命中目标", str(hit.get("reason")))

        # 云端调用失败也必须带 cloud_error 上 SSE（客户端转 ai_error 写任务事件流）
        def fail_cloud_detect(info, labels, conf, jpgs, task="", timeout=None, model=None,
                              label_notes=None, anchors=None, cam=""):
            return {"ok": True, "task": task, "cloud": True,
                    "cloud_model": model or "deepseek-v4.1-flash-1214",
                    "boxes": [], "frame": {"w": 1000, "h": 500}, "infer_ms": 1,
                    "cloud_error": "云端推理 HTTP 403: Free quota exhausted (insufficient_quota)"}

        cloud_ai.detect_frames = fail_cloud_detect
        events.clear()
        deadline = time.time() + 3
        err_event = None
        while time.time() < deadline:
            # 抓帧夹具是静态的，刷新 ts 免得被 FRAME_STALE_SECS 过滤掉
            m._grabbers["cam0"]["ts"] = time.time()
            err_event = next(
                (e for e in events
                 if e.get("type") == "detect" and e.get("cloud_error")), None)
            if err_event:
                break
            time.sleep(0.05)
        check("云端调用失败带 cloud_error 上 SSE（含引擎 / 模型）",
              err_event is not None
              and "insufficient_quota" in str(err_event.get("cloud_error"))
              and err_event.get("engine") == "cloud"
              and err_event.get("cloud_model") == "deepseek-v4.1-flash-1214",
              str(events[-3:]))
    finally:
        m.stop()

    print("== 5. 本地模型与云端模型可同时存在（engine 字段互不干扰）==")
    old_spawn = detect.DetectManager._spawn_detector
    old_check = detect.DetectManager._check_contract
    old_proc_alive = detect.DetectManager._proc_alive
    old_sched = detect.DetectManager._sched_loop
    calls = []
    fake_bin = os.path.join(root, "fake-bin")
    with open(fake_bin, "w", encoding="utf-8") as f:
        f.write("#!/bin/sh\n")
    os.chmod(fake_bin, 0o755)
    detect.BIN = fake_bin
    try:
        def fake_spawn(self, spec):
            calls.append(spec["task"])
            return {"task": spec["task"], "proc": None, "q": None,
                    "engine": "local", "model": {}, "warnings": [],
                    "info": spec["info"], "labels": spec["labels"],
                    "conf": spec["conf"], "cams": list(spec.get("cams") or [])}, {"ok": True, "model": {}}
        detect.DetectManager._spawn_detector = fake_spawn
        detect.DetectManager._check_contract = staticmethod(lambda model, info: (True, "", []))
        detect.DetectManager._proc_alive = lambda self: True
        detect.DetectManager._sched_loop = lambda self: None
        m2 = detect.DetectManager()
        m2._grabbers = {"cam0": {"frame": _jpeg_header(1000, 500), "ts": time.time()}}
        m2.cfg["cams"] = ["cam0"]
        r = m2.start(models=[
            {"task": "trash-a", "conf": 0.3, "engine": "local"},
            {"task": "trash-b", "conf": 0.3, "engine": "cloud"},
            {"task": "trash-c", "conf": 0.3, "engine": "hybrid"},
        ], cams=["cam0"], fps=10)
        check("混合引擎 start 成功", r.get("ok") is True, str(r))
        status_models = {x["task"]: x for x in m2.status()["models"]}
        engines = {k: x["engine"] for k, x in status_models.items()}
        check("本地只起本地模型，云端槽不 spawn 本地进程，hybrid 同时挂云端 worker",
              calls == ["trash-a", "trash-c"]
              and engines == {"trash-a": "local", "trash-b": "cloud", "trash-c": "hybrid"}
              and status_models["trash-c"].get("cloud") is not None,
              "%s / %s" % (calls, engines))
        m2.stop()
    finally:
        detect._find_task = old_find
        detect.FRAME_DIR = old_frame_dir
        detect.SERVE_LOG = old_serve_log
        detect.EVENTS_FILE = old_events_file
        detect.BIN = old_bin
        detect.DetectManager._start_grabbers = old_grab_start
        detect.DetectManager._stop_grabbers = old_grab_stop
        detect.osd.start = old_osd_start
        detect.osd.stop = old_osd_stop
        detect.shutil.which = old_which
        cloud_ai.detect_frames = old_cloud_detect
        evidence.save_frame = old_save_frame
        detect.DetectManager._spawn_detector = old_spawn
        detect.DetectManager._check_contract = old_check
        detect.DetectManager._proc_alive = old_proc_alive
        detect.DetectManager._sched_loop = old_sched
        config.DETECT_PLAN_COUNT_SAMPLE = old_sample
        config.DETECT_PLAN_SAVE_FRAMES = old_frames
        config.DASHSCOPE_BATCH_WINDOW_SECS = old_batch_window
        config.DASHSCOPE_BATCH_MAX_FRAMES = old_batch_max

    print("== 6. 场景目录不把缓存哨兵 __cloud__ 当成模型包 ==")
    old_models_dir = detect.MODELS_DIR
    old_cache = dict(detect._CACHE)
    fake_models = os.path.join(root, "models")
    pack = os.path.join(fake_models, "demo")
    os.makedirs(pack, exist_ok=True)
    with open(os.path.join(pack, "labels.txt"), "w", encoding="utf-8") as f:
        f.write("cat\n")
    with open(os.path.join(pack, "meta.json"), "w", encoding="utf-8") as f:
        json.dump({"name": "演示", "labels": {"cat": {"zh": "猫"}},
                   "conf": 0.25, "target": "rk3576"}, f, ensure_ascii=False)
    with open(os.path.join(pack, "model.json"), "w", encoding="utf-8") as f:
        json.dump({"name": "demo", "conf": 0.6}, f, ensure_ascii=False)
    with open(os.path.join(pack, "model.rknn"), "wb") as f:
        f.write(b"stub")
    try:
        detect.MODELS_DIR = fake_models
        detect._CACHE["sig"] = None
        detect._CACHE["data"] = None
        listed = detect.scan_tasks(force=True)
        names = [t["task"] for t in listed["tasks"]]
        check("模型目录里没有 __cloud__ 假场景",
              "__cloud__" not in names and names == ["demo"], str(names))
        check("真实模型包仍正常列出", listed["tasks"][0]["ok"] is True,
              str(listed["tasks"][0].get("issues")))
        check("model.json 的 conf 作为默认置信度（优先于 meta.json）",
              listed["tasks"][0]["conf"] == 0.6,
              str(listed["tasks"][0].get("conf")))
        os.remove(os.path.join(pack, "model.json"))
        listed = detect.scan_tasks(force=True)
        check("没有 model.json 时回退 meta.json 的 conf",
              listed["tasks"][0]["conf"] == 0.25,
              str(listed["tasks"][0].get("conf")))
    finally:
        detect.MODELS_DIR = old_models_dir
        detect._CACHE.update(old_cache)

    print("== 7. 混合引擎 hybrid：本地先筛，没检出 / 高置信度不请求云端，低置信度才确认 ==")
    check("hybrid 引擎归一化",
          detect._norm_engine("hybrid") == "hybrid"
          and detect._norm_engine("本地+云端确认") == "hybrid"
          and detect._norm_engine("混合引擎") == "hybrid"
          and detect._norm_engine("cloud") == "cloud",
          "%s / %s" % (detect._norm_engine("本地+云端确认"), detect._norm_engine("cloud")))
    old_cloud_detect2 = cloud_ai.detect_frames
    old_min_interval = config.DASHSCOPE_MIN_INTERVAL_SECS
    old_high_conf = config.DASHSCOPE_HYBRID_HIGH_CONF
    old_batch_window2 = config.DASHSCOPE_BATCH_WINDOW_SECS
    config.DASHSCOPE_MIN_INTERVAL_SECS = 0.0
    config.DASHSCOPE_HYBRID_HIGH_CONF = 0.75
    config.DASHSCOPE_BATCH_WINDOW_SECS = 0.0
    cloud_calls = []

    def fake_cloud_detect2(info, labels, conf, jpgs, task="", timeout=None, model=None,
                           label_notes=None, anchors=None, cam=""):
        cloud_calls.append(task)
        return {"ok": True, "task": task, "cloud": True,
                "boxes": [{"label": "trash_bin", "score": 0.93,
                           "x1": 10, "y1": 10, "x2": 200, "y2": 200}],
                "frame": {"w": 1000, "h": 500}, "infer_ms": 15}

    cloud_ai.detect_frames = fake_cloud_detect2

    def make_hybrid(local_boxes):
        mh = detect.DetectManager()
        slot = {
            "task": "trash", "engine": "hybrid", "proc": None, "q": None,
            "model": {}, "warnings": [], "info": fake_info,
            "labels": ["trash_bin"], "conf": 0.3, "cams": [], "cloud": None,
        }
        mh._attach_cloud(slot)
        mh._procs = [slot]
        mh._request_on = lambda slot, line, timeout=15: {
            "ok": True, "task": "trash", "boxes": local_boxes,
            "frame": {"w": 1000, "h": 500}, "infer_ms": 5,
        }
        return mh, slot

    def stop_hybrid(slot):
        cloud = slot.get("cloud") or {}
        (cloud.get("stop") or threading.Event()).set()
        (cloud.get("wake") or threading.Event()).set()
        thread = cloud.get("thread")
        if thread is not None:
            thread.join(timeout=2)

    jpg = _jpeg_header(1000, 500)
    try:
        # 1) 本地没检出 → 不请求云端
        cloud_calls.clear()
        mh, slot = make_hybrid([])
        out = mh._detect_all("/tmp/none.jpg", cam="cam0", frame_bytes=jpg, ts=time.time())
        time.sleep(0.15)
        check("本地无检出：不请求云端、直接返回本地空结果",
              len(out) == 1 and out[0][1].get("boxes") == [] and len(cloud_calls) == 0,
              "out=%s calls=%s" % (len(out), cloud_calls))
        stop_hybrid(slot)

        # 2) 本地高置信度 → 不请求云端
        cloud_calls.clear()
        mh, slot = make_hybrid([{"label": "trash_bin", "score": 0.92,
                                 "x1": 1, "y1": 1, "x2": 50, "y2": 50}])
        out = mh._detect_all("/tmp/none.jpg", cam="cam0", frame_bytes=jpg, ts=time.time())
        time.sleep(0.15)
        check("本地高置信度：不请求云端、直接用本地结果",
              len(out) == 1
              and out[0][1]["boxes"][0]["score"] == 0.92
              and len(cloud_calls) == 0,
              "out=%s calls=%s" % (len(out), cloud_calls))
        stop_hybrid(slot)

        # 3) 本地低置信度 → 发云端确认，下一帧用云端结果
        cloud_calls.clear()
        mh, slot = make_hybrid([{"label": "trash_bin", "score": 0.45,
                                 "x1": 1, "y1": 1, "x2": 50, "y2": 50}])
        out = mh._detect_all("/tmp/none.jpg", cam="cam0", frame_bytes=jpg, ts=time.time())
        check("本地低置信度：本帧不上报，先发云端确认",
              len(out) == 0, "out=%s" % (len(out),))
        deadline = time.time() + 2
        while time.time() < deadline:
            with slot["cloud"]["lock"]:
                if slot["cloud"]["result_ready"]:
                    break
            time.sleep(0.02)
        out = mh._detect_all("/tmp/none.jpg", cam="cam0", frame_bytes=jpg, ts=time.time())
        check("低置信度命中：云端确认后返回云端结果（只请求 1 次）",
              len(out) == 1
              and out[0][1]["boxes"][0]["score"] == 0.93
              and len(cloud_calls) == 1,
              "out=%s calls=%s" % (out, cloud_calls))
        stop_hybrid(slot)

        # 4) 云端失败 → 退回本地结果（不能让断网把识别清零）
        cloud_calls.clear()
        def fail_cloud_detect(info, labels, conf, jpgs, task="", timeout=None, model=None,
                              label_notes=None, anchors=None, cam=""):
            cloud_calls.append(task)
            return {"ok": True, "task": task, "cloud": True, "boxes": [],
                    "frame": {"w": 1000, "h": 500}, "infer_ms": 1,
                    "cloud_error": "云端推理失败: offline"}

        cloud_ai.detect_frames = fail_cloud_detect
        mh, slot = make_hybrid([{"label": "trash_bin", "score": 0.45,
                                 "x1": 1, "y1": 1, "x2": 50, "y2": 50}])
        mh._detect_all("/tmp/none.jpg", cam="cam0", frame_bytes=jpg, ts=time.time())
        deadline = time.time() + 2
        while time.time() < deadline:
            with slot["cloud"]["lock"]:
                if slot["cloud"]["result_ready"]:
                    break
            time.sleep(0.02)
        out = mh._detect_all("/tmp/none.jpg", cam="cam0", frame_bytes=jpg, ts=time.time())
        check("云端失败：退回本地低置信度结果（不吞检出）",
              len(out) == 1
              and out[0][1]["boxes"][0]["score"] == 0.45
              and len(cloud_calls) == 1,
              "out=%s calls=%s" % (out, cloud_calls))
        check("hybrid 云端失败也带 cloud_error（交给客户端上报）",
              len(out) == 1 and "offline" in str(out[0][1].get("cloud_error")),
              str(out))
        stop_hybrid(slot)
    finally:
        cloud_ai.detect_frames = old_cloud_detect2
        config.DASHSCOPE_MIN_INTERVAL_SECS = old_min_interval
        config.DASHSCOPE_HYBRID_HIGH_CONF = old_high_conf
        config.DASHSCOPE_BATCH_WINDOW_SECS = old_batch_window2

    # == 8. 云端自定义标签（模型包目录之外的类别）==
    print("== 8. 云端自定义标签（模型包目录之外的类别）==")
    info = {"task": "fire", "labels": [{"name": "smoke", "zh": "烟雾"}]}
    prompt = cloud_ai.build_prompt(info, ["smoke", "custom_flag"])
    check("自定义标签写进云端提示词", "custom_flag" in prompt, prompt[:160])
    noted = cloud_ai.build_prompt(
        info, ["smoke", "custom_flag"],
        {"custom_flag": "车停在划线车位内且未压线"})
    check("自定义标签说明写进提示词", "类别说明：车停在划线车位内且未压线" in noted,
          noted[:240])
    check("提示词带二维透视几何约束（不许用画面倾斜推断真实朝向）",
          "画面几何约束" in noted and "不要用图像里物体轮廓或边线的倾斜" in noted
          and "只按画面中肉眼清晰可见" in noted, noted[:400])
    check("提示词交代取景几何：固定低机位广角相机/单视角（不写机器狗身份）",
          "固定低机位广角相机" in noted and "近似平视" in noted
          and "看不到被遮挡部分" in noted and "机器狗" not in noted, noted[:400])
    check("非停车类标签不加停车判定补充",
          "停车/占位类判定补充" not in noted, noted[:400])
    check("非停车类提示词不带停车 evidence 结构", '"evidence"' not in noted, noted[:400])
    park_prompt = cloud_ai.build_prompt(
        info, ["未规范停车"], {"未规范停车": "车辆是否规范停在车位内"})
    check("未规范停车类标签带透视/压线边界约束",
          "停车/占位类判定补充" in park_prompt
          and "车身倾斜或未正对镜头" in park_prompt
          and "压住/越过车位边线" in park_prompt
          and "前端 T 形标记" in park_prompt, park_prompt[:500])
    check("未规范停车提示词要求结构化 evidence（6 个可见事实字段）",
          '"evidence"' in park_prompt
          and "full_stall_visible" in park_prompt
          and "side_lines_visible" in park_prompt
          and "wheel_or_body_cross_line" in park_prompt
          and "occupies_lane" in park_prompt
          and "in_parking_area" in park_prompt
          and "无法判断填 null" in park_prompt, park_prompt[:500])
    park_multi = cloud_ai.build_prompt(
        info, ["未规范停车"], None, frame_count=3)
    check("多帧停车提示词也要求每条检出带 evidence",
          '"evidence"' in park_multi and "9. 每条检出还必须带 evidence" in park_multi,
          park_multi[-500:])
    park_by_note = cloud_ai.build_prompt(
        info, ["smoke"], {"smoke": "仅限于判断是否违停占道时不算烟雾"})
    check("labelNotes 提到违停也触发停车判定补充",
          "停车/占位类判定补充" in park_by_note
          and '"evidence"' in park_by_note, park_by_note[:400])
    check("提示词要求顶层 reason 一句话总结所有检出且不限字数",
          "reason" in noted and "判断原因" in noted
          and "顶层 reason" in noted and "所有检出" in noted
          and "不超过 30 字" not in noted, noted[:300])
    boxes = cloud_ai.parse_detections(
        '{"detections":[{"label":"custom_flag","confidence":0.9,"box":[0.1,0.1,0.5,0.5],'
        '"reason":"车辆停在划线车位内，未压线"},'
        '{"label":"smoke","confidence":0.8,"box":[0.1,0.1,0.5,0.5]}]}',
        info, ["smoke", "custom_flag"], 1000, 800)
    check("自定义标签结果能解析且按勾选过滤",
          [b["label"] for b in boxes] == ["custom_flag", "smoke"], boxes)
    check("判断原因随框解析（去空白 / 不截断）",
          boxes[0].get("reason") == "车辆停在划线车位内，未压线"
          and "reason" not in boxes[1], str(boxes))
    bad_reason = cloud_ai.parse_detections(
        '{"detections":[{"label":"smoke","box":[0.1,0.1,0.5,0.5],'
        '"reason":"  第一行\\n第二行  "}]}',
        info, ["smoke"], 1000, 800)
    check("判断原因压成一行", bad_reason[0].get("reason") == "第一行 第二行",
          str(bad_reason))
    ev_boxes = cloud_ai.parse_detections(
        '{"detections":[{"label":"未规范停车","confidence":0.95,'
        '"box":[0.1,0.3,0.4,0.8],"reason":"车身倾斜",'
        '"evidence":{"fullStallVisible":false,"side_lines_visible":"false",'
        '"frontLineVisible":true,"wheel_or_body_cross_line":0,'
        '"occupies_lane":0,"in_parking_area":1,"unknown":true}}]}',
        info, ["未规范停车"], 1000, 800)
    check("云端 evidence 随框解析并归一 camelCase/字符串/0-1",
          ev_boxes[0].get("evidence") == {
              "full_stall_visible": False,
              "side_lines_visible": False,
              "front_line_visible": True,
              "wheel_or_body_cross_line": False,
              "occupies_lane": False,
              "in_parking_area": True,
          }, str(ev_boxes))

    print("== 9. 多条判断原因合并（detect 侧，不限制字数）==")
    check("同类别多处 / 多类别原因拼成一句话且去重",
          detect._join_reasons("左侧一个", "右侧两个") == "左侧一个；右侧两个"
          and detect._join_reasons("左侧一个", "左侧一个") == "左侧一个"
          and detect._summary_reason({"a": "左侧一个", "b": "右侧两个"})
          == "左侧一个；右侧两个",
          str(detect._summary_reason({"a": "左侧一个", "b": "右侧两个"})))
    check("云端顶层总结优先于逐框原因",
          detect._summary_reason({"a": "左侧一个"}, "整体总结：左侧一个、右侧两个")
          == "整体总结：左侧一个、右侧两个")
    long_a, long_b = "长" * 200, "另" * 200
    merged = detect._join_reasons(long_a, long_b)
    check("判断原因合并后不截断字数", merged == long_a + "；" + long_b,
          str(len(merged)))

    print("== 10. 云端多帧批量：3 帧攒成 1 次请求（多图）==")
    o_batch_window = config.DASHSCOPE_BATCH_WINDOW_SECS
    o_batch_max = config.DASHSCOPE_BATCH_MAX_FRAMES
    o_min_interval = config.DASHSCOPE_MIN_INTERVAL_SECS
    o_detect_frames = cloud_ai.detect_frames
    config.DASHSCOPE_BATCH_WINDOW_SECS = 0.2
    config.DASHSCOPE_BATCH_MAX_FRAMES = 4
    config.DASHSCOPE_MIN_INTERVAL_SECS = 0.0
    batch_calls = []

    def fake_batch_detect(info, labels, conf, jpgs, task="", timeout=None, model=None,
                          label_notes=None, anchors=None, cam=""):
        batch_calls.append(len(jpgs))
        frames = []
        for idx in range(len(jpgs)):
            item = {"index": idx,
                    "boxes": ([] if idx else [{
                        "label": "trash_bin", "score": 0.9,
                        "x1": 10, "y1": 10, "x2": 200, "y2": 200}]),
                    "frame": {"w": 1000, "h": 500}, "infer_ms": 30}
            if idx == 0:
                item["judge_reason"] = "第1帧一个垃圾桶"
            frames.append(item)
        return {"ok": True, "task": task, "cloud": True,
                "cloud_model": "qwen3.8-omni-flash",
                "boxes": frames[-1]["boxes"], "frame": {"w": 1000, "h": 500},
                "infer_ms": 30, "frames": frames}

    cloud_ai.detect_frames = fake_batch_detect
    slot = None
    try:
        mb = detect.DetectManager()
        slot = {"task": "trash", "engine": "cloud", "proc": None, "q": None,
                "model": {}, "warnings": [], "info": fake_info,
                "labels": ["trash_bin"], "conf": 0.3, "cams": [], "cloud": None}
        mb._attach_cloud(slot)
        jpg = _jpeg_header(1000, 500)
        t0 = time.time()
        for i in range(3):
            mb._cloud_submit(slot, jpg, "cam0", t0 + i * 0.01)
        deadline = time.time() + 3
        while time.time() < deadline:
            with slot["cloud"]["lock"]:
                if slot["cloud"]["result_ready"]:
                    break
            time.sleep(0.02)
        check("3 帧攒成 1 次请求（带 3 张图）",
              batch_calls == [3], str(batch_calls))
        check("批量请求次数只计一次",
              int(slot["cloud"].get("calls") or 0) == 1,
              str(slot["cloud"].get("calls")))
        taken = []
        while True:
            item = mb._cloud_take(slot)
            if not item:
                break
            taken.append(item)
        check("批量结果的 3 帧都能按顺序取走且不重复",
              len(taken) == 3
              and [t[0].get("index") for t in taken] == [0, 1, 2]
              and [t[1] for t in taken] == ["cam0"] * 3,
              str([(t[0].get("index"), t[1]) for t in taken]))
        check("取完 result_ready 复位（不重复消费）",
              slot["cloud"]["result_ready"] is False
              and mb._cloud_take(slot) is None, str(slot["cloud"]))
        # 停掉 worker 后直测缓冲上限：只保留最新 max 帧，不堆旧帧
        (slot["cloud"].get("stop") or threading.Event()).set()
        (slot["cloud"].get("wake") or threading.Event()).set()
        thread = slot["cloud"].get("thread")
        if thread is not None:
            thread.join(timeout=2)
        config.DASHSCOPE_BATCH_MAX_FRAMES = 2
        for i in range(5):
            mb._cloud_submit(slot, jpg, "cam0", 1000.0 + i)
        buf = slot["cloud"]["pending"].get("cam0") or []
        check("缓冲只保留最新 max 帧（不堆旧帧）",
              len(buf) == 2 and [round(x[1]) for x in buf] == [1003, 1004],
              str([x[1] for x in buf]))
    finally:
        if slot is not None:
            (slot["cloud"].get("stop") or threading.Event()).set()
            (slot["cloud"].get("wake") or threading.Event()).set()
            thread = slot["cloud"].get("thread")
            if thread is not None:
                thread.join(timeout=2)
        cloud_ai.detect_frames = o_detect_frames
        config.DASHSCOPE_BATCH_WINDOW_SECS = o_batch_window
        config.DASHSCOPE_BATCH_MAX_FRAMES = o_batch_max
        config.DASHSCOPE_MIN_INTERVAL_SECS = o_min_interval

    print("== 11. 准确率优化：500字说明 / 温度 / 火焰别名 / 消防通道门禁 / 占位框 / 中位数 / 漏报兜底 ==")
    long_note = "算什么/不算什么/最小条件：" + "规则" * 220
    check("标签说明不再被 160 字静默截断（500 字内完整保留）",
          len(cloud_ai._norm_label_notes({"fire": long_note})["fire"]) == len(long_note)
          and len(detect._norm_label_notes({"fire": long_note})["fire"]) == len(long_note),
          str(len(long_note)))
    fire_info = {
        "task": "fire",
        "labels": [
            {"name": "fire", "zh": "火焰", "color": "#E24B4A", "ignored": False},
            {"name": "fire - v1 2023-10-05 11-48am", "zh": "火焰V1", "ignored": False},
        ],
    }
    fire_prompt = cloud_ai.build_prompt(fire_info, ["fire"])
    check("火焰版本别名在提示词中合并为统一 fire 类别",
          '统一用 "fire" 输出' in fire_prompt
          and "火焰V1" not in fire_prompt.split("判定规则")[0], fire_prompt[:300])
    fire_boxes = cloud_ai.parse_detections(
        '{"detections":['
        '{"label":"fire","confidence":0.9,"box":[0.1,0.1,0.3,0.3]},'
        '{"label":"fire - v1 2023-10-05 11-48am","confidence":0.85,"box":[0.11,0.11,0.31,0.31]}]}',
        fire_info, ["fire"], 1000, 1000)
    check("云端返回别名 label 时归一为 fire 且同位置去重",
          len(fire_boxes) == 1 and fire_boxes[0]["label"] == "fire", str(fire_boxes))

    # 请求体带 temperature（默认 0）
    captured_payloads = []

    class TempHandler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            length = int(self.headers.get("Content-Length") or 0)
            captured_payloads.append(json.loads(self.rfile.read(length).decode("utf-8")))
            raw = json.dumps({"choices": [{"message": {"content": '{"detections":[]}'}}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

    t_server, t_port = _serve(TempHandler)
    old_url2 = config.DASHSCOPE_API_URL
    old_temp = config.DASHSCOPE_TEMPERATURE
    old_api_key3 = config.DASHSCOPE_API_KEY
    try:
        config.DASHSCOPE_API_URL = "http://127.0.0.1:%d/v1" % t_port
        config.DASHSCOPE_API_KEY = "sk-temp-test"
        cloud_ai.detect(fire_info, ["fire"], 0.3, _jpeg_header(), task="fire")
        check("云端请求体带 temperature=0（低温减少结果漂移）",
              bool(captured_payloads) and captured_payloads[0].get("temperature") == 0.0,
              str(captured_payloads))
    finally:
        t_server.shutdown()
        t_server.server_close()
        config.DASHSCOPE_API_URL = old_url2
        config.DASHSCOPE_TEMPERATURE = old_temp
        config.DASHSCOPE_API_KEY = old_api_key3

    # _emit 侧：别名归一 + 占位框过滤 + 消防通道重叠门禁
    em = detect.DetectManager()
    em._procs = []
    emitted = []
    em.set_publisher(emitted.append)
    em.cfg.update({"task": "fire", "labels": None, "conf": 0.25})
    _, f_counts = em._emit("cam0", {
        "task": "fire", "engine": "cloud", "info": fire_info,
        "labels": ["fire"], "conf": 0.25,
    }, {"boxes": [
        {"label": "fire", "score": 0.9, "x1": 10, "y1": 10, "x2": 100, "y2": 100},
        {"label": "fire - v1 2023-10-05 11-48am", "score": 0.8, "x1": 12, "y1": 12, "x2": 102, "y2": 102},
        {"label": "fire", "score": 0.9, "x1": 300, "y1": 300, "x2": 360, "y2": 360, "synthetic": True},
    ], "frame": {"w": 1000, "h": 1000}}, time.time())
    check("_emit：火焰版本别名合并计数、非数量任务过滤 synthetic 占位框",
          f_counts == {"fire": 1}, str(f_counts))

    fl_info = {"task": "fire-lane", "labels": [
        {"name": "Barricade", "zh": "路障围挡", "ignored": False},
        {"name": "Car", "zh": "汽车", "ignored": False},
        {"name": "ElectricBike", "zh": "电动车", "ignored": False},
        {"name": "FirelaneArea", "zh": "消防通道", "ignored": False},
        {"name": "Person", "zh": "行人", "ignored": False},
    ]}
    slot_fl = {"task": "fire-lane", "engine": "cloud", "info": fl_info,
               "labels": None, "conf": 0.25}
    em.cfg["task"] = "fire-lane"
    log_dir0 = tempfile.mkdtemp(prefix="cloud_ai_log_")
    old_log_file0 = getattr(config, "DASHSCOPE_LOG_FILE", "")
    config.DASHSCOPE_LOG_FILE = os.path.join(log_dir0, "cloud_ai_log.jsonl")
    # 场景A：Car 在 FirelaneArea 外（旁边停车）→ 不报占用；Person 在通道里 → 行人不算占用
    _, c1 = em._emit("cam0", slot_fl, {"boxes": [
        {"label": "FirelaneArea", "score": 0.9, "x1": 0, "y1": 0, "x2": 200, "y2": 200},
        {"label": "Car", "score": 0.9, "x1": 400, "y1": 400, "x2": 600, "y2": 600},
        {"label": "Person", "score": 0.9, "x1": 20, "y1": 20, "x2": 60, "y2": 120},
    ], "frame": {"w": 1000, "h": 1000}}, time.time())
    check("消防通道门禁：车停在通道外 / 行人经过均不误报占用",
          c1 == {}, str(c1))
    # 场景B：Car 大部分压进通道（重叠 80% > 10%）→ 判占用
    _, c2 = em._emit("cam0", slot_fl, {"boxes": [
        {"label": "FirelaneArea", "score": 0.9, "x1": 0, "y1": 0, "x2": 200, "y2": 200},
        {"label": "Car", "score": 0.9, "x1": 150, "y1": 150, "x2": 550, "y2": 550},
    ], "frame": {"w": 1000, "h": 1000}}, time.time())
    # 上面 Car 重叠面积 = 50*50 = 2500，Car 面积 160000 → 1.56% < 10%（只擦一点边，不算占用）
    check("消防通道门禁：只轻微擦边（重叠 < 10%）不报占用", c2 == {}, str(c2))
    _, c3 = em._emit("cam0", slot_fl, {"boxes": [
        {"label": "FirelaneArea", "score": 0.9, "x1": 0, "y1": 0, "x2": 400, "y2": 400},
        {"label": "Car", "score": 0.9, "x1": 100, "y1": 100, "x2": 300, "y2": 300},
    ], "frame": {"w": 1000, "h": 1000}}, time.time())
    check("消防通道门禁：车辆明显压入通道（重叠 100% ≥ 10%）判占用且只报 Car",
          c3 == {"Car": 1}, str(c3))
    # 场景C（2026-12-25 现场航段 2→3）：模型只回了 Car、没回 FirelaneArea
    # → 不能把整帧框清空（以前 `_firelane_gate_boxes` 没区域就 return []）
    _, c4 = em._emit("cam0", slot_fl, {"boxes": [
        {"label": "Car", "score": 0.95, "x1": 100, "y1": 100, "x2": 300, "y2": 300},
    ], "frame": {"w": 1000, "h": 1000}}, time.time())
    check("消防通道门禁：模型没回 FirelaneArea 时原样放行（不再把车全清空）",
          c4 == {"Car": 1}, str(c4))
    filter_lines = []
    with open(config.DASHSCOPE_LOG_FILE, encoding="utf-8") as fh:
        filter_lines = [json.loads(x) for x in fh if x.strip()]
    flt = next((x for x in filter_lines if x.get("kind") == "detect_filter"), {})
    check("过滤日志：门禁丢框时落盘（原始/保留数量 + 标签）",
          flt.get("raw_boxes", 0) >= 2 and flt.get("gate_dropped", 0) >= 1
          and "Car" in (flt.get("raw_labels") or []),
          str(flt)[:200])

    # 云端请求日志：每次请求一行 jsonl（原始回复截断 + 逐帧框 + 耗时 + 错误）
    class LogHandler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            length = int(self.headers.get("Content-Length") or 0)
            self.rfile.read(length)
            content = json.dumps({"detections": [{
                "label": "fire", "confidence": 0.92,
                "box": [0.1, 0.1, 0.3, 0.3], "reason": "画面左下角有火焰"}]})
            raw = json.dumps({"choices": [{"message": {"content": content}}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

    lserver, lport = _serve(LogHandler)
    old_url3 = config.DASHSCOPE_API_URL
    old_key4 = config.DASHSCOPE_API_KEY
    try:
        config.DASHSCOPE_API_URL = "http://127.0.0.1:%d/v1" % lport
        config.DASHSCOPE_API_KEY = "sk-log-test"
        cloud_ai.detect(fire_info, ["fire"], 0.3, _jpeg_header(), task="fire", cam="cam1")
        with open(config.DASHSCOPE_LOG_FILE, encoding="utf-8") as fh:
            lines = [json.loads(x) for x in fh if x.strip()]
        rec = next((x for x in lines if x.get("kind") == "cloud_request"), {})
        check("云端请求日志：落盘含原始回复 + 逐帧框 + 任务/相机/模型",
              rec.get("task") == "fire" and rec.get("cam") == "cam1"
              and rec.get("ok") is True and "detections" in str(rec.get("raw") or "")
              and rec.get("frames_summary")
              and rec["frames_summary"][0]["boxes"][0]["label"] == "fire",
              str(rec)[:300])
    finally:
        lserver.shutdown()
        lserver.server_close()
        config.DASHSCOPE_API_URL = old_url3
        config.DASHSCOPE_API_KEY = old_key4
        config.DASHSCOPE_LOG_FILE = old_log_file0

    # 输出被 max_tokens 截断（finish_reason=length，JSON 不完整）：必须带 cloud_error，
    # 不能 ok=True + 0 框冒充「未检出」（2026-12-25 航段 2→3 现场）
    class TruncHandler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            length = int(self.headers.get("Content-Length") or 0)
            self.rfile.read(length)
            content = ('{"frames":[{"frame":1,"detections":[{"label":"fire",'
                       '"confidence":0.9,"box":[0.1,0.1,0.3,0.3],"reason":"很长')
            raw = json.dumps({"choices": [{
                "message": {"content": content}, "finish_reason": "length"}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

    tserver, tport = _serve(TruncHandler)
    trunc_log_dir = tempfile.mkdtemp(prefix="cloud_ai_trunc_")
    old_log_file1 = getattr(config, "DASHSCOPE_LOG_FILE", "")
    old_url4 = config.DASHSCOPE_API_URL
    old_key5 = config.DASHSCOPE_API_KEY
    try:
        config.DASHSCOPE_LOG_FILE = os.path.join(trunc_log_dir, "cloud_ai_log.jsonl")
        config.DASHSCOPE_API_URL = "http://127.0.0.1:%d/v1" % tport
        config.DASHSCOPE_API_KEY = "sk-trunc-test"
        tresp = cloud_ai.detect_frames(
            fire_info, ["fire"], 0.3, [_jpeg_header()] * 3, task="fire", cam="cam1")
        check("云端输出被 max_tokens 截断：带 cloud_error，不能当 0 框「未检出」",
              tresp.get("ok") is True and not (tresp.get("boxes") or [])
              and "截断" in str(tresp.get("cloud_error") or ""),
              str(tresp)[:200])
        with open(config.DASHSCOPE_LOG_FILE, encoding="utf-8") as fh:
            tlines = [json.loads(x) for x in fh if x.strip()]
        trec = next((x for x in tlines if x.get("kind") == "cloud_request"), {})
        check("截断日志：finish_reason=length / parse_ok=false / ok=false / content_chars>0",
              trec.get("finish_reason") == "length"
              and trec.get("parse_ok") is False and trec.get("ok") is False
              and int(trec.get("content_chars") or 0) > 0,
              str(trec)[:200])
    finally:
        tserver.shutdown()
        tserver.server_close()
        config.DASHSCOPE_API_URL = old_url4
        config.DASHSCOPE_API_KEY = old_key5
        config.DASHSCOPE_LOG_FILE = old_log_file1

    # 云端数量任务多帧中位数采样：1、1、9 个 → 结论取 1（不是 max=9）
    plan_m = {"task": "trash", "engine": "cloud", "check_type": "count"}
    st_m = {"sample_totals": [(1, {"total": 1, "counts": {"a": 1}, "boxes": [],
                                    "jpg": b"", "frame": {}, "cam": "c", "ts": 1}),
                              (9, {"total": 9, "counts": {"a": 9}, "boxes": [],
                                   "jpg": b"", "frame": {}, "cam": "c", "ts": 2}),
                              (1, {"total": 1, "counts": {"a": 1}, "boxes": [],
                                   "jpg": b"", "frame": {}, "cam": "c", "ts": 3})]}
    detect.DetectManager._pick_median_sample(st_m)
    check("云端 count 采样取中位数帧（1/9/1 → 1，不被单帧幻觉 9 带走）",
          detect.DetectManager._use_median_count(plan_m) and st_m["best_total"] == 1,
          str(st_m["best_total"]))
    check("本地 / hybrid 计划不启用中位数口径",
          not detect.DetectManager._use_median_count(
              {"task": "trash", "engine": "local", "check_type": "count"})
          and not detect.DetectManager._use_median_count(
              {"task": "trash", "engine": "hybrid", "check_type": "count"}))

    # hybrid 漏报兜底：开启 recall 后，本地无检出也会按间隔送云端
    old_recall = config.DASHSCOPE_HYBRID_RECALL_INTERVAL_SECS
    old_cloud_d3 = cloud_ai.detect_frames
    recall_calls = []

    def fake_recall_cloud(info, labels, conf, jpgs, task="", timeout=None, model=None,
                          label_notes=None, anchors=None, cam=""):
        recall_calls.append(1)
        return {"ok": True, "task": task, "cloud": True,
                "boxes": [{"label": "trash_bin", "score": 0.91,
                           "x1": 10, "y1": 10, "x2": 120, "y2": 120}],
                "frame": {"w": 1000, "h": 500}, "infer_ms": 10}

    config.DASHSCOPE_HYBRID_RECALL_INTERVAL_SECS = 60.0  # 大间隔验证只发一次
    cloud_ai.detect_frames = fake_recall_cloud
    mr = detect.DetectManager()
    rslot = {"task": "trash", "engine": "hybrid", "proc": None, "q": None,
             "model": {}, "warnings": [], "info": fake_info,
             "labels": ["trash_bin"], "conf": 0.3, "cams": [], "cloud": None}
    mr._attach_cloud(rslot)
    mr._procs = [rslot]
    mr._request_on = lambda s, line, timeout=15: {
        "ok": True, "task": "trash", "boxes": [],
        "frame": {"w": 1000, "h": 500}, "infer_ms": 5}
    try:
        config.DASHSCOPE_MIN_INTERVAL_SECS = 0.0
        r0 = mr._detect_all("/tmp/none.jpg", cam="cam0", frame_bytes=jpg, ts=time.time())
        deadline = time.time() + 2
        while time.time() < deadline:
            with rslot["cloud"]["lock"]:
                ready = rslot["cloud"]["result_ready"]
            if ready:
                break
            time.sleep(0.02)
        r1 = mr._detect_all("/tmp/none.jpg", cam="cam0", frame_bytes=jpg, ts=time.time())
        check("hybrid 漏报兜底开启后：本地无检出也会送云端复核并采用云端结果",
              r0 == [] or (len(r0) == 1 and r0[0][1]["boxes"] == [])
              and len(r1) == 1 and len(r1[0][1]["boxes"]) == 1 and len(recall_calls) == 1,
              "r0=%s r1=%s calls=%s" % (len(r0), len(r1), len(recall_calls)))
    finally:
        (rslot["cloud"]["stop"]).set()
        (rslot["cloud"]["wake"]).set()
        rslot["cloud"]["thread"].join(timeout=2)
        config.DASHSCOPE_HYBRID_RECALL_INTERVAL_SECS = old_recall
        cloud_ai.detect_frames = old_cloud_d3

    # 停车规范类标签：结构化 evidence 门禁（shadow 只记日志 / enforce 丢框）
    print("== 12. 停车规范 evidence 门禁（AL-2922 透视误报）==")
    ev_bad = {"full_stall_visible": False, "side_lines_visible": False,
              "front_line_visible": True, "wheel_or_body_cross_line": False,
              "occupies_lane": False, "in_parking_area": True}
    ev_cross = {"full_stall_visible": False, "side_lines_visible": True,
                "front_line_visible": True, "wheel_or_body_cross_line": True,
                "occupies_lane": False, "in_parking_area": True}
    ev_keep_checks = [
        ("只有前端T标+在车位内 → 不判违规", {"label": "未规范停车", "zh": "未规范停车",
         "evidence": ev_bad}, True, False),
        ("可见侧边线+压线 → 保留违规", {"label": "未规范停车", "zh": "未规范停车",
         "evidence": ev_cross}, False, True),
        ("占用通道 → 保留违规", {"label": "未规范停车", "zh": "未规范停车",
         "evidence": {"occupies_lane": True}}, False, True),
        ("明确不在车位内 → 保留违规", {"label": "未规范停车", "zh": "未规范停车",
         "evidence": {"in_parking_area": False}}, False, True),
        ("无 evidence → 无法举证，丢弃", {"label": "未规范停车", "zh": "未规范停车"},
         True, False),
        ("非停车标签不受门禁影响", {"label": "Car", "zh": "汽车"}, False, True),
        ("synthetic 占位框不受门禁影响",
         {"label": "未规范停车", "zh": "未规范停车", "synthetic": True}, False, True),
    ]
    for name, box, expect_drop, expect_keep in ev_keep_checks:
        kept, dropped = parking_gate.split_boxes([box])
        check("停车门禁：" + name,
              (len(kept) == 1) == expect_keep and (len(dropped) == 1) == expect_drop,
              "kept=%s dropped=%s" % (kept, dropped))
    check("停车 evidence 归一：中文键/别名/null",
          parking_gate.normalize_evidence({
              "完整车位可见": "否", "压线": "是", "占用通道": False,
              "inParkingArea": None, "unknown_key": True}) == {
              "full_stall_visible": False,
              "wheel_or_body_cross_line": True,
              "occupies_lane": False,
          }, str(parking_gate.normalize_evidence({
              "完整车位可见": "否", "压线": "是", "占用通道": False,
              "inParkingArea": None, "unknown_key": True})))

    print("== 13. _emit 接停车门禁（shadow / enforce）==")
    park_info = {"task": "parking", "labels": [
        {"name": "未规范停车", "zh": "未规范停车", "ignored": False}]}
    slot_p = {"task": "parking", "engine": "cloud", "info": park_info,
              "labels": ["未规范停车"], "conf": 0.25}
    pm = detect.DetectManager()
    pm._procs = []
    p_events = []
    pm.set_publisher(p_events.append)
    pm.cfg.update({"task": "parking", "labels": ["未规范停车"], "conf": 0.25})
    old_park_mode = config.DETECT_PARKING_GATE
    old_park_log = config.DASHSCOPE_LOG_FILE
    park_log_dir = tempfile.mkdtemp(prefix="parking_gate_log_")
    config.DASHSCOPE_LOG_FILE = os.path.join(park_log_dir, "cloud_ai_log.jsonl")
    bad_resp = {"boxes": [{
        "label": "未规范停车", "score": 0.95,
        "x1": 100, "y1": 200, "x2": 400, "y2": 400,
        "reason": "第2帧画面左侧白色SUV车身明显歪斜，未与标线平行",
        "evidence": ev_bad,
    }], "frame": {"w": 1000, "h": 1000}}
    try:
        config.DETECT_PARKING_GATE = "shadow"
        _, cs = pm._emit("cam1", slot_p, bad_resp, time.time())
        check("shadow 模式不丢框（只留日志观察）", cs == {"未规范停车": 1}, str(cs))
        config.DETECT_PARKING_GATE = "1"
        _, ce = pm._emit("cam1", slot_p, bad_resp, time.time())
        check("enforce 模式按 evidence 丢掉透视误报", ce == {}, str(ce))
        good_resp = {"boxes": [{
            "label": "未规范停车", "score": 0.95,
            "x1": 100, "y1": 200, "x2": 400, "y2": 400,
            "reason": "车轮明显压住车位侧边线",
            "evidence": ev_cross,
        }], "frame": {"w": 1000, "h": 1000}}
        _, cg = pm._emit("cam1", slot_p, good_resp, time.time())
        check("enforce 模式保留有明确压线证据的违规", cg == {"未规范停车": 1}, str(cg))
        lines = []
        with open(config.DASHSCOPE_LOG_FILE, encoding="utf-8") as fh:
            lines = [json.loads(x) for x in fh if x.strip()]
        pg = [x for x in lines if x.get("kind") == "parking_gate"]
        check("停车门禁日志落盘（mode / 丢框原因 / evidence）",
              len(pg) >= 2
              and any(x.get("mode") == "shadow" and x.get("dropped") == 1
                      and not x.get("enforced") for x in pg)
              and any(x.get("mode") == "enforce" and x.get("dropped") == 1
                      and x.get("enforced") for x in pg)
              and pg[0].get("details", [{}])[0].get("gate_reason") == "no_clear_evidence"
              and "front_line_visible" in pg[0].get("details", [{}])[0].get("evidence", {}),
              str(pg)[:300])
        df = [x for x in lines if x.get("kind") == "detect_filter"]
        check("enforce 丢框同时进 detect_filter 日志",
              any(x.get("gate_dropped") == 1 and x.get("kept_boxes") == 0
                  for x in df), str(df)[:200])
    finally:
        config.DETECT_PARKING_GATE = old_park_mode
        config.DASHSCOPE_LOG_FILE = old_park_log

    config.DASHSCOPE_LOG_FILE = old_log_file_main
    detect.EVENTS_FILE = old_events_file_main
    print()
    if failures:
        print("FAILED: %d 项（%s）" % (len(failures), "; ".join(failures)))
        return 1
    print("ALL OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
