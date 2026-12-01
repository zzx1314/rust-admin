"""航点红外测温（板端调热成像模组，客户端触发）

路线动作「红外测温」→ 设备客户端在到点那一帧调本机：

```text
POST /api/thermal/measure  {threshold, region?, planId?, pointIndex?, pointName?}
GET  /api/thermal/status   运行态（开关 / 模组地址 / 量程 / 最近一次读数）
```

模组那侧的接口来自 `business/docs/热成像文档.txt`：

- `GET /setting/thermal` → `{paletteMode, range}`，`range` 0 = -20~150℃、1 = 0~400℃；
- `PUT /setting/thermal` → 切伪彩色 / 量程（阈值超过 150℃ 时自动切高量程）；
- `GET /setting/zoneTempInfo` → 全屏最高/最低温 + 各测温区域的温度。
- `GET /setting/objectTemperature` → 各测温区域的配置（本模块只读来判断区域存不存在）。

三条约定（改这块先看）：

1. **测温失败绝不影响巡检**：模组没上电 / 网线没插 / 老固件没有接口，都只回
   `ok=false + error`，客户端打一行日志，任务照跑。
2. **到点是同步测量的**：模组一次 HTTP 往返几十毫秒，客户端等它（不像开灯那样
   spawn）——狗可能马上就走，晚一步量到的是下一段路。超时由
   `THERMAL_TIMEOUT_SECS` 兜底，最长 3s。
3. **只报读数、不报警**：告警阈值由平台/客户端判定（路线动作 `thermalThreshold`），
   板端只回 `temperature` / `threshold` / `over`，落库与推群在业务平台。

注意：模组是**独立设备**（默认 `192.168.2.254`），不是背包相机。红外相机
`dog-ipcam` 只出画面，读不到温度；要温度只能走这里。
"""
import json
import threading
import time
import urllib.error
import urllib.request

import config

# 低量程上限（`range=0` 是 -20~150℃）；阈值比它高就必须切到高量程
LOW_RANGE_MAX = 150.0

_LOCK = threading.RLock()
_LAST = {
    "at": None,
    "temperature": None,
    "threshold": None,
    "over": None,
    "region": None,
    "regionName": None,
    "error": "",
}
# 模组当前量程（0 / 1），读不到时为 None。切过之后记住，省得每次 GET
_RANGE = {"value": None}


def _log(msg):
    print("[thermal] %s" % msg, flush=True)


def _float(value, default=None):
    try:
        number = float(value)
    except (TypeError, ValueError):
        return default
    return number


def _now():
    return time.strftime("%Y-%m-%d %H:%M:%S", time.localtime())


def base_url():
    host = str(getattr(config, "THERMAL_HOST", "") or "").strip()
    if not host:
        return ""
    if not host.startswith(("http://", "https://")):
        host = "http://" + host
    return host.rstrip("/")


def _request(path, method="GET", payload=None, timeout=None):
    """调模组 HTTP 接口，返回解析后的 JSON（空响应回 `{}`）。"""
    base = base_url()
    if not base:
        raise RuntimeError("没有配置热成像模组地址（THERMAL_HOST）")
    data = None
    headers = {}
    if payload is not None:
        data = json.dumps(payload).encode("utf-8")
        headers["Content-Type"] = "application/json"
    request = urllib.request.Request(base + path, data=data, headers=headers, method=method)
    wait = timeout if timeout is not None else config.THERMAL_TIMEOUT_SECS
    try:
        with urllib.request.urlopen(request, timeout=wait) as response:
            raw = response.read()
    except urllib.error.HTTPError as error:
        raise RuntimeError("%s %s 返回 HTTP %s" % (method, path, error.code))
    except urllib.error.URLError as error:
        raise RuntimeError("连不上热成像模组 %s（%s）" % (base, error.reason))
    except TimeoutError:
        raise RuntimeError("热成像模组 %s 超时（%ss）" % (path, wait))
    if not raw:
        return {}
    try:
        return json.loads(raw.decode("utf-8", "replace"))
    except ValueError:
        raise RuntimeError("热成像 %s 返回不是 JSON: %r" % (path, raw[:120]))


