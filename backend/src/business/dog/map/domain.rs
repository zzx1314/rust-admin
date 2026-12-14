use crate::business::dog::map::entity::ActiveModel as MapActiveModel;
use crate::business::dog::map::entity::Model as MapModel;
use crate::business::dog::map::marker_entity::Model as MarkerModel;
use crate::common::error::AppError;
use crate::common::util::format_datetime;
use chrono::{DateTime, Utc};
use sea_orm::ActiveValue;
use serde::{Deserialize, Serialize};

pub type DogMap = MapModel;

/// 地图版本状态：草稿 → 部分标定 / 已发布 → 已归档。
pub const MAP_STATUS_DRAFT: &str = "草稿";
pub const MAP_STATUS_PUBLISHED: &str = "已发布";
pub const MAP_STATUS_PARTIAL: &str = "部分标定";
pub const MAP_STATUS_ARCHIVED: &str = "已归档";

/// 未指定基线版本时的默认值（机器人回传 / 手工上传都不传版本）。
///
/// 以前这里的处理是「空就存 NULL」，结果地图列表的「基线版本」列一直是空的，
/// 而编辑弹窗又把 NULL 显示成 `v1.0`，看起来像数据丢了。版本是基线的一部分，
/// 落库时就该有值，派生新版本（v1.0 → v1.1）也才有起点。
pub const DEFAULT_MAP_VERSION: &str = "v1.0";

pub fn is_publishable_map_status(status: &str) -> bool {
    matches!(status, MAP_STATUS_PUBLISHED | MAP_STATUS_PARTIAL)
}

pub fn is_valid_map_status(status: &str) -> bool {
    matches!(
        status,
        MAP_STATUS_DRAFT | MAP_STATUS_PUBLISHED | MAP_STATUS_PARTIAL | MAP_STATUS_ARCHIVED
    )
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct CreateMapRequest {
    pub map_name: String,
    pub map_type: Option<String>,
    /// 归属园区编码（业务库 `parks.park_code`）
    pub park_code: Option<String>,
    /// 归属园区名称（冗余展示）
    pub park_name: Option<String>,
    /// 上报该地图的设备编号（业务平台 `devices.device_id`）
    pub device_code: Option<String>,
    pub map_data: Option<String>,
    pub file_name: Option<String>,
    pub file_path: Option<String>,
    pub file_format: Option<String>,
    pub file_size: Option<i64>,
    pub remarks: Option<String>,
    pub map_version: Option<String>,
    pub frame_id: Option<String>,
    pub crs: Option<String>,
    pub map_origin: Option<String>,
    pub resolution: Option<String>,
    pub floors: Option<String>,
    pub road_count: Option<i32>,
    pub nogo_count: Option<i32>,
    pub map_status: Option<String>,
    pub map_hash: Option<String>,
    pub map_width: Option<i32>,
    pub map_height: Option<i32>,
}

/// Parsed from the `mapInfo` part of the upload request
/// (`POST /api/dogMap/upload`).
#[derive(Debug, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct UploadMapRequest {
    /// When present the existing map record is updated with the new package.
    ///
    /// 业务平台「同步地图」刷新时带上中台 `dog_map.id`（两种写法都认），
    /// 让本体上变了的图**原地覆盖**同一条记录，而不是在地图列表里多出一份副本。
    #[serde(alias = "mapId")]
    pub id: Option<i64>,
    pub map_name: String,
    pub map_type: Option<String>,
    /// 归属园区编码（业务库 `parks.park_code`）
    pub park_code: Option<String>,
    /// 归属园区名称（冗余展示）
    pub park_name: Option<String>,
    /// 上报该地图的设备编号（业务平台 `devices.device_id`）
    pub device_code: Option<String>,
    /// 地图归属用户。仅管理员可用：业务平台以服务账号回传地图时，
    /// 通过该字段把地图记到设备所属用户名下（普通用户会被忽略）。
    pub owner_user_id: Option<i64>,
    pub remarks: Option<String>,
    pub map_version: Option<String>,
    pub frame_id: Option<String>,
    pub crs: Option<String>,
    pub map_origin: Option<String>,
    pub resolution: Option<String>,
    pub floors: Option<String>,
    pub road_count: Option<i32>,
    pub nogo_count: Option<i32>,
    pub map_status: Option<String>,
    pub map_hash: Option<String>,
    pub map_width: Option<i32>,
    pub map_height: Option<i32>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct UpdateMapRequest {
    pub map_name: Option<String>,
    pub map_type: Option<String>,
    pub park_code: Option<String>,
    pub park_name: Option<String>,
    /// 上报该地图的设备编号（业务平台 `devices.device_id`）
    pub device_code: Option<String>,
    pub map_data: Option<String>,
    pub file_name: Option<String>,
    pub file_path: Option<String>,
    pub file_format: Option<String>,
    pub file_size: Option<i64>,
    pub remarks: Option<String>,
    pub map_version: Option<String>,
    pub frame_id: Option<String>,
    pub crs: Option<String>,
    pub map_origin: Option<String>,
    pub resolution: Option<String>,
    pub floors: Option<String>,
    pub road_count: Option<i32>,
    pub nogo_count: Option<i32>,
    pub map_status: Option<String>,
    pub map_hash: Option<String>,
    pub map_width: Option<i32>,
    pub map_height: Option<i32>,
}

/// 把编辑后的地图下发到狗体（本体）的请求。
///
/// 中台只负责控制面：真正取包、写本体文件服务、重新载图由业务平台的设备客户端完成。
#[derive(Debug, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct PushMapRequest {
    /// 目标设备编号（业务平台 `devices.device_id`）；缺省用地图上的 `deviceCode`，
    /// 没有上报设备时用第一个被分享的设备
    pub device_code: Option<String>,
    /// 幂等键：重试时原样回传，避免重复下发
    pub request_id: Option<String>,
}

