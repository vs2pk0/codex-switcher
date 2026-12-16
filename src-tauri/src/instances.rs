use chrono::Utc;
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::thread;
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows::discover as windows_desktop_executable;

pub const DEFAULT_INSTANCE_ID: &str = "default";
const INSTANCES_FILE: &str = "codex-instances.json";
const OPENCODEX_SECTION_MARKER: &str = "# Auto-injected by opencodex";
const OPENCODEX_JOURNAL_FILE: &str = "opencodex-journal.json";
static INSTANCE_OPERATION_LOCK: Mutex<()> = Mutex::new(());

fn try_instance_operation_lock(lock: &Mutex<()>) -> Result<MutexGuard<'_, ()>, String> {
    // Session repair can hold this guard for minutes. A synchronous command must
    // reject overlapping work instead of blocking the desktop event loop.
    lock.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => {
            "正在处理 Codex 实例操作，请等待当前切换或修复完成后重试".to_string()
        }
        TryLockError::Poisoned(_) => "Codex 实例操作锁已损坏".to_string(),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct StoredCodexInstance {
    id: String,
    name: String,
    codex_home: String,
    electron_data: String,
    app_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    retired_data_paths: Vec<String>,
    created_at: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexInstance {
    pub id: String,
    pub name: String,
    pub codex_home: String,
    pub electron_data: String,
    pub app_path: String,
    pub workspace: Option<String>,
    pub created_at: i64,
    pub is_default: bool,
    pub running: bool,
    pub pid: Option<u32>,
    pub open_codex_connected: bool,
    /// config.toml 的 model_provider 是否指向本地 API 服务（CLIProxyAPI）。
    pub api_service_connected: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexInstanceCapabilities {
    pub managed_instances_supported: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CodexInstanceLocation {
    pub id: String,
    pub name: String,
    pub codex_home: PathBuf,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeleteCodexInstanceResult {
    pub instance_id: String,
    pub instance_name: String,
    pub deleted_paths: Vec<String>,
    pub deleted_backup_count: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveCodexInstanceInput {
    pub id: Option<String>,
    pub name: String,
    pub codex_home: Option<String>,
    pub electron_data: Option<String>,
    pub app_path: Option<String>,
    pub workspace: Option<String>,
}

fn instances_path() -> PathBuf {
    crate::switcher_config_data_dir().join(INSTANCES_FILE)
}

fn default_codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".codex")))
        .unwrap_or_else(|| PathBuf::from(".codex"))
}

fn default_electron_data() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")))
        .join("Codex")
}

#[cfg(windows)]
pub(crate) fn default_desktop_app_path() -> PathBuf {
    default_app_path()
}

fn default_app_path() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        for candidate in ["/Applications/ChatGPT.app", "/Applications/Codex.app"] {
            let path = PathBuf::from(candidate);
            if path.is_dir() {
                return path;
            }
        }
        PathBuf::from("/Applications/ChatGPT.app")
    }
    #[cfg(target_os = "windows")]
    {
        windows_desktop_executable().unwrap_or_else(|| PathBuf::from("Codex.exe"))
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        PathBuf::from("codex")
    }
}

fn default_instance() -> StoredCodexInstance {
    StoredCodexInstance {
        id: DEFAULT_INSTANCE_ID.to_string(),
        name: "系统默认实例".to_string(),
        codex_home: default_codex_home().to_string_lossy().to_string(),
        electron_data: default_electron_data().to_string_lossy().to_string(),
        app_path: default_app_path().to_string_lossy().to_string(),
        workspace: None,
        retired_data_paths: Vec::new(),
        created_at: 0,
    }
}

fn managed_instances_supported() -> bool {
    cfg!(any(target_os = "macos", target_os = "windows"))
}

fn managed_instances_unavailable_error() -> String {
    "Codex 多开目前仅支持 macOS 和 Windows".to_string()
}

fn read_stored_instances() -> Result<Vec<StoredCodexInstance>, String> {
    let path = instances_path();
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let content =
        fs::read_to_string(&path).map_err(|error| format!("读取 Codex 实例配置失败：{error}"))?;
    let instances = serde_json::from_str::<Vec<StoredCodexInstance>>(&content)
        .map_err(|error| format!("解析 Codex 实例配置失败：{error}"))?;
    Ok(instances
        .into_iter()
        .filter(|instance| instance.id != DEFAULT_INSTANCE_ID)
        .collect())
}

fn write_stored_instances(instances: &[StoredCodexInstance]) -> Result<(), String> {
    let path = instances_path();
    let parent = path
        .parent()
        .ok_or_else(|| "Codex 实例配置目录无效".to_string())?;
    fs::create_dir_all(parent).map_err(|error| format!("创建实例配置目录失败：{error}"))?;
    let temporary = parent.join(format!(".{INSTANCES_FILE}.{}.tmp", std::process::id()));
    let bytes = serde_json::to_vec_pretty(instances)
        .map_err(|error| format!("生成 Codex 实例配置失败：{error}"))?;
    fs::write(&temporary, bytes).map_err(|error| format!("写入 Codex 实例配置失败：{error}"))?;
    fs::rename(&temporary, &path).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        format!("保存 Codex 实例配置失败：{error}")
    })
}

fn clean_required(value: Option<String>, label: &str) -> Result<String, String> {
    let value = value.unwrap_or_default().trim().to_string();
    if value.is_empty() {
        Err(format!("{label}不能为空"))
    } else {
        Ok(value)
    }
}

fn absolute_directory(value: String, label: &str, create: bool) -> Result<String, String> {
    let path = PathBuf::from(&value);
    if !path.is_absolute() {
        return Err(format!("{label}必须使用绝对路径"));
    }
    if create {
        fs::create_dir_all(&path).map_err(|error| format!("创建{label}失败：{error}"))?;
    }
    if !path.is_dir() {
        return Err(format!("{label}不是有效目录：{}", path.display()));
    }
    fs::canonicalize(&path)
        .map(|path| path.to_string_lossy().to_string())
        .map_err(|error| format!("解析{label}失败：{error}"))
}

fn normalize_optional_directory(
    value: Option<String>,
    label: &str,
) -> Result<Option<String>, String> {
    let Some(value) = value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    else {
        return Ok(None);
    };
    absolute_directory(value, label, false).map(Some)
}

fn make_instance_id() -> String {
    let suffix: u32 = rand::thread_rng().gen();
    format!("instance-{}-{suffix:08x}", Utc::now().timestamp_millis())
}

fn validate_instance_id(id: &str) -> Result<(), String> {
    if id.len() > 128
        || id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err("实例 ID 格式无效".to_string());
    }
    Ok(())
}

pub(crate) fn default_profile_root(id: &str) -> PathBuf {
    crate::switcher_data_dir().join("instances").join(id)
}

/// A headless instance needs only an isolated Codex home, never an Electron
/// launch, desktop restart, or changes to any user-managed desktop instance.
pub(crate) fn acp_instance(root: &Path, key: &str) -> Result<CodexInstanceLocation, String> {
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("无效的 ACP 账号编号".into());
    }
    let dir = root.join("instances").join(key);
    let home = dir.join("codex");
    let canonical =
        |path: &Path| fs::canonicalize(path).map_err(|_| "ACP 实例目录不可用".to_string());
    if canonical(&home)? != canonical(root)?.join("instances").join(key).join("codex")
        || root.is_symlink()
        || home.join("auth.json").is_symlink()
        || home.join("config.toml").is_symlink()
    {
        return Err("ACP 实例目录不能重定向".into());
    }
    let isolated = canonical(&dir)?;
    for instance in std::iter::once(default_instance()).chain(read_stored_instances()?) {
        for path in [&instance.codex_home, &instance.electron_data] {
            if paths_overlap(
                &isolated,
                &normalize_stored_path(Path::new(path), "实例目录")?,
            ) {
                return Err("ACP 目录与桌面实例重叠".into());
            }
        }
    }
    Ok(CodexInstanceLocation {
        id: format!("acp-{key}"),
        name: "ACP 会话".into(),
        codex_home: home,
    })
}