def _clamp_threshold(value):
    low = float(config.THERMAL_MIN_THRESHOLD)
    high = float(config.THERMAL_MAX_THRESHOLD)
    number = _float(value, None)
    if number is None or number != number:  # NaN
        number = float(config.THERMAL_DEFAULT_THRESHOLD)
    return min(high, max(low, round(number, 1)))


def _parse_region(value):
    """`region`：空 / <0 = 全屏最高温；0~9 = 模组上第 N 个测温区域。"""
    if value is None or value == "":
        return None
    number = _float(value, None)
    if number is None:
        return None
    index = int(number)
    return index if index >= 0 else None


def _zone_node(node, index):
    """把 `{temp, x, y}` / 裸数字 / `{temperature:…}` 统一成读数。"""
    if isinstance(node, (int, float)):
        return {"temp": float(node), "x": None, "y": None}
    if not isinstance(node, dict):
        return None
    temp = _float(node.get("temp"), None)
    if temp is None:
        temp = _float(node.get("temperature"), None)
    if temp is None:
        temp = _float(node.get("temperatureMax"), None)
    if temp is None:
        return None
    return {
        "index": index,
        "temp": temp,
        "x": _float(node.get("x"), None),
        "y": _float(node.get("y"), None),
        "name": str(node.get("name") or "").strip(),
    }


def _pick(reading, region):
    """从 `zoneTempInfo` 里挑出这次要判定的读数。

    返回 `{temperature, region, regionName, point, zones}`；region 不为空时，
    模组上必须真有那个区域（区域是在模组自己的页面上配的，平台改不了它）。
    """
    if not isinstance(reading, dict):
        raise RuntimeError("热成像读数格式不对（不是对象）")
    full = reading.get("fullscreen_max")
    if full is None:
        full = reading.get("fullscreenMax")
    if full is None:
        full = reading.get("fullscreen_temp")
    zones_raw = reading.get("zones")
    zones = []
    if isinstance(zones_raw, list):
        for index, node in enumerate(zones_raw):
            parsed = _zone_node(node, index)
            if parsed is not None:
                zones.append(parsed)
    full_node = _zone_node(full, None) if full is not None else None
    if region is None:
        if full_node is None:
            raise RuntimeError("热成像没回全屏最高温（fullscreen_max）")
        return {
            "temperature": full_node["temp"],
            "region": None,
            "regionName": "全屏最高温",
            "point": {"x": full_node.get("x"), "y": full_node.get("y")},
            "zones": zones,
            "fullscreenMax": full_node["temp"],
        }
    if region >= len(zones):
        raise RuntimeError(
            "热成像上没有第 %d 个测温区域（当前共 %d 个，先在模组页面上配好区域）"
            % (region + 1, len(zones))
        )
    picked = zones[region]
    return {
        "temperature": picked["temp"],
        "region": region,
        "regionName": picked.get("name") or ("区域 %d" % (region + 1)),
        "point": {"x": picked.get("x"), "y": picked.get("y")},
        "zones": zones,
        "fullscreenMax": (full_node or {}).get("temp"),
    }


def _ensure_range(threshold):
    """阈值超过低量程上限时把模组切到高量程（0~400℃）。返回当前量程。"""
    info = {}
    try:
        info = _request("/setting/thermal")
    except RuntimeError as error:
        # 读不到量程不致命：继续测温，读出来的值是否可信由现场判断
        _log("读取热成像量程失败（继续测温）: %s" % error)
    current = None
    if isinstance(info, dict):
        current = _float(info.get("range"), None)
        if current is not None:
            current = int(current)
            _RANGE["value"] = current
    if not config.THERMAL_SWITCH_RANGE:
        return _RANGE["value"]
    if threshold <= LOW_RANGE_MAX or current == 1:
        return _RANGE["value"]
    body = {"range": 1}
    if isinstance(info, dict) and info.get("paletteMode") is not None:
        body["paletteMode"] = info.get("paletteMode")
    try:
        _request("/setting/thermal", method="PUT", payload=body)
        _RANGE["value"] = 1
        _log("告警阈值 %.1f℃ 超过低量程上限 %.0f℃，已把热成像切到高量程（0~400℃）"
             % (threshold, LOW_RANGE_MAX))
    except RuntimeError as error:
        _log("切换热成像量程失败（阈值 %.1f℃ 可能读不到）: %s" % (threshold, error))
    return _RANGE["value"]


