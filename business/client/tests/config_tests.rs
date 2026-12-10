//! 配置解析集成测试。
//!
//! 放在 `tests/` 而不是 `src/config.rs` 里，因为这些用例验证的是「文件 IO + TOML
//! 解析 + 三层优先级」的端到端行为，属于集成测试；`src/` 里的内联单测只覆盖纯函数。
//!
//! 每个用例使用独立临时文件，避免并行执行时互相干扰。

use robodog_device_client::core::config::{
    CliArgs, Config, ConfigError, DEFAULT_API_PASSWORD, DEFAULT_MAP_ROOT, DEFAULT_ROBOT_HOST,
    DEFAULT_SERVER_URL, DispatchMode, ENV_BODY_SSH_PASSWORD, ENV_ROAD_NETWORK, ENV_SN_PATH,
    ENV_TASK_MODE, EnvConfig, FileConfig,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

/// 写入临时配置文件，返回路径
fn write_config(body: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "robodog-client-config-{}-{}.toml",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&path, body).expect("写入临时配置失败");
    path
}

/// 假 SN 分区里的设备编号（等价本体 `/dev/mmcblk0p5` 第 3 行）
const SN_FROM_PARTITION: &str = "0202222TEST0001";

/// 造一个「SN 分区」临时文件：SN 写在偏移 0x20，其余为 0
fn write_sn_partition(sn: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "robodog-client-sn-{}-{}.bin",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    // 现场布局：前 512 字节全 0，SN 从 0x200 开始
    let mut bytes = vec![0u8; 0x300];
    let body = format!("{sn:<16}");
    bytes[0x200..0x210].copy_from_slice(body.as_bytes());
    std::fs::write(&path, bytes).expect("写入假 SN 分区失败");
    path
}

/// 默认注入假 SN 分区：测试环境没有 `/dev/mmcblk0p5`
fn env_with_sn(env: EnvConfig) -> EnvConfig {
    let path = write_sn_partition(SN_FROM_PARTITION);
    env.with(ENV_SN_PATH, path.display().to_string())
}

fn load_file(path: &std::path::Path, env: EnvConfig, cli: CliArgs) -> Config {
    let cli = CliArgs {
        config: Some(path.to_path_buf()),
        ..cli
    };
    Config::load(cli, env_with_sn(env)).expect("配置应能解析")
}

#[test]
fn file_values_are_used_when_cli_and_env_absent() {
    let path = write_config(
        r#"
[server]
url = "ws://10.0.0.12:3100"
heartbeat_secs = 15

[robot]
host = "192.168.168.100"
file_port = 12001
map_root = "/data/maps"

[api]
base = "http://10.0.0.12:3100/"
username = "ops"

[mapping]
kind = "indoor"
name = "A区"
upload = false
park_id = 7
ingest_name = "A区-入库"

[simulation]
battery = 55
position = "1.0, 2.0"
firmware = "Hermes_M_v9"

[log]
filter = "robodog_device_client=debug"
"#,
    );

    let config = load_file(&path, EnvConfig::default(), CliArgs::default());

    assert_eq!(config.server_url, "ws://10.0.0.12:3100");
    assert_eq!(config.heartbeat_interval, 15);
    assert_eq!(config.robot.as_deref(), Some("192.168.168.100"));
    assert_eq!(config.robot_file_port, 12001);
    assert_eq!(config.map_root, "/data/maps");
    assert_eq!(config.api_base.as_deref(), Some("http://10.0.0.12:3100"));
    assert_eq!(config.api_username, "ops");
    assert_eq!(config.map_kind, "indoor");
    assert_eq!(config.map_name, "A区");
    assert!(!config.upload_map);
    assert_eq!(config.park_id, Some(7));
    assert_eq!(config.ingest_map_name.as_deref(), Some("A区-入库"));
    assert_eq!(config.battery, 55);
    assert_eq!(config.position, "1.0, 2.0");
    assert_eq!(config.firmware, "Hermes_M_v9");
    assert_eq!(
        config.log_filter.as_deref(),
        Some("robodog_device_client=debug")
    );
}

