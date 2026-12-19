use std::{
    env,
    ffi::OsStr,
    fs::File,
    path::{Path, PathBuf},
    process::Command,
};
use zip::ZipArchive;

const ONNX_SOURCE: (&str, &str) = (
    "onnxruntime-1.32.0",
    "https://github.com/microsoft/onnxruntime/archive/refs/tags/v1.32.0.zip",
);

const DIRECTML_SOURCE: (&str, &str) = (
    "Microsoft.AI.DirectML.1.15.4",
    "https://www.nuget.org/api/v2/package/Microsoft.AI.DirectML/1.15.4",
);

macro_rules! build_error {
    ($($tokens: tt)*) => {
        println!("cargo::error={}", format!($($tokens)*))
    }
}

macro_rules! build_warning {
    ($($tokens: tt)*) => {
        println!("cargo::warning={}", format!($($tokens)*))
    }
}

fn get_build_config() -> &'static str {
    match env::var("PROFILE").as_deref() {
        Ok("release") => "Release",
        Ok("debug") => "Debug",
        _ => "Release",
    }
}

fn main() {
    build_warning!("Starting build script for ONNX Runtime");
    let Ok(out_dir) = env::var("OUT_DIR") else {
        build_error!("OUT_DIR environment variable is not set");
        return;
    };
    if Path::new(&out_dir)
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        build_error!("OUT_DIR contains a parent-directory reference");
        return;
    }
    let (out_dir, output_dir) = cargo_output_dirs(&out_dir);
    let shared_lib_name = if cfg!(windows) {
        "onnxruntime.dll"
    } else if cfg!(target_os = "macos") {
        "libonnxruntime.dylib"
    } else {
        "libonnxruntime.so"
    };

    println!("cargo:rerun-if-env-changed=BLUE_ONYX_ORT_LIB_DIR");
    println!("cargo:rerun-if-env-changed=BLUE_ONYX_CUDA_ARCHITECTURES");
    println!("cargo:rerun-if-env-changed=CUDA_HOME");
    println!("cargo:rerun-if-env-changed=CUDNN_HOME");
    if let Ok(prebuilt_dir) = env::var("BLUE_ONYX_ORT_LIB_DIR") {
        let prebuilt_dir_str = prebuilt_dir.as_str();
        if prebuilt_dir_str.contains("..")
            || Path::new(prebuilt_dir_str)
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir))
        {
            build_error!("BLUE_ONYX_ORT_LIB_DIR contains a parent-directory reference");
            panic!("Prebuilt ONNX Runtime setup incomplete");
        }
        let prebuilt_dir = PathBuf::from(prebuilt_dir_str)
            .canonicalize()
            .expect("Failed to canonicalize BLUE_ONYX_ORT_LIB_DIR");
        let library = prebuilt_dir.join(shared_lib_name);
        if !library.is_file() {
            build_error!("Prebuilt ONNX Runtime library not found: {shared_lib_name}");
            panic!("Prebuilt ONNX Runtime setup incomplete");
        }
        if cfg!(all(
            target_os = "linux",
            feature = "openvino",
            not(feature = "cuda")
        )) {
            for name in [
                "libonnxruntime_providers_shared.so",
                "libonnxruntime_providers_openvino.so",
            ] {
                if !prebuilt_dir.join(name).is_file() {
                    build_error!("Prebuilt ONNX Runtime provider library not found: {name}");
                    panic!("Prebuilt ONNX Runtime OpenVINO setup incomplete");
                }
            }
        }
        if cfg!(all(target_os = "linux", feature = "cuda")) {
            for name in [
                "libonnxruntime_providers_shared.so",
                "libonnxruntime_providers_cuda.so",
            ] {
                if !prebuilt_dir.join(name).is_file() {
                    build_error!("Prebuilt ONNX Runtime provider library not found: {name}");
                    panic!("Prebuilt ONNX Runtime CUDA setup incomplete");
                }
            }
        }

        build_warning!("Using prebuilt ONNX Runtime from BLUE_ONYX_ORT_LIB_DIR");
        if !output_dir.exists() {
            std::fs::create_dir_all(&output_dir).expect("Failed to create output directory");
        }
        copy_onnxruntime_libraries(&prebuilt_dir, &output_dir);
        println!("cargo:rustc-env=ORT_DYLIB_PATH={shared_lib_name}");
        return;
    }

    check_and_download_onnx_source(&out_dir);
    if cfg!(windows) {
        check_and_download_directml(&out_dir);
    }

    let build_dir = out_dir.join(ONNX_SOURCE.0).join("build");

    let expected_binary = build_dir
        .join(if cfg!(windows) {
            "Windows"
        } else if cfg!(target_os = "macos") {
            "MacOS"
        } else {
            "Linux"
        })
        .join(get_build_config())
        .join(if cfg!(windows) {
            get_build_config()
        } else {
            ""
        })
        .join(shared_lib_name);

    if build_dir.exists() && !expected_binary.exists() {
        build_warning!(
            "Build directory exists but expected binary missing, cleaning build directory"
        );
        std::fs::remove_dir_all(&build_dir).expect("Failed to clean build directory");
    }

    if !expected_binary.exists() {
        build_onnx(&out_dir);
    }

    if !expected_binary.exists() {
        build_error!("Expected ONNX Runtime binary not found after build");
        panic!("Build failed: ONNX Runtime binary missing");
    }

    if !output_dir.exists() {
        std::fs::create_dir_all(&output_dir).expect("Failed to create output directory");
    }

    copy_onnxruntime_libraries(
        expected_binary
            .parent()
            .expect("Expected ONNX Runtime binary must have a parent directory"),
        &output_dir,
    );

    // On Windows, also copy DirectML.dll to the output directory if it does not exist
    if cfg!(windows) {
        let directml_dll = out_dir
            .join(DIRECTML_SOURCE.0)
            .join("bin/x64-win/DirectML.dll");
        let output_dll = output_dir.join("DirectML.dll");
        if !output_dll.exists() {
            std::fs::copy(&directml_dll, &output_dll)
                .expect("Failed to copy DirectML.dll to output directory");
            build_warning!("Copied DirectML.dll to output directory");
        }
    }

    println!("cargo:rustc-env=ORT_DYLIB_PATH={shared_lib_name}");
}

