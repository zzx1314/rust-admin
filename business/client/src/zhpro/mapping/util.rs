//! 目录名 / 定位状态码这类纯映射。

/// 默认地图根目录（L2 为 `/userdata/alg_data/map`，M1 为 `/ota/alg_data/map`）：
/// 4013 未返回 `map_dir_prefix` 时的兜底值。
/// 地图名（目录名）与业务侧地图版本的映射约定
///
/// 智航侧只认目录名，业务侧使用 `MAP-ZJ-01@v2.1` 形式的版本号。
/// 这里把两边做一层可逆映射：去掉 `@`/空格等不宜做目录名的字符，保留下划线。
pub fn to_map_dir_name(business_map_id: &str) -> String {
    business_map_id
        .chars()
        .map(|c| match c {
            '@' | '/' | '\\' | ' ' => '_',
            other => other,
        })
        .collect()
}

/// 载图定位前置检查：从 5009 心跳里读到的定位状态码给出可读描述。
///
/// 定位状态枚举（§2.6.7）：0 Idle / 1 Standby / 100 Locating / 120 MapLoading /
/// 121 Relocating / 122 Lost / 203 Error / 210 Fail / 255 Unknown。
pub fn describe_loc_status(status: i64) -> &'static str {
    match status {
        0 => "空闲（未载图）",
        1 => "就绪（可加载地图）",
        100 => "定位正常",
        120 => "加载地图中",
        121 => "重定位中",
        122 => "定位丢失",
        203 => "定位异常",
        210 => "定位失败",
        _ => "未知（尚未收到定位状态）",
    }
}

/// 候选目录名/路径 → 目录名（4013 `path` 的最后一段）
///
/// 服务端可能给 `mapDir`（目录名）也可能给 `mapPath`（绝对路径），两者都归一成目录名。
pub fn candidate_dir_name(candidate: &str) -> Option<String> {
    let name = candidate
        .trim()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// 地图目录：`<map_root>/history_map/<map_dir>`
///
/// 与 `route::FlightPlan::resolve_map_path` 的推导一致，供「重新定位」这类
/// 只有 mapId、没有路线载荷的场景复用。
pub fn default_map_path(map_root: &str, map_id: &str) -> String {
    format!(
        "{}/history_map/{}",
        map_root.trim_end_matches('/'),
        to_map_dir_name(map_id)
    )
}

/// 定位已收敛：可以直接起步
pub fn loc_status_ready(status: i64) -> bool {
    status == 100
}

/// 定位节点活着但**还没载图**：`0 Idle` / `1 Standby（可加载地图）`
///
/// 刚重启完的 `localization` 就报这两个值，是「可以发 `4030`」的信号。
pub fn loc_status_idle(status: i64) -> bool {
    matches!(status, 0 | 1)
}

/// 本体**正在载图 / 重定位**：`120 加载地图中` / `121 重定位中`
///
/// 这是「已经有一份地图在进内存」的**权威信号**（比我们自己的登记还准）：
/// `robot-launch` 重启定位节点后，节点自己会按 `prior_pose` 再载一遍图，那一次
/// 我们根本没发过 `4030`。这时候任何一方再发一条，本体就同时载两份——
/// 现场 5.9 GB 的图这么来两下就把 16 GB 的算法机打进 OOM。
pub fn loc_status_loading(status: i64) -> bool {
    matches!(status, 120 | 121)
}