/// 把地图分享给其他设备使用（无需重新建图）。
#[derive(Debug, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct ShareMapRequest {
    /// 目标设备编号（业务平台 `devices.device_id`）
    #[serde(default)]
    pub device_codes: Vec<String>,
    /// `replace`：以本次提交为准（空数组 = 清空分享）；`append`（默认）：只追加
    #[serde(default)]
    pub mode: Option<String>,
}

/// 一条地图分享关系。
#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MapShareVO {
    pub map_id: i64,
    pub device_code: String,
    pub create_time: String,
}

/// 分享结果：写入 / 移除的数量与当前分享设备清单。
#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MapShareResult {
    pub map_id: i64,
    pub shared_device_codes: Vec<String>,
    pub added: u64,
    pub removed: u64,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MapPageQuery {
    pub map_name: Option<String>,
    pub file_name: Option<String>,
    pub map_status: Option<String>,
    /// 按业务园区编码筛选
    pub park_code: Option<String>,
    /// 按上报该地图的设备编号模糊筛选
    pub device_code: Option<String>,
    pub begin_time: Option<String>,
    pub end_time: Option<String>,
    #[serde(default = "default_current")]
    pub current: i64,
    #[serde(default = "default_size")]
    pub size: i64,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MapVO {
    pub id: i64,
    pub map_name: String,
    pub map_type: Option<String>,
    pub park_code: Option<String>,
    pub park_name: Option<String>,
    /// 上报该地图的设备编号（手工上传的地图为空）
    pub device_code: Option<String>,
    pub map_data: Option<String>,
    pub user_id: i64,
    pub file_name: Option<String>,
    pub file_path: Option<String>,
    pub file_format: Option<String>,
    pub file_size: Option<i64>,
    pub remarks: Option<String>,
    pub map_version: Option<String>,
    pub frame_id: Option<String>,
    pub crs: Option<String>,
    pub map_origin: Option<String>,
    pub resolution: Option<String>,
    pub floors: Option<String>,
    pub road_count: Option<i32>,
    pub nogo_count: Option<i32>,
    pub map_status: String,
    pub map_hash: Option<String>,
    pub publish_time: Option<String>,
    pub map_width: Option<i32>,
    pub map_height: Option<i32>,
    /// 分享给了哪些设备（不含上报设备本身）
    pub shared_device_codes: Vec<String>,
    pub create_time: String,
    pub update_time: Option<String>,
}

/// 地图包解析结果：用于前端展示栅格地图
///
/// 地图包与参考实现保持一致：`.zip` 内为 ROS map_server 格式的
/// `model.pgm` + `model.yaml`；机器人本体回传的包还会带 `map_edit/`（遥控器
/// 编辑后的地图），平台优先展示这一份。这里把 `pgm` 转成 `png` 并返回 base64，
/// 同时带回 `resolution` / `origin`，前端据此做像素↔世界坐标换算。
/// 地图擦除（橡皮擦）请求。
///
/// 前端在预览画布上按栅格像素坐标记录笔画，提交后由服务端把编辑版栅格
/// （`map_edit/map.pgm`，没有时才用 `model.pgm`）里对应区域改写为各自的
/// `stroke.value`（缺省回退到 `erase_value`；默认 254 = 自由空间）。
/// 每一笔都带自己的值，是因为一次编辑里可能既擦成可通行又擦成未知。
/// 灰度值只能是 `254`（可通行）或 `128`（未知）；旧的 `205` 会被归一成 `128`
/// ——本体按 `map.yaml` 的 `free_thresh: 0.2` 会把 205 当成可通行。
#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MapEditRequest {
    pub strokes: Vec<MapEditStroke>,
    /// 擦除后写入的灰度值：`254` = 可通行（默认）、`128` = 未知。
    pub erase_value: Option<u8>,
}

