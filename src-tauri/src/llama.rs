//! Locates or installs the `llama-server` program used to run local models.
//!
//! Jerry ships no model engine of its own. On first launch this module checks
//! the app data directory for an existing `llama-server`; if there isn't one it
//! downloads the current CPU build from the official llama.cpp GitHub releases
//! and unpacks it next to the app's data.
//!
//! The module deliberately depends only on `std` plus the small set of crates
//! declared for the app. It never panics: every failure becomes a
//! human-readable `Err(String)`.

use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::Duration;

use flate2::read::GzDecoder;
use serde::Deserialize;

const RELEASES_URL: &str = "https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=10";
const USER_AGENT: &str = "jerry-ai-desktop";
const MAX_SEARCH_DEPTH: usize = 12;

/// Asset name fragments that never identify a plain CPU build.
const EXCLUDED_ASSET_MARKERS: &[&str] = &[
    "cuda",
    "rocm",
    "vulkan",
    "sycl",
    "openvino",
    "snapdragon",
    "s390x",
    "nightly-tag",
];

/// A located `llama-server` executable.
#[derive(Clone, Debug)]
pub struct LlamaBinary {
    /// Full path to the executable (`llama-server.exe` on Windows).
    pub path: PathBuf,
    /// Directory containing the executable and its shared libraries.
    pub bin_dir: PathBuf,
}

#[derive(Debug, Deserialize)]
struct Release {
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

/// Search `<app_data_dir>/llama` recursively for `llama-server` or
/// `llama-server.exe`.
pub fn find_existing(app_data_dir: &Path) -> Option<LlamaBinary> {
    let llama_root = app_data_dir.join("llama");
    let path = find_binary_in(&llama_root)?;
    let bin_dir = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| llama_root.clone());
    Some(LlamaBinary { path, bin_dir })
}

/// Ensure `llama-server` is available, downloading and extracting the correct
/// CPU build when it is missing.
pub async fn ensure_llama_server(app_data_dir: &Path) -> Result<LlamaBinary, String> {
    if let Some(existing) = find_existing(app_data_dir) {
        return Ok(existing);
    }

    let llama_root = app_data_dir.join("llama");
    let download_dir = llama_root.join("download");
    fs::create_dir_all(&download_dir)
        .map_err(|err| format!("Couldn't prepare a place to store the model engine. ({err})"))?;

    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(|err| format!("Couldn't reach the internet to fetch the model engine. ({err})"))?;

    // GitHub's unauthenticated API allows very few requests per hour per
    // IP, and hosted runners share their IPs with every other project —
    // the engine lookup was answered with 403 "rate limit exceeded" on
    // the first CI run. Send a token when one is available (CI always has
    // one); locally the variable is absent and the request stays
    // unauthenticated, exactly as before.
    let mut request = client
        .get(RELEASES_URL)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json");
    if let Ok(token) = std::env::var("GITHUB_TOKEN") {
        if !token.is_empty() {
            request = request.bearer_auth(token);
        }
    }

    let response = request
        .send()
        .await
        .map_err(|err| format!("Couldn't reach the internet to fetch the model engine. ({err})"))?
        .error_for_status()
        .map_err(|err| format!("Couldn't reach the internet to fetch the model engine. ({err})"))?;

    let releases: Vec<Release> = response
        .json()
        .await
        .map_err(|err| format!("Couldn't read the list of available engine builds. ({err})"))?;

    let asset = releases
        .iter()
        .flat_map(|release| release.assets.iter())
        .find(|asset| asset_matches(&asset.name, std::env::consts::OS, std::env::consts::ARCH))
        .ok_or_else(|| "No compatible engine build was found for this computer.".to_string())?;

    let file_name = Path::new(&asset.name)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| is_safe_entry_path(name))
        .ok_or_else(|| "The model engine download had an unexpected file name.".to_string())?;
    let archive_path = download_dir.join(file_name);

    let response = client
        .get(&asset.browser_download_url)
        .send()
        .await
        .map_err(|err| format!("Couldn't download the model engine. ({err})"))?
        .error_for_status()
        .map_err(|err| format!("Couldn't download the model engine. ({err})"))?;
    let bytes = response
        .bytes()
        .await
        .map_err(|err| format!("Couldn't download the model engine. ({err})"))?;

    if bytes.is_empty() {
        return Err("The model engine download came back empty. Please try again.".to_string());
    }

    fs::write(&archive_path, &bytes)
        .map_err(|err| format!("Couldn't save the model engine. ({err})"))?;

    let extraction = if file_name.ends_with(".tar.gz") {
        extract_tar_gz(&archive_path, &llama_root)
    } else if file_name.ends_with(".zip") {
        extract_zip(&archive_path, &llama_root)
    } else {
        Err("The downloaded engine file is not a supported archive.".to_string())
    };

    // The archive is no longer needed whether extraction succeeded or not.
    let _ = fs::remove_file(&archive_path);

    extraction?;

    let found = find_existing(app_data_dir).ok_or_else(|| {
        "The model engine was downloaded but couldn't be found afterward. Please try again."
            .to_string()
    })?;

    make_executable(&found.path)?;

    Ok(found)
}

