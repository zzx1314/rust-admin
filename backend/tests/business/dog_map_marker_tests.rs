//! 地图标注点位（垃圾桶 / 消防栓 / 灭火器 / 其他）。
//!
//! 标注是**平台独有**的信息：存在 `dog_map_marker` 表里，既不写进地图包、
//! 不改 `map_hash`，也不随「下发到狗体」同步给本体（本体根本不认识这些点）。
//! 所以这里最关键的回归是 `markers_never_touch_the_map_package`：
//! 不管怎么加标注，磁盘上的 `.zip` 一个字节都不许变、包里也不能多出
//! `edit_info.json` 之类的标注记录。
//!
//! 另一条与橡皮擦 / 禁止区域不同的语义：标注**不受地图状态限制**，
//! 已发布 / 已归档的基线也能加标注（`published_maps_accept_markers`）。

use std::io::{Cursor, Write};
use std::path::PathBuf;
use std::sync::Arc;

use x_rust::api::AppState;
use x_rust::app::App;
use x_rust::business::dog::map::domain::{
    CreateMapRequest, MAP_MARKER_EXTINGUISHER, MAP_MARKER_HYDRANT, MAP_MARKER_OTHER,
    MAP_MARKER_TRASH, MapForbiddenRequest, MapMarker, MapMarkerRequest,
};
use x_rust::business::dog::map::package::sha256_hex;
use x_rust::common::data_scope::DataScope;
use x_rust::system::auth::memory_store::InMemoryTokenStore;

const JWT_SECRET: &str = "test-secret";
const WIDTH: u32 = 40;
const HEIGHT: u32 = 30;

struct Fixture {
    state: AppState,
    dir: PathBuf,
    map_id: i64,
    map_hash: String,
}

/// 8 位灰度 PGM 的最小地图包（与 `dog_map_edit_tests` 同一套构造方式）。
fn sample_package() -> Vec<u8> {
    let pixels = vec![254u8; (WIDTH * HEIGHT) as usize];
    let mut pgm = format!("P5\n{WIDTH} {HEIGHT}\n255\n").into_bytes();
    pgm.extend_from_slice(&pixels);
    let yaml = b"image: map.pgm\nresolution: 0.05\norigin: [-1.0, -2.0, 0.0]\n";

    let mut buffer = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buffer);
        let options: zip::write::SimpleFileOptions = Default::default();
        writer.start_file("map.pgm", options).unwrap();
        writer.write_all(&pgm).unwrap();
        writer.start_file("map.yaml", options).unwrap();
        writer.write_all(yaml).unwrap();
        writer.finish().unwrap();
    }
    buffer.into_inner()
}

