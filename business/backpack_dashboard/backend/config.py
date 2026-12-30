"""板端采集背包 Dashboard - 全局配置

所有可调整项都通过环境变量暴露，部署时按需覆盖即可。
"""
import os

# ---- 网络 ----
# 背包核心板在离线直连场景下的固定 IP（见 yd_test_v4.0.sh: test_network_interfaces）
BOARD_IP = os.getenv("BOARD_IP", "192.168.234.200")
AGENT_PORT = int(os.getenv("AGENT_PORT", "8000"))      # Agent(Win 侧浏览器访问)
RTSP_PORT = int(os.getenv("RTSP_PORT", "8554"))        # mediamtx RTSP
WEBRTC_PORT = int(os.getenv("WEBRTC_PORT", "8889"))     # mediamtx WebRTC 信令

# 浏览器通过该地址连接 mediamtx 的 WebRTC 信令（默认即板端 IP）
MEDIAMTX_WEBRTC_HOST = os.getenv("MEDIAMTX_WEBRTC_HOST", BOARD_IP)
MEDIAMTX_WEBRTC_PORT = WEBRTC_PORT

# ---- 摄像头（需求：usbcam0-3 = 左前/右前/右后/左后） ----
# 脚本 test_camera_init 通过 camera-init.service 把 usbcam0-3 软链到 video10-13
CAMERAS = {
    "cam0": {"device": "/dev/usbcam0", "title": "左前", "stream": "cam0"},
    "cam1": {"device": "/dev/usbcam1", "title": "右前", "stream": "cam1"},
    "cam2": {"device": "/dev/usbcam2", "title": "右后", "stream": "cam2"},
    "cam3": {"device": "/dev/usbcam3", "title": "左后", "stream": "cam3"},
    # 机器狗前置：3588 的现成 RTSP 由 relay.py 归一化后推到本机 dogcam path。
    # 这里只登记「一路」，没有 device，也绝不放源 URL（含账号密码）——
    # /api/cameras 会原样返回 CAMERAS，放进来就等于把凭据发给浏览器。
    "dogcam": {"title": "机器狗前置", "stream": "dogcam",
               "source": "external-rtsp-relay"},
}

# 红外网络摄像头（已是 mediamtx 上的 RTSP 源，yd_test_v4.0.sh: test_infrared_camera）
INFRARED_RTSP = "rtsp://192.168.234.200:8554/dog-ipcam"
INFRARED_STREAM = "dog-ipcam"

# ---- 机器狗前置 RTSP（dogcam）----
# 源 URL 含账号密码，只从环境变量或板端本地文件读取，不进版本库、不进接口/日志。
# 优先级：环境变量 DOG_RTSP_URL > 本目录 dog_rtsp_url 文件。
# 两者都没有时 relay 不启动，四路与红外完全不受影响；此时 /api/relay/status
# 返回 enabled=false，页面会自动收起第 6 张卡与 AI 摄像头里的「机器狗前置」。
# 注意：已配置过源地址但机器狗没连时 enabled 仍为 true，卡片与勾选项会保留。
DOG_RTSP_URL = os.getenv("DOG_RTSP_URL", "").strip()
DOG_RTSP_URL_FILE = os.getenv(
    "DOG_RTSP_URL_FILE",
    os.path.join(os.path.dirname(os.path.abspath(__file__)), "dog_rtsp_url"),
)
DOG_RELAY_ENABLED = os.getenv("DOG_RELAY_ENABLED", "1") == "1"
# 720p30 档 relay 推流的目标 path（1080p60 档由 mediamtx 直拉 dogcam，不经 relay）
DOG_RELAY_STREAM = os.getenv("DOG_RELAY_STREAM", "dogcam720")
# 前置分辨率档位状态文件：运行时由接口读写，内容为 "1080p60" / "720p30"
# 不存在时默认按当前部署（方案 A 直拉）取 1080p60。
DOG_PROFILE_FILE = os.getenv(
    "DOG_PROFILE_FILE",
    os.path.join(os.path.dirname(os.path.abspath(__file__)), "dogcam_profile"),
)
DOG_PROFILES = ("1080p60", "720p30")

# ---- 摄像头 2P 端子硬件触发（干接点短接 / 电平型，待现场实测确认） ----
# 详见 DEVELOPER_GUIDE.md 第 13 章；测试工具 backend/tools/gpio_short_trigger.py
# 默认 -1 = 未启用；测试期可临时设为 46。
# ⚠️ 不可与 FILL_LIGHT_GPIO 同号：补光灯『关灯』会把该脚设为 out+0（持续拉低），
#    对短接型端子等于一直触发。两者要同时存在，必须用不同的脚。
CAM_TRIGGER_GPIO = int(os.getenv("CAM_TRIGGER_GPIO", "-1"))

# ---- 视频采集/编码参数 ----
# 实测 v4l2-ctl --list-formats-ext 显示摄像头原生输出 MJPG，
# 但 WebRTC 需要 H264，因此 ffmpeg 读取 MJPG 后用 H264 硬/软编码再推 RTSP。
CAPTURE_WIDTH = int(os.getenv("CAPTURE_WIDTH", "1280"))
CAPTURE_HEIGHT = int(os.getenv("CAPTURE_HEIGHT", "720"))
CAPTURE_FPS = int(os.getenv("CAPTURE_FPS", "30"))
CAPTURE_PIXFMT = os.getenv("CAPTURE_PIXFMT", "mjpeg")  # 摄像头枚举出的原生格式 MJPG
# H264 编码器：优先 RK3588 硬编 h264_rkmpp，缺失时回退 libx264
H264_ENCODER = os.getenv("H264_ENCODER", "h264_rkmpp")
H264_BITRATE = os.getenv("H264_BITRATE", "2000k")

