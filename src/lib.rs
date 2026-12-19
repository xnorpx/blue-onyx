use clap::ValueEnum;
use cli::Cli;
use detector::OnnxConfig;
use ort::environment::Environment;
use server::run_server;
use startup_coordinator::spawn_detector_initialization;
use std::{future::Future, path::PathBuf};
use tokio_util::sync::CancellationToken;
use tracing::{Level, info};
pub mod api;
pub mod cli;
pub mod detector;
pub mod download_models;
pub mod image;
pub mod server;
pub mod startup_coordinator;
pub mod system_info;
pub mod worker;

pub static DOG_BIKE_CAR_BYTES: &[u8] = include_bytes!("../assets/dog_bike_car.jpg");
pub static NANO_RF_DETR_MODEL_FILE_NAME: &str = "rf-detr-n.onnx";
pub static COCO_CLASSES_STR: &str = include_str!("../assets/coco_classes.yaml");

const MAX_CLASSES_YAML_BYTES: usize = 1024 * 1024;

/// Returns the canonicalized directory containing the current executable.
pub fn executable_dir() -> anyhow::Result<PathBuf> {
    let exe_path = std::env::current_exe()
        .map_err(|e| anyhow::anyhow!("Failed to get executable path: {e}"))?;
    let exe_path = exe_path
        .canonicalize()
        .map_err(|e| anyhow::anyhow!("Failed to canonicalize executable path: {e}"))?;
    let exe_dir = exe_path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Failed to get parent directory of executable"))?;
    let exe_dir_string = exe_dir.to_string_lossy().into_owned();
    let exe_dir_str = exe_dir_string.as_str();
    if exe_dir_str.contains("..") {
        anyhow::bail!("Executable directory contains parent-directory reference");
    }
    Ok(PathBuf::from(exe_dir_str))
}

/// Type alias for the service result containing restart flag and optional worker thread handle
pub type ServiceResult = anyhow::Result<(bool, Option<std::thread::JoinHandle<()>>)>;

/// Initializes the process-wide ONNX Runtime [`Environment`].
///
/// Must be called once per process and kept alive across server restarts, then
/// dropped cleanly before process exit.
pub fn init_ort_environment() -> anyhow::Result<Environment> {
    ort::init()
        .with_name("blue-onyx")
        .with_telemetry(false)
        .build()
        .map_err(Into::into)
}

pub fn blue_onyx_service(
    args: Cli,
    ort_env: Environment,
) -> anyhow::Result<(
    impl Future<Output = ServiceResult>,
    CancellationToken,
    CancellationToken, // Add restart token
)> {
    // Get the config path for the server
    let config_path = args.get_current_config_path()?;

    let detector_config = detector::DetectorConfig {
        object_detection_onnx_config: OnnxConfig {
            force_cpu: args.force_cpu,
            gpu_index: args.gpu_index,
            intra_threads: args.intra_threads,
            inter_threads: args.inter_threads,
            model: args.model,
        },
        object_classes: args.object_classes,
        object_filter: args.object_filter,
        confidence_threshold: args.confidence_threshold,
        save_image_path: args.save_image_path,
        save_ref_image: args.save_ref_image,
        timeout: args.request_timeout,
        object_detection_model: args.object_detection_model_type,
    };

    // Log available GPU information
    log_available_gpus();

    // Start the detector initialization in the background
    let detector_init_receiver =
        spawn_detector_initialization(detector_config, args.worker_queue_size, ort_env); // Create placeholder metrics (will be updated when detector is ready)
    let metrics =
        server::Metrics::new("Initializing...".to_string(), "Initializing...".to_string());

    let cancel_token = CancellationToken::new();
    let restart_token = CancellationToken::new();
    let server_future = run_server(
        args.port,
        cancel_token.clone(),
        restart_token.clone(),
        detector_init_receiver,
        metrics,
        config_path,
    );

    Ok((server_future, cancel_token, restart_token))
}