fn copy_onnxruntime_libraries(source_dir: &Path, output_dir: &Path) {
    let canonical_source_dir = source_dir
        .canonicalize()
        .expect("Failed to canonicalize ONNX Runtime library directory");
    let mut copied = 0;
    for entry in std::fs::read_dir(&canonical_source_dir)
        .expect("Failed to read ONNX Runtime library directory")
    {
        let entry = entry.expect("Failed to read ONNX Runtime library entry");
        let file_name = entry.file_name();
        let Some(file_name_str) = file_name.to_str() else {
            continue;
        };
        if file_name_str.contains("..")
            || file_name_str.contains('/')
            || file_name_str.contains('\\')
        {
            continue;
        }
        if !file_name_str.starts_with("libonnxruntime") && file_name_str != "onnxruntime.dll" {
            continue;
        }
        let file_type = entry
            .file_type()
            .expect("Failed to inspect ONNX Runtime library entry");
        if !file_type.is_file() && !file_type.is_symlink() {
            continue;
        }
        let source_path = canonical_source_dir
            .join(file_name_str)
            .canonicalize()
            .expect("Failed to canonicalize ONNX Runtime library file");
        if !source_path.starts_with(&canonical_source_dir) {
            panic!("ONNX Runtime library symlink escapes library directory");
        }
        std::fs::copy(&source_path, output_dir.join(file_name_str))
            .expect("Failed to copy ONNX Runtime library to output directory");
        copied += 1;
    }
    if copied == 0 {
        panic!("No ONNX Runtime libraries were copied to the output directory");
    }
}

fn cargo_output_dirs(out_dir: &str) -> (PathBuf, PathBuf) {
    let out_dir = PathBuf::from(out_dir)
        .canonicalize()
        .expect("Failed to canonicalize OUT_DIR");

    let package_dir = out_dir
        .parent()
        .expect("OUT_DIR must have a package parent");
    if out_dir.file_name() != Some(OsStr::new("out")) {
        panic!("OUT_DIR does not match Cargo's package build directory layout");
    }

    let output_dir = if package_dir
        .file_name()
        .and_then(OsStr::to_str)
        .and_then(|name| name.strip_prefix("blue-onyx-"))
        .is_some_and(is_cargo_hash)
    {
        package_dir
            .parent()
            .filter(|build_dir| build_dir.file_name() == Some(OsStr::new("build")))
            .and_then(Path::parent)
    } else if package_dir
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(is_cargo_hash)
    {
        package_dir
            .parent()
            .filter(|crate_dir| crate_dir.file_name() == Some(OsStr::new("blue-onyx")))
            .and_then(Path::parent)
            .filter(|build_dir| build_dir.file_name() == Some(OsStr::new("build")))
            .and_then(Path::parent)
    } else {
        None
    }
    .expect("OUT_DIR does not match a supported Cargo package build directory layout");

    let target_root = output_dir
        .parent()
        .expect("Cargo profile output directory must have a target parent");
    if !out_dir.starts_with(target_root) {
        panic!("OUT_DIR escapes Cargo's target directory");
    }

    let output_dir = output_dir.to_path_buf();
    (out_dir, output_dir)
}