/// Decide whether a GitHub release asset is the CPU build for `os` and `arch`.
///
/// `os` is one of `"linux"`, `"macos"`, `"windows"`; `arch` is one of
/// `"x86_64"` or `"aarch64"`.
pub(crate) fn asset_matches(asset_name: &str, os: &str, arch: &str) -> bool {
    let name = asset_name.to_ascii_lowercase();

    if name.is_empty()
        || EXCLUDED_ASSET_MARKERS
            .iter()
            .any(|marker| name.contains(marker))
    {
        return false;
    }

    // Split on separators so that `arm64` never matches `x64` as a substring.
    let tokens: Vec<&str> = name
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|token| !token.is_empty())
        .collect();
    let has = |wanted: &str| tokens.contains(&wanted);

    let os_matches = match os {
        "linux" => has("ubuntu") || has("linux"),
        "macos" => has("macos") || has("darwin") || has("osx"),
        "windows" => has("win") || has("windows"),
        _ => return false,
    };
    if !os_matches {
        return false;
    }

    let arch_matches = match arch {
        "x86_64" => has("x64") || has("x86_64") || has("amd64"),
        "aarch64" => has("arm64") || has("aarch64"),
        _ => return false,
    };
    if !arch_matches {
        return false;
    }

    match os {
        "linux" | "macos" => name.ends_with(".tar.gz"),
        "windows" => name.ends_with(".zip") && has("cpu"),
        _ => false,
    }
}

/// Reproduce the containment checks used while unpacking archives.
///
/// Rejects absolute paths, `..` traversal and Windows drive/UNC prefixes while
/// accepting ordinary relative entries such as `build/bin/llama-server`.
pub(crate) fn is_safe_entry_path(raw: &str) -> bool {
    if raw.is_empty() || raw.contains('\0') {
        return false;
    }

    // Treat backslashes as separators so Windows-style archives are checked on
    // every platform.
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') || normalized.starts_with("//") {
        return false;
    }

    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        return false;
    }

    let mut has_component = false;
    for segment in normalized.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return false;
        }
        has_component = true;
    }

    has_component
}

fn is_binary_name(name: &str) -> bool {
    name == "llama-server" || name == "llama-server.exe"
}

fn find_binary_in(root: &Path) -> Option<PathBuf> {
    if !root.is_dir() {
        return None;
    }

    let mut pending = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = pending.pop() {
        if depth > MAX_SEARCH_DEPTH {
            continue;
        }

        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };

        for entry in entries.flatten() {
            let path = entry.path();
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(_) => continue,
            };

            if file_type.is_dir() {
                pending.push((path, depth + 1));
            } else if file_type.is_file() || file_type.is_symlink() {
                let matches = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(is_binary_name)
                    .unwrap_or(false);
                if matches {
                    return Some(path);
                }
            }
        }
    }

    None
}