# 输出帧率。**降帧率只动这里，不要动 CAPTURE_FPS**：现场四路 USB 相机
# （v4l2-ctl --list-formats-ext 实测）MJPG 只报 30.000fps 的**离散**帧间隔，
# 把 `-framerate` 设成 15 会让 v4l2 直接 EINVAL，四路全黑。
# 采集保持 30，编码前用 fps 滤镜丢帧；平台中继（relay）本来就只要 15fps，
# 多出来的帧在板端是白解、白编、白占 MPP。0 = 不转换，沿用 CAPTURE_FPS。
CAPTURE_OUT_FPS = int(os.getenv("CAPTURE_OUT_FPS", "0"))
# 对外（推给 mediamtx）的帧率：relay.py 的 dogcam720 重编码用它
CAPTURE_NOUT_FPS = CAPTURE_OUT_FPS or CAPTURE_FPS
# 四路推流的关键帧间隔（帧）。**默认 = 输出帧率 = 1s**，0 / 负数也按 1s 算。
# 为什么必须是 1s：录像（record.py）是 `-c copy`，ffmpeg 默认丢掉首个关键帧之前的
# 包（`-copyinkf` 关着），所以每个 mp4 的第一帧都是**那一路自己的下一帧 I 帧**。GOP 一
# 大，同一时刻起的多路「内容起点」就各差一个 GOP（现场 2026-11-26：前置 ~2s 出画面、
# 左前 / 右前要等 8~13s，两路内容差 ~10s），而且 `-t seconds` 的窗口还会被等关键帧
# 吃掉一截（配 15s 只录到 7.8s）。1s → 多路起点差 / 时长差都 ≤1s。
# 顺带：WHEP 实时视频、AI 抽帧起播也变快（以前要等最多一个 GOP 才出画面）。
# 代价只是每秒一个 IDR（relay.py 的 dogcam720 一直是 1s 一个关键帧，现在也跟着这个值）。
CAPTURE_GOP = int(os.getenv("CAPTURE_GOP", "0")) or CAPTURE_NOUT_FPS
if CAPTURE_GOP < 1:
    CAPTURE_GOP = CAPTURE_NOUT_FPS

# ---- 硬件路径（沿用 yd_test_v4.0.sh 的取值） ----
SHT4X_APP = os.getenv("SHT4X_APP", "/opt/xjpt/wenshidu/sht4x_app")   # 温湿度
MODEM_DEV = os.getenv("MODEM_DEV", "/dev/ttyUSB2")               # 4G(Quectel) AT 口
LOCATION_INTERVAL = int(os.getenv("LOCATION_INTERVAL", "60"))     # 定位采集周期(秒)
WIFI_IFACE = os.getenv("WIFI_IFACE", "")                          # 空=自动探测
FILL_LIGHT_GPIO = int(os.getenv("FILL_LIGHT_GPIO", "46"))         # 补光灯 GPIO（设为 -1 可禁用，例如该脚临时改作摄像头触发用）
# ---- LED 灯带：**开关走 systemd unit**（`systemctl start/stop`）----
# 板端 `alarmlight.service` = `/opt/xjpt/led/alarmlight`（72 颗灯珠红蓝 100ms 爆闪）。
# 为什么不直接 Popen 厂商程序：它们要收到 SIGINT 才会在退出前把灯珠写成全 0 + reset，
# 老逻辑按进程组发 SIGTERM 是默认终止 → 进程没了、**灯珠停在最后一帧一直亮着**；
# 而且 Agent 重启不会带走 Popen 出来的子进程，孤儿进程会继续抢 SPI。详见 control.py。
LED_SERVICE = os.getenv("LED_SERVICE", "alarmlight")      # 灯带的 systemd unit 名
# auto（有 unit 就走 systemd，没有就退回直接跑二进制）| systemd | proc
LED_CONTROL = os.getenv("LED_CONTROL", "auto")
LED_TEST_BIN = os.getenv("LED_TEST_BIN", "/opt/xjpt/led/test_rgbrun")  # 兜底：没有 unit 时直接跑
SSD_DEV = os.getenv("SSD_DEV", "/dev/nvme0n1")                    # SSD 设备

# ---- 计划灯光（航点动作「开补光灯 / 开 LED」+ 计划「仅夜间自动开灯」）----
# 夜间时间窗：**板端本地时间**，允许跨零点（18:00-06:00）。起点 == 终点 = 关闭夜间
# 判定（等于「白天也开」），用来临时把「仅夜间」退化成「到点就开」。
# 为什么在板端判：平台/客户端与板子可能不同网段、不同时区，灯亮了却不知道为
# 什么亮最难查；板端时钟 + 板端时间窗是唯一真源（`control.is_night`）。
LIGHT_NIGHT_START = os.getenv("LIGHT_NIGHT_START", "18:00")
LIGHT_NIGHT_END = os.getenv("LIGHT_NIGHT_END", "06:00")
# 计划点亮的灯最多亮这么久（秒）后自动关：客户端掉线 / 任务被强杀 / 断电重启时
# 灯会一直亮着（补光灯 + LED 一直耗电，4G 背包扛不住）。手动按钮开的灯不受此限。
# 取值要大于单点最长停留（路线停留上限 300s）并留出余量。
LIGHT_MAX_ON_SECS = int(os.getenv("LIGHT_MAX_ON_SECS", "900"))
LINGS_PLAY_WAV = os.getenv("LINGS_PLAY_WAV", "/opt/xjpt/lingsi/call.wav")  # 聆思播放测试音
LINGS_CMD_FIFO = os.getenv("LINGS_CMD_FIFO", "/tmp/voice_assistant_cmd")  # asr 控制管道
LINGS_STATE_FILE = os.getenv("LINGS_STATE_FILE", "/tmp/lingsi_last_cmd")    # 最近一次命令状态（普通文件，供前端查询）
ASR_SERVICE = os.getenv("ASR_SERVICE", "asr")            # 聆思 asr 服务名
LINGS_TEST_VOLUME = os.getenv("LINGS_TEST_VOLUME", "70")  # 测试时设置音量

