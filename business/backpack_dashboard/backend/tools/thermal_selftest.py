"""航点红外测温自检（不需要板子、不需要热成像模组）

改 `thermal.py` 的读数解析 / 阈值判定 / 量程切换逻辑后必跑：

    python3 business/backpack_dashboard/backend/tools/thermal_selftest.py

怎么在没有热成像模组的机器上验：起一个本地假模组（`http.server`）实现文档里的
`GET/PUT /setting/thermal` 与 `GET /setting/zoneTempInfo`，其余代码（阈值夹取、
区域选择、量程切换、失败兜底、状态输出）全部走真实实现。
"""
import json
import os
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

import config  # noqa: E402
import thermal  # noqa: E402

STATE = {
    "range": 0,
    "paletteMode": 0,
    "puts": [],
    # 模组回的读数：全屏最高 72.5℃、两个测温区域
    "zones": [
        {"temp": 41.2, "x": 30, "y": 40},
        {"temp": 88.6, "x": 60, "y": 55},
    ],
    "fullscreen": {"temp": 72.5, "x": 50, "y": 50},
    "omit_fullscreen": False,
    # 现场实测的另一种固件（192.168.234.201）：`full_temp.max/min` + `zones[{id,max,min}]`
    "modern": False,
}


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def _send(self, payload, status=200):
        body = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):  # noqa: N802 - http.server 的约定
        if self.path == "/setting/thermal":
            return self._send({"paletteMode": STATE["paletteMode"], "range": STATE["range"]})
        if self.path == "/setting/zoneTempInfo":
            if STATE["modern"]:
                # 现场那台的真实结构（`id` 从 1 开始，最高/最低温分开给）
                return self._send({
                    "full_temp": {
                        "max": {"temp": 16.6, "x": 1, "y": 191},
                        "min": {"temp": 7.0, "x": 243, "y": 128},
                    },
                    "zones": [{
                        "id": 1,
                        "max": {"temp": 16.3, "x": 0, "y": 189},
                        "min": {"temp": 7.0, "x": 243, "y": 128},
                    }],
                })
            payload = {"zones": STATE["zones"]}
            if not STATE["omit_fullscreen"]:
                payload["fullscreen_max"] = STATE["fullscreen"]
                payload["fullscreen_min"] = {"temp": 18.3, "x": 10, "y": 10}
            return self._send(payload)
        return self._send({"error": "not found"}, 404)

    def do_PUT(self):  # noqa: N802
        length = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(length) if length else b"{}"
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except ValueError:
            body = {}
        STATE["puts"].append({"path": self.path, "body": body})
        if self.path == "/setting/thermal":
            if "range" in body:
                STATE["range"] = body["range"]
            if "paletteMode" in body:
                STATE["paletteMode"] = body["paletteMode"]
            return self._send({"ok": True})
        return self._send({"error": "not found"}, 404)


def check(name, condition, detail=""):
    if condition:
        print("  ok   %s" % name)
        return True
    print("  FAIL %s %s" % (name, detail))
    return False


def start_fake_device():
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, server.server_address[1]


