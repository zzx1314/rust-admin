//! 地图包原文的落地路径与下载（设备客户端「下发地图」拉这里）。

// 同一模块拆出来的几块共用一个词汇表（`MAP_SELECT` / helper / `AppState`），
// 逐个列名只会在每次加函数时漏一个编译错误。
#[allow(clippy::wildcard_imports)]
use super::*;

/// 地图包文件的绝对路径。
///
/// 业务库 `map_versions.file_path` 有两种形态：
/// - 从 `backend` 导入：相对路径（`maps/xxx.zip`），落在 `<backend_db>/device_uploads/`；
/// - 设备回传 / 下发刷新：绝对路径（本服务 `ingest_dir` 下的暂存包）。
pub(crate) fn resolve_package_path(
    backend_db: &std::path::Path,
    file_path: &str,
) -> Option<std::path::PathBuf> {
    let trimmed = file_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = std::path::Path::new(trimmed);
    if path.is_absolute() {
        return path.is_file().then(|| path.to_path_buf());
    }
    let upload_root = backend_db.parent()?.join("device_uploads");
    let candidate = upload_root.join(path);
    candidate.is_file().then_some(candidate)
}

/// 地图包里「本体写回」真正需要的文件。
///
/// 设备客户端 `mapupload::extract_robot_map_files` 只取这几类：栅格（`.pgm` /
/// `.yaml`）与 `map_edit/edit_info.json`；包里最大的 `model_map.bin` / `map.pcd`
/// 一个字节都不写（那是本体自己建图时生成的定位模型，下发地图只改栅格）。
fn is_robot_write_entry(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".pgm") || lower.ends_with(".yaml") || lower.ends_with(".yml") {
        return true;
    }
    lower.rsplit('/').next() == Some("edit_info.json")
        && lower
            .split('/')
            .any(|segment| segment == "map_edit")
}

/// 打一份只含「本体写回用得到的文件」的瘦包。
///
/// 现场一张图整包 28 MB，其中 `model_map.bin` 占 25 MB、压缩后 23 MB；设备客户端
/// 真正写进本体的只有 200 KB 上下。整包走 4G 要两三分钟（2026-12-14 `.236`
/// 实测 24 MB / 149 s），业务平台的 60 s 回执等待必然超时，现场只能看到
/// 「地图已送达设备，但未能确认执行结果」。瘦包几秒就能下完，`下发地图` 不再
/// 被整包体积拖死。
///
/// 包里没有栅格 / yaml（不是标准地图包）时返回 `None`，调用方回退整包。
pub(crate) fn slim_map_package(bytes: &[u8]) -> Option<Vec<u8>> {
    use std::io::Write as _;

    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).ok()?;
    let mut slim = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let (mut has_pgm, mut has_yaml) = (false, false);
    for index in 0..archive.len() {
        let Ok(mut entry) = archive.by_index(index) else {
            continue;
        };
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_string();
        if !is_robot_write_entry(&name) {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        has_pgm |= lower.ends_with(".pgm");
        has_yaml |= lower.ends_with(".yaml") || lower.ends_with(".yml");
        let mut content = Vec::new();
        entry.read_to_end(&mut content).ok()?;
        slim.start_file(name, options).ok()?;
        slim.write_all(&content).ok()?;
    }
    if !has_pgm || !has_yaml {
        return None;
    }
    let slim = slim.finish().ok()?;
    Some(slim.into_inner())
}

/// `?full=1`：返回整包（排查 / 兼容用）。
#[derive(Debug, Default, serde::Deserialize)]
pub struct PackageQuery {
    #[serde(default)]
    pub full: Option<String>,
}