# ---- SOS/STOP 按钮（gpio-keys 输入设备，已用 evtest 实测） ----
GPIO_KEYS_NAME = os.getenv("GPIO_KEYS_NAME", "gpio-keys")  # evdev 设备名
# evtest 实测：code 639 = SOS（未知键），code 128 = KEY_STOP = STOP
# 若物理按键与标签相反，交换下面两个环境变量即可
BUTTON_MAP = {
    int(k): v for k, v in {
        os.getenv("SOS_KEYCODE", "639"): "SOS",
        os.getenv("STOP_KEYCODE", "128"): "STOP",
    }.items()
}

# ---- AI 识别（RKNN / YOLOv8 旁路检测）----
# 检测默认关闭：网页点「开始识别」才创建进程/线程，平时不占 NPU，也不影响首屏刷新。
_HERE = os.path.dirname(os.path.abspath(__file__))

# 统一模型根，默认与 start.sh 同树：backpack_dashboard/rknn/models/
DETECT_MODELS_DIR = os.getenv(
    "DETECT_MODELS_DIR",
    os.path.normpath(os.path.join(_HERE, "..", "rknn", "models")),
)
# C++ 常驻推理程序（需在板端 cmake --build build 编译一次）
DETECT_BIN = os.getenv(
    "DETECT_BIN",
    os.path.normpath(os.path.join(_HERE, "..", "rknn", "code", "code",
                                  "build", "yolov8_detector")),
)
# 抓帧临时目录（每路一张最新 JPEG，覆盖写）
DETECT_FRAME_DIR = os.getenv("DETECT_FRAME_DIR", "/tmp/detect_frames")
# 检出事件落盘（JSONL，防丢/取证回溯），默认后端目录，与位置记录文件同处
DETECT_EVENTS_FILE = os.getenv(
    "DETECT_EVENTS_FILE", os.path.join(_HERE, "detect_events.jsonl"))
# RTSP 旁路拉流地址（mediamtx 在本机；不碰 v4l2 设备节点）
DETECT_RTSP_HOST = os.getenv("DETECT_RTSP_HOST", "127.0.0.1")
DETECT_FPS = int(os.getenv("DETECT_FPS", "6"))        # 每秒推理次数（单路独占 NPU）
DETECT_FPS_MAX = int(os.getenv("DETECT_FPS_MAX", "12"))  # 网页可调上限；再高会拖垮 NPU
DETECT_CONF = float(os.getenv("DETECT_CONF", "0.25")) # 默认置信度阈值
DETECT_MAX_BOXES = int(os.getenv("DETECT_MAX_BOXES", "20"))
# 同时识别几个模型（一个航点 / 航段配了几个「AI 识别」）：每个模型一个
# `yolov8_detector --serve` 进程，同一帧同时喂给它们（板端 .236 实测：单次
# 113 ms、两进程并行 183 ms，RSS 90 MB/进程）。NPU 核有限，默认 3 个封顶：
# 再多只会把每路的帧率摊薄，不会更快。
DETECT_MAX_MODELS = int(os.getenv("DETECT_MAX_MODELS", "3"))

# ---- 版本 2.2：检出框的标签文字（中文 + 同类数量）----
# 由 detect.py._emit() 统一生成一次，板端 OSD / SSE / 事件落盘 / 浏览器 SVG
# 回退全部复用同一个 box["text"]，避免四处各算一遍导致数量或语言不一致。
# 例：火焰 3处 0.90（同类数量 = 当前这一帧过滤后实际画出的该类框数，末尾为置信度）
DETECT_SHOW_COUNT = os.getenv("DETECT_SHOW_COUNT", "1") == "1"
DETECT_SHOW_CONF = os.getenv("DETECT_SHOW_CONF", "1") == "1"   # 默认开启：标签末尾追加置信度（0.90）；设 0 关闭
DETECT_LABEL_UNIT = os.getenv("DETECT_LABEL_UNIT", "处")        # 改字后需重跑字库生成脚本

# ---- AI 识别摄像头范围（版本 3：恢复多路分时）----
# 红外 dog-ipcam 不参与 AI。任务下发可指定用其中哪几路；NPU 单模型串行，
# 多路是分时轮询而非真并发：每路实际帧率 ≈ DETECT_FPS / 路数。
#
# ⚠️ `DETECT_CAMS` / `DETECT_DEFAULT_CAM` 只是**板端默认**（请求里不带 `cams` 时用）：
# 航点 / 航段的具体哪几路由路线动作 `aiCameras`（多选）决定，经
# `ai_start` → `client/src/ai_patrol` → `/api/detect/start|config` 的 `cams` 下发，
# 平台**不再**拿 `status.default_cam` 顶上去（那会把操作员在网页上手动切的路改回默认，
# 前置被遮挡时 AI 就一直是黑画面）。没配 `aiCameras` 时平台不下发 `cams`，板端保持现状。
DETECT_ALLOWED_CAMS = ["cam0", "cam1", "cam2", "cam3", "dogcam"]
DETECT_DEFAULT_CAM = os.getenv("DETECT_DEFAULT_CAM", "dogcam")
# 前端是否允许一次选多路（true=复选，false=单选）。保留配置便于回退到演示版单路口径。
DETECT_SINGLE_CAM = os.getenv("DETECT_SINGLE_CAM", "0") == "1"
DETECT_CAMS = [c.strip() for c in
               os.getenv("DETECT_CAMS", DETECT_DEFAULT_CAM).split(",")
               if c.strip()] or [DETECT_DEFAULT_CAM]