#[test]
fn cli_overrides_env_and_file() {
    let path = write_config(
        r#"
[server]
url = "ws://file:3100"
heartbeat_secs = 30
"#,
    );
    let env = EnvConfig::from_pairs([
        ("ROBODOG_SERVER_URL", "ws://env:3100"),
        ("ROBODOG_DEVICE_ID", "FROM-ENV"),
    ]);
    let cli = CliArgs {
        server: Some("ws://cli:3100".to_string()),
        heartbeat: Some(5),
        ..CliArgs::default()
    };

    let config = load_file(&path, env, cli);

    assert_eq!(config.server_url, "ws://cli:3100");
    assert_eq!(config.device_id, "FROM-ENV");
    assert_eq!(config.heartbeat_interval, 5);
    // 未指定本体时用现场默认本体
    assert_eq!(config.robot.as_deref(), Some(DEFAULT_ROBOT_HOST));
}

#[test]
fn env_overrides_file() {
    let path = write_config(
        r#"
[server]
url = "ws://file:3100"
[robot]
host = "10.0.0.1"
"#,
    );
    let env = EnvConfig::from_pairs([
        ("ROBODOG_SERVER_URL", "ws://env:3200"),
        ("ROBODOG_ROBOT", "10.0.0.2"),
        ("ROBODOG_HEARTBEAT", "7"),
    ]);

    let config = load_file(&path, env, CliArgs::default());

    assert_eq!(config.server_url, "ws://env:3200");
    assert_eq!(config.robot.as_deref(), Some("10.0.0.2"));
    assert_eq!(config.heartbeat_interval, 7);
}

#[test]
fn secret_env_reference_beats_plaintext() {
    let path = write_config(
        r#"
[server]
secret = "plaintext"
secret_env = "MY_DEVICE_SECRET"
[api]
password = "plain-password"
password_env = "MY_API_PASSWORD"
"#,
    );
    let env = EnvConfig::from_pairs([
        ("MY_DEVICE_SECRET", "from-env-secret"),
        ("MY_API_PASSWORD", "from-env-password"),
    ]);

    let config = load_file(&path, env, CliArgs::default());

    assert_eq!(config.device_secret.as_deref(), Some("from-env-secret"));
    assert_eq!(config.api_password(), "from-env-password");
}

#[test]
fn direct_env_secret_beats_file_reference() {
    let path = write_config(
        r#"
[server]
secret_env = "MY_DEVICE_SECRET"
"#,
    );
    let env = EnvConfig::from_pairs([
        ("ROBODOG_DEVICE_SECRET", "direct-env"),
        ("MY_DEVICE_SECRET", "referenced-env"),
    ]);

    let config = load_file(&path, env, CliArgs::default());

    assert_eq!(config.device_secret.as_deref(), Some("direct-env"));
}

#[test]
fn missing_explicit_config_is_an_error() {
    let missing = std::env::temp_dir().join("robodog-client-config-does-not-exist.toml");
    let err = Config::load(
        CliArgs {
            config: Some(missing.clone()),
            ..CliArgs::default()
        },
        env_with_sn(EnvConfig::default()),
    )
    .expect_err("显式指定的配置文件缺失必须报错");

    match err {
        ConfigError::Io { path, .. } => assert_eq!(path, missing),
        other => panic!("期望 Io 错误，实际 {other:?}"),
    }
}

#[test]
fn unknown_config_key_is_rejected() {
    let path = write_config(
        r#"
[server]
url = "ws://127.0.0.1:3100"
typo_key = "boom"
"#,
    );

    let err = Config::load(
        CliArgs {
            config: Some(path),
            ..CliArgs::default()
        },
        env_with_sn(EnvConfig::default()),
    )
    .expect_err("未知配置项必须报错，避免拼写错误被静默忽略");

    assert!(matches!(err, ConfigError::Toml { .. }), "实际 {err:?}");
}

#[test]
fn invalid_server_url_is_rejected() {
    let path = write_config(
        r#"
[server]
url = "http://127.0.0.1:3100"
"#,
    );

    let err = Config::load(
        CliArgs {
            config: Some(path),
            ..CliArgs::default()
        },
        env_with_sn(EnvConfig::default()),
    )
    .expect_err("非 ws:// 地址必须报错");

    assert!(matches!(err, ConfigError::Invalid(_)), "实际 {err:?}");
}