def measure(body):
    """到点测温 → `{ok, temperature, threshold, over, ...}`。

    `body`: `{threshold, region, planId, pointIndex, pointName}`；
    `threshold` 是路线动作里的 `thermalThreshold`（℃），`region` 空 = 全屏最高温。
    """
    if not config.THERMAL_ENABLED:
        return {"ok": False, "error": "板端未启用红外测温（THERMAL_ENABLED=0）"}
    threshold = _clamp_threshold(body.get("threshold"))
    region = _parse_region(body.get("region"))
    started = time.time()
    with _LOCK:
        try:
            measure_range = _ensure_range(threshold)
            reading = _request("/setting/zoneTempInfo")
            picked = _pick(reading, region)
        except RuntimeError as error:
            message = str(error)
            _LAST.update({
                "at": _now(),
                "temperature": None,
                "threshold": threshold,
                "over": None,
                "region": region,
                "regionName": None,
                "error": message,
            })
            _log("航点测温失败：%s（巡检继续）" % message)
            return {
                "ok": False,
                "threshold": threshold,
                "region": region,
                "seconds": round(time.time() - started, 2),
                "error": message,
            }
        temperature = round(float(picked["temperature"]), 1)
        over = temperature >= threshold
        message = "航点 %s 红外测温 %s %.1f℃（阈值 %.1f℃）%s" % (
            body.get("pointName") or body.get("pointIndex", "-"),
            picked.get("regionName") or "全屏最高温",
            temperature,
            threshold,
            "超阈值" if over else "正常",
        )
        _LAST.update({
            "at": _now(),
            "temperature": temperature,
            "threshold": threshold,
            "over": over,
            "region": region,
            "regionName": picked.get("regionName"),
            "error": "",
        })
        _log("%s（%.2fs）" % (message, time.time() - started))
        return {
            "ok": True,
            "planId": str(body.get("planId") or ""),
            "pointIndex": body.get("pointIndex"),
            "pointName": str(body.get("pointName") or ""),
            "temperature": temperature,
            "threshold": threshold,
            "over": over,
            "region": region,
            "regionName": picked.get("regionName"),
            "point": picked.get("point"),
            "fullscreenMax": round(picked["fullscreenMax"], 1)
            if picked.get("fullscreenMax") is not None
            else None,
            "zones": [
                {
                    "index": zone["index"],
                    "name": zone.get("name") or "",
                    "temperature": round(zone["temp"], 1),
                    "x": zone.get("x"),
                    "y": zone.get("y"),
                }
                for zone in picked.get("zones") or []
            ],
            "range": measure_range,
            "seconds": round(time.time() - started, 2),
            "measuredAt": _LAST["at"],
            "message": message,
            "error": "",
        }


def status():
    return {
        "enabled": bool(config.THERMAL_ENABLED),
        "host": base_url(),
        "range": _RANGE["value"],
        "low_range_max": LOW_RANGE_MAX,
        "default_threshold": config.THERMAL_DEFAULT_THRESHOLD,
        "min_threshold": config.THERMAL_MIN_THRESHOLD,
        "max_threshold": config.THERMAL_MAX_THRESHOLD,
        "timeout_secs": config.THERMAL_TIMEOUT_SECS,
        "switch_range": bool(config.THERMAL_SWITCH_RANGE),
        "last": dict(_LAST),
    }