pub fn get_object_classes(yaml_file: Option<PathBuf>) -> anyhow::Result<Vec<String>> {
    let yaml_data = match yaml_file {
        Some(yaml_file) => {
            let metadata = std::fs::metadata(&yaml_file)?;
            if metadata.len() as usize > MAX_CLASSES_YAML_BYTES {
                anyhow::bail!(
                    "Object classes YAML file exceeds maximum size of {} bytes",
                    MAX_CLASSES_YAML_BYTES
                );
            }
            std::fs::read_to_string(yaml_file)?
        }
        None => COCO_CLASSES_STR.to_string(),
    };
    parse_object_classes_yaml(&yaml_data)
}

fn parse_object_classes_yaml(yaml_data: &str) -> anyhow::Result<Vec<String>> {
    if yaml_data.len() > MAX_CLASSES_YAML_BYTES {
        anyhow::bail!(
            "Object classes YAML data exceeds maximum size of {} bytes",
            MAX_CLASSES_YAML_BYTES
        );
    }

    let content = yaml_data.strip_prefix('\u{feff}').unwrap_or(yaml_data);
    let mut in_names = false;
    let mut names = Vec::new();

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        if !in_names {
            if let Some(rest) = raw_line.strip_prefix("NAMES:") {
                let value = strip_yaml_comment(rest).trim();
                if value.is_empty() {
                    in_names = true;
                } else if let Some(inner) =
                    value.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
                {
                    for item in split_yaml_flow_items(inner)? {
                        names.push(parse_yaml_scalar(&item)?);
                    }
                    break;
                } else {
                    anyhow::bail!("Unsupported NAMES value in object classes YAML");
                }
            }
            continue;
        }

        // A new top-level key ends the NAMES sequence.
        let is_indented = raw_line.starts_with(' ') || raw_line.starts_with('\t');
        if !is_indented && !trimmed.starts_with('-') {
            break;
        }

        if let Some(item) = trimmed.strip_prefix('-') {
            if !item.is_empty() && !item.starts_with(' ') && !item.starts_with('\t') {
                anyhow::bail!("Invalid YAML sequence item in NAMES: {trimmed}");
            }
            let cleaned = strip_yaml_comment(item).trim();
            names.push(parse_yaml_scalar(cleaned)?);
        } else {
            anyhow::bail!("Unexpected line inside NAMES sequence: {trimmed}");
        }
    }

    if names.is_empty() {
        anyhow::bail!("No object classes found under NAMES in YAML");
    }

    Ok(names)
}

fn strip_yaml_comment(input: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let bytes = input.as_bytes();

    for (idx, &b) in bytes.iter().enumerate() {
        if in_double {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_double = false;
            }
        } else if in_single {
            if b == b'\'' {
                in_single = false;
            }
        } else {
            match b {
                b'"' => in_double = true,
                b'\'' => in_single = true,
                b'#' if idx == 0 || bytes[idx - 1].is_ascii_whitespace() => return &input[..idx],
                _ => {}
            }
        }
    }

    input
}

fn split_yaml_flow_items(input: &str) -> anyhow::Result<Vec<String>> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    for ch in input.chars() {
        if in_double {
            current.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            current.push(ch);
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => {
                    in_double = true;
                    current.push(ch);
                }
                '\'' => {
                    in_single = true;
                    current.push(ch);
                }
                ',' => {
                    let item = current.trim();
                    if !item.is_empty() {
                        items.push(item.to_string());
                    }
                    current.clear();
                }
                _ => current.push(ch),
            }
        }
    }

    if in_single || in_double {
        anyhow::bail!("Unterminated quoted string in NAMES flow sequence");
    }

    let item = current.trim();
    if !item.is_empty() {
        items.push(item.to_string());
    }
    Ok(items)
}