#[test]
fn invalid_map_kind_is_rejected() {
    let path = write_config(
        r#"
[mapping]
kind = "aerial"
"#,
    );

    let err = Config::load(
        CliArgs {
            config: Some(path),
            ..CliArgs::default()
        },
        env_with_sn(EnvConfig::default()),
    )
    .expect_err("非法建图类型必须报错");

    assert!(matches!(err, ConfigError::Invalid(_)), "实际 {err:?}");
}

#[test]
fn non_positive_park_id_is_rejected() {
    let path = write_config(
        r#"
[mapping]
park_id = 0
"#,
    );

    let err = Config::load(
        CliArgs {
            config: Some(path),
            ..CliArgs::default()
        },
        env_with_sn(EnvConfig::default()),
    )
    .expect_err("park_id 必须为正整数");

    assert!(matches!(err, ConfigError::Invalid(_)), "实际 {err:?}");
}

#[test]
fn defaults_apply_when_file_is_empty() {
    let path = write_config("");

    let config = load_file(&path, EnvConfig::default(), CliArgs::default());

    assert_eq!(config.server_url, DEFAULT_SERVER_URL);
    assert_eq!(
        config.device_id, SN_FROM_PARTITION,
        "设备编号应来自本体 SN 分区，而不是配置/常量"
    );
    assert_eq!(config.map_root, DEFAULT_MAP_ROOT);
    assert_eq!(config.api_password(), DEFAULT_API_PASSWORD);
    assert_eq!(
        config.robot.as_deref(),
        Some(DEFAULT_ROBOT_HOST),
        "未配置本体时应指向现场本体，而不是模拟模式"
    );
    assert!(config.upload_map);
    assert!(!config.map_only);
}

#[test]
fn simulation_alias_disables_robot() {
    // 内置默认值已指向现场本体，所以「不接本体」必须显式声明
    for alias in ["sim", "none", "off", "NONE"] {
        let config = Config::resolve(
            &FileConfig::default(),
            &EnvConfig::default(),
            &CliArgs {
                robot: Some(alias.to_string()),
                ..CliArgs::default()
            },
            Some(SN_FROM_PARTITION),
        )
        .expect("配置应能解析");
        assert!(config.robot.is_none(), "--robot {alias} 应关闭本体连接");
    }

    let path = write_config(
        r#"
[robot]
host = "sim"
"#,
    );
    let config = load_file(&path, EnvConfig::default(), CliArgs::default());
    assert!(config.robot.is_none(), "robot.host = sim 应关闭本体连接");
}

#[test]
fn heartbeat_and_simulation_are_clamped() {
    let path = write_config(
        r#"
[server]
heartbeat_secs = 0
[simulation]
battery = 120
"#,
    );

    let config = load_file(&path, EnvConfig::default(), CliArgs::default());

    assert_eq!(config.heartbeat_interval, 1);
    assert_eq!(config.battery, 100);
}

#[test]
fn api_base_is_derived_from_server_url() {
    let file = FileConfig::default();
    let cli = CliArgs {
        server: Some("wss://ops.example.com:8443".to_string()),
        ..CliArgs::default()
    };

    let config = Config::resolve(&file, &EnvConfig::default(), &cli, Some(SN_FROM_PARTITION))
        .expect("解析失败");

    assert_eq!(config.resolve_api_base(), "https://ops.example.com:8443");
}

#[test]
fn redacted_report_hides_secrets() {
    let path = write_config(
        r#"
[server]
secret = "super-secret-value"
[api]
password = "super-password-value"
"#,
    );

    let config = load_file(&path, EnvConfig::default(), CliArgs::default());
    let report = config.redacted_report();

    assert!(!report.contains("super-secret-value"));
    assert!(!report.contains("super-password-value"));
    assert!(report.contains("***"));
}