def main():
    server, port = start_fake_device()
    config.THERMAL_ENABLED = True
    config.THERMAL_HOST = "127.0.0.1:%d" % port
    config.THERMAL_TIMEOUT_SECS = 2
    config.THERMAL_DEFAULT_THRESHOLD = 65
    config.THERMAL_MIN_THRESHOLD = -20
    config.THERMAL_MAX_THRESHOLD = 400
    config.THERMAL_SWITCH_RANGE = True
    failures = 0

    # 1) 全屏最高温，超过阈值
    print("[1] 全屏最高温超过阈值")
    STATE.update({"range": 0, "puts": [], "omit_fullscreen": False})
    r = thermal.measure({"threshold": 65, "planId": "TK-1", "pointIndex": 0, "pointName": "P1"})
    failures += not check("返回 ok", r.get("ok") is True, r)
    failures += not check("读数取全屏最高温", r.get("temperature") == 72.5, r)
    failures += not check("判定超阈值", r.get("over") is True, r)
    failures += not check("区域名 = 全屏最高温", r.get("regionName") == "全屏最高温", r)
    failures += not check("阈值原样回传", r.get("threshold") == 65, r)
    failures += not check("低量程不需要切", STATE["puts"] == [], STATE["puts"])
    failures += not check("带上全部区域", len(r.get("zones") or []) == 2, r)

    # 2) 阈值超过 150℃ 自动切高量程（且保留伪彩色）
    print("[2] 阈值超过低量程上限 → 切高量程")
    STATE.update({"range": 0, "puts": []})
    r = thermal.measure({"threshold": 300})
    failures += not check("切了 range=1", STATE["range"] == 1, STATE)
    failures += not check("PUT 带 paletteMode", STATE["puts"][0]["body"].get("paletteMode") == 0,
                          STATE["puts"])
    failures += not check("72.5℃ < 300℃ 不算超", r.get("over") is False, r)
    STATE["range"] = 0

    # 3) 指定测温区域
    print("[3] 指定测温区域")
    STATE.update({"puts": []})
    r = thermal.measure({"threshold": 80, "region": 1})
    failures += not check("取区域 2 的温度", r.get("temperature") == 88.6, r)
    failures += not check("区域 2 超 80℃", r.get("over") is True, r)
    failures += not check("区域名回落为「区域 2」", r.get("regionName") == "区域 2", r)

    # 4) 模组上没有这个区域：明确报错，不瞎读全屏
    print("[4] 区域不存在")
    r = thermal.measure({"threshold": 65, "region": 5})
    failures += not check("返回 ok=false", r.get("ok") is False, r)
    failures += not check("原因写明区域", "第 6 个测温区域" in (r.get("error") or ""), r)

    # 5) 阈值夹到板端允许范围（-20 ~ 400）
    print("[5] 阈值夹取")
    r = thermal.measure({"threshold": 999})
    failures += not check("上夹到 400", r.get("threshold") == 400, r)
    r = thermal.measure({"threshold": -100})
    failures += not check("下夹到 -20", r.get("threshold") == -20, r)
    r = thermal.measure({})
    failures += not check("缺省用板端默认值", r.get("threshold") == 65, r)

    # 6) 模组没回全屏最高温：报错而不是当成 0℃
    print("[6] 读数缺 fullscreen_max")
    STATE["omit_fullscreen"] = True
    r = thermal.measure({"threshold": 65})
    failures += not check("返回 ok=false", r.get("ok") is False, r)
    failures += not check("原因写明 fullscreen_max", "fullscreen_max" in (r.get("error") or ""), r)
    STATE["omit_fullscreen"] = False

    # 7) 模组不在线：只回错误，不抛异常
    print("[7] 模组不在线")
    config.THERMAL_HOST = "127.0.0.1:1"
    r = thermal.measure({"threshold": 65})
    failures += not check("返回 ok=false", r.get("ok") is False, r)
    failures += not check("错误里有可读原因", bool(r.get("error")), r)
    config.THERMAL_HOST = "127.0.0.1:%d" % port

    # 8) 现场另一种固件：`full_temp.max` + `zones[{id,max,min}]`（192.168.234.201）
    print("[8] 现场固件口径（full_temp / zones[id,max,min]）")
    STATE.update({"modern": True, "puts": [], "range": 0})
    r = thermal.measure({"threshold": 10})
    failures += not check("返回 ok", r.get("ok") is True, r)
    failures += not check("全屏最高温来自 full_temp.max", r.get("temperature") == 16.6, r)
    failures += not check("10℃ 阈值判定超阈值", r.get("over") is True, r)
    r = thermal.measure({"threshold": 10, "region": 0})
    failures += not check("区域 1（id=1）取到 16.3", r.get("temperature") == 16.3, r)
    failures += not check("区域 1 名字", r.get("regionName") == "区域 1", r)
    zones = r.get("zones") or []
    failures += not check("区域里带最高/最低温",
                          bool(zones) and zones[0].get("temperature") == 16.3
                          and zones[0].get("minTemperature") == 7.0, r)
    r = thermal.measure({"threshold": 10, "region": 1})
    failures += not check("没有的区域仍然报错", r.get("ok") is False and "第 2 个测温区域" in (r.get("error") or ""), r)
    STATE["modern"] = False

    # 9) 状态接口
    print("[9] 状态")
    status = thermal.status()
    failures += not check("带开关与地址", status.get("enabled") is True and "127.0.0.1" in status.get("host", ""), status)
    failures += not check("带默认阈值", status.get("default_threshold") == 65, status)
    failures += not check("带最近一次读数", bool((status.get("last") or {}).get("at")), status)

    server.shutdown()
    print("")
    if failures:
        print("FAILED: %d 项未通过" % failures)
        return 1
    print("全部通过")
    return 0


if __name__ == "__main__":
    sys.exit(main())