# ---- 版本 3：任务化识别（下发 job_id / duration / 连续命中即停 / 存证）----
# 识别时长上限，防止一次任务长时间占住 NPU（秒）
DETECT_JOB_DURATION_MAX = int(os.getenv("DETECT_JOB_DURATION_MAX", "120"))
DETECT_JOB_DURATION_DEFAULT = int(os.getenv("DETECT_JOB_DURATION_DEFAULT", "5"))
# 同一路连续命中多少次即判定"找到目标"并自动结束
DETECT_JOB_HIT_STREAK = int(os.getenv("DETECT_JOB_HIT_STREAK", "3"))
DETECT_JOB_HIT_STREAK_MAX = int(os.getenv("DETECT_JOB_HIT_STREAK_MAX", "10"))
# 任务存证根目录：jobs/<job_id>/<cam>_<job_id>.jpg + result.json
DETECT_JOBS_DIR = os.getenv("DETECT_JOBS_DIR", os.path.join(_HERE, "detect_jobs"))

# ---- 航点任务 AI 识别（计划 id + 检查目标数量）----
# 航点窗口除了「目标类别」还要带一个计划 id：命中时把证据图 + result.json 落到
# jobs/<plan_id>/pt<航点下标>/，并按「检查目标数量」核对本帧检出数量。
# 数量核对取「命中后连续 N 帧里各类别的最大值」：单帧遮挡/运动模糊少框时
# 直接比对会误报告警。1 = 只用命中的那一帧。
DETECT_PLAN_COUNT_SAMPLE = int(os.getenv("DETECT_PLAN_COUNT_SAMPLE", "3"))
# 航段 AI 识别证据策略（与客户端 / 平台同一口径）：只给所选方位（默认画面下方）
# 近距范围内的命中落新证据图，同类别按采集间隔（默认 10s）更新；只影响航段窗口
# （scope=leg）。`DETECT_LEG_NEAR_ZONE` 支持 bottom / top / left / right，缺省 bottom；
# `DETECT_LEG_NEAR_FRACTION` 是所选方位占画面该轴的比例（默认 1/3，允许 5%~95%）。
# 航段目标占比过滤（`legBoxRatioEnabled`，默认关）：开启后只保留画框面积占整帧
# 比例在 [legMinBoxRatio, legMaxBoxRatio] 内的目标（默认 2% ~ 100%）。
DETECT_LEG_MIN_BOX_RATIO = float(os.getenv("DETECT_LEG_MIN_BOX_RATIO", "0.02"))
DETECT_LEG_MAX_BOX_RATIO = float(os.getenv("DETECT_LEG_MAX_BOX_RATIO", "1.0"))
DETECT_LEG_BOX_RATIO_ENABLED = os.getenv("DETECT_LEG_BOX_RATIO_ENABLED", "0") != "0"
DETECT_LEG_NEAR_ZONE = os.getenv("DETECT_LEG_NEAR_ZONE", "bottom")
DETECT_LEG_NEAR_FRACTION = float(os.getenv("DETECT_LEG_NEAR_FRACTION", str(1.0 / 3.0)))
DETECT_LEG_ALERT_INTERVAL = int(os.getenv("DETECT_LEG_ALERT_INTERVAL", "10"))
# ---- 航段数量核对（scope=leg + check_type=count，2026-12 起）----
# 航段不能拿「命中 3 帧」当整段结论：整段持续统计、窗口收口才结算，并录一段
# 「模型判过的帧 + 每帧自己的框」标记视频当证据。
# `DETECT_LEG_COUNT_MODE`：
#   unique（默认）= 整段**不同目标数**（跨帧去重成 track，同一目标多帧只算1个）；
#   max            = 全程「同一帧最多同时看到几个」（每帧严格去重后取最大，不跨帧合并）。
DETECT_LEG_COUNT_MODE = os.getenv("DETECT_LEG_COUNT_MODE", "unique").strip().lower()
# 跨帧 track 关联阀值（unique 模式）：同 label、时间间隔≤max_gap、面积比在
# [0.3, 3.3] 内，且 IoU≥min_iou 或 中心距≤max_dist（归一化 0~1）才归同一个目标。
# 宁严勿宽：不能把并排两个真实目标合成一个（会少算）。
DETECT_LEG_TRACK_MIN_IOU = float(os.getenv("DETECT_LEG_TRACK_MIN_IOU", "0.25"))
DETECT_LEG_TRACK_MAX_DIST = float(os.getenv("DETECT_LEG_TRACK_MAX_DIST", "0.18"))
DETECT_LEG_TRACK_MAX_GAP_SECS = float(os.getenv("DETECT_LEG_TRACK_MAX_GAP_SECS", "8.0"))
# 跨帧关联的稳健性开关（2026-12 起）：
# - 同相机才能关联：不同相机的归一化坐标没有几何意义，跨相机匹配会把两个目标误并；
# - 速度预测：机器狗在走时目标框整体平移，按 track 自身速度外推下一帧位置再比
#   （间隔 ≤ PREDICT_MAX_GAP），避免 IoU/上一帧中心距掉出门限导致同一目标被重复计数；
# - 命中确认 min_hits：只把命中 ≥ N 帧的 track 算进结论（1 = 老行为；本地 3fps 可以设 2
#   压掉单帧误检，代价是只出现 1 帧的真实目标不计）。
DETECT_LEG_TRACK_SAME_CAM = os.getenv("DETECT_LEG_TRACK_SAME_CAM", "1") != "0"
DETECT_LEG_TRACK_VELOCITY = os.getenv("DETECT_LEG_TRACK_VELOCITY", "1") != "0"
DETECT_LEG_TRACK_MIN_HITS = max(1, int(os.getenv("DETECT_LEG_TRACK_MIN_HITS", "1")))
DETECT_LEG_TRACK_MAX_SPEED = float(os.getenv("DETECT_LEG_TRACK_MAX_SPEED", "1.5"))
DETECT_LEG_TRACK_PREDICT_MAX_GAP_SECS = float(
    os.getenv("DETECT_LEG_TRACK_PREDICT_MAX_GAP_SECS", "3.0"))
