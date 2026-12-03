#!/usr/bin/env python3
"""假推理服务（`detect --serve` 的行协议），只给 `detect_lifecycle_selftest.py` 用。

真 `start()` 是「Popen 一个进程 → 等它输出 READY → 状态置 running」，这里用真进程 +
真 stdin/stdout 复刻同样的时序（含进程会自己退出、会被 kill 的情况），只是把 RKNN 推理
换成回声 —— 开发机上没有 NPU，也不需要。

环境变量：

- `STUB_SERVE_EXIT_CODE`：启动后立刻以该退出码退出（模拟「模型加载 / 进程自己崩了」）；
- `STUB_SERVE_READY_DELAY`：等这么多秒再打 READY（模拟模型加载慢）。
"""
import json
import os
import sys
import time


def emit(payload):
    print(json.dumps(payload), flush=True)


def main():
    code = os.environ.get("STUB_SERVE_EXIT_CODE", "").strip()
    if code:
        emit({"ok": False, "error": "stub serve 自己退出了"})
        return int(code)
    try:
        delay = float(os.environ.get("STUB_SERVE_READY_DELAY", "0") or 0)
    except ValueError:
        delay = 0.0
    if delay > 0:
        time.sleep(delay)
    emit({"ok": True, "model": {"n_elems": 0, "task": "selftest"}})
    while True:
        line = sys.stdin.readline()
        if not line:
            return 0                        # stdin 关了（父进程退出 / 被 kill）
        line = line.strip()
        if not line:
            continue
        if line == "QUIT":
            return 0
        if line.startswith("PING"):
            emit({"ok": True, "pong": True})
        elif line.startswith("DETECT"):
            emit({"ok": True, "boxes": [], "frame": {"w": 640, "h": 360}})
        else:
            emit({"ok": False, "error": "stub 不认识的命令: %s" % line[:40]})


if __name__ == "__main__":
    sys.exit(main())