#[test]
fn device_id_comes_from_sn_partition_and_can_be_overridden() {
    let path = write_config("");
    let sn_path = write_sn_partition("0202222ABCDE001");
    let env = EnvConfig::default().with(ENV_SN_PATH, sn_path.display().to_string());

    // 不配置时：设备编号来自本体 SN 分区
    let config = Config::load(
        CliArgs {
            config: Some(path.clone()),
            ..CliArgs::default()
        },
        env.clone(),
    )
    .expect("配置应能解析");
    assert_eq!(config.device_id, "0202222ABCDE001");

    // 命令行覆盖优先（本地调试 / 模拟多设备）
    let config = Config::load(
        CliArgs {
            config: Some(path),
            device_id: Some("RD-DEBUG-01".to_string()),
            ..CliArgs::default()
        },
        env,
    )
    .expect("配置应能解析");
    assert_eq!(config.device_id, "RD-DEBUG-01");
}

#[test]
fn missing_sn_without_override_is_rejected() {
    let path = write_config("");
    let missing = std::env::temp_dir().join("robodog-client-sn-no-such-partition.bin");

    let err = Config::load(
        CliArgs {
            config: Some(path),
            ..CliArgs::default()
        },
        EnvConfig::default().with(ENV_SN_PATH, missing.display().to_string()),
    )
    .expect_err("读不到 SN 且未显式指定设备编号时必须报错");

    assert!(matches!(err, ConfigError::Invalid(_)), "实际 {err:?}");
    // 报错要带上「为什么读不到」和「怎么覆盖」，现场不用再翻文档
    let text = err.to_string();
    assert!(text.contains("读取设备 SN 失败"), "实际 {text}");
    assert!(text.contains("--device-id"), "实际 {text}");
}

#[test]
fn device_id_in_config_file_is_rejected() {
    let path = write_config(
        r#"
[server]
device_id = "RD-042"
"#,
    );

    let err = Config::load(
        CliArgs {
            config: Some(path),
            ..CliArgs::default()
        },
        env_with_sn(EnvConfig::default()),
    )
    .expect_err("设备编号不应再写在配置文件里");

    assert!(matches!(err, ConfigError::Toml { .. }), "实际 {err:?}");
}

#[test]
fn task_mode_defaults_to_navigation_and_still_accepts_patrol() {
    // 不写这个键 → 导航（2026-12-02 起平台主用形态；patrol 因厂商没有 kind=4 文档只作备选）
    let config = Config::load(
        CliArgs {
            device_id: Some("RD-1".to_string()),
            ..CliArgs::default()
        },
        EnvConfig::default(),
    )
    .expect("默认配置应可解析");
    assert_eq!(config.task_mode, DispatchMode::Navigation);

    // 环境变量切回巡检（备选形态，现场一行配置就能退回去）
    let config = Config::load(
        CliArgs {
            device_id: Some("RD-1".to_string()),
            ..CliArgs::default()
        },
        EnvConfig::default().with(ENV_TASK_MODE, "patrol"),
    )
    .expect("ROBODOG_TASK_MODE=patrol 应可解析");
    assert_eq!(config.task_mode, DispatchMode::Patrol);

    // 命令行优先于环境变量（两种写法都认）
    let config = Config::load(
        CliArgs {
            device_id: Some("RD-1".to_string()),
            task_mode: Some(DispatchMode::Patrol),
            ..CliArgs::default()
        },
        EnvConfig::default().with(ENV_TASK_MODE, "navigation"),
    )
    .expect("命令行优先");
    assert_eq!(config.task_mode, DispatchMode::Patrol);

    // 配置文件（`[robot] task_mode`，与 deploy/external-hz 的现场模板一致）：
    // 写 patrol 必须能盖过默认的 navigation
    let file: FileConfig =
        toml::from_str("[robot]\ntask_mode = \"patrol\"\n").expect("配置应可解析");
    let config = Config::resolve(
        &file,
        &EnvConfig::default(),
        &CliArgs {
            device_id: Some("RD-1".to_string()),
            ..CliArgs::default()
        },
        None,
    )
    .expect("[robot] task_mode 应可解析");
    assert_eq!(config.task_mode, DispatchMode::Patrol);

    // 中文别名（现场手写配置时容易写成中文）
    assert_eq!(
        "巡检".parse::<DispatchMode>().unwrap(),
        DispatchMode::Patrol
    );
    assert_eq!(
        "导航".parse::<DispatchMode>().unwrap(),
        DispatchMode::Navigation
    );
}