fn normalize_input(input: SaveCodexInstanceInput) -> Result<StoredCodexInstance, String> {
    let id = input
        .id
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(make_instance_id);
    validate_instance_id(&id)?;
    if id == DEFAULT_INSTANCE_ID {
        return Err("系统默认实例不能修改".to_string());
    }
    let name = input.name.trim().to_string();
    if name.is_empty() {
        return Err("实例名称不能为空".to_string());
    }
    let root = default_profile_root(&id);
    let codex_home = absolute_directory(
        input
            .codex_home
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| root.join("codex-home").to_string_lossy().to_string()),
        "Codex Home",
        true,
    )?;
    let electron_data = absolute_directory(
        input
            .electron_data
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| root.join("electron-data").to_string_lossy().to_string()),
        "桌面数据目录",
        true,
    )?;
    if codex_home == electron_data {
        return Err("Codex Home 与桌面数据目录不能相同".to_string());
    }
    let app_path = clean_required(
        input
            .app_path
            .or_else(|| Some(default_app_path().to_string_lossy().to_string())),
        "官方 App 路径",
    )?;
    #[cfg(windows)]
    let app_path = windows::executable(&app_path)?
        .to_string_lossy()
        .to_string();
    let app = PathBuf::from(&app_path);
    if !app.is_absolute() || (cfg!(windows) && !app.is_file()) || (!cfg!(windows) && !app.is_dir())
    {
        return Err(format!("官方 App 路径无效：{}", app.display()));
    }
    let app_path = fs::canonicalize(app)
        .map_err(|error| format!("解析官方 App 路径失败：{error}"))?
        .to_string_lossy()
        .to_string();
    ensure_isolated_desktop_data_supported(&app_path)?;
    let workspace = normalize_optional_directory(input.workspace, "工作区")?;
    Ok(StoredCodexInstance {
        id,
        name,
        codex_home,
        electron_data,
        app_path,
        workspace,
        retired_data_paths: Vec::new(),
        created_at: Utc::now().timestamp(),
    })
}

fn validate_unique(
    candidate: &StoredCodexInstance,
    existing: &[StoredCodexInstance],
) -> Result<(), String> {
    let managed_root = default_profile_root(&candidate.id);
    for (path, label) in std::iter::once((&candidate.codex_home, "Codex Home"))
        .chain(std::iter::once((&candidate.electron_data, "桌面数据目录")))
        .chain(
            candidate
                .retired_data_paths
                .iter()
                .map(|path| (path, "历史实例数据目录")),
        )
    {
        let path = normalize_stored_path(Path::new(path), label)?;
        validate_owned_data_target(&path, candidate, existing, &managed_root)?;
    }
    Ok(())
}

fn normalize_stored_path(path: &Path, label: &str) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err(format!("{label}必须使用绝对路径"));
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        return Err(format!("{label}不能包含 . 或 .. 路径段"));
    }
    if path.exists() {
        fs::canonicalize(path).map_err(|error| format!("解析{label}失败：{error}"))
    } else {
        Ok(path.to_path_buf())
    }
}

fn paths_overlap(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    let (left, right) = (
        PathBuf::from(windows::application_path(&left.to_string_lossy()).to_lowercase()),
        PathBuf::from(windows::application_path(&right.to_string_lossy()).to_lowercase()),
    );
    left == right || left.starts_with(&right) || right.starts_with(&left)
}

fn normal_component_count(path: &Path) -> usize {
    path.components()
        .filter(|component| matches!(component, Component::Normal(_)))
        .count()
}

fn validate_owned_data_target(
    target: &Path,
    instance: &StoredCodexInstance,
    existing: &[StoredCodexInstance],
    managed_root: &Path,
) -> Result<(), String> {
    if normal_component_count(target) < 3 {
        return Err(format!(
            "实例数据目录范围过大，拒绝使用：{}",
            target.display()
        ));
    }

    if let Some(home) = dirs::home_dir() {
        let home = normalize_stored_path(&home, "用户目录")?;
        if target == home || home.starts_with(target) {
            return Err(format!(
                "实例数据目录不能等于或包含用户目录：{}",
                target.display()
            ));
        }
    }

    let switcher_root = normalize_stored_path(&crate::switcher_data_dir(), "应用数据目录")?;
    let normalized_managed_root = normalize_stored_path(managed_root, "实例托管目录")?;
    let inside_managed_root = target == managed_root
        || target.starts_with(managed_root)
        || target == normalized_managed_root
        || target.starts_with(&normalized_managed_root);
    if !inside_managed_root && paths_overlap(target, &switcher_root) {
        return Err(format!(
            "自定义实例目录不能占用 Codex Switcher 的共享数据目录：{}",
            target.display()
        ));
    }

    let default = default_instance();
    for (protected, label) in [
        (&default.codex_home, "系统默认 Codex Home"),
        (&default.electron_data, "系统默认桌面数据目录"),
    ] {
        let protected = normalize_stored_path(Path::new(protected), label)?;
        if paths_overlap(target, &protected) {
            return Err(format!(
                "实例数据目录不能与{label}重叠：{}",
                target.display()
            ));
        }
    }

    for owner in std::iter::once(instance)
        .chain(std::iter::once(&default))
        .chain(existing.iter())
    {
        for (protected, label) in [
            (Some(owner.app_path.as_str()), "官方 App"),
            (owner.workspace.as_deref(), "工作区"),
        ] {
            let Some(protected) = protected else {
                continue;
            };
            let protected = Path::new(protected);
            // With no detected installation, the default's placeholder is not
            // a filesystem location. A manually selected desktop is still valid.
            if owner.id == DEFAULT_INSTANCE_ID && label == "官方 App" && !protected.is_absolute()
            {
                continue;
            }
            #[cfg(windows)]
            let protected = if label == "官方 App" {
                protected
                    .parent()
                    .ok_or_else(|| "官方 App 目录无效".to_string())?
            } else {
                protected
            };
            let protected = normalize_stored_path(protected, label)?;
            if paths_overlap(target, &protected) {
                return Err(format!(
                    "实例数据目录不能与实例“{}”的{label}重叠：{}",
                    owner.name,
                    target.display()
                ));
            }
        }

        if owner.id == instance.id {
            continue;
        }
        for (other_path, label) in std::iter::once((&owner.codex_home, "Codex Home"))
            .chain(std::iter::once((&owner.electron_data, "桌面数据目录")))
            .chain(
                owner
                    .retired_data_paths
                    .iter()
                    .map(|path| (path, "历史实例数据目录")),
            )
        {
            let other_path = normalize_stored_path(Path::new(other_path), label)?;
            if paths_overlap(target, &other_path) {
                return Err(format!(
                    "实例数据目录不能与实例“{}”的数据目录重叠：{}",
                    owner.name,
                    target.display()
                ));
            }
        }
    }
    Ok(())
}

fn instance_deletion_roots(
    instance: &StoredCodexInstance,
    existing: &[StoredCodexInstance],
) -> Result<Vec<PathBuf>, String> {
    validate_instance_id(&instance.id)?;
    let instances_root = crate::switcher_data_dir().join("instances");
    let managed_root = default_profile_root(&instance.id);
    if managed_root.parent() != Some(instances_root.as_path()) {
        return Err("实例托管目录校验失败，已拒绝删除".to_string());
    }

    let mut candidates = vec![managed_root.clone()];
    for (value, label) in std::iter::once((&instance.codex_home, "Codex Home"))
        .chain(std::iter::once((&instance.electron_data, "桌面数据目录")))
        .chain(
            instance
                .retired_data_paths
                .iter()
                .map(|path| (path, "历史实例数据目录")),
        )
    {
        candidates.push(normalize_stored_path(Path::new(value), label)?);
    }
    for target in &candidates {
        validate_owned_data_target(target, instance, existing, &managed_root)?;
    }

    candidates.sort_by_key(|path| normal_component_count(path));
    let mut roots = Vec::<PathBuf>::new();
    for candidate in candidates {
        if !roots.iter().any(|root| candidate.starts_with(root)) {
            roots.push(candidate);
        }
    }
    Ok(roots)
}

fn short_path_hash(path: &Path) -> String {
    let digest = Sha256::digest(path.to_string_lossy().as_bytes());
    digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .take(12)
        .collect()
}

fn remove_owned_path(path: &Path) -> Result<bool, String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("读取待删除数据失败（{}）：{error}", path.display())),
    };
    let result = if metadata.is_dir() && !metadata.file_type().is_symlink() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    result
        .map(|_| true)
        .map_err(|error| format!("删除实例数据失败（{}）：{error}", path.display()))
}

fn session_backup_source_instance_id(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    let mut manifest = archive.by_name("backup.json").ok()?;
    if manifest.size() > 1024 * 1024 {
        return None;
    }
    let mut content = String::new();
    manifest.read_to_string(&mut content).ok()?;
    serde_json::from_str::<serde_json::Value>(&content)
        .ok()?
        .pointer("/sourceInstance/id")?
        .as_str()
        .map(str::to_string)
}

fn attributed_session_backups(instance_id: &str) -> Result<Vec<PathBuf>, String> {
    let backup_dir = crate::switcher_data_dir().join("session");
    let entries = match fs::read_dir(&backup_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("读取会话备份目录失败：{error}")),
    };
    let mut backups = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("读取会话备份失败：{error}"))?;
        let path = entry.path();
        if !entry
            .file_type()
            .map_err(|error| format!("读取会话备份类型失败：{error}"))?
            .is_file()
            || path.extension().and_then(|value| value.to_str()) != Some("zip")
        {
            continue;
        }
        if session_backup_source_instance_id(&path).as_deref() == Some(instance_id) {
            backups.push(path);
        }
    }
    Ok(backups)
}