fn parse_yaml_scalar(value: &str) -> anyhow::Result<String> {
    if value.is_empty() {
        anyhow::bail!("Empty class name in object classes YAML");
    }
    if let Some(inner) = value.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => anyhow::bail!("Trailing escape in quoted YAML string"),
                }
            } else {
                out.push(ch);
            }
        }
        return Ok(out);
    }
    if let Some(inner) = value.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return Ok(inner.replace("''", "'"));
    }
    Ok(value.to_string())
}

pub fn direct_ml_available() -> bool {
    #[cfg(not(windows))]
    {
        false
    }
    #[cfg(windows)]
    {
        let Ok(exe_path) = std::env::current_exe() else {
            return false;
        };
        let Some(exe_dir) = exe_path.parent() else {
            return false;
        };
        exe_dir.join("DirectML.dll").exists()
    }
}

/// Log information about available GPU devices
pub fn log_available_gpus() {
    #[cfg(windows)]
    if direct_ml_available() {
        info!("DirectML is available for GPU inference");
    } else {
        info!("DirectML is not available - only CPU inference will be supported");
    }

    #[cfg(target_os = "macos")]
    info!("CoreML is available for hardware-accelerated inference");

    #[cfg(all(target_os = "linux", feature = "cuda"))]
    info!("CUDA GPU inference is enabled on Linux");

    #[cfg(all(target_os = "linux", feature = "openvino", not(feature = "cuda")))]
    info!("OpenVINO GPU inference is enabled on Linux");

    #[cfg(not(any(
        windows,
        target_os = "macos",
        all(target_os = "linux", feature = "cuda"),
        all(target_os = "linux", feature = "openvino")
    )))]
    info!("GPU acceleration not available on this platform - only CPU inference will be supported");

    // Log available GPU devices
    match system_info::gpu_info(true) {
        Ok(_) => {
            // gpu_info already logs the available GPUs when log_info is true
        }
        Err(e) => {
            tracing::warn!("Failed to enumerate GPU devices: {}", e);
        }
    }
}

use std::sync::OnceLock;

// Global reload handle for regular blue_onyx binary
static REGULAR_LOG_RELOAD_HANDLE: OnceLock<
    tracing_subscriber::reload::Handle<tracing_subscriber::EnvFilter, tracing_subscriber::Registry>,
> = OnceLock::new();

#[cfg(target_os = "windows")]
// Global reload handle for service binary
static SERVICE_LOG_RELOAD_HANDLE: OnceLock<
    tracing_subscriber::reload::Handle<tracing_subscriber::EnvFilter, tracing_subscriber::Registry>,
> = OnceLock::new();

pub fn init_logging(
    log_level: LogLevel,
    log_path: &mut Option<PathBuf>,
) -> anyhow::Result<Option<tracing_appender::non_blocking::WorkerGuard>> {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    use tracing_subscriber::{EnvFilter, reload};

    setup_ansi_support();

    // Create a reloadable env filter
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(level_to_filter_string(log_level)));

    let (env_filter, reload_handle) = reload::Layer::new(env_filter);

    // Store the reload handle globally for later use
    REGULAR_LOG_RELOAD_HANDLE
        .set(reload_handle)
        .map_err(|_| anyhow::anyhow!("Failed to set log reload handle"))?;

    let guard = if let Some(path) = log_path.clone() {
        let log_directory = if path.starts_with(".") {
            let stripped = path.strip_prefix(".").unwrap_or(&path).to_path_buf();
            std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|p| p.join(stripped.clone())))
                .unwrap_or(stripped)
        } else {
            path
        };

        *log_path = Some(log_directory.clone());

        let log_file = log_directory.join("blue_onyx.log");
        println!("Starting Blue Onyx, logging into: {}", log_file.display());

        let file_appender = tracing_appender::rolling::daily(&log_directory, "blue_onyx.log");
        let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);

        let file_layer = tracing_subscriber::fmt::layer()
            .with_writer(non_blocking)
            .with_ansi(false);

        tracing_subscriber::registry()
            .with(env_filter)
            .with(file_layer)
            .try_init()
            .map_err(|_| anyhow::anyhow!("Logging already initialized"))?;

        Some(guard)
    } else {
        tracing_subscriber::registry()
            .with(env_filter)
            .with(tracing_subscriber::fmt::layer())
            .try_init()
            .map_err(|_| anyhow::anyhow!("Logging already initialized"))?;

        None
    };

    info!(
        ?log_level,
        "Logging initialized with dynamic filtering support"
    );
    Ok(guard)
}