#[test]
fn task_mode_invalid_value_is_rejected() {
    let err = Config::load(
        CliArgs {
            device_id: Some("RD-1".to_string()),
            ..CliArgs::default()
        },
        EnvConfig::default().with(ENV_TASK_MODE, "fly"),
    )
    .expect_err("非法取值应报错");
    assert!(
        err.to_string().contains("task_mode") || err.to_string().contains("ROBODOG_TASK_MODE"),
        "实际 {err}"
    );
}

#[test]
fn road_network_defaults_to_off_and_accepts_overrides() {
    use robodog_device_client::core::config::RoadNetworkMode;

    // 未配置 → off（强制 2D 栅格，和协议文档示例一致）
    let config = Config::load(
        CliArgs {
            device_id: Some("RD-1".to_string()),
            ..CliArgs::default()
        },
        EnvConfig::default(),
    )
    .expect("默认配置应可解析");
    assert_eq!(config.road_network, RoadNetworkMode::Off);

    // 显式 auto 才按航段 + 本体地图能力判定
    let config = Config::load(
        CliArgs {
            device_id: Some("RD-1".to_string()),
            ..CliArgs::default()
        },
        EnvConfig::default().with(ENV_ROAD_NETWORK, "auto"),
    )
    .expect("ROBODOG_ROAD_NETWORK=auto 应可解析");
    assert_eq!(config.road_network, RoadNetworkMode::Auto);

    // 环境变量
    let config = Config::load(
        CliArgs {
            device_id: Some("RD-1".to_string()),
            ..CliArgs::default()
        },
        EnvConfig::default().with(ENV_ROAD_NETWORK, "off"),
    )
    .expect("ROBODOG_ROAD_NETWORK=off 应可解析");
    assert_eq!(config.road_network, RoadNetworkMode::Off);

    // 命令行优先于环境变量
    let config = Config::load(
        CliArgs {
            device_id: Some("RD-1".to_string()),
            road_network: Some(RoadNetworkMode::On),
            ..CliArgs::default()
        },
        EnvConfig::default().with(ENV_ROAD_NETWORK, "off"),
    )
    .expect("命令行优先");
    assert_eq!(config.road_network, RoadNetworkMode::On);
}

#[test]
fn road_network_invalid_value_is_rejected() {
    let err = Config::load(
        CliArgs {
            device_id: Some("RD-1".to_string()),
            ..CliArgs::default()
        },
        EnvConfig::default().with(ENV_ROAD_NETWORK, "maybe"),
    )
    .expect_err("非法取值应报错");
    assert!(
        err.to_string().contains("road_network")
            || err.to_string().contains("ROBODOG_ROAD_NETWORK"),
        "实际 {err}"
    );
}

#[test]
fn road_network_mode_maps_to_protocol_values() {
    use robodog_device_client::core::config::RoadNetworkMode;

    // auto：航段全沿道路 + 本体有 map.geojson 才走路网
    assert_eq!(RoadNetworkMode::Auto.map_type(true, true), 3);
    assert_eq!(RoadNetworkMode::Auto.map_type(true, false), 1);
    assert_eq!(RoadNetworkMode::Auto.map_type(false, true), 1);
    // 强制开关
    assert_eq!(RoadNetworkMode::On.map_type(false, false), 3);
    assert_eq!(RoadNetworkMode::Off.map_type(true, true), 1);
}