fn is_cargo_hash(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|ch| ch.is_ascii_hexdigit())
}

fn subprocess_path(path: &Path) -> String {
    let path = path.to_string_lossy();
    if let Some(path) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{path}")
    } else {
        path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned()
    }
}

fn check_and_download_onnx_source(out_dir: &Path) {
    let onnx_dir = out_dir.join(ONNX_SOURCE.0);
    let zip_path = out_dir.join(format!("{}.zip", ONNX_SOURCE.0));
    let extraction_dir = out_dir.join(format!("{}.extracting", ONNX_SOURCE.0));

    let build_script = if cfg!(windows) {
        onnx_dir.join("build.bat")
    } else {
        onnx_dir.join("build.sh")
    };
    if onnx_dir.exists()
        && (!build_script.exists() || !onnx_dir.join("tools/ci_build/build.py").exists())
    {
        build_warning!("ONNX Runtime source is incomplete, removing it");
        std::fs::remove_dir_all(&onnx_dir).expect("Failed to remove incomplete ONNX source");
    }

    if !onnx_dir.exists() {
        ensure_archive("ONNX Runtime source", ONNX_SOURCE.1, &zip_path);
        build_warning!("Extracting ONNX Runtime source");
        extract_archive("ONNX Runtime source", &zip_path, &extraction_dir);
        std::fs::rename(extraction_dir.join(ONNX_SOURCE.0), &onnx_dir)
            .expect("Failed to move extracted ONNX Runtime source into place");
        std::fs::remove_dir_all(&extraction_dir)
            .expect("Failed to remove ONNX Runtime extraction directory");
    }

    disable_unused_pytorch_probe(&onnx_dir);
}

fn disable_unused_pytorch_probe(onnx_dir: &Path) {
    const PYTORCH_PROBE: &str = r#"have_torch = importlib.util.find_spec("torch")
if have_torch:
    from .pytorch_export_helpers import infer_input_info  # noqa: F401"#;

    for relative_path in [
        "tools/python/util/__init__.py",
        "tools/python/util/__init__append.py",
    ] {
        let file_path = onnx_dir.join(relative_path);
        let contents = std::fs::read_to_string(&file_path)
            .unwrap_or_else(|error| panic!("Failed to read {}: {error}", file_path.display()));

        if contents.contains(PYTORCH_PROBE) {
            std::fs::write(
                &file_path,
                contents.replace(PYTORCH_PROBE, "have_torch = None"),
            )
            .unwrap_or_else(|error| panic!("Failed to patch {}: {error}", file_path.display()));
        } else if !contents.contains("have_torch = None") {
            panic!(
                "ONNX Runtime's PyTorch probe changed; refusing to run an environment-dependent build"
            );
        }
    }
}