fn extract_tar_gz(archive_path: &Path, dest: &Path) -> Result<(), String> {
    let file = File::open(archive_path)
        .map_err(|err| format!("Couldn't open the downloaded engine file. ({err})"))?;
    let decoder = GzDecoder::new(BufReader::new(file));
    let mut archive = tar::Archive::new(decoder);

    let entries = archive
        .entries()
        .map_err(|err| format!("Couldn't read the downloaded engine file. ({err})"))?;

    for entry in entries {
        // Skip individual damaged entries; a valid binary can still be found.
        let mut entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };

        let path = match entry.path() {
            Ok(path) => path.into_owned(),
            Err(_) => continue,
        };

        if !is_safe_entry_path(&path.to_string_lossy()) {
            continue;
        }

        // `unpack_in` refuses entries whose resolved path escapes `dest`.
        let _ = entry.unpack_in(dest);
    }

    Ok(())
}

fn extract_zip(archive_path: &Path, dest: &Path) -> Result<(), String> {
    let file = File::open(archive_path)
        .map_err(|err| format!("Couldn't open the downloaded engine file. ({err})"))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|err| format!("Couldn't read the downloaded engine file. ({err})"))?;

    for index in 0..archive.len() {
        let mut entry = match archive.by_index(index) {
            Ok(entry) => entry,
            Err(_) => continue,
        };

        let enclosed = match entry.enclosed_name() {
            Some(path) => path,
            None => continue,
        };

        if !is_safe_entry_path(&enclosed.to_string_lossy()) {
            continue;
        }

        let out_path = dest.join(&enclosed);

        if entry.is_dir() {
            let _ = fs::create_dir_all(&out_path);
            continue;
        }

        if let Some(parent) = out_path.parent() {
            if fs::create_dir_all(parent).is_err() {
                continue;
            }
        }

        let mut out = match File::create(&out_path) {
            Ok(file) => file,
            Err(_) => continue,
        };

        if std::io::copy(&mut entry, &mut out).is_err() {
            continue;
        }

        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&out_path, fs::Permissions::from_mode(mode));
        }
    }

    Ok(())
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;

    let mut permissions = fs::metadata(path)
        .map_err(|err| format!("Couldn't prepare the model engine to run. ({err})"))?
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions)
        .map_err(|err| format!("Couldn't prepare the model engine to run. ({err})"))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after the Unix epoch")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "jerry-llama-{label}-{}-{unique}",
            std::process::id()
        ))
    }

    /// Downloads a real llama.cpp release from GitHub. Ignored by default so
    /// offline test runs stay fast; run explicitly with
    /// `cargo test live_download -- --ignored`.
    #[test]
    #[ignore = "downloads a real llama.cpp release from GitHub"]
    fn live_download_installs_and_locates_the_server() {
        let root = temp_root("live");
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let binary = runtime
            .block_on(ensure_llama_server(&root))
            .expect("engine download should succeed");
        assert!(binary.path.exists(), "downloaded binary should exist");
        assert!(
            binary
                .path
                .file_name()
                .map(|name| name.to_string_lossy().starts_with("llama-server"))
                .unwrap_or(false),
            "expected llama-server, got {}",
            binary.path.display()
        );
        assert!(find_existing(&root).is_some());
        let download_dir = root.join("llama").join("download");
        let leftovers: Vec<_> = fs::read_dir(&download_dir)
            .map(|entries| entries.flatten().map(|entry| entry.file_name()).collect())
            .unwrap_or_default();
        assert!(
            leftovers.is_empty(),
            "download folder should be empty after extraction, found {leftovers:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn matches_verified_cpu_assets() {
        assert!(asset_matches(
            "llama-b100-bin-ubuntu-x64.tar.gz",
            "linux",
            "x86_64"
        ));
        assert!(asset_matches(
            "llama-b100-bin-ubuntu-arm64.tar.gz",
            "linux",
            "aarch64"
        ));
        assert!(asset_matches(
            "llama-b100-bin-macos-arm64.tar.gz",
            "macos",
            "aarch64"
        ));
        assert!(asset_matches(
            "llama-b100-bin-win-cpu-x64.zip",
            "windows",
            "x86_64"
        ));
        assert!(asset_matches(
            "llama-b100-bin-win-cpu-arm64.zip",
            "windows",
            "aarch64"
        ));
    }

    #[test]
    fn rejects_accelerator_and_unknown_assets() {
        for marker in [
            "cuda",
            "rocm",
            "vulkan",
            "sycl",
            "openvino",
            "snapdragon",
            "s390x",
        ] {
            let linux_name = format!("llama-b100-bin-ubuntu-{marker}-x64.tar.gz");
            let windows_name = format!("llama-b100-bin-win-{marker}-x64.zip");
            assert!(
                !asset_matches(&linux_name, "linux", "x86_64"),
                "unexpectedly matched {linux_name}"
            );
            assert!(
                !asset_matches(&windows_name, "windows", "x86_64"),
                "unexpectedly matched {windows_name}"
            );
        }

        assert!(!asset_matches("nightly-tag.txt", "linux", "x86_64"));
        assert!(!asset_matches(
            "llama-b100-bin-win-cuda-cu12-x64.zip",
            "windows",
            "x86_64"
        ));
    }

    #[test]
    fn rejects_mismatched_os_and_arch() {
        assert!(!asset_matches(
            "llama-b100-bin-ubuntu-arm64.tar.gz",
            "linux",
            "x86_64"
        ));
        assert!(!asset_matches(
            "llama-b100-bin-ubuntu-x64.tar.gz",
            "linux",
            "aarch64"
        ));
        assert!(!asset_matches(
            "llama-b100-bin-macos-arm64.tar.gz",
            "linux",
            "aarch64"
        ));
        assert!(!asset_matches(
            "llama-b100-bin-win-cpu-x64.zip",
            "linux",
            "x86_64"
        ));
        assert!(!asset_matches(
            "llama-b100-bin-win-cpu-x64.zip",
            "windows",
            "aarch64"
        ));
        assert!(!asset_matches(
            "llama-b100-bin-ubuntu-x64.tar.gz",
            "windows",
            "x86_64"
        ));
    }

    #[test]
    fn rejects_unsafe_archive_paths() {
        assert!(!is_safe_entry_path("../evil"));
        assert!(!is_safe_entry_path("/etc/passwd"));
        assert!(!is_safe_entry_path(r"C:\evil"));
        assert!(!is_safe_entry_path("build/../../evil"));
        assert!(!is_safe_entry_path(r"..\evil"));
        assert!(!is_safe_entry_path(""));
        assert!(is_safe_entry_path("build/bin/llama-server"));
        assert!(is_safe_entry_path("llama-b100/llama-server.exe"));
    }

    #[test]
    fn finds_a_binary_nested_in_an_extracted_release() {
        let root = temp_root("find");
        let bin_dir = root
            .join("llama")
            .join("llama-b100-bin")
            .join("build")
            .join("bin");
        fs::create_dir_all(&bin_dir).expect("create test directory");
        let binary = bin_dir.join(if cfg!(windows) {
            "llama-server.exe"
        } else {
            "llama-server"
        });
        fs::write(&binary, b"test").expect("write fake binary");

        let found = find_existing(&root).expect("binary should be found");
        assert_eq!(found.path, binary);
        assert_eq!(found.bin_dir, bin_dir);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn returns_none_when_no_binary_exists() {
        let root = temp_root("empty");
        assert!(find_existing(&root).is_none());
        let _ = fs::remove_dir_all(&root);
    }
}