fn collect_session_path_hashes(codex_home: &Path) -> Result<HashSet<String>, String> {
    let mut hashes = HashSet::new();
    let mut pending = ["sessions", "archived_sessions"]
        .into_iter()
        .map(|name| codex_home.join(name))
        .collect::<Vec<_>>();
    while let Some(directory) = pending.pop() {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!(
                    "读取实例会话目录失败（{}）：{error}",
                    directory.display()
                ))
            }
        };
        for entry in entries {
            let entry = entry.map_err(|error| format!("读取实例会话文件失败：{error}"))?;
            let file_type = entry
                .file_type()
                .map_err(|error| format!("读取实例会话文件类型失败：{error}"))?;
            if file_type.is_dir() {
                pending.push(entry.path());
            } else if file_type.is_file()
                && entry.path().extension().and_then(|value| value.to_str()) == Some("jsonl")
            {
                hashes.insert(short_path_hash(&entry.path()));
            }
        }
    }
    collect_trashed_session_path_hashes(codex_home, &mut hashes)?;
    Ok(hashes)
}

fn collect_trashed_session_path_hashes(
    codex_home: &Path,
    hashes: &mut HashSet<String>,
) -> Result<(), String> {
    let trash_hash = short_path_hash(codex_home);
    let trash_dirs = [
        crate::switcher_data_dir()
            .join("session-trash")
            .join(trash_hash),
        codex_home.join(".codex-switcher").join("session-trash"),
    ];
    for trash_dir in trash_dirs {
        let entries = match fs::read_dir(&trash_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!(
                    "读取实例会话回收站失败（{}）：{error}",
                    trash_dir.display()
                ))
            }
        };
        for entry in entries {
            let entry = entry.map_err(|error| format!("读取会话回收站记录失败：{error}"))?;
            if !entry
                .file_type()
                .map_err(|error| format!("读取会话回收站记录类型失败：{error}"))?
                .is_file()
                || entry.path().extension().and_then(|value| value.to_str()) != Some("json")
            {
                continue;
            }
            let content = fs::read_to_string(entry.path())
                .map_err(|error| format!("读取会话回收站元数据失败：{error}"))?;
            let Some(original_path) = serde_json::from_str::<serde_json::Value>(&content)
                .ok()
                .and_then(|value| {
                    value
                        .get("originalPath")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                })
            else {
                continue;
            };
            let original_path = PathBuf::from(original_path);
            if original_path.is_absolute()
                && !original_path
                    .components()
                    .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
                && original_path.starts_with(codex_home)
            {
                hashes.insert(short_path_hash(&original_path));
            }
        }
    }
    Ok(())
}

fn attributed_session_edit_backups(
    session_hashes: &HashSet<String>,
) -> Result<Vec<PathBuf>, String> {
    if session_hashes.is_empty() {
        return Ok(Vec::new());
    }
    let backup_dir = crate::switcher_data_dir().join("session-edit-backups");
    let entries = match fs::read_dir(&backup_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("读取会话编辑备份目录失败：{error}")),
    };
    let mut backups = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("读取会话编辑备份失败：{error}"))?;
        if !entry
            .file_type()
            .map_err(|error| format!("读取会话编辑备份类型失败：{error}"))?
            .is_file()
        {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if session_hashes
            .iter()
            .any(|hash| name.ends_with(&format!("-{hash}.jsonl")))
        {
            backups.push(entry.path());
        }
    }
    Ok(backups)
}

fn app_executable(instance: &StoredCodexInstance) -> Result<PathBuf, String> {
    #[cfg(target_os = "macos")]
    {
        let macos = PathBuf::from(&instance.app_path)
            .join("Contents")
            .join("MacOS");
        for name in ["ChatGPT", "Codex"] {
            let candidate = macos.join(name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
        let candidate = fs::read_dir(&macos)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.is_file());
        candidate.ok_or_else(|| format!("App 缺少可执行文件：{}", macos.display()))
    }
    #[cfg(windows)]
    {
        windows::executable(&instance.app_path)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Ok(PathBuf::from(&instance.app_path))
    }
}

#[cfg(any(target_os = "macos", windows))]
fn ensure_isolated_desktop_data_supported(app_path: &str) -> Result<(), String> {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    type AsarCacheKey = (PathBuf, u64, Option<std::time::SystemTime>);
    static CACHE: OnceLock<Mutex<HashMap<AsarCacheKey, bool>>> = OnceLock::new();

    const MARKER: &[u8] = b"CODEX_ELECTRON_USER_DATA_PATH";
    const CHUNK_SIZE: usize = 1024 * 1024;
    #[cfg(target_os = "macos")]
    let asar_path = PathBuf::from(app_path)
        .join("Contents")
        .join("Resources")
        .join("app.asar");
    #[cfg(windows)]
    let asar_path = Path::new(app_path)
        .parent()
        .ok_or_else(|| "官方 App 路径无效".to_string())?
        .join("resources/app.asar");
    let metadata = fs::metadata(&asar_path).map_err(|error| {
        format!(
            "无法检查官方 App 的多开兼容性（{}）：{error}",
            asar_path.display()
        )
    })?;
    let key = (asar_path.clone(), metadata.len(), metadata.modified().ok());
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let guard = cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(&supported) = guard.get(&key) {
            return if supported {
                Ok(())
            } else {
                Err("当前官方 App 未检测到独立桌面数据目录能力，暂时不能安全多开".to_string())
            };
        }
    }
    let mut file = File::open(&asar_path).map_err(|error| {
        format!(
            "无法检查官方 App 的多开兼容性（{}）：{error}",
            asar_path.display()
        )
    })?;
    let mut chunk = vec![0_u8; CHUNK_SIZE];
    let mut overlap = Vec::with_capacity(MARKER.len());
    let mut searchable = Vec::with_capacity(MARKER.len() + CHUNK_SIZE);
    let mut supported = false;
    loop {
        let count = file
            .read(&mut chunk)
            .map_err(|error| format!("读取官方 App 兼容性信息失败：{error}"))?;
        if count == 0 {
            break;
        }
        searchable.clear();
        searchable.extend_from_slice(&overlap);
        searchable.extend_from_slice(&chunk[..count]);
        if searchable
            .windows(MARKER.len())
            .any(|window| window == MARKER)
        {
            supported = true;
            break;
        }
        let keep = MARKER.len().saturating_sub(1).min(searchable.len());
        overlap.clear();
        overlap.extend_from_slice(&searchable[searchable.len() - keep..]);
    }
    {
        let mut guard = cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.len() >= 16 {
            guard.clear();
        }
        guard.insert(key, supported);
    }
    if supported {
        Ok(())
    } else {
        Err("当前官方 App 未检测到独立桌面数据目录能力，暂时不能安全多开".to_string())
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn ensure_isolated_desktop_data_supported(_app_path: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(not(windows))]
fn process_rows() -> Vec<(u32, String)> {
    let output = crate::system_command::new("ps")
        .args(["-axo", "pid=,command="])
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            let split = trimmed.find(char::is_whitespace)?;
            let pid = trimmed[..split].parse::<u32>().ok()?;
            Some((pid, trimmed[split..].trim().to_string()))
        })
        .collect()
}

fn launch_user_data_arg(instance: &StoredCodexInstance) -> Option<String> {
    (instance.id != DEFAULT_INSTANCE_ID).then(|| {
        format!(
            "--user-data-dir={}",
            application_path(&instance.electron_data)
        )
    })
}

fn application_path(path: &str) -> String {
    #[cfg(windows)]
    {
        windows::application_path(path)
    }
    #[cfg(not(windows))]
    {
        path.to_string()
    }
}

#[cfg(any(not(windows), test))]
fn process_matches_instance(
    instance: &StoredCodexInstance,
    executable: &str,
    command: &str,
) -> bool {
    if !command.starts_with(executable) {
        return false;
    }
    let user_data_arg = format!("--user-data-dir={}", instance.electron_data);
    if instance.id == DEFAULT_INSTANCE_ID {
        !command.contains("--user-data-dir=") || command.contains(&user_data_arg)
    } else {
        command.contains(&user_data_arg)
    }
}

fn live_pid(instance: &StoredCodexInstance) -> Option<u32> {
    #[cfg(windows)]
    {
        windows::live_pid(instance).ok().flatten()
    }
    #[cfg(not(windows))]
    {
        let executable = app_executable(instance).ok()?.to_string_lossy().to_string();
        process_rows().into_iter().find_map(|(pid, command)| {
            process_matches_instance(instance, &executable, &command).then_some(pid)
        })
    }
}

fn checked_live_pid(instance: &StoredCodexInstance) -> Result<Option<u32>, String> {
    #[cfg(windows)]
    {
        windows::live_pid(instance)
    }
    #[cfg(not(windows))]
    {
        Ok(live_pid(instance))
    }
}

fn public_instance(instance: StoredCodexInstance) -> CodexInstance {
    let pid = live_pid(&instance);
    public_instance_with_pid(instance, pid)
}