/// `GET /api/map-versions/{id}/package` — 返回地图包（zip）。
///
/// 设备客户端「下发地图」用它拉最新包；中台编辑后业务库会先被刷新
/// （见 [`apply_push_map`]），所以这里拿到的永远是最新内容。
///
/// ⚠️ 默认回**瘦包**（只含本体写回需要的几个文件）：整包里的 `model_map.bin`
/// 设备根本不会写，24 MB 走 4G 要两三分钟，中台等回执必超时。真要整包加
/// `?full=1`（排查 / 别的用途用）。
pub async fn map_package(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<PackageQuery>,
) -> Result<Response, AppError> {
    let row: Option<(Option<String>, Option<String>)> =
        sqlx::query_as("SELECT file_path, file_name FROM map_versions WHERE id = ?1")
            .bind(&id)
            .fetch_optional(&state.db)
            .await?;
    let Some((file_path, file_name)) = row else {
        return Err(AppError::NotFound(format!("地图基线 {id} 不存在")));
    };
    let file_path = file_path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AppError::BadRequest("该地图没有关联的地图包".to_string()))?;
    let path = resolve_package_path(&state.config.backend_db_path, file_path).ok_or_else(|| {
        AppError::NotFound(format!(
            "地图包文件不存在（{file_path}），请重新从设备同步或从中台导入"
        ))
    })?;
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|error| AppError::Internal(format!("读取地图包失败: {error}")))?;
    let download_name = file_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect::<String>()
        })
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "map.zip".to_string());

    let want_full = query
        .full
        .as_deref()
        .map(str::trim)
        .is_some_and(|value| matches!(value, "1" | "true" | "yes"));
    let (bytes, flavour) = if want_full {
        (bytes, "full")
    } else {
        match slim_map_package(&bytes) {
            Some(slim) => {
                tracing::info!(
                    map = %id,
                    full_bytes = bytes.len(),
                    slim_bytes = slim.len(),
                    "下发地图：只回传本体写回需要的文件（整包里的 model_map.bin 设备不写）"
                );
                (slim, "slim")
            }
            // 不是标准地图包（没有 pgm / yaml）：原样回退，宁可慢也别下发不了
            None => (bytes, "full"),
        }
    };

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/zip")
        .header("x-map-package", flavour)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{download_name}\""),
        )
        .header(header::CONTENT_LENGTH, bytes.len().to_string())
        .body(Body::from(bytes))
        .map_err(|error| AppError::Internal(format!("构造地图包响应失败: {error}")))
}

#[cfg(test)]
mod tests {
    use super::{is_robot_write_entry, slim_map_package};
    use std::io::{Read as _, Write as _};
    use zip::write::SimpleFileOptions;

    fn package(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default();
        for (name, content) in entries {
            zip.start_file(*name, options).expect("start file");
            zip.write_all(content).expect("write entry");
        }
        zip.finish().expect("finish zip").into_inner()
    }

    fn names(bytes: &[u8]) -> Vec<String> {
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).expect("zip");
        let mut out = Vec::new();
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).expect("entry");
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).expect("read entry");
            out.push(entry.name().to_string());
        }
        out
    }

    #[test]
    fn robot_write_entries_are_raster_and_edit_record_only() {
        assert!(is_robot_write_entry("map.pgm"));
        assert!(is_robot_write_entry("map_edit/map.pgm"));
        assert!(is_robot_write_entry("map_edit/map.yaml"));
        assert!(is_robot_write_entry("map_edit/edit_info.json"));
        // 本体定位模型 / 点云 / 文本都不写，别被打进瘦包（那才是 24 MB 的来源）
        assert!(!is_robot_write_entry("model_map.bin"));
        assert!(!is_robot_write_entry("map.pcd"));
        assert!(!is_robot_write_entry("map.txt"));
        assert!(!is_robot_write_entry("edit_info.json"));
    }

    #[test]
    fn slim_package_drops_the_localization_model() {
        let full = package(&[
            ("map.pgm", b"P5 raster"),
            ("map.yaml", b"image: map.pgm\nresolution: 0.05\n"),
            ("map_edit/map.pgm", b"P5 edited"),
            ("map_edit/edit_info.json", b"{\"erase_areas\":[]}"),
            ("model_map.bin", vec![7u8; 4096].as_slice()),
            ("map.pcd", b"points"),
        ]);
        let slim = slim_map_package(&full).expect("slim package");
        assert!(slim.len() < full.len());
        let mut got = names(&slim);
        got.sort();
        assert_eq!(
            got,
            vec![
                "map.pgm".to_string(),
                "map.yaml".to_string(),
                "map_edit/edit_info.json".to_string(),
                "map_edit/map.pgm".to_string(),
            ]
        );
    }

    #[test]
    fn slim_package_falls_back_when_the_raster_is_missing() {
        let full = package(&[("model_map.bin", b"binary")]);
        assert!(slim_map_package(&full).is_none());
    }
}