fn check_and_download_directml(out_dir: &Path) {
    let directml_dir = out_dir.join(DIRECTML_SOURCE.0);
    let zip_path = out_dir.join(format!("{}.zip", DIRECTML_SOURCE.0));
    let extraction_dir = out_dir.join(format!("{}.extracting", DIRECTML_SOURCE.0));
    let directml_for_build_dir = out_dir.join("directml");
    let required_files = directml_required_files(&directml_dir);

    if directml_dir.exists() && required_files.iter().any(|file| !file.exists()) {
        build_warning!("DirectML source is incomplete, removing it");
        std::fs::remove_dir_all(&directml_dir)
            .expect("Failed to remove incomplete DirectML source");
    }

    if !directml_dir.exists() {
        ensure_archive("DirectML", DIRECTML_SOURCE.1, &zip_path);
        build_warning!("Extracting DirectML");
        extract_archive("DirectML", &zip_path, &extraction_dir);
        std::fs::rename(&extraction_dir, &directml_dir)
            .expect("Failed to move extracted DirectML source into place");
    }

    for file in directml_required_files(&directml_dir) {
        if !file.exists() {
            build_error!("Required DirectML file is missing");
            panic!("DirectML setup incomplete");
        }
    }

    let directml_lib_dir = directml_dir.join("bin/x64-win");
    let directml_include_dir = directml_dir.join("include");
    let directml_lib_path = directml_lib_dir.join("DirectML.lib");
    let directml_dll_path = directml_lib_dir.join("DirectML.dll");
    let directml_include_path = directml_include_dir.join("DirectML.h");
    let directml_config_path = directml_include_dir.join("DirectMLConfig.h");

    let bin_dir = directml_for_build_dir.join("bin");
    let lib_dir = directml_for_build_dir.join("lib");
    let include_dir = directml_for_build_dir.join("include");

    std::fs::create_dir_all(&directml_for_build_dir)
        .expect("Failed to create direct ml for bin directory");
    std::fs::create_dir_all(&bin_dir).expect("Failed to create bin directory");
    std::fs::create_dir_all(&lib_dir).expect("Failed to create lib directory");
    std::fs::create_dir_all(&include_dir).expect("Failed to create include directory");

    std::fs::copy(&directml_lib_path, lib_dir.join("DirectML.lib"))
        .expect("Failed to copy DirectML.lib");
    std::fs::copy(&directml_dll_path, bin_dir.join("DirectML.dll"))
        .expect("Failed to copy DirectML.dll");
    std::fs::copy(&directml_include_path, include_dir.join("DirectML.h"))
        .expect("Failed to copy DirectML.h");
    std::fs::copy(&directml_config_path, include_dir.join("DirectMLConfig.h"))
        .expect("Failed to copy DirectMLConfig.h");

    // Verify files
    let copied_files = [
        lib_dir.join("DirectML.lib"),
        bin_dir.join("DirectML.dll"),
        include_dir.join("DirectML.h"),
        include_dir.join("DirectMLConfig.h"),
    ];

    for file in &copied_files {
        if !file.exists() {
            build_error!("Failed to verify copied DirectML file");
            panic!("DirectML file copy verification failed");
        }
    }

    build_warning!("DirectML files copied and verified successfully");
}

fn directml_required_files(directml_dir: &Path) -> [PathBuf; 4] {
    [
        directml_dir.join("bin/x64-win/DirectML.lib"),
        directml_dir.join("bin/x64-win/DirectML.dll"),
        directml_dir.join("include/DirectML.h"),
        directml_dir.join("include/DirectMLConfig.h"),
    ]
}

fn ensure_archive(name: &str, url: &str, archive_path: &Path) {
    if archive_path.exists() && !archive_is_valid(archive_path) {
        build_warning!("Cached {} archive is invalid, downloading it again", name);
        std::fs::remove_file(archive_path).expect("Failed to remove invalid cached archive");
    }

    if archive_path.exists() {
        return;
    }

    build_warning!("Downloading {}", name);
    let partial_path = archive_path.with_extension("part");
    if partial_path.exists() {
        std::fs::remove_file(&partial_path).expect("Failed to remove partial archive");
    }

    let mut response = reqwest::blocking::get(url)
        .and_then(reqwest::blocking::Response::error_for_status)
        .unwrap_or_else(|error| panic!("Failed to download {name}: {error}"));
    let mut file = File::create(&partial_path).expect("Failed to create partial archive");
    response
        .copy_to(&mut file)
        .unwrap_or_else(|error| panic!("Failed to write {name} archive: {error}"));
    file.sync_all().expect("Failed to sync downloaded archive");
    drop(file);

    if !archive_is_valid(&partial_path) {
        std::fs::remove_file(&partial_path).expect("Failed to remove invalid downloaded archive");
        panic!("Downloaded {name} archive is invalid");
    }

    std::fs::rename(partial_path, archive_path)
        .expect("Failed to move downloaded archive into place");
}

fn archive_is_valid(archive_path: &Path) -> bool {
    File::open(archive_path)
        .ok()
        .and_then(|file| ZipArchive::new(file).ok())
        .is_some()
}

fn extract_archive(name: &str, archive_path: &Path, extraction_dir: &Path) {
    if extraction_dir.exists() {
        std::fs::remove_dir_all(extraction_dir)
            .unwrap_or_else(|error| panic!("Failed to clean {name} extraction directory: {error}"));
    }
    std::fs::create_dir_all(extraction_dir)
        .unwrap_or_else(|error| panic!("Failed to create {name} extraction directory: {error}"));

    let zip_file = File::open(archive_path)
        .unwrap_or_else(|error| panic!("Failed to open {name} archive: {error}"));
    let mut archive = ZipArchive::new(zip_file)
        .unwrap_or_else(|error| panic!("Failed to read {name} archive: {error}"));
    archive
        .extract(extraction_dir)
        .unwrap_or_else(|error| panic!("Failed to extract {name}: {error}"));
}