fn checked_public_instance(instance: StoredCodexInstance) -> Result<CodexInstance, String> {
    let pid = checked_live_pid(&instance)?;
    Ok(public_instance_with_pid(instance, pid))
}

fn public_instance_with_pid(instance: StoredCodexInstance, pid: Option<u32>) -> CodexInstance {
    let open_codex_connected = codex_home_has_opencodex_routing(Path::new(&instance.codex_home));
    let api_service_connected =
        crate::api_service::codex_home_has_api_service_routing(Path::new(&instance.codex_home));
    CodexInstance {
        id: instance.id.clone(),
        name: instance.name,
        codex_home: instance.codex_home,
        electron_data: instance.electron_data,
        app_path: instance.app_path,
        workspace: instance.workspace,
        created_at: instance.created_at,
        is_default: instance.id == DEFAULT_INSTANCE_ID,
        running: pid.is_some(),
        pid,
        open_codex_connected,
        api_service_connected,
    }
}

fn instance_location(instance: StoredCodexInstance) -> CodexInstanceLocation {
    CodexInstanceLocation {
        id: instance.id,
        name: instance.name,
        codex_home: PathBuf::from(instance.codex_home),
    }
}

pub(crate) fn codex_home_has_opencodex_routing(codex_home: &Path) -> bool {
    let Ok(config) = fs::read_to_string(codex_home.join("config.toml")) else {
        return false;
    };
    if marker_owned_openai_base_url(&config) {
        return true;
    }

    let Ok(document) = config.parse::<toml_edit::Document>() else {
        return false;
    };
    let legacy_provider = document
        .get("model_provider")
        .and_then(toml_edit::Item::as_str)
        == Some("opencodex")
        && document
            .get("model_providers")
            .and_then(toml_edit::Item::as_table_like)
            .and_then(|providers| providers.get("opencodex"))
            .and_then(toml_edit::Item::as_table_like)
            .and_then(|provider| provider.get("base_url"))
            .and_then(toml_edit::Item::as_str)
            .is_some();
    if legacy_provider {
        return true;
    }

    let Some(active_base_url) = document
        .get("openai_base_url")
        .and_then(toml_edit::Item::as_str)
    else {
        return false;
    };
    let Ok(journal) = fs::read_to_string(codex_home.join(OPENCODEX_JOURNAL_FILE)) else {
        return false;
    };
    serde_json::from_str::<serde_json::Value>(&journal)
        .ok()
        .is_some_and(|value| {
            value.get("version").and_then(serde_json::Value::as_u64) == Some(1)
                && value
                    .get("injectedOpenaiBaseUrl")
                    .and_then(serde_json::Value::as_str)
                    == Some(active_base_url)
        })
}

fn marker_owned_openai_base_url(config: &str) -> bool {
    let mut previous_was_marker = false;
    for line in config.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            break;
        }
        if previous_was_marker
            && trimmed
                .split_once('=')
                .is_some_and(|(key, _)| key.trim() == "openai_base_url")
        {
            return true;
        }
        previous_was_marker = trimmed == OPENCODEX_SECTION_MARKER;
    }
    false
}

pub fn resolve_instance(instance_id: &str) -> Result<CodexInstance, String> {
    let id = instance_id.trim();
    if id.is_empty() || id == DEFAULT_INSTANCE_ID {
        return Ok(public_instance(default_instance()));
    }
    if !managed_instances_supported() {
        return Err(managed_instances_unavailable_error());
    }
    read_stored_instances()?
        .into_iter()
        .find(|instance| instance.id == id)
        .map(public_instance)
        .ok_or_else(|| "Codex 实例不存在".to_string())
}

pub(crate) fn resolve_instance_location(instance_id: &str) -> Result<CodexInstanceLocation, String> {
    let id = instance_id.trim();
    let id = if id.is_empty() {
        DEFAULT_INSTANCE_ID
    } else {
        id
    };
    stored_instance(id).map(instance_location)
}

pub fn codex_home_for(instance_id: Option<&str>) -> Result<PathBuf, String> {
    resolve_instance_location(instance_id.unwrap_or(DEFAULT_INSTANCE_ID))
        .map(|location| location.codex_home)
}

pub(crate) fn resolve_usage_instance_locations(
    instance_id: Option<&str>,
    all_instances: bool,
) -> Result<Vec<CodexInstanceLocation>, String> {
    if !all_instances {
        return stored_instance(instance_id.unwrap_or(DEFAULT_INSTANCE_ID))
            .map(instance_location)
            .map(|instance| vec![instance]);
    }
    let mut instances = vec![default_instance()];
    if managed_instances_supported() {
        instances.extend(read_stored_instances()?);
    }
    Ok(instances.into_iter().map(instance_location).collect())
}

#[tauri::command]
pub fn list_codex_instances() -> Result<Vec<CodexInstance>, String> {
    #[cfg(windows)]
    {
        let mut instances = vec![default_instance()];
        instances.extend(read_stored_instances()?);
        windows::list(instances)
    }
    #[cfg(not(windows))]
    {
        let mut result = vec![public_instance(default_instance())];
        if managed_instances_supported() {
            result.extend(read_stored_instances()?.into_iter().map(public_instance));
        }
        Ok(result)
    }
}

#[tauri::command]
pub fn get_codex_instance_capabilities() -> CodexInstanceCapabilities {
    CodexInstanceCapabilities {
        managed_instances_supported: managed_instances_supported(),
    }
}

#[tauri::command]
pub fn save_codex_instance(input: SaveCodexInstanceInput) -> Result<CodexInstance, String> {
    if !managed_instances_supported() {
        return Err(managed_instances_unavailable_error());
    }
    let _guard = try_instance_operation_lock(&INSTANCE_OPERATION_LOCK)?;
    let mut stored = read_stored_instances()?;
    let previous = input
        .id
        .as_deref()
        .and_then(|id| stored.iter().find(|item| item.id == id))
        .cloned();
    if let Some(previous) = previous.as_ref() {
        if checked_live_pid(previous)?.is_some() {
            return Err("请先停止实例再修改配置".to_string());
        }
    }
    let mut candidate = normalize_input(input)?;
    if let Some(previous) = previous.as_ref() {
        candidate.created_at = previous.created_at;
        candidate.retired_data_paths = previous.retired_data_paths.clone();
        for path in [&previous.codex_home, &previous.electron_data] {
            if path != &candidate.codex_home
                && path != &candidate.electron_data
                && !candidate.retired_data_paths.contains(path)
            {
                candidate.retired_data_paths.push(path.clone());
            }
        }
        candidate
            .retired_data_paths
            .retain(|path| path != &candidate.codex_home && path != &candidate.electron_data);
    }
    validate_unique(&candidate, &stored)?;
    if let Some(index) = stored.iter().position(|item| item.id == candidate.id) {
        stored[index] = candidate.clone();
    } else {
        stored.push(candidate.clone());
    }
    write_stored_instances(&stored)?;
    Ok(public_instance(candidate))
}

pub fn delete_codex_instance(instance_id: String) -> Result<DeleteCodexInstanceResult, String> {
    if instance_id == DEFAULT_INSTANCE_ID {
        return Err("系统默认实例不能删除".to_string());
    }
    let _guard = try_instance_operation_lock(&INSTANCE_OPERATION_LOCK)?;
    let mut stored = read_stored_instances()?;
    let instance = stored
        .iter()
        .find(|item| item.id == instance_id)
        .cloned()
        .ok_or_else(|| "Codex 实例不存在".to_string())?;

    let deletion_roots = instance_deletion_roots(&instance, &stored)?;
    let codex_home = normalize_stored_path(Path::new(&instance.codex_home), "Codex Home")?;
    let session_hashes = collect_session_path_hashes(&codex_home)?;
    let session_backups = attributed_session_backups(&instance.id)?;
    let session_edit_backups = attributed_session_edit_backups(&session_hashes)?;
    let mut related_directories = vec![
        crate::switcher_data_dir()
            .join("config-backups")
            .join(short_path_hash(&codex_home)),
        crate::switcher_data_dir()
            .join("session-trash")
            .join(short_path_hash(&codex_home)),
    ];
    if let Some(path) = crate::usage::instance_usage_cache_dir(&instance.id) {
        related_directories.push(path);
    }

    stop_stored(&instance)?;
    let _usage_guard = crate::usage::lock_usage_data()?;

    let mut deleted_paths = Vec::new();
    for path in deletion_roots.iter().chain(related_directories.iter()) {
        if remove_owned_path(path)? {
            deleted_paths.push(path.to_string_lossy().to_string());
        }
    }
    let mut deleted_backup_count = 0usize;
    for path in session_backups.iter().chain(session_edit_backups.iter()) {
        if remove_owned_path(path)? {
            deleted_backup_count += 1;
        }
    }
    stored.retain(|item| item.id != instance_id);
    write_stored_instances(&stored)?;
    Ok(DeleteCodexInstanceResult {
        instance_id: instance.id,
        instance_name: instance.name,
        deleted_paths,
        deleted_backup_count,
    })
}