pub fn update_log_level(new_log_level: LogLevel) -> anyhow::Result<()> {
    use tracing_subscriber::EnvFilter;

    if let Some(reload_handle) = REGULAR_LOG_RELOAD_HANDLE.get() {
        let new_filter = EnvFilter::new(level_to_filter_string(new_log_level));
        reload_handle
            .reload(new_filter)
            .map_err(|e| anyhow::anyhow!("Failed to reload log filter: {}", e))?;

        info!(?new_log_level, "Log level updated dynamically");
        Ok(())
    } else {
        Err(anyhow::anyhow!("Log reload handle not available"))
    }
}

#[cfg(target_os = "windows")]
pub fn init_service_logging(log_level: LogLevel) -> anyhow::Result<()> {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    use tracing_subscriber::{EnvFilter, reload};

    // Create a reloadable env filter
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(level_to_filter_string(log_level)));

    let (env_filter, reload_handle) = reload::Layer::new(env_filter);

    // Store the reload handle globally for later use
    SERVICE_LOG_RELOAD_HANDLE
        .set(reload_handle)
        .map_err(|_| anyhow::anyhow!("Failed to set log reload handle"))?;

    // Create Windows Event Log layer only - no file or stdout logging
    let eventlog_layer = tracing_layer_win_eventlog::EventLogLayer::new("Blue Onyx Service")
        .map_err(|e| anyhow::anyhow!("Failed to create Windows Event Log layer: {}", e))?;

    // Try to initialize with Event Log and reloadable filter
    tracing_subscriber::registry()
        .with(env_filter)
        .with(eventlog_layer)
        .try_init()
        .map_err(|_| anyhow::anyhow!("Logging already initialized"))?;

    info!(
        ?log_level,
        "Service logging initialized with Windows Event Log and dynamic filtering"
    );
    Ok(())
}

#[cfg(target_os = "windows")]
pub fn update_service_log_level(new_log_level: LogLevel) -> anyhow::Result<()> {
    use tracing_subscriber::EnvFilter;

    if let Some(reload_handle) = SERVICE_LOG_RELOAD_HANDLE.get() {
        let new_filter = EnvFilter::new(level_to_filter_string(new_log_level));
        reload_handle
            .reload(new_filter)
            .map_err(|e| anyhow::anyhow!("Failed to reload log filter: {}", e))?;

        info!(?new_log_level, "Log level updated dynamically");
        Ok(())
    } else {
        Err(anyhow::anyhow!("Log reload handle not available"))
    }
}

fn level_to_filter_string(log_level: LogLevel) -> String {
    match log_level {
        LogLevel::Trace => "trace",
        LogLevel::Debug => "debug",
        LogLevel::Info => "info",
        LogLevel::Warn => "warn",
        LogLevel::Error => "error",
    }
    .to_string()
}

fn setup_ansi_support() {
    #[cfg(target_os = "windows")]
    if let Err(e) = ansi_term::enable_ansi_support() {
        eprintln!("Failed to enable ANSI support: {e}");
    }
}

#[derive(
    Copy,
    Clone,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    ValueEnum,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl From<LogLevel> for Level {
    fn from(value: LogLevel) -> Self {
        match value {
            LogLevel::Trace => Level::TRACE,
            LogLevel::Debug => Level::DEBUG,
            LogLevel::Info => Level::INFO,
            LogLevel::Warn => Level::WARN,
            LogLevel::Error => Level::ERROR,
        }
    }
}