fn build_onnx(out_dir: &Path) {
    let onnx_dir = out_dir.join(ONNX_SOURCE.0);
    let build_script = if cfg!(windows) {
        onnx_dir.join("build.bat")
    } else {
        onnx_dir.join("build.sh")
    };

    if !build_script.exists() {
        build_error!("ONNX Runtime build script not found");
        panic!("ONNX Runtime build script missing");
    }

    if cfg!(all(
        target_os = "linux",
        feature = "openvino",
        not(feature = "cuda")
    )) {
        patch_openvino_headers(&onnx_dir);
    }

    let mut cmake_extra_defines = vec![
        "onnxruntime_BUILD_UNIT_TESTS=OFF".to_string(),
        "CMAKE_POLICY_VERSION_MINIMUM=3.5".to_string(),
        "FETCHCONTENT_TRY_FIND_PACKAGE_MODE=NEVER".to_string(),
    ];

    let mut build_commands = vec![
        "--config".to_string(),
        get_build_config().to_string(),
        "--build_shared_lib".to_string(),
        "--parallel".to_string(),
        num_cpus::get_physical().to_string(),
        "--compile_no_warning_as_error".to_string(),
        "--skip_submodule_sync".to_string(),
        "--skip_tests".to_string(),
        "--no_telemetry".to_string(),
        "--enable_lto".to_string(),
    ];

    // ONNX Runtime 1.32's CUDA LLM attention sources use definitions from
    // contrib ops even in an inference-only build.
    if !cfg!(all(target_os = "linux", feature = "cuda")) {
        build_commands.push("--disable_contrib_ops".to_string());
    }

    if cfg!(windows) {
        if let Ok(cmake_generator) = env::var("ONNX_CMAKE_GENERATOR")
            && !cmake_generator.is_empty()
        {
            build_commands.extend(["--cmake_generator".to_string(), cmake_generator]);
        }

        // Enable DirectML on Windows
        build_commands.extend([
            "--enable_msvc_static_runtime".to_string(),
            "--use_dml".to_string(),
            "--dml_path".to_string(),
            subprocess_path(&out_dir.join("directml")),
        ]);
    } else if cfg!(target_os = "macos") {
        // Enable Core ML on macOS
        build_commands.push("--use_coreml".to_string());
    } else if cfg!(all(target_os = "linux", feature = "cuda")) {
        let cuda_home = env::var("CUDA_HOME").unwrap_or_else(|_| "/usr/local/cuda".to_string());
        let cudnn_home = env::var("CUDNN_HOME").unwrap_or_else(|_| "/usr".to_string());
        build_commands.extend([
            "--use_cuda".to_string(),
            "--cuda_home".to_string(),
            cuda_home,
            "--cudnn_home".to_string(),
            cudnn_home,
        ]);
        if let Ok(architectures) = env::var("BLUE_ONYX_CUDA_ARCHITECTURES")
            && !architectures.is_empty()
        {
            cmake_extra_defines.push(format!("CMAKE_CUDA_ARCHITECTURES={architectures}"));
        }
    } else if cfg!(all(target_os = "linux", feature = "openvino")) {
        build_commands.extend(["--use_openvino".to_string(), "GPU".to_string()]);
    }

    build_commands.push("--cmake_extra_defines".to_string());
    build_commands.extend(cmake_extra_defines);

    build_warning!("Running ONNX Runtime build script");
    let status = Command::new(build_script)
        .args(&build_commands)
        .current_dir(&onnx_dir)
        .status()
        .expect("Failed to execute ONNX Runtime build script");

    if !status.success() {
        build_error!("ONNX Runtime build failed with status: {}", status);
        panic!("ONNX Runtime build failed");
    } else {
        build_warning!("ONNX Runtime build completed successfully");
    }
}

fn patch_openvino_headers(onnx_dir: &Path) {
    // ONNX Runtime 1.32's OpenVINO provider omits two required standard-library
    // headers. Keep this source-build path aligned with the compatibility patch
    // in Dockerfile.openvino.
    for (relative_path, header) in [
        (
            "onnxruntime/core/providers/openvino/backend_manager.cc",
            "charconv",
        ),
        (
            "onnxruntime/core/providers/openvino/exceptions.h",
            "charconv",
        ),
        (
            "onnxruntime/core/providers/openvino/ov_bin_manager.h",
            "optional",
        ),
        (
            "onnxruntime/core/providers/openvino/ov_shared_context.h",
            "optional",
        ),
    ] {
        let path = onnx_dir.join(relative_path);
        let include = format!("#include <{header}>");
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("Failed to read {}: {error}", path.display()));
        if source.lines().any(|line| line.trim() == include) {
            continue;
        }
        std::fs::write(&path, format!("{include}\n{source}"))
            .unwrap_or_else(|error| panic!("Failed to patch {}: {error}", path.display()));
    }
}