/// 地图定时增量同步：默认 10 分钟，可调，也能彻底关掉。
///
/// 遥控器/官方 App 建的图不走 4001 自动回传，靠这个轮询把「平台还没有」的图补上去；
/// `--no-map-sync` / `sync_interval_secs = 0` 必须是真的关掉（不发 4012）。
#[test]
fn map_sync_interval_defaults_and_overrides() {
    use robodog_device_client::core::config::{
        DEFAULT_MAP_SYNC_INTERVAL_SECS, ENV_MAP_SYNC_INTERVAL,
    };

    // 默认值
    let config = Config::resolve(
        &FileConfig::default(),
        &EnvConfig::default(),
        &CliArgs::default(),
        Some(SN_FROM_PARTITION),
    )
    .expect("默认配置应可解析");
    assert_eq!(
        config.map_sync_interval_secs,
        DEFAULT_MAP_SYNC_INTERVAL_SECS
    );

    // 命令行
    let config = Config::resolve(
        &FileConfig::default(),
        &EnvConfig::default(),
        &CliArgs {
            map_sync_interval: Some(120),
            ..CliArgs::default()
        },
        Some(SN_FROM_PARTITION),
    )
    .expect("命令行间隔应可解析");
    assert_eq!(config.map_sync_interval_secs, 120);

    // 环境变量
    let env = EnvConfig::from_pairs([(ENV_MAP_SYNC_INTERVAL, "300")]);
    let config = Config::resolve(
        &FileConfig::default(),
        &env,
        &CliArgs::default(),
        Some(SN_FROM_PARTITION),
    )
    .expect("环境变量间隔应可解析");
    assert_eq!(config.map_sync_interval_secs, 300);

    // 配置文件
    let file: FileConfig =
        toml::from_str("[mapping]\nsync_interval_secs = 45\n").expect("配置应可解析");
    let config = Config::resolve(
        &file,
        &EnvConfig::default(),
        &CliArgs::default(),
        Some(SN_FROM_PARTITION),
    )
    .expect("配置文件的间隔应可解析");
    assert_eq!(config.map_sync_interval_secs, 45);

    // 0 = 关闭
    let config = Config::resolve(
        &FileConfig::default(),
        &EnvConfig::default(),
        &CliArgs {
            map_sync_interval: Some(0),
            ..CliArgs::default()
        },
        Some(SN_FROM_PARTITION),
    )
    .expect("0 表示关闭");
    assert_eq!(config.map_sync_interval_secs, 0);

    // 关掉自动回传就不该偷偷定时上传
    let config = Config::resolve(
        &FileConfig::default(),
        &EnvConfig::default(),
        &CliArgs {
            upload_map: Some(false),
            ..CliArgs::default()
        },
        Some(SN_FROM_PARTITION),
    )
    .expect("关闭回传应可解析");
    assert_eq!(
        config.map_sync_interval_secs, 0,
        "upload_map=false 时定时同步必须一并关闭"
    );
}

/// 平台「重启算法服务」的 ssh 目标：`[body]` + 环境变量覆盖，密码只打掩码
#[test]
fn body_restart_target_resolves_and_password_is_masked() {
    let path = write_config(
        r#"
[body]
ssh_host = "10.0.0.9"
ssh_user = "ops"
ssh_password = "s3cret"
restart_cmd = "robot-launch restart dog_task"
"#,
    );

    let config = load_file(&path, EnvConfig::default(), CliArgs::default());
    assert_eq!(config.body_ssh_host, "10.0.0.9");
    assert_eq!(config.body_ssh_user, "ops");
    assert_eq!(config.body_ssh_password, "s3cret");
    assert_eq!(config.body_restart_cmd, "robot-launch restart dog_task");

    let report = config.redacted_report();
    assert!(
        !report.contains("s3cret"),
        "生效配置不能打出明文密码：{report}"
    );
    assert!(report.contains("body.ssh_host"), "{report}");

    // 环境变量优先于文件（现场改密码不用改 client.toml）
    let config = load_file(
        &path,
        EnvConfig::default().with(ENV_BODY_SSH_PASSWORD, "from-env"),
        CliArgs::default(),
    );
    assert_eq!(config.body_ssh_password, "from-env");
}

/// 保留板端 AI 存证（排查用）：默认关（推完图 / 任务结束就删），
/// `[ai] keep_evidence` 或 `ROBODOG_AI_KEEP_EVIDENCE` 打开，`--print-config` 要能看到。
#[test]
fn ai_keep_evidence_defaults_to_off_and_can_be_turned_on() {
    use robodog_device_client::core::config::ENV_AI_KEEP_EVIDENCE;

    let path = write_config("");
    let config = load_file(&path, EnvConfig::default(), CliArgs::default());
    assert!(
        !config.ai_keep_evidence,
        "默认必须保持「推完图就删」，否则板子上的 detect_jobs 只增不减"
    );

    // 配置文件打开
    let path = write_config(
        r#"
[ai]
keep_evidence = true
"#,
    );
    let config = load_file(&path, EnvConfig::default(), CliArgs::default());
    assert!(config.ai_keep_evidence);
    assert!(
        config.redacted_report().contains("ai.keep_evidence"),
        "生效配置要打出来，现场好确认开关真的开了"
    );

    // 环境变量优先（现场改完重启客户端即可，不用改 client.toml）
    let path = write_config("[ai]\nkeep_evidence = false\n");
    let config = load_file(
        &path,
        EnvConfig::default().with(ENV_AI_KEEP_EVIDENCE, "1"),
        CliArgs::default(),
    );
    assert!(config.ai_keep_evidence, "环境变量要压过配置文件");
}