# 航段 count 的「带框标记视频」："模型判过的帧序列"（每帧就是该帧自己的框，不做实时
# 烧框所以不会延迟错位）；窗口收口后由后台线程拼 mp4，落到 RECORD_DIR/<plan>/leg<n>-ai-*.mp4，
# 沿用现有「回传录像」链路自动上传到平台任务录像。
DETECT_LEG_VIDEO_ENABLED = os.getenv("DETECT_LEG_VIDEO_ENABLED", "1") != "0"
DETECT_LEG_VIDEO_FPS = float(os.getenv("DETECT_LEG_VIDEO_FPS", "1.0"))          # 最多保留多少帧/秒
DETECT_LEG_VIDEO_MAX_FRAMES = max(2, int(os.getenv("DETECT_LEG_VIDEO_MAX_FRAMES", "120")))

# ---- 云端视觉大模型（AI 识别引擎 `engine=cloud`，阿里云 DashScope）----
# 每个「AI 识别」动作 / 实时视频面板可以选推理引擎：`local`（板端 RKNN）或
# `cloud`（云端视觉大模型，做推理验证 / 对比）。云端引擎复用同一个场景的类别目录
# （labels / 中文名），把帧发到 OpenAI 兼容的 chat/completions 接口，返回 boxes 再
# 走同一套 `detect` / `plan_hit` 存证链路；失败只丢云端结果，不影响本地模型与巡检。
#
# API Key 是敏感信息：**不要写进仓库**。优先读环境变量；没配时读下面的文件
# （默认 backend/dashscope_api_key，已 gitignore，权限建议 600）。
DASHSCOPE_API_KEY = os.getenv("DASHSCOPE_API_KEY", "").strip()
DASHSCOPE_API_KEY_FILE = os.getenv(
    "DASHSCOPE_API_KEY_FILE",
    os.path.join(_HERE, "dashscope_api_key"),
)
# 现场工作空间地址（OpenAI 兼容模式）；换地域 / 换工作空间时只改这个变量
DASHSCOPE_API_URL = os.getenv(
    "DASHSCOPE_API_URL",
    "https://ws-4cmeai8wpju5mdsv.cn-beijing.maas.aliyuncs.com/compatible-mode/v1",
).strip().rstrip("/")
DASHSCOPE_MODEL = os.getenv("DASHSCOPE_MODEL", "qwen3.8-omni-flash").strip()
# 可选模型清单（逗号分隔，页面的「云端模型」下拉用它；`DASHSCOPE_MODEL` 是默认）。
# 默认仍是 `qwen3.8-omni-flash`；`deepseek-v4.1-flash-1214` 作为候选（支持图像输入，
# 它是推理模型，需要的输出 token 更多，见 `DASHSCOPE_REASONING_MIN_TOKENS`）。
DASHSCOPE_MODELS = [
    item.strip()
    for item in os.getenv(
        "DASHSCOPE_MODELS",
        "qwen3.8-omni-flash,deepseek-v4.1-flash-1214",
    ).split(",")
    if item.strip()
]
# 单次云端请求超时（秒）：4G 链路慢，但也别把调度线程拖死（云端在独立线程里跑）
# 推理模型（deepseek）思考阶段更久，默认 30s。
DASHSCOPE_TIMEOUT_SECS = float(os.getenv("DASHSCOPE_TIMEOUT_SECS", "45"))
# 两次云端请求的最小间隔（秒）：推理一次要 1~3s，不需要每帧都发；
# 间隔到了把攒下来的多帧一起发（多图输入，见下）。
DASHSCOPE_MIN_INTERVAL_SECS = float(os.getenv("DASHSCOPE_MIN_INTERVAL_SECS", "2.0"))
# 云端多帧批量：一次请求最多带几张图（DashScope 支持一条消息里放多张图片）。
# 3 fps 巡检时攒 1s 的帧（最多 3~4 张）合成一次请求，请求数不变但处理的帧数翻几倍；
# 设 1 = 退回「每路只留最新一帧」。
DASHSCOPE_BATCH_MAX_FRAMES = max(1, int(os.getenv("DASHSCOPE_BATCH_MAX_FRAMES", "4")))
# 云端多帧批量的攒帧窗口（秒）：从这一批第一帧进缓冲开始，攒够窗口（或攒够
# `DASHSCOPE_BATCH_MAX_FRAMES` 张）就发一次请求；设 0 = 有帧就发（不等待攒帧）。
DASHSCOPE_BATCH_WINDOW_SECS = max(0.0, float(os.getenv("DASHSCOPE_BATCH_WINDOW_SECS", "1.0")))
# 云端模型思考模式（DashScope 的 `enable_thinking` 不是 OpenAI 标准字段，直接放在
# 请求体顶层，相当于 OpenAI SDK 的 `extra_body`）。默认关闭：识别只要一段 JSON，
# 思考过程只会多花 token / 拖慢响应；需要时设成 `1`。
DASHSCOPE_ENABLE_THINKING = os.getenv("DASHSCOPE_ENABLE_THINKING", "0") == "1"
# 云端采样温度：识别/计数任务要的是稳定可复现，默认 0（低温减少同一画面结果漂移），
# 需要更发散的描述时可环境变量覆盖。
DASHSCOPE_TEMPERATURE = float(os.getenv("DASHSCOPE_TEMPERATURE", "0"))
# 标签说明长度上限：与前端输入框 / ai_label_memory 的 500 字保持一致
# （以前板端截 160、服务端/客户端也截 160，长判定规则被静默截断）。
DASHSCOPE_LABEL_NOTE_MAX_CHARS = max(
    1, int(os.getenv("DASHSCOPE_LABEL_NOTE_MAX_CHARS", "500")))