fn launch_stored(instance: &StoredCodexInstance) -> Result<CodexInstance, String> {
    launch_stored_inner(instance, true)
}

fn launch_stored_inner(
    instance: &StoredCodexInstance,
    verify_not_running: bool,
) -> Result<CodexInstance, String> {
    if instance.id != DEFAULT_INSTANCE_ID && !managed_instances_supported() {
        return Err(managed_instances_unavailable_error());
    }
    if verify_not_running {
        if let Some(pid) = checked_live_pid(instance)? {
            return Err(format!("实例已在运行（PID {pid}）"));
        }
    }
    #[cfg(any(target_os = "macos", windows))]
    {
        let executable = app_executable(instance)?;
        if instance.id != DEFAULT_INSTANCE_ID {
            #[cfg(windows)]
            ensure_isolated_desktop_data_supported(&executable.to_string_lossy())?;
            #[cfg(not(windows))]
            ensure_isolated_desktop_data_supported(&instance.app_path)?;
        }
        fs::create_dir_all(&instance.codex_home)
            .map_err(|error| format!("创建 Codex Home 失败：{error}"))?;
        fs::create_dir_all(&instance.electron_data)
            .map_err(|error| format!("创建桌面数据目录失败：{error}"))?;
        let log_path = PathBuf::from(&instance.codex_home).join("codex-switcher-launch.log");
        let stdout = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&log_path)
            .map_err(|error| format!("创建实例启动日志失败：{error}"))?;
        let stderr = stdout
            .try_clone()
            .map_err(|error| format!("复制实例日志句柄失败：{error}"))?;
        let mut command = Command::new(application_path(&executable.to_string_lossy()));
        if let Some(user_data_arg) = launch_user_data_arg(instance) {
            command.arg(user_data_arg);
        }
        command
            .env("CODEX_HOME", application_path(&instance.codex_home))
            .env(
                "CODEX_ELECTRON_USER_DATA_PATH",
                application_path(&instance.electron_data),
            )
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr));
        if let Some(workspace) = instance.workspace.as_ref() {
            command.arg(application_path(workspace));
        }
        #[cfg(windows)]
        hide_command_window(&mut command);
        let mut child = match command.spawn() {
            Ok(child) => child,
            #[cfg(windows)]
            Err(error) if windows::can_activate_store_app(&executable, &error) => {
                return windows::launch_store_instance(instance, &executable).map_err(|detail| {
                    format!(
                        "启动 Codex 实例失败：直接启动 {} 被拒绝（{error}）；商店应用激活失败：{detail}",
                        executable.display()
                    )
                });
            }
            Err(error) => {
                return Err(format!(
                    "启动 Codex 实例失败（{}）：{error}",
                    executable.display()
                ));
            }
        };
        thread::sleep(Duration::from_millis(550));
        if let Some(status) = child
            .try_wait()
            .map_err(|error| format!("检查 Codex 实例状态失败：{error}"))?
        {
            let detail = fs::read_to_string(&log_path)
                .ok()
                .and_then(|content| {
                    content
                        .lines()
                        .rev()
                        .find(|line| !line.trim().is_empty())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| format!("进程立即退出：{status}"));
            return Err(format!(
                "启动 Codex 实例失败：{detail}；日志：{}",
                log_path.display()
            ));
        }
        thread::spawn(move || {
            let _ = child.wait();
        });
        let launched = checked_public_instance(instance.clone())?;
        if !launched.running {
            return Err(format!(
                "启动后未检测到目标实例，请检查日志：{}",
                log_path.display()
            ));
        }
        Ok(launched)
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        let _ = instance;
        Err("多开实例启动目前仅支持 macOS 和 Windows".to_string())
    }
}

#[tauri::command]
pub fn launch_codex_instance(instance_id: String) -> Result<CodexInstance, String> {
    let _guard = try_instance_operation_lock(&INSTANCE_OPERATION_LOCK)?;
    let instance = stored_instance(&instance_id)?;
    launch_stored(&instance)
}

fn stored_instance(instance_id: &str) -> Result<StoredCodexInstance, String> {
    if instance_id.trim().is_empty() || instance_id == DEFAULT_INSTANCE_ID {
        return Ok(default_instance());
    }
    if !managed_instances_supported() {
        return Err(managed_instances_unavailable_error());
    }
    read_stored_instances()?
        .into_iter()
        .find(|instance| instance.id == instance_id)
        .ok_or_else(|| "Codex 实例不存在".to_string())
}

fn stop_stored(instance: &StoredCodexInstance) -> Result<(), String> {
    stop_stored_with_pid(instance, None)
}

fn stop_stored_with_pid(
    instance: &StoredCodexInstance,
    known_pid: Option<u32>,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        let Some(pid) = (match known_pid {
            Some(pid) => Some(pid),
            None => checked_live_pid(instance)?,
        }) else {
            return Ok(());
        };
        let mut command = Command::new("taskkill");
        command.args(["/PID", &pid.to_string(), "/T", "/F"]);
        hide_command_window(&mut command);
        let status = command
            .status()
            .map_err(|error| format!("停止实例失败：{error}"))?;
        if !status.success() && checked_live_pid(instance)?.is_some() {
            return Err(format!("停止 Codex 进程 PID {pid} 失败"));
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        windows::wait_for_exit(pid, Duration::from_secs(3));
        loop {
            if checked_live_pid(instance)?.is_none() {
                return Ok(());
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(60));
        }
        return Err(format!("Codex 进程 PID {} 未在超时时间内退出", pid));
    }

    #[cfg(not(windows))]
    {
        let Some(pid) = known_pid.or_else(|| live_pid(instance)) else {
            return Ok(());
        };
        #[cfg(unix)]
        unsafe {
            if libc::kill(pid as i32, libc::SIGTERM) != 0 {
                return Err(format!(
                    "停止实例 PID {pid} 失败：{}",
                    std::io::Error::last_os_error()
                ));
            }
        }
        for _ in 0..30 {
            if live_pid(instance).is_none() {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
        }
        Err(format!("实例 PID {pid} 未在超时时间内退出"))
    }
}

#[cfg(windows)]
fn hide_command_window(command: &mut Command) {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[tauri::command]
pub fn stop_codex_instance(instance_id: String) -> Result<(), String> {
    let _guard = try_instance_operation_lock(&INSTANCE_OPERATION_LOCK)?;
    stop_stored(&stored_instance(&instance_id)?)
}

#[tauri::command]
pub fn restart_codex_instance(instance_id: String) -> Result<CodexInstance, String> {
    let _guard = try_instance_operation_lock(&INSTANCE_OPERATION_LOCK)?;
    let instance = stored_instance(&instance_id)?;
    stop_stored(&instance)?;
    thread::sleep(Duration::from_millis(250));
    launch_stored_inner(&instance, false)
}

pub fn run_with_instance_restarted<T>(
    instance_id: &str,
    action: impl FnOnce(&CodexInstance) -> Result<T, String>,
) -> Result<T, String> {
    let _guard = try_instance_operation_lock(&INSTANCE_OPERATION_LOCK)?;
    let stored = stored_instance(instance_id)?;
    let public = checked_public_instance(stored.clone())?;
    if let Some(pid) = public.pid {
        stop_stored_with_pid(&stored, Some(pid))?;
    }
    let action_result = action(&public);
    let start_result = launch_stored_inner(&stored, false).map(|_| ());
    match (action_result, start_result) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(error)) => Err(error),
        (Err(action_error), Err(start_error)) => Err(format!(
            "{action_error}；同时未能重新启动实例“{}”：{start_error}",
            stored.name
        )),
    }
}

/// 停止实例后执行操作，但不自动重新拉起；返回操作结果与实例原本是否在运行。
///
/// 用于耗时较长的批量修复：修复期间 Codex 必须处于关闭状态（它持有 rollout 与 sqlite 的写句柄），
/// 修完后由前端询问用户是否重启。
pub fn run_with_instance_stopped<T>(
    instance_id: &str,
    action: impl FnOnce(&CodexInstance) -> Result<T, String>,
) -> Result<(T, bool), String> {
    let _guard = try_instance_operation_lock(&INSTANCE_OPERATION_LOCK)?;
    let stored = stored_instance(instance_id)?;
    let public = checked_public_instance(stored.clone())?;
    let was_running = public.running;
    if let Some(pid) = public.pid {
        stop_stored_with_pid(&stored, Some(pid))?;
    }
    let value = action(&public)?;
    Ok((value, was_running))
}

