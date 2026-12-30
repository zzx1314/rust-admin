#!/usr/bin/env python3
"""识别启停生命周期自检：`start` / `stop` / `configure` 不许互相插队。

现场事故（2026-12-03 09:49，`TK-1202-28` 航点「新航点 2」）：

    航点 AI 识别窗口结束：启动失败: 识别已在运行，请先停止（上报 0 类目标）

链路是：航点 1 离开时平台下发 `ai_stop`，300ms 后航段 1→2 的 `ai_start` 又到 ——
板端 `stop()` 先把 `state` 置成 stopped，然后慢慢收尾（flush 计划 / join 抓帧线程 /
等推理进程退出）；`start()` 这时插进去起了**新的**推理进程，旧 `stop()` 的
`_cleanup_procs()` 再把「当时的推理进程」QUIT 掉 —— 留下
`state == "running"`、推理进程已经没了：

- `/api/detect/status` 说 `running=false`（进程没了）→ 客户端按 `start` 开窗；
- `/api/detect/start` 又按 `state == "running"` 回「识别已在运行，请先停止」；
- 于是一直拒绝，那个航点（以及后面每个航点）的 AI 都起不来，直到重启 Agent。

现在：`start` / `stop` / `configure` 互斥（`_lifecycle`），开识别前先把上一轮的残留
（死进程）收干净，推理进程自己退出时把状态降下来并自动清理。

用法（板端或开发机都行，Python 3.8+，不需要 NPU / 相机）：

    python3 backend/tools/detect_lifecycle_selftest.py
"""
import os
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
BACKEND = os.path.dirname(HERE)
sys.path.insert(0, BACKEND)

import config  # noqa: E402
import detect  # noqa: E402

STUB = os.path.join(HERE, "serve_stub.py")
TASK_INFO = {"task": "selftest", "ok": True, "conf": 0.5, "nc": 0, "expected_n_elems": 0}


def _install_stubs(root):
    """把 NPU / ffmpeg / 画框都换成桩，只留「真进程 + 真行协议」。"""
    bin_path = os.path.join(root, "fake-serve")
    with open(bin_path, "w", encoding="utf-8") as f:
        f.write("#!/bin/sh\nexec %s %s \"$@\"\n" % (sys.executable, STUB))
    os.chmod(bin_path, 0o755)

    detect.BIN = bin_path
    config.DETECT_FRAME_DIR = os.path.join(root, "frames")
    os.makedirs(config.DETECT_FRAME_DIR, exist_ok=True)
    detect.FRAME_DIR = config.DETECT_FRAME_DIR
    detect.SERVE_LOG = os.path.join(config.DETECT_FRAME_DIR, "serve.log")
    detect.MODELS_DIR = os.path.join(root, "models")
    os.makedirs(detect.MODELS_DIR, exist_ok=True)
    config.DETECT_JOBS_DIR = os.path.join(root, "detect_jobs")

    detect._find_task = lambda task: dict(TASK_INFO, task=task)
    detect.DetectManager._check_contract = staticmethod(lambda model, info: (True, "", []))
    detect.shutil.which = lambda name: "/usr/bin/" + name
    detect.osd.start = lambda cam: True
    detect.osd.stop = lambda: None

    calls = []

    def start_grabbers(self, *args, **kwargs):
        calls.append("grab_start")

    def stop_grabbers(self):
        calls.append("grab_stop")

    detect.DetectManager._start_grabbers = start_grabbers
    detect.DetectManager._stop_grabbers = stop_grabbers
    return calls


def _wait_for(predicate, timeout=3.0, step=0.02):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(step)
    return predicate()


def _kill_serve(proc):
    """把假推理进程杀掉（模拟 RKNN serve 自己崩 / 被旧 stop 收走）。"""
    try:
        proc.kill()
        proc.wait(timeout=3)
    except Exception:
        pass
    try:
        proc.stdin.close()
    except Exception:
        pass