# 消防通道占用几何门禁（scene=fire-lane）：只有障碍物（车/电动车/路障等，不含行人与
# 通道区域本身）与消防通道区域 FirelaneArea 重叠 ≥ overlap 才算「占用」；
# 「车停在通道旁边」不再误报。0 = 关闭门禁（退回通用逐框输出）。
DETECT_FIRELANE_GATE = os.getenv("DETECT_FIRELANE_GATE", "1") == "1"
DETECT_FIRELANE_OVERLAP = float(os.getenv("DETECT_FIRELANE_OVERLAP", "0.10"))
# 停车规范类标签（未规范停车 / 违停 / 占道等）的结构化证据门禁（云端 / 混合引擎）：
# 模型每条检出要回 evidence（是否压线/占道/在车位内等事实），板端按保守规则裁决；
#   shadow（默认）= 只写 parking_gate 日志、不丢框（先现场观察误判率）
#   1 / enforce  = 按证据过滤框；0 / off = 关闭门禁
# 背景：2026-12-25 AL-2922 白色 SUV 完整在车位内，因广角侧视角显得倾斜被误判未规范停车。
DETECT_PARKING_GATE = os.getenv("DETECT_PARKING_GATE", "shadow").strip()
# 混合引擎「漏报兜底」（本地连续无检出时隔 N 秒发 1 帧给云端复核）：
# 0（默认）= 关闭，保持「本地没检出就不发云端」的省流量口径；
# 设正数（如 10）= 本地持续没检出时每 N 秒主动送 1 帧给云端查漏，云端检出则采用。
DASHSCOPE_HYBRID_RECALL_INTERVAL_SECS = float(
    os.getenv("DASHSCOPE_HYBRID_RECALL_INTERVAL_SECS", "0"))
# 云端（engine=cloud）数量任务的多帧采样结论口径：
#   median（默认）= 按采样帧计数中位数选「最接近中位计数的一帧」做结论，避免单帧幻觉多框
#   把 found_count 定死；max = 老口径（取检出最多的一帧）。本地 / hybrid 不受影响。
DETECT_CLOUD_COUNT_AGG = os.getenv("DETECT_CLOUD_COUNT_AGG", "median").strip().lower()
# 返回 JSON 的最大 token：判断原因（顶层总结 + 逐框原因）不限制字数，多检出时
# 512 会把 JSON 截断成非法内容，放宽到 1024（仍可用环境变量覆盖）。
DASHSCOPE_MAX_TOKENS = int(os.getenv("DASHSCOPE_MAX_TOKENS", "1536"))
# 推理模型（名称含 deepseek/reason/thinking）的最小输出 token 预算：它先输出
# `reasoning_content` 与正文共用 max_tokens，512 时正文还没开始就 finish_reason=length
# （2026-12 实测 content 为空）；3072 才能把 JSON 输出完整。实际取两者最大值。
DASHSCOPE_REASONING_MIN_TOKENS = int(os.getenv("DASHSCOPE_REASONING_MIN_TOKENS", "3072"))
# 混合引擎（`engine=hybrid`）：先用本地 RKNN 跑，命中但最高置信度低于该阈值时
# 才把帧发云端确认；没检出或本地置信度 >= 该阈值都不请求云端（省流量 / 省延迟）。
DASHSCOPE_HYBRID_HIGH_CONF = float(os.getenv("DASHSCOPE_HYBRID_HIGH_CONF", "0.75"))
# 云端单帧重复框严格去重（同一实例模型输出多个几乎重叠的框时只算一个）：
# 同 label + IoU≥阈值 + 面积比≥ratio 才合并；真实相邻目标（IoU 较低）不会被合并。
DASHSCOPE_DEDUP_IOU = float(os.getenv("DASHSCOPE_DEDUP_IOU", "0.7"))
DASHSCOPE_DEDUP_AREA_RATIO = float(os.getenv("DASHSCOPE_DEDUP_AREA_RATIO", "0.6"))
DASHSCOPE_DEDUP_CENTER_DIST = float(os.getenv("DASHSCOPE_DEDUP_CENTER_DIST", "0.12"))
# 多帧批量「锚帧」：count（数量核对）任务每次请求带上上一批的最后 0~2 帧作 context，
# 让云端模型把同一目标跨批次保持同一 track 编号（不参与计数，只靠 track 保持连续）。
DASHSCOPE_TRACK_ANCHORS = max(0, min(2, int(os.getenv("DASHSCOPE_TRACK_ANCHORS", "1"))))
# 云端识别请求日志：每次请求写一行 JSON（原始回复截断 + 逐帧框/判断原因 + 耗时 + 错误），
# 供现场排查「模型到底回了什么 / 是没检出还是没调通」；按大小轮转，保留一份 `.1` 备份。
# 失败安全：写日志失败绝不影响识别；不会记录 API Key。
DASHSCOPE_LOG_FILE = os.getenv(
    "DASHSCOPE_LOG_FILE",
    os.path.join(os.path.dirname(os.path.abspath(__file__)), "cloud_ai_log.jsonl"),
)
DASHSCOPE_LOG_MAX_BYTES = int(os.getenv("DASHSCOPE_LOG_MAX_BYTES", str(8 * 1024 * 1024)))
DASHSCOPE_LOG_RAW_CHARS = int(os.getenv("DASHSCOPE_LOG_RAW_CHARS", "2000"))

# ---- 航点存证归档目录（中台「同步媒体」从这里取图）----
# 中台「参数配置 → 板端媒体目录」会随 ai_start 下发（`media_dir`）覆盖它；
# 这里只是没收到配置时的兜底。客户端「同步媒体」指令按同一个目录扫描回传，
# 所以两边必须是同一份路径（只在中台配一次，不要各改各的）。
MEDIA_DATA_DIR = os.getenv("MEDIA_DATA_DIR", "/media/media-data/picture")
# 每个航点固定保存几帧（1~10）。中台 `media_frames` 下发时以中台为准：
# 帧数越多，中台「媒体资源」里一次巡检的证据越全，但板端多跑几次画框 + 上传。
DETECT_PLAN_SAVE_FRAMES = max(1, min(10, int(os.getenv("DETECT_PLAN_SAVE_FRAMES", "3"))))