/// 一笔连续擦除（画笔半径单位：栅格像素）。
///
/// `value` 是这一笔自己写入的灰度值（`254` = 可通行、`128` = 未知）。
/// 同一次编辑里允许混着画（先擦成可通行、再擦成未知），所以值必须跟着笔画走；
/// 请求体里的 `erase_value` 只作为老客户端（不带 `value`）的兜底默认值。
#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MapEditStroke {
    pub points: Vec<MapEditPoint>,
    pub radius: Option<f64>,
    /// 本笔画写入的灰度值；缺省时用请求体的 `eraseValue`。
    pub value: Option<u8>,
}

/// 栅格像素坐标（左上角为原点，`x` 向右、`y` 向下）。
#[derive(Debug, Deserialize, Serialize, Clone, Copy)]
#[serde(rename_all = "camelCase")]
pub struct MapEditPoint {
    pub x: f64,
    pub y: f64,
}

/// 禁止区域（遥控器 `map_edit/edit_info.json` 的 `forbidden_areas` 条目）。
///
/// 逆向自遥控器自己写出来的结构：**轴对齐/可旋转矩形，像素坐标**，
/// `width` / `height` 是像素边长，`rotation` 绕 `center` 旋转（遥控器样本里是 `0`，
/// 单位按弧度处理）。栅格上的表现是这块矩形被刷成 **0（占据）**，
/// 导航规划自然绕开——这就是遥控器界面上那块“禁止区域”。
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MapForbiddenArea {
    /// 遥控器用毫秒时间戳做 id；平台新增的也按同一规则生成。
    ///
    /// **必须可缺省**：前端新拖出来的区域不带 `id`（由服务层按时间戳补），
    /// 遥控器 / 历史包里的 `edit_info.json` 也可能没有这个字段。写成必填的话
    /// `Json<MapForbiddenRequest>` 会直接回 422（页面只看到「系统错误」），
    /// `read_forbidden_areas` 也会整张列表丢掉（2026-11-26 线上）。
    #[serde(default)]
    pub id: i64,
    pub center: MapEditPoint,
    pub width: f64,
    pub height: f64,
    #[serde(default)]
    pub rotation: f64,
    /// 遥控器样本里是 `"area"`。
    #[serde(default = "default_forbidden_kind")]
    pub kind: String,
}

fn default_forbidden_kind() -> String {
    "area".to_string()
}

impl MapForbiddenArea {
    /// 几何是否一模一样（中心 / 宽高 / 角度）。
    ///
    /// 整表替换时靠它分辨「这块区域还是原样」和「这块被拖动 / 缩放过」：
    /// 后者要先把**旧位置**的像素按建图原图还原，否则栅格上会留下一块
    /// 看不见的「幽灵占据区」（导航会绕着它走）。前端只舍入到 0.01 px /
    /// 0.0001 rad，这里的容差要比它小。
    pub fn same_geometry(&self, other: &Self) -> bool {
        const EPS_PX: f64 = 0.005;
        const EPS_RAD: f64 = 1e-5;
        (self.center.x - other.center.x).abs() <= EPS_PX
            && (self.center.y - other.center.y).abs() <= EPS_PX
            && (self.width - other.width).abs() <= EPS_PX
            && (self.height - other.height).abs() <= EPS_PX
            && (self.rotation - other.rotation).abs() <= EPS_RAD
    }