def main():
    root = tempfile.mkdtemp(prefix="detect_lifecycle_")
    calls = _install_stubs(root)
    failures = []

    def check(name, ok, detail=""):
        print(("  OK   " if ok else "  FAIL ") + name
              + (("  <- " + detail) if detail and not ok else ""))
        if not ok:
            failures.append(name)

    def new_manager():
        m = detect.DetectManager()
        m.cfg.update({"task": "selftest", "labels": None, "conf": 0.5,
                      "cams": ["dogcam"], "fps": 3})
        return m

    def slot_of(m):
        """第一个推理进程（多模型时是列表，自检只看第一个 / 或看是否全空）。"""
        with m._lock:
            return m._procs[0] if m._procs else None

    def alive(m):
        slot = slot_of(m)
        return (m.status()["running"] and slot is not None
                and slot.get("proc") is not None and slot["proc"].poll() is None)

    print("== 1. 旧 stop 的收尾不许杀掉新 start 起的推理进程（现场死结）==")
    os.environ.pop("STUB_SERVE_EXIT_CODE", None)
    m = new_manager()
    r = m.start(task="selftest")
    check("首次 start 成功", r.get("ok") is True, str(r))
    check("首次 start 后 running=true", alive(m), str(m.status()))

    # 复刻现场时序：stop 还在收尾（这里把「等进程回收」拖慢 300ms），300ms 后
    # 又有窗口来 start。没有 _lifecycle 时，旧 stop 的 _cleanup_procs 会把新进程杀掉。
    real_cleanup = m._cleanup_procs
    events = []

    def slow_cleanup():
        time.sleep(0.3)
        real_cleanup()
        events.append("stop_cleanup_done")

    m._cleanup_procs = slow_cleanup
    stopper = threading.Thread(target=lambda: (m.stop(), events.append("stop_done")),
                               daemon=True)
    stopper.start()
    time.sleep(0.06)
    started_at = time.monotonic()
    r = m.start(task="selftest")
    start_ms = (time.monotonic() - started_at) * 1000
    m._cleanup_procs = real_cleanup
    stopper.join(timeout=5)

    check("stop 进行中再 start 仍然成功", r.get("ok") is True, str(r))
    check("start 等到旧 stop 收完才动（互斥）",
          events[:1] == ["stop_cleanup_done"], str(events))
    check("新会话是活的（status.running）", alive(m), str(m.status()))
    pong = m._request("PING", timeout=3)
    check("新推理进程能正常应答（没被旧 stop 杀掉）",
          pong.get("ok") is True, str(pong))
    check("互斥等待不是卡死（< 5s）", start_ms < 5000, "%.0fms" % start_ms)

    print("== 2. 状态说在跑、进程已经没了（已存在的死结）能自愈 ==")
    m = new_manager()
    check("start 成功", m.start(task="selftest").get("ok") is True)
    # 现场的死结：state=running，但 _proc 已经被旧 stop 收走（None）。
    # 先把推理进程从 `_procs` 里摘掉再杀进程，模拟「读线程认不出这是自己的进程」——这样状态就
    # 一直停在 running，只能靠下一次 `start()` 自己收残留。
    slot = slot_of(m)
    proc = slot.get("proc")
    with m._lock:
        m._procs = []
    m.state = "running"
    m._stop_evt.set()
    _kill_serve(proc)
    st = m.status()
    check("死结态：status.running=false", st["running"] is False, str(st))
    check("死结态：status.state 仍是 running", st["state"] == "running", str(st["state"]))
    r = m.start(task="selftest")
    check("死结态再 start：成功（先收残留）", r.get("ok") is True, str(r))
    check("死结态再 start：真的在跑", alive(m), str(m.status()))
    check("死结态再 start：能应答", m._request("PING", timeout=3).get("ok") is True)

    print("== 3. 推理进程自己退出：状态降下来 + 自动清理 ==")
    m = new_manager()
    check("start 成功", m.start(task="selftest").get("ok") is True)
    _kill_serve((slot_of(m) or {}).get("proc"))
    check("进程退出后 running 变 false",
          _wait_for(lambda: m.status()["running"] is False, 2.0), str(m.status()))
    check("进程退出后 state 不再是 running",
          _wait_for(lambda: m.status()["state"] != "running", 2.0), str(m.status()))
    cfg = m.configure(task="selftest")
    check("进程没了：热更新不再回 ok", cfg.get("ok") is False, str(cfg))
    check("自动清理把残留收干净（_procs 清空）",
          _wait_for(lambda: slot_of(m) is None, 3.0), str(slot_of(m)))
    check("清理后再 start 成功", m.start(task="selftest").get("ok") is True)
    check("清理后再 start 真的在跑", alive(m), str(m.status()))

    print("== 4. 真的在跑时仍然回「识别已在运行」（客户端据此热更新）==")
    before = len(calls)
    r = m.start(task="selftest")
    check("第二次 start 被拒", r.get("ok") is False, str(r))
    check("拒绝原因沿用原文（客户端按它判）",
          "识别已在运行" in str(r.get("error")), str(r.get("error")))
    check("被拒不影响已有会话", alive(m) and m._request("PING", timeout=3).get("ok") is True)
    check("被拒不重建抓帧线程", len(calls) == before, str(calls))

    print("== 5. 推理进程启动就崩：start 失败但不留死结 ==")
    m = new_manager()
    os.environ["STUB_SERVE_EXIT_CODE"] = "3"
    try:
        r = m.start(task="selftest")
    finally:
        os.environ.pop("STUB_SERVE_EXIT_CODE", None)
    check("启动失败要回 ok=false", r.get("ok") is False, str(r))
    check("启动失败后状态是 stopped",
          _wait_for(lambda: m.status()["state"] == "stopped", 2.0), str(m.status()))
    check("启动失败后再 start 能成功", m.start(task="selftest").get("ok") is True)
    check("启动失败后再 start 真的在跑", alive(m), str(m.status()))

    # 收尾：把最后一个会话停掉，别留 ffmpeg / 调度线程
    m.stop()
    check("收尾后 status.running=false", m.status()["running"] is False, str(m.status()))

    print("== 6. 多模型：一个模型一个进程，同时起 / 同时收 ==")
    m = new_manager()
    models = [{"task": "model_a", "conf": 0.3}, {"task": "model_b", "conf": 0.5}]
    r = m.start(models=models)
    check("多模型 start 成功", r.get("ok") is True, str(r))
    st = m.status()
    check("status.running=true", st["running"] is True, str(st))
    check("两个模型各一个进程", len(st.get("models") or []) == 2, str(st.get("models")))
    check("进程按模型分开（task 各自对得上）",
          sorted(x["task"] for x in st["models"]) == ["model_a", "model_b"],
          str([x["task"] for x in st["models"]]))
    check("两个进程都活着",
          all(x.get("alive") for x in st["models"]), str(st["models"]))
    check("两个进程都能应答",
          m._request_on(slot_of(m), "PING", timeout=3).get("ok") is True
          and len(m._detect_all(os.path.join(config.DETECT_FRAME_DIR, "x.jpg"))) == 2,
          str(m._detect_all(os.path.join(config.DETECT_FRAME_DIR, "x.jpg"))))
    # 同一批模型再次 configure：不许重启（客户端每个航点开窗都会发一次 config）
    before = len(calls)
    r = m.configure(models=models)
    check("同批模型 configure 不重启抓帧", r.get("ok") is True and len(calls) == before,
          "%s / calls=%d" % (r, len(calls)))
    check("同批模型 configure 后仍是两个进程",
          len(m.status().get("models") or []) == 2, str(m.status().get("models")))
    # 模型集合变了：重建（换航点 / 换模型组）
    r = m.configure(models=[{"task": "model_c"}])
    st = m.status()
    check("换模型组后重建成功", r.get("ok") is True, str(r))
    check("换模型组后只剩一个进程",
          [x["task"] for x in st.get("models") or []] == ["model_c"], str(st.get("models")))
    m.stop()
    check("多模型 stop 把进程全收掉", slot_of(m) is None, str(m.status()))

    print("== 7. 每个模型自己的识别相机（models[*].cams）：各看各的路 ==")
    m = new_manager()
    models = [
        {"task": "model_a", "conf": 0.3, "cams": ["cam1"]},
        {"task": "model_b", "conf": 0.3, "cams": ["cam2"]},
    ]
    r = m.start(models=models)
    check("分路模型 start 成功", r.get("ok") is True, str(r))
    st = m.status()
    check("窗口抓帧路 = 各模型相机的并集",
          st.get("cams") == ["cam1", "cam2"], str(st.get("cams")))
    check("status.models[*].cams 回读",
          {x["task"]: x.get("cams") for x in st.get("models") or []}
          == {"model_a": ["cam1"], "model_b": ["cam2"]}, str(st.get("models")))

    def tasks_on(cam):
        return [slot["task"] for slot, _ in m._detect_all(
            os.path.join(config.DETECT_FRAME_DIR, "x.jpg"), cam=cam)]

    check("cam1 只跑配了右前的模型", tasks_on("cam1") == ["model_a"], str(tasks_on("cam1")))
    check("cam2 只跑配了右后的模型", tasks_on("cam2") == ["model_b"], str(tasks_on("cam2")))
    check("不限路（cam=None）仍跑全部模型",
          sorted(tasks_on(None)) == ["model_a", "model_b"], str(tasks_on(None)))
    # 每个模型的相机变了 → 重建（抓帧路也要跟着变）
    before = len(calls)
    r = m.configure(models=[
        {"task": "model_a", "conf": 0.3, "cams": ["cam0"]},
        {"task": "model_b", "conf": 0.3, "cams": ["cam2"]},
    ])
    check("模型相机变了要重建抓帧",
          r.get("ok") is True and len(calls) > before, "%s / calls=%d" % (r, len(calls)))
    check("重建后 cam0 归 model_a", tasks_on("cam0") == ["model_a"], str(tasks_on("cam0")))
    m.stop()
    check("分路模型 stop 把进程全收掉", slot_of(m) is None, str(m.status()))

    print("== 8. 调度：同一 tick 取全部相机的当前帧（不再隔 tick 轮询）==")
    m = new_manager()
    seen = []

    def fake_detect_all(path, cam=None, frame_bytes=None, ts=None):
        seen.append(cam)
        return []

    m._detect_all = fake_detect_all
    now = time.time()
    m._grabbers = {cam: {"frame": b"\xff\xd8stub", "ts": now}
                   for cam in ("cam1", "cam2")}
    m.cfg["cams"] = ["cam1", "cam2"]
    m.cfg["fps"] = 20          # 目标 50ms 一轮，0.4s 至少跑出两轮
    m.state = "running"
    m._stop_evt = threading.Event()
    sched = threading.Thread(target=m._sched_loop, daemon=True)
    sched.start()
    time.sleep(0.45)
    m._stop_evt.set()
    sched.join(timeout=2)
    check("一轮内先 cam1 再 cam2（同一时刻的两路）",
          seen[:2] == ["cam1", "cam2"], str(seen[:6]))
    check("至少跑了完整两轮", seen.count("cam1") >= 2 and seen.count("cam2") >= 2,
          str(seen))
    check("两路帧数一致（不偏一路）", seen.count("cam1") == seen.count("cam2"),
          str(seen))

    # 某一路断流（帧过期）：不能拿最后一帧反复推理（会反复命中旧画面）
    seen.clear()
    m._grabbers["cam2"]["ts"] = time.time() - detect.FRAME_STALE_SECS - 1
    m._stop_evt = threading.Event()
    sched = threading.Thread(target=m._sched_loop, daemon=True)
    sched.start()
    time.sleep(0.25)
    m._stop_evt.set()
    sched.join(timeout=2)
    check("断流那一路被跳过（只推 cam1）",
          seen and all(cam == "cam1" for cam in seen), str(seen[:8]))
    m._grabbers = {}

    print()
    if failures:
        print("FAILED: %d 项（%s）" % (len(failures), "; ".join(failures)))
        return 1
    print("ALL OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