/// 停止实例后执行操作；只有实例原本在运行时才重新拉起（原本关闭的实例保持关闭）。
pub fn run_with_instance_restarted_if_running<T>(
    instance_id: &str,
    action: impl FnOnce(&CodexInstance) -> Result<T, String>,
) -> Result<T, String> {
    let _guard = try_instance_operation_lock(&INSTANCE_OPERATION_LOCK)?;
    let stored = stored_instance(instance_id)?;
    let public = checked_public_instance(stored.clone())?;
    let Some(pid) = public.pid else {
        return action(&public);
    };
    stop_stored_with_pid(&stored, Some(pid))?;
    let action_result = action(&public);
    let start_result = launch_stored_inner(&stored, false).map(|_| ());
    match (action_result, start_result) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(error)) => Err(error),
        (Err(action_error), Err(start_error)) => Err(format!(
            "{action_error}；同时未能重新启动实例“{}”：{start_error}",
            stored.name
        )),
    }
}

/// 显式同步成功后总是打开实例；同步失败时只恢复操作前正在运行的实例。
pub(crate) fn run_with_instance_opened_on_success<T>(
    instance_id: &str,
    action: impl FnOnce(&CodexInstance) -> Result<T, String>,
) -> Result<T, String> {
    let _guard = try_instance_operation_lock(&INSTANCE_OPERATION_LOCK)?;
    let stored = stored_instance(instance_id)?;
    let public = checked_public_instance(stored.clone())?;
    let was_running = public.running;
    if let Some(pid) = public.pid {
        stop_stored_with_pid(&stored, Some(pid))?;
    }
    let action_result = action(&public);
    if action_result.is_err() && !was_running {
        return action_result;
    }
    let start_result = launch_stored_inner(&stored, false).map(|_| ());
    match (action_result, start_result) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), Ok(())) => Err(format!("{error}；同步未完成，已恢复打开原本运行的实例")),
        (Ok(_), Err(error)) => Err(format!("配置已同步，但实例打开失败：{error}")),
        (Err(action_error), Err(start_error)) => Err(format!(
            "{action_error}；同时未能恢复打开实例“{}”：{start_error}",
            stored.name
        )),
    }
}

/// 会话编辑备份（删除轮次 / 删除消息 / 修改工作目录 / 切号修复等操作前的原文件副本）。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionEditBackupEntry {
    pub file_name: String,
    /// 文件名中的操作类型，如 turn-delete、message-delete、before-restore、cwd、model-compatibility。
    pub operation: String,
    /// 备份创建时间（UTC，RFC 3339），无法从文件名解析时为 None。
    pub created_at: Option<String>,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SessionEditBackupSummary {
    pub directory: String,
    /// 归属当前实例的备份（会话仍存在于该实例，或在其回收站中）。
    pub entries: Vec<SessionEditBackupEntry>,
    pub instance_count: usize,
    pub instance_bytes: u64,
    /// 归属其他实例的备份。
    pub other_instance_count: usize,
    pub other_instance_bytes: u64,
    /// 无法归属任何实例的备份（原会话已被彻底删除）。
    pub orphan_count: usize,
    pub orphan_bytes: u64,
    pub total_count: usize,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteSessionEditBackupsInput {
    pub instance_id: Option<String>,
    /// selected：仅删除 file_names；instance：当前实例全部；orphan：无法归属的备份；all：目录内全部。
    pub scope: String,
    #[serde(default)]
    pub file_names: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteSessionEditBackupsResult {
    pub deleted_count: usize,
    pub deleted_bytes: u64,
    pub summary: SessionEditBackupSummary,
}

fn session_edit_backup_dir() -> PathBuf {
    crate::switcher_data_dir().join("session-edit-backups")
}

/// 解析备份文件名 `{YYYYmmdd-HHMMSS-ffffff}-{operation}-{hash}.jsonl`。
fn parse_session_edit_backup_name(file_name: &str) -> Option<(String, Option<String>, String)> {
    let stem = file_name.strip_suffix(".jsonl")?;
    let (rest, hash) = stem.rsplit_once('-')?;
    // short_path_hash 取 SHA-256 前 12 字节，十六进制后为 24 个字符。
    if hash.len() != 24 || !hash.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    // 时间戳固定 22 个字符：8 位日期 + '-' + 6 位时间 + '-' + 6 位微秒。
    let (timestamp, operation) = if rest.len() > 23 && rest.as_bytes()[22] == b'-' {
        (&rest[..22], &rest[23..])
    } else {
        ("", rest)
    };
    if operation.is_empty() {
        return None;
    }
    let created_at = chrono::NaiveDateTime::parse_from_str(timestamp, "%Y%m%d-%H%M%S-%6f")
        .ok()
        .map(|value| value.and_utc().to_rfc3339());
    Some((operation.to_string(), created_at, hash.to_string()))
}

struct ScannedSessionEditBackup {
    entry: SessionEditBackupEntry,
    session_hash: String,
    path: PathBuf,
}

fn scan_session_edit_backups() -> Result<Vec<ScannedSessionEditBackup>, String> {
    let backup_dir = session_edit_backup_dir();
    let entries = match fs::read_dir(&backup_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("读取会话编辑备份目录失败：{error}")),
    };
    let mut backups = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("读取会话编辑备份失败：{error}"))?;
        let metadata = entry
            .metadata()
            .map_err(|error| format!("读取会话编辑备份信息失败：{error}"))?;
        if !metadata.is_file() {
            continue;
        }
        let Some(file_name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        // 非 .jsonl（如 .DS_Store）不计入；无法解析的 .jsonl 仍计入合计并按无法归属处理，避免漏统计。
        let (operation, created_at, session_hash) = match parse_session_edit_backup_name(&file_name)
        {
            Some(parsed) => parsed,
            None if file_name.ends_with(".jsonl") => (
                file_name.trim_end_matches(".jsonl").to_string(),
                None,
                String::new(),
            ),
            None => continue,
        };
        backups.push(ScannedSessionEditBackup {
            entry: SessionEditBackupEntry {
                file_name,
                operation,
                created_at,
                size_bytes: metadata.len(),
            },
            session_hash,
            path: entry.path(),
        });
    }
    Ok(backups)
}

/// 当前实例与其他所有实例的会话路径 hash 集合，用于把备份归属到实例。
fn session_edit_backup_hash_sets(
    instance_id: &str,
) -> Result<(HashSet<String>, HashSet<String>), String> {
    let current_home = codex_home_for(Some(instance_id))?;
    let current = collect_session_path_hashes(&current_home)?;
    let mut others = HashSet::new();
    let mut homes = vec![PathBuf::from(default_instance().codex_home)];
    if managed_instances_supported() {
        homes.extend(
            read_stored_instances()?
                .into_iter()
                .map(|instance| PathBuf::from(instance.codex_home)),
        );
    }
    for home in homes {
        if home == current_home {
            continue;
        }
        // 其他实例目录读取失败不应阻断当前实例的查看，按无归属处理。
        if let Ok(hashes) = collect_session_path_hashes(&home) {
            others.extend(hashes);
        }
    }
    Ok((current, others))
}

fn summarize_session_edit_backups(
    backups: &[ScannedSessionEditBackup],
    current: &HashSet<String>,
    others: &HashSet<String>,
) -> SessionEditBackupSummary {
    let mut summary = SessionEditBackupSummary {
        directory: session_edit_backup_dir().to_string_lossy().into_owned(),
        ..SessionEditBackupSummary::default()
    };
    for backup in backups {
        summary.total_count += 1;
        summary.total_bytes += backup.entry.size_bytes;
        if current.contains(&backup.session_hash) {
            summary.instance_count += 1;
            summary.instance_bytes += backup.entry.size_bytes;
            summary.entries.push(backup.entry.clone());
        } else if others.contains(&backup.session_hash) {
            summary.other_instance_count += 1;
            summary.other_instance_bytes += backup.entry.size_bytes;
        } else {
            summary.orphan_count += 1;
            summary.orphan_bytes += backup.entry.size_bytes;
        }
    }
    // 新的排在前面。
    summary
        .entries
        .sort_by(|left, right| right.file_name.cmp(&left.file_name));
    summary
}

#[tauri::command]
pub fn list_session_edit_backups(
    instance_id: Option<String>,
) -> Result<SessionEditBackupSummary, String> {
    let instance_id = instance_id.unwrap_or_else(|| DEFAULT_INSTANCE_ID.to_string());
    let (current, others) = session_edit_backup_hash_sets(&instance_id)?;
    let backups = scan_session_edit_backups()?;
    Ok(summarize_session_edit_backups(&backups, &current, &others))
}