    /// 校验尺寸 / 坐标（像素坐标，必须落在栅格内由调用方再判）。
    pub fn validate(&self) -> Result<(), AppError> {
        if !self.center.x.is_finite() || !self.center.y.is_finite() {
            return Err(AppError::BadRequest("禁止区域中心点无效".to_string()));
        }
        if !self.width.is_finite() || !self.height.is_finite() {
            return Err(AppError::BadRequest("禁止区域尺寸无效".to_string()));
        }
        // 太小没意义，太大（超过 2 万像素）基本是误操作
        if self.width < 1.0 || self.height < 1.0 {
            return Err(AppError::BadRequest(
                "禁止区域至少 1×1 像素（0.05 m/px 下约 5 cm）".to_string(),
            ));
        }
        if self.width > 20_000.0 || self.height > 20_000.0 {
            return Err(AppError::BadRequest("禁止区域尺寸过大".to_string()));
        }
        if !self.rotation.is_finite() {
            return Err(AppError::BadRequest("禁止区域旋转角无效".to_string()));
        }
        Ok(())
    }
}

/// 设置禁止区域（整表替换：本次提交的列表就是最终状态）。
#[derive(Debug, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct MapForbiddenRequest {
    pub areas: Vec<MapForbiddenArea>,
}

/// 地图标注点位的类型（与前端 `MapEditorDialog` 的图标一一对应）。
pub const MAP_MARKER_TRASH: &str = "trash";
pub const MAP_MARKER_HYDRANT: &str = "hydrant";
pub const MAP_MARKER_EXTINGUISHER: &str = "extinguisher";
pub const MAP_MARKER_OTHER: &str = "other";

pub const MAP_MARKER_TYPES: [&str; 4] = [
    MAP_MARKER_TRASH,
    MAP_MARKER_HYDRANT,
    MAP_MARKER_EXTINGUISHER,
    MAP_MARKER_OTHER,
];

/// 一张地图最多允许的标注点位（防止误操作一次提交几万个点）。
pub const MAX_MAP_MARKERS: usize = 500;

pub fn is_valid_marker_type(marker_type: &str) -> bool {
    MAP_MARKER_TYPES.contains(&marker_type)
}

/// 地图标注点位：**只给平台看**，不参与导航、也不进地图包（`map_hash` 不变）。
///
/// 坐标系与禁止区域一致：`x` / `y` 是栅格像素坐标（左上角原点、`y` 向下），
/// 前端按 `resolution` / `origin` 换米制展示。
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MapMarker {
    /// 缺省 / 0 表示新增（保存时由服务端生成 id）
    #[serde(default)]
    pub id: i64,
    /// `trash` / `hydrant` / `extinguisher` / `other`
    pub marker_type: String,
    /// 可选备注名（「其他」建议填）
    #[serde(default)]
    pub marker_name: Option<String>,
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub remarks: Option<String>,
}

impl MapMarker {
    /// 校验类型 / 坐标；栅格范围由调用方按地图尺寸再判。
    pub fn validate(&self) -> Result<(), AppError> {
        let marker_type = self.marker_type.trim();
        if !is_valid_marker_type(marker_type) {
            return Err(AppError::BadRequest(format!(
                "不支持的标注类型「{}」，只支持垃圾桶 / 消防栓 / 灭火器 / 其他",
                self.marker_type
            )));
        }
        if !self.x.is_finite() || !self.y.is_finite() {
            return Err(AppError::BadRequest("标注坐标无效".to_string()));
        }
        if self.x < 0.0 || self.y < 0.0 {
            return Err(AppError::BadRequest(
                "标注坐标必须是栅格像素坐标（左上角为原点）".to_string(),
            ));
        }
        Ok(())
    }

    /// 规范化文本：类型去空白、名称 / 备注去空白且空串转 `None`。
    pub fn normalized(&self) -> Self {
        Self {
            id: self.id,
            marker_type: self.marker_type.trim().to_string(),
            marker_name: self
                .marker_name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string),
            x: self.x,
            y: self.y,
            remarks: self
                .remarks
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string),
        }
    }
}

/// 设置标注（整表替换：本次提交的列表就是最终状态，不在列表里的软删除）。
#[derive(Debug, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct MapMarkerRequest {
    #[serde(default)]
    pub markers: Vec<MapMarker>,
}