# ---- 航点录像 / 航段全程录像（客户端触发，见 record.py）----
# 巡检路线里的「录像采集」（航点动作）与「全程录像」（行进任务）都由设备客户端
# 在 5009 状态机上起停，Agent 只负责 ffmpeg 落盘。
# 落盘根目录：客户端传完就删；没传走的按 RECORD_RETENTION_HOURS 清掉。
# 默认与 AI 存证同在 /media（SSD），不要指到 eMMC。
RECORD_DIR = os.getenv("RECORD_DIR", "/media/media-data/record")
# 录像源：逻辑摄像头名（默认机器狗前置 dogcam，与 AI 抽帧同一路）。
# 路线动作里可以按航点 / 航段多选（`recordCameras`）：cam0~cam3 录背包四路、
# dog-ipcam 录红外；**没配时才用这个值**。dogcam 会按当前档位自动选 dogcam/dogcam720。
RECORD_SOURCE_CAM = os.getenv("RECORD_SOURCE_CAM", "dogcam")
# 一次最多录几路（多选）：每一路一个 ffmpeg + 一个 mp4，路数越多上行占用越大。
# 超出部分板端只丢多的几路并在回执里说明，不会整条录像失败。
RECORD_MAX_CAMERAS = max(1, int(os.getenv("RECORD_MAX_CAMERAS", "4")))
# 拉流地址走本机 mediamtx（与 detect.py 的旁路一致，不碰 v4l2）
RECORD_RTSP_HOST = os.getenv("RECORD_RTSP_HOST", "127.0.0.1")
# 航点录像默认时长 / 上限（秒）。路线动作里可以按点配（`recordSeconds`）
RECORD_POINT_DEFAULT_SECS = int(os.getenv("RECORD_POINT_DEFAULT_SECS", "15"))
RECORD_POINT_MAX_SECS = int(os.getenv("RECORD_POINT_MAX_SECS", "300"))
# 全程录像切片长度（秒）：一段一个 mp4，客户端逐段回传，弱网断一段只重传一段
RECORD_SEGMENT_SECS = int(os.getenv("RECORD_SEGMENT_SECS", "300"))
# 全程录像的兜底上限（秒）：客户端本该在任务终态发 stop，这里防「客户端被杀」跑飞
RECORD_TASK_MAX_SECS = int(os.getenv("RECORD_TASK_MAX_SECS", "7200"))
# 板端保留多久（小时）：上传成功会立刻删，这只是断电/长期断网的兜底
RECORD_RETENTION_HOURS = int(os.getenv("RECORD_RETENTION_HOURS", "72"))
# 剩余空间低于这个值就不开新录像（写满 SSD 会连 AI 存证一起丢）
RECORD_MIN_FREE_MB = int(os.getenv("RECORD_MIN_FREE_MB", "512"))
# 1 = 重编码（源不是 H264 / 需要统一规格时）；默认只封装（-c copy，不抢 MPP）
RECORD_TRANSCODE = os.getenv("RECORD_TRANSCODE", "0")
# ffmpeg 的 stderr 落这里（追加）：现场「录像没文件 / 起流很快掉」先看它，
# 别只看 `journalctl -u backpack-agent`（那边只有「录像开始/结束」两行）
RECORD_LOG = os.getenv("RECORD_LOG", "/tmp/record_ffmpeg.log")

# ---- 航点拍照（路线动作「可见光拍照」，客户端触发，见 photo.py）----
# 客户端在 5009 到点那一帧调 `/api/photo`，ffmpeg 从本机 mediamtx 抓 1~N 张 JPEG。
# 落盘根目录（SSD，别指 eMMC）；客户端上传成功就删，没传走的按下列小时数清掉。
# 与 AI 存证的 `MEDIA_DATA_DIR` / `detect_jobs` 分开：那边是训练图与告警证据。
PHOTO_DIR = os.getenv("PHOTO_DIR", "/media/media-data/photo")
# 路线动作没配 `photoCamera` 时的默认源（dogcam = 机器狗前置可见光）
PHOTO_SOURCE_CAM = os.getenv("PHOTO_SOURCE_CAM", "dogcam")
# 拉流走本机 mediamtx（与录像 / AI 抽帧一致，不碰 v4l2）
PHOTO_RTSP_HOST = os.getenv("PHOTO_RTSP_HOST", "127.0.0.1")
# 单次最多抓几张（路线动作 `photoFrames` 会被夹到这个上限）
PHOTO_MAX_FRAMES = max(1, min(10, int(os.getenv("PHOTO_MAX_FRAMES", "5"))))
# 多帧时的采样帧率：连着抓 N 帧等于同一张图，按 2fps 拉开（3 张 ≈ 1.5s）
PHOTO_FPS = os.getenv("PHOTO_FPS", "2")
# ffmpeg 的 JPEG 质量（-q:v，2 最好 31 最差；2 下 1080P 约 300~600KB）
PHOTO_QUALITY = os.getenv("PHOTO_QUALITY", "2")
# 抓拍超时（秒）：等的是 RTSP 起流 + 解码首帧，15s 足够；超时就当失败，别拖住 5009
PHOTO_TIMEOUT_SECS = int(os.getenv("PHOTO_TIMEOUT_SECS", "15"))
# 剩余空间低于这个值就不抓（照片不大，但也不能把 SSD 写满）
PHOTO_MIN_FREE_MB = int(os.getenv("PHOTO_MIN_FREE_MB", "128"))
# 没传走的照片保留多久（小时）：客户端上传成功会立刻删
PHOTO_RETENTION_HOURS = int(os.getenv("PHOTO_RETENTION_HOURS", "72"))
# ffmpeg 的 stderr 落这里（追加）：「拍出来是黑的 / 抓不到」先看它
PHOTO_LOG = os.getenv("PHOTO_LOG", "/tmp/photo_ffmpeg.log")