/// 起步不动的强制恢复开关：默认都开（现场口径 2026-12-03 —— 平台拿不到完整控制权时
/// 要重发 1204 / 切导航模式，还不动就重启 `.1` 的 `dog_task` 再重发本段），
/// 并且能被文件 / 环境变量关掉（没配 ssh、或现场明确不许重启时）。
#[test]
fn body_force_recovery_defaults_on_and_can_be_disabled() {
    use robodog_device_client::core::config::{ENV_BODY_AUTO_RESTART, ENV_BODY_FORCE_CONTROL};

    let path = write_config("[body]\nssh_password = \"firefly\"\n");
    let config = load_file(&path, EnvConfig::default(), CliArgs::default());
    assert!(
        config.body_force_control,
        "默认要允许强制拿控制权（1204 + 切导航模式）"
    );
    assert!(
        config.body_auto_restart,
        "默认要允许「还不动就重启算法服务」"
    );
    let report = config.redacted_report();
    assert!(report.contains("body.force_control"), "{report}");
    assert!(report.contains("body.auto_restart"), "{report}");

    // 文件关掉
    let path = write_config(
        "[body]\nssh_password = \"firefly\"\nforce_control = false\nauto_restart = false\n",
    );
    let config = load_file(&path, EnvConfig::default(), CliArgs::default());
    assert!(!config.body_force_control);
    assert!(!config.body_auto_restart);

    // 环境变量优先（现场临时禁掉重启不用改文件）
    let path = write_config("[body]\nssh_password = \"firefly\"\n");
    let config = load_file(
        &path,
        EnvConfig::default()
            .with(ENV_BODY_FORCE_CONTROL, "0")
            .with(ENV_BODY_AUTO_RESTART, "false"),
        CliArgs::default(),
    );
    assert!(!config.body_force_control);
    assert!(!config.body_auto_restart);
}

/// 厂商 2026-12 起不再提供 `.1`（RK3588 运控机）的登录凭据：
/// 停用「重启算法服务」**不能变成「客户端起不来」**，也不能让自动恢复阶梯去试 ssh。
///
/// 停用后残留任务改走「按 5009 上报的任务号清」（`zhpro::route::clear_body_task`），
/// 这条路不依赖任何 ssh 凭据。
#[test]
fn body_restart_can_be_disabled_when_the_vendor_stops_giving_credentials() {
    use robodog_device_client::core::config::ENV_BODY_RESTART_ENABLED;

    // 默认可用：老现场升级后行为不变（还配着凭据，只是不再给新的）
    let path = write_config("[body]\nssh_password = \"firefly\"\n");
    let config = load_file(&path, EnvConfig::default(), CliArgs::default());
    assert!(
        config.body_restart_available(),
        "默认要保留「重启算法服务」（现场还有凭据时用它）"
    );
    assert!(
        config.redacted_report().contains("body.restart_enabled"),
        "生效配置要打出来，现场好确认这条路到底开没开"
    );

    // 文件停用
    let path = write_config("[body]\nssh_password = \"firefly\"\nrestart_enabled = false\n");
    let config = load_file(&path, EnvConfig::default(), CliArgs::default());
    assert!(
        !config.body_restart_available(),
        "restart_enabled = false 时不许再去试 ssh"
    );
    assert_eq!(
        config.body_ssh_password, "firefly",
        "停用不等于把凭据删掉：其它地方（运维排查）还可能要用"
    );

    // 环境变量优先（现场临时停用不用改 client.toml）
    let path = write_config("[body]\nssh_password = \"firefly\"\n");
    let config = load_file(
        &path,
        EnvConfig::default().with(ENV_BODY_RESTART_ENABLED, "0"),
        CliArgs::default(),
    );
    assert!(!config.body_restart_available());
}
