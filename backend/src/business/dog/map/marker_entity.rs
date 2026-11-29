use chrono::{DateTime, Utc};
use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

/// 地图标注点位（垃圾桶 / 消防栓 / 灭火器 / 其他）。
///
/// **只存在于平台**：既不写进地图包，也不随「下发到狗体」同步给本体。
/// 坐标与禁止区域同口径——栅格像素坐标（左上角原点，`y` 向下），
/// 前端按 `resolution` / `origin` 换成米制展示。
#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "dog_map_marker")]
pub struct Model {
    #[sea_orm(primary_key, column_name = "id")]
    pub id: i64,
    /// 所属中台地图（`dog_map.id`），中台不建外键
    #[sea_orm(column_name = "map_id", column_type = "Integer")]
    pub map_id: i64,
    /// `trash` / `hydrant` / `extinguisher` / `other`（服务层校验）
    #[sea_orm(column_name = "marker_type", column_type = "Text")]
    pub marker_type: String,
    /// 可选备注名（「其他」类型建议填，如「东门垃圾桶」）
    #[sea_orm(column_name = "marker_name", column_type = "Text", nullable)]
    pub marker_name: Option<String>,
    /// 栅格像素坐标（左上角原点，`y` 向下），与禁止区域同一套
    #[sea_orm(column_name = "x", column_type = "Double")]
    pub x: f64,
    #[sea_orm(column_name = "y", column_type = "Double")]
    pub y: f64,
    #[sea_orm(column_name = "remarks", column_type = "Text", nullable)]
    pub remarks: Option<String>,
    /// 操作人（中台账号 id），仅留痕
    #[sea_orm(column_name = "user_id", column_type = "Integer", nullable)]
    pub user_id: Option<i64>,
    #[sea_orm(column_name = "create_time", column_type = "Timestamp")]
    pub create_time: DateTime<Utc>,
    #[sea_orm(column_name = "update_time", column_type = "Timestamp", nullable)]
    pub update_time: Option<DateTime<Utc>>,
    #[sea_orm(column_name = "is_deleted", column_type = "Integer")]
    pub is_deleted: i32,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