# ---- 航点红外测温（路线动作「红外测温」，客户端触发，见 thermal.py）----
# 热成像模组自带一组 WEB API（见 business/docs/热成像文档.txt），板端经网口
# 直接 HTTP 问它要「区域最高/最低温」。客户端在 5009 到点那一帧调
# `/api/thermal/measure`，把读数与告警阈值比对后上报平台。
# 模组地址：**现场这台热成像模组在狗体网段 `192.168.234.201`**（背包板 eth0 直连，
# `GET /setting/thermal` / `GET /setting/zoneTempInfo` 直接可用）。
# 厂商文档里的示例是 `192.168.2.254`，换模组 / 换网段时用这个变量覆盖。
THERMAL_ENABLED = os.getenv("THERMAL_ENABLED", "1") == "1"
THERMAL_HOST = os.getenv("THERMAL_HOST", "192.168.234.201")
# 单次 HTTP 超时（秒）：测温是到点同步做的，模组没上电时不能把 5009 拖住
THERMAL_TIMEOUT_SECS = float(os.getenv("THERMAL_TIMEOUT_SECS", "3"))
# 默认告警阈值（℃）：路线动作没配 `thermalThreshold` 时用它
THERMAL_DEFAULT_THRESHOLD = float(os.getenv("THERMAL_DEFAULT_THRESHOLD", "65"))
# 阈值允许范围（℃）：文档的测温范围是 -20~150（range=0）/ 0~400（range=1）
THERMAL_MIN_THRESHOLD = float(os.getenv("THERMAL_MIN_THRESHOLD", "-20"))
THERMAL_MAX_THRESHOLD = float(os.getenv("THERMAL_MAX_THRESHOLD", "400"))
# 阈值超过 150℃ 时自动把模组切到高量程（`PUT /setting/thermal {"range":1}`）。
# 低量程量不了高温，不切就会一直读到一个封顶的假值。
THERMAL_SWITCH_RANGE = os.getenv("THERMAL_SWITCH_RANGE", "1") == "1"

# ---- 航点 / 航段语音播报（聆思 TTS，客户端触发，见 speak.py）----
# 巡检路线里的「语音播报」（航点动作 / 行进任务）由设备客户端在 5009 状态机上
# 调 `/api/speak`，Agent 只往聆思命令 FIFO 写 `call 0|1 <内容>`。
# ⚠️ TTS 在云端合成：**必须联网**（Agent 会先 ensure_asr），断网时播报直接跳过。
# 内容受板端固件限制：不能有空格，只认中文汉字 + 中文标点 + 数字。
# 下面两个上限同时也是命令注入的护栏（FIFO 走 shell echo，只白名单放行）；
# 平台路线编辑器按同一份规则校验，Agent 再兜一次（老数据 / 手工调接口）。
SPEAK_MAX_CHARS = int(os.getenv("SPEAK_MAX_CHARS", "30"))   # 中文汉字上限
SPEAK_MAX_LEN = int(os.getenv("SPEAK_MAX_LEN", "40"))       # 总字符上限
# 循环播报的看门狗（秒）：客户端掉线 / 被 kill 时到点自动 `call stop`，
# 不能一直喊。单次播报不看它（按文本长度估时后主动回到 voice）。
SPEAK_MAX_SECS = int(os.getenv("SPEAK_MAX_SECS", "600"))

# 板端本地画框：把框烧进视频再推一条 preview 流，浏览器只播带框视频、不再叠 SVG。
# 设为 0 可随时回退到「浏览器画框」，便于两种方案对照测试。
DETECT_OSD_ENABLED = os.getenv("DETECT_OSD_ENABLED", "1") == "1"
OSD_STREAM = os.getenv("OSD_STREAM", "preview")       # mediamtx 上的带框预览 path
OSD_FIFO = os.getenv("OSD_FIFO", "/tmp/detect_osd.fifo")  # RGBA 画布管道
OSD_LOG = os.getenv("OSD_LOG", "/tmp/detect_osd.log")     # ffmpeg 日志（preview 起不来时先看这里）
OSD_W = int(os.getenv("OSD_W", "640"))                # 画布尺寸，ffmpeg 放大到 1280x720
OSD_H = int(os.getenv("OSD_H", "360"))
OSD_FPS = int(os.getenv("OSD_FPS", "30"))             # 带框「视频」输出帧率（由源流驱动）
# 画布 FIFO 的写入帧率。旧版把它设成和视频一样的 30fps，等于要求纯 Python
# 每 33ms 渲染并写走 640*360*4≈0.9MB；只要渲染/管道写慢半拍，overlay 就会
# 反压主视频输入，帧在 ffmpeg 队列里越积越多，表现就是「AI 那一路慢好几秒」。
# 框本来就只按 DETECT_FPS(默认 6Hz) 更新，画布按 8fps 写、overlay 自动重复
# 上一帧即可；视频仍由主输入保持 30fps，画质与跟手程度不变。
OSD_FIFO_FPS = int(os.getenv("OSD_FIFO_FPS", "8"))
# 低延迟 ffmpeg 参数总开关（默认开）；设 0 回到旧参数，便于 A/B 对照测延时。
OSD_LOW_LATENCY = os.getenv("OSD_LOW_LATENCY", "1") == "1"
OSD_GOP = int(os.getenv("OSD_GOP", "30"))             # preview 关键帧间隔；设 15 可缩短 WHEP 首帧等待
# 启动确认窗口：ffmpeg 要依次完成 RTSP 连接、编码器初始化、打开并读走画布首帧。
# 旧版固定 4s，会把一个只是「慢一点」的 ffmpeg 直接 kill，前端永远看到
# 「preview 4s 内未建立」。RK3576 上实测放宽到 8s 更稳。
OSD_READY_TIMEOUT = float(os.getenv("OSD_READY_TIMEOUT", "8"))

# ---- SN 码 ----
SN_PARTITION = os.getenv("SN_PARTITION", "/dev/mmcblk0p5")  # 脚本 test_sn_code 取值分区