impl From<MarkerModel> for MapMarker {
    fn from(row: MarkerModel) -> Self {
        Self {
            id: row.id,
            marker_type: row.marker_type,
            marker_name: row.marker_name,
            x: row.x,
            y: row.y,
            remarks: row.remarks,
        }
    }
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MapImageVO {
    /// `data:image/png;base64,...`
    pub image: String,
    pub resolution: f64,
    pub origin: Vec<f64>,
    pub width: u32,
    pub height: u32,
    /// 编辑接口返回：改写后的地图包 SHA-256（只读接口不返回）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub map_hash: Option<String>,
    /// 编辑接口返回：本次实际改写的像素数。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub erased_pixels: Option<usize>,
    /// 这张图当前的禁止区域（`map_edit/edit_info.json` 的 `forbidden_areas`）。
    #[serde(default)]
    pub forbidden_areas: Vec<MapForbiddenArea>,
    /// 这张图当前的标注点位（垃圾桶 / 消防栓 / 灭火器 / 其他）。
    ///
    /// **平台独有**：只存在数据库里，不写进地图包，也不随「下发到狗体」同步。
    #[serde(default)]
    pub markers: Vec<MapMarker>,
}

impl From<DogMap> for MapVO {
    fn from(m: DogMap) -> Self {
        Self {
            id: m.id,
            map_name: m.map_name,
            map_type: m.map_type,
            park_code: m.park_code,
            park_name: m.park_name,
            device_code: m.device_code,
            map_data: m.map_data,
            user_id: m.user_id,
            file_name: m.file_name,
            file_path: m.file_path,
            file_format: m.file_format,
            file_size: m.file_size,
            remarks: m.remarks,
            map_version: m.map_version,
            frame_id: m.frame_id,
            crs: m.crs,
            map_origin: m.map_origin,
            resolution: m.resolution,
            floors: m.floors,
            road_count: m.road_count,
            nogo_count: m.nogo_count,
            map_status: m.map_status,
            map_hash: m.map_hash,
            publish_time: m.publish_time,
            map_width: m.map_width,
            map_height: m.map_height,
            shared_device_codes: Vec::new(),
            create_time: format_datetime(m.create_time),
            update_time: m.update_time.map(format_datetime),
        }
    }
}

impl CreateMapRequest {
    pub fn to_active_model(&self, id: i64, user_id: i64, now: DateTime<Utc>) -> MapActiveModel {
        MapActiveModel {
            id: ActiveValue::set(id),
            map_name: ActiveValue::set(self.map_name.clone()),
            map_type: ActiveValue::set(self.map_type.clone()),
            park_code: ActiveValue::set(normalize_text(self.park_code.clone())),
            park_name: ActiveValue::set(normalize_text(self.park_name.clone())),
            device_code: ActiveValue::set(normalize_text(self.device_code.clone())),
            map_data: ActiveValue::set(self.map_data.clone()),
            user_id: ActiveValue::set(user_id),
            create_time: ActiveValue::set(now),
            update_time: ActiveValue::set(Some(now)),
            is_deleted: ActiveValue::set(0),
            file_name: ActiveValue::set(self.file_name.clone()),
            file_path: ActiveValue::set(self.file_path.clone()),
            file_format: ActiveValue::set(self.file_format.clone()),
            file_size: ActiveValue::set(self.file_size),
            remarks: ActiveValue::set(self.remarks.clone()),
            map_version: ActiveValue::set(
                self.map_version
                    .clone()
                    .map(|version| version.trim().to_string())
                    .filter(|version| !version.is_empty())
                    .or_else(|| Some(DEFAULT_MAP_VERSION.to_string())),
            ),
            frame_id: ActiveValue::set(self.frame_id.clone()),
            crs: ActiveValue::set(self.crs.clone()),
            map_origin: ActiveValue::set(self.map_origin.clone()),
            resolution: ActiveValue::set(self.resolution.clone()),
            floors: ActiveValue::set(self.floors.clone()),
            road_count: ActiveValue::set(self.road_count),
            nogo_count: ActiveValue::set(self.nogo_count),
            map_status: ActiveValue::set(
                self.map_status
                    .clone()
                    .unwrap_or_else(|| MAP_STATUS_DRAFT.to_string()),
            ),
            map_hash: ActiveValue::set(self.map_hash.clone()),
            publish_time: ActiveValue::set(None),
            map_width: ActiveValue::set(self.map_width),
            map_height: ActiveValue::set(self.map_height),
        }
    }
}

fn normalize_text(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

fn default_current() -> i64 {
    1
}

fn default_size() -> i64 {
    10
}