async fn fixture() -> Fixture {
    let dir = std::env::temp_dir().join(format!(
        "rust_admin_map_marker_{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(dir.join("maps")).unwrap();
    let package = sample_package();
    std::fs::write(dir.join("maps/original.zip"), &package).unwrap();

    let app = App::new("sqlite::memory:")
        .await
        .expect("in-memory database must migrate");
    let mut state =
        app.build_state_with_token_store(Arc::new(InMemoryTokenStore::new()), JWT_SECRET);
    state.upload_dir = dir.clone();

    let map_hash = sha256_hex(&package);
    let map = state
        .dog_map_service
        .create(
            CreateMapRequest {
                map_name: "标注测试地图".to_string(),
                map_type: Some("离线地图".to_string()),
                park_code: None,
                park_name: None,
                device_code: Some("RD-301".to_string()),
                map_data: None,
                file_name: Some("map.zip".to_string()),
                file_path: Some("maps/original.zip".to_string()),
                file_format: Some("zip".to_string()),
                file_size: Some(i64::try_from(package.len()).unwrap()),
                remarks: None,
                map_version: Some("v1.0".to_string()),
                frame_id: None,
                crs: None,
                map_origin: Some("-1.0, -2.0, 0.0".to_string()),
                resolution: Some("0.05".to_string()),
                floors: None,
                road_count: None,
                nogo_count: None,
                map_status: Some("草稿".to_string()),
                map_hash: Some(map_hash.clone()),
                map_width: Some(WIDTH as i32),
                map_height: Some(HEIGHT as i32),
            },
            &DataScope::new(1, true),
        )
        .await
        .expect("map must be created");

    Fixture {
        state,
        dir,
        map_id: map.id,
        map_hash,
    }
}

fn marker(marker_type: &str, name: Option<&str>, x: f64, y: f64) -> MapMarker {
    MapMarker {
        id: 0,
        marker_type: marker_type.to_string(),
        marker_name: name.map(str::to_string),
        x,
        y,
        remarks: None,
    }
}

/// 包内条目名（判断有没有多写文件）。
fn package_entries(bytes: &[u8]) -> Vec<String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut names = Vec::new();
    for index in 0..archive.len() {
        names.push(archive.by_index(index).unwrap().name().to_string());
    }
    names.sort();
    names
}

#[tokio::test]
async fn markers_round_trip_and_ride_with_the_image() {
    let fixture = fixture().await;
    let scope = DataScope::new(1, true);

    let saved = fixture
        .state
        .dog_map_service
        .set_markers(
            fixture.map_id,
            MapMarkerRequest {
                markers: vec![
                    marker(MAP_MARKER_TRASH, Some("东门垃圾桶"), 10.5, 8.25),
                    marker(MAP_MARKER_HYDRANT, None, 20.0, 15.0),
                    marker(MAP_MARKER_EXTINGUISHER, None, 30.0, 5.0),
                    marker(MAP_MARKER_OTHER, Some("电箱"), 4.0, 24.0),
                ],
            },
            &scope,
        )
        .await
        .expect("markers must save");

    assert_eq!(saved.len(), 4);
    assert!(saved.iter().all(|item| item.id > 0), "新增标注必须回填 id");
    assert_eq!(saved[0].marker_type, MAP_MARKER_TRASH);
    assert_eq!(saved[0].marker_name.as_deref(), Some("东门垃圾桶"));
    assert!((saved[0].x - 10.5).abs() < f64::EPSILON);

    let listed = fixture
        .state
        .dog_map_service
        .list_markers(fixture.map_id, &scope)
        .await
        .expect("markers must list");
    assert_eq!(listed.len(), 4);

    // 编辑器只发一次 `GET /image` 就能把底图 + 禁止区域 + 标注一起拿到
    let image = fixture
        .state
        .dog_map_service
        .load_image(fixture.map_id, &fixture.state.upload_dir, &scope)
        .await
        .expect("image must load");
    assert_eq!(image.markers.len(), 4);
    assert_eq!(image.markers[0].marker_type, MAP_MARKER_TRASH);
}

/// 「不用于狗体同步」这条红线的回归：标注只写库，地图包一个字节都不动。
#[tokio::test]
async fn markers_never_touch_the_map_package() {
    let fixture = fixture().await;
    let scope = DataScope::new(1, true);
    let path = fixture.dir.join("maps/original.zip");
    let before = std::fs::read(&path).unwrap();

    fixture
        .state
        .dog_map_service
        .set_markers(
            fixture.map_id,
            MapMarkerRequest {
                markers: vec![
                    marker(MAP_MARKER_TRASH, None, 3.0, 4.0),
                    marker(MAP_MARKER_OTHER, Some("门口"), 12.0, 9.0),
                ],
            },
            &scope,
        )
        .await
        .expect("markers must save");

    let after = std::fs::read(&path).unwrap();
    assert_eq!(before, after, "标注绝不能改写磁盘上的地图包");
    assert_eq!(package_entries(&before), package_entries(&after));
    assert!(
        !package_entries(&after)
            .iter()
            .any(|name| name.contains("edit_info")),
        "标注不能被记进 map_edit/edit_info.json（那会被同步到本体）"
    );

    let map = fixture
        .state
        .dog_map_service
        .get_by_id(fixture.map_id, &scope)
        .await
        .unwrap();
    assert_eq!(
        map.map_hash.as_deref(),
        Some(fixture.map_hash.as_str()),
        "标注不改 map_hash"
    );
    assert_eq!(
        map.file_path.as_deref(),
        Some("maps/original.zip"),
        "标注不落新包"
    );
}

#[tokio::test]
async fn replace_markers_keeps_ids_and_removes_missing() {
    let fixture = fixture().await;
    let scope = DataScope::new(1, true);

    let saved = fixture
        .state
        .dog_map_service
        .set_markers(
            fixture.map_id,
            MapMarkerRequest {
                markers: vec![
                    marker(MAP_MARKER_TRASH, None, 1.0, 1.0),
                    marker(MAP_MARKER_HYDRANT, None, 2.0, 2.0),
                ],
            },
            &scope,
        )
        .await
        .unwrap();
    let keep = saved[1].clone();

    // 整表替换：留下第二个（改名 + 换位置）、删掉第一个、再加一个新的
    let next = fixture
        .state
        .dog_map_service
        .set_markers(
            fixture.map_id,
            MapMarkerRequest {
                markers: vec![
                    MapMarker {
                        marker_name: Some("南门消防栓".to_string()),
                        x: 6.5,
                        ..keep.clone()
                    },
                    marker(MAP_MARKER_EXTINGUISHER, None, 7.0, 8.0),
                ],
            },
            &scope,
        )
        .await
        .unwrap();

    assert_eq!(next.len(), 2);
    let renamed = next
        .iter()
        .find(|item| item.id == keep.id)
        .expect("保留下来的标注必须还是同一条记录");
    assert_eq!(renamed.marker_name.as_deref(), Some("南门消防栓"));
    assert!((renamed.x - 6.5).abs() < f64::EPSILON);
    assert!(
        !next.iter().any(|item| item.id == saved[0].id),
        "没提交的标注要被删掉"
    );
}

#[tokio::test]
async fn published_maps_accept_markers() {
    let fixture = fixture().await;
    let scope = DataScope::new(1, true);

    fixture
        .state
        .dog_map_service
        .publish(fixture.map_id, &scope)
        .await
        .expect("map must publish");
    // 同一张图：改栅格 / 禁止区域要被拒（包不可变）……
    let forbidden = fixture
        .state
        .dog_map_service
        .set_forbidden_areas(
            fixture.map_id,
            MapForbiddenRequest::default(),
            &fixture.state.upload_dir,
            &scope,
        )
        .await;
    assert!(forbidden.is_err(), "已发布的栅格不能被改");

    // ……但标注照加（现场就是在已发布基线上标「这里有垃圾桶」）
    let saved = fixture
        .state
        .dog_map_service
        .set_markers(
            fixture.map_id,
            MapMarkerRequest {
                markers: vec![marker(MAP_MARKER_TRASH, Some("基线上的桶"), 5.0, 5.0)],
            },
            &scope,
        )
        .await
        .expect("已发布地图也要能加标注");
    assert_eq!(saved.len(), 1);
}

#[tokio::test]
async fn invalid_marker_type_and_out_of_range_are_rejected() {
    let fixture = fixture().await;
    let scope = DataScope::new(1, true);

    let unknown_type = fixture
        .state
        .dog_map_service
        .set_markers(
            fixture.map_id,
            MapMarkerRequest {
                markers: vec![marker("bench", None, 1.0, 1.0)],
            },
            &scope,
        )
        .await;
    assert!(unknown_type.is_err(), "未知类型必须 400，不能静默落库");

    let out_of_range = fixture
        .state
        .dog_map_service
        .set_markers(
            fixture.map_id,
            MapMarkerRequest {
                markers: vec![marker(MAP_MARKER_TRASH, None, f64::from(WIDTH) + 10.0, 1.0)],
            },
            &scope,
        )
        .await;
    assert!(out_of_range.is_err(), "越界坐标必须被拒（不要静默裁剪）");

    // 失败的请求不能留下半条记录
    let listed = fixture
        .state
        .dog_map_service
        .list_markers(fixture.map_id, &scope)
        .await
        .unwrap();
    assert!(listed.is_empty());
}

#[tokio::test]
async fn markers_are_not_listed_for_strangers() {
    let fixture = fixture().await;
    let owner = DataScope::new(1, true);
    fixture
        .state
        .dog_map_service
        .set_markers(
            fixture.map_id,
            MapMarkerRequest {
                markers: vec![marker(MAP_MARKER_TRASH, None, 1.0, 1.0)],
            },
            &owner,
        )
        .await
        .unwrap();

    let stranger = DataScope::new(2, false);
    let listed = fixture
        .state
        .dog_map_service
        .list_markers(fixture.map_id, &stranger)
        .await;
    assert!(listed.is_err(), "看不到这张图的用户也看不到标注");
    let writable = fixture
        .state
        .dog_map_service
        .set_markers(
            fixture.map_id,
            MapMarkerRequest {
                markers: Vec::new(),
            },
            &stranger,
        )
        .await;
    assert!(writable.is_err(), "别人的图不能改标注");
}

#[tokio::test]
async fn deleting_a_map_soft_deletes_its_markers() {
    let fixture = fixture().await;
    let scope = DataScope::new(1, true);
    fixture
        .state
        .dog_map_service
        .set_markers(
            fixture.map_id,
            MapMarkerRequest {
                markers: vec![marker(MAP_MARKER_TRASH, None, 1.0, 1.0)],
            },
            &scope,
        )
        .await
        .unwrap();

    fixture
        .state
        .dog_map_service
        .delete(fixture.map_id, &scope)
        .await
        .expect("map must delete");

    // 图没了，标注也读不到（地图可见性先失败）
    assert!(
        fixture
            .state
            .dog_map_service
            .list_markers(fixture.map_id, &scope)
            .await
            .is_err()
    );
}