/// Ensures model and yaml files exist, downloading them if needed
/// Returns the paths to the model and yaml files
pub fn ensure_model_files(model_name: Option<String>) -> anyhow::Result<(PathBuf, PathBuf)> {
    // Use default model if none provided
    let model_filename = model_name.unwrap_or_else(|| NANO_RF_DETR_MODEL_FILE_NAME.to_string());
    let model_filename = model_filename.as_str();
    if model_filename.contains("..")
        || model_filename.contains('/')
        || model_filename.contains('\\')
        || !model_filename.ends_with(".onnx")
    {
        anyhow::bail!("Invalid model filename: {model_filename}");
    }

    // Get the canonicalized directory where models are stored (next to the executable)
    let models_dir = executable_dir()?;

    let model_path = models_dir.join(model_filename);
    let yaml_filename = model_filename.replace(".onnx", ".yaml");
    let yaml_filename = yaml_filename.as_str();
    if yaml_filename.contains("..") || yaml_filename.contains('/') || yaml_filename.contains('\\') {
        anyhow::bail!("Invalid YAML filename: {yaml_filename}");
    }
    let yaml_path = models_dir.join(yaml_filename);

    // Check if model exists, download if not
    if !model_path.exists() {
        info!("Model {} not found, downloading...", model_filename);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        rt.block_on(async {
            download_models::download_file_to_dir(model_filename, &models_dir).await
        })?;
    }

    // Verify model file exists after download and stays inside models_dir
    if !model_path.exists() {
        return Err(anyhow::anyhow!(
            "Model file {} is required but could not be found or downloaded",
            model_filename
        ));
    }
    let canonical_model_path = model_path.canonicalize()?;
    if !canonical_model_path.starts_with(&models_dir) {
        anyhow::bail!("Model file path escapes executable directory");
    }

    // Check if yaml exists, download if not (MANDATORY)
    if !yaml_path.exists() {
        info!("Yaml file {} not found, downloading...", yaml_filename);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        rt.block_on(async {
            download_models::download_file_to_dir(yaml_filename, &models_dir).await
        })?;
    }

    // Verify yaml file exists after download and stays inside models_dir
    if !yaml_path.exists() {
        return Err(anyhow::anyhow!(
            "YAML file {} is required but could not be found or downloaded",
            yaml_filename
        ));
    }
    let canonical_yaml_path = yaml_path.canonicalize()?;
    if !canonical_yaml_path.starts_with(&models_dir) {
        anyhow::bail!("YAML file path escapes executable directory");
    }

    info!(
        "Model and YAML files ready: {} and {}",
        canonical_model_path.display(),
        canonical_yaml_path.display()
    );
    Ok((canonical_model_path, canonical_yaml_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_embedded_coco_classes_yaml() {
        let classes = get_object_classes(None).unwrap();
        assert_eq!(classes.len(), 80);
        assert_eq!(classes.first().map(String::as_str), Some("person"));
        assert_eq!(classes.last().map(String::as_str), Some("toothbrush"));
    }

    #[test]
    fn parse_rf_detr_classes_yaml_with_comments() {
        let yaml = "\
# Leading comment
NAMES:
    - empty           # 0 - no class 0 in COCO
    - person          # 1
    - traffic light   # 10
    - \"quoted # label\" # inline comment after quoted string
    - 'single ''quoted'''
OTHER_KEY: ignored
";
        let classes = parse_object_classes_yaml(yaml).unwrap();
        assert_eq!(
            classes,
            vec![
                "empty",
                "person",
                "traffic light",
                "quoted # label",
                "single 'quoted'"
            ]
        );
    }

    #[test]
    fn parse_flow_sequence_classes_yaml() {
        let yaml = "NAMES: [person, \"traffic light\", 'car'] # comment\n";
        let classes = parse_object_classes_yaml(yaml).unwrap();
        assert_eq!(classes, vec!["person", "traffic light", "car"]);
    }

    #[test]
    fn reject_missing_names_yaml() {
        assert!(parse_object_classes_yaml("OTHER:\n  - a\n").is_err());
    }
}