#[tauri::command]
pub fn delete_session_edit_backups(
    input: DeleteSessionEditBackupsInput,
) -> Result<DeleteSessionEditBackupsResult, String> {
    let instance_id = input
        .instance_id
        .clone()
        .unwrap_or_else(|| DEFAULT_INSTANCE_ID.to_string());
    let (current, others) = session_edit_backup_hash_sets(&instance_id)?;
    let backups = scan_session_edit_backups()?;
    let selected = input
        .file_names
        .iter()
        .map(|name| name.trim().to_string())
        .collect::<HashSet<_>>();
    let targets = backups
        .iter()
        .filter(|backup| match input.scope.as_str() {
            "selected" => {
                selected.contains(&backup.entry.file_name) && current.contains(&backup.session_hash)
            }
            "instance" => current.contains(&backup.session_hash),
            "orphan" => {
                !current.contains(&backup.session_hash) && !others.contains(&backup.session_hash)
            }
            "all" => true,
            _ => false,
        })
        .collect::<Vec<_>>();
    if !matches!(
        input.scope.as_str(),
        "selected" | "instance" | "orphan" | "all"
    ) {
        return Err("未知的备份清理范围".to_string());
    }
    let mut deleted_count = 0;
    let mut deleted_bytes = 0;
    for backup in targets {
        match fs::remove_file(&backup.path) {
            Ok(()) => {
                deleted_count += 1;
                deleted_bytes += backup.entry.size_bytes;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "删除会话编辑备份失败（{}）：{error}",
                    backup.entry.file_name
                ))
            }
        }
    }
    let remaining = scan_session_edit_backups()?;
    Ok(DeleteSessionEditBackupsResult {
        deleted_count,
        deleted_bytes,
        summary: summarize_session_edit_backups(&remaining, &current, &others),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn instance_operations_reject_contention_without_waiting_and_release_afterward() {
        let lock = Mutex::new(());
        let guard = try_instance_operation_lock(&lock).unwrap();
        let error = try_instance_operation_lock(&lock).unwrap_err();
        assert!(error.contains("请等待当前切换或修复完成"));
        drop(guard);
        assert!(try_instance_operation_lock(&lock).is_ok());
    }

    #[test]
    fn instance_operations_report_a_poisoned_lock() {
        let lock = Mutex::new(());
        let _ = std::panic::catch_unwind(|| {
            let _guard = lock.lock().unwrap();
            panic!("fixture panic while holding the instance lock");
        });
        assert_eq!(
            try_instance_operation_lock(&lock).unwrap_err(),
            "Codex 实例操作锁已损坏"
        );
    }

    #[test]
    fn parses_session_edit_backup_names_with_dashed_operations() {
        let (operation, created_at, hash) = parse_session_edit_backup_name(
            "20260825-101530-123456-message-delete-0123456789ab0123456789ab.jsonl",
        )
        .expect("valid name");
        assert_eq!(operation, "message-delete");
        assert_eq!(hash, "0123456789ab0123456789ab");
        assert_eq!(
            created_at.as_deref(),
            Some("2026-08-25T10:15:30.123456+00:00")
        );
        // 测试夹具里没有时间戳前缀的名字也要能归属。
        let (operation, created_at, hash) =
            parse_session_edit_backup_name("20260825-turn-delete-abcdefabcdefabcdefabcdef.jsonl")
                .unwrap();
        assert_eq!(operation, "20260825-turn-delete");
        assert!(created_at.is_none());
        assert_eq!(hash, "abcdefabcdefabcdefabcdef");
        assert!(parse_session_edit_backup_name(".DS_Store").is_none());
        assert!(parse_session_edit_backup_name("notes-xyz.jsonl").is_none());
        assert!(
            parse_session_edit_backup_name("20260825-turn-delete-abcdefabcdef.jsonl").is_none()
        );
    }

    #[test]
    fn summarizes_session_edit_backups_by_instance_attribution() {
        let scanned = |name: &str, hash: &str, size: u64| ScannedSessionEditBackup {
            entry: SessionEditBackupEntry {
                file_name: name.to_string(),
                operation: "turn-delete".to_string(),
                created_at: None,
                size_bytes: size,
            },
            session_hash: hash.to_string(),
            path: PathBuf::from(name),
        };
        let backups = vec![
            scanned("a.jsonl", "aaaaaaaaaaaa", 10),
            scanned("b.jsonl", "aaaaaaaaaaaa", 20),
            scanned("c.jsonl", "bbbbbbbbbbbb", 40),
            scanned("d.jsonl", "cccccccccccc", 80),
        ];
        let current = HashSet::from(["aaaaaaaaaaaa".to_string()]);
        let others = HashSet::from(["bbbbbbbbbbbb".to_string()]);
        let summary = summarize_session_edit_backups(&backups, &current, &others);
        assert_eq!(summary.instance_count, 2);
        assert_eq!(summary.instance_bytes, 30);
        assert_eq!(summary.other_instance_count, 1);
        assert_eq!(summary.other_instance_bytes, 40);
        assert_eq!(summary.orphan_count, 1);
        assert_eq!(summary.orphan_bytes, 80);
        assert_eq!(summary.total_count, 4);
        assert_eq!(summary.total_bytes, 150);
        // 当前实例条目按文件名倒序（新的在前）。
        assert_eq!(summary.entries[0].file_name, "b.jsonl");
    }

    #[test]
    fn default_instance_uses_reserved_id() {
        let instance = default_instance();
        assert_eq!(instance.id, DEFAULT_INSTANCE_ID);
        assert!(!instance.codex_home.is_empty());
        assert!(!instance.electron_data.is_empty());
    }

    #[test]
    fn detects_only_opencodex_owned_instance_routing() {
        let marker_home = tempfile::tempdir().expect("marker home");
        fs::write(
            marker_home.path().join("config.toml"),
            concat!(
                "model = \"gpt-5.5\"\n",
                "# Auto-injected by opencodex\n",
                "openai_base_url = \"http://127.0.0.1:15800/v1\"\n",
                "[features]\nresponses_websockets = true\n",
            ),
        )
        .expect("write marker config");
        assert!(codex_home_has_opencodex_routing(marker_home.path()));

        let user_home = tempfile::tempdir().expect("user home");
        fs::write(
            user_home.path().join("config.toml"),
            "openai_base_url = \"https://gateway.example/v1\"\n",
        )
        .expect("write user config");
        assert!(!codex_home_has_opencodex_routing(user_home.path()));

        fs::write(
            user_home.path().join("config.toml"),
            concat!(
                "# Auto-injected by opencodex\n",
                "openai_base_url_backup = \"https://gateway.example/v1\"\n",
            ),
        )
        .expect("write similar user config key");
        assert!(!codex_home_has_opencodex_routing(user_home.path()));

        let legacy_home = tempfile::tempdir().expect("legacy home");
        fs::write(
            legacy_home.path().join("config.toml"),
            concat!(
                "model_provider = \"opencodex\"\n",
                "[model_providers.opencodex]\n",
                "base_url = \"http://127.0.0.1:15800/v1\"\n",
            ),
        )
        .expect("write legacy config");
        assert!(codex_home_has_opencodex_routing(legacy_home.path()));
    }

    #[test]
    fn journal_recognizes_opencodex_routing_after_marker_is_rewritten() {
        let home = tempfile::tempdir().expect("journal home");
        fs::write(
            home.path().join("config.toml"),
            "openai_base_url = \"http://127.0.0.1:15800/v1\"\n",
        )
        .expect("write rewritten config");
        fs::write(
            home.path().join(OPENCODEX_JOURNAL_FILE),
            serde_json::json!({
                "version": 1,
                "injectedOpenaiBaseUrl": "http://127.0.0.1:15800/v1"
            })
            .to_string(),
        )
        .expect("write journal");

        assert!(codex_home_has_opencodex_routing(home.path()));

        fs::write(
            home.path().join("config.toml"),
            "openai_base_url = \"https://changed.example/v1\"\n",
        )
        .expect("replace with user routing");
        assert!(!codex_home_has_opencodex_routing(home.path()));

        fs::write(
            home.path().join("config.toml"),
            "openai_base_url = \"http://127.0.0.1:15800/v1\"\n",
        )
        .expect("restore injected routing");
        fs::write(
            home.path().join(OPENCODEX_JOURNAL_FILE),
            serde_json::json!({
                "version": 2,
                "injectedOpenaiBaseUrl": "http://127.0.0.1:15800/v1"
            })
            .to_string(),
        )
        .expect("write unsupported journal");
        assert!(!codex_home_has_opencodex_routing(home.path()));
    }

    #[test]
    fn generated_instance_ids_are_not_default() {
        assert_ne!(make_instance_id(), DEFAULT_INSTANCE_ID);
    }

    #[test]
    fn capabilities_match_the_supported_platform() {
        assert_eq!(
            get_codex_instance_capabilities().managed_instances_supported,
            cfg!(any(target_os = "macos", windows))
        );
    }

    #[test]
    fn process_matching_keeps_default_and_managed_instances_isolated() {
        let executable = "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT";
        let default = default_instance();
        let managed = StoredCodexInstance {
            id: "instance-work".to_string(),
            name: "work".to_string(),
            codex_home: "/tmp/work-codex-home".to_string(),
            electron_data: "/tmp/work-electron-data".to_string(),
            app_path: default.app_path.clone(),
            workspace: None,
            retired_data_paths: Vec::new(),
            created_at: 1,
        };
        let legacy_default_command = executable.to_string();
        let explicit_default_command =
            format!("{executable} --user-data-dir={}", default.electron_data);
        let managed_command = format!("{executable} --user-data-dir={}", managed.electron_data);

        assert!(process_matches_instance(
            &default,
            executable,
            &legacy_default_command
        ));
        assert!(process_matches_instance(
            &default,
            executable,
            &explicit_default_command
        ));
        assert!(!process_matches_instance(
            &default,
            executable,
            &managed_command
        ));
        assert!(process_matches_instance(
            &managed,
            executable,
            &managed_command
        ));
        assert!(!process_matches_instance(
            &managed,
            executable,
            &explicit_default_command
        ));
        assert_eq!(launch_user_data_arg(&default), None);
        assert_eq!(
            launch_user_data_arg(&managed),
            Some(format!(
                "--user-data-dir={}",
                application_path(&managed.electron_data)
            ))
        );
    }

    #[test]
    fn instance_ids_cannot_escape_the_managed_directory() {
        assert!(validate_instance_id("instance-123_abc").is_ok());
        assert!(validate_instance_id("../../outside").is_err());
        assert!(validate_instance_id("instance/child").is_err());
    }

    #[test]
    fn deleting_instance_removes_owned_data_and_attributed_backups() {
        let instance_id = format!("instance-delete-{}", rand::thread_rng().gen::<u32>());
        let profile_root = default_profile_root(&instance_id);
        let retired_data = tempfile::tempdir().unwrap();
        fs::write(retired_data.path().join("old-data"), b"retired").unwrap();
        let retired_data_path = fs::canonicalize(retired_data.path()).unwrap();
        let codex_home = profile_root.join("codex-home");
        let electron_data = profile_root.join("electron-data");
        let session_path = codex_home
            .join("sessions")
            .join("2026")
            .join("session.jsonl");
        fs::create_dir_all(session_path.parent().unwrap()).unwrap();
        fs::create_dir_all(&electron_data).unwrap();
        fs::write(&session_path, b"{}\n").unwrap();
        fs::write(electron_data.join("Cookies"), b"desktop-data").unwrap();

        let codex_home = fs::canonicalize(&codex_home).unwrap();
        let electron_data = fs::canonicalize(&electron_data).unwrap();
        let session_path = fs::canonicalize(&session_path).unwrap();
        let instance = StoredCodexInstance {
            id: instance_id.clone(),
            name: "待删除实例".to_string(),
            codex_home: codex_home.to_string_lossy().to_string(),
            electron_data: electron_data.to_string_lossy().to_string(),
            app_path: default_app_path().to_string_lossy().to_string(),
            workspace: None,
            retired_data_paths: vec![retired_data_path.to_string_lossy().to_string()],
            created_at: Utc::now().timestamp(),
        };
        write_stored_instances(std::slice::from_ref(&instance)).unwrap();

        let config_backup_dir = crate::switcher_data_dir()
            .join("config-backups")
            .join(short_path_hash(&codex_home));
        let session_trash_dir = crate::switcher_data_dir()
            .join("session-trash")
            .join(short_path_hash(&codex_home));
        fs::create_dir_all(&config_backup_dir).unwrap();
        fs::create_dir_all(&session_trash_dir).unwrap();
        fs::write(config_backup_dir.join("config.toml.bak"), b"backup").unwrap();
        fs::write(session_trash_dir.join("session.jsonl"), b"trash").unwrap();
        let trashed_original_path = codex_home
            .join("sessions")
            .join("2026")
            .join("trashed-session.jsonl");
        fs::write(
            session_trash_dir.join("trashed-session.json"),
            serde_json::json!({ "originalPath": trashed_original_path })
                .to_string()
                .as_bytes(),
        )
        .unwrap();

        let edit_backup_dir = crate::switcher_data_dir().join("session-edit-backups");
        fs::create_dir_all(&edit_backup_dir).unwrap();
        let edit_backup = edit_backup_dir.join(format!(
            "20260825-turn-delete-{}.jsonl",
            short_path_hash(&session_path)
        ));
        fs::write(&edit_backup, b"edit-backup").unwrap();
        let trashed_edit_backup = edit_backup_dir.join(format!(
            "20260825-message-delete-{}.jsonl",
            short_path_hash(&trashed_original_path)
        ));
        fs::write(&trashed_edit_backup, b"trashed-edit-backup").unwrap();

        let manual_backup_dir = crate::switcher_data_dir().join("session");
        fs::create_dir_all(&manual_backup_dir).unwrap();
        let manual_backup =
            manual_backup_dir.join(format!("codex-session-backup-{instance_id}-20260825.zip"));
        let file = File::create(&manual_backup).unwrap();
        let mut archive = zip::ZipWriter::new(file);
        archive
            .start_file("backup.json", zip::write::FileOptions::default())
            .unwrap();
        archive
            .write_all(
                serde_json::json!({
                    "backupMode": "manual",
                    "sourceInstance": { "id": instance_id }
                })
                .to_string()
                .as_bytes(),
            )
            .unwrap();
        archive.finish().unwrap();

        let result = delete_codex_instance(instance_id.clone()).unwrap();
        assert_eq!(result.instance_id, instance_id);
        assert_eq!(result.deleted_backup_count, 3);
        assert!(!profile_root.exists());
        assert!(!codex_home.exists());
        assert!(!electron_data.exists());
        assert!(!config_backup_dir.exists());
        assert!(!session_trash_dir.exists());
        assert!(!retired_data_path.exists());
        assert!(!manual_backup.exists());
        assert!(!edit_backup.exists());
        assert!(!trashed_edit_backup.exists());
        assert!(read_stored_instances().unwrap().is_empty());
    }

    #[test]
    fn manual_backup_attribution_uses_manifest_instead_of_filename_prefix() {
        let backup_dir = crate::switcher_data_dir().join("session");
        fs::create_dir_all(&backup_dir).unwrap();
        let misleading = backup_dir.join("codex-session-backup-instance-alpha-child.zip");
        let file = File::create(&misleading).unwrap();
        let mut archive = zip::ZipWriter::new(file);
        archive
            .start_file("backup.json", zip::write::FileOptions::default())
            .unwrap();
        archive
            .write_all(br#"{"sourceInstance":{"id":"instance-alpha-child"}}"#)
            .unwrap();
        archive.finish().unwrap();

        assert!(attributed_session_backups("instance-alpha")
            .unwrap()
            .is_empty());
        assert_eq!(
            attributed_session_backups("instance-alpha-child").unwrap(),
            vec![misleading]
        );
    }

    #[test]
    fn deletion_rejects_a_data_directory_that_overlaps_the_workspace() {
        let root = tempfile::tempdir().unwrap();
        let data_root = root.path().join("owned-data");
        let workspace = data_root.join("project");
        fs::create_dir_all(&workspace).unwrap();
        let instance = StoredCodexInstance {
            id: format!("instance-unsafe-{}", rand::thread_rng().gen::<u32>()),
            name: "危险目录实例".to_string(),
            codex_home: data_root.to_string_lossy().to_string(),
            electron_data: root
                .path()
                .join("electron-data")
                .to_string_lossy()
                .to_string(),
            app_path: default_app_path().to_string_lossy().to_string(),
            workspace: Some(workspace.to_string_lossy().to_string()),
            retired_data_paths: Vec::new(),
            created_at: Utc::now().timestamp(),
        };
        let error =
            instance_deletion_roots(&instance, std::slice::from_ref(&instance)).unwrap_err();
        assert!(error.contains("工作区"));
        assert!(workspace.exists());
    }

    #[test]
    fn system_default_instance_cannot_be_deleted() {
        assert_eq!(
            delete_codex_instance(DEFAULT_INSTANCE_ID.to_string()).unwrap_err(),
            "系统默认实例不能删除"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_app_resources_cannot_be_used_as_instance_data() {
        let root = tempfile::tempdir().unwrap();
        let app = root.path().join("desktop");
        let resources = app.join("resources");
        fs::create_dir_all(&resources).unwrap();
        fs::write(app.join("ChatGPT.exe"), []).unwrap();
        let mut instance = default_instance();
        instance.id = "resource-protection-test".into();
        instance.app_path = app.join("ChatGPT.exe").to_string_lossy().into();
        instance.codex_home = resources.to_string_lossy().into();
        instance.electron_data = root.path().join("profile").to_string_lossy().into();
        let error = instance_deletion_roots(&instance, &[]).unwrap_err();
        assert!(error.contains("官方 App"), "{error}");
        assert!(resources.exists());
    }

    #[cfg(windows)]
    #[test]
    fn windows_overlap_checks_ignore_case_and_extended_prefix() {
        assert!(paths_overlap(
            Path::new(r"\\?\C:\Users\Owner\Profile"),
            Path::new(r"c:\users\OWNER\profile\sessions")
        ));
        assert!(!paths_overlap(
            Path::new(r"C:\Users\Owner\Profile"),
            Path::new(r"C:\Users\Owner\Profile-other")
        ));
    }
}
